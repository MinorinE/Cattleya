//! Personal Microsoft account OAuth2 authorization code + PKCE (S256) flow over system browser.
use super::{Account, Checked, Provider};
use crate::netease_cdp::Json;
use crate::quota::Sensitive;
use crate::winhttp::{
    wide, Handle, Raw, WinHttpConnect, WinHttpOpenRequest, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use std::io::{self, Read, Write};
use std::net::{Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::ptr::{null, null_mut};
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Security::Cryptography::{
    BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptGenRandom, BCryptHashData,
    BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALG_HANDLE,
    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const AUTHORIZE_BASE: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/authorize";
const TOKEN_HOST: &str = "login.microsoftonline.com";
const TOKEN_PORT: u16 = 443;
const TOKEN_PATH: &str = "/consumers/oauth2/v2.0/token";
const IMAP_SCOPE: &str = "https://outlook.office.com/IMAP.AccessAsUser.All";
const SCOPE: &str = "https://outlook.office.com/IMAP.AccessAsUser.All offline_access";
const SECURE_FLAG: u32 = 0x0080_0000;
const DISABLE_OPTION: u32 = 63;
const DISABLE_FEATURES: u32 = 1 | 2 | 4; // disable cookies, redirects and automatic authentication
const AUTH_TIMEOUT: Duration = Duration::from_secs(180);
const TOKEN_TIMEOUT: Duration = Duration::from_secs(20);
const POLL_INTERVAL: Duration = Duration::from_millis(20);
const MAX_CALLBACK_BYTES: usize = 8192;
const MAX_IDLE_REQUESTS: usize = 32;
const MAX_TOKEN_RESPONSE: usize = 64 * 1024;
const MAX_TOKEN_LEN: usize = 8192;

const NOT_OUTLOOK: &str = "仅 Outlook 个人账号支持浏览器授权";
const CANCELLED: &str = "已取消授权";
const TIMEOUT: &str = "授权超时";
const NETWORK: &str = "授权请求失败";
const BROWSER_ERROR: &str = "无法打开系统浏览器";
const LISTENER_ERROR: &str = "无法启动本机授权回调";
const CRYPTO_ERROR: &str = "无法生成安全授权参数";
const BAD_CALLBACK: &str = "授权回调格式无效";
const BAD_STATE: &str = "授权校验失败，请重试";
const BAD_RESPONSE: &str = "授权响应格式不符";
const BAD_REFRESH: &str = "刷新凭据无效，请重新授权";
const AUTH_DENIED: &str = "授权被拒绝";
const AUTH_EXPIRED: &str = "授权已失效，请重新授权";
const CLIENT_ERROR: &str = "客户端 ID 配置无效或未启用公共客户端";
const SCOPE_ERROR: &str = "未获得所需的 IMAP 权限";
const LIMITED: &str = "授权请求过于频繁";

const HTML_OK: &str = "<!doctype html><html><meta charset=\"utf-8\"><title>Cattleya</title><body><p>授权已完成，请返回 Cattleya。</p></body></html>";
const HTML_CANCEL: &str = "<!doctype html><html><meta charset=\"utf-8\"><title>Cattleya</title><body><p>授权已取消，可关闭此页面。</p></body></html>";
const HTML_ERROR: &str = "<!doctype html><html><meta charset=\"utf-8\"><title>Cattleya</title><body><p>授权未完成，请返回 Cattleya 重试。</p></body></html>";

pub(super) fn authorize(account: &Account, current: &dyn Fn() -> bool) -> Checked<Sensitive<u8>> {
    if !current() {
        return Err(CANCELLED);
    }
    account.validate()?;
    if account.provider != Provider::Outlook {
        return Err(NOT_OUTLOOK);
    }
    let verifier = random_base64url(32)?;
    let challenge = pkce_challenge(&verifier.0)?;
    let state = random_base64url(24)?;
    let listener = bind_loopback()?;
    let redirect_uri = format!("http://localhost:{}", listener.port);
    let url = build_authorize_url(account, &redirect_uri, &challenge, &state.0)?;
    open_browser(&url)?;
    let code = wait_callback(&listener, &state.0, current, AUTH_TIMEOUT)?;
    if !current() {
        return Err(CANCELLED);
    }
    let body = build_code_exchange_body(account, &code.0, &redirect_uri, &verifier.0)?;
    let (status, response) = post_token(&body.0, current)?;
    parse_authorize_response(status, &response.0)
}

pub(super) fn access(
    account: &Account,
    refresh: &[u8],
    current: &dyn Fn() -> bool,
) -> Checked<(Sensitive<u8>, Option<Sensitive<u8>>)> {
    if !current() {
        return Err(CANCELLED);
    }
    account.validate()?;
    if account.provider != Provider::Outlook {
        return Err(NOT_OUTLOOK);
    }
    if !valid_token_bytes(refresh) {
        return Err(BAD_REFRESH);
    }
    let body = build_refresh_body(account, refresh)?;
    let (status, response) = post_token(&body.0, current)?;
    parse_access_response(status, &response.0, refresh)
}

struct Loopback {
    port: u16,
    v4: TcpListener,
    v6: Option<TcpListener>,
}

fn bind_loopback() -> Checked<Loopback> {
    for _ in 0..8 {
        let v4 = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .map_err(|_| LISTENER_ERROR)?;
        let port = v4.local_addr().map_err(|_| LISTENER_ERROR)?.port();
        if port == 0 {
            continue;
        }
        v4.set_nonblocking(true).map_err(|_| LISTENER_ERROR)?;
        let v6 = match TcpListener::bind(SocketAddr::from((Ipv6Addr::LOCALHOST, port))) {
            Ok(sock) => {
                sock.set_nonblocking(true).map_err(|_| LISTENER_ERROR)?;
                Some(sock)
            }
            Err(err) if err.kind() == io::ErrorKind::AddrInUse => continue,
            Err(_) => None,
        };
        return Ok(Loopback { port, v4, v6 });
    }
    Err(LISTENER_ERROR)
}

fn accept_any(listener: &Loopback) -> Option<TcpStream> {
    if let Ok((stream, peer)) = listener.v4.accept() {
        if peer.ip().is_loopback() {
            return Some(stream);
        }
    }
    if let Some(v6) = &listener.v6 {
        if let Ok((stream, peer)) = v6.accept() {
            if peer.ip().is_loopback() {
                return Some(stream);
            }
        }
    }
    None
}

fn wait_callback(
    listener: &Loopback,
    expected_state: &[u8],
    current: &dyn Fn() -> bool,
    timeout: Duration,
) -> Checked<Sensitive<u8>> {
    let deadline = Instant::now() + timeout;
    let mut ignored = 0usize;
    loop {
        if !current() {
            return Err(CANCELLED);
        }
        if Instant::now() >= deadline {
            return Err(TIMEOUT);
        }
        let Some(mut stream) = accept_any(listener) else {
            thread::sleep(POLL_INTERVAL);
            continue;
        };
        let Some(head) = read_callback_head(&mut stream, deadline, current)? else {
            ignored += 1;
            if ignored > MAX_IDLE_REQUESTS {
                return Err(BAD_CALLBACK);
            }
            continue;
        };
        match parse_callback_head(&head.0, listener.port, expected_state) {
            CallbackOutcome::IgnoreFavicon => {
                write_static_response(&mut stream, "404 Not Found", "");
                ignored += 1;
                if ignored > MAX_IDLE_REQUESTS {
                    return Err(BAD_CALLBACK);
                }
            }
            CallbackOutcome::Code(code) => {
                write_static_response(&mut stream, "200 OK", HTML_OK);
                return Ok(code);
            }
            CallbackOutcome::Cancelled => {
                write_static_response(&mut stream, "200 OK", HTML_CANCEL);
                return Err(CANCELLED);
            }
            CallbackOutcome::Error(err) => {
                write_static_response(&mut stream, "400 Bad Request", HTML_ERROR);
                return Err(err);
            }
        }
    }
}

fn read_callback_head(
    stream: &mut TcpStream,
    deadline: Instant,
    current: &dyn Fn() -> bool,
) -> Checked<Option<Sensitive<u8>>> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let conn_deadline = (Instant::now() + Duration::from_secs(2)).min(deadline);
    let mut buf = Sensitive(Vec::with_capacity(1024));
    let mut chunk = Sensitive(vec![0u8; 1024]);
    loop {
        if !current() {
            return Err(CANCELLED);
        }
        if Instant::now() >= deadline {
            return Err(TIMEOUT);
        }
        if Instant::now() >= conn_deadline {
            return Ok(None);
        }
        match stream.read(&mut chunk.0) {
            Ok(0) => {
                if buf.0.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(buf));
            }
            Ok(n) => {
                if buf.0.len() + n > MAX_CALLBACK_BYTES {
                    return Ok(Some(buf));
                }
                buf.0.extend_from_slice(&chunk.0[..n]);
                if buf.0.windows(4).any(|w| w == b"\r\n\r\n") {
                    return Ok(Some(buf));
                }
            }
            Err(err) if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                continue;
            }
            Err(_) => {
                if buf.0.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(buf));
            }
        }
    }
}

