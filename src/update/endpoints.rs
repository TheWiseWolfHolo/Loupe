// SPDX-License-Identifier: GPL-3.0-only
//! 更新清单与安装包下载地址。
//!
//! 默认直接从 GitHub Releases 读取 `latest.json`；发行维护者也可在编译期通过
//! `LOUPE_UPDATE_MANIFEST_URL` 环境变量覆盖清单地址。

/// 默认官方更新清单地址（GitHub Releases 最新版资产）。
const DEFAULT_MANIFEST: &str = "https://github.com/TheWiseWolfHolo/Loupe/releases/latest/download/latest.json";

/// 编译期可覆盖的更新清单地址（通过 `LOUPE_UPDATE_MANIFEST_URL` 注入）。
pub const LATEST_MANIFEST: &str = match option_env!("LOUPE_UPDATE_MANIFEST_URL") {
    Some(url) => {
        if url.is_empty() {
            DEFAULT_MANIFEST
        } else {
            url
        }
    }
    None => DEFAULT_MANIFEST,
};

/// 某个下载地址的候选列表（优先直连目标地址，不默认经由第三方代理中转）。
pub fn candidates(url: &str) -> Vec<String> {
    vec![url.to_string()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_url_is_first_and_only_candidate() {
        let gh = "https://github.com/TheWiseWolfHolo/Loupe/releases/latest/download/latest.json";
        let list = candidates(gh);
        assert_eq!(list, vec![gh.to_string()]);
    }

    #[test]
    fn custom_manifest_url_is_untouched() {
        let custom = "https://example.com/loupe/latest.json";
        assert_eq!(candidates(custom), vec![custom.to_string()]);
    }

    #[test]
    fn default_manifest_points_to_https_json() {
        assert!(LATEST_MANIFEST.starts_with("https://"));
        assert!(LATEST_MANIFEST.ends_with(".json"));
    }
}
