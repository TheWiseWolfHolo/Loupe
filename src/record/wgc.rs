// SPDX-License-Identifier: GPL-3.0-only
//! 录屏的 Windows Graphics Capture 后端。单屏 SDR 优先使用显示器采集并在 GPU 上裁剪。

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat};
use windows::Win32::Foundation::{HANDLE, HMODULE, RECT, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONULL, MONITORINFOEXW, MonitorFromRect,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::core::{IInspectable, Interface, factory};

use crate::capture::{RegionCapture, hdr_display::active_display_states};

type Viewport = (i32, i32, u32, u32);
const POOL_SIZE: i32 = 2;

pub(super) struct RecorderCapture {
    source: Source,
    viewport: Viewport,
}

enum Source {
    Wgc(Box<WgcCapture>),
    Region(RegionCapture),
}

impl RecorderCapture {
    pub(super) fn new(viewport: Viewport) -> Result<Self, String> {
        if let Some((monitor, crop)) = sdr_monitor(viewport) {
            match WgcCapture::open(monitor, crop) {
                Ok(capture) => {
                    return Ok(Self {
                        source: Source::Wgc(Box::new(capture)),
                        viewport,
                    });
                }
                Err(e) => eprintln!("[loupe] WGC 初始化失败，使用区域抓屏：{e}"),
            }
        }
        Self::region(viewport)
    }

    fn region(viewport: Viewport) -> Result<Self, String> {
        let (x, y, w, h) = viewport;
        let source = Source::Region(RegionCapture::new(x, y, w, h)?);
        Ok(Self { source, viewport })
    }

    pub(super) fn backend(&self) -> &'static str {
        match &self.source {
            Source::Wgc(_) => "wgc",
            Source::Region(capture) if capture.uses_hdr() => "dda",
            Source::Region(_) => "bitblt",
        }
    }

    pub(super) fn grab(&mut self) -> Result<Vec<u8>, String> {
        if let Source::Wgc(capture) = &mut self.source {
            match capture.grab() {
                Ok(frame) => return Ok(frame.to_vec()),
                Err(e) => {
                    eprintln!("[loupe] WGC 抓帧失败，切换至区域抓屏：{e}");
                    *self = Self::region(self.viewport)?;
                }
            }
        }
        let Source::Region(capture) = &mut self.source else {
            unreachable!()
        };
        let mut frame = capture.grab()?.to_vec();
        for pixel in frame.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        Ok(frame)
    }
}

fn sdr_monitor((x, y, w, h): Viewport) -> Option<(HMONITOR, D3D11_BOX)> {
    let selection = RECT {
        left: x,
        top: y,
        right: x.checked_add(i32::try_from(w).ok()?)?,
        bottom: y.checked_add(i32::try_from(h).ok()?)?,
    };
    let monitor = unsafe { MonitorFromRect(&selection, MONITOR_DEFAULTTONULL) };
    if monitor.is_invalid() {
        return None;
    }
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if !unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) }.as_bool() {
        return None;
    }
    let crop = monitor_crop(selection, info.monitorInfo.rcMonitor)?;
    let name_len = info
        .szDevice
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(info.szDevice.len());
    let device = String::from_utf16_lossy(&info.szDevice[..name_len]);
    let state = active_display_states()
        .into_iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(&device))?
        .1;
    (!state.hdr_enabled).then_some((monitor, crop))
}

fn monitor_crop(selection: RECT, monitor: RECT) -> Option<D3D11_BOX> {
    if selection.left < monitor.left
        || selection.top < monitor.top
        || selection.right > monitor.right
        || selection.bottom > monitor.bottom
        || selection.left >= selection.right
        || selection.top >= selection.bottom
    {
        return None;
    }
    Some(D3D11_BOX {
        left: (selection.left - monitor.left) as u32,
        top: (selection.top - monitor.top) as u32,
        front: 0,
        right: (selection.right - monitor.left) as u32,
        bottom: (selection.bottom - monitor.top) as u32,
        back: 1,
    })
}

struct Apartment;