fn write_static_response(stream: &mut TcpStream, status: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Cache-Control: no-store\r\n\
         Pragma: no-cache\r\n\
         Content-Security-Policy: default-src 'none'\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\n\
         Connection: close\r\n\
         Content-Length: {}\r\n\
         \r\n\
         {body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

enum CallbackOutcome {
    IgnoreFavicon,
    Code(Sensitive<u8>),
    Cancelled,
    Error(&'static str),
}

fn parse_callback_head(raw: &[u8], port: u16, expected_state: &[u8]) -> CallbackOutcome {
    if raw.len() > MAX_CALLBACK_BYTES {
        return CallbackOutcome::Error(BAD_CALLBACK);
    }
    let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return CallbackOutcome::Error(BAD_CALLBACK);
    };
    let head = &raw[..end];
    if !head.iter().all(|&b| matches!(b, b'\r' | b'\n' | b'\t' | 32..=126)) {
        return CallbackOutcome::Error(BAD_CALLBACK);
    }
    let Ok(text) = std::str::from_utf8(head) else {
        return CallbackOutcome::Error(BAD_CALLBACK);
    };
    let mut lines = text.split("\r\n");
    let Some(req_line) = lines.next() else {
        return CallbackOutcome::Error(BAD_CALLBACK);
    };
    let mut parts = req_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return CallbackOutcome::Error(BAD_CALLBACK);
    };
    if method != "GET" || !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return CallbackOutcome::Error(BAD_CALLBACK);
    }

    let mut host_value: Option<&str> = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            return CallbackOutcome::Error(BAD_CALLBACK);
        };
        if name.trim().eq_ignore_ascii_case("host") {
            if host_value.is_some() {
                return CallbackOutcome::Error(BAD_CALLBACK);
            }
            host_value = Some(value.trim());
        }
    }
    let Some(host) = host_value else {
        return CallbackOutcome::Error(BAD_CALLBACK);
    };
    let h_localhost = format!("localhost:{port}");
    let h_v4 = format!("127.0.0.1:{port}");
    let h_v6 = format!("[::1]:{port}");
    if !host.eq_ignore_ascii_case(&h_localhost)
        && !host.eq_ignore_ascii_case(&h_v4)
        && !host.eq_ignore_ascii_case(&h_v6)
    {
        return CallbackOutcome::Error(BAD_CALLBACK);
    }

    if target == "/favicon.ico" {
        return CallbackOutcome::IgnoreFavicon;
    }
    if target.contains('#') {
        return CallbackOutcome::Error(BAD_CALLBACK);
    }
    let Some((path, query)) = target.split_once('?') else {
        return CallbackOutcome::Error(BAD_CALLBACK);
    };
    if path != "/" || query.is_empty() {
        return CallbackOutcome::Error(BAD_CALLBACK);
    }

    let mut seen_keys: Vec<String> = Vec::new();
    let mut state: Option<Sensitive<u8>> = None;
    let mut code: Option<Sensitive<u8>> = None;
    let mut error: Option<Sensitive<u8>> = None;
    for pair in query.split('&') {
        if pair.is_empty() {
            return CallbackOutcome::Error(BAD_CALLBACK);
        }
        let Some((raw_key, raw_val)) = pair.split_once('=') else {
            return CallbackOutcome::Error(BAD_CALLBACK);
        };
        let Ok(key_bytes) = percent_decode(raw_key.as_bytes()) else {
            return CallbackOutcome::Error(BAD_CALLBACK);
        };
        let Ok(key_str) = std::str::from_utf8(&key_bytes.0) else {
            return CallbackOutcome::Error(BAD_CALLBACK);
        };
        let key = key_str.to_owned();
        if seen_keys.iter().any(|k| k == &key) {
            return CallbackOutcome::Error(BAD_CALLBACK);
        }
        seen_keys.push(key.clone());
        let Ok(val) = percent_decode(raw_val.as_bytes()) else {
            return CallbackOutcome::Error(BAD_CALLBACK);
        };
        match key.as_str() {
            "state" => state = Some(val),
            "code" => code = Some(val),
            "error" => error = Some(val),
            _ => {}
        }
    }

    let Some(state) = state else {
        return CallbackOutcome::Error(BAD_STATE);
    };
    if !constant_time_eq(&state.0, expected_state) {
        return CallbackOutcome::Error(BAD_STATE);
    }
    if let Some(err) = error {
        if code.is_some() {
            return CallbackOutcome::Error(BAD_CALLBACK);
        }
        return if err.0 == b"access_denied" {
            CallbackOutcome::Cancelled
        } else {
            CallbackOutcome::Error(AUTH_DENIED)
        };
    }
    let Some(code) = code else {
        return CallbackOutcome::Error(BAD_CALLBACK);
    };
    if !valid_token_bytes(&code.0) {
        return CallbackOutcome::Error(BAD_CALLBACK);
    }
    CallbackOutcome::Code(code)
}

