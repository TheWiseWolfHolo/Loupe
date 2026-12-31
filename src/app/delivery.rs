// SPDX-License-Identifier: GPL-3.0-only
//! 同进程窗口间只传票号，实际数据随同一次操作移动，投递失败时释放载荷。
use crate::editor::Object;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use tiny_skia::Pixmap;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, PostMessageW};

pub(crate) enum Delivery {
    Pin {
        pixels: Pixmap,
        origin: (i32, i32),
        objects: Vec<Object>,
        ocr: bool,
        private: bool,
        source: Option<crate::pin::Source>,
        completion: Option<crate::overlay::Completion>,
    },
    Edit {
        target: usize,
        base: Pixmap,
        objects: Vec<Object>,
    },
    Area {
        pixels: Pixmap,
        origin: (i32, i32),
        edit: bool,
    },
    Copied(u32, u32),
    Text(String),
    Saved(PathBuf),
    Drag {
        action: super::gmouse::Action,
        area: (i32, i32, u32, u32),
    },
}

static MAILBOX: Mutex<Vec<(usize, Delivery)>> = Mutex::new(Vec::new());
static NEXT: AtomicUsize = AtomicUsize::new(1);

fn take(id: usize) -> Option<Delivery> {
    let mut items = MAILBOX.lock().unwrap_or_else(|e| e.into_inner());
    let index = items.iter().position(|item| item.0 == id)?;
    Some(items.swap_remove(index).1)
}

pub(crate) fn post(hwnd: HWND, item: Delivery) -> Result<(), String> {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    MAILBOX.lock().unwrap_or_else(|e| e.into_inner()).push((id, item));
    if let Err(e) = unsafe { PostMessageW(Some(hwnd), super::WM_DELIVERY, WPARAM(id), LPARAM(0)) } {
        take(id);
        return Err(format!("无法通知主窗口。{e}"));
    }
    Ok(())
}

pub(crate) fn pin(hwnd: HWND, pixels: Pixmap, origin: (i32, i32), ocr: bool) {
    if let Err(e) = post(
        hwnd,
        Delivery::Pin {
            pixels,
            origin,
            objects: Vec::new(),
            ocr,
            private: false,
            source: None,
            completion: None,
        },
    ) {
        super::message_box(None, &e, MB_OK | MB_ICONERROR);
    }
}

impl super::App {
    pub(super) fn receive_delivery(&mut self, id: usize) {
        let Some(item) = take(id) else { return };
        match item {
            Delivery::Pin {
                pixels,
                origin,
                objects,
                ocr,
                private,
                source,
                completion,
            } => {
                match crate::pin::create_document(
                    pixels,
                    objects,
                    self.hinstance,
                    self.config.pin_position,
                    Some(origin),
                    self.config.pin_border,
                    if ocr {
                        crate::pin::Recognition::Interactive
                    } else {
                        crate::pin::Recognition::Quiet
                    },
                    private,
                ) {
                    Ok(hwnd) => {
                        crate::pin::bind_source(hwnd, source);
                        self.arm_ocr_idle_timer();
                        if let Some(c) = completion {
                            c.finish(Ok(None));
                        }
                    }
                    Err(e) => {
                        if let Some(c) = completion {
                            c.finish(Err(format!("无法贴图。{e}")));
                        } else {
                            super::message_box(None, &e, MB_OK | MB_ICONERROR);
                        }
                    }
                }
            }
            Delivery::Edit { target, base, objects } => {
                let hwnd = HWND(target as *mut _);
                if self.pin_edit_target == Some(hwnd) {
                    self.pin_edit_target = None;
                    crate::pin::apply_edit_with_doc(hwnd, base, objects);
                }
            }
            Delivery::Area {
                pixels,
                origin,
                edit: true,
            } => self.start_pixmap_edit(pixels, Some(origin)),
            Delivery::Area {
                pixels,
                origin,
                edit: false,
            } => {
                match crate::pin::create(
                    pixels,
                    self.hinstance,
                    crate::settings::PinPosition::Original,
                    Some(origin),
                    self.config.pin_border,
                ) {
                    Ok(_) => self.arm_ocr_idle_timer(),
                    Err(e) => super::message_box(Some(self.hwnd), &e, MB_OK | MB_ICONERROR),
                }
            }
            Delivery::Copied(w, h) => self.balloon("自定义截图", &format!("已截取 {w}×{h} 并复制到剪贴板")),
            Delivery::Text(text) => {
                crate::pin::pin_text(&text, self.hinstance, self.config.pin_position, self.config.pin_border);
            }
            Delivery::Saved(path) => {
                let palette = crate::theme::palette(crate::theme::resolve(self.config.theme));
                super::cloud_pill::show_saved(self.hwnd, path, palette);
            }
            Delivery::Drag { action, area } => self.global_shot(action, area),
        }
    }
}
