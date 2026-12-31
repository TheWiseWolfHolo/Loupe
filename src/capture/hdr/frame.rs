// SPDX-License-Identifier: GPL-3.0-only
//! DXGI Desktop Duplication 抓帧：HDR 桌面下取 FP16 scRGB 原始帧。
//!
//! 为什么不能用 GDI：HDR 桌面的合成面是 scRGB FP16，`BitBlt` 只能拿到被 DWM 压平的
//! 8bit 版本，高光硬截断（实测整屏 23% 像素爆成纯白）。DDA 的 `DuplicateOutput1`
//! 可以显式请求 `R16G16B16A16_FLOAT`，拿到完整动态范围后再色调映射回 SDR。
//!
//! ## 三条硬性前提（都是实测踩过的坑）
//!
//! 1. **进程必须 Per-Monitor V2 DPI aware**，否则 `DuplicateOutput1` 对**所有**格式
//!    （含 BGRA8）恒返回 `DXGI_ERROR_UNSUPPORTED`，看起来像"系统不支持 HDR 抓屏"。
//!    主程序 manifest 已声明；测试与 example 进程需自行设置。
//! 2. 同一个 output 同时只能有一个 duplication 会话，旧会话未释放会让新调用返回
//!    `E_ACCESSDENIED`。
//! 3. `AcquireNextFrame` 成功但 `LastPresentTime == 0` 时只有指针更新，帧内容未定义
//!    （通常是全黑），必须丢弃重试。
//!
//! 本模块把「建会话」「取一帧」拆成两个函数：单次截图现建现用（`grab_frame`），
//! 长截图逐帧复用同一会话（`super::session::HdrRegionSession`）。

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_STAGING, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT};
use windows::Win32::Graphics::Dxgi::{DXGI_OUTDUPL_FRAME_INFO, IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource};
use windows::core::Interface;

use super::super::tonemap::{bgra_to_rgba, tonemap_with};
use super::output::{Frame, HdrOutput};

/// `AcquireNextFrame` 单次等待新帧的超时（毫秒）。静态桌面下靠短超时重试并受总截止时间约束。
const ACQUIRE_TIMEOUT_MS: u32 = 120;
/// 空帧 / 超时的最大重试次数。
const MAX_ACQUIRE_ATTEMPTS: u32 = 5;
/// 首帧捕获总截止时间，避免多屏/驱动卡顿时拖爆 150ms 覆盖层响应预算并尽快回退 BitBlt。
const FIRST_FRAME_DEADLINE: std::time::Duration = std::time::Duration::from_millis(600);
/// `DXGI_ERROR_WAIT_TIMEOUT`：桌面自上次抓帧后没有变化。
const DXGI_ERROR_WAIT_TIMEOUT: i32 = 0x887A0027u32 as i32;
/// `DXGI_ERROR_ACCESS_LOST`：duplication 会话失效（分辨率切换 / 全屏独占 / 锁屏等）。
const DXGI_ERROR_ACCESS_LOST: i32 = 0x887A0026u32 as i32;
/// `DXGI_ERROR_DEVICE_REMOVED` / `DXGI_ERROR_DEVICE_RESET`：显卡驱动重置或休眠唤醒后需重建会话。
const DXGI_ERROR_DEVICE_REMOVED: i32 = 0x887A0005u32 as i32;
const DXGI_ERROR_DEVICE_RESET: i32 = 0x887A0007u32 as i32;
/// 复用会话判定「桌面无变化」时的等待上限（远小于首帧超时，避免空耗 UI 线程）。
const IDLE_ACQUIRE_TIMEOUT_MS: u32 = 16;

/// 抓帧失败：区分「会话失效需重建」与一般错误。
#[derive(Debug)]
pub enum GrabError {
    /// 会话失效，复用会话时必须重建后再抓（见 `super::session`）。
    Lost,
    /// 其他错误，附文本。
    Other(String),
}

/// 保证 `AcquireNextFrame` 与 `ReleaseFrame` 严格配对：
/// 从 `break` 拿到 `resource` 起到显式 `drop` 前，任何一步失败都会在 `Drop` 里补上释放。
struct FrameGuard<'a> {
    dup: &'a IDXGIOutputDuplication,
}