fn build_authorize_url(
    account: &Account,
    redirect_uri: &str,
    code_challenge: &str,
    state: &[u8],
) -> Checked<String> {
    account.validate()?;
    if account.provider != Provider::Outlook {
        return Err(NOT_OUTLOOK);
    }
    if redirect_uri.strip_prefix("http://localhost:").and_then(parse_canonical_u16).is_none() {
        return Err(LISTENER_ERROR);
    }
    let mut url = Vec::with_capacity(512);
    url.extend_from_slice(AUTHORIZE_BASE.as_bytes());
    url.push(b'?');
    append_form_pair(&mut url, "client_id", account.client_id.as_bytes(), true);
    append_form_pair(&mut url, "response_type", b"code", false);
    append_form_pair(&mut url, "redirect_uri", redirect_uri.as_bytes(), false);
    append_form_pair(&mut url, "response_mode", b"query", false);
    append_form_pair(&mut url, "scope", SCOPE.as_bytes(), false);
    append_form_pair(&mut url, "state", state, false);
    append_form_pair(&mut url, "code_challenge", code_challenge.as_bytes(), false);
    append_form_pair(&mut url, "code_challenge_method", b"S256", false);
    append_form_pair(&mut url, "login_hint", account.address.as_bytes(), false);
    append_form_pair(&mut url, "prompt", b"select_account", false);
    String::from_utf8(url).map_err(|_| BROWSER_ERROR)
}

