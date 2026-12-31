// SPDX-License-Identifier: GPL-3.0-only
//! 在用户下达操作时记录剪贴板版本，编码结束后再核对发布资格。
use std::mem::size_of;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use tiny_skia::Pixmap;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows::core::w;

static OWNER: AtomicUsize = AtomicUsize::new(0);
static LATEST: AtomicU64 = AtomicU64::new(0);
/// 进程内剪贴板互斥锁：防止贴图/覆盖层多线程并发 `OpenClipboard` 互撞。
static CLIPBOARD_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn set_owner(hwnd: HWND) {
    OWNER.store(hwnd.0 as usize, Ordering::Release);
}

/// 进程内串行化并带短暂退避重试地打开系统剪贴板（最多重试 6 次，兼容系统剪贴板历史 / 其他程序瞬时占用）。
pub(crate) struct ClipboardSession {
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl ClipboardSession {
    pub(crate) fn open(owner: Option<HWND>) -> Result<Self, String> {
        let guard = CLIPBOARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut last_err = String::new();
        for attempt in 0..6 {
            match unsafe { OpenClipboard(owner) } {
                Ok(()) => return Ok(Self { _guard: guard }),
                Err(e) => {
                    last_err = e.to_string();
                    if attempt < 5 {
                        std::thread::sleep(Duration::from_millis(15));
                    }
                }
            }
        }
        Err(format!("剪贴板忙。{last_err}"))
    }
}

impl Drop for ClipboardSession {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

struct Block(u32, HGLOBAL);

impl Block {
    fn new(format: u32, bytes: &[u8]) -> Result<Self, String> {
        Self::fill(format, bytes.len(), |dest| dest.copy_from_slice(bytes))
    }

    fn fill(format: u32, len: usize, write: impl FnOnce(&mut [u8])) -> Result<Self, String> {
        if format == 0 {
            return Err("剪贴板格式注册失败".into());
        }
        unsafe {
            let block = Self(
                format,
                GlobalAlloc(GMEM_MOVEABLE | windows::Win32::System::Memory::GMEM_ZEROINIT, len)
                    .map_err(|e| e.to_string())?,
            );
            let ptr = GlobalLock(block.1);
            if ptr.is_null() {
                return Err("无法锁定剪贴板缓冲".into());
            }
            write(std::slice::from_raw_parts_mut(ptr.cast::<u8>(), len));
            let _ = GlobalUnlock(block.1);
            Ok(block)
        }
    }

