//! Demand-driven usage: official clients handle their login state.
use std::{
    cell::Cell,
    ffi::c_void,
    fs,
    io,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    rc::Rc,
    sync::{atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering}, mpsc, Arc, Mutex},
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

use crate::config::{app_data_dir, lock_file, write_atomic};

#[path = "quota_local.rs"]
mod local;

#[path = "quota_probe.rs"]
mod probe;
#[path = "quota_http.rs"]
mod http;

pub(crate) use local::local_status;

pub(crate) const WM_QUOTA_READY: u32 = WM_APP + 9;
const AUTO_COOLDOWN: Duration = Duration::from_secs(300);
const MANUAL_COOLDOWN: Duration = Duration::from_secs(5);
const INI_ERROR: &str = "额度配置损坏";
const STORE_ERROR: &str = "无法保存额度配置";
const KEY_ERROR: &str = "请重新配置密钥";
const NETWORK: &str = "请求失败";
const TIMEOUT: &str = "请求超时";
const BAD_RESPONSE: &str = "响应格式不符";
const LIMITED: &str = "限流中";
const NOT_DUE: &str = "尚在冷却";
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
const BINDING: &str = "Cattleya/4/GET https://api.deepseek.com/user/balance";

#[derive(Default)]
pub(crate) struct Settings {
    pub(crate) enabled: [bool; 4],
    sealed: Vec<u8>,
    saved: Option<String>, // Exact encrypted profile as opened, not a second copy of the input.
}

impl Settings {
    pub(crate) fn has_key(&self) -> bool { !self.sealed.is_empty() }

    pub(crate) fn bind_key(&mut self, data: &[u8]) -> Checked<()> {
        if data.len() > 4096 || !data.iter().all(u8::is_ascii_graphic) { return Err(KEY_ERROR); }
        self.sealed = if data.is_empty() { Vec::new() }
            else { std::mem::take(&mut dpapi(data, BINDING, true)?.0) };
        Ok(())
    }

    pub(crate) fn load() -> Checked<Self> {
        let Some(data) = read_profile(&profile_path()?)? else { return Ok(Self::default()) };
        Self::decode(&data)
    }

    fn decode(data: &str) -> Checked<Self> {
        let mut settings = Self { saved: Some(data.to_owned()), ..Self::default() };
        let mut lines = data.lines();
        for (i, name) in SOURCES.iter().enumerate() {
            let rest = lines.next().and_then(|s| s.strip_prefix(name)).and_then(|s| s.strip_prefix('='))
                .ok_or(INI_ERROR)?;
            let (flag, hex) = rest.split_once(':').ok_or(INI_ERROR)?;
            settings.enabled[i] = flag.parse().map_err(|_| INI_ERROR)?;
            // Ignore obsolete path payloads without decrypting or re-saving them.
            if i != DEEPSEEK { continue; }
            if !hex.is_ascii() || hex.len() > 32768 || hex.len() % 2 != 0 { return Err(INI_ERROR); }
            settings.sealed = (0..hex.len()).step_by(2)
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
            if i == DEEPSEEK {
                for b in &self.sealed { let _ = write!(text, "{b:02x}"); }
            }
            text.push('\n');
        }
        text
    }

    pub(crate) fn save(&mut self) -> Checked<()> {
        self.save_at(&profile_path()?)
    }

    fn save_at(&mut self, path: &Path) -> Checked<()> {
        let _lock = lock_file(path).map_err(|_| STORE_ERROR)?;
        if read_profile(path)? != self.saved {
            return Err("额度配置已在别处更改，请重新打开额度页");
        }
        let text = self.encode();
        if self.saved.as_deref() != Some(text.as_str()) {
            write_atomic(path, &text, self.saved.is_some()).map_err(|_| STORE_ERROR)?;
            self.saved = Some(text);
        }
        Ok(())
    }

    fn rows(&self) -> Vec<QuotaRow> {
        SOURCES.iter().enumerate().filter(|(i, _)| self.enabled[*i])
            .map(|(i, name)| QuotaRow { id: i as u64, name: name.to_string(), ..Default::default() })
            .collect()
    }
}

fn read_profile(path: &Path) -> Checked<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(INI_ERROR),
    }
}

