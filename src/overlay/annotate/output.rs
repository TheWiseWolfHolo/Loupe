// SPDX-License-Identifier: GPL-3.0-only
//! 标注输出入口：复制 / 保存 / 贴图 / 长截图。
//! 从 `annotate` 拆出，控制单文件规模；状态、工具栏动作与取消见 `super`。

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

use crate::overlay::{geometry::SelRect, surface::crop_pixmap};
use crate::{output, render};

/// 覆盖层画布坐标 → 屏幕坐标（物理像素）。
///
/// 覆盖层铺满整个虚拟屏，画布原点在虚拟屏左上角；`SM_XVIRTUALSCREEN` 在
/// 「副屏在左 / 在上」的布局里是负数。贴图、长截图和 OCR 共用此转换，
/// 避免在多显示器布局里漏加画布原点。
pub(in crate::overlay) fn to_screen(sel: SelRect, origin_x: i32, origin_y: i32) -> (i32, i32) {
    (origin_x + sel.x, origin_y + sel.y)
}

/// 将覆盖层画布坐标系中的矢量标注对象列表归一化到选区局部坐标系（平移 `(-sel.x, -sel.y)`）。
pub(in crate::overlay) fn normalize_objects_for_selection(
    objects: &[crate::editor::Object],
    sel: SelRect,
) -> Vec<crate::editor::Object> {
    let mut normalized = objects.to_vec();
    for obj in &mut normalized {
        obj.kind.translate(-sel.x as f32, -sel.y as f32);
    }
    normalized
}

/// 对裁剪后的 straight RGBA 像素图烘焙矢量标注；存在不规则透明掩码时先转预乘再烘焙最后还原 straight RGBA，
/// 保证抗锯齿半透明边界与透明区域上的标注合成无暗边或亮度过冲。
fn bake_masked_selection(
    cropped: &mut tiny_skia::Pixmap,
    objects: &[crate::editor::Object],
    sel: SelRect,
    has_mask: bool,
) {
    if objects.is_empty() {
        return;
    }
    if has_mask {
        super::super::irregular::premultiply_in_place(cropped);
        render::bake_objects(cropped, objects, (sel.x, sel.y));
        super::super::irregular::unpremultiply_in_place(cropped);
    } else {
        render::bake_objects(cropped, objects, (sel.x, sel.y));
    }
}

/// 导出美化卡片（存在透明掩码时先将 straight RGBA 转为预乘，确保抗锯齿边缘与暖色底板干净融合）。
fn apply_beautify_for_selection(
    raw: &tiny_skia::Pixmap,
    cfg: &crate::render::beautify::BeautifyConfig,
    dark: bool,
    has_mask: bool,
) -> tiny_skia::Pixmap {
    if has_mask {
        let mut premul = raw.clone();
        super::super::irregular::premultiply_in_place(&mut premul);
        render::beautify::apply_beautify(&premul, cfg, dark)
    } else {
        render::beautify::apply_beautify(raw, cfg, dark)
    }
}

impl super::super::Overlay {
    pub(in crate::overlay) fn export_context(&self, w: u32, h: u32) -> output::quick::TemplateContext {
        if self.private
            || self.series.masked
            || self.history_idx.is_some()
            || self.doc.objects().iter().any(super::super::history::is_cover)
        {
            output::quick::TemplateContext {
                width: w,
                height: h,
                process_name: None,
                window_title: None,
            }
        } else {
            output::quick::snapshot_context(w, h)
        }
    }

    /// 未烘焙标注的干净选区像素图：裁剪选区 → 可选合成鼠标指针 → 可选施加不规则/多窗口透明掩码。
    /// 滚动长图编辑模式下直接返回 1:1 原始分辨率完整底图，绝不截断到视口。
    /// 供 `F3` 非破坏性矢量贴图与 `raw_baked_selection` 共用，全程输出 straight RGBA。
    pub(in crate::overlay) fn clean_selection(&self, sel: SelRect) -> Option<tiny_skia::Pixmap> {
        if let Some(es) = self.edit_scroll.as_ref() {
            return Some(es.full_image.clone());
        }
        if let Some(pixels) = &self.edit_source {
            return Some(pixels.clone());
        }
        let mut cropped = crop_pixmap(&self.original, sel)?;
        if self.show_cursor
            && let Some(cur) = self.captured_cursor.as_ref()
        {
            super::super::cursor_capture::composite_cursor(&mut cropped, cur, -sel.x, -sel.y);
        }
        if let Some(mask) = self.irregular_mask.as_ref() {
            mask.apply_to_cropped(&mut cropped, sel);
        }
        Some(cropped)
    }

