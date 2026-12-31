// SPDX-License-Identifier: GPL-3.0-only
use super::*;

impl PinWindow {
    /// 上屏合成钩子：仅在非折叠且 `should_render()` 时克隆缩放帧并叠画 OCR 层（静默无选区零开销）。
    pub(in crate::pin) fn composite_ocr_if_active(&mut self) -> Option<Pixmap> {
        if self.is_collapsed() {
            return None;
        }
        if !self.ocr.as_ref().is_some_and(|o| o.view.should_render()) {
            if let Some(o) = self.ocr.as_mut() {
                o.view.clear_bar_layout();
            }
            return None;
        }
        let (content_host, visible_host, viewport, ui) = self.ocr_metrics();
        let (origin, scale) = self.ocr_coord_mapping();
        if let Some(o) = self.ocr.as_mut() {
            o.view.layout_bar_in_viewport(visible_host, viewport, ui);
        }
        // 操作条或下拉菜单排在贴图外面时，把画布向右向下扩出一块透明区域来放它
        let base_slice = self.visible_slice_pixmap()?;
        let (sw, sh) = (base_slice.width(), base_slice.height());
        let room = ui.px(8.0);
        let (mut cw, mut ch) = (sw, sh);
        if let Some(o) = self.ocr.as_ref() {
            for r in [o.view.bar_rect, o.view.menu_rect].into_iter().flatten() {
                cw = cw.max((r.x + r.w + room).max(sw as i32) as u32);
                ch = ch.max((r.y + r.h + room).max(sh as i32) as u32);
            }
        }
        let mut pm = if (cw, ch) == (sw, sh) {
            base_slice
        } else {
            let mut canvas = Pixmap::new(cw, ch)?;
            let row = sw as usize * 4;
            for y in 0..sh as usize {
                let dst = y * cw as usize * 4;
                canvas.data_mut()[dst..dst + row].copy_from_slice(&base_slice.data()[y * row..(y + 1) * row]);
            }
            canvas
        };
        let palette = crate::pin::theme_palette();
        if let Some(o) = self.ocr.as_ref() {
            select_draw::render(&mut pm, &o.view, content_host, origin, scale, palette, ui);
        }
        Some(pm)
    }

    pub(in crate::pin) fn ocr_mouse_move(&mut self, x: i32, y: i32, alt_held: bool) {
        if self.is_collapsed() {
            return;
        }
        let (vw, vh) = self.viewport_size();
        let outside_vp = x < 0 || y < 0 || x >= vw as i32 || y >= vh as i32;
        if outside_vp && !self.ocr_dragging() && !self.on_ocr_bar(x, y) {
            if let Some(o) = self.ocr.as_mut() {
                let mut dirty = false;
                if o.view.hover_btn.take().is_some() {
                    dirty = true;
                }
                if o.view.hover_menu.take().is_some() {
                    dirty = true;
                }
                o.view.hover_text = false;
                if dirty {
                    let _ = self.rebind();
                }
            }
            self.apply_ocr_cursor(alt_held);
            return;
        }
        let (origin, scale) = self.ocr_coord_mapping();
        let dirty = self
            .ocr
            .as_mut()
            .is_some_and(|o| o.view.on_mouse_move(x, y, origin, scale));
        self.apply_ocr_cursor(alt_held);
        if dirty {
            let _ = self.rebind();
        }
    }

    /// 贴图左键按下：命中文字或浮动条则消费并返回 true；点空白区域返回 false 允许继续拖贴图。
    pub(in crate::pin) fn ocr_lbutton_down(&mut self, x: i32, y: i32) -> bool {
        if self.is_collapsed() {
            return false;
        }
        let on_bar = self.on_ocr_bar(x, y);
        if on_bar {
            self.bar_click = Some(std::time::Instant::now());
        } else {
            let (vw, vh) = self.viewport_size();
            if x < 0 || y < 0 || x >= vw as i32 || y >= vh as i32 {
                return false;
            }
        }
        let (origin, scale) = self.ocr_coord_mapping();
        let Some(ev) = self.ocr.as_mut().map(|o| o.view.on_lbutton_down(x, y, origin, scale)) else {
            return false;
        };
        if ev == SelectEvent::PassThrough {
            return false;
        }
        self.handle_ocr_event(ev);
        true
    }

