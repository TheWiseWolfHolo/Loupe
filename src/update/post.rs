// SPDX-License-Identifier: GPL-3.0-only
//! 用 WinHTTP 发 JSON POST 请求，给用户自己配置的翻译接口用。
//! 更新链路只走 `http.rs` 里的 https GET；这里额外允许 http 和自定义端口，因为本机或内网的接口网关常见这种地址。

use std::ffi::c_void;

use windows::Win32::Networking::WinHttp::*;
use windows::core::{PCWSTR, w};

const CONNECT_TIMEOUT_MS: i32 = 10_000;
/// 模型生成整段回复可能要几十秒。
const RECEIVE_TIMEOUT_MS: i32 = 120_000;
const MAX_RESPONSE: usize = 8 * 1024 * 1024;

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

#[derive(Debug, PartialEq, Eq)]
pub struct Target {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

/// 拆出协议、主机、端口和路径。只接受 `http://` 与 `https://`。
pub fn parse_url(url: &str) -> Option<Target> {
    let (secure, rest) = match (url.strip_prefix("https://"), url.strip_prefix("http://")) {
        (Some(rest), _) => (true, rest),
        (_, Some(rest)) => (false, rest),
        _ => return None,
    };
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    let default_port = if secure { 443 } else { 80 };
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        // RFC 3986 IPv6 字面量：`[::1]` 或 `[::1]:8080`
        let (h, rest_port) = after_open.split_once(']')?;
        let port = if rest_port.is_empty() {
            default_port
        } else {
            rest_port.strip_prefix(':')?.parse().ok()?
        };
        (h, port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, p.parse().ok()?),
            None => (authority, default_port),
        }
    };
    if host.is_empty()
        || host.contains(['@', ' ', '\\', '#', '?', '[', ']'])
        || url.chars().any(char::is_control)
        || port == 0
    {
        return None;
    }
    Some(Target {
        secure,
        host: host.to_string(),
        port,
        path,
    })
}

/// POST 一段 JSON，返回（状态码, 响应体）。非 2xx 也返回响应体，里面通常有接口给的错误说明。
pub fn post_json(url: &str, headers: &[(&str, &str)], body: &[u8]) -> Result<(u32, Vec<u8>), String> {
    let target = parse_url(url).ok_or("接口地址无效")?;
    let (agent, host_w, path_w) = (wide("loupe"), wide(&target.host), wide(&target.path));
    let mut header_text = String::from("Content-Type: application/json\r\nAccept: application/json\r\n");
    for (name, value) in headers {
        if name.contains(['\r', '\n', ':']) || value.contains(['\r', '\n']) {
            return Err("请求头含非法字符".into());
        }
        header_text.push_str(&format!("{name}: {value}\r\n"));
    }
    // 不能带结尾的 0：包装函数拿切片长度当头部长度
    let header_w: Vec<u16> = header_text.encode_utf16().collect();
    let len = u32::try_from(body.len()).map_err(|_| "请求体过大")?;

    unsafe {
        let session = Handle(WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            return Err("WinHttpOpen 失败".into());
        }
        for (option, ms) in [
            (WINHTTP_OPTION_CONNECT_TIMEOUT, CONNECT_TIMEOUT_MS),
            (WINHTTP_OPTION_RECEIVE_TIMEOUT, RECEIVE_TIMEOUT_MS),
            (WINHTTP_OPTION_SEND_TIMEOUT, RECEIVE_TIMEOUT_MS),
        ] {
            let _ = WinHttpSetOption(Some(session.0), option, Some(&ms.to_le_bytes()));
        }
        let connect = Handle(WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), target.port, 0));
        if connect.0.is_null() {
            return Err(format!("无法连接 {}", target.host));
        }
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            w!("POST"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            if target.secure {
                WINHTTP_FLAG_SECURE
            } else {
                WINHTTP_OPEN_REQUEST_FLAGS(0)
            },
        ));
        if request.0.is_null() {
            return Err("WinHttpOpenRequest 失败".into());
        }
        // 认证头、文字和截图只允许投递给用户选择的服务。
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&WINHTTP_DISABLE_REDIRECTS.to_le_bytes()),
        )
        .map_err(|e| format!("无法禁止接口重定向。{e}"))?;
        let sent = WinHttpSendRequest(
            request.0,
            Some(&header_w),
            Some(body.as_ptr() as *const c_void),
            len,
            len,
            0,
        );
        if sent.is_err() || WinHttpReceiveResponse(request.0, std::ptr::null_mut()).is_err() {
            let err = windows::Win32::Foundation::GetLastError();
            return Err(format!("请求 {} 失败（错误码 {}）", target.host, err.0));
        }
        let mut status = 0u32;
        let mut size = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut size,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("读取状态码失败：{e}"))?;

        let mut out = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            if WinHttpReadData(request.0, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut read).is_err() {
                return Err("读取响应失败".into());
            }
            if read == 0 {
                break;
            }
            out.extend_from_slice(&buf[..read as usize]);
            if out.len() > MAX_RESPONSE {
                return Err("响应过大，已中止".into());
            }
        }
        Ok((status, out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_scheme_host_port_and_path() {
        let t = parse_url("https://api.example.com/v1/chat/completions").unwrap();
        assert_eq!(
            (t.secure, t.host.as_str(), t.port, t.path.as_str()),
            (true, "api.example.com", 443, "/v1/chat/completions")
        );
        let t = parse_url("http://127.0.0.1:3000/v1").unwrap();
        assert_eq!(
            (t.secure, t.host.as_str(), t.port, t.path.as_str()),
            (false, "127.0.0.1", 3000, "/v1")
        );
        assert_eq!(parse_url("http://localhost").unwrap().path, "/");
        for bad in [
            "ftp://x/y",
            "api.example.com/v1",
            "https:///x",
            "https://a:notaport/x",
            "https://user@host/x",
        ] {
            assert!(parse_url(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn rejects_header_injection_before_touching_the_network() {
        assert!(post_json("https://example.com/x", &[("X-A", "1\r\nX-B: 2")], b"{}").is_err());
        assert!(post_json("not a url", &[], b"{}").is_err());
    }
}
