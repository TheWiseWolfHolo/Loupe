// SPDX-License-Identifier: GPL-3.0-only
//! 下载与原子替换：边下边算 SHA-256，校验通过后把新包落盘到目标同卷，再由复制到 `%TEMP%` 的
//! 自更新辅助进程（`--apply-update`）等待父进程退出、复核校验和并做原子改名替换与回滚。

use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, OpenProcess, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, PROCESS_SYNCHRONIZE,
    STARTUPINFOW, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

use super::endpoints;
use super::http;
use super::manifest::encode_hex;
use super::state::{self, Phase};
use super::version::Version;

/// 同程序自更新辅助模式参数标识：
/// `--apply-update <parent_pid> <staged_exe> <target_exe> <expected_sha256>`。
pub const APPLY_UPDATE_FLAG: &str = "--apply-update";

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PARENT_WAIT_TIMEOUT_MS: u32 = 15_000;
/// 替换后验证新程序存活的观测窗口（毫秒）：超时仍存活或 0 退出码视为启动通过。
const STARTUP_VERIFY_MS: u32 = 600;
const SWAP_RETRY_ATTEMPTS: usize = 40;
const SWAP_RETRY_DELAY: Duration = Duration::from_millis(100);
const UPDATER_TEMP_PREFIX: &str = "loupe-updater-";
const LEGACY_CMD_SCRIPT: &str = "loupe-update.cmd";

/// 计算当前接收字节是否进入新的 5% 进度分桶；进入时更新 `last_reported` 并返回百分比（0..=100）。
pub(crate) fn next_progress_bucket(
    received: usize,
    total: Option<usize>,
    last_reported: &mut Option<u8>,
) -> Option<u8> {
    let total = total.filter(|&t| t > 0)?;
    let percent = ((received as u64).saturating_mul(100) / total as u64).min(100) as u8;
    let bucket = percent / 5;
    let should_report = match *last_reported {
        None => true,
        Some(prev) => bucket > prev / 5,
    };
    if should_report {
        *last_reported = Some(percent);
        Some(percent)
    } else {
        None
    }
}

/// 下载安装包到临时文件并校验 SHA-256；成功后返回临时文件路径。
///
/// `version` 只用于进度展示与状态写回。
pub fn download(version: &Version, url: &str, expect_sha256: &str) -> Result<PathBuf, String> {
    let expect = expect_sha256.trim().to_ascii_lowercase();
    let path = std::env::temp_dir().join(format!(
        "loupe-update-{}.{}.{}.exe",
        version.major, version.minor, version.patch
    ));
    let label = format!("{}.{}.{}", version.major, version.minor, version.patch);

    let mut errors = Vec::new();
    // 按候选下载地址顺序尝试下载
    for candidate in endpoints::candidates(url) {
        match fetch_to_file(&candidate, &path, &expect, &label) {
            Ok(()) => return Ok(path),
            Err(e) => errors.push(e),
        }
    }
    Err(errors.pop().unwrap_or_else(|| "没有可用的下载线路".into()))
}

/// 单个地址：流式写入 + 增量摘要 + 进度回调。校验和一致才算成功。
fn fetch_to_file(url: &str, path: &Path, expect: &str, version: &str) -> Result<(), String> {
    let mut file = std::fs::File::create(path).map_err(|e| format!("创建临时文件失败：{e}"))?;
    let mut hasher = Sha256::new();
    let mut last_reported: Option<u8> = None;
    let result = http::get(url, |chunk, received, total| {
        file.write_all(chunk).map_err(|e| format!("写入安装包失败：{e}"))?;
        hasher.update(chunk);
        // 进度按 5% 粒度上报，避免每个 64KB 块都锁一次全局状态
        if let Some(percent) = next_progress_bucket(received, total, &mut last_reported) {
            state::set(Phase::Downloading {
                version: version.to_string(),
                percent,
            });
            // 进度在后台线程写入，需主动唤醒面板重绘关于页
            super::notify::wake_ui();
        }
        Ok(())
    });
    if let Err(e) = result {
        // 先关文件再删：Windows 下删除被占用的文件会失败，会留下临时残包
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(e);
    }
    drop(file);

    let actual = encode_hex(&hasher.finalize());
    if !digests_match(&actual, expect) {
        let _ = std::fs::remove_file(path);
        return Err(format!("安装包校验失败（期望 {expect}，实际 {actual}）"));
    }
    Ok(())
}

