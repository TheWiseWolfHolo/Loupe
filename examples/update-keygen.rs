// SPDX-License-Identifier: GPL-3.0-only
//! 生成更新双签密钥对（Ed25519 + FIPS 204 ML-DSA-65）。
//!
//! 用法：
//! ```text
//! cargo run --example update-keygen -- --out <输出目录> [--force]
//! ```
//!
//! - 在输出目录生成 `update-ed25519.key` 与 `update-mldsa65.key`（均为 32 字节种子十六进制），
//!   严禁提交到仓库或外传。
//! - 公钥打印到标准输出，可在构建时通过环境变量 `LOUPE_UPDATE_ED25519_PUBKEY` 和
//!   `LOUPE_UPDATE_MLDSA65_PUBKEY` 注入，或写入 `src/update/manifest.rs` 默认常量。
//!
//! 已存在私钥时默认拒绝覆盖（防止误删导致已发布版本无法再自动更新）；
//! 确认轮换密钥时请显式传入 `--force`。

use std::path::PathBuf;

use ed25519_dalek::SigningKey;
use fips204::ml_dsa_65;
use fips204::traits::{KeyGen, SerDes};
use rand_core::{OsRng, RngCore};

fn main() {
    let mut out_dir: Option<PathBuf> = None;
    let mut force = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => {
                out_dir = args.next().map(PathBuf::from);
                if out_dir.is_none() {
                    eprintln!("--out 缺少目录参数");
                    std::process::exit(2);
                }
            }
            "--force" => force = true,
            "-h" | "--help" => {
                println!("用法：update-keygen --out <仓库外输出目录> [--force]");
                return;
            }
            other => {
                eprintln!("未知参数：{other}");
                std::process::exit(2);
            }
        }
    }

    let Some(dir) = out_dir else {
        eprintln!(
            "必须显式指定 --out <目录>（请使用仓库目录之外的安全路径，例如 %USERPROFILE%\\.loupe-keys，避免私钥误提交到 Git）"
        );
        std::process::exit(2);
    };
    let ed_path = dir.join("update-ed25519.key");
    let pq_path = dir.join("update-mldsa65.key");

    if !force && (ed_path.exists() || pq_path.exists()) {
        eprintln!("私钥文件已存在于 {}（确认轮换密钥请加 --force）", dir.display());
        std::process::exit(1);
    }

    let mut ed_seed = [0u8; 32];
    let mut pq_seed = [0u8; 32];
    OsRng.try_fill_bytes(&mut ed_seed).expect("无法获取系统随机数");
    OsRng.try_fill_bytes(&mut pq_seed).expect("无法获取系统随机数");

    let ed_sk = SigningKey::from_bytes(&ed_seed);
    let ed_pub_hex = hex(&ed_sk.verifying_key().to_bytes());
    let ed_sec_hex = hex(&ed_sk.to_bytes());

    let (pq_pk, _pq_sk) = ml_dsa_65::KG::keygen_from_seed(&pq_seed);
    let pq_pub_hex = hex(&pq_pk.into_bytes());
    let pq_sec_hex = hex(&pq_seed);

    if std::fs::create_dir_all(&dir).is_err()
        || std::fs::write(&ed_path, &ed_sec_hex).is_err()
        || std::fs::write(&pq_path, &pq_sec_hex).is_err()
    {
        eprintln!("写入私钥失败：{}", dir.display());
        std::process::exit(1);
    }

    println!("Ed25519 私钥：{}", ed_path.display());
    println!("ML-DSA-65 私钥：{}", pq_path.display());
    println!();
    println!("LOUPE_UPDATE_ED25519_PUBKEY={ed_pub_hex}");
    println!("LOUPE_UPDATE_MLDSA65_PUBKEY={pq_pub_hex}");
    println!();
    println!("请离线保管私钥，勿提交至仓库；构建时可通过上述环境变量覆盖默认内置公钥。");
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}