fn build_code_exchange_body(
    account: &Account,
    code: &[u8],
    redirect_uri: &str,
    verifier: &[u8],
) -> Checked<Sensitive<u8>> {
    account.validate()?;
    if account.provider != Provider::Outlook {
        return Err(NOT_OUTLOOK);
    }
    if !valid_token_bytes(code) || !valid_token_bytes(verifier) {
        return Err(BAD_CALLBACK);
    }
    let mut body = Sensitive(Vec::with_capacity(512));
    append_form_pair(&mut body.0, "client_id", account.client_id.as_bytes(), true);
    append_form_pair(&mut body.0, "grant_type", b"authorization_code", false);
    append_form_pair(&mut body.0, "code", code, false);
    append_form_pair(&mut body.0, "redirect_uri", redirect_uri.as_bytes(), false);
    append_form_pair(&mut body.0, "code_verifier", verifier, false);
    append_form_pair(&mut body.0, "scope", SCOPE.as_bytes(), false);
    Ok(body)
}

fn build_refresh_body(account: &Account, refresh: &[u8]) -> Checked<Sensitive<u8>> {
    account.validate()?;
    if account.provider != Provider::Outlook {
        return Err(NOT_OUTLOOK);
    }
    if !valid_token_bytes(refresh) {
        return Err(BAD_REFRESH);
    }
    let mut body = Sensitive(Vec::with_capacity(512));
    append_form_pair(&mut body.0, "client_id", account.client_id.as_bytes(), true);
    append_form_pair(&mut body.0, "grant_type", b"refresh_token", false);
    append_form_pair(&mut body.0, "refresh_token", refresh, false);
    append_form_pair(&mut body.0, "scope", SCOPE.as_bytes(), false);
    Ok(body)
}

