//! Demand-driven usage: official clients handle their login state.
use std::{
    ffi::c_void,
    fs,
    io,
    path::PathBuf,
    ptr::{null, null_mut},
    rc::Rc,
    sync::{atomic::{AtomicU64, AtomicUsize, Ordering}, mpsc, Arc},
    time::{Duration, Instant},
};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{LocalFree, HLOCAL, HWND, LPARAM, WPARAM},
        Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB},
        System::SystemInformation::GetLocalTime,
        UI::WindowsAndMessaging::{PostMessageW, WM_APP},
    },
};

use crate::config::{app_data_dir, write_atomic};

#[path = "quota_local.rs"]
mod local;

use local::read_local;
pub(crate) use local::native_path;

pub(crate) const WM_QUOTA_READY: u32 = WM_APP + 9;
const DEFAULT_COOLDOWN: Duration = Duration::from_secs(300);
const INI_ERROR: &str = "额度配置损坏";
const STORE_ERROR: &str = "无法保存额度配置";
const KEY_ERROR: &str = "请重新配置密钥";
const NETWORK: &str = "请求失败";
const TIMEOUT: &str = "请求超时";
const BAD_RESPONSE: &str = "响应格式不符";
const LIMITED: &str = "429 限流";
type Checked<T> = Result<T, &'static str>;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Window {
    pub(crate) label: String,
    pub(crate) remaining: f64,
    pub(crate) reset_at: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct QuotaRow {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) windows: Vec<Window>,
    pub(crate) balance: String,
    pub(crate) cached: bool,
    pub(crate) updated: String,
    pub(crate) error: Option<&'static str>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct QuotaSnapshot {
    pub(crate) epoch: u64,
    pub(crate) rows: Vec<QuotaRow>,
    pub(crate) loading: bool,
    pub(crate) error: Option<&'static str>,
}

pub(crate) const SOURCES: [&str; 4] = ["Codex", "Claude Code", "Antigravity", "DeepSeek"];
pub(crate) const CODEX: usize = 0;
pub(crate) const CLAUDE: usize = 1;
pub(crate) const AGY: usize = 2;
pub(crate) const DEEPSEEK: usize = 3;
const BINDING: [&str; 4] = ["Cattleya/4/codex.exe", "", "Cattleya/4/agy.exe",
    "Cattleya/4/GET https://api.deepseek.com/user/balance"];

// Versioned, atomic profile. Never import old routing rules, opt-ins or secrets.
// CLI paths are explicitly selected and bound independently from the API key.
#[derive(Default)]
pub(crate) struct Settings {
    pub(crate) enabled: [bool; 4],
    sealed: [Vec<u8>; 4],
}

impl Settings {
    pub(crate) fn has(&self, i: usize) -> bool { !self.sealed[i].is_empty() }

    pub(crate) fn bind(&mut self, i: usize, data: &[u8]) -> Checked<()> {
        if i == DEEPSEEK && (data.len() > 4096 || !data.iter().all(u8::is_ascii_graphic)) {
            return Err(KEY_ERROR);
        }
        self.sealed[i] = if data.is_empty() { Vec::new() }
            else { dpapi(data, BINDING[i], true)?.0.clone() };
        Ok(())
    }

    pub(crate) fn load() -> Checked<Self> {
        let file = profile_path()?;
        let data = match fs::read_to_string(file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            other => other.map_err(|_| INI_ERROR)?,
        };
        Self::decode(&data)
    }

    fn decode(data: &str) -> Checked<Self> {
        let mut settings = Self::default();
        let mut lines = data.lines();
        for (i, name) in SOURCES.iter().enumerate() {
            let rest = lines.next().and_then(|s| s.strip_prefix(name)).and_then(|s| s.strip_prefix('='))
                .ok_or(INI_ERROR)?;
            let (flag, hex) = rest.split_once(':').ok_or(INI_ERROR)?;
            settings.enabled[i] = flag.parse().map_err(|_| INI_ERROR)?;
            if !hex.is_ascii() || hex.len() > 32768 || hex.len() % 2 != 0 { return Err(INI_ERROR); }
            settings.sealed[i] = (0..hex.len()).step_by(2)
                .map(|j| u8::from_str_radix(&hex[j..j + 2], 16).map_err(|_| INI_ERROR))
                .collect::<Checked<_>>()?;
        }
        Ok(settings)
    }