/// 摘要比对（忽略大小写与首尾空白）。
/// 单独抽出来使校验逻辑可以离线单测（下载链路需要真实网络）。
pub fn digests_match(actual: &str, expect: &str) -> bool {
    let a = actual.trim();
    let e = expect.trim();
    !a.is_empty() && a.eq_ignore_ascii_case(e)
}

/// 流式计算文件的 SHA-256 小写十六进制摘要。
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| format!("打开文件失败（{}）：{e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("读取文件失败（{}）：{e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(encode_hex(&hasher.finalize()))
}

/// 复核文件 SHA-256 是否与预期一致。
pub fn verify_file_sha256(path: &Path, expected_sha256: &str) -> Result<(), String> {
    let actual = sha256_file(path)?;
    if digests_match(&actual, expected_sha256) {
        Ok(())
    } else {
        Err(format!(
            "待替换文件校验失败（期望 {}，实际 {actual}）",
            expected_sha256.trim()
        ))
    }
}

fn next_tx_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{ms}-{}-{seq}", std::process::id())
}

fn sibling_with_suffix(target: &Path, suffix: &str) -> Result<PathBuf, String> {
    let name = target
        .file_name()
        .ok_or_else(|| format!("目标路径缺少文件名：{}", target.display()))?;
    let mut next = OsString::from(name);
    next.push(suffix);
    Ok(target.with_file_name(next))
}

/// 将已校验的安装包暂存到目标程序同卷（`<target>.new.<tx>`），并从 `%TEMP%` 启动独立更新辅助进程。
/// 调用方随后必须让主进程退出，辅助进程会等待本进程结束并完成原子替换与重启。
pub fn spawn_replacer(new_exe: &Path, target_exe: &Path, expected_sha256: &str) -> Result<(), String> {
    let expected = expected_sha256.trim().to_ascii_lowercase();
    verify_file_sha256(new_exe, &expected)?;

    let tx = next_tx_id();
    let staged_exe = sibling_with_suffix(target_exe, &format!(".new.{tx}"))?;
    std::fs::copy(new_exe, &staged_exe).map_err(|e| format!("写入同卷暂存文件失败：{e}"))?;
    if let Err(e) = verify_file_sha256(&staged_exe, &expected) {
        let _ = std::fs::remove_file(&staged_exe);
        return Err(e);
    }
    let _ = std::fs::remove_file(new_exe);

    let helper_exe = std::env::temp_dir().join(format!("{UPDATER_TEMP_PREFIX}{tx}.exe"));
    if let Err(e) = std::fs::copy(target_exe, &helper_exe) {
        let _ = std::fs::remove_file(&staged_exe);
        return Err(format!("准备更新辅助程序失败：{e}"));
    }

    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new(&helper_exe);
    cmd.arg(APPLY_UPDATE_FLAG)
        .arg(std::process::id().to_string())
        .arg(&staged_exe)
        .arg(target_exe)
        .arg(&expected)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    if let Err(e) = cmd.spawn() {
        let _ = std::fs::remove_file(&staged_exe);
        let _ = std::fs::remove_file(&helper_exe);
        return Err(format!("启动更新辅助程序失败：{e}"));
    }
    Ok(())
}

/// 自更新辅助进程入口：等待父进程退出 -> 复核 SHA-256 -> 同卷原子替换（保留旧备份）->
/// 拉起新版本并观测 600ms 存活 -> 失败或闪退自动回滚并重启旧版本，存活后再清理 `.old`。
pub fn run_apply_update(args: &[String]) -> i32 {
    if args.len() < 4 {
        return 2;
    }
    let Ok(parent_pid) = args[0].parse::<u32>() else {
        return 2;
    };
    let staged_exe = PathBuf::from(&args[1]);
    let target_exe = PathBuf::from(&args[2]);
    let expected_sha256 = &args[3];

    if !wait_for_parent_exit(parent_pid, PARENT_WAIT_TIMEOUT_MS) {
        log_update_error("等待旧主进程退出超时，放弃本次更新替换");
        return 1;
    }
    if let Err(e) = verify_file_sha256(&staged_exe, expected_sha256) {
        log_update_error(&e);
        let _ = std::fs::remove_file(&staged_exe);
        return 3;
    }

    let tx = next_tx_id();
    let backup_exe = match sibling_with_suffix(&target_exe, &format!(".old.{tx}")) {
        Ok(p) => p,
        Err(e) => {
            log_update_error(&e);
            return 4;
        }
    };
    let failed_exe = match sibling_with_suffix(&target_exe, &format!(".failed.{tx}")) {
        Ok(p) => p,
        Err(e) => {
            log_update_error(&e);
            return 4;
        }
    };

    if let Err(e) = swap_launch_and_verify(
        &staged_exe,
        &target_exe,
        &backup_exe,
        &failed_exe,
        SWAP_RETRY_ATTEMPTS,
        SWAP_RETRY_DELAY,
        |a, b| std::fs::rename(a, b),
        |exe| launch_and_verify_startup(exe, STARTUP_VERIFY_MS),
        launch_detached,
    ) {
        log_update_error(&e);
        let _ = std::fs::remove_file(&staged_exe);
        return 4;
    }

    0
}