fn append_form_pair(out: &mut Vec<u8>, key: &str, value: &[u8], first: bool) {
    if !first {
        out.push(b'&');
    }
    out.extend_from_slice(key.as_bytes());
    out.push(b'=');
    percent_encode_into(out, value);
}

fn open_browser(url: &str) -> Checked<()> {
    let blocked = |b: u8| matches!(b, b'\\' | b'"' | b'\'' | b'`' | b'<' | b'>' | b'#');
    if !url.starts_with(AUTHORIZE_BASE)
        || url.as_bytes().get(AUTHORIZE_BASE.len()) != Some(&b'?')
        || !url.bytes().all(|b| b.is_ascii_graphic() && !blocked(b))
    {
        return Err(BROWSER_ERROR);
    }
    let target = wide(url);
    let rc = unsafe {
        ShellExecuteW(
            HWND::default(),
            w!("open"),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
        .0 as isize
    };
    if rc > 32 {
        Ok(())
    } else {
        Err(BROWSER_ERROR)
    }
}

fn winhttp_error(code: Option<i32>) -> &'static str {
    if code == Some(12002) {
        TIMEOUT
    } else {
        NETWORK
    }
}

fn check_http(ok: i32) -> Checked<()> {
    if ok == 0 {
        Err(winhttp_error(io::Error::last_os_error().raw_os_error()))
    } else {
        Ok(())
    }
}

fn open_handle(raw: Raw) -> Checked<Handle> {
    Handle::new(raw).ok_or(NETWORK)
}

