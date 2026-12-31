// SPDX-License-Identifier: GPL-3.0-only
//! 贴图窗口：分层置顶窗口、像素上屏、缩放/透明度状态、锁定、非破坏性标注、ROI 与动图状态。
//! 消息分发与交互在 `wndproc` 子模块。

mod file_actions;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use tiny_skia::Pixmap;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, DeleteDC, DeleteObject, HBITMAP, HDC};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::Ime::{HIMC, ImmAssociateContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetActiveWindow, SetFocus};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use super::border;
use super::dib::create_dib;
use super::fx::ColorFx;
use super::scale;

const WINDOW_CLASS: PCWSTR = w!("loupe.pin");
const ALPHA_MIN: u8 = 12;
/// 滚轮/键盘透明度单步（约 10%）。
pub(super) const ALPHA_STEP: i32 = 25;

/// 进程全局 0x0 不可见 `STATIC` 宿主窗口（永不显示、不占任务栏），
/// 供仅当前虚拟桌面显示的贴图作为 `GWLP_HWNDPARENT` 宿主。
static DESKTOP_SCOPE_OWNER: AtomicUsize = AtomicUsize::new(0);

/// 纯函数：根据「跨虚拟桌面显示」开关计算窗口 `GWL_EXSTYLE` 目标值。
/// `all_desktops == true` 置位 `WS_EX_TOOLWINDOW`；`false` 清除该位，保留其余样式位。
pub(super) fn compute_desktop_exstyle(current_exstyle: u32, all_desktops: bool) -> u32 {
    if all_desktops {
        current_exstyle | WS_EX_TOOLWINDOW.0
    } else {
        current_exstyle & !WS_EX_TOOLWINDOW.0
    }
}

/// 惰性创建 0x0 隐藏 `STATIC` 宿主窗口（必须在 GUI 线程调用，绝不显示）。
fn ensure_desktop_scope_owner() -> HWND {
    let cached = DESKTOP_SCOPE_OWNER.load(Ordering::Acquire);
    if cached != 0 {
        let hwnd = HWND(cached as *mut _);
        if unsafe { IsWindow(Some(hwnd)).as_bool() } {
            return hwnd;
        }
    }
    unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("loupe.pin.owner"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        ) else {
            return HWND::default();
        };
        DESKTOP_SCOPE_OWNER.store(hwnd.0 as usize, Ordering::Release);
        hwnd
    }
}

/// 切换贴图虚拟桌面作用域：
/// - `all_desktops == true`：置位 `WS_EX_TOOLWINDOW` 并清空 `GWLP_HWNDPARENT`，跨全部虚拟桌面可见且无任务栏按钮。
/// - `all_desktops == false`：清除 `WS_EX_TOOLWINDOW` 并挂到隐藏 0x0 `STATIC` 宿主，仅当前虚拟桌面可见且无任务栏按钮。
pub(super) fn apply_desktop_scope(hwnd: HWND, all_desktops: bool) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let (next_ex, next_owner) = if all_desktops {
            (compute_desktop_exstyle(current, true), 0isize)
        } else {
            let owner = ensure_desktop_scope_owner();
            if owner.0.is_null() {
                return;
            }
            (compute_desktop_exstyle(current, false), owner.0 as isize)
        };
        if next_ex != current {
            let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next_ex as isize);
        }
        let cur_owner = GetWindowLongPtrW(hwnd, GWLP_HWNDPARENT);
        if cur_owner != next_owner {
            let _ = SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, next_owner);
        }
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// 缩放锚点：屏幕上保持不动的那个点。
#[derive(Clone, Copy)]
pub(super) struct ZoomAnchor {
    /// 鼠标在贴图上时的屏幕坐标；不在贴图上时为 `None`，以窗口中心为锚。
    pub(super) cursor: Option<(i32, i32)>,
    /// 锚点的屏幕坐标。
    pub(super) point: (f32, f32),
    /// 锚点在窗口内的相对位置（0..1）。
    pub(super) frac: (f32, f32),
    /// 上一步设定的窗口矩形 `(x, y, w, h)`；窗口被别的操作动过就作废。
    pub(super) set: (i32, i32, i32, i32),
}

