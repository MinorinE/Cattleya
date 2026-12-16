//! Only DeepSeek follows Windows proxy settings. No redirects, cookies or automatic authentication.
use super::*;

type Raw = *mut c_void;
#[link(name = "winhttp")]
extern "system" {
    fn WinHttpOpen(agent: *const u16, access: u32, proxy: *const u16, bypass: *const u16, flags: u32) -> Raw;
    fn WinHttpSetTimeouts(h: Raw, resolve: i32, connect: i32, send: i32, receive: i32) -> i32;
    fn WinHttpConnect(session: Raw, host: *const u16, port: u16, reserved: u32) -> Raw;
    fn WinHttpOpenRequest(conn: Raw, method: *const u16, path: *const u16, version: *const u16,
        referer: *const u16, types: *const *const u16, flags: u32) -> Raw;
    fn WinHttpSetOption(h: Raw, option: u32, value: Raw, len: u32) -> i32;
    fn WinHttpAddRequestHeaders(req: Raw, headers: *const u16, len: u32, modifiers: u32) -> i32;
    fn WinHttpSendRequest(req: Raw, headers: *const u16, len: u32, data: Raw, n: u32, total: u32, context: usize) -> i32;
    fn WinHttpReceiveResponse(req: Raw, reserved: Raw) -> i32;
    fn WinHttpQueryHeaders(req: Raw, info: u32, header: *const u16, data: Raw, len: *mut u32, index: *mut u32) -> i32;
    fn WinHttpReadData(req: Raw, data: Raw, len: u32, read: *mut u32) -> i32;
    fn WinHttpCloseHandle(h: Raw) -> i32;
}

pub(super) struct Http(Raw);

impl Drop for Http {
    fn drop(&mut self) { unsafe { WinHttpCloseHandle(self.0); } }
}

fn winhttp_error(code: Option<i32>) -> &'static str {
    if code == Some(12002) { TIMEOUT } else { NETWORK }
}

fn check(ok: i32) -> Checked<()> {
    if ok == 0 { Err(winhttp_error(io::Error::last_os_error().raw_os_error())) } else { Ok(()) }
}

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }

impl Http {
    fn open(handle: Raw) -> Checked<Self> {
        if handle.is_null() { Err(NETWORK) } else { Ok(Self(handle)) }
    }

    pub(super) fn header(&self, prefix: &str, value: impl ExactSizeIterator<Item = u16>) -> Checked<()> {
        if value.len() == 0 { return Err(KEY_ERROR); }
        let mut line = Sensitive(Vec::with_capacity(prefix.len() + value.len() + 2));
        line.0.extend(prefix.encode_utf16());
        for ch in value {
            if !(33..=126).contains(&ch) { return Err(KEY_ERROR); }
            line.0.push(ch);
        }
        line.0.extend([13, 10]);
        unsafe { check(WinHttpAddRequestHeaders(self.0, line.0.as_ptr(), line.0.len() as u32, 0x20000000)) }
    }

    fn option(&self, id: u32, mut value: u32) -> Checked<()> {
        unsafe { check(WinHttpSetOption(self.0, id, (&mut value as *mut u32).cast(), 4)) }
    }

    fn retry_after(&self, now: u64) -> Option<u64> {
        use windows::Win32::Foundation::SYSTEMTIME;
        let mut secs = 0u32;
        let mut len = 4;
        unsafe {
            // WINHTTP_QUERY_RETRY_AFTER as delta-seconds or an HTTP date.
            if WinHttpQueryHeaders(self.0, 36 | 0x20000000, null(), (&mut secs as *mut u32).cast(),
                &mut len, null_mut()) != 0 { return Some(secs.into()); }
            let mut date = SYSTEMTIME::default();
            len = std::mem::size_of::<SYSTEMTIME>() as u32;
            if WinHttpQueryHeaders(self.0, 36 | 0x40000000, null(), (&mut date as *mut SYSTEMTIME).cast(),
                &mut len, null_mut()) == 0 { return None; }
            Some(local::unix_time(&date)?.saturating_sub(now))
        }
    }
}

fn response_status(i: usize, status: u32, now: u64, deadline: &AtomicU64,
    retry_after: impl FnOnce() -> Option<u64>) -> Checked<()> {
    match status {
        200 => Ok(()),
        401 if matches!(i, CODEX | CLAUDE) => Err("登录已过期"),
        401 | 403 => Err("认证失败"),
        408 | 504 => Err(TIMEOUT),
        429 => {
            let wait = retry_after().unwrap_or(900).max(AUTO_COOLDOWN.as_secs());
            deadline.fetch_max(now.saturating_add(wait), Ordering::Relaxed);
            Err(LIMITED)
        }
        _ => Err(NETWORK),
    }
}