    /// 原始烘焙像素图（不含导出美化圆角/阴影外框）：裁剪选区 → 可选合成鼠标指针 → 不规则透明掩码 → 烘焙标注。
    /// 供 OCR、智能打码、快捷识别导出与贴图编辑使用，保持坐标与选区 1:1 严格对齐。
    pub(in crate::overlay) fn raw_baked_selection(&self, sel: SelRect) -> Option<tiny_skia::Pixmap> {
        let mut cropped = self.clean_selection(sel)?;
        let bake_sel = self.doc_bounds().unwrap_or(sel);
        let has_alpha = self.irregular_mask.is_some()
            || self.edit_source.is_some()
            || self.edit_scroll.as_ref().is_some_and(|es| es.has_transparency);
        bake_masked_selection(&mut cropped, self.doc.objects(), bake_sel, has_alpha);
        Some(cropped)
    }

    /// 输出用像素图：裁剪并烘焙选区；若开启了美化模式（`B` 键），叠加圆角裁剪、柔影与暖底留白。
    pub(in crate::overlay) fn baked_selection(&self, sel: SelRect) -> Option<tiny_skia::Pixmap> {
        let raw = self.raw_baked_selection(sel)?;
        if self.beautify.enabled {
            let dark = self.palette.bg[0] < 128;
            let has_alpha = self.irregular_mask.is_some()
                || self.edit_source.is_some()
                || self.edit_scroll.as_ref().is_some_and(|es| es.has_transparency);
            return Some(apply_beautify_for_selection(&raw, &self.beautify, dark, has_alpha));
        }
        Some(raw)
    }

    /// 在覆盖层确认输出前暂存前台窗口进程与标题，供随后写入截图历史索引。
    pub(in crate::overlay) fn stage_history_commit(&mut self) {
        if self.agent_pick.is_some() || self.locked_selection || self.private || self.history_idx.is_some() {
            return;
        }
        let meta = output::quick::foreground_snapshot();
        self.history
            .stage_meta(meta.process.unwrap_or_default(), meta.title.unwrap_or_default());
    }

    /// 覆盖层以外不可揭开已发布的遮盖。按原有层次合成到最后一个遮盖，
    /// 顶层水印与聚光灯保持矢量可编辑（避免双重暗化与失去水印编辑能力），后续说明仍可编辑。
    pub(in crate::overlay) fn seal_for_transfer(
        mut pixels: tiny_skia::Pixmap,
        objects: Vec<crate::editor::Object>,
    ) -> (tiny_skia::Pixmap, Vec<crate::editor::Object>) {
        if let Some(last) = objects.iter().rposition(super::super::history::is_cover) {
            let mut to_bake = Vec::with_capacity(last + 1);
            let mut kept = Vec::with_capacity(objects.len());
            for (idx, obj) in objects.into_iter().enumerate() {
                if idx <= last
                    && !matches!(
                        obj.kind,
                        crate::editor::Kind::Watermark { .. } | crate::editor::Kind::Glow { .. }
                    )
                {
                    to_bake.push(obj);
                } else {
                    kept.push(obj);
                }
            }
            super::super::irregular::premultiply_in_place(&mut pixels);
            render::bake_objects(&mut pixels, &to_bake, (0, 0));
            super::super::irregular::unpremultiply_in_place(&mut pixels);
            return (pixels, kept);
        }
        (pixels, objects)
    }

    pub(in crate::overlay) fn on_pin(&mut self) {
        if self.agent_pick.is_some() {
            return;
        }
        let Some(sel) = self.output_anchor() else { return };
        if crate::pin::count() >= crate::pin::MAX_PINS {
            self.show_notice_toast("贴图数量已达上限，选区已保留");
            return;
        }
        let (sx, sy) = to_screen(sel, self.capture.origin_x, self.capture.origin_y);
        let (pixels, objects, pad) = if !self.series.pieces.is_empty() {
            let Some(pm) = self.combined_selection() else { return };
            (pm, Vec::new(), 0)
        } else if self.beautify.enabled {
            let Some(pm) = self.baked_selection(sel) else { return };
            (pm, Vec::new(), self.beautify.padding as i32)
        } else {
            let Some(pm) = self.clean_selection(sel) else { return };
            let bounds = self.doc_bounds().unwrap_or(sel);
            let objects = normalize_objects_for_selection(self.doc.objects(), bounds);
            let (base, objects) = Self::seal_for_transfer(pm, objects);
            (base, objects, 0)
        };
        let source = self.capture_source(sel);
        let item = crate::app::delivery::Delivery::Pin {
            source,
            completion: Some(self.begin_output(false, Some(crate::overlay::repeat::Action::Pin))),
            pixels,
            objects,
            origin: (sx - pad, sy - pad),
            ocr: false,
            private: self.private,
        };
        if let Err(e) = crate::app::delivery::post(self.main_hwnd, item) {
            self.on_quick_saved();
            self.show_notice_toast(&e);
        }
    }