/// 单个贴图：无标注底图 + 矢量标注层 + 几何/色彩处理管线 + 缩放/透明度/置顶/锁定/ROI/动图 + 上屏 DIB。
pub(super) struct PinWindow {
    /// 标注前原始干净底图（premultiplied，用于 `H` 切换显隐与「复制原图（不含标注）」）。
    pub(super) clean_raw: Pixmap,
    /// 非破坏性矢量标注对象列表（位于 `clean_raw` 坐标系，原点 `(0, 0)`）。
    pub(super) annotations: Vec<crate::editor::Object>,
    /// 是否临时隐藏矢量标注层（`H` 键 / 右键切换）。
    pub(super) hide_annotations: bool,
    /// 累计几何变换队列（旋转/翻转），供标注切换与动图逐帧保持一致变换。
    pub(super) geo_ops: Vec<super::transform::TransformKind>,
    /// 创建/编辑写回时的原始内容图（premultiplied，`0` 键重置源）。
    pub(super) base_raw: Pixmap,
    /// 经旋转/翻转后的内容图（premultiplied，色彩滤镜输入源）。
    pub(super) geo_raw: Pixmap,
    /// 非破坏性色彩滤镜状态（灰度/反色/亮度）。
    pub(super) fx: ColorFx,
    /// 当前生效的内容图（`geo_raw` 经 `fx` 渲染，无边框扩展）。
    pub(super) raw: Pixmap,
    /// 原始像素（premultiplied，含边框扩展；缩放源）。
    pub(super) original: Pixmap,
    /// 当前缩放结果（premultiplied，透明度叠加时复用）。
    pub(super) scaled: Pixmap,
    /// 窗口透明度 0-255（先缩放后叠加，独立于像素通道）。
    pub(super) alpha: u8,
    /// 内容区在 original 中的四周偏移（边框扩展或小图安全交互框留白；0 = 无扩展）。
    pub(super) pad: u32,
    /// 用户是否开启贴图边框/阴影（独立于小图安全交互框留白，供切换边框时准确判断）。
    pub(super) show_border: bool,
    /// 窗口是否置顶（`T` 键 / 右键「窗口置顶」切换，默认 `true`）。
    pub(super) topmost: bool,
    /// 是否跨虚拟桌面显示（默认跟随全局配置，也可通过单张贴图右键覆盖）。
    pub(super) all_desktops: bool,
    /// 是否锁定贴图（`L` 键切换：锁定时禁止拖拽移动、边缘缩放、滚轮缩放与误触关闭）。
    pub(super) locked: bool,
    /// 是否启用「共享/截屏时隐藏」（通过 `WDA_EXCLUDEFROMCAPTURE` 对外部共享/截屏隐藏）。
    pub(super) exclude_capture: bool,
    /// `Esc` 二次确认开启时记录首次按下时刻（1500ms 内再次按下关闭）。
    pub(super) esc_confirm_at: Option<Instant>,
    /// 超长贴图定高垂直滚动视口与悬停渐隐滚动条状态。
    pub(super) scroll: super::scroll::PinScroll,
    /// `true` 时销毁贴图不写入关闭历史栈（`Ctrl+D` / `Shift+Esc` / 右键「永久销毁」）。
    pub(super) destroy_without_history: bool,
    pub(super) private: bool,
    pub(super) source: Option<super::Source>,
    /// 是否处于滚轮/连按最近邻缩放预览帧（需在导出或定时器到期时精修）。
    pub(super) preview_dirty: bool,
    pub(super) zoom_request: Option<super::zoom::ZoomRequest>,
    hwnd: HWND,
    pub(super) hinstance: HINSTANCE,
    mem_dc: HDC,
    dib_bmp: HBITMAP,
    dib_bits: *mut u8,
    pub(super) dib_w: u32,
    pub(super) dib_h: u32,
    pub(super) drag_armed: bool,
    pub(super) dragging: bool,
    pub(super) drag_cursor: (i32, i32),
    pub(super) win_origin: (i32, i32),
    /// 拖拽中水平快速摇晃检测器（Aero Shake 隐藏/恢复其他贴图）。
    pub(super) shake: super::ShakeDetector,
    /// 编辑前若无既有标注且存在几何变换，已将几何变换烘焙进传给编辑器的干净底图。
    pub(super) edit_baked_geo: bool,
    /// 边缘/四角拖拽缩放状态。
    pub(super) resizing: Option<super::roi::ResizeDrag>,
    /// 右键按下起点（客户区坐标），移动超阈值切入 ROI 框选。
    pub(super) rbtn_down: Option<(i32, i32)>,
    pub(super) roi_dragging: bool,
    pub(super) roi_drag_cur: (i32, i32),
    /// 当前生效的局部 ROI 区域（`raw` 像素坐标 `(x, y, w, h)`）。
    pub(super) roi_crop: Option<(u32, u32, u32, u32)>,
    /// `Ctrl+左键` OLE 文件拖出待触发起点（屏幕坐标）。
    pub(super) drag_out_pending: Option<(i32, i32)>,
    /// 缩略图折叠状态：`Some` 时窗口显示 72×72 卡片。
    pub(super) collapsed: Option<super::thumb::CollapsedState>,
    /// 贴图原位 OCR 选字状态。
    pub(super) ocr: Option<super::ocr_view::PinOcr>,
    /// OCR 尚未就绪时挂起的表格/文档复制动作。
    pub(super) pending_ocr_action: Option<(super::tools::PendingOcrAction, crate::output::clipboard::CopyTicket)>,
    /// 动图逐帧播放状态（静态贴图恒为 `None`，不启任何定时器）。
    pub(super) anim: Option<super::anim::PinAnim>,
    /// 短暂底部胶囊轻提示（2 秒后一次性定时器清除）。
    pub(super) toast: Option<(String, Instant)>,
    /// 上一次点中选字操作条的时刻：紧跟着的双击属于那次点击，不算「双击贴图」。
    pub(super) bar_click: Option<Instant>,
    /// 文本贴图的排版结果与创建时的缩放系数：缩放时据此重新排字。内容被编辑或变换后清空。
    pub(super) text: Option<(super::card::TextCard, f32)>,
    /// 任意文件/文件夹贴图卡片关联的真实本地路径（`Some` 时双击打开、`Ctrl+拖动` 原生拖出原文件，不跑 OCR）。
    pub(super) file_path: Option<PathBuf>,
    /// 贴图所属轻量分组名（默认为 `group::DEFAULT_GROUP`）。
    pub(super) group: String,
    /// 缩放锚点：连续缩放时沿用，免得每一步重新取整造成抖动。
    pub(super) zoom_anchor: Option<ZoomAnchor>,
    /// 下一次提交时把窗口移到这里（位置、尺寸、像素一次生效，避免先变尺寸再换内容的闪动）。
    pub(super) move_to: std::cell::Cell<Option<(i32, i32)>>,
}