fn profile_path() -> Checked<PathBuf> {
    Ok(app_data_dir().map_err(|_| INI_ERROR)?.join("quota-v4.dat"))
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

// Server deadlines are independent and survive leaving the page or disabling the module.
static BACKOFF: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn merge_row(row: &mut QuotaRow, result: Checked<QuotaRow>) {
    match result {
        Ok(mut fresh) => {
            fresh.id = row.id;
            fresh.name = std::mem::take(&mut row.name);
            let t = unsafe { GetLocalTime() };
            fresh.updated = format!("{:02}:{:02}", t.wHour, t.wMinute);
            *row = fresh;
        }
        Err(err) => {
            if err == LIMITED && !row.updated.is_empty() {
                row.cached = true;
            } else {
                let name = std::mem::take(&mut row.name);
                *row = QuotaRow { id: row.id, name, ..Default::default() };
            }
            row.error = Some(err);
        }
    }
}

type Reply = (u64, Option<QuotaRow>); // None completes the batch.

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

fn ready_at(last: Option<Instant>, now: Instant, i: usize, manual: bool) -> bool {
    let cooldown = if manual && i == DEEPSEEK { MANUAL_COOLDOWN } else { AUTO_COOLDOWN };
    last.is_none_or(|at| now.saturating_duration_since(at) >= cooldown)
}

#[derive(Default)]
struct Requests(Mutex<[Option<Instant>; 4]>);

impl Requests {
    fn start(&self, now: Instant, i: usize, manual: bool, current: &dyn Fn() -> bool) -> Checked<()> {
        let mut last = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !current() || !ready_at(last[i], now, i, manual) { return Err(NOT_DUE); }
        // Another generation may have just received a 429.
        if unix_now() < BACKOFF[i].load(Ordering::Relaxed) { return Err(LIMITED); }
        last[i] = Some(now);
        Ok(())
    }
}

// The UI thread owns the clock; only workers actually sending a request set it.
// It survives replacing the quota engine and remains isolated between test threads.
thread_local! {
    static REQUESTS: Arc<Requests> = Arc::default();
}

#[derive(Default)]
pub(crate) struct Quota {
    snapshot: Rc<QuotaSnapshot>,
    sealed: Vec<u8>,
    // The card epoch can change while unaffected rows of a batch stay valid.
    generation: u64,
    pending: Arc<[AtomicBool; 4]>,
    inbox: Option<mpsc::Receiver<Reply>>,
}

impl Quota {
    // Never hold the UI RefCell across DirectWrite or a reentrant window message.
    pub(crate) fn snapshot(&self) -> Rc<QuotaSnapshot> { self.snapshot.clone() }
    pub(crate) fn epoch(&self) -> u64 { self.snapshot.epoch }

    pub(crate) fn invalidate_profile(&mut self) -> bool {
        self.apply_profile(Settings::load())
    }

    fn apply_profile(&mut self, profile: Checked<Settings>) -> bool {
        let mut view = QuotaSnapshot { epoch: self.epoch(), ..Default::default() };
        let mut keep = [false; 4];
        let mut sealed = Vec::new();
        match profile {
            Ok(settings) => {
                view.rows = settings.rows();
                sealed = settings.sealed;
                for row in &mut view.rows {
                    if row.id == DEEPSEEK as u64 && self.sealed != sealed { continue; }
                    if let Some(old) = self.snapshot.rows.iter().find(|old| old.id == row.id) {
                        keep[row.id as usize] = true;
                        *row = old.clone();
                    }
                }
            }
            Err(error) => view.error = Some(error),
        }
        if self.inbox.is_some() {
            // Never re-arm a cancelled request, even if a source is enabled again.
            for (pending, valid) in self.pending.iter().zip(keep) {
                if valid { view.loading |= pending.load(Ordering::Acquire); }
                else { pending.store(false, Ordering::Release); }
            }
            if !view.loading { self.inbox = None; }
        }
        if self.epoch() != 0 && self.sealed == sealed && *self.snapshot == view { return false; }
        self.sealed = sealed;
        view.epoch = view.epoch.wrapping_add(1);
        self.snapshot = Rc::new(view);
        true
    }

    fn due(&self, now: Instant, manual: bool) -> [bool; 4] {
        let last = REQUESTS.with(|r| *r.0.lock().unwrap_or_else(|e| e.into_inner()));
        let mut due = [false; 4];
        for row in &self.snapshot.rows {
            let i = row.id as usize;
            due[i] = ready_at(last[i], now, i, manual);
        }
        due
    }

    fn begin(&mut self, now: Instant, manual: bool) -> Option<(u64, mpsc::Sender<Reply>, [bool; 4])> {
        if self.snapshot.loading { return None; }
        let due = self.due(now, manual);
        if !due.contains(&true) { return None; }
        let id = self.epoch().wrapping_add(1);
        self.generation = id;
        self.pending = Arc::new(due.map(AtomicBool::new));
        let (tx, rx) = mpsc::channel();
        let view = Rc::make_mut(&mut self.snapshot);
        view.epoch = id;
        view.loading = true;
        view.error = None;
        self.inbox = Some(rx);
        Some((id, tx, due))
    }

    pub(crate) fn refresh(&mut self, hwnd: HWND, manual: bool) -> bool {
        let changed = self.invalidate_profile();
        let Some(permit) = Permit::acquire() else { return changed };
        let Some((id, tx, _)) = self.begin(Instant::now(), manual) else { return changed };
        let pending = self.pending.clone();
        let target = hwnd.0 as isize;
        let rows = self.snapshot.rows.clone();
        let requests = REQUESTS.with(Arc::clone);
        let sealed = self.sealed.clone();
        let job = std::thread::Builder::new().name("quota".into()).spawn(move || {
            let _permit = permit;
            let publish = |row| {
                if tx.send((id, row)).is_ok() {
                    unsafe { let _ = PostMessageW(HWND(target as _), WM_QUOTA_READY, WPARAM(0), LPARAM(0)); }
                }
            };
            for mut row in rows {
                let i = row.id as usize;
                let current = || pending[i].load(Ordering::Acquire);
                if !current() { continue; }
                let started = Cell::new(false);
                let start = || {
                    if !current() { return Err(NOT_DUE); }
                    if !started.get() {
                        requests.start(Instant::now(), i, manual, &current)?;
                        started.set(true);
                    }
                    Ok(())
                };
                let retry_at = BACKOFF[i].load(Ordering::Relaxed);
                let result = http::fetch(i, &sealed, retry_at, &current, &start);
                if result != Err(NOT_DUE) {
                    merge_row(&mut row, result);
                    publish(Some(row));
                }
            }
            publish(None);
        });
        if job.is_err() {
            self.inbox = None;
            let view = Rc::make_mut(&mut self.snapshot);
            view.loading = false;
            view.error = Some("无法启动刷新");
        }
        true
    }

    pub(crate) fn take_ready(&mut self) -> bool {
        let Some(inbox) = self.inbox.as_ref() else { return false };
        let generation = self.generation;
        let mut changed = false;
        let mut done = false;
        for (id, result) in inbox.try_iter() {
            if id != generation { continue; }
            let view = Rc::make_mut(&mut self.snapshot);
            if let Some(row) = result {
                // Configuration may change after the worker queued this row.
                if !self.pending[row.id as usize].swap(false, Ordering::AcqRel) { continue; }
                if let Some(slot) = view.rows.iter_mut().find(|slot| slot.id == row.id) {
                    *slot = row;
                    changed = true;
                }
            } else {
                view.loading = false;
                done = true;
                break;
            }
        }
        if done { self.inbox = None; }
        changed || done
    }

    pub(crate) fn clear_and_shrink(&mut self) {
        for pending in self.pending.iter() { pending.store(false, Ordering::Release); }
        self.inbox = None;
        self.sealed = Vec::new();
        self.snapshot = Rc::default();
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

// Borrow scalar text from the bounded response. No API-specific substring
// searches: a path cannot match an error message or another array element.
enum Json<'a> {
    Object(Vec<(&'a str, Self)>),
    Array(Vec<Self>),
    Value(&'a str),
    Number(&'a str),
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
                        Some(Self::Number(word))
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
        match self.get(path)? {
            Self::Value(value) | Self::Number(value) => Some((*value).trim()),
            _ => None,
        }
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
        assert_eq!(http::fetch(DEEPSEEK, &[], 0, &|| true, &|| panic!("sent without a key")), Err("请配置密钥"));
        s.enabled[DEEPSEEK] = true;
        assert!(s.bind_key(b"bad\r\nheader").is_err());
        s.bind_key(b"fixture-only")?;
        let file = s.encode();
        assert!(!file.contains("fixture-only"));
        let upgraded = file.replace("Codex=false:", "Codex=false:deadbeef")
            .replace("Antigravity=false:", "Antigravity=false:0102");
        let copy = Settings::decode(&upgraded)?;
        assert_eq!(copy.encode(), file);
        let encrypted = &copy.sealed;
        assert_eq!(dpapi(encrypted, BINDING, false)?.0.as_slice(), b"fixture-only");
        assert!(dpapi(encrypted, "other binding", false).is_err());
        Ok(())
    }

    #[test]
    fn stale_editor_cannot_restore_a_cleared_key() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("cattleya-quota-{}-{}", std::process::id(), unix_now()));
        fs::create_dir(&dir)?;
        let path = dir.join("quota-v4.dat");
        let mut first = Settings::default();
        first.bind_key(b"fixture-key")?;
        first.save_at(&path)?;
        let mut stale = Settings::decode(&fs::read_to_string(&path)?)?;
        stale.enabled[CODEX] = true;
        let held = lock_file(&path)?;
        assert_eq!(stale.save_at(&path), Err(STORE_ERROR));
        drop(held);
        first.bind_key(&[])?;
        first.save_at(&path)?;
        assert!(stale.save_at(&path).is_err());
        assert!(stale.enabled[CODEX] && stale.has_key());
        assert_eq!(fs::read_to_string(&path)?, first.encode());
        fs::remove_file(path.with_extension("lock"))?;
        fs::remove_file(path)?;
        fs::remove_dir(dir)?;
        Ok(())
    }

    #[test]
    fn deepseek_validates_balances_and_currencies() -> Checked<()> {
        let row = balance(r#"{"balance_infos":[{"currency":"CNY","total_balance":"12.3400"}]}"#)?;
        assert_eq!(row.balance, "12.3400 CNY");
        for invalid in [r#"{"data":{"balance":5}}"#, r#"{"balance_infos":[]}"#,
            r#"{"balance_infos":[{"currency":"USD","total_balance":"NaN"}]}"#] {
            assert!(balance(invalid).is_err());
        }
        assert_eq!(balance(r#"{"balance_infos":[{"currency":"USD","total_balance":1.5}]}"#)?.balance, "1.5 USD");
        Ok(())
    }

    fn profile(agy: bool) -> Settings {
        Settings { enabled: [true, false, agy, false], ..Default::default() }
    }

    #[test]
    fn toggling_antigravity_keeps_codex_and_only_refreshes_the_new_source() {
        let mut q = Quota::default();
        let now = Instant::now();
        q.apply_profile(Ok(profile(false)));
        let Some((id, tx, _)) = q.begin(now, false) else { panic!("first refresh") };
        let mut rows = profile(false).rows();
        rows[0].windows.push(Window { label: "5h".into(), remaining: 82., reset_at: Some(777) });
        rows[0].updated = "04:30".into();
        let codex = rows[0].clone();
        REQUESTS.with(|r| assert_eq!(r.start(now, CODEX, false, &|| true), Ok(())));
        assert!(tx.send((id, rows.pop())).is_ok());
        assert!(q.take_ready());
        assert!(q.snapshot.loading);
        assert!(tx.send((id, None)).is_ok());
        assert!(q.take_ready());
        assert!(!q.snapshot.loading);
        q.apply_profile(Ok(profile(true)));
        assert_eq!(q.snapshot.rows[0], codex);
        assert_eq!(q.due(now, false), [false, false, true, false]);
        let Some((id, late, _)) = q.begin(now, false) else { panic!("new source blocked") };
        q.apply_profile(Ok(profile(false)));
        assert!(late.send((id, None)).is_err());
        assert_eq!(q.snapshot.rows, [codex]);
        assert!(q.begin(now, false).is_none());
        assert!(q.begin(now + AUTO_COOLDOWN, false).is_some());
    }

    #[test]
    fn unrelated_edits_keep_in_flight_rows_but_never_resurrect_a_cancelled_result() {
        let mut q = Quota::default();
        let both = || Settings { enabled: [true, false, false, true], sealed: vec![1], ..Default::default() };
        q.apply_profile(Ok(both()));
        let Some((id, tx, _)) = q.begin(Instant::now(), false) else { panic!("missing batch") };
        assert!(!q.apply_profile(Ok(both())));
        assert_eq!(q.epoch(), id);
        let row = |i: usize| QuotaRow { id: i as u64, updated: "01:02".into(), ..Default::default() };
        assert!(tx.send((id, Some(row(DEEPSEEK)))).is_ok());
        assert!(q.apply_profile(Ok(Settings { sealed: vec![2], ..both() })));
        assert!(q.snapshot.loading);
        assert!(!q.pending[DEEPSEEK].load(Ordering::Acquire));
        q.apply_profile(Ok(both()));
        assert!(tx.send((id, Some(row(CODEX)))).is_ok());
        assert!(tx.send((id, None)).is_ok());
        assert!(q.take_ready());
        assert_eq!(q.snapshot.rows[0].updated, "01:02");
        assert!(q.snapshot.rows[1].updated.is_empty());
        assert!(!q.snapshot.loading);
    }

    #[test]
    fn manual_refresh_uses_five_seconds_without_rearming_other_sources() {
        let mut q = Quota::default();
        let now = Instant::now();
        q.apply_profile(Ok(Settings { enabled: [true; 4], ..Default::default() }));
        let Some((id, tx, _)) = q.begin(now, false) else { panic!("initial refresh") };
        let next = now + Duration::from_secs(5);
        assert!(q.begin(next, true).is_none()); // no overlapping worker
        REQUESTS.with(|r| for i in 0..4 { assert_eq!(r.start(now, i, false, &|| true), Ok(())); });
        assert!(tx.send((id, None)).is_ok() && q.take_ready());
        assert!(q.begin(next - Duration::from_millis(1), true).is_none());
        assert!(q.begin(next, false).is_none());
        let Some((id, tx, due)) = q.begin(next, true) else { panic!("manual refresh blocked") };
        assert_eq!(due, [false, false, false, true]);
        REQUESTS.with(|r| assert_eq!(r.start(next, DEEPSEEK, true, &|| true), Ok(())));
        assert!(tx.send((id, None)).is_ok() && q.take_ready());
        assert_eq!(q.due(now + Duration::from_secs(300), false), [true, true, true, false]);
        assert!(q.due(next + Duration::from_secs(300), false)[DEEPSEEK]);
    }

    #[test]
    fn changing_the_deepseek_key_invalidates_its_balance() {
        let mut q = Quota::default();
        let config = |key| Settings { enabled: [false, false, false, true], sealed: vec![key], ..Default::default() };
        q.apply_profile(Ok(config(1)));
        Rc::make_mut(&mut q.snapshot).rows[0].balance = "42 CNY".into();
        q.apply_profile(Ok(config(1)));
        assert_eq!(q.snapshot.rows[0].balance, "42 CNY");
        q.apply_profile(Ok(config(2)));
        assert!(q.snapshot.rows[0].balance.is_empty());
    }

    #[test]
    fn generation_cooldown_invalidation_and_release_work_safely() {
        use crate::render::ActiveModule::{Music, Quota as Page};
        let now = Instant::now();
        let mut q = Quota::default();
        q.apply_profile(Ok(profile(false)));
        let Some((id, old, _)) = q.begin(now, false) else { panic!("missing first request") };
        assert!(q.begin(now, false).is_none());
        crate::CONFIG.with(|s| s.borrow_mut().enable_quota = true);
        crate::MODULE.set(Page);
        crate::QUOTA.set(Some(q));
        crate::select_module(Music);
        crate::select_module(Page);
        let Some(mut q) = crate::QUOTA.take() else { panic!("quota engine dropped") };
        assert!(q.snapshot().loading);
        REQUESTS.with(|r| assert_eq!(r.start(now, CODEX, false, &|| true), Ok(())));
        let result = QuotaRow { id: CODEX as u64, updated: "04:30".into(), ..Default::default() };
        assert!(old.send((id, Some(result))).is_ok() && q.take_ready());
        assert_eq!(q.snapshot().rows[0].updated, "04:30");
        q.apply_profile(Ok(profile(false)));
        assert!(old.send((id, None)).is_err());
        assert!(q.begin(now + AUTO_COOLDOWN - Duration::from_millis(1), false).is_none());
        let Some((current, tx, _)) = q.begin(now + AUTO_COOLDOWN, false) else { panic!("cooldown stuck") };
        assert!(tx.send((id, None)).is_ok() && !q.take_ready());
        assert!(tx.send((current, None)).is_ok() && q.take_ready());
        assert_eq!((q.snapshot().rows[0].id, q.epoch()), (CODEX as u64, current));
        let later = now + AUTO_COOLDOWN * 2;
        let Some((pending, late, _)) = q.begin(later, false) else { panic!("missing request before disable") };
        assert!(late.send((pending, Some(QuotaRow::default()))).is_ok());
        q.clear_and_shrink();
        assert!(!q.take_ready());
        assert_eq!(q.snapshot().rows.capacity(), 0);
        assert!(late.send((pending, None)).is_err());
        let mut replacement = Quota::default();
        replacement.apply_profile(Ok(profile(false)));
        // The cancelled generation never sent a request, so it cannot consume cooldown.
        assert!(replacement.begin(later, false).is_some());
        let mut bytes = *b"temporary";
        wipe(&mut bytes);
        assert!(bytes.iter().all(|b| *b == 0));
    }

}