    fn encode(&self) -> String {
        use std::fmt::Write;
        let mut text = String::new();
        for (i, name) in SOURCES.iter().enumerate() {
            let _ = write!(text, "{name}={}:", self.enabled[i]);
            for b in &self.sealed[i] { let _ = write!(text, "{b:02x}"); }
            text.push('\n');
        }
        text
    }

    pub(crate) fn save(&self) -> Checked<()> {
        write_atomic(&profile_path()?, &self.encode(), true).map_err(|_| STORE_ERROR)
    }

    fn rows(&self) -> Vec<QuotaRow> {
        SOURCES.iter().enumerate().filter(|(i, _)| self.enabled[*i])
            .map(|(i, name)| QuotaRow { id: i as u64, name: name.to_string(), ..Default::default() })
            .collect()
    }
}

fn profile_path() -> Checked<PathBuf> {
    Ok(app_data_dir().map_err(|_| INI_ERROR)?.join("quota-v4.dat"))
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

// A server's Retry-After outlives switching away and even dropping the module.
// Only the fixed DeepSeek HTTP provider owns this state, never the other rows.
static BACKOFF: AtomicU64 = AtomicU64::new(0);

type Reply = (u64, QuotaSnapshot);

// A cancelled synchronous WinHTTP call may still be unwinding. Allow one
// replacement without letting rapid disable/enable cycles spawn an army.
static WORKERS: AtomicUsize = AtomicUsize::new(0);
struct Permit;

impl Permit {
    fn acquire() -> Option<Self> {
        WORKERS.try_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < 2).then_some(n + 1))
            .ok().map(|_| Self)
    }
}

impl Drop for Permit {
    fn drop(&mut self) { WORKERS.fetch_sub(1, Ordering::AcqRel); }
}

// The worker owns only encrypted settings. DPAPI and request header plaintext
// are scoped to adding a single header, not the potentially slow response.
#[derive(Default)]
pub(crate) struct Quota {
    snapshot: Rc<QuotaSnapshot>,
    last: Option<Instant>,
    generation: Arc<AtomicU64>,
    inbox: Option<mpsc::Receiver<Reply>>,
}

impl Quota {
    // Never hold the UI RefCell across DirectWrite or a reentrant window message.
    pub(crate) fn snapshot(&self) -> Rc<QuotaSnapshot> { self.snapshot.clone() }
    pub(crate) fn epoch(&self) -> u64 { self.snapshot.epoch }

    pub(crate) fn prepare(&mut self) {
        let snapshot = Rc::make_mut(&mut self.snapshot);
        match Settings::load() {
            Ok(config) => snapshot.rows = config.rows(),
            Err(error) => snapshot.error = Some(error),
        }
    }

    fn should_refresh(&self, now: Instant) -> bool {
        !self.snapshot.loading && self.last.is_none_or(|at|
            now.saturating_duration_since(at) >= DEFAULT_COOLDOWN)
    }

    fn begin(&mut self, now: Instant) -> Option<(u64, mpsc::Sender<Reply>)> {
        if !self.should_refresh(now) { return None; }
        let id = self.generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        let (tx, rx) = mpsc::channel();
        let view = Rc::make_mut(&mut self.snapshot);
        view.epoch = id;
        view.loading = true;
        view.error = None;
        self.inbox = Some(rx);
        self.last = Some(now); // charge dispatch, not completion; leaving is not a bypass
        Some((id, tx))
    }