impl Drop for FrameGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.dup.ReleaseFrame();
        }
    }
}

/// 按 `(width, height, format)` 复用的 CPU 读回 staging 纹理槽位。
#[derive(Debug)]
pub(super) struct StagingSlot<T> {
    key: Option<(u32, u32, i32)>,
    value: Option<T>,
}

impl<T> Default for StagingSlot<T> {
    fn default() -> Self {
        Self { key: None, value: None }
    }
}

impl<T> StagingSlot<T> {
    pub(super) fn get_or_create<E>(
        &mut self,
        key: (u32, u32, i32),
        create: impl FnOnce() -> Result<T, E>,
    ) -> Result<&T, E> {
        if self.key != Some(key) || self.value.is_none() {
            let next = create()?;
            self.value = Some(next);
            self.key = Some(key);
        }
        Ok(self.value.as_ref().expect("staging 槽位已填充"))
    }
}

/// 长截图复用会话按 `(w, h, format)` 缓存的 D3D11 staging 纹理。
pub(super) type StagingCache = StagingSlot<ID3D11Texture2D>;

/// 为一个输出建立桌面复制会话（`DuplicateOutput1`，请求 FP16 + BGRA8 兜底）。
pub fn open_duplication(out: &HdrOutput) -> Result<IDXGIOutputDuplication, String> {
    unsafe {
        let device_iunk = out
            .device
            .cast::<windows::core::IUnknown>()
            .map_err(|e| format!("取 IUnknown 失败：{e}"))?;
        let output5 = out
            .output
            .cast::<IDXGIOutput5>()
            .map_err(|e| format!("取 IDXGIOutput5 失败：{e}"))?;
        output5
            .DuplicateOutput1(
                &device_iunk,
                0,
                &[DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM],
            )
            .map_err(|e| format!("DuplicateOutput1 失败：{e}（需进程为 Per-Monitor V2 DPI aware，且无其他抓屏占用）"))
    }
}