    /// 长截图：记录屏幕坐标选区并关闭覆盖层，由 app 线程启动拼接。
    pub(in crate::overlay) fn on_longshot(&mut self) {
        if self.private {
            self.show_notice_toast("私密截图期间不启动新采集，请退出后再操作");
            return;
        }
        if self.agent_pick.is_some() {
            return;
        }
        if let Some(sel) = self.selection {
            let (x, y) = to_screen(sel, self.capture.origin_x, self.capture.origin_y);
            self.viewport = Some((x, y, sel.w as u32, sel.h as u32));
            self.cancelled = false;
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// 录制屏幕（GIF / WebP / MP4）：记录屏幕坐标选区并关闭覆盖层，由 app 线程启动录屏。
    pub(in crate::overlay) fn on_record(&mut self) {
        if self.private {
            self.show_notice_toast("私密截图期间不启动新采集，请退出后再操作");
            return;
        }
        if self.agent_pick.is_some() {
            return;
        }
        if let Some(sel) = self.selection {
            let (x, y) = to_screen(sel, self.capture.origin_x, self.capture.origin_y);
            self.record_viewport = Some((x, y, sel.w as u32, sel.h as u32));
            self.cancelled = false;
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Enter / Ctrl+C：复制到剪贴板并关闭。
    pub(in crate::overlay) fn on_copy(&mut self) {
        if !self.series.pieces.is_empty() {
            self.finish_series();
            return;
        }
        if self.agent_pick.is_some() && self.selection.is_none() {
            return;
        }
        if let Some(sel) = self.selection {
            let Some(cropped) = self.baked_selection(sel) else {
                return;
            };
            if let Some(pick) = &self.agent_pick {
                let pad = if self.beautify.enabled {
                    self.beautify.padding as i32
                } else {
                    0
                };
                let (x, y) = to_screen(sel, self.capture.origin_x, self.capture.origin_y);
                let _ = pick.send(Ok(crate::agent::ops::CapturedImage {
                    pixmap: cropped,
                    origin: (x - pad, y - pad),
                    source: crate::agent::ops::SOURCE_DESKTOP,
                }));
            } else {
                self.publish_selection(sel, cropped, super::super::quicksave::Destination::Copy, false);
                return;
            }
        }
        self.cancelled = self.selection.is_none();
        if !self.cancelled {
            self.stage_history_commit();
        }
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    /// Ctrl+S / 工具栏保存按钮：弹原生另存为对话框，按所选格式保存。
    /// 用户取消时保留覆盖层（可继续标注），不算截图完成。
    pub(in crate::overlay) fn on_save(&mut self) {
        if self.agent_pick.is_some() {
            return;
        }
        let Some(sel) = self.output_anchor() else {
            return;
        };
        // 预填文件名：优先用快速保存的文件名模板（只取文件名段，支持 $process$/$title$/$w$/$h$/$uuid7$），
        // 没配置时回退到遗留命名模板；格式用上次保存的（首次为 PNG）
        let (out_w, out_h) = self
            .doc_bounds()
            .map_or((sel.w.max(0) as u32, sel.h.max(0) as u32), |b| {
                (b.w.max(0) as u32, b.h.max(0) as u32)
            });
        let ext = self.save.last_ext.as_deref().unwrap_or("png").to_string();
        let save_ctx = self.export_context(out_w, out_h);
        let name = match self.save.name_template.as_deref() {
            Some(t) => output::quick::file_stem_with_ctx(t, &output::quick::TimeParts::now(), Some(&save_ctx)),
            None => output::base_name(self.save.name_style),
        };
        let name = format!("{name}.{ext}");
        // 初始目录：上次保存过的目录优先，否则默认截图目录；
        // 都不存在时传 None，交给系统自己记住的位置。
        let dir = self
            .save
            .last_dir
            .as_ref()
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(output::default_save_dir);
        let dir = dir.is_dir().then_some(dir);
        let chosen = crate::app::filedlg::pick_save_file(self.hwnd, dir.as_deref(), &name, &ext);
        // 对话框盖在覆盖层之上：关闭后整屏重绘，否则留下对话框残影
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        self.repaint(SelRect {
            x: 0,
            y: 0,
            w: vw,
            h: vh,
        });
        let Some(path) = chosen else {
            return;
        };
        // 记住本次格式与目录：下次打开对话框时默认选中/定位
        if !self.private
            && let Some(e) = path.extension().and_then(|e| e.to_str())
        {
            crate::output::recent::last_save_ext_store(e);
        }
        if !self.private
            && let Some(parent) = path.parent()
        {
            crate::output::recent::last_save_dir_store(parent);
        }
        let Some(cropped) = self.combined_selection() else {
            return;
        };
        self.publish_selection(sel, cropped, super::super::quicksave::Destination::Save(path), false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sel(x: i32, y: i32) -> SelRect {
        SelRect { x, y, w: 10, h: 10 }
    }

    /// 画布原点在虚拟屏左上角：主屏在左上时恒等，副屏为负时必须整体平移。
    /// 贴图漏掉这一步就是第 1 点（多显示器下贴图不平移）。
    #[test]
    fn to_screen_adds_virtual_screen_origin() {
        assert_eq!(to_screen(sel(100, 200), 0, 0), (100, 200), "单屏恒等");
        assert_eq!(
            to_screen(sel(100, 200), -1920, 0),
            (-1820, 200),
            "副屏在左侧（虚拟屏原点为负）时必须平移"
        );
        assert_eq!(to_screen(sel(0, 0), 1920, -200), (1920, -200), "原点在左上以外同样生效");
    }

    #[test]
    fn normalize_objects_shifts_coordinates_by_negative_selection_origin() {
        use crate::editor::{Kind, Object, Point, Style};

        let objects = vec![
            Object {
                kind: Kind::Rect {
                    a: Point::new(150.0, 220.0),
                    b: Point::new(260.0, 300.0),
                    radius: 4.0,
                    filled: false,
                },
                style: Style::new([217, 119, 87, 255], 3.0),
            },
            Object {
                kind: Kind::arrow(Point::new(140.0, 210.0), Point::new(230.0, 270.0)),
                style: Style::new([30, 136, 229, 255], 2.0),
            },
        ];
        let normalized = normalize_objects_for_selection(
            &objects,
            SelRect {
                x: 100,
                y: 200,
                w: 300,
                h: 200,
            },
        );
        assert_eq!(
            normalized[0].kind,
            Kind::Rect {
                a: Point::new(50.0, 20.0),
                b: Point::new(160.0, 100.0),
                radius: 4.0,
                filled: false,
            }
        );
        let Kind::Arrow { from, to, .. } = normalized[1].kind else {
            panic!("应仍为箭头对象");
        };
        assert_eq!(from, Point::new(40.0, 10.0));
        assert_eq!(to, Point::new(130.0, 70.0));
    }

    #[test]
    fn masked_selection_bakes_annotations_and_beautify_without_halo() {
        use crate::editor::{Kind, Object, Point, Style};
        use crate::overlay::irregular::IrregularMask;
        use crate::render::beautify::{BACKDROP_LIGHT, BeautifyConfig};

        let sel = SelRect {
            x: 10,
            y: 10,
            w: 100,
            h: 100,
        };
        let mask = IrregularMask::Polygon(vec![(20.0, 20.0), (100.0, 20.0), (100.0, 100.0), (20.0, 60.0)]);
        let mut pm = tiny_skia::Pixmap::new(100, 100).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(245, 240, 230, 255));
        mask.apply_to_cropped(&mut pm, sel);

        let obj = Object {
            kind: Kind::Rect {
                a: Point::new(40.0, 40.0),
                b: Point::new(80.0, 70.0),
                radius: 0.0,
                filled: true,
            },
            style: Style::new([217, 119, 87, 255], 2.0),
        };
        bake_masked_selection(&mut pm, &[obj], sel, true);

        let at = |p: &tiny_skia::Pixmap, x: u32, y: u32| {
            let o = ((y * p.width() + x) * 4) as usize;
            let d = p.data();
            [d[o], d[o + 1], d[o + 2], d[o + 3]]
        };
        // 掩码外角保持透明零像素
        assert_eq!(at(&pm, 4, 92), [0, 0, 0, 0]);
        // 标注覆盖区正确渲染陶土色
        assert_eq!(at(&pm, 50, 45), [217, 119, 87, 255]);

        // 美化卡片在透明外角处干净透出浅暖底板色，无亮边或暗边
        let cfg = BeautifyConfig {
            enabled: true,
            radius: 12,
            padding: 16,
            shadow: false,
        };
        let beautified = apply_beautify_for_selection(&pm, &cfg, false, true);
        assert_eq!(at(&beautified, 16 + 4, 16 + 92), BACKDROP_LIGHT);
        assert_eq!(at(&beautified, 16 + 50, 16 + 45), [217, 119, 87, 255]);
    }
}
