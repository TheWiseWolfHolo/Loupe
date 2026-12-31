// SPDX-License-Identifier: GPL-3.0-only
//! 为更新清单生成 Ed25519 + FIPS 204 ML-DSA-65 双签，或直接输出完整的 `latest.json`。
//!
//! 用法：
//! ```text
//! # 仅输出双签 JSON（私钥可通过参数或环境变量提供；环境变量支持路径或十六进制原文）
//! cargo run --example update-sign -- \
//!   --version 0.22.0 \
//!   --sha256 <安装包 SHA-256> \
//!   --key <ed25519 私钥路径> \
//!   --mldsa65-key <mldsa65 私钥路径>
//!
//! # 直接生成完整的 latest.json（适合 GitHub Actions 发布流程）
//! cargo run --example update-sign -- \
//!   --version 0.22.0 \
//!   --sha256 <安装包 SHA-256> \
//!   --manifest \
//!   --url https://github.com/TheWiseWolfHolo/Loupe/releases/download/v0.22.0/loupe-v0.22.0-x86_64-windows.exe \
//!   --pub-date 2026-12-30T00:00:00Z \
//!   --out dist/latest.json
//! ```
//!
//! 私钥来源优先级：
//! - Ed25519：`--key <路径>` > 环境变量 `LOUPE_UPDATE_ED25519_KEY`（文件路径或 64 位十六进制种子）
//! - ML-DSA-65：`--mldsa65-key <路径>` > 环境变量 `LOUPE_UPDATE_MLDSA65_KEY`（文件路径、64 位种子十六进制或 8064 位完整私钥十六进制）

use std::path::PathBuf;

use ed25519_dalek::{Signer as EdSigner, SigningKey};
use fips204::ml_dsa_65;
use fips204::traits::{KeyGen, SerDes, Signer as PqSigner};
use rand_core::{OsRng, RngCore};
use serde_json::json;

const PAYLOAD_TAG: &str = "loupe-update-v1";

fn main() {
    let mut version = String::new();
    let mut sha256 = String::new();
    let mut ed_key_arg: Option<String> = None;
    let mut pq_key_arg: Option<String> = None;
    let mut manifest_mode = false;
    let mut url = String::new();
    let mut pub_date = String::new();
    let mut notes = String::new();
    let mut out_path: Option<PathBuf> = None;

    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--version" => version = args.next().unwrap_or_default(),
            "--sha256" => sha256 = args.next().unwrap_or_default(),
            "--key" => ed_key_arg = args.next(),
            "--mldsa65-key" => pq_key_arg = args.next(),
            "--manifest" => manifest_mode = true,
            "--url" => url = args.next().unwrap_or_default(),
            "--pub-date" => pub_date = args.next().unwrap_or_default(),
            "--notes" => notes = args.next().unwrap_or_default(),
            "--out" => out_path = args.next().map(PathBuf::from),
            "-h" | "--help" => {
                print_usage();
                return;
            }
            other => {
                eprintln!("未知参数：{other}");
                print_usage();
                std::process::exit(2);
            }
        }
    }

    if version.is_empty() || sha256.is_empty() {
        print_usage();
        std::process::exit(2);
    }
    if manifest_mode && url.is_empty() {
        eprintln!("--manifest 模式必须指定 --url <安装包下载地址>");
        std::process::exit(2);
    }

    let ed_raw = resolve_secret(ed_key_arg, "LOUPE_UPDATE_ED25519_KEY").unwrap_or_else(|| {
        eprintln!("缺少 Ed25519 私钥：请传 --key <路径> 或设置 LOUPE_UPDATE_ED25519_KEY");
        std::process::exit(1);
    });
    let ed_bytes = decode_hex(&ed_raw).unwrap_or_else(|| {
        eprintln!("Ed25519 私钥格式非法（应为 64 位十六进制）");
        std::process::exit(1);
    });
    let ed_seed: [u8; 32] = ed_bytes.as_slice().try_into().unwrap_or_else(|_| {
        eprintln!("Ed25519 私钥长度应为 32 字节");
        std::process::exit(1);
    });

    let sha256_lower = sha256.trim().to_ascii_lowercase();
    let payload = format!("{PAYLOAD_TAG}\n{version}\n{sha256_lower}");
    let ed_sig_hex = hex(&SigningKey::from_bytes(&ed_seed).sign(payload.as_bytes()).to_bytes());

    let pq_raw = resolve_secret(pq_key_arg, "LOUPE_UPDATE_MLDSA65_KEY");
    let pq_sig_hex = match pq_raw {
        Some(raw) => Some(sign_mldsa65(&raw, payload.as_bytes())),
        None if manifest_mode => {
            eprintln!("--manifest 模式需要双签：请传 --mldsa65-key <路径> 或设置 LOUPE_UPDATE_MLDSA65_KEY");
            std::process::exit(1);
        }
        None => None,
    };

    let output = if manifest_mode {
        let manifest = json!({
            "version": version,
            "pub_date": pub_date,
            "notes": notes,
            "url": url,
            "sha256": sha256_lower,
            "signature": ed_sig_hex,
            "signature_mldsa65": pq_sig_hex.unwrap_or_default(),
        });
        serde_json::to_string_pretty(&manifest).expect("序列化清单失败") + "\n"
    } else if let Some(pq_sig) = pq_sig_hex {
        let pair = json!({
            "signature": ed_sig_hex,
            "signature_mldsa65": pq_sig,
        });
        serde_json::to_string_pretty(&pair).expect("序列化签名失败") + "\n"
    } else {
        format!("{ed_sig_hex}\n")
    };

    if let Some(path) = out_path {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            eprintln!("创建输出目录失败：{}（{e}）", parent.display());
            std::process::exit(1);
        }
        if let Err(e) = std::fs::write(&path, output.as_bytes()) {
            eprintln!("写入输出文件失败：{}（{e}）", path.display());
            std::process::exit(1);
        }
    } else {
        print!("{output}");
    }
}

