// SPDX-License-Identifier: GPL-3.0-only
//! 双贴图 A/B 卷帘滑块对比窗口（Claude Editorial 风格）：
//! 把两张贴图叠放在同一画布内，拖动或悬停移动陶土垂直分割线即可实时对比前后差异；
//! 支持 `Tab` 互换 A/B、`Ctrl+C` 复制当前对比图、滚轮缩放、`T` 置顶与 `Esc`/`Ctrl+W` 关闭。

use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, DeleteDC, DeleteObject, HBITMAP, HDC};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::editor::Point as FPoint;
use crate::overlay::geometry::SelRect;
use crate::overlay::shape::rounded_rect;
use crate::render::text::{self as dwrite, FontSpec};

use super::dib::create_dib;
use super::scale;

const COMPARE_CLASS: PCWSTR = w!("loupe.pin.compare");
const HEADER_H: u32 = 30;
const PAD: u32 = 8;

mod original;
pub(super) fn choose_other(hwnd: HWND) -> Result<Option<HWND>, String> {
    use crate::app::popmenu::{Item, popup};
    let list: Vec<_> = super::pins()
        .clone()
        .into_iter()
        .rev()
        .map(|h| HWND(h as *mut _))
        .filter(|&h| h != hwnd && unsafe { IsWindowVisible(h).as_bool() })
        .collect();
    if list.is_empty() {
        return Err("需要另一张可见贴图".into());
    }
    if list.len() == 1 {
        return Ok(list.first().copied());
    }
    let items = list
        .iter()
        .enumerate()
        .filter_map(|(i, &h)| {
            let p = unsafe { super::dib::pin_from(h) }?;
            let (x, y, _, _) = p.content_screen_rect();
            Some(Item::owned(
                i + 1,
                format!("{} · {} × {}  ({x}, {y})", p.group, p.raw.width(), p.raw.height()),
            ))
        })
        .collect();
    Ok(popup(hwnd, items, super::theme_palette()).and_then(|id| list.get(id.checked_sub(1)?).copied()))
}
struct CompareWindow {
    source: original::Pair,
    hwnd: HWND,
    img_a: Pixmap,
    img_b: Pixmap,
    swapped: bool,
    split: f32,
    topmost: bool,
    dragging_window: bool,
    dragging_slider: bool,
    drag_cursor: (i32, i32),
    win_origin: (i32, i32),
    mem_dc: HDC,
    dib_bmp: HBITMAP,
    dib_bits: *mut u8,
    win_w: u32,
    win_h: u32,
}

impl Drop for CompareWindow {
    fn drop(&mut self) {
        unsafe {
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
            }
            if !self.dib_bmp.0.is_null() {
                let _ = DeleteObject(self.dib_bmp.into());
            }
        }
    }
}

/// 将两张直通 RGBA 图对齐到共享对比画布尺寸（最大宽高，上限 1200×800 等比缩放）。
pub(super) fn prepare_pair(a: &Pixmap, b: &Pixmap) -> Option<(Pixmap, Pixmap)> {
    let raw_w = a.width().max(b.width()).max(1);
    let raw_h = a.height().max(b.height()).max(1);
    let k = (1200.0 / raw_w as f32).min(800.0 / raw_h as f32).min(1.0);
    let cw = ((raw_w as f32 * k).round() as u32).clamp(160, 1200);
    let ch = ((raw_h as f32 * k).round() as u32).clamp(120, 800);
    Some((fit_centered(a, cw, ch, k)?, fit_centered(b, cw, ch, k)?))
}

fn fit_centered(src: &Pixmap, cw: u32, ch: u32, k: f32) -> Option<Pixmap> {
    let mut out = Pixmap::new(cw, ch)?;
    out.fill(tiny_skia::Color::from_rgba8(30, 30, 28, 255));

    let dw = (src.width() as f32 * k).round().max(1.0);
    let dh = (src.height() as f32 * k).round().max(1.0);
    let ox = ((cw as f32 - dw) * 0.5).floor();
    let oy = ((ch as f32 - dh) * 0.5).floor();
    let premul = Pixmap::from_vec(
        scale::premultiply_rgba(src.data()),
        tiny_skia::IntSize::from_wh(src.width(), src.height())?,
    )?;
    let paint = tiny_skia::PixmapPaint {
        quality: tiny_skia::FilterQuality::Bilinear,
        ..Default::default()
    };
    let tr = Transform::from_scale(k, k).post_translate(ox, oy);
    out.draw_pixmap(0, 0, premul.as_ref(), &paint, tr, None);
    Some(out)
}

