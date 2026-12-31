// SPDX-License-Identifier: GPL-3.0-only
//! 入口：初始化应用壳并进入消息循环。

// release 版为 GUI 子系统（双击不弹黑色控制台窗口）；debug 版与测试程序保留控制台，
// 便于查看 `perf.rs` 的埋点与测试输出。
#![cfg_attr(all(not(debug_assertions), not(test)), windows_subsystem = "windows")]

pub mod agent;
pub mod app;
pub mod brand;
pub mod capture;
mod crash;
pub mod diagnose;
pub mod editor;
pub mod longshot;
pub mod ocr;
pub mod output;
pub mod overlay;
pub mod perf;
pub mod pin;
pub mod record;
pub mod render;
pub mod settings;
pub mod steps;
pub mod theme;
pub mod translate;
#[allow(dead_code)]
pub mod update;

fn main() {
    crash::install_handler();
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|arg| arg == update::install::APPLY_UPDATE_FLAG) {
        std::process::exit(update::install::run_apply_update(&args[2..]));
    }
    std::process::exit(app::run());
}
