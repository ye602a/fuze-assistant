//! Remote downloads are separate from LCU: strict public TLS, no cookies or automatic redirects.
//! Release distribution follows the user's system proxy routing, without ambient authentication.
use crate::Result;
use std::{
    collections::HashMap,
    ffi::c_void,
    ptr::{null, null_mut},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use windows_sys::Win32::{Networking::WinHttp::*, Security::Cryptography::*};
struct Handle(*mut c_void);
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}
struct TransferTrace {
    enabled: bool,
    started: Instant,
    headers_ms: Option<u128>,
    api: bool,
    ranged: bool,
    bytes: usize,
}
impl Drop for TransferTrace {
    fn drop(&mut self) {
        if self.enabled {
            let elapsed = self.started.elapsed().as_millis();
            let headers = self.headers_ms.unwrap_or(elapsed);
            eprintln!(
                "update-transfer role={} ranged={} headers_ms={} body_ms={} bytes={}",
                if self.api { "api" } else { "cdn" },
                self.ranged,
                headers,
                elapsed.saturating_sub(headers),
                self.bytes
            );
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn access_type(host: &str) -> u32 {
    // Allowlisted public HTTPS endpoints follow the user's Windows system proxy routing
    // (without ambient authentication); loopback/unknown hosts remain strictly direct.
    match host {
        "api.github.com"
        | "github.com"
        | "release-assets.githubusercontent.com"
        | "objects.githubusercontent.com"
        | "ghfast.top"
        | "gh-proxy.com"
        | "ghproxy.net"
        | "data.aramkit.cn"
        | "arammayhem.com"
        | "ddragon.leagueoflegends.com"
        | "raw.communitydragon.org"
        | "game.gtimg.cn"
        | "mlol.qt.qq.com" => WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        _ if crate::private_update::custom_mirror_host().as_deref()
            == Some(&host.to_ascii_lowercase()) =>
        {
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
        }
        _ => WINHTTP_ACCESS_TYPE_NO_PROXY,
    }
}
fn open_session(access: u32) -> Result<Handle> {
    unsafe {
        let session = handle(WinHttpOpen(
            wide("Fuze-Rust-update").as_ptr(),
            access,
            null(),
            null(),
            0,
        ))?;
        if WinHttpSetTimeouts(session.0, 5000, 5000, 10000, 15000) == 0 {
            return Err("update-network");
        }
        // Raise per-host connection ceiling so concurrent chunk/data workers never queue behind
        // WinHTTP's legacy 2-connection HTTP/1.1 default.
        let max_conns: u32 = 16;
        let _ = WinHttpSetOption(
            session.0,
            WINHTTP_OPTION_MAX_CONNS_PER_SERVER,
            (&max_conns as *const u32).cast(),
            4,
        );
        // Best-effort HTTP/2 multiplexing over TLS (Win10 1607+); silently falls back to HTTP/1.1 Keep-Alive.
        let http2: u32 = WINHTTP_PROTOCOL_FLAG_HTTP2;
        let _ = WinHttpSetOption(
            session.0,
            WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL,
            (&http2 as *const u32).cast(),
            4,
        );
        Ok(session)
    }
}
fn shared_session(access: u32) -> Result<&'static Handle> {
    static PROXY_SESSION: OnceLock<Mutex<Option<&'static Handle>>> = OnceLock::new();
    static DIRECT_SESSION: OnceLock<Mutex<Option<&'static Handle>>> = OnceLock::new();
    let slot = if access == WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY {
        PROXY_SESSION.get_or_init(|| Mutex::new(None))
    } else {
        DIRECT_SESSION.get_or_init(|| Mutex::new(None))
    };
    let mut guard = slot.lock().map_err(|_| "update-network")?;
    if let Some(handle) = *guard {
        return Ok(handle);
    }
    let leaked: &'static Handle = Box::leak(Box::new(open_session(access)?));
    *guard = Some(leaked);
    Ok(leaked)
}
/// Thread-safe per-host WinHTTP connection pool. Holding an `Arc<Handle>` keeps the
/// parent connection handle alive until every concurrent request opened on it finishes.
fn pooled_connection(host: &str) -> Result<Arc<Handle>> {
    static POOL: OnceLock<Mutex<HashMap<(u32, String), Arc<Handle>>>> = OnceLock::new();
    let access = access_type(host);
    let key = (access, host.to_ascii_lowercase());
    let pool = POOL.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(map) = pool.lock() {
        if let Some(existing) = map.get(&key) {
            return Ok(existing.clone());
        }
    }
    let session = shared_session(access)?;
    let created =
        Arc::new(unsafe { handle(WinHttpConnect(session.0, wide(host).as_ptr(), 443, 0))? });
    if let Ok(mut map) = pool.lock() {
        if let Some(existing) = map.get(&key) {
            return Ok(existing.clone());
        }
        if map.len() >= 32 {
            map.clear();
        }
        map.insert(key, created.clone());
    }
    Ok(created)
}
pub(crate) fn is_transient(error: &str) -> bool {
    matches!(
        error,
        "update-network"
            | "update-cancelled-or-timeout"
            | "update-rate-limited"
            | "update-server-busy"
    )
}
/// Bounded cancellable retry with short backoff for transient transport faults only.
pub(crate) fn retry_transient<T>(
    cancel: &dyn Fn() -> bool,
    max_retries: u8,
    mut op: impl FnMut() -> Result<T>,
) -> Result<T> {
    let mut attempt = 0u8;
    loop {
        if cancel() {
            return Err("update-cancelled-or-timeout");
        }
        match op() {
            Ok(value) => return Ok(value),
            Err(error) if attempt < max_retries && !cancel() && is_transient(error) => {
                attempt += 1;
                let backoff_ms = match attempt {
                    1 => 300u64,
                    2 => 900,
                    _ => 1800,
                };
                let until = Instant::now() + Duration::from_millis(backoff_ms);
                while Instant::now() < until {
                    if cancel() {
                        return Err("update-cancelled-or-timeout");
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            Err(error) => return Err(error),
        }
    }
}
fn handle(p: *mut c_void) -> Result<Handle> {
    if p.is_null() {
        Err(network_error("open"))
    } else {
        Ok(Handle(p))
    }
}
fn network_error(stage: &str) -> &'static str {
    let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
    if std::env::var_os("FUZE_UPDATE_VERIFY_TRACE").is_some() {
        // Fixed stage and numeric WinHTTP code only; never headers, URLs or response bodies.
        eprintln!("update-network stage={stage} code={code}");
    }
    if code == ERROR_WINHTTP_TIMEOUT {
        "update-cancelled-or-timeout"
    } else {
        "update-network"
    }
}
fn status_error(code: u32, quota_exhausted: bool) -> Option<&'static str> {
    match code {
        403 if quota_exhausted => Some("update-rate-limited"),
        401 => Some("update-unauthorized"),
        403 => Some("update-forbidden"),
        404 => Some("update-not-found"),
        407 => Some("update-proxy-auth"),
        429 => Some("update-rate-limited"),
        500 | 502 | 503 | 504 => Some("update-server-busy"),
        _ => None,
    }
}
#[cfg(test)]
#[test]
fn status_errors_do_not_invent_rate_limit_or_network_causes() {
    assert_eq!(status_error(403, true), Some("update-rate-limited"));
    assert_eq!(status_error(403, false), Some("update-forbidden"));
    assert_eq!(status_error(404, false), Some("update-not-found"));
    assert_eq!(status_error(407, false), Some("update-proxy-auth"));
    assert_eq!(status_error(429, false), Some("update-rate-limited"));
    assert_eq!(status_error(200, false), None);
}
pub fn digest(bytes: &[u8], sha512: bool) -> Result<Vec<u8>> {
    let mut result = vec![0; if sha512 { 64 } else { 32 }];
    if bytes.len() > u32::MAX as usize {
        return Err("update-size");
    }
    let status = unsafe {
        BCryptHash(
            if sha512 {
                BCRYPT_SHA512_ALG_HANDLE
            } else {
                BCRYPT_SHA256_ALG_HANDLE
            },
            null(),
            0,
            bytes.as_ptr(),
            bytes.len() as u32,
            result.as_mut_ptr(),
            result.len() as u32,
        )
    };
    if status < 0 {
        Err("update-hash")
    } else {
        Ok(result)
    }
}
/// Streaming BCrypt SHA-256 / SHA-512 hasher for single-pass inflate + verify without re-reading disk.
pub struct StreamingHasher {
    handle: BCRYPT_HASH_HANDLE,
    sha512: bool,
}
impl StreamingHasher {
    pub fn new(sha512: bool) -> Result<Self> {
        let mut raw = null_mut();
        let status = unsafe {
            BCryptCreateHash(
                if sha512 {
                    BCRYPT_SHA512_ALG_HANDLE
                } else {
                    BCRYPT_SHA256_ALG_HANDLE
                },
                &mut raw,
                null_mut(),
                0,
                null(),
                0,
                0,
            )
        };
        if status < 0 || raw.is_null() {
            return Err("update-hash");
        }
        Ok(Self {
            handle: raw,
            sha512,
        })
    }
    pub fn update(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut offset = 0usize;
        while offset < bytes.len() {
            let chunk = (bytes.len() - offset).min(u32::MAX as usize);
            let status = unsafe {
                BCryptHashData(
                    self.handle,
                    bytes[offset..offset + chunk].as_ptr(),
                    chunk as u32,
                    0,
                )
            };
            if status < 0 {
                return Err("update-hash");
            }
            offset += chunk;
        }
        Ok(())
    }
    pub fn finish(self) -> Result<Vec<u8>> {
        let mut out = vec![0u8; if self.sha512 { 64 } else { 32 }];
        let status =
            unsafe { BCryptFinishHash(self.handle, out.as_mut_ptr(), out.len() as u32, 0) };
        if status < 0 {
            return Err("update-hash");
        }
        Ok(out)
    }
}
impl Drop for StreamingHasher {
    fn drop(&mut self) {
        unsafe {
            BCryptDestroyHash(self.handle);
        }
    }
}
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn read_bounded(mut reader: impl std::io::Read, limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut limited = std::io::Read::take(&mut reader, limit as u64 + 1);
    std::io::Read::read_to_end(&mut limited, &mut out).map_err(|_| "data-update-json")?;
    if out.len() > limit {
        return Err("update-size");
    }
    Ok(out)
}
/// Transparently decodes ARAMKit CDN compression (`br`, `zstd`, or fallback `gzip`) with a strict output cap.
fn decode_content_encoding(raw: Vec<u8>, encoding: Option<&str>, limit: usize) -> Result<Vec<u8>> {
    const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
    const GZIP_MAGIC: [u8; 2] = [0x1F, 0x8B];
    let tokens: Vec<&str> = encoding
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("identity"))
        .collect();
    if tokens.len() > 3 {
        return Err("data-update-json");
    }
    let mut current = raw;
    if tokens.is_empty() {
        if current.starts_with(&ZSTD_MAGIC) {
            let decoder = ruzstd::decoding::StreamingDecoder::new(current.as_slice())
                .map_err(|_| "data-update-json")?;
            return read_bounded(decoder, limit);
        }
        return Ok(current);
    }
    for token in tokens.into_iter().rev() {
        if token.eq_ignore_ascii_case("br") {
            let decoder = brotli_decompressor::Decompressor::new(current.as_slice(), 4096);
            current = read_bounded(decoder, limit)?;
        } else if token.eq_ignore_ascii_case("zstd") {
            let decoder = ruzstd::decoding::StreamingDecoder::new(current.as_slice())
                .map_err(|_| "data-update-json")?;
            current = read_bounded(decoder, limit)?;
        } else if token.eq_ignore_ascii_case("gzip") || token.eq_ignore_ascii_case("x-gzip") {
            if current.starts_with(&GZIP_MAGIC) {
                let decoder = flate2::read::GzDecoder::new(current.as_slice());
                current = read_bounded(decoder, limit)?;
            }
        } else {
            return Err("data-update-json");
        }
    }
    Ok(current)
}

/// No remote-provided URL is accepted. Resources are constructed from validated version/path.
pub fn aramkit_get(path: &str, limit: usize, cancel: &dyn Fn() -> bool) -> Result<Vec<u8>> {
    if !(path.starts_with("/data/") || path.starts_with("/resources/"))
        || !path.ends_with(".json")
        || fuze_data::safe_path(path.trim_start_matches('/')).is_err()
        || path.contains('?')
        || path.contains('#')
        || path.contains('%')
    {
        return Err("update-url");
    }
    let (raw, encoding) = retry_transient(cancel, 2, || {
        get_with_encoding(fuze_data::aramkit::HOST, path, limit, cancel)
    })?;
    decode_content_encoding(raw, encoding.as_deref(), limit)
}
fn get_with_encoding(
    host: &str,
    path: &str,
    limit: usize,
    cancel: &dyn Fn() -> bool,
) -> Result<(Vec<u8>, Option<String>)> {
    let mut output = Vec::new();
    let (redirect, encoding) =
        transfer_with_encoding(host, path, limit, None, None, cancel, &mut output)?;
    if redirect.is_some() {
        return Err("update-unexpected-redirect");
    }
    Ok((output, encoding))
}
/// Callers select a fixed host and path through the private-channel policy, never LCU auth.
pub(crate) fn get(
    host: &str,
    path: &str,
    limit: usize,
    authorization: Option<&str>,
    range: Option<(u64, u64, u64)>,
    cancel: &dyn Fn() -> bool,
) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    if transfer(host, path, limit, authorization, range, cancel, &mut output)?.is_some() {
        return Err("update-unexpected-redirect");
    }
    Ok(output)
}
/// Streams bytes into staging. Redirects are returned, never followed with ambient credentials.
pub(crate) fn transfer(
    host: &str,
    path: &str,
    limit: usize,
    authorization: Option<&str>,
    range: Option<(u64, u64, u64)>,
    cancel: &dyn Fn() -> bool,
    output: &mut dyn std::io::Write,
) -> Result<Option<String>> {
    let (redirect, _) =
        transfer_with_encoding(host, path, limit, authorization, range, cancel, output)?;
    Ok(redirect)
}
fn transfer_with_encoding(
    host: &str,
    path: &str,
    limit: usize,
    authorization: Option<&str>,
    range: Option<(u64, u64, u64)>,
    cancel: &dyn Fn() -> bool,
    output: &mut dyn std::io::Write,
) -> Result<(Option<String>, Option<String>)> {
    let started = Instant::now();
    let mut trace = TransferTrace {
        enabled: std::env::var_os("FUZE_UPDATE_VERIFY_TRACE").is_some(),
        started,
        headers_ms: None,
        api: host == "api.github.com",
        ranged: range.is_some(),
        bytes: 0,
    };
    let budget = request_budget(limit, range.is_some());
    let check = || {
        let cancelled = cancel();
        if cancelled || started.elapsed() > budget {
            if std::env::var_os("FUZE_UPDATE_VERIFY_TRACE").is_some() {
                eprintln!(
                    "update-budget scope={} ms={}",
                    if cancelled { "caller" } else { "request" },
                    started.elapsed().as_millis()
                );
            }
            Err("update-cancelled-or-timeout")
        } else {
            Ok(())
        }
    };
    check()?;
    unsafe {
        let connection = pooled_connection(host)?;
        let request = handle(WinHttpOpenRequest(
            connection.0,
            wide("GET").as_ptr(),
            wide(path).as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        for (name, value) in [
            (
                WINHTTP_OPTION_REDIRECT_POLICY,
                WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
            ),
            (
                WINHTTP_OPTION_DISABLE_FEATURE,
                WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION,
            ),
        ] {
            if WinHttpSetOption(request.0, name, (&value as *const u32).cast(), 4) == 0 {
                return Err("update-network");
            }
        }
        // Enable transparent gzip/deflate decompression on full-body requests (JSON/manifests)
        // to cut wire transfer 5-8x, while keeping byte-range binary transfers raw and exact.
        if range.is_none() {
            let decompression: u32 =
                WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE;
            let _ = WinHttpSetOption(
                request.0,
                WINHTTP_OPTION_DECOMPRESSION,
                (&decompression as *const u32).cast(),
                4,
            );
        }
        let mut headers = if path.contains("/releases/tags/") || path.ends_with("/releases/latest")
        {
            String::from("Accept: application/vnd.github+json\r\n")
        } else {
            String::from("Accept: application/octet-stream\r\n")
        };
        if let Some(token) = authorization {
            if host != "api.github.com"
                || token.is_empty()
                || token.len() > 512
                || !token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err("update-auth-policy");
            }
            headers.push_str("Authorization: Bearer ");
            headers.push_str(token);
            headers.push_str("\r\n");
        }
        if let Some((from, to, _)) = range {
            headers.push_str(&format!("Range: bytes={from}-{to}\r\n"));
        }
        let mut utf16: Vec<u16> = headers.encode_utf16().collect();
        let sent = WinHttpSendRequest(
            request.0,
            utf16.as_ptr(),
            utf16.len() as u32,
            null(),
            0,
            0,
            0,
        );
        for c in &mut utf16 {
            std::ptr::write_volatile(c, 0);
        }
        for c in headers.as_bytes_mut() {
            std::ptr::write_volatile(c, 0);
        }
        if sent == 0 {
            return Err(network_error("send"));
        }
        if WinHttpReceiveResponse(request.0, null_mut()) == 0 {
            return Err(network_error("receive"));
        }
        trace.headers_ms = Some(started.elapsed().as_millis());
        let mut code = 0u32;
        let mut len = 4u32;
        if WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut code as *mut u32).cast(),
            &mut len,
            null_mut(),
        ) == 0
        {
            return Err("update-response");
        }
        if std::env::var_os("FUZE_UPDATE_VERIFY_TRACE").is_some() {
            eprintln!(
                "update-check role={} status={} ranged={}",
                if host == "api.github.com" {
                    "api"
                } else {
                    "cdn"
                },
                code,
                range.is_some()
            );
        }
        if [301, 302, 303, 307, 308].contains(&code) {
            let mut value = [0u16; 8192];
            let mut length = (value.len() * 2) as u32;
            if WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_LOCATION,
                null(),
                value.as_mut_ptr().cast(),
                &mut length,
                null_mut(),
            ) == 0
                || length as usize > value.len() * 2
            {
                return Err("update-redirect");
            }
            return Ok((
                Some(
                    String::from_utf16(&value[..length as usize / 2])
                        .map_err(|_| "update-redirect")?
                        .trim_end_matches('\0')
                        .to_owned(),
                ),
                None,
            ));
        }
        let mut remaining = [0u16; 16];
        let mut remaining_len = (remaining.len() * 2) as u32;
        let exhausted = code == 403
            && WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_CUSTOM,
                wide("X-RateLimit-Remaining").as_ptr(),
                remaining.as_mut_ptr().cast(),
                &mut remaining_len,
                null_mut(),
            ) != 0
            && remaining_len == 2
            && remaining[0] == b'0' as u16;
        if let Some(error) = status_error(code, exhausted) {
            return Err(error);
        }
        if code != if range.is_some() { 206 } else { 200 } {
            return Err("update-http-status");
        }
        if let Some((from, to, total)) = range {
            let mut value = [0u16; 128];
            let mut length = 256;
            if WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_CONTENT_RANGE,
                null(),
                value.as_mut_ptr().cast(),
                &mut length,
                null_mut(),
            ) == 0
            {
                return Err("update-range");
            }
            let actual = String::from_utf16_lossy(&value[..(length as usize / 2).min(value.len())])
                .trim_end_matches('\0')
                .to_owned();
            if actual != format!("bytes {from}-{to}/{total}") {
                return Err("update-range");
            }
        }
        let mut content_encoding = None;
        if range.is_none() {
            let mut enc = [0u16; 64];
            let mut enc_len = (enc.len() * 2) as u32;
            if WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_CONTENT_ENCODING,
                null(),
                enc.as_mut_ptr().cast(),
                &mut enc_len,
                null_mut(),
            ) != 0
                && (enc_len as usize) <= enc.len() * 2
            {
                let value = String::from_utf16_lossy(&enc[..enc_len as usize / 2])
                    .trim_end_matches('\0')
                    .trim()
                    .to_ascii_lowercase();
                if !value.is_empty() {
                    content_encoding = Some(value);
                }
            }
        }
        // Whole-response downloads use a fixed buffer directly. QueryDataAvailable
        // adds a call/internal copy and normally limits each read to at most 8 KiB.
        // Keep both wall budgets and WinHTTP receive timeouts; zero ReadData means EOF.
        read_body(
            limit,
            range.is_some(),
            output,
            &check,
            &mut |buffer| {
                let mut read = 0;
                if WinHttpReadData(
                    request.0,
                    buffer.as_mut_ptr().cast(),
                    buffer.len() as u32,
                    &mut read,
                ) == 0
                {
                    Err(network_error("read"))
                } else {
                    Ok(read as usize)
                }
            },
            &mut |bytes| trace.bytes = bytes,
        )?;
        Ok((None, content_encoding))
    }
}