fn print_usage() {
    eprintln!(
        "用法：update-sign --version <版本> --sha256 <摘要> [--key <Ed25519私钥>] [--mldsa65-key <ML-DSA-65私钥>] [--manifest --url <地址> [--pub-date <时间>] [--notes <说明>] [--out <文件>]]"
    );
}

/// 读取私钥内容：优先命令行参数，其次环境变量；若值对应存在的文件则读文件，否则按十六进制原文解析。
fn resolve_secret(cli_arg: Option<String>, env_name: &str) -> Option<String> {
    let raw = cli_arg
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var(env_name).ok().filter(|s| !s.trim().is_empty()))?;
    let trimmed = raw.trim();
    let path = PathBuf::from(trimmed);
    if path.is_file() {
        match std::fs::read_to_string(&path) {
            Ok(content) => Some(content.trim().to_string()),
            Err(e) => {
                eprintln!("读取私钥文件失败：{}（{e}）", path.display());
                std::process::exit(1);
            }
        }
    } else {
        Some(trimmed.to_string())
    }
}

fn sign_mldsa65(secret_hex: &str, payload: &[u8]) -> String {
    let bytes = decode_hex(secret_hex).unwrap_or_else(|| {
        eprintln!("ML-DSA-65 私钥格式非法（应为十六进制字符串或私钥文件路径）");
        std::process::exit(1);
    });
    let pq_sk = if bytes.len() == 32 {
        let seed: [u8; 32] = bytes.as_slice().try_into().unwrap();
        ml_dsa_65::KG::keygen_from_seed(&seed).1
    } else if bytes.len() == ml_dsa_65::SK_LEN {
        let sk_arr: [u8; ml_dsa_65::SK_LEN] = bytes.as_slice().try_into().unwrap();
        ml_dsa_65::PrivateKey::try_from_bytes(sk_arr).unwrap_or_else(|e| {
            eprintln!("ML-DSA-65 私钥解析失败：{e}");
            std::process::exit(1);
        })
    } else {
        eprintln!(
            "ML-DSA-65 私钥长度应为 32 字节（种子）或 {} 字节（完整私钥），实测 {} 字节",
            ml_dsa_65::SK_LEN,
            bytes.len()
        );
        std::process::exit(1);
    };

    let mut sign_seed = [0u8; 32];
    OsRng.try_fill_bytes(&mut sign_seed).expect("无法获取系统随机数");
    let sig = pq_sk.try_sign_with_seed(&sign_seed, payload, b"").unwrap_or_else(|e| {
        eprintln!("ML-DSA-65 签名失败：{e}");
        std::process::exit(1);
    });
    hex(&sig)
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for pair in s.as_bytes().as_chunks::<2>().0 {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push((hi as u8) << 4 | lo as u8);
    }
    Some(out)
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}
