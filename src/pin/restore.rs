// SPDX-License-Identifier: GPL-3.0-only
use super::*;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct RestoreClosedOutcome<T> {
    pub(super) restored: Option<T>,
    pub(super) skipped_corrupt: usize,
    pub(super) last_error: Option<String>,
}

/// 逐条弹出已关闭贴图栈，自动跳过读取或解码失败的损坏条目，直至成功恢复或栈空。
pub(super) fn pop_next_valid_closed_pin<P, D, R, F, T, Image>(
    mut peek_latest: P,
    mut decode: D,
    mut remove_entry: R,
    mut create_pin: F,
) -> RestoreClosedOutcome<T>
where
    P: FnMut() -> Option<history::ClosedPin>,
    D: FnMut(&Path) -> Result<Image, String>,
    R: FnMut(&Path, bool) -> std::io::Result<()>,
    F: FnMut(Image, (i32, i32)) -> Result<T, String>,
{
    let mut skipped_corrupt = 0usize;
    let mut last_error = None;
    let mut guard_iters = 0usize;
    while let Some(closed) = peek_latest() {
        guard_iters += 1;
        if guard_iters > 128 {
            break;
        }
        match decode(&closed.path) {
            Ok(pixmap) => match create_pin(pixmap, (closed.x, closed.y)) {
                Ok(value) => {
                    if let Err(e) = remove_entry(&closed.path, true) {
                        eprintln!("[loupe] 清理已恢复的贴图记录失败：{e}");
                    }
                    return RestoreClosedOutcome {
                        restored: Some(value),
                        skipped_corrupt,
                        last_error,
                    };
                }
                Err(e) => {
                    last_error = Some(e);
                    return RestoreClosedOutcome {
                        restored: None,
                        skipped_corrupt,
                        last_error,
                    };
                }
            },
            Err(e) => {
                skipped_corrupt += 1;
                last_error = Some(e);
                if remove_entry(&closed.path, false).is_err() {
                    break;
                }
            }
        }
    }
    RestoreClosedOutcome {
        restored: None,
        skipped_corrupt,
        last_error,
    }
}

/// 恢复最近关闭的一张贴图到原屏幕位置，成功返回 `true`。
/// 栈顶条目损坏或不可读时自动跳过并清理坏项，继续尝试下一条有效历史。
pub fn restore_last(hinstance: HINSTANCE, show_border: bool) -> bool {
    if pins().len() >= MAX_PINS {
        message_box(
            None,
            &format!("贴图数量已达上限（{MAX_PINS} 张）。\n请关闭部分贴图后再试。"),
            MB_OK | MB_ICONERROR,
        );
        return false;
    }
    let outcome = pop_next_valid_closed_pin(
        history::latest,
        persist::decode_document,
        |path, restored| {
            if restored {
                history::remove(path)
            } else {
                history::skip_unreadable(path);
                Ok(())
            }
        },
        |(pm, objects), pos| {
            create_document(
                pm,
                objects,
                hinstance,
                PinPosition::Original,
                Some(pos),
                show_border,
                Recognition::Quiet,
                false,
            )
        },
    );
    match outcome.restored {
        Some(hwnd) => {
            if outcome.skipped_corrupt > 0
                && let Some(win) = unsafe { dib::pin_from(hwnd) }
            {
                win.show_toast(format!("已跳过 {} 条损坏贴图记录", outcome.skipped_corrupt));
            }
            true
        }
        None => {
            if outcome.skipped_corrupt > 0 {
                message_box(
                    None,
                    &format!(
                        "已跳过 {} 条损坏的贴图记录，没有可恢复的贴图。",
                        outcome.skipped_corrupt
                    ),
                    MB_OK | MB_ICONERROR,
                );
            } else if let Some(err) = outcome.last_error {
                message_box(None, &format!("恢复贴图失败：{err}"), MB_OK | MB_ICONERROR);
            }
            false
        }
    }
}
