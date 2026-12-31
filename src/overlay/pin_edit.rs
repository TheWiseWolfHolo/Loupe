// SPDX-License-Identifier: GPL-3.0-only
//! 贴图编辑模式的输出：完成 = 把烘焙结果写回贴图（跨线程交主窗口），
//! 以及「完成输出」分派（普通截图 → 复制保存，编辑 → 写回贴图）。
//! 从 `annotate` 拆出，控制单文件规模。

impl super::Overlay {
    /// 完成输出：普通截图与长截图独立标注 = 复制并关闭；贴图编辑 = 写回原贴图并关闭。
    /// `Enter` / `空格` / 选区内双击在编辑模式下走这里。
    pub(super) fn finish_output(&mut self) {
        if self.locked_selection && !self.standalone_edit {
            self.on_pin_edit_done();
        } else {
            self.on_copy();
        }
    }

    /// 只交付底图和对象，避免同进程内另外创建、打包、解码一份成品图。
    pub(super) fn on_pin_edit_done(&mut self) {
        let (Some(target), Some(bounds)) = (self.pin_edit_target, self.doc_bounds()) else {
            return;
        };
        let base = match self.edit_scroll.take() {
            Some(scroll) => scroll.full_image,
            None => {
                let Some(pm) = self.edit_source.take() else { return };
                pm
            }
        };
        let mut objects = std::mem::take(&mut self.doc).into_objects();
        for object in &mut objects {
            object.kind.translate(-bounds.x as f32, -bounds.y as f32);
        }
        let (base, objects) = Self::seal_for_transfer(base, objects);
        if let Err(e) = crate::app::delivery::post(
            self.main_hwnd,
            crate::app::delivery::Delivery::Edit { target, base, objects },
        ) {
            use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK};
            crate::app::message_box(Some(self.hwnd), &e, MB_OK | MB_ICONERROR);
        } else {
            self.cancelled = false;
        }
        self.close();
    }
}
