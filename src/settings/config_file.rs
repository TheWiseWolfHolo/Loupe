// SPDX-License-Identifier: GPL-3.0-only
//! 保存运行配置以及备份无法解析的文件。

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::Config;

impl Config {
    pub fn load() -> Result<Self, String> {
        Self::load_from_path(&Self::config_path())
    }

    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let mut config = load_from(path)?;
        config.normalize();
        config.unprotect_secrets();
        Ok(config)
    }

    pub fn save(&self) {
        if let Err(error) = self.save_to_path(&Self::config_path()) {
            eprintln!("[loupe] 保存配置失败：{error}");
        }
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        let mut persisted = self.clone();
        persisted.protect_secrets()?;
        let text = toml::to_string_pretty(&persisted).map_err(|error| error.to_string())?;
        write_atomic(path, text.as_bytes()).map_err(|error| error.to_string())
    }
}

fn load_from(path: &Path) -> Result<Config, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(error) => return Err(format!("读取配置文件失败（{}）：{error}", path.display())),
    };
    if let Some(config) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| toml::from_str(text).ok())
    {
        return Ok(config);
    }
    let backup = sibling(path, "broken");
    fs::rename(path, &backup).map_err(|error| format!("备份损坏的配置文件失败（{}）：{error}", path.display()))?;
    eprintln!("[loupe] 损坏的配置已备份到 {}，本次使用默认配置", backup.display());
    Ok(Config::default())
}

fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    fs::create_dir_all(path.parent().expect("配置路径包含目录"))?;
    let temporary = sibling(path, "tmp");
    let mut file = File::create_new(&temporary)?;
    let written = file.write_all(data).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn sibling(path: &Path, purpose: &str) -> PathBuf {
    static NEXT_FILE: AtomicUsize = AtomicUsize::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("系统时间早于 Unix 纪元")
        .as_nanos();
    let id = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
    let mut name = path.file_name().expect("配置路径包含文件名").to_os_string();
    name.push(format!(".{purpose}-{stamp}-{}-{id}", std::process::id()));
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_corrupt_bytes_and_replaces_configuration() {
        let dir = sibling(&std::env::temp_dir().join("loupe-config"), "test");
        let path = dir.join("config.toml");
        let corrupt = b"language = \xff";
        write_atomic(&path, corrupt).unwrap();
        assert_eq!(load_from(&path).unwrap().language, "zh-CN");
        assert!(!path.exists());
        let backup = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
        assert!(
            backup
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("config.toml.broken-")
        );
        assert_eq!(fs::read(&backup).unwrap(), corrupt);
        write_atomic(&path, b"pin_border = true").unwrap();
        write_atomic(&path, b"pin_border = false").unwrap();
        assert!(!load_from(&path).unwrap().pin_border);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dpapi_save_load_legacy_and_export_roundtrip() {
        use crate::translate::{CloudOcrConfig, CloudOcrEngine, TranslateConfig};

        let dir = sibling(&std::env::temp_dir().join("loupe-dpapi"), "test");
        let path = dir.join("config.toml");
        let export_path = dir.join("export.toml");
        let legacy_path = dir.join("legacy.toml");
        let corrupt_path = dir.join("corrupt-key.toml");

        let translate_secret = "sk-live-dpapi-translate-secret-123";
        let mistral_secret = "mk-live-dpapi-mistral-secret-456";
        let cfg = Config {
            translate: TranslateConfig {
                model: "gpt-4o-mini".into(),
                api_key: translate_secret.into(),
                ..Default::default()
            },
            cloud_ocr: CloudOcrConfig {
                engine: CloudOcrEngine::MistralOcr,
                mistral_model: "mistral-ocr-latest".into(),
                mistral_api_key: mistral_secret.into(),
                ..Default::default()
            },
            ..Default::default()
        };

        // 1. save_to_path 落盘写 dpapi:v1: 密文，绝不含明文，且不改动内存中的明文
        cfg.save_to_path(&path).expect("save_to_path 应成功");
        assert_eq!(cfg.translate.api_key, translate_secret, "内存中的翻译密钥不应被改写");
        assert_eq!(
            cfg.cloud_ocr.mistral_api_key, mistral_secret,
            "内存中的 Mistral 密钥不应被改写"
        );

        let disk_raw = fs::read_to_string(&path).expect("读取落盘配置应成功");
        assert!(!disk_raw.contains(translate_secret), "落盘配置不应出现翻译密钥明文");
        assert!(!disk_raw.contains(mistral_secret), "落盘配置不应出现 Mistral 密钥明文");
        let raw_parsed: Config = toml::from_str(&disk_raw).expect("落盘 TOML 应合法");
        assert!(
            raw_parsed
                .translate
                .api_key
                .starts_with(super::super::dpapi::DPAPI_PREFIX),
            "落盘翻译密钥应带 dpapi:v1: 前缀"
        );
        assert!(
            raw_parsed
                .cloud_ocr
                .mistral_api_key
                .starts_with(super::super::dpapi::DPAPI_PREFIX),
            "落盘 Mistral 密钥应带 dpapi:v1: 前缀"
        );

        // 2. load_from_path 透明还原为精确明文
        let reloaded = Config::load_from_path(&path).expect("load_from_path 应成功");
        assert_eq!(reloaded.translate.api_key, translate_secret);
        assert_eq!(reloaded.cloud_ocr.mistral_api_key, mistral_secret);

        // 3. 手写旧明文 TOML 直接透传兼容
        let legacy_toml = "[translate]\nmodel = \"gpt-4o\"\napi_key = \"sk-legacy-plain\"\n\n[cloud_ocr]\nmistral_api_key = \"mk-legacy-plain\"\n";
        fs::write(&legacy_path, legacy_toml).unwrap();
        let legacy_loaded = Config::load_from_path(&legacy_path).expect("读取旧明文配置应成功");
        assert_eq!(legacy_loaded.translate.api_key, "sk-legacy-plain");
        assert_eq!(legacy_loaded.cloud_ocr.mistral_api_key, "mk-legacy-plain");

        // 4. 损坏或跨用户 DPAPI 密文只清空对应密钥，不崩溃也不把密文泄漏到内存
        let corrupt_toml = "[translate]\nmodel = \"gpt-4o\"\napi_key = \"dpapi:v1:AQIDBA==\"\n\n[cloud_ocr]\nmistral_api_key = \"mk-still-plain\"\n";
        fs::write(&corrupt_path, corrupt_toml).unwrap();
        let corrupt_loaded = Config::load_from_path(&corrupt_path).expect("损坏密文不应导致加载崩溃");
        assert!(corrupt_loaded.translate.api_key.is_empty(), "无法解密的密钥应清空");
        assert_eq!(corrupt_loaded.translate.model, "gpt-4o");
        assert_eq!(corrupt_loaded.cloud_ocr.mistral_api_key, "mk-still-plain");

        // 5. export_to_path 仍完全剥离两个密钥（无明文也无密文）
        cfg.export_to_path(&export_path).expect("export_to_path 应成功");
        let exported_raw = fs::read_to_string(&export_path).unwrap();
        assert!(!exported_raw.contains(translate_secret));
        assert!(!exported_raw.contains(mistral_secret));
        assert!(!exported_raw.contains(super::super::dpapi::DPAPI_PREFIX));
        let exported_parsed: Config = toml::from_str(&exported_raw).unwrap();
        assert!(exported_parsed.translate.api_key.is_empty());
        assert!(exported_parsed.cloud_ocr.mistral_api_key.is_empty());

        fs::remove_dir_all(&dir).unwrap();
    }
}