impl Drop for PinWindow {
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

/// 将新弹出或需要立即接收键盘输入的贴图窗口带到前台并聚焦。
/// 若主线程当前未持有前台锁，临时附加到当前前台窗口线程再重试一次，结束后立即解除附加。
pub(super) fn focus_pin(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let topmost = super::dib::pin_from(hwnd).map(|w| w.topmost_hwnd());
        if let Some(z) = topmost {
            let _ = SetWindowPos(hwnd, Some(z), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
        }
        if SetForegroundWindow(hwnd).as_bool() {
            let _ = SetActiveWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
            return;
        }
        let fg = GetForegroundWindow();
        let fg_tid = if !fg.0.is_null() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let cur_tid = GetCurrentThreadId();
        let attached = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        let _ = SetActiveWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        if attached {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
    }
}

/// 注册窗口类并创建静态贴图窗口（必须在主线程）。
pub(super) fn spawn(pixmap: Pixmap, hinstance: HINSTANCE, x: i32, y: i32, show_border: bool) -> Result<HWND, String> {
    spawn_inner(pixmap, Vec::new(), hinstance, x, y, show_border, true, false)
}

/// 创建携带非破坏性矢量标注层的静态贴图窗口（必须在主线程）。
pub(super) fn spawn_with_objects(
    clean_pixmap: Pixmap,
    objects: Vec<crate::editor::Object>,
    hinstance: HINSTANCE,
    x: i32,
    y: i32,
    show_border: bool,
    private: bool,
) -> Result<HWND, String> {
    spawn_inner(clean_pixmap, objects, hinstance, x, y, show_border, false, private)
}

/// 创建动图贴图窗口（使用首帧初始化窗口，再挂载逐帧播放定时器）。
pub(super) fn spawn_animated(
    pin_anim: super::anim::PinAnim,
    hinstance: HINSTANCE,
    x: i32,
    y: i32,
    show_border: bool,
) -> Result<HWND, String> {
    let first = pin_anim
        .frames
        .first()
        .and_then(|f| scale::unpremultiply_pixmap(&f.raw_premul))
        .ok_or_else(|| "动图首帧像素无效".to_string())?;
    let hwnd = spawn_inner(first, Vec::new(), hinstance, x, y, show_border, false, false)?;
    unsafe {
        if let Some(w) = super::dib::pin_from(hwnd) {
            w.attach_anim(pin_anim);
        }
    }
    Ok(hwnd)
}

/// 创建任意文件/文件夹贴图卡片窗口（不触发静默 OCR，保留真实本地路径）。
pub(super) fn spawn_file_card(
    pixmap: Pixmap,
    file_path: PathBuf,
    hinstance: HINSTANCE,
    x: i32,
    y: i32,
    show_border: bool,
) -> Result<HWND, String> {
    let hwnd = spawn_inner(pixmap, Vec::new(), hinstance, x, y, show_border, false, false)?;
    unsafe {
        if let Some(w) = super::dib::pin_from(hwnd) {
            w.file_path = Some(file_path);
        }
    }
    Ok(hwnd)
}

#[allow(clippy::too_many_arguments)]
fn spawn_inner(
    mut pixmap: Pixmap,
    annotations: Vec<crate::editor::Object>,
    hinstance: HINSTANCE,
    x: i32,
    y: i32,
    show_border: bool,
    auto_quiet_ocr: bool,
    private: bool,
) -> Result<HWND, String> {
    unsafe {
        // 入库：straight → premultiplied；若携带矢量标注则先非破坏性烘焙，再按设置烘焙边框
        let data = scale::premultiply_rgba(pixmap.data());
        let Some(in_size) = tiny_skia::IntSize::from_wh(pixmap.width(), pixmap.height()) else {
            return Err("贴图像素图尺寸非法".into());
        };
        let clean_raw = Pixmap::from_vec(data, in_size).ok_or("贴图像素图尺寸非法")?;
        let raw = if annotations.is_empty() {
            clean_raw.clone()
        } else {
            super::tools::bake_clean_with_annotations(&clean_raw, &annotations)
        };
        let min_side = border::min_interactive_frame_px();
        let (framed, pad) =
            border::frame_for_pin(&raw, show_border, min_side, super::theme_palette()).ok_or("贴图边框合成失败")?;
        pixmap = framed;

        let work = super::place::monitor_work_area_at(x, y);
        let fit = super::scroll::compute_initial_viewport_fit(pixmap.width(), pixmap.height(), work.2, work.3);
        let mut scroll = super::scroll::PinScroll::from_fit(fit);
        let init_sliced =
            super::scroll::should_use_viewport_slicing(fit.height_cap.is_some(), fit.scaled_w, fit.scaled_h);
        let initial_scaled = if init_sliced {
            scroll.sliced_mode = true;
            scroll.sliced_rough = false;
            scroll.sliced_cache_key = Some((fit.scaled_w, fit.scaled_h, 0, fit.viewport_h, false));
            super::scroll::resample_viewport_slice(&pixmap, fit.scaled_w, fit.scaled_h, 0, fit.viewport_h, false)
                .unwrap_or_else(|| pixmap.clone())
        } else if (fit.scaled_w, fit.scaled_h) != (pixmap.width(), pixmap.height()) {
            scale::resample(&pixmap, fit.scaled_w, fit.scaled_h).unwrap_or_else(|| pixmap.clone())
        } else {
            pixmap.clone()
        };
        let (x, y) = if fit.is_scrollable() {
            super::place::clamp_tall_origin(work, (x, y), (fit.scaled_w as i32, fit.viewport_h as i32))
        } else {
            (x, y)
        };

        let wc = WNDCLASSW {
            // CS_DBLCLKS：双击折叠或关闭
            style: CS_DBLCLKS,
            lpfnWndProc: Some(super::wndproc::wndproc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: WINDOW_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 && windows::Win32::Foundation::GetLastError().0 != 1410 {
            return Err("贴图窗口类注册失败".into());
        }
        let hwnd = CreateWindowExW(
            // WS_EX_LAYERED：UpdateLayeredWindow 提交带 alpha 的像素（PNG 透明区域透出桌面）
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            WINDOW_CLASS,
            w!("loupe.pin"),
            WS_POPUP,
            x,
            y,
            fit.scaled_w as i32,
            fit.viewport_h as i32,
            None,
            None,
            Some(hinstance),
            None,
        )
        .map_err(|e| format!("创建贴图窗口失败：{e}"))?;

        if private {
            let mut actual = 0;
            let set = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok();
            let read = GetWindowDisplayAffinity(hwnd, &mut actual).is_ok();
            if !verify_display_affinity(true, set, read, actual) {
                let _ = DestroyWindow(hwnd);
                return Err("系统无法保护私密贴图，未显示画面".into());
            }
        }

        // 禁用输入法：中文 IME 会截走 Y 等字母键（出候选字），贴图窗口内的
        // 边框快捷键将失效；贴图不输入文本，直接永久屏蔽（实测缺陷）。
        let _ = ImmAssociateContext(hwnd, HIMC(std::ptr::null_mut()));

        let all_desktops = super::all_desktops_default();
        let mut win = PinWindow {
            clean_raw,
            annotations,
            hide_annotations: false,
            geo_ops: Vec::new(),
            base_raw: raw.clone(),
            geo_raw: raw.clone(),
            fx: ColorFx::default(),
            raw,
            original: pixmap,
            scaled: initial_scaled,
            alpha: (u32::from(crate::settings::tuning::get().pin.opacity) * 255 / 100).max(u32::from(ALPHA_MIN)) as u8,
            pad,
            show_border,
            topmost: true,
            all_desktops,
            locked: false,
            exclude_capture: private,
            esc_confirm_at: None,
            scroll,
            destroy_without_history: private,
            private,
            source: None,
            preview_dirty: false,
            zoom_request: None,
            hwnd,
            hinstance,
            mem_dc: HDC::default(),
            dib_bmp: HBITMAP::default(),
            dib_bits: std::ptr::null_mut(),
            dib_w: 0,
            dib_h: 0,
            drag_armed: false,
            dragging: false,
            drag_cursor: (0, 0),
            win_origin: (x, y),
            shake: super::ShakeDetector::default(),
            edit_baked_geo: false,
            resizing: None,
            rbtn_down: None,
            roi_dragging: false,
            roi_drag_cur: (0, 0),
            roi_crop: None,
            drag_out_pending: None,
            collapsed: None,
            ocr: None,
            pending_ocr_action: None,
            anim: None,
            toast: None,
            bar_click: None,
            text: None,
            file_path: None,
            group: super::group::default_group_name(),
            zoom_anchor: None,
            move_to: std::cell::Cell::new(None),
        };
        if win.scroll.sliced_mode {
            win.scroll.mark_sliced_cache(&win.scaled, &win.original);
        }
        if !all_desktops {
            apply_desktop_scope(hwnd, false);
        }
        if let Err(e) = win.rebind() {
            let _ = DestroyWindow(hwnd);
            return Err(e);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(Box::new(win)) as isize);
        // 分层窗口必须显式显示：UpdateLayeredWindow 不负责首次 ShowWindow，
        // 否则窗口创建成功但永不可见（实测缺陷）。顺带确保置顶。
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, 0, 0, SWP_NOSIZE | SWP_SHOWWINDOW);
        // 新静态贴图静默预热本地 OCR，鼠标划过文字即可直接拖选；
        // 若本次为显式交互 OCR（如长截图 Shift+C），弹出后立即获取前台键盘焦点。
        let need_focus = if auto_quiet_ocr && let Some(w) = super::dib::pin_from(hwnd) {
            w.start_quiet_ocr();
            w.ocr_active_interactive()
        } else {
            false
        };
        if need_focus {
            focus_pin(hwnd);
        }
        Ok(hwnd)
    }
}

impl PinWindow {
    pub(super) fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub(super) fn is_topmost(&self) -> bool {
        self.topmost
    }

    pub(super) fn topmost_hwnd(&self) -> HWND {
        if self.topmost { HWND_TOPMOST } else { HWND_NOTOPMOST }
    }

    /// `T` 键 / 右键「窗口置顶」：切换 `HWND_TOPMOST` / `HWND_NOTOPMOST`。
    pub(super) fn toggle_topmost(&mut self) {
        self.topmost = !self.topmost;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(self.topmost_hwnd()),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    /// 同步设置贴图是否跨虚拟桌面显示（设置面板批量同步用）。
    pub(super) fn set_all_desktops(&mut self, all_desktops: bool) {
        self.all_desktops = all_desktops;
        apply_desktop_scope(self.hwnd, all_desktops);
    }

    /// 单张贴图右键切换「跨虚拟桌面显示」并给出轻提示。
    pub(super) fn toggle_all_desktops(&mut self) {
        let next = !self.all_desktops;
        self.set_all_desktops(next);
        if next {
            self.show_toast("已设为跨虚拟桌面显示");
        } else {
            self.show_toast("已设为仅当前桌面显示");
        }
    }

    /// 获取供会话持久化记录的有效缩放倍率（折叠态取折叠前记录的倍率）。
    pub(super) fn persisted_scale(&self) -> f32 {
        self.collapsed.map(|c| c.scale).unwrap_or_else(|| self.scale())
    }

    /// 应用会话恢复时的位置、缩放、透明度、置顶与锁定状态。
    pub(super) fn apply_restored_state(
        &mut self,
        wx: i32,
        wy: i32,
        scale: f32,
        alpha: u8,
        topmost: bool,
        locked: bool,
    ) {
        self.alpha = alpha.clamp(ALPHA_MIN, 255);
        self.topmost = topmost;
        self.locked = locked;
        self.scale_to_exact_at(wx, wy, scale);
    }

    /// 切换「共享/截屏时隐藏」：写入 `WDA_EXCLUDEFROMCAPTURE` / `WDA_NONE` 后立即回读核验是否真实生效。
    /// 旧版 Win10 不支持 `WDA_EXCLUDEFROMCAPTURE` 时回退 `false` 并提示用户。
    pub(super) fn toggle_exclude_capture(&mut self) {
        if self.private {
            self.show_toast("私密贴图始终在共享和截屏时隐藏");
            return;
        }
        let want = !self.exclude_capture;
        let affinity = if want { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
        let set_ok = unsafe { SetWindowDisplayAffinity(self.hwnd, affinity).is_ok() };
        let mut actual = 0u32;
        let read_ok = unsafe { GetWindowDisplayAffinity(self.hwnd, &mut actual).is_ok() };
        if verify_display_affinity(want, set_ok, read_ok, actual) {
            self.exclude_capture = want;
            if want {
                self.show_toast("已在共享/截屏中隐藏");
            } else {
                self.show_toast("已取消共享/截屏隐藏");
            }
        } else if want {
            unsafe {
                let _ = SetWindowDisplayAffinity(self.hwnd, WDA_NONE);
            }
            self.exclude_capture = false;
            self.show_toast("当前系统不支持隐藏截屏");
        } else {
            self.exclude_capture = false;
            let _ = self.rebind();
        }
    }

    /// 重建 DIB 并提交像素。缩放/透明度/滚动/叠层变化都走这里：按需切片 → 合成 → 外置透明滑槽 → 上屏。
    pub(super) fn rebind(&mut self) -> Result<(), String> {
        if !self.is_collapsed() {
            self.sync_virtual_from_scaled_if_external();
            let vh_full = self.virtual_size().1;
            self.scroll.sync_content_height(vh_full);
            self.refresh_viewport_slice_cache();
        }
        let scrollable = self.is_scrollable();
        let (content_w, view_h) = self.content_view_size();
        let gutter = self.rail_gutter();
        // 按需叠画 OCR 选字层、ROI 裁切框、截屏隐藏角标与底部轻提示（均严格以 content_w x view_h 为基准，绝不含外置滚动条槽）
        let mut composed = self.composite_ocr_if_active();
        if composed.is_none() && (scrollable || self.scroll.is_sliced_active(&self.scaled, &self.original)) {
            composed = self.visible_slice_pixmap();
        }
        if let Some((mut roi_rect, is_drag)) = self.active_roi_client_rect() {
            if !is_drag && scrollable {
                let sy = self.viewport_scroll_y() as f32;
                roi_rect.1 -= sy;
                roi_rect.3 -= sy;
            }
            if roi_rect.3 > 0.0 && roi_rect.1 < view_h as f32 && content_w > 0 {
                let pm =
                    composed.get_or_insert_with(|| self.visible_slice_pixmap().unwrap_or_else(|| self.scaled.clone()));
                super::roi::draw_roi_overlay(pm, roi_rect, is_drag);
            }
        }
        if self.exclude_capture && !self.is_collapsed() {
            let pm = composed.get_or_insert_with(|| self.visible_slice_pixmap().unwrap_or_else(|| self.scaled.clone()));
            let pad_px = (self.pad as f32 * self.scale()).round() as i32;
            super::tools::draw_capture_exclude_badge(pm, pad_px, (content_w, view_h), self.hwnd);
        }
        if self.group != super::group::DEFAULT_GROUP && !self.is_collapsed() {
            let pm = composed.get_or_insert_with(|| self.visible_slice_pixmap().unwrap_or_else(|| self.scaled.clone()));
            let pad_px = (self.pad as f32 * self.scale()).round() as i32;
            super::group::draw_group_pill(
                pm,
                &self.group,
                pad_px,
                (content_w, view_h),
                self.exclude_capture,
                self.hwnd,
            );
        }
        if let Some(msg) = self.active_toast().map(str::to_string) {
            let pm = composed.get_or_insert_with(|| self.visible_slice_pixmap().unwrap_or_else(|| self.scaled.clone()));
            let pad_px = (self.pad as f32 * self.scale()).round() as i32;
            super::tools::draw_toast_pill(pm, &msg, pad_px, (content_w as i32, view_h as i32), self.hwnd);
        }
        // 滚动模式下在截图右边界外侧追加 100% 透明滑槽 [content_w .. content_w + gutter]，
        // 仅在滚轮/键盘/拖拽/右侧接近触发时于外槽内叠画悬浮胶囊，零像素遮挡截图内容。
        let mut active_geom = None;
        if scrollable && gutter > 0 {
            let base = composed
                .take()
                .unwrap_or_else(|| self.visible_slice_pixmap().unwrap_or_else(|| self.scaled.clone()));
            let target_w = base.width().max(content_w + gutter);
            let mut expanded = if target_w > base.width() {
                super::scroll::extend_pixmap_right_transparent(&base, target_w).unwrap_or(base)
            } else {
                base
            };
            if self.scroll.bar_alpha > 0.01
                && let Some(geom) = self.scrollbar_geometry()
            {
                super::scroll::draw_scrollbar_overlay(
                    &mut expanded,
                    geom,
                    self.scroll.bar_alpha,
                    self.scroll.bar_hovered,
                    self.scroll.thumb_drag.is_some(),
                    super::theme_palette(),
                );
                active_geom = Some(geom);
            }
            composed = Some(expanded);
        }
        // 选字操作条放不进贴图时画在贴图下方，这一帧会比贴图本身大一圈（多出的部分透明）
        let (fw, fh) = composed
            .as_ref()
            .map_or((self.scaled.width(), self.scaled.height()), |pm| {
                (pm.width(), pm.height())
            });
        let need_dib = self.dib_bmp.0.is_null() || self.dib_w != fw || self.dib_h != fh;
        unsafe {
            if need_dib {
                let (dc, bmp, bits) = create_dib(fw, fh)?;
                if !self.mem_dc.0.is_null() {
                    let _ = DeleteDC(self.mem_dc);
                }
                if !self.dib_bmp.0.is_null() {
                    let _ = DeleteObject(self.dib_bmp.into());
                }
                self.mem_dc = dc;
                self.dib_bmp = bmp;
                self.dib_bits = bits;
                self.dib_w = fw;
                self.dib_h = fh;
            }
            let frame = composed.as_ref().unwrap_or(&self.scaled);
            let mut bgra = scale::to_bgra_premul(frame, self.alpha);
            if let Some(geom) = active_geom {
                super::scroll::prime_bgra_scrollbar_hit_strip(&mut bgra, fw, fh, geom);
            }
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), self.dib_bits, bgra.len());
        }
        self.present();
        Ok(())
    }

    pub(super) fn scale(&self) -> f32 {
        let vw = self.virtual_size().0;
        vw as f32 / self.original.width().max(1) as f32
    }

    /// 调整透明度并重绘（无需重新缩放）。
    pub(super) fn adjust_alpha(&mut self, delta: i32) {
        self.alpha = (self.alpha as i32 + delta).clamp(ALPHA_MIN as i32, 255) as u8;
        let _ = self.rebind();
    }

    /// 导出 100% 原始分辨率内容像素（复制/保存/快速保存/文件拖出共用）：
    /// 直接从 `self.raw` 还原 straight RGBA，不含边框与阴影，也不受当前显示缩放倍率影响。
    pub(super) fn export_content(&self) -> Option<Pixmap> {
        scale::unpremultiply_pixmap(&self.raw)
    }

    /// UpdateLayeredWindow 提交当前 DIB 到窗口位置。
    fn present(&self) {
        unsafe {
            let rect = {
                let mut r = RECT::default();
                let _ = GetWindowRect(self.hwnd, &mut r);
                r
            };
            // 窗口尺寸始终等于这一帧的尺寸；位置默认不动，缩放时由 `move_to` 指定
            let (x, y) = self.move_to.take().unwrap_or((rect.left, rect.top));
            let ppt_dst = POINT { x, y };
            let psize = SIZE {
                cx: self.dib_w as i32,
                cy: self.dib_h as i32,
            };
            let ppt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                self.hwnd,
                Some(self.mem_dc),
                Some(&ppt_dst),
                Some(&psize),
                Some(self.mem_dc),
                Some(&ppt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }
}

/// 纯函数：核验 `SetWindowDisplayAffinity` 与 `GetWindowDisplayAffinity` 回读值是否真正生效。
pub(super) fn verify_display_affinity(want_exclude: bool, set_ok: bool, read_ok: bool, actual: u32) -> bool {
    if !set_ok || !read_ok {
        return false;
    }
    if want_exclude {
        actual == WDA_EXCLUDEFROMCAPTURE.0
    } else {
        actual == WDA_NONE.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_display_affinity_detects_supported_and_unsupported_builds() {
        assert!(verify_display_affinity(true, true, true, WDA_EXCLUDEFROMCAPTURE.0));
        // 旧版 Win10 静默降级返回 WDA_NONE 或 API 失败时必须判为不支持
        assert!(!verify_display_affinity(true, true, true, WDA_NONE.0));
        assert!(!verify_display_affinity(true, false, true, WDA_EXCLUDEFROMCAPTURE.0));
        assert!(!verify_display_affinity(true, true, false, WDA_EXCLUDEFROMCAPTURE.0));
        // 关闭隐藏时回读 WDA_NONE 才算成功
        assert!(verify_display_affinity(false, true, true, WDA_NONE.0));
        assert!(!verify_display_affinity(false, true, true, WDA_EXCLUDEFROMCAPTURE.0));
    }

    #[test]
    fn compute_desktop_exstyle_toggles_toolwindow_and_preserves_other_flags() {
        let base = WS_EX_LAYERED.0 | WS_EX_TOPMOST.0 | WS_EX_TRANSPARENT.0;
        let all = compute_desktop_exstyle(base, true);
        assert_ne!(all & WS_EX_TOOLWINDOW.0, 0, "跨虚拟桌面应置位 WS_EX_TOOLWINDOW");
        assert_eq!(all & base, base, "其他扩展样式位必须保持不变");
        assert_eq!(compute_desktop_exstyle(all, true), all, "重复开启应幂等");

        let current_only = compute_desktop_exstyle(all, false);
        assert_eq!(
            current_only & WS_EX_TOOLWINDOW.0,
            0,
            "仅当前桌面应清除 WS_EX_TOOLWINDOW"
        );
        assert_eq!(current_only & base, base, "清除后仍保留 LAYERED/TOPMOST/TRANSPARENT");
        assert_eq!(
            compute_desktop_exstyle(current_only, false),
            current_only,
            "重复关闭应幂等"
        );

        assert_eq!(compute_desktop_exstyle(current_only, true), all, "重新开启应完全还原");
    }
}
