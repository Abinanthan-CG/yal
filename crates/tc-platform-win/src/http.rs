//! Minimal pure-Win32 HTTPS GET client backed by `WinHttp`.
//!
//! Zero external HTTP/TLS crates — uses Windows' built-in Schannel TLS stack
//! and system proxy settings, with strict timeouts and a hard response-size cap.

use std::ffi::c_void;
use std::io::Write;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts, URL_COMPONENTS,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
    WINHTTP_FLAG_SECURE, WINHTTP_INTERNET_SCHEME, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE,
};

/// Maximum response body size for in-memory text fetches (2 MiB — exchange rate JSON feeds).
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// RAII guard for a `WinHttp` `HINTERNET` handle (`*mut c_void`).
struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

// Field order is load-bearing: Rust drops fields in declaration order, and WinHTTP
// requires child handles (`request`) to close before parent handles (`connect`, `session`).
struct OpenHttpRequest {
    request: WinHttpHandle,
    _connect: WinHttpHandle,
    _session: WinHttpHandle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UrlPolicy {
    /// Standard `https://` only (downloads, external public APIs).
    HttpsOnly,
    /// `https://` anywhere, or `http://` strictly to loopback (`localhost`, `127.0.0.1`, `[::1]`)
    /// with zero embedded `userinfo@` credentials.
    HttpsOrLoopbackHttp,
}

fn crack_and_validate_url(
    url: &str,
    policy: UrlPolicy,
) -> Result<(bool, u16, Vec<u16>, Vec<u16>), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("URL is empty".to_string());
    }
    let wide_url: Vec<u16> = trimmed.encode_utf16().chain(std::iter::once(0)).collect();

    let mut host_buf = vec![0u16; 256];
    let mut path_buf = vec![0u16; wide_url.len().max(256)];
    let mut user_buf = vec![0u16; 64];
    let mut pass_buf = vec![0u16; 64];
    let mut comps = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: windows::core::PWSTR(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: windows::core::PWSTR(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        lpszUserName: windows::core::PWSTR(user_buf.as_mut_ptr()),
        dwUserNameLength: user_buf.len() as u32,
        lpszPassword: windows::core::PWSTR(pass_buf.as_mut_ptr()),
        dwPasswordLength: pass_buf.len() as u32,
        ..Default::default()
    };

    unsafe {
        WinHttpCrackUrl(&wide_url[..wide_url.len() - 1], 0, &mut comps)
            .map_err(|e| format!("invalid URL: {e}"))?;
    }

    // Reject embedded `user:pass@host` credentials to prevent URL authority confusion / SSRF.
    if comps.dwUserNameLength != 0 || comps.dwPasswordLength != 0 {
        return Err("URLs containing embedded userinfo credentials are not permitted".to_string());
    }

    let is_http = comps.nScheme == WINHTTP_INTERNET_SCHEME(1);
    let is_https = comps.nScheme == WINHTTP_INTERNET_SCHEME(2);
    if !is_http && !is_https {
        return Err("only http:// and https:// schemes are supported".to_string());
    }

    let host_len = comps.dwHostNameLength as usize;
    if host_len == 0 {
        return Err("URL host is empty".to_string());
    }
    let host_str = String::from_utf16_lossy(&host_buf[..host_len]);

    match policy {
        UrlPolicy::HttpsOnly => {
            if !is_https {
                return Err("only https:// URLs are permitted".to_string());
            }
        }
        UrlPolicy::HttpsOrLoopbackHttp => {
            if !is_https {
                let is_loopback = host_str.eq_ignore_ascii_case("localhost")
                    || host_str == "127.0.0.1"
                    || host_str == "[::1]"
                    || host_str == "::1";
                if !is_loopback {
                    return Err(
                        "only https:// or localhost http:// endpoints are permitted".to_string()
                    );
                }
            }
        }
    }

    let port = comps.nPort;
    let path_len = comps.dwUrlPathLength as usize;

    let mut host: Vec<u16> = host_buf[..host_len].to_vec();
    host.push(0);

    let mut path: Vec<u16> = if path_len > 0 {
        path_buf[..path_len].to_vec()
    } else {
        vec![b'/' as u16]
    };
    path.push(0);

    Ok((is_https, port, host, path))
}

/// Returns `true` when `url` passes WinHTTP parsing as `https://` or loopback `http://`
/// (`localhost`, `127.0.0.1`, `[::1]`) with no embedded `userinfo@`.
#[cfg(test)]
pub(crate) fn is_allowed_api_url(url: &str) -> bool {
    crack_and_validate_url(url, UrlPolicy::HttpsOrLoopbackHttp).is_ok()
}