fn read_body(
    limit: usize,
    exact: bool,
    output: &mut dyn std::io::Write,
    check: &dyn Fn() -> Result<()>,
    read: &mut dyn FnMut(&mut [u8]) -> Result<usize>,
    accepted: &mut dyn FnMut(usize),
) -> Result<()> {
    let mut bytes = 0usize;
    let mut buffer = vec![0u8; 262_144];
    loop {
        check()?;
        // At the limit, one extra byte distinguishes EOF from an oversized response.
        let capacity = (limit - bytes).saturating_add(1).min(buffer.len());
        let count = read(&mut buffer[..capacity])?;
        check()?;
        if count > capacity || count > limit - bytes {
            return Err("update-size");
        }
        if count == 0 {
            break;
        }
        output
            .write_all(&buffer[..count])
            .map_err(|_| "update-write")?;
        bytes += count;
        accepted(bytes);
    }
    if exact && bytes != limit {
        return Err("update-range");
    }
    Ok(())
}

fn request_budget(limit: usize, ranged: bool) -> Duration {
    // A 1 MiB archive range is still a package transfer, not a metadata request.
    // Its caller shares a 600 s budget across metadata/delta/full. WinHTTP's existing
    // connect/send/receive timeouts remain active even while this wall budget is larger.
    Duration::from_secs(if ranged || limit > 8 * 1024 * 1024 {
        600
    } else {
        45
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn system_proxy_routing_is_confined_to_allowlisted_public_hosts() {
        for host in [
            "api.github.com",
            "release-assets.githubusercontent.com",
            "objects.githubusercontent.com",
            "data.aramkit.cn",
            "arammayhem.com",
            "ddragon.leagueoflegends.com",
        ] {
            assert_eq!(access_type(host), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY);
        }
        for host in [
            "localhost",
            "127.0.0.1",
            "api.github.com.other",
            "other.example",
        ] {
            assert_eq!(access_type(host), WINHTTP_ACCESS_TYPE_NO_PROXY);
        }
    }
    #[test]
    fn retry_transient_retries_network_faults_only_and_honors_cancel() {
        let calls = std::cell::Cell::new(0);
        let ok = retry_transient(&|| false, 2, || {
            let n = calls.get() + 1;
            calls.set(n);
            if n < 2 {
                Err("update-network")
            } else {
                Ok(42)
            }
        });
        assert_eq!(ok, Ok(42));
        assert_eq!(calls.get(), 2);

        calls.set(0);
        let denied = retry_transient(&|| false, 2, || {
            calls.set(calls.get() + 1);
            Err::<(), _>("update-not-found")
        });
        assert_eq!(denied, Err("update-not-found"));
        assert_eq!(calls.get(), 1);

        calls.set(0);
        let cancelled = retry_transient(&|| true, 2, || {
            calls.set(calls.get() + 1);
            Ok(())
        });
        assert_eq!(cancelled, Err("update-cancelled-or-timeout"));
        assert_eq!(calls.get(), 0);
    }
    #[test]
    fn fixed_buffer_preserves_short_read_eof_size_and_cancellation_boundaries() {
        use std::io::{Cursor, Read};
        let bytes = vec![3u8; 131089];
        let mut source = Cursor::new(&bytes);
        let mut output = Vec::new();
        read_body(
            bytes.len(),
            true,
            &mut output,
            &|| Ok(()),
            &mut |buf| {
                // Short reads are valid; only zero is EOF.
                let length = buf.len().min(12345);
                source
                    .read(&mut buf[..length])
                    .map_err(|_| "update-network")
            },
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(output, bytes);
        let mut short = Cursor::new(b"abc");
        assert_eq!(
            read_body(
                4,
                true,
                &mut Vec::new(),
                &|| Ok(()),
                &mut |buf| Ok(short.read(buf).unwrap()),
                &mut |_| {}
            ),
            Err("update-range")
        );
        let mut long = Cursor::new(b"abcde");
        assert_eq!(
            read_body(
                4,
                false,
                &mut Vec::new(),
                &|| Ok(()),
                &mut |buf| Ok(long.read(buf).unwrap()),
                &mut |_| {}
            ),
            Err("update-size")
        );
        assert_eq!(
            read_body(
                4,
                true,
                &mut Vec::new(),
                &|| Err("update-cancelled"),
                &mut |_| panic!("cancelled before read"),
                &mut |_| {}
            ),
            Err("update-cancelled")
        );
        let cancelled = std::cell::Cell::new(false);
        let mut output = Vec::new();
        assert_eq!(
            read_body(
                4,
                true,
                &mut output,
                &|| if cancelled.get() {
                    Err("update-cancelled")
                } else {
                    Ok(())
                },
                &mut |buf| {
                    buf[0] = 1;
                    cancelled.set(true);
                    Ok(1)
                },
                &mut |_| {}
            ),
            Err("update-cancelled")
        );
        assert!(output.is_empty());
    }
    #[test]
    fn archive_ranges_keep_package_budget_without_relaxing_metadata() {
        assert_eq!(request_budget(1024 * 1024, true), Duration::from_secs(600));
        assert_eq!(request_budget(1024 * 1024, false), Duration::from_secs(45));
        assert_eq!(
            request_budget(48 * 1024 * 1024, false),
            Duration::from_secs(600)
        );
    }
    #[test]
    fn decodes_bounded_zstd_and_brotli_frames_and_passes_plain_json_through() {
        // Plain JSON passes through untouched.
        assert_eq!(
            decode_content_encoding(b"{\"ok\":true}".to_vec(), None, 64).unwrap(),
            b"{\"ok\":true}"
        );
        // Valid RFC 8878 single-block raw zstd frame encoding `{"ok":true}` (11 bytes).
        let mut zstd_frame = vec![0x28, 0xB5, 0x2F, 0xFD, 0x20, 0x0B, 0x59, 0x00, 0x00];
        zstd_frame.extend_from_slice(b"{\"ok\":true}");
        assert_eq!(
            decode_content_encoding(zstd_frame.clone(), Some("zstd"), 64).unwrap(),
            b"{\"ok\":true}"
        );
        assert_eq!(
            decode_content_encoding(zstd_frame.clone(), None, 64).unwrap(),
            b"{\"ok\":true}"
        );
        assert_eq!(
            decode_content_encoding(zstd_frame, Some("zstd"), 10),
            Err("update-size")
        );
        // Valid RFC 7932 uncompressed Brotli frame encoding `{"ok":true}` (11 bytes).
        let mut br_frame = vec![0xA0, 0x00, 0x10];
        br_frame.extend_from_slice(b"{\"ok\":true}");
        br_frame.push(0x03);
        assert_eq!(
            decode_content_encoding(br_frame.clone(), Some("br"), 64).unwrap(),
            b"{\"ok\":true}"
        );
        assert_eq!(
            decode_content_encoding(br_frame, Some("br"), 10),
            Err("update-size")
        );
        // Corrupt zstd / br streams and unsupported encodings fail cleanly as data-update-json.
        assert_eq!(
            decode_content_encoding(vec![0x28, 0xB5, 0x2F, 0xFD, 0xFF, 0xFF], Some("zstd"), 64),
            Err("data-update-json")
        );
        assert_eq!(
            decode_content_encoding(vec![0xFF, 0xFF, 0xFF], Some("br"), 64),
            Err("data-update-json")
        );
        assert_eq!(
            decode_content_encoding(b"{}".to_vec(), Some("lz4"), 64),
            Err("data-update-json")
        );
    }
}