    pub(crate) fn refresh(&mut self, hwnd: HWND) -> bool {
        if self.snapshot.rows.is_empty() { return false; }
        let Some(permit) = Permit::acquire() else { return false };
        let Some((id, tx)) = self.begin(Instant::now()) else { return false };
        let generation = self.generation.clone();
        let target = hwnd.0 as isize;
        let cached = self.snapshot.rows.clone();
        let job = std::thread::Builder::new().name("quota".into()).spawn(move || {
            let _permit = permit;
            let current = || generation.load(Ordering::Acquire) == id;
            if !current() { return; }
            let mut snapshot = QuotaSnapshot::default();
            match Settings::load() {
                Ok(settings) => {
                    snapshot.rows = settings.rows();
                    for row in &mut snapshot.rows {
                        if !current() { return; }
                        let i = row.id as usize;
                        let result = if i == DEEPSEEK {
                            fetch(&settings.sealed[i], &current)
                        } else {
                            read_local(i, &settings.sealed[i], &current)
                        };
                        match result {
                            Ok(fresh) => {
                                row.windows = fresh.windows;
                                row.balance = fresh.balance;
                                row.cached = fresh.cached;
                                let t = unsafe { GetLocalTime() };
                                row.updated = format!("{:02}:{:02}", t.wHour, t.wMinute);
                            }
                            Err(err) => {
                                if err == LIMITED {
                                    if let Some(old) = cached.iter().find(|old| old.id == row.id) {
                                        *row = old.clone();
                                    }
                                }
                                row.error = Some(err);
                            }
                        }
                    }
                }
                Err(error) => snapshot.error = Some(error),
            }
            if current() && tx.send((id, snapshot)).is_ok() {
                unsafe { let _ = PostMessageW(HWND(target as _), WM_QUOTA_READY, WPARAM(0), LPARAM(0)); }
            }
        });
        if job.is_err() {
            self.inbox = None;
            self.last = None;
            let view = Rc::make_mut(&mut self.snapshot);
            view.loading = false;
            view.error = Some("无法启动刷新");
        }
        true
    }

    pub(crate) fn take_ready(&mut self) -> bool {
        let Some((id, mut snapshot)) = self.inbox.as_ref().and_then(|rx| rx.try_recv().ok())
        else { return false };
        if self.generation.load(Ordering::Acquire) != id { return false; }
        self.inbox = None;
        self.last.get_or_insert_with(Instant::now);
        snapshot.epoch = id;
        self.snapshot = Rc::new(snapshot);
        true
    }

    pub(crate) fn cancel_pending(&mut self) {
        if self.inbox.take().is_none() { return; }
        let view = Rc::make_mut(&mut self.snapshot);
        view.epoch = self.generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        view.loading = false;
    }

    pub(crate) fn invalidate_profile(&mut self) {
        // Saving configuration is neither consent for a new fetch nor a
        // way to reset cooldown. Only an actual disable releases everything.
        let timing = self.last;
        self.clear_and_shrink();
        self.last = timing;
        self.prepare();
        Rc::make_mut(&mut self.snapshot).epoch = self.generation.load(Ordering::Acquire);
    }

    pub(crate) fn clear_and_shrink(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.inbox = None;
        if let Some(view) = Rc::get_mut(&mut self.snapshot) {
            view.epoch = 0;
            view.rows.clear();
            view.rows.shrink_to_fit();
            view.loading = false;
            view.error = None;
        } else {
            self.snapshot = Rc::default();
        }
        self.last = None;
    }
}

pub(crate) struct Sensitive<T: Copy + Default>(pub(crate) Vec<T>);

fn wipe<T: Copy + Default>(data: &mut [T]) {
    for p in data { unsafe { std::ptr::write_volatile(p, T::default()); } }
}

impl<T: Copy + Default> Drop for Sensitive<T> {
    fn drop(&mut self) { wipe(&mut self.0); }
}

fn dpapi(bytes: &[u8], binding: &str, protect: bool) -> Checked<Sensitive<u8>> {
    let blob = |data: &[u8]| CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32, pbData: data.as_ptr().cast_mut(),
    };
    let (input, entropy) = (blob(bytes), blob(binding.as_bytes()));
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if protect {
            CryptProtectData(&input, PCWSTR::null(), Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, None, Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        }.map_err(|_| if protect { STORE_ERROR } else { KEY_ERROR })?;
        if out.pbData.is_null() { return Err(KEY_ERROR); }
        let raw = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let copy = Sensitive(raw.to_vec());
        wipe(raw);
        let _ = LocalFree(HLOCAL(out.pbData.cast()));
        Ok(copy)
    }
}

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