fn open_http_request(
    method: &str,
    url: &str,
    policy: UrlPolicy,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout_ms: i32,
) -> Result<OpenHttpRequest, String> {
    let (is_https, port, host, path) = crack_and_validate_url(url, policy)?;

    // Reject CR/LF/NUL in header names or values to block HTTP header injection.
    for (name, value) in headers {
        if name.is_empty()
            || name
                .bytes()
                .any(|b| matches!(b, b'\r' | b'\n' | b'\0' | b':'))
            || value.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0'))
        {
            return Err("HTTP header contains invalid control characters".to_string());
        }
    }

    let agent: Vec<u16> = "YAL-Launcher/1.2\0".encode_utf16().collect();
    let session = unsafe {
        WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if session.is_null() {
        return Err("WinHttpOpen failed".to_string());
    }
    let session = WinHttpHandle(session);

    let timeout = timeout_ms.max(1000);
    unsafe {
        let _ = WinHttpSetTimeouts(session.0, timeout, timeout, timeout, timeout);
    }

    let connect = unsafe { WinHttpConnect(session.0, PCWSTR(host.as_ptr()), port, 0) };
    if connect.is_null() {
        return Err("WinHttpConnect failed".to_string());
    }
    let connect = WinHttpHandle(connect);

    let verb: Vec<u16> = method.encode_utf16().chain(std::iter::once(0)).collect();
    let flags = if is_https {
        WINHTTP_FLAG_SECURE
    } else {
        Default::default()
    };
    let request = unsafe {
        WinHttpOpenRequest(
            connect.0,
            PCWSTR(verb.as_ptr()),
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    if request.is_null() {
        return Err("WinHttpOpenRequest failed".to_string());
    }
    let request = WinHttpHandle(request);

    for (name, value) in headers {
        let header_line = format!("{name}: {value}\r\n");
        let wide_hdr: Vec<u16> = header_line.encode_utf16().collect();
        unsafe {
            WinHttpAddRequestHeaders(
                request.0,
                &wide_hdr,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )
            .map_err(|e| format!("WinHttpAddRequestHeaders failed: {e}"))?;
        }
    }

    let (body_ptr, body_len) = match body {
        Some(bytes) if !bytes.is_empty() => {
            let len = u32::try_from(bytes.len())
                .map_err(|_| "HTTP request body exceeds u32".to_string())?;
            (Some(bytes.as_ptr() as *const c_void), len)
        }
        _ => (None, 0),
    };

    unsafe {
        WinHttpSendRequest(request.0, None, body_ptr, body_len, body_len, 0)
            .map_err(|e| format!("WinHttpSendRequest failed: {e}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|e| format!("WinHttpReceiveResponse failed: {e}"))?;
    }

    let mut status_code: u32 = 0;
    let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut c_void),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("WinHttpQueryHeaders failed: {e}"))?;
    }
    if !(200..300).contains(&status_code) {
        return Err(format!("HTTP status {status_code}"));
    }

    Ok(OpenHttpRequest {
        request,
        _connect: connect,
        _session: session,
    })
}

fn read_text_response(open: &OpenHttpRequest) -> Result<String, String> {
    let mut body = Vec::new();
    loop {
        let mut available: u32 = 0;
        unsafe {
            WinHttpQueryDataAvailable(open.request.0, &mut available)
                .map_err(|e| format!("WinHttpQueryDataAvailable failed: {e}"))?;
        }
        if available == 0 {
            break;
        }
        let chunk_len = (available as usize).min(64 * 1024);
        if body.len().saturating_add(chunk_len) > MAX_RESPONSE_BYTES {
            return Err("HTTP response exceeded size limit".to_string());
        }
        let start = body.len();
        body.resize(start + chunk_len, 0);
        let mut read: u32 = 0;
        unsafe {
            WinHttpReadData(
                open.request.0,
                body[start..].as_mut_ptr() as *mut c_void,
                chunk_len as u32,
                &mut read,
            )
            .map_err(|e| format!("WinHttpReadData failed: {e}"))?;
        }
        body.truncate(start + read as usize);
        if read == 0 {
            break;
        }
    }

    String::from_utf8(body).map_err(|e| format!("response was not valid UTF-8: {e}"))
}

/// Perform a blocking HTTPS GET request (or loopback HTTP) and return the UTF-8 response body.
pub fn https_get(url: &str, timeout_ms: i32) -> Result<String, String> {
    let open = open_http_request(
        "GET",
        url,
        UrlPolicy::HttpsOrLoopbackHttp,
        &[],
        None,
        timeout_ms,
    )?;
    read_text_response(&open)
}

/// Perform a blocking HTTPS (or loopback `http://127.0.0.1` / `localhost`) POST request
/// with a UTF-8 JSON body and optional headers, returning the UTF-8 response body.
pub fn https_post_json(
    url: &str,
    headers: &[(&str, &str)],
    json_body: &str,
    timeout_ms: i32,
) -> Result<String, String> {
    let mut all_headers = Vec::with_capacity(headers.len() + 1);
    let has_content_type = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    if !has_content_type {
        all_headers.push(("Content-Type", "application/json; charset=utf-8"));
    }
    all_headers.extend_from_slice(headers);

    let open = open_http_request(
        "POST",
        url,
        UrlPolicy::HttpsOrLoopbackHttp,
        &all_headers,
        Some(json_body.as_bytes()),
        timeout_ms,
    )?;
    read_text_response(&open)
}

/// Stream a blocking HTTPS GET download directly to `dest` in 64 KiB chunks with a
/// hard byte ceiling `max_bytes`. Uses Windows Schannel TLS and follows HTTPS redirects
/// automatically without pulling external HTTP/TLS crates.
pub fn https_download_to_file(
    url: &str,
    dest: &Path,
    max_bytes: usize,
    timeout_ms: i32,
) -> Result<usize, String> {
    let open = open_http_request("GET", url, UrlPolicy::HttpsOnly, &[], None, timeout_ms)?;

    let mut file = std::fs::File::create(dest)
        .map_err(|e| format!("could not create `{}`: {e}", dest.display()))?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: usize = 0;

    let result = (|| -> Result<usize, String> {
        loop {
            let mut available: u32 = 0;
            unsafe {
                WinHttpQueryDataAvailable(open.request.0, &mut available)
                    .map_err(|e| format!("WinHttpQueryDataAvailable failed: {e}"))?;
            }
            if available == 0 {
                break;
            }
            let to_read = (available as usize).min(buf.len());
            let mut read: u32 = 0;
            unsafe {
                WinHttpReadData(
                    open.request.0,
                    buf.as_mut_ptr() as *mut c_void,
                    to_read as u32,
                    &mut read,
                )
                .map_err(|e| format!("WinHttpReadData failed: {e}"))?;
            }
            if read == 0 {
                break;
            }
            let n = read as usize;
            total = total
                .checked_add(n)
                .ok_or_else(|| "download size overflow".to_string())?;
            if total > max_bytes {
                return Err(format!("download exceeded limit ({max_bytes} bytes)"));
            }
            file.write_all(&buf[..n])
                .map_err(|e| format!("write failed: {e}"))?;
        }
        file.flush().map_err(|e| format!("flush failed: {e}"))?;
        Ok(total)
    })();

    if result.is_err() {
        drop(file);
        let _ = std::fs::remove_file(dest);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_malformed_urls_without_panicking() {
        assert!(https_get("not a url", 2000).is_err());
        assert!(https_get("", 2000).is_err());
        assert!(https_post_json("http://example.com/v1", &[], "{}", 2000).is_err());
    }

    #[test]
    fn allowed_api_url_permits_https_and_loopback_http_only() {
        assert!(is_allowed_api_url(
            "https://api-free.deepl.com/v2/translate"
        ));
        assert!(is_allowed_api_url(
            "http://127.0.0.1:11434/v1/chat/completions"
        ));
        assert!(is_allowed_api_url(
            "http://localhost:1234/v1/chat/completions"
        ));
        assert!(is_allowed_api_url("http://[::1]:11434/v1/chat/completions"));
        assert!(!is_allowed_api_url("http://example.com/v1"));
        assert!(!is_allowed_api_url("http://192.168.1.5:11434/v1"));
        assert!(!is_allowed_api_url(
            "http://127.0.0.1:x@attacker.example/v1"
        ));
        assert!(!is_allowed_api_url("http://[::1]@attacker.example/v1"));
        assert!(!is_allowed_api_url("file:///C:/Windows/win.ini"));
        // Reject CRLF header injection before hitting network.
        assert!(https_post_json(
            "https://example.com/v1",
            &[("Authorization", "Bearer ok\r\nX-Injected: bad")],
            "{}",
            2000
        )
        .is_err());
    }
}