/// 合成纯内容区域的 A/B 分割图（左侧 A，右侧 B，带垂直分割线与手柄）。
pub(super) fn render_split_canvas(a: &Pixmap, b: &Pixmap, split: f32, p: &crate::theme::Palette) -> Option<Pixmap> {
    let (w, h) = (a.width(), a.height());
    if w == 0 || h == 0 || b.width() != w || b.height() != h {
        return None;
    }
    let split = split.clamp(0.0, 1.0);
    let split_x = ((w as f32) * split).round().clamp(0.0, w as f32) as u32;
    let mut out = Pixmap::new(w, h)?;
    let stride = w as usize * 4;
    let da = a.data();
    let db = b.data();
    let dst = out.data_mut();
    let sx_bytes = split_x as usize * 4;
    for y in 0..h as usize {
        let row = y * stride;
        if sx_bytes > 0 {
            dst[row..row + sx_bytes].copy_from_slice(&da[row..row + sx_bytes]);
        }
        if sx_bytes < stride {
            dst[row + sx_bytes..row + stride].copy_from_slice(&db[row + sx_bytes..row + stride]);
        }
    }

    // 垂直陶土分割线 + 中央圆润抓手（◄ ►）
    let x = split_x as f32;
    let mut pb = PathBuilder::new();
    pb.move_to(x, 0.0);
    pb.line_to(x, h as f32);
    if let Some(path) = pb.finish() {
        let mut line_paint = Paint::default();
        line_paint.set_color_rgba8(p.accent[0], p.accent[1], p.accent[2], 245);
        let stroke = Stroke {
            width: 2.0,
            ..Default::default()
        };
        out.stroke_path(&path, &line_paint, &stroke, Transform::identity(), None);
    }

    let cy = h as f32 * 0.5;
    let knob_r = 14.0f32;
    let kx = x.clamp(knob_r + 2.0, (w as f32 - knob_r - 2.0).max(knob_r + 2.0));
    let mut kpb = PathBuilder::new();
    kpb.push_circle(kx, cy, knob_r);
    if let Some(kp) = kpb.finish() {
        let mut fill = Paint::default();
        fill.set_color_rgba8(250, 249, 245, 245);
        let mut ring = Paint::default();
        ring.set_color_rgba8(p.accent[0], p.accent[1], p.accent[2], 255);
        out.fill_path(&kp, &fill, FillRule::Winding, Transform::identity(), None);
        out.stroke_path(
            &kp,
            &ring,
            &Stroke {
                width: 1.8,
                ..Default::default()
            },
            Transform::identity(),
            None,
        );
    }
    let mut chev = PathBuilder::new();
    chev.move_to(kx - 4.0, cy - 3.8);
    chev.line_to(kx - 7.4, cy);
    chev.line_to(kx - 4.0, cy + 3.8);
    chev.move_to(kx + 4.0, cy - 3.8);
    chev.line_to(kx + 7.4, cy);
    chev.line_to(kx + 4.0, cy + 3.8);
    if let Some(cp) = chev.finish() {
        let mut ink = Paint::default();
        ink.set_color_rgba8(p.accent[0], p.accent[1], p.accent[2], 255);
        out.stroke_path(
            &cp,
            &ink,
            &Stroke {
                width: 1.6,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            },
            Transform::identity(),
            None,
        );
    }

    // 左右轻量角标
    let spec = FontSpec::ui_medium(11.0);
    for (label, left_side) in [("A · 原图", true), ("B · 对比", false)] {
        let (tw, th) = dwrite::measure(label, &spec);
        let pw = tw.ceil() as i32 + 16;
        let ph = th.ceil() as i32 + 8;
        let px = if left_side { 10 } else { (w as i32 - pw - 10).max(10) };
        let py = 10;
        rounded_rect(
            &mut out,
            SelRect {
                x: px,
                y: py,
                w: pw,
                h: ph,
            },
            6.0,
            [26, 25, 24, 198],
            Some([250, 249, 245, 48]),
        );
        dwrite::draw(
            &mut out,
            FPoint::new(px as f32 + 8.0, py as f32 + 4.0),
            label,
            &spec,
            [250, 249, 245, 245],
            Transform::identity(),
        );
    }
    Some(out)
}