struct Http(Raw);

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

    fn authenticate(&self, sealed: &[u8]) -> Checked<()> {
        let prefix = "Authorization: Bearer ";
        let key = dpapi(sealed, BINDING[DEEPSEEK], false)?;
        if key.0.is_empty() || !key.0.iter().all(u8::is_ascii_graphic) { return Err(KEY_ERROR); }
        let mut value = Sensitive(Vec::with_capacity(prefix.len() + key.0.len() + 2));
        value.0.extend(prefix.encode_utf16());
        value.0.extend(key.0.iter().copied().map(u16::from));
        value.0.extend([13, 10]);
        // WINHTTP_ADDREQ_FLAG_ADD. WinHTTP takes a copy; drop and zero our two buffers now.
        unsafe { check(WinHttpAddRequestHeaders(self.0, value.0.as_ptr(), value.0.len() as u32, 0x20000000)) }
    }
}

fn backoff(seconds: Option<u64>) -> u64 {
    seconds.unwrap_or(900).max(DEFAULT_COOLDOWN.as_secs())
}

fn fetch(sealed: &[u8], current: &dyn Fn() -> bool) -> Checked<QuotaRow> {
    if sealed.is_empty() { return Err("请配置密钥"); }
    if unix_now() < BACKOFF.load(Ordering::Relaxed) { return Err(LIMITED); }
    let until = Instant::now() + Duration::from_secs(9);
    let active = || if current() && Instant::now() < until { Ok(()) } else { Err(TIMEOUT) };
    unsafe {
        active()?;
        let session = Http::open(WinHttpOpen(wide("Cattleya/0.4").as_ptr(), 1, null(), null(), 0))?;
        check(WinHttpSetTimeouts(session.0, 1500, 2000, 2000, 3500))?;
        let conn = Http::open(WinHttpConnect(session.0, wide("api.deepseek.com").as_ptr(), 443, 0))?;
        let req = Http::open(WinHttpOpenRequest(conn.0, wide("GET").as_ptr(), wide("/user/balance").as_ptr(),
            null(), null(), null(), 0x00800000))?;
        let mut disable = 7u32; // cookies, redirects, automatic authentication
        check(WinHttpSetOption(req.0, 63, (&mut disable as *mut u32).cast(), 4))?;
        req.authenticate(sealed)?;
        let headers = wide("Accept: application/json\r\nContent-Type: application/json\r\n");
        active()?;
        check(WinHttpSendRequest(req.0, headers.as_ptr(), (headers.len() - 1) as u32, null_mut(), 0, 0, 0))?;
        check(WinHttpReceiveResponse(req.0, null_mut()))?;
        let (mut status, mut len) = (0u32, 4u32);
        check(WinHttpQueryHeaders(req.0, 19 | 0x20000000, null(), (&mut status as *mut u32).cast(),
            &mut len, null_mut()))?;
        match status {
            200 => {}
            401 | 403 => return Err("认证失败"),
            408 | 504 => return Err(TIMEOUT),
            429 => {
                let mut secs = 0u32;
                let ok = WinHttpQueryHeaders(req.0, 36 | 0x20000000, null(), (&mut secs as *mut u32).cast(),
                    &mut len, null_mut());
                let wait = backoff((ok != 0).then_some(secs as u64));
                BACKOFF.fetch_max(unix_now().saturating_add(wait), Ordering::Relaxed);
                return Err(LIMITED);
            }
            _ => return Err(NETWORK),
        }

        // Bound even an erroneous reply and never put a raw server error in the UI/log.
        const LIMIT: usize = 256 * 1024;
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
        balance(std::str::from_utf8(&bytes.0).map_err(|_| BAD_RESPONSE)?)
    }
}