impl Apartment {
    fn initialize() -> Result<Self, String> {
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(|e| format!("初始化 Windows Runtime 失败：{e}"))?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

struct WgcCapture {
    item: GraphicsCaptureItem,
    closed: Arc<AtomicBool>,
    closed_token: i64,
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    context: ID3D11DeviceContext,
    staging: ID3D11Texture2D,
    crop: D3D11_BOX,
    current: Vec<u8>,
    _apartment: Apartment,
}

impl WgcCapture {
    fn open(monitor: HMONITOR, crop: D3D11_BOX) -> Result<Self, String> {
        let apartment = Apartment::initialize()?;
        if !GraphicsCaptureSession::IsSupported().map_err(wgc_error)? {
            return Err("系统不支持 Windows Graphics Capture".into());
        }
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(wgc_error)?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(monitor) }.map_err(wgc_error)?;
        let size = item.Size().map_err(wgc_error)?;
        if i64::from(size.Width) < i64::from(crop.right) || i64::from(size.Height) < i64::from(crop.bottom) {
            return Err("采集显示器大小已改变".into());
        }
        let (device, context) = create_device()?;
        let dxgi_device: IDXGIDevice = device.cast().map_err(wgc_error)?;
        let runtime_device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }
            .and_then(|inspectable| inspectable.cast())
            .map_err(wgc_error)?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &runtime_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            POOL_SIZE,
            size,
        )
        .map_err(wgc_error)?;
        let session = pool.CreateCaptureSession(&item).map_err(wgc_error)?;
        // 按接口能力逐项降级：隐藏系统光标（IGraphicsCaptureSession2）与去黄框（IGraphicsCaptureSession3）
        // 在较老 Win10 或受限环境下可能失败，不应因此中止 WGC 采集。
        apply_optional_session_flags(
            || session.SetIsCursorCaptureEnabled(false),
            || session.SetIsBorderRequired(false),
        );

        let (width, height) = (crop.right - crop.left, crop.bottom - crop.top);
        let texture_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let mut staging = None;
        unsafe { device.CreateTexture2D(&texture_desc, None, Some(&mut staging)) }.map_err(wgc_error)?;
        let staging = staging.ok_or("WGC 未创建 CPU 读回纹理")?;
        let closed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&closed);
        let closed_handler = TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
            flag.store(true, Ordering::Release);
            Ok(())
        });
        let closed_token = item.Closed(&closed_handler).map_err(wgc_error)?;
        let mut capture = Self {
            item,
            closed,
            closed_token,
            session,
            pool,
            context,
            staging,
            crop,
            current: vec![0; width as usize * height as usize * 4],
            _apartment: apartment,
        };
        capture.start()?;
        Ok(capture)
    }

    fn start(&mut self) -> Result<(), String> {
        let first = unsafe { CreateEventW(None, false, false, None) }.map_err(wgc_error)?;
        let first = Arc::new(unsafe { OwnedHandle::from_raw_handle(first.0) });
        let signal = Arc::clone(&first);
        let handler = TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| unsafe {
            SetEvent(HANDLE(signal.as_raw_handle()))
        });
        let token = self.pool.FrameArrived(&handler).map_err(wgc_error)?;
        let result = self.session.StartCapture().map_err(wgc_error).and_then(|()| {
            if unsafe { WaitForSingleObject(HANDLE(first.as_raw_handle()), 750) } != WAIT_OBJECT_0 {
                return Err("等待 WGC 首帧超时".into());
            }
            let frame = self.latest()?.ok_or("WGC 未提供首帧")?;
            self.copy_frame(frame)
        });
        let removed = self.pool.RemoveFrameArrived(token).map_err(wgc_error);
        result.and(removed)
    }

    fn latest(&self) -> Result<Option<Direct3D11CaptureFrame>, String> {
        let mut newest: Option<Direct3D11CaptureFrame> = None;
        for _ in 0..POOL_SIZE {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    if let Some(old) = newest.replace(frame) {
                        old.Close().map_err(wgc_error)?;
                    }
                }
                // windows-rs 将有效的 null 帧转换成空错误。表示桌面暂时没有新帧。
                Err(e) if e.code() == windows::core::Error::empty().code() => break,
                Err(e) => return Err(wgc_error(e)),
            }
        }
        Ok(newest)
    }

    fn grab(&mut self) -> Result<&[u8], String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("WGC 采集的显示器已关闭".into());
        }
        if let Some(frame) = self.latest()? {
            self.copy_frame(frame)?;
        }
        Ok(&self.current)
    }

    fn copy_frame(&mut self, frame: Direct3D11CaptureFrame) -> Result<(), String> {
        let content = frame.ContentSize().map_err(wgc_error)?;
        if i64::from(content.Width) < i64::from(self.crop.right)
            || i64::from(content.Height) < i64::from(self.crop.bottom)
        {
            return Err("桌面大小已改变，无法继续裁取原录屏区域".into());
        }
        let src: IDirect3DDxgiInterfaceAccess =
            frame.Surface().and_then(|surface| surface.cast()).map_err(wgc_error)?;
        let texture: ID3D11Texture2D = unsafe { src.GetInterface() }.map_err(wgc_error)?;
        unsafe {
            self.context
                .CopySubresourceRegion(&self.staging, 0, 0, 0, 0, &texture, 0, Some(&self.crop))
        };
        frame.Close().map_err(wgc_error)?;

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { self.context.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.map_err(wgc_error)?;
        let pitch = mapped.RowPitch as usize;
        let row_bytes = (self.crop.right - self.crop.left) as usize * 4;
        let rows = (self.crop.bottom - self.crop.top) as usize;
        let result = if mapped.pData.is_null() || pitch < row_bytes {
            Err("WGC 返回无效的读回纹理".into())
        } else {
            // 读回只覆盖选区，将 BGRA 转成带不透明 alpha 的 RGBA。
            let src = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), pitch * (rows - 1) + row_bytes) };
            copy_opaque_rgba(src, pitch, &mut self.current, row_bytes);
            Ok(())
        };
        unsafe { self.context.Unmap(&self.staging, 0) };
        result
    }
}