/// 从已有复制会话取一帧并转成 RGBA8。
///
/// `need_frame`：会话首帧（或一次性抓屏）为 `true`，必须拿到一帧带真实桌面内容的画面
/// （`LastPresentTime != 0`），取不到就重试到上限后返回 `None`；复用会话的后续帧为 `false`，
/// 桌面无变化（`WAIT_TIMEOUT` 或只有指针更新）时立即返回 `None`，交给上层当作「静止」。
/// `staging_cache` 为 `Some` 时按 `(width, height, format)` 复用 CPU 读回 staging 纹理。
pub(super) fn acquire(
    out: &HdrOutput,
    dup: &IDXGIOutputDuplication,
    need_frame: bool,
    staging_cache: Option<&mut StagingCache>,
) -> Result<Option<Frame>, GrabError> {
    let timing = std::env::var_os("LOUPE_TIMING").is_some();
    let t_all = std::time::Instant::now();
    unsafe {
        let timeout = if need_frame {
            ACQUIRE_TIMEOUT_MS
        } else {
            IDLE_ACQUIRE_TIMEOUT_MS
        };
        let mut attempts = 0;
        let resource: IDXGIResource = loop {
            if attempts >= MAX_ACQUIRE_ATTEMPTS || (need_frame && t_all.elapsed() >= FIRST_FRAME_DEADLINE) {
                return Ok(None);
            }
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            match dup.AcquireNextFrame(timeout, &mut info, &mut res) {
                Ok(()) => {
                    if info.LastPresentTime != 0 {
                        if let Some(resource) = res {
                            break resource;
                        }
                        let _ = dup.ReleaseFrame();
                        return Err(GrabError::Other("桌面资源为空".into()));
                    }
                    // 只有指针更新，内容未定义：丢弃。
                    let _ = dup.ReleaseFrame();
                    if !need_frame {
                        return Ok(None);
                    }
                    attempts += 1;
                }
                Err(e) if e.code().0 == DXGI_ERROR_WAIT_TIMEOUT => {
                    if !need_frame {
                        return Ok(None);
                    }
                    attempts += 1;
                }
                Err(e)
                    if matches!(
                        e.code().0,
                        DXGI_ERROR_ACCESS_LOST | DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET
                    ) =>
                {
                    return Err(GrabError::Lost);
                }
                Err(e) => return Err(GrabError::Other(format!("AcquireNextFrame 失败：{e}"))),
            }
        };

        let frame_guard = FrameGuard { dup };
        let texture: ID3D11Texture2D = resource
            .cast()
            .map_err(|e| GrabError::Other(format!("取纹理失败：{e}")))?;
        let mut desc = Default::default();
        texture.GetDesc(&mut desc);

        // staging 纹理：GPU 侧可见资源不能直接 Map，必须先 CopyResource 到 CPU 可读副本；
        // 复用会话按 `(w, h, format)` 缓存避免逐帧重建。
        let mut one_shot = StagingCache::default();
        let cache = staging_cache.unwrap_or(&mut one_shot);
        let crop = source_box(out, desc.Width, desc.Height)?;
        let (w, h) = (crop.right - crop.left, crop.bottom - crop.top);
        let key = (w, h, desc.Format.0);
        let map_d3d_err = |e: windows::core::Error, op: &str| -> GrabError {
            if matches!(
                e.code().0,
                DXGI_ERROR_ACCESS_LOST | DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET
            ) {
                GrabError::Lost
            } else {
                GrabError::Other(format!("{op}失败：{e}"))
            }
        };
        let staging = cache.get_or_create(key, || {
            let mut staging_desc = desc;
            staging_desc.Width = w;
            staging_desc.Height = h;
            staging_desc.Usage = D3D11_USAGE_STAGING;
            staging_desc.BindFlags = 0;
            staging_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            staging_desc.MiscFlags = 0;
            let mut tex: Option<ID3D11Texture2D> = None;
            out.device
                .CreateTexture2D(&staging_desc, None, Some(&mut tex))
                .map_err(|e| map_d3d_err(e, "CreateTexture2D（staging）"))?;
            tex.ok_or_else(|| GrabError::Other("staging 纹理为空".into()))
        })?;
        out.context
            .CopySubresourceRegion(staging, 0, 0, 0, 0, &texture, 0, Some(&crop));
        // 帧内容已拷入 staging，释放桌面帧（guard 负责配对，此处显式释放）。
        drop(frame_guard);

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        out.context
            .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|e| map_d3d_err(e, "Map"))?;
        let pitch = mapped.RowPitch as usize;
        let len = pitch * h as usize;
        let data = std::slice::from_raw_parts(mapped.pData as *const u8, len);
        let is_fp16 = desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;

        let rgba = if is_fp16 {
            let t = std::time::Instant::now();
            let v = tonemap_with(data, pitch, w, h, &out.lut);
            if timing {
                eprintln!("[loupe] HDR 色调映射 {:?}", t.elapsed());
            }
            v
        } else {
            bgra_to_rgba(data, pitch, w, h)
        };
        out.context.Unmap(staging, 0);
        if timing {
            eprintln!("[loupe] HDR 抓帧总耗时 {:?}", t_all.elapsed());
        }

        Ok(Some(orient(
            Frame {
                width: w,
                height: h,
                rgba,
            },
            out.rotation,
        )))
    }
}

/// 一次性抓一帧（单次截图用）：现建会话 → 取帧 → 释放会话。
///
/// 长截图请改用 `super::session::HdrRegionSession` 复用会话，避免每帧重建 DXGI 引起驱动泄漏。
pub fn grab_frame(out: &HdrOutput) -> Result<Frame, String> {
    let dup = open_duplication(out)?;
    match acquire(out, &dup, true, None) {
        Ok(Some(f)) => Ok(f),
        Ok(None) => Err("桌面复制连续取不到有效帧".into()),
        Err(GrabError::Lost) => Err("桌面复制会话失效".into()),
        Err(GrabError::Other(e)) => Err(e),
    }
}

