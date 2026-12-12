//! Minimal pure-Win32 HTTPS GET client backed by `WinHttp`.
//!
//! Zero external HTTP/TLS crates — uses Windows' built-in Schannel TLS stack
//! and system proxy settings, with strict timeouts and a hard response-size cap.

use std::ffi::c_void;
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts, URL_COMPONENTS,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
    WINHTTP_FLAG_SECURE, WINHTTP_INTERNET_SCHEME, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE,
};

use crate::win_helpers::to_wide;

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

/// Process-wide WinHTTP session handle shared across concurrent requests for
/// TCP/TLS connection pooling. Intentionally never closed until process exit.
struct SharedWinHttpSession(*mut c_void);

// SAFETY: WinHTTP session handles returned by `WinHttpOpen` are thread-safe for
// concurrent `WinHttpConnect` calls across threads.
unsafe impl Send for SharedWinHttpSession {}
unsafe impl Sync for SharedWinHttpSession {}

static SHARED_SESSION: OnceLock<SharedWinHttpSession> = OnceLock::new();
static SESSION_INIT_LOCK: Mutex<()> = Mutex::new(());

fn shared_session() -> Result<*mut c_void, String> {
    if let Some(session) = SHARED_SESSION.get() {
        return Ok(session.0);
    }
    let _guard = crate::win_helpers::lock_or_recover(&SESSION_INIT_LOCK);
    if let Some(session) = SHARED_SESSION.get() {
        return Ok(session.0);
    }
    let agent = to_wide("YAL-Launcher/1.2");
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
    let _ = SHARED_SESSION.set(SharedWinHttpSession(session));
    Ok(session)
}

// Field order is load-bearing: Rust drops fields in declaration order, and WinHTTP
// requires child handles (`request`) to close before parent handles (`_connect`).
// The shared session handle stays open for the lifetime of the process so WinHTTP
// can pool TCP/TLS connections across requests.
struct OpenHttpRequest {
    request: WinHttpHandle,
    _connect: WinHttpHandle,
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
    let wide_url = to_wide(trimmed);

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

    // SAFETY: `wide_url` is NUL-terminated; pass the slice excluding the trailing NUL.
    unsafe {
        WinHttpCrackUrl(&wide_url[..wide_url.len() - 1], 0, &mut comps)
            .map_err(|e| format!("invalid URL: {e}"))?;
    }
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
    if !is_https {
        let host_str = String::from_utf16_lossy(&host_buf[..host_len]);
        match policy {
            UrlPolicy::HttpsOnly => return Err("only https:// URLs are permitted".to_string()),
            UrlPolicy::HttpsOrLoopbackHttp
                if !(host_str.eq_ignore_ascii_case("localhost")
                    || matches!(host_str.as_str(), "127.0.0.1" | "[::1]" | "::1")) =>
            {
                return Err(
                    "only https:// or localhost http:// endpoints are permitted".to_string()
                );
            }
            UrlPolicy::HttpsOrLoopbackHttp => {}
        }
    }

    let mut host = host_buf[..host_len].to_vec();
    host.push(0);
    let path_len = comps.dwUrlPathLength as usize;
    let mut path = if path_len > 0 {
        path_buf[..path_len].to_vec()
    } else {
        vec![b'/' as u16]
    };
    path.push(0);
    Ok((is_https, comps.nPort, host, path))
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

    let session = shared_session()?;

    let connect = unsafe { WinHttpConnect(session, PCWSTR(host.as_ptr()), port, 0) };
    if connect.is_null() {
        return Err("WinHttpConnect failed".to_string());
    }
    let connect = WinHttpHandle(connect);

    let verb = to_wide(method);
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

    let timeout = timeout_ms.max(1000);
    unsafe {
        let _ = WinHttpSetTimeouts(request.0, timeout, timeout, timeout, timeout);
    }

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
    })
}

fn stream_response(
    open: &OpenHttpRequest,
    max_bytes: usize,
    limit_err: impl FnOnce() -> String,
    mut on_chunk: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<usize, String> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: usize = 0;
    let mut limit_err = Some(limit_err);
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
            .ok_or_else(|| "HTTP response size overflow".to_string())?;
        if total > max_bytes {
            return Err((limit_err.take().unwrap())());
        }
        on_chunk(&buf[..n])?;
    }
    Ok(total)
}