fn log_update_error(msg: &str) {
    eprintln!("[loupe] 自更新异常：{msg}");
    let dir = std::env::temp_dir().join(crate::brand::CONFIG_DIR_NAME);
    if std::fs::create_dir_all(&dir).is_ok() {
        let log_path = dir.join("update-rollback.log");
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(log_path) {
            let _ = writeln!(file, "[{ts}] {msg}");
        }
    }
}

fn wait_for_parent_exit(parent_pid: u32, timeout_ms: u32) -> bool {
    if parent_pid == 0 {
        return true;
    }
    match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, parent_pid) } {
        Ok(handle) => {
            let wait = unsafe { WaitForSingleObject(handle, timeout_ms) };
            unsafe {
                let _ = CloseHandle(handle);
            }
            wait == WAIT_OBJECT_0
        }
        Err(_) => {
            // ERROR_INVALID_PARAMETER 表示父进程在打开前已完全退出并释放 PID
            unsafe { GetLastError() == ERROR_INVALID_PARAMETER }
        }
    }
}

fn launch_detached(exe: &Path) -> std::io::Result<()> {
    Command::new(exe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
}

/// 通过 Win32 `CreateProcessW` 拉起新程序并在 `probe_ms` 窗口内验证其存活状态。
///
/// 判定规则：
/// - `CreateProcessW` 失败：立即报错触发回滚；
/// - `WaitForSingleObject(hProcess, probe_ms) == WAIT_TIMEOUT`：新进程稳定存活，视为通过；
/// - 进程在窗口内退出：`exit_code == 0` 视为正常退出通过，`exit_code != 0` 视为启动崩溃触发回滚。
fn launch_and_verify_startup(exe: &Path, probe_ms: u32) -> Result<(), String> {
    let cmdline = format!("\"{}\"", exe.display());
    launch_and_verify_command(Some(exe), &cmdline, probe_ms, 0)
}

fn launch_and_verify_command(
    app: Option<&Path>,
    cmdline: &str,
    probe_ms: u32,
    creation_flags: u32,
) -> Result<(), String> {
    let app_wide: Option<Vec<u16>> = app.map(|p| p.as_os_str().encode_wide().chain([0]).collect());
    let mut cmd_wide: Vec<u16> = cmdline.encode_utf16().chain([0]).collect();
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    let app_ptr = app_wide.as_ref().map_or(PCWSTR::null(), |buf| PCWSTR(buf.as_ptr()));

    unsafe {
        CreateProcessW(
            app_ptr,
            Some(PWSTR(cmd_wide.as_mut_ptr())),
            None,
            None,
            false,
            PROCESS_CREATION_FLAGS(creation_flags),
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        )
        .map_err(|e| format!("启动新版本进程失败：{e}"))?;

        let _ = CloseHandle(pi.hThread);
        let wait = WaitForSingleObject(pi.hProcess, probe_ms);
        if wait == WAIT_TIMEOUT {
            let _ = CloseHandle(pi.hProcess);
            return Ok(());
        }
        if wait == WAIT_OBJECT_0 {
            let mut exit_code = 1u32;
            let got_code = GetExitCodeProcess(pi.hProcess, &mut exit_code).is_ok();
            let _ = CloseHandle(pi.hProcess);
            if got_code && exit_code == 0 {
                return Ok(());
            }
            return Err(format!(
                "新版本启动后在 {probe_ms}ms 内异常退出（退出码 0x{exit_code:08x} / {exit_code}）"
            ));
        }
        let _ = CloseHandle(pi.hProcess);
        Err(format!("等待新版本启动探针异常（wait=0x{:08x}）", wait.0))
    }
}

/// 同卷原子替换：先将 `target` 移到 `backup`，再将 `staged` 移到 `target`。
/// 第二步失败时立即将 `backup` 回滚到 `target`，保证目标程序不损坏不丢失。
pub fn atomic_swap_exe(staged: &Path, target: &Path, backup: &Path) -> Result<(), String> {
    let had_target =
        swap_keep_backup_with_rename(staged, target, backup, SWAP_RETRY_ATTEMPTS, SWAP_RETRY_DELAY, |a, b| {
            std::fs::rename(a, b)
        })?;
    if had_target {
        // 尽量立即删除旧备份；若仍短暂被系统或安全软件占用，下次启动会静默清理
        let _ = std::fs::remove_file(backup);
    }
    Ok(())
}

fn rename_with_retry<F>(
    from: &Path,
    to: &Path,
    attempts: usize,
    delay: Duration,
    rename_fn: &mut F,
) -> std::io::Result<()>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    let tries = attempts.max(1);
    let mut last_err = None;
    for attempt in 0..tries {
        match rename_fn(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt + 1 < tries && !delay.is_zero() {
                    std::thread::sleep(delay);
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

fn swap_keep_backup_with_rename<F>(
    staged: &Path,
    target: &Path,
    backup: &Path,
    attempts: usize,
    delay: Duration,
    mut rename_fn: F,
) -> Result<bool, String>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    let had_target = target.exists();
    if had_target {
        rename_with_retry(target, backup, attempts, delay, &mut rename_fn)
            .map_err(|e| format!("备份旧程序失败：{e}"))?;
        // 刷新备份修改时间（rename 会沿用旧 exe 数天前的 mtime，避免被新进程误当陈旧残留清理）。
        if let Ok(file) = std::fs::OpenOptions::new().write(true).open(backup) {
            let _ = file.set_modified(std::time::SystemTime::now());
        }
    }

    if let Err(err) = rename_with_retry(staged, target, attempts, delay, &mut rename_fn) {
        if had_target {
            if let Err(rb_err) = rename_with_retry(backup, target, attempts, delay, &mut rename_fn) {
                return Err(format!("切换新程序失败（{err}），且回滚旧程序失败（{rb_err}）"));
            }
            return Err(format!("切换新程序失败，已自动回滚旧版本：{err}"));
        }
        return Err(format!("写入新程序失败：{err}"));
    }

    Ok(had_target)
}

#[allow(clippy::too_many_arguments)]
fn swap_launch_and_verify<R, L, B>(
    staged: &Path,
    target: &Path,
    backup: &Path,
    failed_slot: &Path,
    attempts: usize,
    delay: Duration,
    mut rename_fn: R,
    mut launch_verify: L,
    mut relaunch_old: B,
) -> Result<(), String>
where
    R: FnMut(&Path, &Path) -> std::io::Result<()>,
    L: FnMut(&Path) -> Result<(), String>,
    B: FnMut(&Path) -> std::io::Result<()>,
{
    // 写入与本次备份事务号同源的 `.tx.<tx>` 占位文件：新进程刚启动执行 `cleanup_stale_files` 时
    // 看到对应 `.tx.<tx>` 尚在，无论旧 exe 原修改时间多早都绝不删除 `.old.<tx>` 回滚备份。
    let tx_marker = tx_marker_for_backup(backup);
    if let Some(marker) = tx_marker.as_deref() {
        let _ = std::fs::write(marker, b"active");
    }
    struct TxMarkerGuard(Option<PathBuf>);
    impl Drop for TxMarkerGuard {
        fn drop(&mut self) {
            if let Some(path) = self.0.as_deref() {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    let _tx_guard = TxMarkerGuard(tx_marker);

    let had_target = match swap_keep_backup_with_rename(staged, target, backup, attempts, delay, &mut rename_fn) {
        Ok(had) => had,
        Err(err) => {
            if target.exists() {
                let _ = relaunch_old(target);
            }
            return Err(err);
        }
    };

    // 必须先启动并验证新程序通过启动窗口，才能删除 `.old` 备份
    match launch_verify(target) {
        Ok(()) => {
            if had_target {
                let _ = std::fs::remove_file(backup);
            }
            Ok(())
        }
        Err(launch_err) => {
            if had_target {
                if !backup.exists() {
                    // 备份缺失时绝不删除现有目标程序，避免把主程序直接抹空
                    return Err(format!(
                        "新版本启动验证失败（{launch_err}），且未找到旧版备份，已保留当前文件"
                    ));
                }
                // 把无法启动的新版移走，再把已知完好的 `.old` 原子换回 `target` 并重启旧版
                if rename_with_retry(target, failed_slot, attempts, delay, &mut rename_fn).is_err() {
                    let _ = std::fs::remove_file(target);
                }
                if let Err(rb_err) = rename_with_retry(backup, target, attempts, delay, &mut rename_fn) {
                    return Err(format!(
                        "新版本启动验证失败（{launch_err}），且回滚旧版本失败（{rb_err}）"
                    ));
                }
                let _ = std::fs::remove_file(failed_slot);
                let _ = relaunch_old(target);
                Err(format!("新版本启动验证失败（{launch_err}），已自动回滚并重启旧版本"))
            } else {
                let _ = std::fs::remove_file(target);
                Err(format!("新版本启动验证失败：{launch_err}"))
            }
        }
    }
}

#[cfg(test)]
fn swap_with_rename<F>(
    staged: &Path,
    target: &Path,
    backup: &Path,
    attempts: usize,
    delay: Duration,
    rename_fn: F,
) -> Result<(), String>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    let had_target = swap_keep_backup_with_rename(staged, target, backup, attempts, delay, rename_fn)?;
    if had_target {
        let _ = std::fs::remove_file(backup);
    }
    Ok(())
}

/// 为 `<exe>.old.<tx>` 推导对应的活跃更新事务标记 `<exe>.tx.<tx>`。
fn tx_marker_for_backup(backup: &Path) -> Option<PathBuf> {
    let name = backup.file_name()?.to_str()?;
    let (prefix, tx) = name.rsplit_once(".old.")?;
    if tx.is_empty() {
        return None;
    }
    Some(backup.with_file_name(format!("{prefix}.tx.{tx}")))
}

/// 正常启动时静默清理上次更新遗留的 `*.old.*`、`*.new.*`、`*.failed.*`、`*.tx.*` 与 `%TEMP%\loupe-updater-*.exe`。
/// 凡对应 `.tx.<tx>` 事务标记存在（10 分钟内）或文件修改时间不足 60 秒的备份均严格跳过，
/// 确保正在等待更新器 600ms 探活验证的旧版备份绝不被误删。
pub fn cleanup_stale_files() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(exe_dir) = exe.parent() else {
        return;
    };
    let Some(exe_name) = exe.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    cleanup_stale_in_dirs_with_min_age(exe_dir, exe_name, &std::env::temp_dir(), Duration::from_secs(60));
}

#[cfg(test)]
pub(crate) fn cleanup_stale_in_dirs(exe_dir: &Path, exe_name: &str, temp_dir: &Path) {
    cleanup_stale_in_dirs_with_min_age(exe_dir, exe_name, temp_dir, Duration::ZERO);
}

pub(crate) fn cleanup_stale_in_dirs_with_min_age(exe_dir: &Path, exe_name: &str, temp_dir: &Path, min_age: Duration) {
    const TX_MARKER_PROTECT_AGE: Duration = Duration::from_secs(10 * 60);
    let is_old_enough = |path: &Path, limit: Duration| -> bool {
        if limit.is_zero() {
            return true;
        }
        std::fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age >= limit)
    };
    let lower_exe = exe_name.to_ascii_lowercase();
    let old_prefix = format!("{lower_exe}.old.");
    let new_prefix = format!("{lower_exe}.new.");
    let failed_prefix = format!("{lower_exe}.failed.");
    let tx_prefix = format!("{lower_exe}.tx.");
    if let Ok(entries) = std::fs::read_dir(exe_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let lower = name.to_string_lossy().to_ascii_lowercase();
            let path = entry.path();
            if lower.starts_with(&old_prefix) {
                // 对应活跃事务标记存在且未超 10 分钟：更新器仍在验证本次升级，禁止删除备份。
                if let Some(marker) = tx_marker_for_backup(&path)
                    && marker.exists()
                    && !is_old_enough(&marker, TX_MARKER_PROTECT_AGE)
                {
                    continue;
                }
                if is_old_enough(&path, min_age) {
                    let _ = std::fs::remove_file(path);
                }
            } else if lower.starts_with(&new_prefix) || lower.starts_with(&failed_prefix) {
                if is_old_enough(&path, min_age) {
                    let _ = std::fs::remove_file(path);
                }
            } else if lower.starts_with(&tx_prefix) && is_old_enough(&path, TX_MARKER_PROTECT_AGE) {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    if let Ok(entries) = std::fs::read_dir(temp_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let lower = name.to_string_lossy().to_ascii_lowercase();
            let is_updater = lower.starts_with(UPDATER_TEMP_PREFIX) && lower.ends_with(".exe");
            let is_legacy_cmd = lower == LEGACY_CMD_SCRIPT;
            if (is_updater || is_legacy_cmd) && is_old_enough(&entry.path(), min_age) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// 当前 exe 路径。
pub fn current_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("取当前程序路径失败：{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("loupe-upd-{tag}-{}", next_tx_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 临时文件名按版本号区分（同一台机器换版本不会互相覆盖）。
    #[test]
    fn temp_name_includes_version() {
        let v = Version::parse("1.2.3").expect("解析");
        let p = std::env::temp_dir().join(format!("loupe-update-{}.{}.{}.exe", v.major, v.minor, v.patch));
        assert!(p.to_string_lossy().contains("loupe-update-1.2.3.exe"));
    }

    /// 摘要比对：大小写与首尾空白无关，内容不同即失败。
    #[test]
    fn digest_comparison_is_strict() {
        let a = "abcdef0123456789";
        assert!(digests_match(a, a));
        assert!(digests_match(a, &a.to_uppercase()), "大小写不应影响校验");
        assert!(digests_match(&format!(" {a}\r\n"), a), "首尾空白不应影响");
        assert!(!digests_match(a, "abcdef0123456780"), "内容不同必须失败");
        assert!(!digests_match("", a), "空摘要必须失败");
    }

    /// 同卷原子替换：正常切换新文件并清理备份文件。
    #[test]
    fn atomic_swap_replaces_target_and_removes_backup() {
        let dir = unique_test_dir("swap-ok");
        let target = dir.join("loupe.exe");
        let staged = dir.join("loupe.exe.new.1");
        let backup = dir.join("loupe.exe.old.1");
        std::fs::write(&target, b"old-v0146").unwrap();
        std::fs::write(&staged, b"new-v0150").unwrap();

        atomic_swap_exe(&staged, &target, &backup).expect("原子替换应成功");

        assert_eq!(std::fs::read(&target).unwrap(), b"new-v0150");
        assert!(!staged.exists(), "暂存文件应已改名为目标文件");
        assert!(!backup.exists(), "替换成功后应删除备份文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 首次改名遇到短暂占用时应重试直到成功。
    #[test]
    fn atomic_swap_retries_transient_rename_failure() {
        let dir = unique_test_dir("swap-retry");
        let target = dir.join("loupe.exe");
        let staged = dir.join("loupe.exe.new.2");
        let backup = dir.join("loupe.exe.old.2");
        std::fs::write(&target, b"old-binary").unwrap();
        std::fs::write(&staged, b"new-binary").unwrap();

        let mut first_step_attempts = 0usize;
        let res = swap_with_rename(&staged, &target, &backup, 5, Duration::ZERO, |from, to| {
            if from == target && to == backup && first_step_attempts < 2 {
                first_step_attempts += 1;
                return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "busy"));
            }
            std::fs::rename(from, to)
        });
        assert!(res.is_ok(), "短暂占用后重试应成功：{res:?}");
        assert_eq!(first_step_attempts, 2);
        assert_eq!(std::fs::read(&target).unwrap(), b"new-binary");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 第二步改名（staged -> target）失败时必须立即将 `.old` 回滚回原目标文件。
    #[test]
    fn atomic_swap_rolls_back_target_when_second_rename_fails() {
        let dir = unique_test_dir("swap-rollback");
        let target = dir.join("loupe.exe");
        let staged = dir.join("loupe.exe.new.3");
        let backup = dir.join("loupe.exe.old.3");
        std::fs::write(&target, b"original-good-exe").unwrap();
        std::fs::write(&staged, b"broken-new-exe").unwrap();

        let res = swap_with_rename(&staged, &target, &backup, 3, Duration::ZERO, |from, to| {
            if from == staged && to == target {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "simulated swap failure",
                ));
            }
            std::fs::rename(from, to)
        });
        assert!(res.is_err(), "第二步失败应返回错误");
        assert!(res.unwrap_err().contains("回滚"), "错误信息应说明已回滚旧版本");
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"original-good-exe",
            "回滚后目标文件必须完整恢复为旧版本"
        );
        assert!(!backup.exists(), "回滚后备份文件应已移回目标路径");
        assert!(staged.exists(), "未切换成功的暂存文件留待上层清理");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 复核 SHA-256 时能识别内容篡改。
    #[test]
    fn verify_file_sha256_detects_mismatch() {
        let dir = unique_test_dir("sha");
        let file = dir.join("loupe.exe.new.4");
        std::fs::write(&file, b"loupe-v0.15.0").unwrap();
        let digest = sha256_file(&file).unwrap();
        assert!(verify_file_sha256(&file, &digest).is_ok());
        assert!(verify_file_sha256(&file, &digest.to_uppercase()).is_ok());
        assert!(verify_file_sha256(&file, "0000000000000000").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 启动静默清理仅删除更新遗留文件，不误删正式程序与无关文件。
    #[test]
    fn cleanup_stale_in_dirs_removes_only_update_artifacts() {
        let root = unique_test_dir("cleanup");
        let exe_dir = root.join("install");
        let temp_dir = root.join("temp");
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::create_dir_all(&temp_dir).unwrap();

        let keep_exe = exe_dir.join("loupe.exe");
        let keep_cfg = exe_dir.join("installation.json");
        let stale_old = exe_dir.join("loupe.exe.old.12345");
        let stale_new = exe_dir.join("loupe.exe.new.67890");
        let stale_helper = temp_dir.join("loupe-updater-12345.exe");
        let stale_cmd = temp_dir.join("loupe-update.cmd");
        let keep_temp = temp_dir.join("unrelated.exe");

        for p in [
            &keep_exe,
            &keep_cfg,
            &stale_old,
            &stale_new,
            &stale_helper,
            &stale_cmd,
            &keep_temp,
        ] {
            std::fs::write(p, b"x").unwrap();
        }

        cleanup_stale_in_dirs(&exe_dir, "loupe.exe", &temp_dir);

        assert!(keep_exe.exists(), "正式主程序不能被删除");
        assert!(keep_cfg.exists(), "安装回执不能被删除");
        assert!(keep_temp.exists(), "临时目录无关文件不能被删除");
        assert!(!stale_old.exists(), "应清理 .old 遗留文件");
        assert!(!stale_new.exists(), "应清理 .new 遗留文件");
        assert!(!stale_helper.exists(), "应清理临时更新辅助程序");
        assert!(!stale_cmd.exists(), "应清理旧版更新脚本");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 进度分桶：0, 5, 10, ..., 100 全部按 5% 粒度触发一次，中间百分比不重复上报。
    #[test]
    fn download_progress_buckets_fire_every_five_percent_from_zero_to_hundred() {
        let mut last: Option<u8> = None;
        let total = Some(1000usize);
        let mut reported = Vec::new();
        for received in (0..=1000).step_by(10) {
            if let Some(pct) = next_progress_bucket(received, total, &mut last) {
                reported.push(pct);
            }
        }
        let expected: Vec<u8> = (0..=20).map(|b| b * 5).collect();
        assert_eq!(reported, expected, "应完整上报 0..=100 的 21 个 5% 分桶");

        // 重复到达 100% 不再重复触发
        assert_eq!(next_progress_bucket(1000, total, &mut last), None);
        assert_eq!(next_progress_bucket(1200, total, &mut last), None);

        // 未知总长度或 0 字节不触发
        let mut unknown = None;
        assert_eq!(next_progress_bucket(50, None, &mut unknown), None);
        assert_eq!(next_progress_bucket(50, Some(0), &mut unknown), None);
    }

    /// 启动探针通过前必须保留 `.old` 备份，启动确认存活后再清理 `.old`。
    #[test]
    fn post_swap_healthy_launch_deletes_backup_only_after_verification() {
        let dir = unique_test_dir("launch-ok");
        let target = dir.join("loupe.exe");
        let staged = dir.join("loupe.exe.new.10");
        let backup = dir.join("loupe.exe.old.10");
        let failed = dir.join("loupe.exe.failed.10");
        std::fs::write(&target, b"old-good-exe").unwrap();
        std::fs::write(&staged, b"new-healthy-exe").unwrap();

        let mut backup_existed_during_launch = false;
        let mut relaunch_called = false;
        let res = swap_launch_and_verify(
            &staged,
            &target,
            &backup,
            &failed,
            3,
            Duration::ZERO,
            |a, b| std::fs::rename(a, b),
            |exe| {
                backup_existed_during_launch = backup.exists();
                assert_eq!(std::fs::read(exe).unwrap(), b"new-healthy-exe");
                Ok(())
            },
            |_| {
                relaunch_called = true;
                Ok(())
            },
        );
        assert!(res.is_ok(), "健康启动应返回 Ok：{res:?}");
        assert!(backup_existed_during_launch, "启动验证完成前绝不能删除 .old 备份");
        assert!(!backup.exists(), "新程序启动验证通过后应清理 .old 备份");
        assert!(!relaunch_called, "新程序正常存活后不应再重启旧版");
        assert_eq!(std::fs::read(&target).unwrap(), b"new-healthy-exe");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 新版启动失败（CreateProcessW 失败）或启动窗口内闪退时，必须回滚 `.old -> target` 并重拉旧版。
    #[test]
    fn post_swap_launch_failure_and_crash_roll_back_and_relaunch_old_exe() {
        for (tag, err_msg) in [
            ("create-fail", "CreateProcessW failed: invalid PE"),
            ("startup-crash", "新版本启动后在 600ms 内异常退出（退出码 0xc0000005）"),
        ] {
            let dir = unique_test_dir(tag);
            let target = dir.join("loupe.exe");
            let staged = dir.join("loupe.exe.new.11");
            let backup = dir.join("loupe.exe.old.11");
            let failed = dir.join("loupe.exe.failed.11");
            std::fs::write(&target, b"known-good-old-exe").unwrap();
            std::fs::write(&staged, b"broken-new-exe").unwrap();

            let mut relaunched_path = None;
            let res = swap_launch_and_verify(
                &staged,
                &target,
                &backup,
                &failed,
                3,
                Duration::ZERO,
                |a, b| std::fs::rename(a, b),
                |_| {
                    assert!(backup.exists(), "验证失败触发回滚前 .old 必须存在");
                    Err(err_msg.to_string())
                },
                |exe| {
                    assert_eq!(
                        std::fs::read(exe).unwrap(),
                        b"known-good-old-exe",
                        "重拉旧版前 target 必须已恢复为旧二进制"
                    );
                    relaunched_path = Some(exe.to_path_buf());
                    Ok(())
                },
            );
            assert!(res.is_err(), "{tag}: 启动失败应返回错误");
            assert!(res.unwrap_err().contains("回滚"), "{tag}: 错误应说明已回滚旧版本");
            assert_eq!(
                std::fs::read(&target).unwrap(),
                b"known-good-old-exe",
                "{tag}: 回滚后 target 必须恢复旧版本"
            );
            assert!(!backup.exists(), "{tag}: .old 应已原子移回 target");
            assert!(!failed.exists(), "{tag}: 故障新包暂存应已清理");
            assert_eq!(relaunched_path.as_deref(), Some(target.as_path()));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// 真实 Win32 `CreateProcessW` 启动探针：识别非法二进制、非零闪退与 0 退出码。
    #[test]
    fn create_process_startup_probe_detects_invalid_exe_crash_and_clean_exit() {
        let dir = unique_test_dir("win32-probe");
        let fake_exe = dir.join("not-a-pe.exe");
        std::fs::write(&fake_exe, b"not a valid windows executable").unwrap();
        assert!(
            launch_and_verify_startup(&fake_exe, 200).is_err(),
            "损坏的可执行文件必须触发 CreateProcessW 失败"
        );

        let crash_res = launch_and_verify_command(None, "cmd.exe /c exit 42", 2000, CREATE_NO_WINDOW);
        assert!(crash_res.is_err(), "非零退出码必须判为启动崩溃");

        let clean_res = launch_and_verify_command(None, "cmd.exe /c exit 0", 2000, CREATE_NO_WINDOW);
        assert!(clean_res.is_ok(), "0 退出码应视为正常退出：{clean_res:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