// Desktop Duplication 的纹理始终按显示器未旋转的方向存储。
fn source_box(out: &HdrOutput, w: u32, h: u32) -> Result<D3D11_BOX, GrabError> {
    use windows::Win32::Graphics::Dxgi::Common::*;
    let (l, t, r, b) = (
        out.area.left - out.rect.left,
        out.area.top - out.rect.top,
        out.area.right - out.rect.left,
        out.area.bottom - out.rect.top,
    );
    let (dw, dh) = if matches!(out.rotation, DXGI_MODE_ROTATION_ROTATE90 | DXGI_MODE_ROTATION_ROTATE270) {
        (h, w)
    } else {
        (w, h)
    };
    if l < 0
        || t < 0
        || r <= l
        || b <= t
        || r as u32 > dw
        || b as u32 > dh
        || (out.rect.right - out.rect.left, out.rect.bottom - out.rect.top) != (dw as i32, dh as i32)
    {
        return Err(GrabError::Lost);
    }
    let (l, t, r, b) = (l as u32, t as u32, r as u32, b as u32);
    let (left, top, right, bottom) = match out.rotation {
        DXGI_MODE_ROTATION_ROTATE90 => (t, h - r, b, h - l),
        DXGI_MODE_ROTATION_ROTATE180 => (w - r, h - b, w - l, h - t),
        DXGI_MODE_ROTATION_ROTATE270 => (w - b, l, w - t, r),
        _ => (l, t, r, b),
    };
    Ok(D3D11_BOX {
        left,
        top,
        right,
        bottom,
        front: 0,
        back: 1,
    })
}

fn orient(frame: Frame, rotation: windows::Win32::Graphics::Dxgi::Common::DXGI_MODE_ROTATION) -> Frame {
    use windows::Win32::Graphics::Dxgi::Common::*;
    let (w, h) = (frame.width, frame.height);
    let (width, height) = match rotation {
        DXGI_MODE_ROTATION_ROTATE90 | DXGI_MODE_ROTATION_ROTATE270 => (h, w),
        DXGI_MODE_ROTATION_ROTATE180 => (w, h),
        _ => return frame,
    };
    let mut rgba = vec![0; frame.rgba.len()];
    for y in 0..h {
        for x in 0..w {
            let (u, v) = match rotation {
                DXGI_MODE_ROTATION_ROTATE90 => (h - 1 - y, x),
                DXGI_MODE_ROTATION_ROTATE180 => (w - 1 - x, h - 1 - y),
                _ => (y, w - 1 - x),
            };
            let src = (y * w + x) as usize * 4;
            let dst = (v * width + u) as usize * 4;
            rgba[dst..dst + 4].copy_from_slice(&frame.rgba[src..src + 4]);
        }
    }
    Frame { width, height, rgba }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staging_slot_reuses_matching_key_and_recreates_on_size_or_format_change() {
        let mut slot: StagingSlot<u32> = StagingSlot::default();
        let created = std::cell::Cell::new(0u32);
        let next = || -> Result<u32, &'static str> {
            let v = created.get() + 1;
            created.set(v);
            Ok(v)
        };

        assert_eq!(*slot.get_or_create((1920, 1080, 10), next).unwrap(), 1);
        assert_eq!(*slot.get_or_create((1920, 1080, 10), next).unwrap(), 1);
        assert_eq!(created.get(), 1, "相同尺寸与格式必须复用既有 staging 纹理");

        // 尺寸变化触发重建
        assert_eq!(*slot.get_or_create((2560, 1440, 10), next).unwrap(), 2);
        assert_eq!(created.get(), 2);

        // 格式变化触发重建
        assert_eq!(*slot.get_or_create((2560, 1440, 87), next).unwrap(), 3);
        assert_eq!(created.get(), 3);

        // 创建失败不覆盖既有缓存键，下次仍会重试创建
        let err = slot.get_or_create((3840, 2160, 10), || Err::<u32, _>("oom"));
        assert!(err.is_err());
        assert_eq!(*slot.get_or_create((3840, 2160, 10), next).unwrap(), 4);
        assert_eq!(created.get(), 4);
    }
}