impl Drop for WgcCapture {
    fn drop(&mut self) {
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let mut device = None;
    let mut context = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(wgc_error)?;
    let (device, context) = device.zip(context).ok_or("WGC 未创建 D3D11 设备")?;
    let multithread: ID3D11Multithread = context.cast().map_err(wgc_error)?;
    // FreeThreaded 帧池和本线程使用同一 D3D11 设备。
    let _ = unsafe { multithread.SetMultithreadProtected(true) };
    Ok((device, context))
}

fn copy_opaque_rgba(src: &[u8], pitch: usize, dst: &mut [u8], row_bytes: usize) {
    for (y, dst_row) in dst.chunks_exact_mut(row_bytes).enumerate() {
        let start = y * pitch;
        let src_row = &src[start..start + row_bytes];
        for (src, dst) in src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<4>().0) {
            *dst = [src[2], src[1], src[0], 255];
        }
    }
}

fn apply_optional_session_flags<E: std::fmt::Display>(
    disable_cursor: impl FnOnce() -> Result<(), E>,
    disable_border: impl FnOnce() -> Result<(), E>,
) -> (bool, bool) {
    let cursor_hidden = match disable_cursor() {
        Ok(()) => true,
        Err(e) => {
            eprintln!("[loupe] WGC 隐藏系统光标失败，继续采集：{e}");
            false
        }
    };
    let border_hidden = disable_border().is_ok();
    (cursor_hidden, border_hidden)
}

fn wgc_error(error: windows::core::Error) -> String {
    format!("Windows Graphics Capture：{error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_crop_matches_negative_origin_and_rejects_spanning_regions() {
        let monitor = RECT {
            left: -1920,
            top: -100,
            right: 0,
            bottom: 980,
        };
        let inside = RECT {
            left: -1800,
            top: -100,
            right: -900,
            bottom: 500,
        };
        let crop = monitor_crop(inside, monitor).unwrap();
        assert_eq!((crop.left, crop.top, crop.right, crop.bottom), (120, 0, 1020, 600));
        assert!(monitor_crop(RECT { right: 50, ..inside }, monitor).is_none());
    }

    #[test]
    fn readback_removes_row_padding_and_normalizes_alpha() {
        let src = [3, 2, 1, 0, 6, 5, 4, 255, 4, 4, 4, 4, 9, 8, 7, 5, 12, 11, 10, 0];
        let mut dst = [0; 16];
        copy_opaque_rgba(&src, 12, &mut dst, 8);
        assert_eq!(dst, [1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255]);
    }

    #[test]
    fn optional_session_flags_degrade_gracefully_per_interface() {
        assert_eq!(
            apply_optional_session_flags(|| Ok::<(), &str>(()), || Ok::<(), &str>(())),
            (true, true)
        );
        assert_eq!(
            apply_optional_session_flags(|| Err::<(), &str>("E_NOINTERFACE"), || Ok::<(), &str>(())),
            (false, true)
        );
        assert_eq!(
            apply_optional_session_flags(|| Ok::<(), &str>(()), || Err::<(), &str>("E_NOINTERFACE")),
            (true, false)
        );
        assert_eq!(
            apply_optional_session_flags(|| Err::<(), &str>("E_NOINTERFACE"), || Err::<(), &str>("E_NOINTERFACE")),
            (false, false)
        );
    }
}