    fn publish(self) -> Result<(), String> {
        unsafe { SetClipboardData(self.0, Some(HANDLE(self.1.0))) }
            .map_err(|e| format!("写入剪贴板格式 {} 失败。{e}", self.0))?;
        std::mem::forget(self); // 系统已接管句柄
        Ok(())
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        unsafe {
            let _ = GlobalFree(Some(self.1));
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CopyTicket {
    id: u64,
    seq: u32,
    private: bool,
}

impl CopyTicket {
    pub(crate) fn begin(private: bool) -> Self {
        Self {
            id: LATEST.fetch_add(1, Ordering::AcqRel) + 1,
            seq: unsafe { GetClipboardSequenceNumber() },
            private,
        }
    }

    pub(crate) fn observe(private: bool) -> Self {
        Self {
            id: LATEST.load(Ordering::Acquire),
            seq: unsafe { GetClipboardSequenceNumber() },
            private,
        }
    }

    pub(crate) fn with_privacy(mut self, private: bool) -> Self {
        self.private |= private;
        self
    }

    /// 区分「已被本进程更新的复制接管」与「剪贴板被外部程序改写」：
    /// 前者静默让路返回 `Ok(())`；后者返回明确错误，避免私密截图在未真正写入时被误当成功关闭。
    fn check_status(&self) -> Result<bool, String> {
        if LATEST.load(Ordering::Acquire) != self.id {
            return Ok(false);
        }
        if unsafe { GetClipboardSequenceNumber() } != self.seq {
            return Err("剪贴板已被其他程序更新，已保留新内容未覆盖".into());
        }
        Ok(true)
    }

    fn publish(self, mut blocks: Vec<Block>, origin: Option<(i32, i32)>) -> Result<(), String> {
        if !self.check_status()? {
            return Ok(());
        }
        if self.private {
            let marker = unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
            blocks.insert(0, Block::new(marker, &1u32.to_le_bytes())?);
        }
        let owner = HWND(OWNER.load(Ordering::Acquire) as *mut _);
        let temporary;
        let hwnd = if owner.0.is_null() {
            use windows::Win32::UI::WindowsAndMessaging::*;
            struct Temporary(HWND);
            impl Drop for Temporary {
                fn drop(&mut self) {
                    unsafe {
                        let _ = DestroyWindow(self.0);
                    }
                }
            }
            temporary = Temporary(
                unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        w!("STATIC"),
                        w!(""),
                        WINDOW_STYLE::default(),
                        0,
                        0,
                        0,
                        0,
                        Some(HWND_MESSAGE),
                        None,
                        None,
                        None,
                    )
                }
                .map_err(|e| e.to_string())?,
            );
            temporary.0
        } else {
            owner
        };
        let _open = ClipboardSession::open(Some(hwnd))?;
        if !self.check_status()? {
            return Ok(());
        }
        unsafe { EmptyClipboard() }.map_err(|e| format!("无法清空剪贴板。{e}"))?;
        for block in blocks {
            block.publish()?;
        }
        if let Some((x, y)) = origin {
            crate::pin::remember_copy_origin(x, y);
        }
        Ok(())
    }

    pub(crate) fn text(self, text: &str) -> Result<(), String> {
        let units = super::text_units(text);
        let data =
            unsafe { std::slice::from_raw_parts(units.as_ptr().cast::<u8>(), std::mem::size_of_val(units.as_slice())) };
        self.publish(vec![Block::new(CF_UNICODETEXT.0 as u32, data)?], None)
    }

    pub(crate) fn files(self, payload: &[u8]) -> Result<(), String> {
        let effect = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) };
        self.publish(
            vec![
                Block::new(CF_HDROP.0 as u32, payload)?,
                Block::new(effect, &1u32.to_le_bytes())?,
            ],
            None,
        )
    }

    pub(crate) fn image(self, pm: &Pixmap, origin: Option<(i32, i32)>) -> Result<(), String> {
        self.image_with_png(pm, &crate::output::encode_png(pm)?, origin)
    }

    pub(crate) fn image_with_png(self, pm: &Pixmap, png: &[u8], origin: Option<(i32, i32)>) -> Result<(), String> {
        let format = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        let png = Block::new(format, png)?;
        let stride = pm.width() as usize * 4;
        let header = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: pm.width() as i32,
            biHeight: pm.height() as i32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: u32::try_from(pm.data().len()).map_err(|_| "图片超过 DIB 容量")?,
            ..Default::default()
        };
        // 保留正高度、白底、不透明 BGRA，兼容仅读 CF_DIB 的客户端。
        let dib = Block::fill(
            CF_DIB.0 as u32,
            size_of::<BITMAPINFOHEADER>() + pm.data().len(),
            |dst| {
                let (info, pixels) = dst.split_at_mut(size_of::<BITMAPINFOHEADER>());
                unsafe {
                    std::ptr::write_unaligned(info.as_mut_ptr().cast::<BITMAPINFOHEADER>(), header);
                }
                for (row, out) in pm.data().rchunks_exact(stride).zip(pixels.chunks_exact_mut(stride)) {
                    for (src, dst) in row.as_chunks::<4>().0.iter().zip(out.as_chunks_mut::<4>().0) {
                        *dst = crate::output::dib_pixel(*src);
                    }
                }
            },
        )?;
        self.publish(vec![png, dib], origin)
    }
}