// Borrow scalar text from the bounded response. No API-specific substring
// searches: a path cannot match an error message or another array element.
enum Json<'a> {
    Object(Vec<(&'a str, Self)>),
    Array(Vec<Self>),
    Value(&'a str),
    Flag(bool),
    Null,
}

impl<'a> Json<'a> {
    fn parse(input: &'a str) -> Option<Self> {
        let mut input = input.trim_start_matches('\u{feff}');
        let mut budget = 8192;
        let root = Self::read(&mut input, 0, &mut budget)?;
        input.trim().is_empty().then_some(root)
    }

    fn read(s: &mut &'a str, depth: usize, budget: &mut usize) -> Option<Self> {
        if depth > 20 || *budget == 0 { return None; }
        *budget -= 1;
        *s = s.trim_start();
        match s.as_bytes().first()? {
            b'{' | b'[' => {
                let object = s.starts_with('{');
                let end = if object { '}' } else { ']' };
                *s = s[1..].trim_start();
                let (mut pairs, mut items) = (Vec::new(), Vec::new());
                if !s.starts_with(end) {
                    loop {
                        if object {
                            let name = quoted(s)?;
                            *s = s.trim_start().strip_prefix(':')?;
                            pairs.push((name, Self::read(s, depth + 1, budget)?));
                        } else {
                            items.push(Self::read(s, depth + 1, budget)?);
                        }
                        *s = s.trim_start();
                        if s.starts_with(end) { break; }
                        *s = s.strip_prefix(',')?.trim_start();
                    }
                }
                *s = &s[1..];
                Some(if object { Self::Object(pairs) } else { Self::Array(items) })
            }
            b'"' => quoted(s).map(Self::Value),
            _ => {
                let len = s.find(|c: char| c.is_ascii_whitespace() || ",]}".contains(c)).unwrap_or(s.len());
                let (word, rest) = s.split_at(len);
                *s = rest;
                match word {
                    "true" => Some(Self::Flag(true)),
                    "false" => Some(Self::Flag(false)),
                    "null" => Some(Self::Null),
                    _ => {
                        let abs = word.strip_prefix('-').unwrap_or(word);
                        if !abs.as_bytes().first()?.is_ascii_digit()
                            || (abs.starts_with('0') && abs.as_bytes().get(1).is_some_and(u8::is_ascii_digit))
                            || abs.ends_with('.') || abs.contains(".e") || abs.contains(".E")
                            || !word.parse::<f64>().is_ok_and(f64::is_finite)
                        { return None; }
                        Some(Self::Value(word))
                    }
                }
            }
        }
    }

    fn get(&self, path: &str) -> Option<&Self> {
        let mut cursor = self;
        for part in path.split('.') {
            if part.is_empty() { return None; }
            cursor = match cursor {
                Self::Array(items) => items.get(part.parse::<usize>().ok()?)?,
                Self::Object(fields) => {
                    let mut matches = fields.iter().filter(|(name, _)| *name == part);
                    let (_, first) = matches.next()?;
                    if matches.next().is_some() { return None; }
                    first
                }
                _ => return None,
            };
        }
        Some(cursor)
    }

    fn text(&self, path: &str) -> Option<&'a str> {
        if let Self::Value(value) = self.get(path)? { Some((*value).trim()) } else { None }
    }

    fn number(&self, path: &str) -> Option<f64> {
        self.text(path)?.parse::<f64>().ok().filter(|n| n.is_finite())
    }
}

fn quoted<'a>(input: &mut &'a str) -> Option<&'a str> {
    let s = input.strip_prefix('"')?;
    let mut bytes = s.bytes().enumerate();
    while let Some((index, byte)) = bytes.next() {
        match byte {
            b'"' => {
                *input = &s[index + 1..];
                return Some(&s[..index]);
            }
            b'\\' => match bytes.next()?.1 {
                b'u' => for _ in 0..4 { if !bytes.next()?.1.is_ascii_hexdigit() { return None; } },
                b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => {}
                _ => return None,
            },
            0..=31 => return None,
            _ => {}
        }
    }
    None
}

