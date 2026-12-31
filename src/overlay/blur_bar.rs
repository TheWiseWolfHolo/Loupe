// SPDX-License-Identifier: GPL-3.0-only
//! 模糊 / 马赛克第二行控制与交互式离线智能打码（扩展）：
//! - 7 种纹理与遮挡子模式（像素 / 菱形 / 六边形 / 毛玻璃 / 高斯 / 纯色含自动底色 / 智能擦除）；
//! - 可拖拽实时预览强度滑条（整次拖动合为单步撤销）；
//! - 同选区只跑一次离线 OCR + 头像/人脸检测并缓存全部 3 组候选（隐私 / 头像人脸 / 全文），
//!   切换模式、调节强度、换纯色或切换智能打码类别均毫秒级原地联动、零重跑 OCR、零重复叠加；
//! - 识别后用细框高亮标出候选区，悬停显示类别标签，单击逐块开关、拖动仍可自由手画。

mod guides;
pub(super) use guides::draw_smart_mask_guides_on;

use tiny_skia::Pixmap;
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

use crate::editor::{AUTO_BG_COLOR, BlurMode, Kind, Object, Point, Style, Tool, is_auto_bg_color};
use crate::ocr::privacy::{PrivacyHit, PrivacyKind};
use crate::ocr::{self, OcrDocument, OcrJob, OcrOutcome};

use super::geometry::{SelRect, expand_rect, union_rect};
use super::toolbar::{self, AutoMosaicMode};

/// 自定义消息：后台智能打码离线 OCR 完成，wparam = 任务序号 `seq`。
pub(super) const WM_AUTO_MOSAIC_RESULT: u32 = WM_APP + 0x32;

/// 强度有效范围（像素）。
const BLUR_RANGE: (f32, f32) = (4.0, 48.0);

/// 后台智能打码在途任务与短暂反馈文案。
pub(super) struct AutoMosaicPending {
    pub(super) job: Option<OcrJob>,
    pub(super) mode: AutoMosaicMode,
    pub(super) sel: SelRect,
    pub(super) fingerprint: u64,
    pub(super) clean_crop: Pixmap,
    pub(super) feedback: Option<&'static str>,
}

/// 同选区离线识别缓存：只识别一次即可在「隐私 / 头像人脸 / 全文」间 0ms 瞬切。
pub(super) struct SmartMaskCache {
    pub(super) sel: SelRect,
    pub(super) fingerprint: u64,
    pub(super) privacy: Vec<PrivacyHit>,
    pub(super) avatars: Vec<PrivacyHit>,
    pub(super) all_text: Vec<PrivacyHit>,
}

/// 单个智能打码候选项（屏幕覆盖层坐标系）。
#[derive(Clone, Copy, Debug)]
pub(super) struct SmartMaskItem {
    pub(super) rect: (f32, f32, f32, f32),
    pub(super) kind: PrivacyKind,
    pub(super) enabled: bool,
    pub(super) obj_idx: Option<usize>,
}

/// 当前激活的交互式智能打码会话。
pub(super) struct SmartMaskSession {
    pub(super) mode: AutoMosaicMode,
    pub(super) sel: SelRect,
    pub(super) items: Vec<SmartMaskItem>,
    pub(super) hover_idx: Option<usize>,
}

impl super::Overlay {
    /// 模糊 / 马赛克第二行是否需要展开（与文本第二行互斥）。
    pub(super) fn blur_row_visible(&self) -> bool {
        !self.text_row_visible()
            && (self.mode.tool() == Some(Tool::Blur)
                || self
                    .selected_object()
                    .is_some_and(|o| matches!(o.kind, Kind::Blur { .. } | Kind::BlurBrush { .. })))
    }

    /// 第二行展示的当前模糊模式与强度：选中模糊对象优先，其次默认值。
    pub(super) fn blur_state(&self) -> (BlurMode, f32) {
        match self.selected_object().map(|o| &o.kind) {
            Some(Kind::Blur { mode, radius, .. } | Kind::BlurBrush { mode, radius, .. }) => (*mode, *radius),
            _ => (self.blur_mode, self.blur_radius),
        }
    }

    /// 纯色遮盖是否处于「自动取周边底色」状态（选中纯色对象优先，其次默认值）。
    pub(super) fn blur_solid_auto_bg_state(&self) -> bool {
        if let Some(obj) = self.selected_object()
            && matches!(
                obj.kind,
                Kind::Blur {
                    mode: BlurMode::Solid,
                    ..
                } | Kind::BlurBrush {
                    mode: BlurMode::Solid,
                    ..
                }
            )
        {
            return is_auto_bg_color(obj.style.color);
        }
        self.blur_solid_auto_bg
    }