fn post_token(body: &[u8], current: &dyn Fn() -> bool) -> Checked<(u32, Sensitive<u8>)> {
    let deadline = Instant::now() + TOKEN_TIMEOUT;
    let active = || {
        if !current() {
            Err(CANCELLED)
        } else if Instant::now() >= deadline {
            Err(TIMEOUT)
        } else {
            Ok(())
        }
    };
    active()?;
    unsafe {
        let session = Handle::open_auto("Cattleya/0.4").ok_or(NETWORK)?;
        check_http(WinHttpSetTimeouts(session.0, 5000, 8000, 8000, 10000))?;
        let conn = open_handle(WinHttpConnect(session.0, wide(TOKEN_HOST).as_ptr(), TOKEN_PORT, 0))?;
        let req = open_handle(WinHttpOpenRequest(
            conn.0,
            wide("POST").as_ptr(),
            wide(TOKEN_PATH).as_ptr(),
            null(),
            null(),
            null(),
            SECURE_FLAG,
        ))?;
        let mut disable = DISABLE_FEATURES;
        check_http(WinHttpSetOption(
            req.0,
            DISABLE_OPTION,
            (&mut disable as *mut u32).cast(),
            4,
        ))?;
        let headers = wide(
            "Content-Type: application/x-www-form-urlencoded\r\nAccept: application/json\r\nCache-Control: no-store\r\n",
        );
        let len = u32::try_from(body.len()).map_err(|_| NETWORK)?;
        active()?;
        check_http(WinHttpSendRequest(
            req.0,
            headers.as_ptr(),
            (headers.len() - 1) as u32,
            body.as_ptr().cast_mut().cast(),
            len,
            len,
            0,
        ))?;
        active()?;
        check_http(WinHttpReceiveResponse(req.0, null_mut()))?;
        let status = req.status_code().ok_or(NETWORK)?;
        let mut out = Sensitive(Vec::with_capacity(4096));
        let mut chunk = Sensitive(vec![0u8; 8192]);
        loop {
            active()?;
            let mut read = 0u32;
            check_http(WinHttpReadData(
                req.0,
                chunk.0.as_mut_ptr().cast(),
                chunk.0.len() as u32,
                &mut read,
            ))?;
            if read == 0 {
                break;
            }
            if out.0.len() + read as usize > MAX_TOKEN_RESPONSE {
                return Err(BAD_RESPONSE);
            }
            out.0.extend_from_slice(&chunk.0[..read as usize]);
        }
        Ok((status, out))
    }
}

fn parse_authorize_response(status: u32, body: &[u8]) -> Checked<Sensitive<u8>> {
    let (_access, refresh) = parse_token_response(status, body, true, None)?;
    refresh.ok_or(BAD_RESPONSE)
}

fn parse_access_response(
    status: u32,
    body: &[u8],
    current_refresh: &[u8],
) -> Checked<(Sensitive<u8>, Option<Sensitive<u8>>)> {
    parse_token_response(status, body, false, Some(current_refresh))
}

fn parse_token_response(
    status: u32,
    body: &[u8],
    require_refresh: bool,
    current_refresh: Option<&[u8]>,
) -> Checked<(Sensitive<u8>, Option<Sensitive<u8>>)> {
    if body.len() > MAX_TOKEN_RESPONSE {
        return Err(BAD_RESPONSE);
    }
    match status {
        200 => {}
        300..=399 => return Err(BAD_RESPONSE),
        400 | 401 | 403 => return Err(classify_error_response(body)),
        408 | 504 => return Err(TIMEOUT),
        429 => return Err(LIMITED),
        _ => return Err(NETWORK),
    }
    let text = std::str::from_utf8(body).map_err(|_| BAD_RESPONSE)?;
    let root = Json::parse(text).ok_or(BAD_RESPONSE)?;
    let Json::Object(fields) = &root else {
        return Err(BAD_RESPONSE);
    };
    if fields.iter().any(|(key, _)| key.contains('\\')) {
        return Err(BAD_RESPONSE);
    }
    if root.field("error").is_some() {
        return Err(classify_error_response(body));
    }

    let token_type = unescape_json_str(root.field("token_type").and_then(Json::string).ok_or(BAD_RESPONSE)?)?;
    if !token_type.0.eq_ignore_ascii_case(b"Bearer") {
        return Err(BAD_RESPONSE);
    }

    let scope = unescape_json_str(root.field("scope").and_then(Json::string).ok_or(BAD_RESPONSE)?)?;
    let scope_text = std::str::from_utf8(&scope.0).map_err(|_| BAD_RESPONSE)?;
    if !scope_grants_imap(scope_text) {
        return Err(SCOPE_ERROR);
    }

    if let Some(exp) = root.field("expires_in") {
        let Json::Atom(raw) = exp else {
            return Err(BAD_RESPONSE);
        };
        if parse_canonical_u64(raw).filter(|&v| v > 0).is_none() {
            return Err(BAD_RESPONSE);
        }
    }

    let access_raw = root.field("access_token").and_then(Json::string).ok_or(BAD_RESPONSE)?;
    let access_token = unescape_json_str(access_raw)?;
    if !valid_token_bytes(&access_token.0) {
        return Err(BAD_RESPONSE);
    }

    let refresh_token = match root.field("refresh_token") {
        None => {
            if require_refresh {
                return Err(BAD_RESPONSE);
            }
            None
        }
        Some(Json::Atom("null")) => {
            if require_refresh {
                return Err(BAD_RESPONSE);
            }
            None
        }
        Some(Json::String(raw)) => {
            let token = unescape_json_str(raw)?;
            if !valid_token_bytes(&token.0) {
                return Err(BAD_RESPONSE);
            }
            if let Some(existing) = current_refresh {
                if constant_time_eq(&token.0, existing) {
                    None
                } else {
                    Some(token)
                }
            } else {
                Some(token)
            }
        }
        Some(_) => return Err(BAD_RESPONSE),
    };

    Ok((access_token, refresh_token))
}