fn balance(body: &str) -> Checked<QuotaRow> {
    let json = Json::parse(body).ok_or(BAD_RESPONSE)?;
    let Some(Json::Array(infos)) = json.get("balance_infos") else { return Err(BAD_RESPONSE) };
    let mut amounts = Vec::new();
    for info in infos {
        let value = info.text("total_balance").filter(|v| v.len() <= 24 &&
            v.parse::<f64>().is_ok_and(f64::is_finite)).ok_or(BAD_RESPONSE)?;
        let unit = info.text("currency").filter(|s| matches!(*s, "CNY" | "USD")).ok_or(BAD_RESPONSE)?;
        amounts.push(format!("{value} {unit}"));
    }
    if amounts.is_empty() { return Err(BAD_RESPONSE); }
    Ok(QuotaRow { balance: amounts.join(" · "), ..Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_endpoint_and_disabled_sources_never_import_old_keys() -> Checked<()> {
        assert!(Settings::decode("[deepseek]\nenabled=true").is_err());
        let mut s = Settings::default();
        assert!(s.rows().is_empty());
        assert_eq!(fetch(&[], &|| true), Err("请配置密钥"));
        s.enabled[DEEPSEEK] = true;
        assert!(s.bind(DEEPSEEK, b"bad\r\nheader").is_err());
        s.bind(DEEPSEEK, b"fixture-only")?;
        let file = s.encode();
        assert!(!file.contains("fixture-only"));
        let copy = Settings::decode(&file)?;
        let encrypted = &copy.sealed[DEEPSEEK];
        assert_eq!(dpapi(encrypted, BINDING[DEEPSEEK], false)?.0.as_slice(), b"fixture-only");
        assert!(dpapi(encrypted, BINDING[CODEX], false).is_err());
        Ok(())
    }

    #[test]
    fn deepseek_does_not_guess_balances_or_retry_rate_limits() -> Checked<()> {
        let row = balance(r#"{"balance_infos":[{"currency":"CNY","total_balance":"12.3400"}]}"#)?;
        assert_eq!(row.balance, "12.3400 CNY");
        for invalid in [r#"{"data":{"balance":5}}"#, r#"{"balance_infos":[]}"#,
            r#"{"balance_infos":[{"currency":"USD","total_balance":"NaN"}]}"#] {
            assert!(balance(invalid).is_err());
        }
        assert_eq!((backoff(Some(3600)), backoff(None), backoff(Some(1))), (3600, 900, 300));
        Ok(())
    }

    #[test]
    fn generation_cooldown_invalidation_and_release_work_safely() {
        use crate::render::ActiveModule::{Music, Quota as Page};
        let now = Instant::now();
        let mut q = Quota::default();
        let Some((id, old)) = q.begin(now) else { panic!("missing first request") };
        assert!(q.begin(now).is_none());
        crate::CONFIG.with(|s| s.borrow_mut().enable_quota = true);
        crate::MODULE.set(Page);
        crate::QUOTA.set(Some(q));
        crate::select_module(Music);
        crate::select_module(Page);
        let Some(mut q) = crate::QUOTA.take() else { panic!("quota engine dropped") };
        assert!(!q.snapshot().loading && old.send((id, QuotaSnapshot::default())).is_err());
        q.invalidate_profile();
        assert!(q.begin(now + DEFAULT_COOLDOWN - Duration::from_millis(1)).is_none());
        let Some((current, tx)) = q.begin(now + DEFAULT_COOLDOWN) else { panic!("cooldown stuck") };
        assert!(tx.send((id, QuotaSnapshot::default())).is_ok() && !q.take_ready());
        let result = QuotaSnapshot { rows: vec![QuotaRow { id: 73, ..Default::default() }], ..Default::default() };
        assert!(tx.send((current, result)).is_ok() && q.take_ready());
        assert_eq!((q.snapshot().rows[0].id, q.epoch()), (73, current));
        q.clear_and_shrink();
        assert_eq!(q.snapshot().rows.capacity(), 0);
        let mut bytes = *b"temporary";
        wipe(&mut bytes);
        assert!(bytes.iter().all(|b| *b == 0));
    }

}
