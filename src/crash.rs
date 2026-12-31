// SPDX-License-Identifier: GPL-3.0-only
//! 轻量纯本地崩溃转储（Minidump）：
//! - 仅安装 Win32 `SetUnhandledExceptionFilter`，零后台线程、零常驻内存、零网络上报；
//! - `dbghelp.dll` 仅在异常回调触发时动态 `LoadLibraryW` 加载，主程序零静态导入；
//! - 崩溃文件落盘至 `%TEMP%\loupe\crash-<version>-<role>-<pid>-<unix_secs>.dmp`（使用 `CREATE_NEW` 防碰撞），
//!   写入成功后再自动轮转最多保留 2 份有效转储。

use std::ffi::c_void;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, FreeLibrary, GetLastError, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_BEGIN, FILE_GENERIC_WRITE, FILE_SHARE_MODE, SetEndOfFile,
    SetFilePointerEx,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId};
use windows::core::{PCWSTR, s, w};

const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
const MINI_DUMP_NORMAL: u32 = 0x0000_0000;
const MINI_DUMP_WITH_THREAD_INFO: u32 = 0x0000_1000;
const DUMP_PREFIX: &str = "crash-";
const DUMP_SUFFIX: &str = ".dmp";
/// 磁盘上允许保留的崩溃转储上限；新转储写入成功后再裁剪至 `MAX_CRASH_DUMPS` 份。
const MAX_CRASH_DUMPS: usize = 2;
/// 同一进程同秒多次触发时的最大防碰撞后缀尝试次数。
const MAX_COLLISION_ATTEMPTS: u32 = 64;

static IN_CRASH_HANDLER: AtomicBool = AtomicBool::new(false);
static IS_OCR_WORKER: AtomicBool = AtomicBool::new(false);

/// 对应 Win32 `<dbghelp.h>` 的 `MINIDUMP_EXCEPTION_INFORMATION`（带 `pshpack4` 4 字节对齐）。
#[repr(C, packed(4))]
struct MiniDumpExceptionInfo {
    thread_id: u32,
    exception_pointers: *const c_void,
    client_pointers: i32,
}

type UnhandledExceptionFilter = unsafe extern "system" fn(*const c_void) -> i32;
type MiniDumpWriteDumpFn = unsafe extern "system" fn(
    h_process: HANDLE,
    process_id: u32,
    h_file: HANDLE,
    dump_type: u32,
    exception_param: *const MiniDumpExceptionInfo,
    user_stream_param: *const c_void,
    callback_param: *const c_void,
) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetUnhandledExceptionFilter(
        lp_top_level_exception_filter: Option<UnhandledExceptionFilter>,
    ) -> Option<UnhandledExceptionFilter>;
}

/// 在进程启动最早期安装顶层未处理异常过滤器，自动按命令行识别主进程或 `--ocr-worker` 子进程。
pub fn install_handler() {
    let is_worker = detect_is_ocr_worker_from_args(std::env::args());
    install_handler_with_role(is_worker);
}

/// 以显式进程角色安装顶层未处理异常过滤器（`is_ocr_worker = true` 记为 `"ocr-worker"`，否则 `"main"`）。
pub fn install_handler_with_role(is_ocr_worker: bool) {
    IS_OCR_WORKER.store(is_ocr_worker, Ordering::Relaxed);
    unsafe {
        let _ = SetUnhandledExceptionFilter(Some(unhandled_exception_filter));
    }
}

fn detect_is_ocr_worker_from_args<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter()
        .nth(1)
        .is_some_and(|arg| arg.as_ref() == crate::ocr::worker::WORKER_FLAG)
}

fn current_role() -> &'static str {
    if IS_OCR_WORKER.load(Ordering::Relaxed) {
        "ocr-worker"
    } else {
        "main"
    }
}

/// 返回本地崩溃转储目录：`%TEMP%\loupe`。
pub(crate) fn crash_dump_dir() -> PathBuf {
    std::env::temp_dir().join(crate::brand::CONFIG_DIR_NAME)
}

/// 生成崩溃转储文件名：`crash-<version>-<role>-<pid>-<unix_secs>.dmp`（冲突时追加 `-<seq>`）。
pub(crate) fn format_dump_filename(version: &str, role: &str, pid: u32, unix_secs: u64, collision_seq: u32) -> String {
    if collision_seq == 0 {
        format!("{DUMP_PREFIX}{version}-{role}-{pid}-{unix_secs}{DUMP_SUFFIX}")
    } else {
        format!("{DUMP_PREFIX}{version}-{role}-{pid}-{unix_secs}-{collision_seq}{DUMP_SUFFIX}")
    }
}

/// 清理旧的 `crash-*.dmp` 文件，仅保留最新的 `max_keep` 份，忽略不匹配文件与子目录。
pub(crate) fn prune_old_crash_dumps(dir: &Path, max_keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut dumps: Vec<(SystemTime, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !(name.starts_with(DUMP_PREFIX) && name.ends_with(DUMP_SUFFIX)) {
            continue;
        }
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        dumps.push((modified, name, path));
    }
    // 新到旧排序：优先按修改时间降序，时间相同时按文件名降序确保确定性。
    dumps.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, old_path) in dumps.into_iter().skip(max_keep) {
        let _ = fs::remove_file(old_path);
    }
}

