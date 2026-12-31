// SPDX-License-Identifier: GPL-3.0-only
//! Windows 原生 DPAPI 本地密钥加解密（绑定当前 Windows 用户，无需额外第三方依赖）。

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::core::PCWSTR;

/// 写入 `config.toml` 的 DPAPI 密文前缀；无此前缀的旧字段按明文透传兼容。
pub const DPAPI_PREFIX: &str = "dpapi:v1:";

const ENTROPY: &[u8] = b"loupe-config-v1";
const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// 确保 `CryptProtectData` / `CryptUnprotectData` 分配的缓冲区一定经 `LocalFree` 释放。
struct DpapiBlobGuard {
    blob: CRYPT_INTEGER_BLOB,
    zero_on_drop: bool,
}

impl DpapiBlobGuard {
    fn new(blob: CRYPT_INTEGER_BLOB, zero_on_drop: bool) -> Self {
        Self { blob, zero_on_drop }
    }

    fn as_slice(&self) -> &[u8] {
        if self.blob.pbData.is_null() || self.blob.cbData == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(self.blob.pbData, self.blob.cbData as usize) }
        }
    }
}

impl Drop for DpapiBlobGuard {
    fn drop(&mut self) {
        if !self.blob.pbData.is_null() {
            if self.zero_on_drop && self.blob.cbData > 0 {
                unsafe {
                    std::ptr::write_bytes(self.blob.pbData, 0, self.blob.cbData as usize);
                }
            }
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.blob.pbData.cast())));
            }
            self.blob.pbData = std::ptr::null_mut();
            self.blob.cbData = 0;
        }
    }
}

/// 使用当前用户的 Windows DPAPI 加密本地密钥，返回带 `dpapi:v1:` 前缀的 Base64 文本。
/// 空字符串直接原样返回；已带 `dpapi:v1:` 前缀时保持幂等，不重复加密。
pub fn protect_secret(plain: &str) -> Result<String, String> {
    if plain.is_empty() || plain.starts_with(DPAPI_PREFIX) {
        return Ok(plain.to_string());
    }
    let raw = plain.as_bytes();
    let len = u32::try_from(raw.len()).map_err(|_| "密钥长度超出 DPAPI 上限".to_string())?;
    let data_in = CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: raw.as_ptr() as *mut u8,
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: ENTROPY.len() as u32,
        pbData: ENTROPY.as_ptr() as *mut u8,
    };
    let mut data_out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &data_in,
            PCWSTR::null(),
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    }
    .map_err(|e| format!("DPAPI 加密失败：{e}"))?;

    let guard = DpapiBlobGuard::new(data_out, false);
    Ok(format!("{DPAPI_PREFIX}{}", base64_encode(guard.as_slice())))
}

/// 解密 `config.toml` 中保存的密钥。
/// 空字符串原样返回；不以 `dpapi:v1:` 开头时视为历史明文直接透传，保证向后兼容。
pub fn unprotect_secret(stored: &str) -> Result<String, String> {
    if stored.is_empty() {
        return Ok(String::new());
    }
    let Some(encoded) = stored.strip_prefix(DPAPI_PREFIX) else {
        return Ok(stored.to_string());
    };
    if encoded.is_empty() {
        return Err("DPAPI 密文负载为空".to_string());
    }
    let cipher = base64_decode(encoded)?;
    let len = u32::try_from(cipher.len()).map_err(|_| "DPAPI 密文长度无效".to_string())?;
    let data_in = CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: cipher.as_ptr() as *mut u8,
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: ENTROPY.len() as u32,
        pbData: ENTROPY.as_ptr() as *mut u8,
    };
    let mut data_out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &data_in,
            None,
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    }
    .map_err(|e| format!("DPAPI 解密失败：{e}"))?;

    let guard = DpapiBlobGuard::new(data_out, true);
    String::from_utf8(guard.as_slice().to_vec()).map_err(|e| format!("DPAPI 解密结果非有效 UTF-8：{e}"))
}

fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64_TABLE[((n >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_TABLE[(n & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn b64_val(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some(u32::from(byte - b'A')),
        b'a'..=b'z' => Some(u32::from(byte - b'a' + 26)),
        b'0'..=b'9' => Some(u32::from(byte - b'0' + 52)),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        return Err("Base64 密文长度必须是 4 的倍数".to_string());
    }
    let chunks = bytes.len() / 4;
    let mut out = Vec::with_capacity(chunks * 3);
    for (idx, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let is_last = idx + 1 == chunks;
        let a = b64_val(chunk[0]).ok_or_else(|| "Base64 包含非法字符".to_string())?;
        let b = b64_val(chunk[1]).ok_or_else(|| "Base64 包含非法字符".to_string())?;
        match (chunk[2], chunk[3]) {
            (b'=', b'=') if is_last => {
                out.push(((a << 2) | (b >> 4)) as u8);
            }
            (c2, b'=') if is_last => {
                let c = b64_val(c2).ok_or_else(|| "Base64 包含非法字符".to_string())?;
                out.push(((a << 2) | (b >> 4)) as u8);
                out.push((((b & 0x0F) << 4) | (c >> 2)) as u8);
            }
            (c2, c3) => {
                let c = b64_val(c2).ok_or_else(|| "Base64 包含非法字符".to_string())?;
                let d = b64_val(c3).ok_or_else(|| "Base64 包含非法字符".to_string())?;
                out.push(((a << 2) | (b >> 4)) as u8);
                out.push((((b & 0x0F) << 4) | (c >> 2)) as u8);
                out.push((((c & 0x03) << 6) | d) as u8);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_string_roundtrip() {
        assert_eq!(protect_secret("").unwrap(), "");
        assert_eq!(unprotect_secret("").unwrap(), "");
    }

    #[test]
    fn ascii_and_utf8_secrets_roundtrip() {
        let ascii = "sk-live-loupe-dpapi-0123456789abcdef";
        let enc_ascii = protect_secret(ascii).expect("ASCII 密钥加密应成功");
        assert!(enc_ascii.starts_with(DPAPI_PREFIX));
        assert!(!enc_ascii.contains(ascii), "密文中不应出现明文");
        assert_eq!(unprotect_secret(&enc_ascii).expect("ASCII 密钥解密应成功"), ascii);

        let utf8 = "密钥-测试-Loupe-🔑-αβγ";
        let enc_utf8 = protect_secret(utf8).expect("UTF-8 密钥加密应成功");
        assert!(enc_utf8.starts_with(DPAPI_PREFIX));
        assert!(!enc_utf8.contains(utf8));
        assert_eq!(unprotect_secret(&enc_utf8).expect("UTF-8 密钥解密应成功"), utf8);
    }

    #[test]
    fn legacy_plaintext_passes_through_unchanged() {
        let legacy = "sk-legacy-plaintext-key-999";
        assert_eq!(unprotect_secret(legacy).unwrap(), legacy);
    }

    #[test]
    fn corrupted_base64_and_payload_return_err() {
        assert!(unprotect_secret("dpapi:v1:").is_err());
        assert!(unprotect_secret("dpapi:v1:abc").is_err());
        assert!(unprotect_secret("dpapi:v1:!!!invalid!!!").is_err());
        assert!(unprotect_secret("dpapi:v1:AA==AAAA").is_err());
        assert!(unprotect_secret("dpapi:v1:AQIDBA==").is_err());
    }

    #[test]
    fn double_protect_is_idempotent() {
        let plain = "mk-idempotent-secret-42";
        let once = protect_secret(plain).expect("首次加密应成功");
        let twice = protect_secret(&once).expect("二次加密应保持幂等");
        assert_eq!(once, twice, "已带前缀的密文不应重复加密");
        assert_eq!(unprotect_secret(&twice).expect("幂等密文应能正常解密"), plain);
    }

    #[test]
    fn base64_codec_vectors() {
        for sample in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar"] {
            let encoded = base64_encode(sample);
            let decoded = base64_decode(&encoded).unwrap();
            assert_eq!(decoded, sample);
        }
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
    }
}