fn read_text_response(open: &OpenHttpRequest) -> Result<String, String> {
    let mut body = Vec::new();
    stream_response(
        open,
        MAX_RESPONSE_BYTES,
        || "HTTP response exceeded size limit".to_string(),
        |chunk| {
            body.extend_from_slice(chunk);
            Ok(())
        },
    )?;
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
    let result = stream_response(
        &open,
        max_bytes,
        || format!("download exceeded limit ({max_bytes} bytes)"),
        |chunk| {
            file.write_all(chunk)
                .map_err(|e| format!("write failed: {e}"))
        },
    )
    .and_then(|total| {
        file.flush().map_err(|e| format!("flush failed: {e}"))?;
        Ok(total)
    });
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

    fn read_http_request_path(
        stream: &mut std::net::TcpStream,
        stop: &std::sync::atomic::AtomicBool,
    ) -> Option<String> {
        use std::io::{ErrorKind, Read};
        use std::sync::atomic::Ordering;

        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        let header_end = loop {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            match stream.read(&mut chunk) {
                Ok(0) => return None,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    continue;
                }
                Err(_) => return None,
            }
        };
        let head = String::from_utf8_lossy(&buf[..header_end]);
        let path = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("/")
            .to_string();
        let content_length = head
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                if k.eq_ignore_ascii_case("content-length") {
                    v.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let mut remaining = content_length.saturating_sub(buf.len().saturating_sub(header_end));
        while remaining > 0 {
            let to_read = remaining.min(chunk.len());
            match stream.read(&mut chunk[..to_read]) {
                Ok(0) => break,
                Ok(n) => remaining -= n,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    if stop.load(Ordering::Relaxed) {
                        return None;
                    }
                }
                Err(_) => break,
            }
        }
        Some(path)
    }

    #[test]
    fn shared_session_reuses_single_handle_and_pools_loopback_connections() {
        use std::io::Write as _;
        use std::net::{TcpListener, TcpStream};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::Duration;

        let first = shared_session().expect("initialize shared WinHTTP session") as usize;
        assert_ne!(first, 0);
        let handles: Vec<usize> = std::thread::scope(|scope| {
            (0..4)
                .map(|_| scope.spawn(|| shared_session().expect("shared WinHTTP session") as usize))
                .collect::<Vec<_>>()
                .into_iter()
                .map(|h| h.join().expect("session handle thread"))
                .collect()
        });
        for handle in handles {
            assert_eq!(handle, first);
        }

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback server");
        let addr = listener.local_addr().expect("local addr");
        let stop = Arc::new(AtomicBool::new(false));
        let connections = Arc::new(AtomicUsize::new(0));
        let stop_srv = Arc::clone(&stop);
        let conn_srv = Arc::clone(&connections);

        let server = std::thread::spawn(move || {
            let mut workers = Vec::new();
            while let Ok((mut stream, _)) = listener.accept() {
                if stop_srv.load(Ordering::Relaxed) {
                    break;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
                conn_srv.fetch_add(1, Ordering::Relaxed);
                let stop_worker = Arc::clone(&stop_srv);
                workers.push(std::thread::spawn(move || {
                    while read_http_request_path(&mut stream, &stop_worker).is_some() {
                        let body = "pong";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        if stream.write_all(resp.as_bytes()).is_err() {
                            break;
                        }
                    }
                }));
            }
            for worker in workers {
                let _ = worker.join();
            }
        });

        let url = format!("http://{addr}/ping");
        for _ in 0..6 {
            let body = https_get(&url, 5_000).expect("loopback GET should succeed");
            assert_eq!(body, "pong");
        }

        stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(addr);
        let _ = server.join();

        let accepted = connections.load(Ordering::Relaxed);
        assert!(
            accepted < 6,
            "expected shared WinHTTP session to pool connections across 6 requests, got {accepted}"
        );
    }

    #[test]
    fn per_request_timeouts_are_independent_across_concurrent_threads() {
        use std::io::Write as _;
        use std::net::{TcpListener, TcpStream};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Barrier};
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback timeout server");
        let addr = listener.local_addr().expect("local addr");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);

        let server = std::thread::spawn(move || {
            let mut workers = Vec::new();
            while let Ok((mut stream, _)) = listener.accept() {
                if stop_srv.load(Ordering::Relaxed) {
                    break;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
                let stop_worker = Arc::clone(&stop_srv);
                workers.push(std::thread::spawn(move || {
                    if let Some(path) = read_http_request_path(&mut stream, &stop_worker) {
                        let delay_ms = if path == "/slow" { 1_800 } else { 1_300 };
                        std::thread::sleep(Duration::from_millis(delay_ms));
                        let body = "ok";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                }));
            }
            for worker in workers {
                let _ = worker.join();
            }
        });

        let barrier = Barrier::new(2);
        let slow_url = format!("http://{addr}/slow");
        let medium_url = format!("http://{addr}/medium");

        let (short_res, long_res) = std::thread::scope(|scope| {
            let short_handle = scope.spawn(|| {
                barrier.wait();
                https_get(&slow_url, 1_000)
            });
            let long_handle = scope.spawn(|| {
                barrier.wait();
                https_get(&medium_url, 5_000)
            });
            (
                short_handle.join().expect("short timeout thread"),
                long_handle.join().expect("long timeout thread"),
            )
        });

        stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(addr);
        let _ = server.join();

        assert!(
            short_res.is_err(),
            "1000ms request against 1800ms response should time out"
        );
        assert_eq!(
            long_res.expect("5000ms request against 1300ms response should succeed"),
            "ok"
        );
    }
}