fn create_unique_dump_file(
    dir: &Path,
    version: &str,
    role: &str,
    pid: u32,
    unix_secs: u64,
) -> Option<(PathBuf, HANDLE)> {
    for seq in 0..MAX_COLLISION_ATTEMPTS {
        let dump_path = dir.join(format_dump_filename(version, role, pid, unix_secs, seq));
        let wide_path: Vec<u16> = dump_path.as_os_str().encode_wide().chain([0]).collect();
        let created = unsafe {
            CreateFileW(
                PCWSTR(wide_path.as_ptr()),
                FILE_GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                None,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        match created {
            Ok(hfile) => return Some((dump_path, hfile)),
            Err(_) => {
                let err = unsafe { GetLastError() };
                if err == ERROR_FILE_EXISTS || err == ERROR_ALREADY_EXISTS {
                    continue;
                }
                return None;
            }
        }
    }
    None
}

fn finalize_dump_write(dir: &Path, dump_path: &Path, wrote_ok: bool) {
    if wrote_ok {
        prune_old_crash_dumps(dir, MAX_CRASH_DUMPS);
    } else {
        let _ = fs::remove_file(dump_path);
    }
}

unsafe extern "system" fn unhandled_exception_filter(exception_pointers: *const c_void) -> i32 {
    if IN_CRASH_HANDLER
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return EXCEPTION_CONTINUE_SEARCH;
    }

    write_minidump(exception_pointers);
    EXCEPTION_CONTINUE_SEARCH
}

fn write_minidump(exception_pointers: *const c_void) {
    let dir = crash_dump_dir();
    if fs::create_dir_all(&dir).is_err() {
        return;
    }

    let unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let pid = unsafe { GetCurrentProcessId() };
    let role = current_role();
    let Some((dump_path, hfile)) = create_unique_dump_file(&dir, env!("CARGO_PKG_VERSION"), role, pid, unix_secs)
    else {
        return;
    };

    let mut wrote_ok = false;
    unsafe {
        if let Ok(dbghelp) = LoadLibraryW(w!("dbghelp.dll")) {
            if let Some(proc) = GetProcAddress(dbghelp, s!("MiniDumpWriteDump")) {
                let write_dump: MiniDumpWriteDumpFn = std::mem::transmute(proc);
                let ex_info = MiniDumpExceptionInfo {
                    thread_id: GetCurrentThreadId(),
                    exception_pointers,
                    client_pointers: 0,
                };
                let ex_ptr = if exception_pointers.is_null() {
                    std::ptr::null()
                } else {
                    &ex_info as *const MiniDumpExceptionInfo
                };
                let process = GetCurrentProcess();

                let ok = write_dump(
                    process,
                    pid,
                    hfile,
                    MINI_DUMP_WITH_THREAD_INFO,
                    ex_ptr,
                    std::ptr::null(),
                    std::ptr::null(),
                );
                if ok != 0 {
                    wrote_ok = true;
                } else {
                    let _ = SetFilePointerEx(hfile, 0, None, FILE_BEGIN);
                    let _ = SetEndOfFile(hfile);
                    let retry = write_dump(
                        process,
                        pid,
                        hfile,
                        MINI_DUMP_NORMAL,
                        ex_ptr,
                        std::ptr::null(),
                        std::ptr::null(),
                    );
                    wrote_ok = retry != 0;
                }
            }
            let _ = FreeLibrary(dbghelp);
        }
        let _ = CloseHandle(hfile);
    }

    finalize_dump_write(&dir, &dump_path, wrote_ok);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::time::Duration;

    fn make_temp_test_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("loupe-crash-test-{tag}-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&dir).expect("创建测试目录失败");
        dir
    }

    #[test]
    fn minidump_exception_info_matches_win32_packed4_abi() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<MiniDumpExceptionInfo>(), 16);
        #[cfg(target_pointer_width = "32")]
        assert_eq!(std::mem::size_of::<MiniDumpExceptionInfo>(), 12);
    }

    #[test]
    fn formats_dump_filename_with_role_pid_and_collision_suffix() {
        assert_eq!(
            format_dump_filename("0.19.0", "main", 4210, 1_764_000_000, 0),
            "crash-0.19.0-main-4210-1764000000.dmp"
        );
        assert_eq!(
            format_dump_filename("0.19.0", "ocr-worker", 8844, 1_764_000_000, 0),
            "crash-0.19.0-ocr-worker-8844-1764000000.dmp"
        );
        assert_eq!(
            format_dump_filename("0.19.0", "ocr-worker", 8844, 1_764_000_000, 2),
            "crash-0.19.0-ocr-worker-8844-1764000000-2.dmp"
        );
        let dir = crash_dump_dir();
        assert_eq!(dir.file_name().and_then(|n| n.to_str()), Some("loupe"));
    }

    #[test]
    fn detects_ocr_worker_role_from_cli_args() {
        assert!(detect_is_ocr_worker_from_args([
            "loupe.exe",
            "--ocr-worker",
            r"C:\Users\Alice\AppData\Roaming\loupe\models",
        ]));
        assert!(!detect_is_ocr_worker_from_args(["loupe.exe"]));
        assert!(!detect_is_ocr_worker_from_args(["loupe.exe", "mcp"]));
    }

    #[test]
    fn create_unique_dump_file_uses_create_new_and_avoids_overwriting() {
        let dir = make_temp_test_dir("unique");

        let (p1, h1) =
            create_unique_dump_file(&dir, "0.19.0", "main", 1234, 1_764_000_001).expect("首次创建转储文件应成功");
        unsafe {
            let _ = CloseHandle(h1);
        }
        fs::write(&p1, b"first-dump").unwrap();

        let (p2, h2) =
            create_unique_dump_file(&dir, "0.19.0", "main", 1234, 1_764_000_001).expect("同秒碰撞时应自动分配后缀文件");
        unsafe {
            let _ = CloseHandle(h2);
        }
        fs::write(&p2, b"second-dump").unwrap();

        assert_ne!(p1, p2);
        assert!(p1.file_name().unwrap().to_str().unwrap().ends_with("-1764000001.dmp"));
        assert!(p2.file_name().unwrap().to_str().unwrap().ends_with("-1764000001-1.dmp"));
        assert_eq!(fs::read(&p1).unwrap(), b"first-dump", "已有转储不得被覆写");
        assert_eq!(fs::read(&p2).unwrap(), b"second-dump");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn finalize_dump_write_prunes_only_after_success_and_preserves_prior_on_failure() {
        let dir = make_temp_test_dir("post-write-rotate");
        let base = UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        let older = dir.join("crash-0.19.0-main-100-100.dmp");
        let newer = dir.join("crash-0.19.0-ocr-worker-200-200.dmp");
        for (p, offset, content) in [(&older, 100u64, b"old-valid"), (&newer, 200u64, b"new-valid")] {
            fs::write(p, content).unwrap();
            let f = File::options().write(true).open(p).unwrap();
            f.set_modified(base + Duration::from_secs(offset)).unwrap();
        }

        // 模拟第 3 次写入失败：删除空/残缺新文件，先前 2 份有效转储必须完整保留
        let failed = dir.join("crash-0.19.0-main-300-300.dmp");
        fs::write(&failed, b"").unwrap();
        finalize_dump_write(&dir, &failed, false);
        assert!(!failed.exists(), "失败的残缺转储应立即清理");
        assert!(older.exists(), "写入失败绝不能删除上一份有效转储");
        assert!(newer.exists(), "写入失败绝不能删除最新有效转储");

        // 模拟第 3 次写入成功：写入成功后再轮转，仅保留最新 2 份
        let succeeded = dir.join("crash-0.19.0-main-300-400.dmp");
        fs::write(&succeeded, b"fresh-valid").unwrap();
        let f = File::options().write(true).open(&succeeded).unwrap();
        f.set_modified(base + Duration::from_secs(400)).unwrap();
        finalize_dump_write(&dir, &succeeded, true);

        assert!(!older.exists(), "写入成功后应淘汰最旧转储");
        assert!(newer.exists(), "次新有效转储应保留");
        assert!(succeeded.exists(), "刚写完的有效转储应保留");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_old_crash_dumps_keeps_newest_and_preserves_unrelated_files() {
        let dir = make_temp_test_dir("rotate");

        let base = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let dumps = [
            ("crash-0.19.0-main-10-100.dmp", 100u64),
            ("crash-0.19.0-ocr-worker-11-200.dmp", 200u64),
            ("crash-0.19.0-main-12-300.dmp", 300u64),
            ("crash-0.19.0-ocr-worker-13-400.dmp", 400u64),
        ];
        for (name, offset) in dumps {
            let file = File::create(dir.join(name)).expect("创建模拟转储文件失败");
            file.set_modified(base + Duration::from_secs(offset))
                .expect("设置模拟修改时间失败");
        }

        // 不匹配文件与子目录不应被清理
        fs::write(dir.join("notes.txt"), b"keep").unwrap();
        fs::write(dir.join("other.dmp"), b"keep").unwrap();
        fs::create_dir_all(dir.join("crash-subdir.dmp")).unwrap();

        // 保留最多 2 份
        prune_old_crash_dumps(&dir, 2);
        assert!(!dir.join("crash-0.19.0-main-10-100.dmp").exists());
        assert!(!dir.join("crash-0.19.0-ocr-worker-11-200.dmp").exists());
        assert!(dir.join("crash-0.19.0-main-12-300.dmp").exists());
        assert!(dir.join("crash-0.19.0-ocr-worker-13-400.dmp").exists());
        assert!(dir.join("notes.txt").exists());
        assert!(dir.join("other.dmp").exists());
        assert!(dir.join("crash-subdir.dmp").is_dir());

        let _ = fs::remove_dir_all(&dir);
    }
}