const STATUS_BODY: &[u8] = br#"{"metadata":{"ideName":"antigravity","extensionName":"antigravity","locale":"en"}}"#;

enum Endpoint<'a> {
    Codex,
    Claude,
    Local { port: u16, tls: bool, csrf: Option<&'a [u16]> },
    DeepSeek(&'a [u8]),
}

pub(super) fn fetch(i: usize, sealed: &[u8], retry_at: u64, current: &dyn Fn() -> bool,
    start: &dyn Fn() -> Checked<()>) -> Checked<QuotaRow> {
    if unix_now() < retry_at { return Err(LIMITED); }
    let until = Instant::now() + Duration::from_secs(if i == DEEPSEEK { 15 } else { 9 });
    let active = || if current() && Instant::now() < until { Ok(()) } else { Err(TIMEOUT) };
    match i {
        CODEX => request(Endpoint::Codex, &active, start),
        CLAUDE => request(Endpoint::Claude, &active, start),
        DEEPSEEK if sealed.is_empty() => Err("请配置密钥"),
        DEEPSEEK => request(Endpoint::DeepSeek(sealed), &active, start),
        _ => {
            let mut result = Err(NETWORK);
            let running = probe::visit(|port, csrf| {
                result = request(Endpoint::Local { port, tls: true, csrf }, &active, start);
                if result == Err(NETWORK) {
                    result = request(Endpoint::Local { port, tls: false, csrf }, &active, start);
                }
                result.is_ok() || matches!(result, Err(LIMITED | NOT_DUE)) || active().is_err()
            });
            if running { result } else { Err("未运行") }
        }
    }
}

// WinHTTP access type and resolve/connect/send/receive timeouts in milliseconds.
fn transport(i: usize) -> (u32, [i32; 4]) {
    const NO_PROXY: u32 = 1;
    const AUTOMATIC_PROXY: u32 = 4;
    match i {
        DEEPSEEK => (AUTOMATIC_PROXY, [3000, 5000, 5000, 8000]),
        AGY => (NO_PROXY, [300, 500, 800, 1200]),
        _ => (NO_PROXY, [1500, 2000, 2000, 3500]),
    }
}

fn request(endpoint: Endpoint<'_>, active: &dyn Fn() -> Checked<()>,
    start: &dyn Fn() -> Checked<()>) -> Checked<QuotaRow> {
    let (i, host, port, tls, path) = match endpoint {
        Endpoint::Codex => (CODEX, "chatgpt.com", 443, true, "/backend-api/wham/usage"),
        Endpoint::Claude => (CLAUDE, "api.anthropic.com", 443, true, "/api/oauth/usage"),
        Endpoint::Local { port, tls, .. } => (AGY, "127.0.0.1", port, tls,
            "/exa.language_server_pb.LanguageServerService/GetUserStatus"),
        Endpoint::DeepSeek(_) => (DEEPSEEK, "api.deepseek.com", 443, true, "/user/balance"),
    };
    let (verb, body, headers) = match i {
        AGY => ("POST", STATUS_BODY, "Content-Type: application/json\r\nConnect-Protocol-Version: 1\r\n"),
        CLAUDE => ("GET", &[][..], "Accept: application/json\r\nanthropic-beta: oauth-2025-04-20\r\n"),
        CODEX => ("GET", &[][..], "Accept: application/json\r\n"),
        _ => ("GET", &[][..], "Accept: application/json\r\nContent-Type: application/json\r\n"),
    };
    active()?;
    unsafe {
        let (access, [resolve, connect, send, receive]) = transport(i);
        let session = Http::open(WinHttpOpen(wide("Cattleya/0.4").as_ptr(), access, null(), null(), 0))?;
        check(WinHttpSetTimeouts(session.0, resolve, connect, send, receive))?;
        let conn = Http::open(WinHttpConnect(session.0, wide(host).as_ptr(), port, 0))?;
        let req = Http::open(WinHttpOpenRequest(conn.0, wide(verb).as_ptr(), wide(path).as_ptr(),
            null(), null(), null(), if tls { 0x00800000 } else { 0 }))?;
        req.option(63, 7)?; // disable cookies, redirects and automatic authentication
        match endpoint {
            Endpoint::Codex | Endpoint::Claude => local::authenticate(i, &req)?,
            Endpoint::Local { csrf, .. } => {
                // Only the literal IPv4 loopback above can accept an unknown CA or mismatched name.
                if tls { req.option(31, 0x0100 | 0x1000)?; }
                if let Some(value) = csrf { req.header("X-Codeium-Csrf-Token: ", value.iter().copied())?; }
            }
            Endpoint::DeepSeek(sealed) => {
                let key = dpapi(sealed, BINDING, false)?;
                req.header("Authorization: Bearer ", key.0.iter().copied().map(u16::from))?;
            }
        }
        let headers = wide(headers);
        let n = body.len() as u32;
        let data = if n == 0 { null_mut() } else { body.as_ptr().cast_mut().cast() };
        active()?;
        start()?;
        check(WinHttpSendRequest(req.0, headers.as_ptr(), (headers.len() - 1) as u32, data, n, n, 0))?;
        check(WinHttpReceiveResponse(req.0, null_mut()))?;
        let (mut status, mut len) = (0u32, 4u32);
        check(WinHttpQueryHeaders(req.0, 19 | 0x20000000, null(), (&mut status as *mut u32).cast(),
            &mut len, null_mut()))?;
        let now = unix_now();
        response_status(i, status, now, &BACKOFF[i], || req.retry_after(now))?;
        const LIMIT: usize = 512 * 1024;
        let mut bytes = Sensitive(Vec::with_capacity(LIMIT));
        let mut buf = Sensitive(vec![0u8; 8192]);
        loop {
            active()?;
            let mut n = 0;
            check(WinHttpReadData(req.0, buf.0.as_mut_ptr().cast(), buf.0.len() as u32, &mut n))?;
            if n == 0 { break; }
            if bytes.0.len() + n as usize > LIMIT { return Err(BAD_RESPONSE); }
            bytes.0.extend_from_slice(&buf.0[..n as usize]);
        }
        let text = std::str::from_utf8(&bytes.0).map_err(|_| BAD_RESPONSE)?;
        match i {
            DEEPSEEK => balance(text),
            AGY => local::agy(text),
            _ => local::usage(i, text, now),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_deepseek_uses_system_proxy_and_longer_timeouts() {
        assert_eq!(transport(DEEPSEEK), (4, [3000, 5000, 5000, 8000]));
        assert_eq!(transport(AGY), (1, [300, 500, 800, 1200]));
        for i in [CODEX, CLAUDE] {
            assert_eq!(transport(i), (1, [1500, 2000, 2000, 3500]));
        }
    }

    #[test]
    fn manual_refresh_honors_server_backoff_before_fetch() {
        let deadline = AtomicU64::new(0);
        let now = unix_now();
        assert_eq!(response_status(DEEPSEEK, 429, now, &deadline, || Some(5)), Err(LIMITED));
        let retry_at = deadline.load(Ordering::Relaxed);
        assert_eq!(retry_at - now, 300);
        // Even a missing key is checked after backoff. No worker, network or shared test state.
        assert_eq!(fetch(DEEPSEEK, &[], retry_at, &|| true, &|| panic!("started a backed-off request")), Err(LIMITED));
    }

    #[test]
    fn claude_rate_limit_uses_server_delay_and_retains_only_its_own_data() {
        let deadline = AtomicU64::new(0);
        for (retry, until) in [(Some(1), 400), (None, 1000), (Some(3600), 3700), (Some(1), 3700)] {
            assert_eq!(response_status(CLAUDE, 429, 100, &deadline, || retry), Err(LIMITED));
            assert_eq!(deadline.load(Ordering::Relaxed), until);
        }
        let old = QuotaRow { id: CLAUDE as u64, updated: "08:43".into(), windows: vec![Window {
            label: "5h".into(), remaining: 32., reset_at: Some(600) }], ..Default::default() };
        let mut rows = [QuotaRow::default(), old.clone()];
        merge_row(&mut rows[1], Err(LIMITED));
        let [other, row] = rows;
        assert_eq!(other, QuotaRow::default());
        assert!(row.cached && row.error == Some("限流中"));
        assert_eq!((row.windows, row.updated), (old.windows, old.updated));
        for i in [CODEX, CLAUDE] {
            assert_eq!(response_status(i, 401, 100, &deadline, || None), Err("登录已过期"));
        }
    }
}