fn classify_error_response(body: &[u8]) -> &'static str {
    let Ok(text) = std::str::from_utf8(body) else {
        return AUTH_DENIED;
    };
    let Some(root) = Json::parse(text) else {
        return AUTH_DENIED;
    };
    let Json::Object(fields) = &root else {
        return AUTH_DENIED;
    };
    if fields.iter().any(|(key, _)| key.contains('\\')) {
        return AUTH_DENIED;
    }
    let Some(raw) = root.field("error").and_then(Json::string) else {
        return AUTH_DENIED;
    };
    let Ok(code) = unescape_json_str(raw) else {
        return AUTH_DENIED;
    };
    match code.0.as_slice() {
        b"invalid_grant" => AUTH_EXPIRED,
        b"unauthorized_client" | b"invalid_client" => CLIENT_ERROR,
        b"invalid_scope" => SCOPE_ERROR,
        b"access_denied" => CANCELLED,
        b"temporarily_unavailable" => LIMITED,
        _ => AUTH_DENIED,
    }
}

fn scope_grants_imap(scope: &str) -> bool {
    scope.split_ascii_whitespace().any(|entry| {
        entry.eq_ignore_ascii_case(IMAP_SCOPE) || entry.eq_ignore_ascii_case("IMAP.AccessAsUser.All")
    })
}

fn unescape_json_str(raw: &str) -> Checked<Sensitive<u8>> {
    let mut out = Sensitive(Vec::with_capacity(raw.len()));
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x20 {
            return Err(BAD_RESPONSE);
        }
        if b != b'\\' {
            out.0.push(b);
            i += 1;
            continue;
        }
        i += 1;
        let esc = *bytes.get(i).ok_or(BAD_RESPONSE)?;
        i += 1;
        match esc {
            b'"' | b'\\' | b'/' => out.0.push(esc),
            b'b' => out.0.push(0x08),
            b'f' => out.0.push(0x0c),
            b'n' => out.0.push(b'\n'),
            b'r' => out.0.push(b'\r'),
            b't' => out.0.push(b'\t'),
            b'u' => {
                let code = parse_hex4(bytes.get(i..i + 4).ok_or(BAD_RESPONSE)?)?;
                i += 4;
                let ch = if (0xD800..=0xDBFF).contains(&code) {
                    if bytes.get(i..i + 2) != Some(b"\\u") {
                        return Err(BAD_RESPONSE);
                    }
                    i += 2;
                    let low = parse_hex4(bytes.get(i..i + 4).ok_or(BAD_RESPONSE)?)?;
                    i += 4;
                    if !(0xDC00..=0xDFFF).contains(&low) {
                        return Err(BAD_RESPONSE);
                    }
                    let cp = 0x10000 + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                    char::from_u32(cp).ok_or(BAD_RESPONSE)?
                } else if (0xDC00..=0xDFFF).contains(&code) {
                    return Err(BAD_RESPONSE);
                } else {
                    char::from_u32(u32::from(code)).ok_or(BAD_RESPONSE)?
                };
                let mut utf8 = [0u8; 4];
                out.0.extend_from_slice(ch.encode_utf8(&mut utf8).as_bytes());
            }
            _ => return Err(BAD_RESPONSE),
        }
    }
    Ok(out)
}