    /// 新建模糊 / 纯色遮盖对象的样式：纯色 + 自动底色时写入 `AUTO_BG_COLOR` 哨兵。
    pub(super) fn current_blur_style(&self) -> Style {
        let mut style = self.current_style();
        if self.blur_mode == BlurMode::Solid {
            let color = if self.blur_solid_auto_bg {
                AUTO_BG_COLOR
            } else {
                let c = self.current_color();
                [c[0], c[1], c[2], 255]
            };
            style = style.with_solid(color);
        }
        style
    }

    /// 工具栏展示的智能打码状态：正在运行的模式 + 对应按钮的短暂反馈文案。
    pub(super) fn auto_mosaic_state(&self) -> (Option<AutoMosaicMode>, Option<(AutoMosaicMode, &'static str)>) {
        let Some(p) = self.auto_mosaic.as_ref() else {
            return (None, None);
        };
        let busy = p.job.as_ref().map(|_| p.mode);
        let feedback = p.feedback.map(|msg| (p.mode, msg));
        (busy, feedback)
    }

    /// 清除已结束的智能打码反馈文案。
    pub(super) fn clear_auto_mosaic_feedback(&mut self) {
        if self.auto_mosaic.as_ref().is_some_and(|p| p.job.is_none()) {
            self.auto_mosaic = None;
        }
    }

    /// 文档被外部撤销/重做/橡皮擦/全清改动时解除会话索引绑定（保留 `smart_mask_cache` 免重跑 OCR）。
    pub(super) fn invalidate_smart_mask_session(&mut self) {
        self.smart_mask = None;
        self.pending_cand_toggle = None;
        self.last_blur_obj = None;
    }

    /// 快捷键 `M` 在 7 种模糊与纹理马赛克模式间循环切换；仅在模糊第二行可见时消费。
    pub(super) fn toggle_blur_mosaic(&mut self) -> bool {
        if !self.blur_row_visible() {
            return false;
        }
        let (mode, _) = self.blur_state();
        let next = mode.next();
        self.apply_blur_change(Some(next), None, None);
        self.show_notice_toast(&format!("打码样式：{}", next.label()));
        true
    }

    /// 鼠标滚轮等外部入口调整模糊强度：同步更新实时受管打码块与第二行滑条。
    pub(super) fn apply_blur_radius(&mut self, radius: f32) {
        self.apply_blur_change(None, Some(radius), None);
    }

    /// 处理第二行模糊 / 纹理马赛克 / 纯色 / 智能擦除与智能打码控件动作。
    pub(super) fn on_blur_action(&mut self, action: toolbar::Action) {
        match action {
            toolbar::Action::BlurMosaic => self.apply_blur_change(Some(BlurMode::Mosaic), None, None),
            toolbar::Action::BlurDiamond => self.apply_blur_change(Some(BlurMode::Diamond), None, None),
            toolbar::Action::BlurHexagon => self.apply_blur_change(Some(BlurMode::Hexagon), None, None),
            toolbar::Action::BlurFrosted => self.apply_blur_change(Some(BlurMode::Frosted), None, None),
            toolbar::Action::BlurGaussian => self.apply_blur_change(Some(BlurMode::Gaussian), None, None),
            toolbar::Action::BlurSolid => self.apply_blur_change(Some(BlurMode::Solid), None, None),
            toolbar::Action::BlurInpaint => self.apply_blur_change(Some(BlurMode::Inpaint), None, None),
            toolbar::Action::BlurSolidAutoBg => {
                let next = !self.blur_solid_auto_bg_state();
                self.blur_solid_auto_bg = next;
                let col = if next {
                    AUTO_BG_COLOR
                } else {
                    let c = self.current_color();
                    [c[0], c[1], c[2], 255]
                };
                self.apply_blur_change(Some(BlurMode::Solid), None, Some(col));
                self.show_notice_toast(if next {
                    "纯色遮盖：自动取周边底色"
                } else {
                    "纯色遮盖：使用所选纯色"
                });
            }
            toolbar::Action::BlurRect => {
                self.blur_brush = false;
                self.repaint_toolbar_chrome();
            }
            toolbar::Action::BlurBrush => {
                self.blur_brush = true;
                self.repaint_toolbar_chrome();
            }
            toolbar::Action::AutoMosaicPrivacy => self.trigger_auto_mosaic(AutoMosaicMode::Privacy),
            toolbar::Action::AutoMosaicAvatar => self.trigger_auto_mosaic(AutoMosaicMode::Avatar),
            toolbar::Action::AutoMosaicAll => self.trigger_auto_mosaic(AutoMosaicMode::All),
            toolbar::Action::BlurSize | toolbar::Action::BlurSlider => {}
            _ => {}
        }
    }

    /// 纯色遮盖激活时，点击第二行色点立即切出自动底色并原地刷新所有受管/选中纯色打码块。
    pub(super) fn on_blur_solid_color_picked(&mut self, color: [u8; 4]) {
        if !self.blur_row_visible() || self.blur_state().0 != BlurMode::Solid {
            return;
        }
        self.blur_solid_auto_bg = false;
        self.apply_blur_change(None, None, Some([color[0], color[1], color[2], 255]));
    }

    /// 开始拖动第二行模糊强度滑条（开一次撤销快照，拖动中零历史膨胀）。
    pub(super) fn begin_blur_slider_drag(&mut self, slider_rect: SelRect, x: i32) {
        let (_, start_r) = self.blur_state();
        let targets = self.live_blur_targets();
        let begun = !targets.is_empty();
        if begun {
            self.doc.begin();
        }
        self.blur_slider_drag = Some((slider_rect, start_r, begun));
        self.update_blur_slider_drag(x);
    }

    /// 拖动模糊强度滑条中：按鼠标 X 实时映射强度并原地刷新画布。
    pub(super) fn update_blur_slider_drag(&mut self, x: i32) {
        let Some((slider_rect, _, _)) = self.blur_slider_drag else {
            return;
        };
        let next_r = toolbar::slider_radius_from_x(slider_rect, x, self.ui).clamp(BLUR_RANGE.0, BLUR_RANGE.1);
        if (self.blur_radius - next_r).abs() < 0.01 && self.live_blur_targets().is_empty() {
            return;
        }
        self.blur_radius = next_r;
        let targets = self.live_blur_targets();
        let mut dirty: Option<SelRect> = None;
        let mut changed = false;
        for idx in targets {
            let before = object_clip(&self.doc.objects()[idx]);
            let obj = &mut self.doc.objects_mut()[idx];
            let c = match &mut obj.kind {
                Kind::Blur { mode, radius, .. } => update_blur_fields(mode, radius, None, None, Some(next_r)),
                Kind::BlurBrush {
                    mode,
                    radius,
                    brush_size,
                    ..
                } => update_blur_fields(mode, radius, Some(brush_size), None, Some(next_r)),
                _ => false,
            };
            if c {
                changed = true;
                dirty = union_rect(dirty, Some(before));
                dirty = union_rect(dirty, Some(object_clip(&self.doc.objects()[idx])));
            }
        }
        if changed && let Some(d) = dirty {
            let d = self.doc_rect_to_canvas(d);
            self.repaint(expand_rect(d, 6));
        }
        self.repaint_toolbar_chrome();
    }

    /// 松开滑条：将整次拖动提交为单步撤销。
    pub(super) fn end_blur_slider_drag(&mut self) -> bool {
        let Some((_, start_r, begun)) = self.blur_slider_drag.take() else {
            return false;
        };
        if begun {
            let changed = (self.blur_radius - start_r).abs() > 0.01;
            self.doc.commit(changed);
        }
        self.repaint_toolbar_chrome();
        true
    }

    /// 计算当前干净底图指纹（不计入用户打码块，确保切样式与二次识别不会受模糊块干扰）。
    fn base_fingerprint(&self) -> u64 {
        (self.frame_id << 1) | u64::from(self.show_cursor)
    }

    /// 触发离线智能打码：
    /// 1) 再次点击同模式 → 一键撤掉该批次；
    /// 2) 命中本选区缓存 → 0ms 秒切目标批次（零重跑 OCR、绝不叠加两层）；
    /// 3) 首次触发 → 后台跑一次 OCR + 头像人脸检测，缓存三组结果并立刻应用。
    fn trigger_auto_mosaic(&mut self, mode: AutoMosaicMode) {
        let Some(view_sel) = self.selection else {
            return;
        };
        let doc_sel = self.doc_bounds().unwrap_or(view_sel);
        // 再次点击当前已激活的同模式按钮：干净关闭本批智能打码
        if self
            .smart_mask
            .as_ref()
            .is_some_and(|s| s.mode == mode && s.sel == doc_sel)
        {
            self.remove_active_smart_mask_objects(true);
            self.smart_mask = None;
            self.repaint(expand_rect(view_sel, 6));
            self.repaint_toolbar_chrome();
            self.show_notice_toast("已取消本批智能打码");
            return;
        }
        let fp = self.base_fingerprint();
        if self
            .smart_mask_cache
            .as_ref()
            .is_some_and(|c| c.sel == doc_sel && c.fingerprint == fp)
        {
            self.apply_smart_mask_from_cache(mode);
            return;
        }
        let Some(cropped) = self.clean_selection(view_sel) else {
            return;
        };
        self.auto_mosaic = None;
        let job = ocr::spawn_for_hwnd(cropped.clone(), self.hwnd, WM_AUTO_MOSAIC_RESULT);
        self.auto_mosaic = Some(AutoMosaicPending {
            job: Some(job),
            mode,
            sel: doc_sel,
            fingerprint: fp,
            clean_crop: cropped,
            feedback: None,
        });
        self.repaint_toolbar_chrome();
    }

    /// 后台智能打码回包：一次性预计算并缓存「隐私 / 头像人脸 / 全文」三组候选，立即生效。
    pub(super) fn on_auto_mosaic_reply(&mut self, seq: u64) {
        let Some(outcome) = ocr::take_reply(self.hwnd, seq) else {
            return;
        };
        let Some(pending) = self.auto_mosaic.take() else {
            return;
        };
        if !pending.job.as_ref().is_some_and(|j| j.seq == seq) {
            self.auto_mosaic = Some(pending);
            return;
        }
        if Some(pending.sel) != self.doc_bounds() || self.base_fingerprint() != pending.fingerprint {
            return;
        }
        let AutoMosaicPending {
            mode,
            sel,
            fingerprint,
            clean_crop,
            ..
        } = pending;
        match outcome {
            OcrOutcome::Ready(doc) => {
                let privacy = ocr::privacy::detect_privacy_hits(&doc);
                let all_text = ocr::privacy::detect_all_text_hits(&doc);
                let avatars = ocr::avatar::detect_avatars_and_faces(&clean_crop, &doc);
                self.smart_mask_cache = Some(SmartMaskCache {
                    sel,
                    fingerprint,
                    privacy,
                    avatars,
                    all_text,
                });
                self.apply_smart_mask_from_cache(mode);
            }
            OcrOutcome::MissingModels(_) => {
                // 即使未放 OCR 模型，纯本地头像与人脸检测依然可用
                if mode == AutoMosaicMode::Avatar {
                    let empty = OcrDocument {
                        lines: Vec::new(),
                        paragraphs: Vec::new(),
                        qrs: Vec::new(),
                        barcodes: Vec::new(),
                        engine: String::new(),
                        elapsed_ms: 0,
                        img_w: clean_crop.width(),
                        img_h: clean_crop.height(),
                    };
                    let avatars = ocr::avatar::detect_avatars_and_faces(&clean_crop, &empty);
                    self.smart_mask_cache = Some(SmartMaskCache {
                        sel,
                        fingerprint,
                        privacy: Vec::new(),
                        avatars,
                        all_text: Vec::new(),
                    });
                    self.apply_smart_mask_from_cache(mode);
                } else {
                    self.show_notice_toast("缺少本地 OCR 模型，无法进行文字隐私打码");
                    self.repaint_toolbar_chrome();
                }
            }
            OcrOutcome::Failed(_) => {
                self.show_notice_toast("离线识别失败，请重试");
                self.repaint_toolbar_chrome();
            }
        }
    }

    /// 从当前选区缓存应用指定智能打码类别：原地替换旧批次（绝不重复叠加），并进入细框交互态。
    fn apply_smart_mask_from_cache(&mut self, mode: AutoMosaicMode) {
        let Some(cache) = self.smart_mask_cache.as_ref() else {
            return;
        };
        let sel = cache.sel;
        let raw_hits: Vec<PrivacyHit> = match mode {
            AutoMosaicMode::Privacy => cache.privacy.clone(),
            AutoMosaicMode::Avatar => cache.avatars.clone(),
            AutoMosaicMode::All => cache.all_text.clone(),
        };
        let (sx0, sy0) = (sel.x as f32, sel.y as f32);
        let (sx1, sy1) = ((sel.x + sel.w) as f32, (sel.y + sel.h) as f32);
        let mapped: Vec<(f32, f32, f32, f32, PrivacyKind)> = raw_hits
            .into_iter()
            .filter_map(|hit| {
                let (x0, y0, x1, y1) = hit.rect;
                let a0 = (sx0 + x0).clamp(sx0, sx1);
                let b0 = (sy0 + y0).clamp(sy0, sy1);
                let a1 = (sx0 + x1).clamp(sx0, sx1);
                let b1 = (sy0 + y1).clamp(sy0, sy1);
                (a1 - a0 >= 2.0 && b1 - b0 >= 2.0).then_some((a0, b0, a1, b1, hit.kind))
            })
            .collect();

        let mode_name = match mode {
            AutoMosaicMode::Privacy => "隐私打码",
            AutoMosaicMode::Avatar => "头像与人脸打码",
            AutoMosaicMode::All => "全文打码",
        };
        if mapped.is_empty() {
            self.show_notice_toast(&format!("{mode_name}：当前选区未检出目标"));
            self.repaint_toolbar_chrome();
            return;
        }

        // 单步撤销：先移除上一批智能打码对象，再写入本批新对象（绝不重复叠加）
        self.doc.begin();
        self.remove_active_smart_mask_objects(false);
        let style = self.current_blur_style();
        let radius = self.blur_radius;
        let blur_mode = self.blur_mode;
        let mut items = Vec::with_capacity(mapped.len());
        for (x0, y0, x1, y1, kind) in mapped {
            let obj_idx = self.doc.objects().len();
            self.doc.push(Object {
                kind: Kind::Blur {
                    a: Point::new(x0, y0),
                    b: Point::new(x1, y1),
                    radius,
                    corner: 4.0,
                    mode: blur_mode,
                },
                style,
            });
            items.push(SmartMaskItem {
                rect: (x0, y0, x1, y1),
                kind,
                enabled: true,
                obj_idx: Some(obj_idx),
            });
        }
        self.doc.commit(true);
        self.selected = None;
        self.last_blur_obj = None;
        let count = items.len();
        self.smart_mask = Some(SmartMaskSession {
            mode,
            sel,
            items,
            hover_idx: None,
        });
        let view_sel = self.selection.unwrap_or(sel);
        self.repaint(expand_rect(view_sel, 8));
        self.repaint_toolbar_chrome();
        self.show_notice_toast(&format!("{mode_name}：已检出 {count} 处（单击细框可单独开关）"));
    }

    /// 移除当前 `smart_mask` 会话所管理的全部对象（按索引降序移除，保持其余对象无损）。
    fn remove_active_smart_mask_objects(&mut self, wrap_undo: bool) {
        let mut idxs: Vec<usize> = self
            .smart_mask
            .as_ref()
            .map(|s| {
                s.items
                    .iter()
                    .filter_map(|it| it.obj_idx)
                    .filter(|&i| {
                        self.doc
                            .objects()
                            .get(i)
                            .is_some_and(|o| matches!(o.kind, Kind::Blur { .. }))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if idxs.is_empty() {
            return;
        }
        idxs.sort_unstable_by(|a, b| b.cmp(a));
        idxs.dedup();
        if wrap_undo {
            self.doc.begin();
        }
        for i in idxs {
            self.doc.remove(i);
            if self.selected == Some(i) {
                self.selected = None;
            } else if let Some(s) = self.selected.as_mut()
                && *s > i
            {
                *s -= 1;
            }
        }
        if wrap_undo {
            self.doc.commit(true);
        }
    }

    /// 返回当前应随模式/强度/纯色变更实时联动的模糊对象索引集合：
    /// 激活智能打码批次 + 当前选中模糊对象；两者皆无时联动最近刚画出的手动打码块。
    fn live_blur_targets(&self) -> Vec<usize> {
        let mut out = Vec::new();
        let is_blur = |i: usize| {
            self.doc
                .objects()
                .get(i)
                .is_some_and(|o| matches!(o.kind, Kind::Blur { .. } | Kind::BlurBrush { .. }))
        };
        if let Some(sess) = self.smart_mask.as_ref() {
            for item in &sess.items {
                if item.enabled
                    && let Some(i) = item.obj_idx
                    && is_blur(i)
                    && !out.contains(&i)
                {
                    out.push(i);
                }
            }
        }
        if let Some(i) = self.selected
            && is_blur(i)
            && !out.contains(&i)
        {
            out.push(i);
        }
        if out.is_empty()
            && let Some(i) = self.last_blur_obj
            && is_blur(i)
        {
            out.push(i);
        }
        out
    }

    /// 应用模糊模式、强度或纯色变更：立即联动所有智能打码对象 / 选中模糊对象 / 刚画完的打码块（零重跑 OCR）。
    fn apply_blur_change(&mut self, new_mode: Option<BlurMode>, new_radius: Option<f32>, new_solid: Option<[u8; 4]>) {
        if let Some(m) = new_mode {
            self.blur_mode = m;
        }
        if let Some(r) = new_radius {
            self.blur_radius = r.clamp(BLUR_RANGE.0, BLUR_RANGE.1);
        }
        let effective_solid = new_solid.or_else(|| {
            (new_mode == Some(BlurMode::Solid)).then(|| {
                if self.blur_solid_auto_bg {
                    AUTO_BG_COLOR
                } else {
                    let c = self.current_color();
                    [c[0], c[1], c[2], 255]
                }
            })
        });

        let targets = self.live_blur_targets();
        if !targets.is_empty() {
            let mut dirty: Option<SelRect> = None;
            self.doc.begin();
            let mut changed = false;
            for idx in targets {
                let before = object_clip(&self.doc.objects()[idx]);
                let obj = &mut self.doc.objects_mut()[idx];
                let mut c = match &mut obj.kind {
                    Kind::Blur { mode, radius, .. } => update_blur_fields(mode, radius, None, new_mode, new_radius),
                    Kind::BlurBrush {
                        mode,
                        radius,
                        brush_size,
                        ..
                    } => update_blur_fields(mode, radius, Some(brush_size), new_mode, new_radius),
                    _ => false,
                };
                if let Some(sc) = effective_solid
                    && matches!(
                        obj.kind,
                        Kind::Blur {
                            mode: BlurMode::Solid,
                            ..
                        } | Kind::BlurBrush {
                            mode: BlurMode::Solid,
                            ..
                        }
                    )
                    && (obj.style.color != sc || obj.style.is_gradient())
                {
                    obj.style = obj.style.with_solid(sc);
                    c = true;
                }
                if c {
                    changed = true;
                    dirty = union_rect(dirty, Some(before));
                    dirty = union_rect(dirty, Some(object_clip(&self.doc.objects()[idx])));
                }
            }
            self.doc.commit(changed);
            if changed && let Some(d) = dirty {
                let d = self.doc_rect_to_canvas(d);
                self.repaint(expand_rect(d, 6));
            }
        }
        self.refresh_toolbar();
        self.repaint_toolbar_chrome();
    }

    /// 命中当前智能打码候选细框（仅模糊工具激活且存在候选会话时有效）。
    pub(super) fn hit_smart_mask_candidate(&self, x: i32, y: i32) -> Option<usize> {
        if self.mode.tool() != Some(Tool::Blur) {
            return None;
        }
        if self.edit_scroll.is_some() && !self.selection.is_some_and(|s| s.contains(x, y)) {
            return None;
        }
        let sess = self.smart_mask.as_ref()?;
        let (dx, dy) = self.canvas_to_doc(x, y);
        let (fx, fy) = (dx as f32, dy as f32);
        sess.items.iter().rposition(|it| {
            fx >= it.rect.0 - 2.0 && fx <= it.rect.2 + 2.0 && fy >= it.rect.1 - 2.0 && fy <= it.rect.3 + 2.0
        })
    }

    /// 单击候选项：在「已打码 ↔ 取消打码」间即时切换，同步增删对应 `Kind::Blur` 并维护索引。
    pub(super) fn toggle_smart_mask_candidate(&mut self, cand_idx: usize) {
        let Some((rect, was_enabled, old_obj_idx)) = self
            .smart_mask
            .as_ref()
            .and_then(|s| s.items.get(cand_idx))
            .map(|it| (it.rect, it.enabled, it.obj_idx))
        else {
            return;
        };
        let blur_style = self.current_blur_style();
        let radius = self.blur_radius;
        let blur_mode = self.blur_mode;

        self.doc.begin();
        if was_enabled {
            if let Some(oi) = old_obj_idx
                && self
                    .doc
                    .objects()
                    .get(oi)
                    .is_some_and(|o| matches!(o.kind, Kind::Blur { .. }))
            {
                self.doc.remove(oi);
                if self.selected == Some(oi) {
                    self.selected = None;
                } else if let Some(sel_i) = self.selected.as_mut()
                    && *sel_i > oi
                {
                    *sel_i -= 1;
                }
                if let Some(sess) = self.smart_mask.as_mut() {
                    for it in &mut sess.items {
                        if let Some(ref mut idx) = it.obj_idx
                            && *idx > oi
                        {
                            *idx -= 1;
                        }
                    }
                }
            }
            if let Some(sess) = self.smart_mask.as_mut()
                && let Some(it) = sess.items.get_mut(cand_idx)
            {
                it.enabled = false;
                it.obj_idx = None;
            }
        } else {
            let new_idx = self.doc.objects().len();
            self.doc.push(Object {
                kind: Kind::Blur {
                    a: Point::new(rect.0, rect.1),
                    b: Point::new(rect.2, rect.3),
                    radius,
                    corner: 4.0,
                    mode: blur_mode,
                },
                style: blur_style,
            });
            if let Some(sess) = self.smart_mask.as_mut()
                && let Some(it) = sess.items.get_mut(cand_idx)
            {
                it.enabled = true;
                it.obj_idx = Some(new_idx);
            }
        }
        self.doc.commit(true);
        let dirty = self.doc_rect_to_canvas(SelRect {
            x: rect.0.floor() as i32 - 8,
            y: rect.1.floor() as i32 - 28,
            w: (rect.2 - rect.0).ceil() as i32 + 120,
            h: (rect.3 - rect.1).ceil() as i32 + 36,
        });
        self.repaint(dirty);
        self.repaint_toolbar_chrome();
    }
}

fn object_clip(obj: &Object) -> SelRect {
    let c = crate::render::bounds_to_clip(&obj.bounds());
    SelRect {
        x: c.0,
        y: c.1,
        w: c.2 - c.0,
        h: c.3 - c.1,
    }
}

fn update_blur_fields(
    mode: &mut BlurMode,
    radius: &mut f32,
    brush_size: Option<&mut f32>,
    new_mode: Option<BlurMode>,
    new_radius: Option<f32>,
) -> bool {
    let mut c = false;
    if let Some(m) = new_mode
        && *mode != m
    {
        *mode = m;
        c = true;
    }
    if let Some(r) = new_radius {
        let r = r.clamp(BLUR_RANGE.0, BLUR_RANGE.1);
        if (*radius - r).abs() > 0.01 {
            *radius = r;
            if let Some(bs) = brush_size {
                *bs = (r * 2.0).clamp(18.0, 72.0);
            }
            c = true;
        }
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::ui::Ui;

    #[test]
    fn update_blur_fields_switches_all_modes_and_clamps_radius() {
        let mut mode = BlurMode::Mosaic;
        let mut radius = 14.0;
        let mut brush = 28.0;
        assert!(update_blur_fields(
            &mut mode,
            &mut radius,
            Some(&mut brush),
            Some(BlurMode::Diamond),
            Some(99.0),
        ));
        assert_eq!(mode, BlurMode::Diamond);
        assert_eq!(radius, BLUR_RANGE.1);
        assert_eq!(brush, 72.0);
        assert!(!update_blur_fields(
            &mut mode,
            &mut radius,
            Some(&mut brush),
            Some(BlurMode::Diamond),
            Some(48.0),
        ));
    }

    #[test]
    fn blur_slider_x_maps_endpoints_and_midpoint() {
        let ui = Ui::from_dpi(96);
        let r = SelRect {
            x: 100,
            y: 50,
            w: 88,
            h: 28,
        };
        assert_eq!(toolbar::slider_radius_from_x(r, 100, ui), 4.0);
        assert_eq!(toolbar::slider_radius_from_x(r, 188, ui), 48.0);
        let mid = toolbar::slider_radius_from_x(r, 144, ui);
        assert!((mid - 26.0).abs() <= 1.0, "midpoint should map near 26, got {mid}");
    }

    #[test]
    fn auto_bg_sentinel_distinguishes_explicit_solid_colors() {
        assert!(is_auto_bg_color(AUTO_BG_COLOR));
        assert!(!is_auto_bg_color([0, 0, 0, 255]));
        assert!(!is_auto_bg_color([255, 255, 255, 255]));
    }
}