    /// 点是否落在选字操作条或已展开的下拉菜单上。
    pub(super) fn on_ocr_bar(&self, x: i32, y: i32) -> bool {
        let Some(o) = self.ocr.as_ref() else {
            return false;
        };
        [o.view.bar_rect, o.view.menu_rect]
            .into_iter()
            .flatten()
            .any(|r| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)
    }

    /// 贴图显式 OCR 滚轮悬停主按钮时切换复制格式。
    #[allow(dead_code)]
    pub(in crate::pin) fn ocr_mouse_wheel(&mut self, x: i32, y: i32, delta: i16) -> bool {
        if self.is_collapsed() {
            return false;
        }
        let changed = self.ocr.as_mut().is_some_and(|o| o.view.on_mouse_wheel(x, y, delta));
        if changed {
            let _ = self.rebind();
        }
        changed
    }

    /// 刚点过操作条（复制、取消后操作条已经消失）：紧跟着的那次双击不该作用到贴图上。
    pub(in crate::pin) fn bar_clicked_just_now(&self) -> bool {
        let window = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() };
        self.bar_click
            .is_some_and(|at| at.elapsed() <= std::time::Duration::from_millis(u64::from(window)))
    }

    pub(in crate::pin) fn ocr_lbutton_up(&mut self) -> bool {
        let was_dragging = self.ocr.as_ref().is_some_and(|o| o.view.dragging);
        let released = self.ocr.as_mut().is_some_and(|o| o.view.on_lbutton_up());
        if was_dragging {
            let _ = self.rebind();
        }
        released
    }

    pub(in crate::pin) fn ocr_dblclick(&mut self, x: i32, y: i32) -> bool {
        if self.is_collapsed() {
            return false;
        }
        // 连点操作条上的按钮时，第二下会被系统算成双击：照常当一次点击处理，
        // 不能漏给「双击贴图」（否则贴图会突然收成缩略图或被关掉）
        if self.on_ocr_bar(x, y) {
            self.ocr_lbutton_down(x, y);
            return true;
        }
        let (vw, vh) = self.viewport_size();
        if x < 0 || y < 0 || x >= vw as i32 || y >= vh as i32 {
            return false;
        }
        let (origin, scale) = self.ocr_coord_mapping();
        let Some(ev) = self.ocr.as_mut().map(|o| o.view.on_dblclick(x, y, origin, scale)) else {
            return false;
        };
        if ev == SelectEvent::None {
            return false;
        }
        self.handle_ocr_event(ev);
        true
    }

    /// OCR 键盘分发：静默无选区时仅响应 `Ctrl+A`，放行贴图快捷键；
    /// 显式模式响应 `Ctrl+A/C`、`Enter`、`Esc` 以及无冲突单键 `1/2/3/C/T/F/D`（加载中按 `Ctrl+C`/`Enter` 挂起复制，不回退复制图像）。
    pub(in crate::pin) fn ocr_keydown(&mut self, vk: u32, mods: u32) -> bool {
        if self.is_collapsed() || (mods != 0 && mods != 2) {
            return false;
        }
        let vk = if vk == 0xE5 {
            unsafe { windows::Win32::UI::Input::Ime::ImmGetVirtualKey(self.hwnd()) }
        } else {
            vk
        };
        let ctrl = mods == 2;
        if ctrl
            && vk == 0x4A
            && let Some(text) = self.ocr.as_ref().and_then(|o| o.view.copy_text())
        {
            match crate::app::services::local_text(self.hwnd(), crate::pin::theme_palette(), &text) {
                Ok(Some(value)) => {
                    if let Some(o) = self.ocr.as_mut() {
                        o.view.set_flash(format!("已复制 {} 字", value.chars().count()));
                    }
                    self.publish_text(&value);
                }
                Ok(None) => {}
                Err(e) => self.show_toast(e),
            }
            return true;
        }
        let interactive = self.ocr_active_interactive();
        let has_markup_undo = self.ocr.as_ref().is_some_and(|o| !o.markup_undo.is_empty());
        let allowed = if ctrl {
            matches!(vk, 0x41 | 0x43) || (vk == 0x5A && has_markup_undo)
        } else if interactive {
            matches!(
                vk,
                0x1B | 0x0D | 0x31 | 0x32 | 0x33 | 0x43 | 0x54 | 0x49 | 0x46 | 0x57 | 0x44
            )
        } else {
            matches!(vk, 0x1B | 0x0D)
        };
        if !allowed {
            return false;
        }
        let Some(ev) = self.ocr.as_mut().map(|o| o.view.on_key(vk, ctrl, false)) else {
            return false;
        };
        if ev == SelectEvent::None {
            return false;
        }
        self.handle_ocr_event(ev);
        true
    }

    pub(in crate::pin) fn apply_ocr_cursor(&self, alt_held: bool) {
        let show_ibeam = !alt_held && !self.is_collapsed() && self.ocr.as_ref().is_some_and(|o| o.view.wants_ibeam());
        let id = if show_ibeam { IDC_IBEAM } else { IDC_ARROW };
        unsafe {
            if let Ok(h) = LoadCursorW(None, id) {
                let _ = SetCursor(Some(h));
            }
        }
    }

    pub(super) fn arm_ocr_flash_timer(&self) {
        unsafe {
            let _ = SetTimer(Some(self.hwnd()), TIMER_OCR_FLASH, FLASH_DISMISS_MS, None);
        }
    }

    pub(super) fn disarm_ocr_flash_timer(&self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_OCR_FLASH);
        }
    }

    fn publish_text(&mut self, text: &str) {
        let Some(o) = self.ocr.as_mut() else { return };
        match o.view.ticket(self.private).text(text) {
            Err(e) => o.view.set_flash(e),
            Ok(()) if o.view.quiet => o.view.clear_selection(),
            Ok(()) => {}
        }
        self.arm_ocr_flash_timer();
        let _ = self.rebind();
    }

    pub(super) fn handle_ocr_event(&mut self, ev: SelectEvent) {
        if self.private && ev.uses_network() {
            self.show_toast("私密模式只使用本地识字");
            return;
        }

        match ev {
            SelectEvent::None | SelectEvent::PassThrough => {}
            SelectEvent::Redraw => {
                let _ = self.rebind();
            }
            SelectEvent::Copied(text) => self.publish_text(&text),
            SelectEvent::CopyTable => {
                let pm = self.ocr_source_pixmap();
                let tsv = self
                    .ocr
                    .as_mut()
                    .and_then(|o| o.view.copy_table_tsv_with_pixmap(pm.as_ref()));
                if let Some(text) = tsv {
                    self.publish_text(&text);
                }
            }
            SelectEvent::Translate(text) => {
                self.dispatch_cloud_job(crate::translate::Job::Translate(text), "正在翻译…");
            }
            SelectEvent::TranslateImage => {
                if let Some(png) = self.encode_ocr_png() {
                    self.dispatch_cloud_job(crate::translate::Job::TranslateImage(png), "正在看图直译…");
                }
            }
            SelectEvent::InplaceTranslate => self.start_inplace_translate(),
            SelectEvent::CloudOcr => {
                if let Some(png) = self.encode_ocr_png() {
                    self.dispatch_cloud_job(crate::translate::Job::Ocr(png), "正在云端 OCR…");
                }
            }
            SelectEvent::Vision(formula) => {
                if let Some(png) = self.encode_ocr_png() {
                    let (job, tip) = if formula {
                        (crate::translate::Job::Formula(png), "正在识别公式…")
                    } else {
                        (crate::translate::Job::Document(png), "正在识别文档…")
                    };
                    self.dispatch_cloud_job(job, tip);
                }
            }
            SelectEvent::FormulaOmml => {
                if let Some(png) = self.encode_ocr_png() {
                    self.dispatch_cloud_job(crate::translate::Job::FormulaOmml(png), "正在识别 Word 公式…");
                }
            }
            SelectEvent::OpenUrl(url) => {
                crate::app::open::url(&url);
                self.exit_ocr();
            }
            SelectEvent::OpenModels(dir) => {
                let _ = std::fs::create_dir_all(&dir);
                crate::output::quick::open_folder(&dir);
                self.exit_ocr();
            }
            SelectEvent::ApplyTextMarkup(kind) => self.apply_ocr_text_markup(kind),
            SelectEvent::UndoMarkup => self.undo_ocr_text_markup(),
            SelectEvent::Close => self.exit_ocr(),
        }
    }

    /// 对当前 OCR 选中的文字施加即时矢量标注（荧光笔 / 波浪线 / 下划线 / 删除线）：
    /// 经逆几何变换写回 `clean_raw` 坐标系，保留当前缩放、滚动视口与外置滚动条状态，支持 `Ctrl+Z`、`H` 与 `Space` 复改。
    pub(super) fn apply_ocr_text_markup(&mut self, kind: TextMarkupKind) {
        let Some(span) = self.ocr.as_ref().and_then(|o| o.view.selection_span()) else {
            return;
        };
        if self.text.is_some() {
            let (raw_w, raw_h) = (self.raw.width(), self.raw.height());
            if let Some(o) = self.ocr.as_mut()
                && let OcrState::Ready(doc) = &mut o.view.state
            {
                markup::rescale_document(doc, raw_w, raw_h);
            }
            self.text = None;
        }
        let mut objs = {
            let Some(OcrState::Ready(doc)) = self.ocr.as_ref().map(|o| &o.view.state) else {
                return;
            };
            markup::build_markup_objects(doc, span, kind)
        };
        if objs.is_empty() {
            if let Some(o) = self.ocr.as_mut() {
                o.view.clear_selection();
            }
            let _ = self.rebind();
            return;
        }
        let geo_ops: Vec<GeoOp> = self.geo_ops.iter().copied().map(geo_op_from_transform).collect();
        markup::inverse_transform_objects(&mut objs, self.clean_raw.width(), self.clean_raw.height(), &geo_ops);
        let added = objs.len();
        self.annotations.extend(objs);
        self.hide_annotations = false;
        if let Some(o) = self.ocr.as_mut() {
            o.markup_undo.push(added);
            o.view.clear_selection();
            o.view.set_flash(kind.flash_message().into());
        }
        self.rebuild_pin_pipeline_preserving_view();
        self.arm_ocr_flash_timer();
        let _ = self.rebind();
    }

    /// `Ctrl+Z`：撤销本次贴图 OCR 会话中最近添加的一批即时标注，保留其余标注及当前缩放/滚动视口状态。
    pub(super) fn undo_ocr_text_markup(&mut self) {
        let undone = self
            .ocr
            .as_mut()
            .is_some_and(|o| pop_markup_undo_batch(&mut self.annotations, &mut o.markup_undo));
        if !undone {
            return;
        }
        if self.annotations.is_empty() {
            self.hide_annotations = false;
        }
        if let Some(o) = self.ocr.as_mut() {
            o.view.set_flash("已撤销标注".into());
        }
        self.rebuild_pin_pipeline_preserving_view();
        self.arm_ocr_flash_timer();
        let _ = self.rebind();
    }

    /// 重建 `base_raw -> geo_raw -> raw -> original -> scaled` 像素管线，
    /// 严格保留当前缩放倍率、超长贴图滚动位置 (`scroll_y` / `height_cap`)、按需切片模式 (`sliced_mode`) 与外置滚动条。
    pub(super) fn rebuild_pin_pipeline_preserving_view(&mut self) {
        let next_base = if self.hide_annotations || self.annotations.is_empty() {
            self.clean_raw.clone()
        } else {
            crate::pin::tools::bake_clean_with_annotations(&self.clean_raw, &self.annotations)
        };
        let next_geo = crate::pin::edit::apply_geo_ops_to(&next_base, &self.geo_ops);
        let Some(next_raw) = crate::pin::fx::apply_color_fx(&next_geo, &self.fx) else {
            return;
        };
        let Some((next_orig, new_pad)) = crate::pin::border::frame_for_pin(
            &next_raw,
            self.show_border,
            crate::pin::border::min_interactive_frame_px(),
            crate::pin::theme_palette(),
        ) else {
            return;
        };
        let was_sliced = self.scroll.is_sliced_active(&self.scaled, &self.original);
        let (virt_w, virt_h) = self.virtual_size();
        let view_h = self.scroll.viewport_h.clamp(1, virt_h);
        let scroll_y = self.scroll.scroll_y;
        self.base_raw = next_base;
        self.geo_raw = next_geo;
        self.raw = next_raw;
        self.pad = new_pad;
        self.original = next_orig;
        self.preview_dirty = false;
        if self.is_collapsed() {
            self.rebuild_collapsed_thumbnail();
            return;
        }
        if was_sliced {
            if let Some(slice) =
                crate::pin::scroll::resample_viewport_slice(&self.original, virt_w, virt_h, scroll_y, view_h, false)
            {
                self.scaled = slice;
                self.scroll.sliced_mode = true;
                self.scroll.sliced_rough = false;
                self.scroll.sliced_cache_key = Some((virt_w, virt_h, scroll_y, view_h, false));
                self.scroll.mark_sliced_cache(&self.scaled, &self.original);
            }
        } else {
            let (w, h) = (self.scaled.width(), self.scaled.height());
            if let Some(ns) = self.resample_final(w, h) {
                self.scaled = ns;
            }
        }
    }
}