fn parse_hex4(bytes: &[u8]) -> Checked<u16> {
    if bytes.len() != 4 {
        return Err(BAD_RESPONSE);
    }
    let mut val = 0u16;
    for &b in bytes {
        let digit = hex_val(b).ok_or(BAD_RESPONSE)?;
        val = (val << 4) | u16::from(digit);
    }
    Ok(val)
}

fn valid_token_bytes(bytes: &[u8]) -> bool {
    !bytes.is_empty() && bytes.len() <= MAX_TOKEN_LEN && bytes.iter().all(u8::is_ascii_graphic)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn percent_encode_into(out: &mut Vec<u8>, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b);
        } else {
            out.push(b'%');
            out.push(HEX[(b >> 4) as usize]);
            out.push(HEX[(b & 0x0f) as usize]);
        }
    }
}

fn percent_decode(bytes: &[u8]) -> Checked<Sensitive<u8>> {
    let mut out = Sensitive(Vec::with_capacity(bytes.len()));
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hi = *bytes.get(i + 1).ok_or(BAD_CALLBACK)?;
                let lo = *bytes.get(i + 2).ok_or(BAD_CALLBACK)?;
                let val = (hex_val(hi).ok_or(BAD_CALLBACK)? << 4) | hex_val(lo).ok_or(BAD_CALLBACK)?;
                out.0.push(val);
                i += 3;
            }
            b'+' => {
                out.0.push(b' ');
                i += 1;
            }
            b => {
                out.0.push(b);
                i += 1;
            }
        }
    }
    Ok(out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_canonical_u16(s: &str) -> Option<u16> {
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u16>().ok()
}

fn parse_canonical_u64(s: &str) -> Option<u64> {
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok()
}

fn base64url_no_pad(bytes: &[u8]) -> Sensitive<u8> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = Sensitive(Vec::with_capacity(bytes.len().div_ceil(3) * 4));
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.0.push(TABLE[((n >> 18) & 0x3f) as usize]);
        out.0.push(TABLE[((n >> 12) & 0x3f) as usize]);
        if chunk.len() > 1 {
            out.0.push(TABLE[((n >> 6) & 0x3f) as usize]);
        }
        if chunk.len() > 2 {
            out.0.push(TABLE[(n & 0x3f) as usize]);
        }
    }
    out
}

fn random_base64url(len: usize) -> Checked<Sensitive<u8>> {
    let mut raw = Sensitive(vec![0u8; len]);
    unsafe {
        BCryptGenRandom(BCRYPT_ALG_HANDLE::default(), &mut raw.0, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
            .ok()
            .map_err(|_| CRYPTO_ERROR)?;
    }
    Ok(base64url_no_pad(&raw.0))
}

fn pkce_challenge(verifier: &[u8]) -> Checked<String> {
    let digest = Sha256::digest(verifier)?;
    let mut encoded = base64url_no_pad(&digest);
    String::from_utf8(std::mem::take(&mut encoded.0)).map_err(|_| CRYPTO_ERROR)
}

struct Sha256(BCRYPT_HASH_HANDLE);

impl Sha256 {
    fn digest(bytes: &[u8]) -> Checked<[u8; 32]> {
        let mut handle = BCRYPT_HASH_HANDLE::default();
        unsafe {
            BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut handle, None, None, 0)
                .ok()
                .map_err(|_| CRYPTO_ERROR)?;
        }
        let hash = Self(handle);
        let mut out = [0u8; 32];
        unsafe {
            BCryptHashData(hash.0, bytes, 0)
                .ok()
                .map_err(|_| CRYPTO_ERROR)?;
            BCryptFinishHash(hash.0, &mut out, 0)
                .ok()
                .map_err(|_| CRYPTO_ERROR)?;
        }
        Ok(out)
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) {
        unsafe { let _ = BCryptDestroyHash(self.0); }
    }
}

#[cfg(test)]
mod tests;
