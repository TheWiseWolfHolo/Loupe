// SPDX-License-Identifier: GPL-3.0-only
use super::*;

/// 打包贴图跨线程载荷（`u32 w + u32 h + i32 x + i32 y + RGBA`）：
/// 截图覆盖层与长截图共用，接收端（主线程）经 `from_payload` / `decode_payload` 释放。
pub fn encode_payload(pixmap: &Pixmap, screen_pos: (i32, i32)) -> Result<HGLOBAL, String> {
    encode_payload_with_objects(pixmap, screen_pos, &[])
}

/// 打包贴图跨线程载荷（支持携带非破坏性矢量标注列表，使用向后兼容的 v2 版本头）。
/// `objects` 为空时与 `encode_payload` 输出完全一致的 16 字节纯图像载荷。
pub fn encode_payload_with_objects(
    pixmap: &Pixmap,
    screen_pos: (i32, i32),
    objects: &[crate::editor::Object],
) -> Result<HGLOBAL, String> {
    let bytes = edit::encode_pin_payload_bytes(pixmap, screen_pos, objects)?;
    unsafe {
        let hg = GlobalAlloc(GMEM_MOVEABLE, bytes.len())
            .map_err(|_| "贴图内存分配失败，请关闭部分贴图后重试。".to_string())?;
        let ptr = GlobalLock(hg);
        if ptr.is_null() {
            let _ = GlobalFree(Some(hg));
            return Err("贴图内存锁失败。".into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
        let _ = GlobalUnlock(hg);
        Ok(hg)
    }
}

/// 解码贴图载荷（兼容旧版纯图像载荷与新版 v2 矢量标注载荷），读取后释放句柄。
pub(super) unsafe fn decode_payload_full(hg: HGLOBAL) -> Option<edit::DecodedPinPayload> {
    unsafe {
        let payload = (|| {
            let alloc_len = GlobalSize(hg);
            if alloc_len < 16 {
                return None;
            }
            let ptr = GlobalLock(hg);
            if ptr.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(ptr as *const u8, alloc_len);
            edit::decode_pin_payload_bytes(bytes)
        })();
        let _ = GlobalUnlock(hg);
        let _ = GlobalFree(Some(hg));
        payload
    }
}

/// 解码贴图载荷（兼容旧版纯图像与新版矢量载荷）为像素图与屏幕坐标，读取后释放句柄。
///
/// # Safety
///
/// `hg` 须是 `encode_payload` 或 `encode_payload_with_objects` 返回的未释放句柄，调用方在此交出所有权。
pub unsafe fn decode_payload(hg: HGLOBAL) -> Option<(Pixmap, (i32, i32))> {
    let decoded = unsafe { decode_payload_full(hg)? };
    if decoded.objects.is_empty() {
        return Some((decoded.pixmap, decoded.pos));
    }
    let premul_data = scale::premultiply_rgba(decoded.pixmap.data());
    let size = tiny_skia::IntSize::from_wh(decoded.pixmap.width(), decoded.pixmap.height())?;
    let clean = Pixmap::from_vec(premul_data, size)?;
    let baked = tools::bake_clean_with_annotations(&clean, &decoded.objects);
    let straight = scale::unpremultiply_pixmap(&baked)?;
    Some((straight, decoded.pos))
}