/// 创建双贴图 A/B 卷帘滑块对比窗口。
pub fn open_compare(a: Pixmap, b: Pixmap, hinstance: HINSTANCE, private: bool) -> Result<HWND, String> {
    let (img_a, img_b) = prepare_pair(&a, &b).ok_or("对比图尺寸非法")?;
    let cw = img_a.width();
    let ch = img_a.height();
    let win_w = cw + PAD * 2;
    let win_h = ch + HEADER_H + PAD * 2;

    let (px, py) = super::place::resolve(
        crate::settings::PinPosition::Center,
        None,
        (win_w as i32, win_h as i32),
        0,
    );

    unsafe {
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(compare_wndproc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: COMPARE_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 && windows::Win32::Foundation::GetLastError().0 != 1410 {
            return Err("对比窗口类注册失败".into());
        }
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            COMPARE_CLASS,
            w!("Loupe 卷帘对比"),
            WS_POPUP,
            px,
            py,
            win_w as i32,
            win_h as i32,
            None,
            None,
            Some(hinstance),
            None,
        )
        .map_err(|e| format!("创建对比窗口失败：{e}"))?;

        if private && SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_err() {
            let _ = DestroyWindow(hwnd);
            return Err("无法保护私密对比窗口".into());
        }
        let (mem_dc, dib_bmp, dib_bits) = match create_dib(win_w, win_h) {
            Ok(dib) => dib,
            Err(e) => {
                let _ = DestroyWindow(hwnd);
                return Err(e);
            }
        };
        let win = CompareWindow {
            hwnd,
            source: original::Pair::new(a, b, private),
            img_a,
            img_b,
            swapped: false,
            split: 0.5,
            topmost: true,
            dragging_window: false,
            dragging_slider: false,
            drag_cursor: (0, 0),
            win_origin: (px, py),
            mem_dc,
            dib_bmp,
            dib_bits,
            win_w,
            win_h,
        };
        let ptr = Box::into_raw(Box::new(win));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        (&*ptr).redraw();
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), px, py, 0, 0, SWP_NOSIZE | SWP_SHOWWINDOW);
        Ok(hwnd)
    }
}

impl CompareWindow {
    fn pair(&self) -> (&Pixmap, &Pixmap) {
        if self.swapped {
            (&self.img_b, &self.img_a)
        } else {
            (&self.img_a, &self.img_b)
        }
    }

    fn redraw(&self) {
        let p = super::theme_palette();
        let Some(mut frame) = Pixmap::new(self.win_w, self.win_h) else {
            return;
        };
        // 外框 Claude Editorial 暖卡片
        rounded_rect(
            &mut frame,
            SelRect {
                x: 0,
                y: 0,
                w: self.win_w as i32,
                h: self.win_h as i32,
            },
            11.0,
            [p.bg[0], p.bg[1], p.bg[2], 252],
            Some(p.border),
        );
        // 顶栏标题与操作提示（拖顶栏移窗）
        let title_spec = FontSpec::ui_medium(12.5);
        let hint_spec = FontSpec::mono(11.0);
        let title = "A/B 卷帘对比";
        let hint = format!(
            "{}% · 1 原大 · 0 适应 · Tab 互换 · Ctrl+C 复制原尺寸",
            (self.split * 100.0).round() as u32
        );
        dwrite::draw(
            &mut frame,
            FPoint::new(PAD as f32 + 4.0, 9.0),
            title,
            &title_spec,
            p.text,
            Transform::identity(),
        );
        let (hw, _) = dwrite::measure(&hint, &hint_spec);
        dwrite::draw(
            &mut frame,
            FPoint::new((self.win_w as f32 - PAD as f32 - hw - 4.0).max(110.0), 10.0),
            &hint,
            &hint_spec,
            p.text_dim,
            Transform::identity(),
        );

        let (a, b) = self.pair();
        if let Some(split_img) = render_split_canvas(a, b, self.split, p) {
            frame.draw_pixmap(
                PAD as i32,
                (HEADER_H + PAD / 2) as i32,
                split_img.as_ref(),
                &tiny_skia::PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        }

        let bgra = scale::to_bgra_premul(&frame, 255);
        unsafe {
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), self.dib_bits, bgra.len());
            let mut r = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut r);
            let dst = POINT { x: r.left, y: r.top };
            let sz = SIZE {
                cx: self.win_w as i32,
                cy: self.win_h as i32,
            };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                self.hwnd,
                Some(self.mem_dc),
                Some(&dst),
                Some(&sz),
                Some(self.mem_dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }

    fn copy_composite(&self) {
        let ticket = crate::output::clipboard::CopyTicket::begin(self.source.private);
        let Some(pm) = self.source.split(self.swapped, self.split, self.img_a.width()) else {
            crate::app::message_box(Some(self.hwnd), "合成图尺寸过大，已保留对比窗口", MB_ICONERROR | MB_OK);
            return;
        };
        std::thread::spawn(move || {
            if let Err(e) = ticket.image(&pm, None) {
                crate::app::message_box(None, &e, MB_ICONERROR | MB_OK);
            }
        });
    }

    fn refresh_view(&mut self) {
        if let Some((a, b)) = self.source.viewport(self.img_a.width(), self.img_a.height()) {
            self.img_a = a;
            self.img_b = b;
            self.redraw();
        }
    }
}

unsafe extern "system" fn compare_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if ptr == 0 {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let win = unsafe { &mut *(ptr as *mut CompareWindow) };
    match msg {
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            if y < (HEADER_H + PAD / 2) as i32 {
                win.dragging_window = true;
                let mut pt = POINT::default();
                let mut rc = RECT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                    let _ = GetWindowRect(hwnd, &mut rc);
                    let _ = SetCapture(hwnd);
                }
                win.drag_cursor = (pt.x, pt.y);
                win.win_origin = (rc.left, rc.top);
            } else {
                win.dragging_slider = true;
                let cw = win.img_a.width().max(1) as f32;
                win.split = ((x - PAD as i32) as f32 / cw).clamp(0.0, 1.0);
                win.redraw();
                let _ = unsafe { SetCapture(hwnd) };
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let lbtn = (wparam.0 as u32 & 0x1) != 0;
            if !lbtn {
                if win.dragging_window || win.dragging_slider {
                    win.dragging_window = false;
                    win.dragging_slider = false;
                    let _ = unsafe { ReleaseCapture() };
                }
                return LRESULT(0);
            }
            if win.dragging_window {
                let mut pt = POINT::default();
                if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                    let nx = win.win_origin.0 + (pt.x - win.drag_cursor.0);
                    let ny = win.win_origin.1 + (pt.y - win.drag_cursor.1);
                    let z = if win.topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
                    let _ = unsafe { SetWindowPos(hwnd, Some(z), nx, ny, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE) };
                }
            } else if win.dragging_slider {
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let cw = win.img_a.width().max(1) as f32;
                win.split = ((x - PAD as i32) as f32 / cw).clamp(0.0, 1.0);
                win.redraw();
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if HWND(lparam.0 as *mut _) != hwnd {
                win.dragging_window = false;
                win.dragging_slider = false;
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if win.dragging_window || win.dragging_slider {
                win.dragging_window = false;
                win.dragging_slider = false;
                let _ = unsafe { ReleaseCapture() };
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL if win.source.offset.is_some() => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            let horizontal = wparam.0 & 4 != 0;
            win.source
                .scroll(delta, horizontal, win.img_a.width(), win.img_a.height());
            win.refresh_view();
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u32;
            let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
            match vk {
                0x1B => {
                    let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                }
                0x57 if ctrl => {
                    let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                }
                0x31 => {
                    win.source.center(win.img_a.width(), win.img_a.height());
                    win.refresh_view();
                }
                0x30 => {
                    win.source.offset = None;
                    win.refresh_view();
                }
                0x09 => {
                    win.swapped = !win.swapped;
                    win.redraw();
                }
                0x43 if ctrl => win.copy_composite(),
                0x54 => {
                    win.topmost = !win.topmost;
                    let z = if win.topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
                    let _ = unsafe { SetWindowPos(hwnd, Some(z), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE) };
                }
                0x25 => {
                    win.split = (win.split - 0.05).clamp(0.0, 1.0);
                    win.redraw();
                }
                0x27 => {
                    win.split = (win.split + 0.05).clamp(0.0, 1.0);
                    win.redraw();
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_NCDESTROY => unsafe {
            let _ = Box::from_raw(ptr as *mut CompareWindow);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_canvas_combines_left_a_and_right_b() {
        let mut a = Pixmap::new(120, 80).unwrap();
        a.fill(tiny_skia::Color::from_rgba8(220, 40, 40, 255));
        let mut b = Pixmap::new(120, 80).unwrap();
        b.fill(tiny_skia::Color::from_rgba8(40, 80, 220, 255));
        let (pa, pb) = prepare_pair(&a, &b).expect("对齐画布");
        let split = render_split_canvas(&pa, &pb, 0.5, &crate::theme::DARK).expect("渲染卷帘对比");
        let left_px = split.pixel(20, 60).unwrap();
        let right_px = split.pixel(100, 60).unwrap();
        assert!(left_px.red() > 180 && left_px.blue() < 80, "左侧应显示 A 图");
        assert!(right_px.blue() > 180 && right_px.red() < 80, "右侧应显示 B 图");
    }
}
