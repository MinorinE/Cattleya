//! On-demand balances. A provider is an explicit account endpoint, not a
//! browser session: never discover login tokens or infer plan limits from spend.
use std::{
    collections::BTreeMap,
    ffi::c_void,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    rc::Rc,
    sync::{atomic::{AtomicU64, AtomicUsize, Ordering}, mpsc, Arc, Mutex},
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
pub(crate) use local::{
    clear_provider_secret, detect_local_provider, load_editable_providers, save_editable_provider,
    EditableProvider, LocalDetectResult, PendingKey,
};

pub(crate) const WM_QUOTA_READY: u32 = WM_APP + 9;
const DEFAULT_COOLDOWN: Duration = Duration::from_secs(300);
const INI_ERROR: &str = "配置有误";
const STORE_ERROR: &str = "密钥保存失败";
const KEY_ERROR: &str = "请重新填写密钥";
const NETWORK: &str = "连接失败";
const TIMEOUT: &str = "请求超时";
const BAD_RESPONSE: &str = "响应格式不符";
const MARKER: &str = "<encrypted>";
type Checked<T> = Result<T, &'static str>;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct QuotaRow {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) remaining: Option<f64>,
    pub(crate) total: Option<f64>,
    pub(crate) used: Option<f64>,
    pub(crate) unit: String,
    pub(crate) reset: Option<String>,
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

const TEMPLATE: &str = r#"; Cattleya 额度配置 (UTF-8)。只启用你信任的接口；保存后在「额度」点刷新。
; 明文密钥只填 api_key。加载时用当前 Windows 用户的 DPAPI 加密并改成 <encrypted>。
; 改服务地址、认证头或方法要重新填密钥；留空表示移除。不要把密钥写进 URL、注释或其他字段。
; 仅 HTTPS 或直连 http://127.0.0.1:端口/。按接入方文档填完整 endpoint。
; header = Authorization 默认为 Bearer；也可以写 header = X-API-Key 或 header = X-Token: Token {api_key}
; 无需认证的本地服务可写 header = none。POST 固定发送空 JSON 对象 {}。点分路径支持数组下标。
; Codex / Claude / Antigravity 需要你有权使用的额度接口；不会读取客户端登录态或推算订阅额度。
[quota]
cooldown_minutes = 5

[codex]
enabled = false
endpoint =
header = Authorization
api_key =
; 可读取转发的 rateLimits.primary.usedPercent；其他 JSON 可按 custom 指定路径。

[claude]
enabled = false
endpoint =
header = x-api-key
api_key =
; 可读取 five_hour.utilization；若接口用 Bearer，改 header = Authorization。

[deepseek]
enabled = false
endpoint = https://api.deepseek.com/user/balance
api_key =

[magpie]
enabled = false
; base_url 自动追加 /api/usage/token；其他地址改用完整 endpoint。
base_url =
header = Authorization
api_key =

[antigravity]
enabled = false
endpoint =
header = Authorization
api_key =
; remaining_path = models.0.remaining

[custom]
enabled = false
name = 自定义
endpoint =
method = GET
header = Authorization
api_key =
remaining_path = data.remaining
total_path = data.total
used_path = data.used
unit =
reset_path = data.reset_at
"#;

pub(crate) fn config_path() -> io::Result<PathBuf> {
    let file = app_data_dir()?.join("quota.ini");
    if !file.try_exists()? {
        match write_atomic(&file, TEMPLATE, false) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            other => other?,
        }
    }
    Ok(file)
}

type Reply = (u64, QuotaSnapshot, Duration);

// A cancelled synchronous WinHTTP call may still be unwinding. Allow one
// replacement without letting rapid disable/enable cycles spawn an army.
static WORKERS: AtomicUsize = AtomicUsize::new(0);
struct Permit;

impl Permit {
    fn acquire() -> Option<Self> {
        WORKERS.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < 2).then_some(n + 1))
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
    cooldown: Option<Duration>,
    generation: Arc<AtomicU64>,
    inbox: Option<mpsc::Receiver<Reply>>,
}

impl Quota {
    // Never hold the UI RefCell across DirectWrite or a reentrant window message.
    pub(crate) fn snapshot(&self) -> Rc<QuotaSnapshot> { self.snapshot.clone() }
    pub(crate) fn epoch(&self) -> u64 { self.snapshot.epoch }

    pub(crate) fn prepare(&mut self) {
        let snapshot = Rc::make_mut(&mut self.snapshot);
        match load_config() {
            Ok(config) => {
                self.cooldown = Some(config.cooldown);
                snapshot.error = None;
            }
            Err(error) => snapshot.error = Some(error),
        }
    }

    fn should_refresh(&self, now: Instant) -> bool {
        !self.snapshot.loading && self.last.is_none_or(|at|
            now.saturating_duration_since(at) >= self.cooldown.unwrap_or(DEFAULT_COOLDOWN))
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
        let Some(permit) = Permit::acquire() else { return false };
        let Some((id, tx)) = self.begin(Instant::now()) else { return false };
        let generation = self.generation.clone();
        let target = hwnd.0 as isize;
        let job = std::thread::Builder::new().name("quota".into()).spawn(move || {
            let _permit = permit;
            let current = || generation.load(Ordering::Acquire) == id;
            if !current() { return; }
            let mut snapshot = QuotaSnapshot::default();
            let mut cooldown = DEFAULT_COOLDOWN;
            match load_config() {
                Ok(settings) => {
                    cooldown = settings.cooldown;
                    for provider in settings.providers {
                        if !current() { return; }
                        let mut row = match fetch(&provider, &current) {
                            Ok(mut row) => {
                                let t = unsafe { GetLocalTime() };
                                row.updated = format!("{:02}:{:02}", t.wHour, t.wMinute);
                                row
                            }
                            Err(error) => QuotaRow {
                                name: provider.display_name(), error: Some(error), ..Default::default()
                            },
                        };
                        // Configuration section IDs, not changing balance text or display labels.
                        use std::hash::{DefaultHasher, Hash, Hasher};
                        let mut hash = DefaultHasher::new();
                        provider.id.hash(&mut hash);
                        row.id = hash.finish();
                        snapshot.rows.push(row);
                    }
                }
                Err(error) => snapshot.error = Some(error),
            }
            if current() && tx.send((id, snapshot, cooldown)).is_ok() {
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
        let Some((id, mut snapshot, cooldown)) = self.inbox.as_ref().and_then(|rx| rx.try_recv().ok())
        else { return false };
        if self.generation.load(Ordering::Acquire) != id { return false; }
        self.inbox = None;
        self.last.get_or_insert_with(Instant::now);
        snapshot.epoch = id;
        self.cooldown = Some(cooldown);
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
        let timing = (self.last, self.cooldown);
        self.clear_and_shrink();
        (self.last, self.cooldown) = timing;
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
        self.cooldown = None;
    }
}

#[derive(Default)]
struct Settings {
    providers: Vec<Provider>,
    cooldown: Duration,
}

pub(crate) const PRESETS: [(&str, &str); 6] = [
    ("codex", "Codex"), ("claude", "Claude"), ("deepseek", "DeepSeek"),
    ("magpie", "Magpie"), ("antigravity", "Antigravity"), ("custom", "自定义"),
];

struct Provider {
    id: String,
    fields: BTreeMap<String, String>,
    sealed: Option<Vec<u8>>,
}

impl Provider {
    fn field(&self, name: &str) -> &str {
        self.fields.get(name).map(String::as_str).unwrap_or("")
    }

    fn kind(&self) -> &str { self.id.split('.').next().unwrap_or("") }

    fn display_name(&self) -> String {
        let custom = self.field("name");
        if !custom.is_empty() { return custom.chars().take(32).collect(); }
        PRESETS.iter().find(|(id, _)| *id == self.kind())
            .map_or("自定义", |(_, label)| *label).to_owned()
    }

    fn url(&self) -> String {
        let endpoint = self.field("endpoint");
        if !endpoint.is_empty() { return endpoint.to_owned(); }
        let base = self.field("base_url").trim_end_matches('/');
        match self.kind() {
            "deepseek" if base.is_empty() => "https://api.deepseek.com/user/balance".into(),
            "magpie" if !base.is_empty() => format!("{base}/api/usage/token"),
            _ => base.to_owned(),
        }
    }

    fn header(&self) -> &str {
        match self.field("header") {
            "" if self.kind() == "claude" => "x-api-key",
            "" => "Authorization",
            header => header,
        }
    }

    fn method(&self) -> &str {
        match self.field("method") {
            "" => "GET",
            method => method,
        }
    }

    // Changing a section's destination must not silently forward its old key.
    fn binding(&self) -> String {
        format!("Cattleya/1\n{}\n{}\n{}\n{}", self.id, self.method(), self.url(), self.header())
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

// Each record is section-id followed by one DPAPI blob in hex. No secrets
// enter a backup or a temporary INI. A failed vault write leaves the INI intact.
fn read_vault(path: &Path) -> Checked<BTreeMap<String, Vec<u8>>> {
    let mut saved = BTreeMap::new();
    let text = match fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(saved),
        result => result.map_err(|_| STORE_ERROR)?,
    };
    for line in text.lines() {
        let (id, hex) = line.split_once('=').ok_or(STORE_ERROR)?;
        if !hex.is_ascii() || hex.len() % 2 != 0 || hex.is_empty() { return Err(STORE_ERROR); }
        let bin = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
            .collect::<Result<Vec<_>, _>>().map_err(|_| STORE_ERROR)?;
        if saved.insert(id.to_owned(), bin).is_some() { return Err(STORE_ERROR); }
    }
    Ok(saved)
}

fn write_vault(path: &Path, saved: &BTreeMap<String, Vec<u8>>) -> Checked<()> {
    use std::fmt::Write;
    let mut text = String::new();
    for (id, bytes) in saved {
        text.push_str(id);
        text.push('=');
        for b in bytes { write!(text, "{b:02x}").map_err(|_| STORE_ERROR)?; }
        text.push('\n');
    }
    write_atomic(path, &text, true).map_err(|_| STORE_ERROR)
}

// Serialize the quota editor with the background worker's INI-to-DPAPI migration.
static MIGRATION: Mutex<()> = Mutex::new(());

fn load_config() -> Checked<Settings> {
    let _guard = MIGRATION.lock().map_err(|_| STORE_ERROR)?;
    load_ini(&config_path().map_err(|_| INI_ERROR)?)
}

fn ini_bytes(path: &Path) -> Checked<Sensitive<u8>> {
    let file = File::open(path).map_err(|_| INI_ERROR)?;
    let mut bytes = Sensitive(Vec::with_capacity(65537));
    file.take(65537).read_to_end(&mut bytes.0).map_err(|_| INI_ERROR)?;
    if bytes.0.len() > 65536 { return Err(INI_ERROR); }
    Ok(bytes)
}

struct ParsedIni<'a> {
    sections: Vec<Provider>,
    secrets: BTreeMap<String, &'a str>,
    clean: String,
}

fn parse_ini(source: &str) -> Checked<ParsedIni<'_>> {
    let mut clean = String::with_capacity(source.len());
    let mut sections: Vec<Provider> = Vec::new();
    let mut secrets = BTreeMap::new();
    if source.starts_with('\u{feff}') { clean.push('\u{feff}'); }
    for raw in source.trim_start_matches('\u{feff}').split_inclusive('\n') {
        let line = raw.trim();
        if !line.is_empty() && !line.starts_with([';', '#']) {
            if line.starts_with('[') {
                let id = line.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
                    .ok_or(INI_ERROR)?.trim().to_ascii_lowercase();
                if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_alphanumeric()
                    || b"._-".contains(&b)) || sections.iter().any(|p| p.id == id)
                    || sections.len() >= 33 { return Err(INI_ERROR); }
                sections.push(Provider { id, fields: BTreeMap::new(), sealed: None });
            } else {
                let p = sections.last_mut().ok_or(INI_ERROR)?;
                let (key, val) = line.split_once('=').ok_or(INI_ERROR)?;
                let mut key = key.trim().to_ascii_lowercase();
                let val = val.trim();
                if key == "api_key" {
                    if secrets.insert(p.id.clone(), val).is_some() { return Err(INI_ERROR); }
                    if !val.is_empty() && val != MARKER {
                        clean.push_str("api_key = <encrypted>");
                        clean.push_str(if raw.ends_with("\r\n") { "\r\n" } else if raw.ends_with('\n') { "\n" } else { "" });
                        continue;
                    }
                } else {
                    if key == "url" { key = "endpoint".into(); }
                    if key == "auth_header" { key = "header".into(); }
                    if !matches!(key.as_str(), "name" | "enabled" | "endpoint" | "base_url" | "method"
                        | "header" | "unit" | "remaining_path" | "total_path" | "used_path" | "reset_path"
                        | "cooldown_minutes") || val.chars().any(char::is_control) {
                        return Err(INI_ERROR);
                    }
                    if key == "header" && !val.is_empty() && !val.eq_ignore_ascii_case("none") {
                        header_prefix(val)?;
                    }
                    if p.fields.insert(key, val.to_owned()).is_some() {
                        return Err(INI_ERROR);
                    }
                }
            }
        }
        clean.push_str(raw);
    }

    Ok(ParsedIni { sections, secrets, clean })
}

fn migrate_secrets(
    ini: &ParsedIni<'_>, saved: &mut BTreeMap<String, Vec<u8>>, replacing: Option<&str>,
) -> Checked<bool> {
    let mut dirty = false;
    for p in &ini.sections {
        if replacing == Some(p.id.as_str()) { continue; }
        match ini.secrets.get(&p.id).copied() {
            Some("") => dirty |= saved.remove(&p.id).is_some(),
            Some(MARKER) | None => {}
            Some(clear) => {
                saved.insert(p.id.clone(), dpapi(clear.as_bytes(), &p.binding(), true)?.0.clone());
                dirty = true;
            }
        }
    }
    Ok(dirty)
}

fn load_ini(path: &Path) -> Checked<Settings> {
    let input = ini_bytes(path)?;
    let source = std::str::from_utf8(&input.0).map_err(|_| INI_ERROR)?;
    let ini = parse_ini(source)?;
    let vault = path.with_file_name("quota_secrets.dat");
    let mut saved = read_vault(&vault)?;
    let dirty = migrate_secrets(&ini, &mut saved, None)?;
    let mut settings = Settings { cooldown: DEFAULT_COOLDOWN, ..Default::default() };
    for mut p in ini.sections {
        if ini.secrets.get(&p.id).is_some_and(|v| !v.is_empty()) {
            p.sealed = Some(saved.get(&p.id).cloned().unwrap_or_default());
        }
        if p.id == "quota" {
            if let Ok(mins @ 1..=1440) = p.field("cooldown_minutes").parse::<u64>() {
                settings.cooldown = Duration::from_secs(mins * 60);
            }
        } else if matches!(p.field("enabled").to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on") {
            settings.providers.push(p);
        }
    }
    if dirty {
        if ini_bytes(path)?.0 != input.0 { return Err("配置已变更"); }
        write_vault(&vault, &saved)?;
        if ini.clean != source {
            if ini_bytes(path)?.0 != input.0 { return Err("配置已变更"); }
            write_atomic(path, &ini.clean, true).map_err(|_| STORE_ERROR)?;
        }
    }
    Ok(settings)
}

// Parse the authority once and pass it directly to WinHttpConnect. Never
// reinterpret a URL from a reply, proxy setting, redirect or environment.
#[derive(Debug, PartialEq)]
struct Endpoint<'a> {
    host: &'a str,
    port: u16,
    secure: bool,
    path: &'a str,
}

fn endpoint(url: &str) -> Checked<Endpoint<'_>> {
    if url.is_empty() { return Err("请配置额度接口"); }
    if url.len() > 2048 || !url.bytes().all(|b| b.is_ascii_graphic()) || url.contains(['\\', '#', '@']) {
        return Err(INI_ERROR);
    }
    let (scheme, target) = url.split_once("://").ok_or(INI_ERROR)?;
    let secure = scheme == "https";
    let (authority, path) = target.find('/').map_or((target, "/"), |i| target.split_at(i));
    let (host, port) = if let Some((host, port)) = authority.split_once(':') {
        (host, port.parse::<u16>().ok().filter(|v| *v != 0).ok_or(INI_ERROR)?)
    } else {
        (authority, if secure { 443 } else { 80 })
    };
    if !secure && (scheme != "http" || host != "127.0.0.1") { return Err("接口需要 HTTPS"); }
    if !host.split('.').all(|label| !label.is_empty() && label.len() <= 63
        && !label.starts_with('-') && !label.ends_with('-')
        && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        || path.starts_with("//") || path.contains(['{', '}'])
    {
        return Err(INI_ERROR);
    }
    if let Some((_, query)) = path.split_once('?') {
        for param in query.split('&') {
            let key = param.split('=').next().unwrap_or("").to_ascii_lowercase();
            if key.contains('%') || ["token", "secret", "key", "password", "auth", "signature"]
                .iter().any(|s| key.contains(*s)) { return Err(INI_ERROR); }
        }
    }
    Ok(Endpoint { host, port, secure, path })
}

// Only a header name and a small optional scheme are configurable. A token
// itself belongs exclusively in the api_key field, never in the header template.
fn header_prefix(spec: &str) -> Checked<String> {
    let (name, scheme) = if let Some((name, value)) = spec.split_once(':') {
        let prefix = value.trim().strip_suffix("{api_key}").ok_or(INI_ERROR)?;
        let scheme = prefix.trim();
        if !scheme.is_empty() && !prefix.ends_with(' ') { return Err(INI_ERROR); }
        (name.trim(), scheme)
    } else {
        (spec, if spec.eq_ignore_ascii_case("Authorization") { "Bearer" } else { "" })
    };
    let valid = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
    if name.is_empty() || name.len() > 64 || !valid(name) || !valid(scheme) || scheme.len() > 16
        || matches!(name.to_ascii_lowercase().as_str(), "host" | "content-length" | "cookie"
            | "connection" | "proxy-authorization" | "transfer-encoding" | "referer" | "content-type")
    {
        return Err(INI_ERROR);
    }
    Ok(if scheme.is_empty() { format!("{name}: ") } else { format!("{name}: {scheme} ") })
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

    fn authenticate(&self, p: &Provider) -> Checked<()> {
        if p.header().eq_ignore_ascii_case("none") {
            return if p.sealed.is_none() { Ok(()) } else { Err(INI_ERROR) };
        }
        let prefix = header_prefix(p.header())?;
        let sealed = p.sealed.as_deref().ok_or("请配置密钥")?;
        if sealed.is_empty() { return Err(KEY_ERROR); }
        let key = dpapi(sealed, &p.binding(), false)?;
        if key.0.is_empty() || key.0.len() > 4096 || !key.0.iter().all(u8::is_ascii_graphic) {
            return Err(KEY_ERROR);
        }
        let mut value = Sensitive(Vec::with_capacity(prefix.len() + key.0.len() + 2));
        value.0.extend(prefix.encode_utf16());
        value.0.extend(key.0.iter().copied().map(u16::from));
        value.0.extend([13, 10]);
        // WINHTTP_ADDREQ_FLAG_ADD. WinHTTP takes a copy; drop and zero our two buffers now.
        unsafe { check(WinHttpAddRequestHeaders(self.0, value.0.as_ptr(), value.0.len() as u32, 0x20000000)) }
    }
}

fn status_error(code: u32) -> Checked<()> {
    match code {
        200..=299 => Ok(()),
        401 | 403 => Err("认证失败"),
        408 | 504 => Err(TIMEOUT),
        429 => Err("请求过于频繁"),
        _ => Err("接口不可用"),
    }
}

fn fetch(p: &Provider, current: &dyn Fn() -> bool) -> Checked<QuotaRow> {
    let url = p.url();
    let ep = endpoint(&url)?;
    let method = p.method().to_ascii_uppercase();
    if !matches!(method.as_str(), "GET" | "POST") { return Err(INI_ERROR); }
    if p.sealed.is_none() && !p.header().eq_ignore_ascii_case("none") { return Err("请配置密钥"); }
    let until = Instant::now() + Duration::from_secs(9);
    let active = || if current() && Instant::now() < until { Ok(()) } else { Err(TIMEOUT) };
    unsafe {
        active()?;
        let session = Http::open(WinHttpOpen(wide("Cattleya/0.3").as_ptr(), 1, null(), null(), 0))?;
        check(WinHttpSetTimeouts(session.0, 1500, 2000, 2000, 3500))?;
        let conn = Http::open(WinHttpConnect(session.0, wide(ep.host).as_ptr(), ep.port, 0))?;
        let flags = if ep.secure { 0x00800000 } else { 0 };
        let req = Http::open(WinHttpOpenRequest(conn.0, wide(&method).as_ptr(), wide(ep.path).as_ptr(),
            null(), null(), null(), flags))?;
        let mut disable = 7u32; // cookies, redirects, automatic authentication
        check(WinHttpSetOption(req.0, 63, (&mut disable as *mut u32).cast(), 4))?;
        active()?;
        req.authenticate(p)?;
        let headers = wide("Accept: application/json\r\nContent-Type: application/json\r\n");
        let mut body = *b"{}";
        let (data, n) = if method == "POST" { (body.as_mut_ptr().cast(), 2u32) } else { (null_mut(), 0) };
        active()?;
        check(WinHttpSendRequest(req.0, headers.as_ptr(), (headers.len() - 1) as u32, data, n, n, 0))?;
        active()?;
        check(WinHttpReceiveResponse(req.0, null_mut()))?;
        let (mut status, mut len) = (0u32, 4u32);
        check(WinHttpQueryHeaders(req.0, 19 | 0x20000000, null(), (&mut status as *mut u32).cast(),
            &mut len, null_mut()))?;
        status_error(status)?;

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
        normalize(p, std::str::from_utf8(&bytes.0).map_err(|_| BAD_RESPONSE)?)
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

fn normalize(p: &Provider, body: &str) -> Checked<QuotaRow> {
    let json = Json::parse(body).ok_or(BAD_RESPONSE)?;
    if matches!(json.get("success"), Some(Json::Flag(false)))
        || matches!(json.get("code"), Some(Json::Flag(false)))
        || matches!(json.get("error"), Some(v) if !matches!(v, Json::Null | Json::Flag(false)))
    {
        return Err("接口返回错误");
    }
    let n = |key: &str, defaults: &[&str]| {
        let path = p.field(key);
        if path.is_empty() { defaults.iter().find_map(|k| json.number(k)) } else { json.number(path) }
    };
    let mut row = QuotaRow { name: p.display_name(), unit: p.field("unit").chars().take(10).collect(),
        ..Default::default() };
    let mut reset = None;
    let mapped = ["remaining_path", "used_path", "total_path"].iter().any(|key| !p.field(key).is_empty());
    if mapped {
        row.remaining = n("remaining_path", &[]);
        row.total = n("total_path", &[]);
        row.used = n("used_path", &[]);
    } else if p.kind() == "deepseek" && json.get("balance_infos").is_some() {
        let Some(Json::Array(balances)) = json.get("balance_infos") else { return Err(BAD_RESPONSE) };
        let balance = balances.iter().find(|info| row.unit.is_empty()
            || info.text("currency").is_some_and(|c| c.eq_ignore_ascii_case(&row.unit))).ok_or(BAD_RESPONSE)?;
        row.remaining = balance.number("total_balance");
        row.unit = balance.text("currency").filter(|v| v.len() == 3 && v.bytes().all(|b| b.is_ascii_uppercase()))
            .ok_or(BAD_RESPONSE)?.to_owned();
    } else {
        let percent = match p.kind() {
            "codex" => ["result.rateLimits.primary", "rateLimits.primary", "primary"].into_iter()
                .filter_map(|key| json.get(key))
                .find_map(|window| window.number("usedPercent").map(|n| (n, window.text("resetsAt")))),
            "claude" => json.number("five_hour.utilization").map(|n| (n, json.text("five_hour.resets_at"))),
            "antigravity" => json.number("remainingFraction").filter(|n| (0.0..=1.0).contains(n))
                .map(|n| ((1.0 - n) * 100.0, json.text("resetTime"))),
            _ => None,
        };
        if let Some((used, at)) = percent {
            if !(0.0..=100.0).contains(&used) { return Err(BAD_RESPONSE); }
            row.total = Some(100.0);
            row.used = Some(used);
            row.unit = "%".into();
            reset = at;
        } else {
            if matches!(json.get("data.unlimited_quota"), Some(Json::Flag(true))) {
                return Err("无额度上限");
            }
            row.remaining = n("remaining_path", &["data.total_available", "total_available",
                "data.remain_quota", "remain_quota", "data.quota", "quota", "data.remaining",
                "remaining", "data.balance", "balance", "data.available", "available"]);
            row.total = n("total_path", &["data.total_granted", "total_granted", "data.total", "total"]);
            row.used = n("used_path", &["data.total_used", "total_used", "data.used_quota",
                "used_quota", "data.used", "used"]);
            reset = json.text("reset_at").or_else(|| json.text("data.reset_at"));
        }
    }
    if row.total.is_some_and(|v| v < 0.0) || row.used.is_some_and(|v| v < 0.0) { return Err(BAD_RESPONSE); }
    if row.remaining.is_none() {
        row.remaining = row.total.zip(row.used).map(|(t, u)| t - u).filter(|n| n.is_finite());
    }
    if row.remaining.is_none() && row.used.is_none() { return Err(BAD_RESPONSE); }
    if !p.field("reset_path").is_empty() { reset = json.text(p.field("reset_path")); }
    row.reset = reset.filter(|v| !v.is_empty() && v.len() <= 32 && v.as_bytes()[0].is_ascii_digit()
        && v.bytes().all(|b| b.is_ascii_digit() || b"TZ:+-. ".contains(&b))).map(str::to_owned);
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(id: &str, fields: &[(&str, &str)]) -> Provider {
        Provider { id: id.into(), fields: fields.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            sealed: None }
    }

    #[test]
    fn six_providers_keep_units_and_usage_windows_separate() -> Checked<()> {
        let codex = normalize(&provider("codex", &[]),
            r#"{"result":{"rateLimits":{"primary":{"usedPercent":23,"resetsAt":1234567890}}}}"#)?;
        assert_eq!((codex.remaining, codex.total, codex.reset.as_deref()), (Some(77.), Some(100.), Some("1234567890")));
        let claude = normalize(&provider("claude", &[]),
            r#"{"five_hour":{"utilization":"53.5","resets_at":"2026-05-01T00:00:00Z"}}"#)?;
        assert_eq!((claude.remaining, claude.unit.as_str()), (Some(46.5), "%"));
        let ds = normalize(&provider("deepseek", &[("unit", "USD")]),
            r#"{"balance_infos":[{"currency":"CNY","total_balance":1},{"currency":"USD","total_balance":"12.31"}]}"#)?;
        assert_eq!((ds.remaining, ds.total, ds.unit.as_str()), (Some(12.31), None, "USD"));
        let magpie = normalize(&provider("magpie", &[]),
            r#"{"code":true,"data":{"total_available":6,"total_granted":10,"total_used":"4"}}"#)?;
        assert_eq!((magpie.remaining, magpie.total, magpie.used), (Some(6.), Some(10.), Some(4.)));
        let anti = normalize(&provider("antigravity", &[]), r#"{"remainingFraction":0.625}"#)?;
        assert_eq!(anti.remaining, Some(62.5));
        let custom = provider("custom", &[("name", "Test"), ("remaining_path", "balance_infos.0.total_balance"),
            ("total_path", "limit"), ("used_path", "used"), ("reset_path", "when"), ("unit", "USD")]);
        let row = normalize(&custom,
            r#"{"balance_infos":[{"total_balance":"1.5e1"}],"limit":20,"used":5,"when":"2026-02-02"}"#)?;
        assert_eq!((row.remaining, row.total, row.used), (Some(15.), Some(20.), Some(5.)));
        assert_eq!(row.reset.as_deref(), Some("2026-02-02"));
        Ok(())
    }

    #[test]
    fn malformed_replies_do_not_invent_balances_or_display_server_messages() -> Checked<()> {
        let p = provider("custom", &[]);
        for data in [r#"{"remaining":null}"#, r#"{"remaining":"NaN"}"#, r#"{"remaining":1e369}"#,
            r#"{"remaining":0,"remaining":1}"#, r#"{"remaining":1,}"#, r#"{"total":100}"#,
            r#"{"error":"synthetic","balance":10}"#, r#"{"remaining":23}other"#, "<html>"] {
            assert!(normalize(&p, data).is_err());
        }
        let values = normalize(&p, r#"{"used":"1","total":"5","reset_at":"https://example.invalid"}"#)?;
        assert_eq!((values.remaining, values.reset), (Some(4.), None));
        let root = Json::parse(r#"{"q":[1,{"fraction":"2.5"}]}"#).ok_or(BAD_RESPONSE)?;
        assert_eq!(root.number("q.1.fraction"), Some(2.5));
        for path in ["q.-1", "q.2", "q.1..fraction", "q.1.0"] { assert!(root.get(path).is_none()); }
        let nested = format!("{}1{}", "[".repeat(22), "]".repeat(22));
        assert!(Json::parse(&nested).is_none());
        assert_eq!(winhttp_error(Some(12002)), TIMEOUT);
        assert_eq!(status_error(504), Err(TIMEOUT));
        assert!(status_error(302).is_err());
        assert!(status_error(401).is_err());
        Ok(())
    }

    #[test]
    fn requests_are_opt_in_and_never_follow_untrusted_destination_syntax() -> Checked<()> {
        for url in ["http://example.com/x", "http://127.0.0.1.evil/x", "https://x@localhost/",
            "https://example.com:0/", "https://example.com/?api_key=abc", "https://x/\r\nX:1"] {
            assert!(endpoint(url).is_err());
        }
        assert_eq!(endpoint("http://127.0.0.1:9080/search")?.port, 9080);
        assert_eq!(endpoint("https://example.invalid")?.port, 443);
        assert_eq!(header_prefix("X-Test: Token {api_key}")?, "X-Test: Token ");
        assert_eq!(header_prefix("authorization")?, "authorization: Bearer ");
        for header in ["Cookie", "Host", "X: value", "Authorization\r\nFoo"] {
            assert!(header_prefix(header).is_err());
        }
        let p = provider("magpie", &[("base_url", "https://example.invalid/")]);
        assert_eq!(p.url(), "https://example.invalid/api/usage/token");
        assert_eq!(fetch(&p, &|| true), Err("请配置密钥"));
        let p = provider("antigravity", &[("endpoint", "http://127.0.0.1:9080/"), ("header", "none")]);
        assert_eq!(fetch(&p, &|| false), Err(TIMEOUT));
        Ok(())
    }

    #[test]
    fn template_and_dpapi_migration_round_trip_without_plaintext_backups() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("cattleya-quota-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos()));
        fs::create_dir(&dir)?;
        let path = dir.join("quota.ini");
        let vault = dir.join("quota_secrets.dat");
        fs::write(&path, TEMPLATE)?;
        assert_eq!(TEMPLATE.matches("enabled = false").count(), 6);
        let empty = load_ini(&path)?;
        assert!(empty.providers.is_empty());
        assert_eq!(empty.cooldown, DEFAULT_COOLDOWN);
        assert!(!vault.exists());

        let text = "\u{feff}; keep\r\n[quota]\r\ncooldown_minutes=7\r\n[deepseek]\r\nenabled=true\r\napi_key = test-only=a\r\n\
            [custom]\r\nenabled=false\r\napi_key=test-only=b";
        fs::write(&path, text)?;
        let loaded = load_ini(&path)?;
        assert_eq!(loaded.cooldown, Duration::from_secs(420));
        assert_eq!(loaded.providers.len(), 1);
        let new_text = fs::read_to_string(&path)?;
        assert!(new_text.starts_with("\u{feff}; keep\r\n"));
        assert_eq!(new_text.matches("api_key = <encrypted>").count(), 2);
        assert!(!new_text.contains("test-only") && !fs::read_to_string(&vault)?.contains("test-only"));
        assert_eq!(fs::read_dir(&dir)?.count(), 2);
        let saved = load_ini(&path)?;
        let p = &saved.providers[0];
        let blob = p.sealed.as_deref().ok_or(KEY_ERROR)?;
        assert_eq!(dpapi(blob, &p.binding(), false)?.0.as_slice(), b"test-only=a");
        let other = provider("deepseek", &[("endpoint", "https://example.invalid")]);
        assert!(dpapi(blob, &other.binding(), false).is_err());

        fs::write(&path, "[deepseek]\napi_key =\n")?;
        load_ini(&path)?;
        assert!(!read_vault(&vault)?.contains_key("deepseek"));
        fs::remove_file(&vault)?;
        fs::remove_file(&path)?;
        fs::remove_dir(dir)?;
        Ok(())
    }

    #[test]
    fn clearing_a_profile_drops_pending_results_without_disabling_or_starting_quota() {
        let (tx, rx) = mpsc::channel();
        let engine = Quota {
            snapshot: Rc::new(QuotaSnapshot {
                loading: true, rows: vec![QuotaRow::default()], error: None, epoch: 0,
            }),
            inbox: Some(rx),
            ..Default::default()
        };
        let generation = engine.generation.clone();
        crate::QUOTA.set(Some(engine));
        unsafe { crate::reload_quota_after_edit(); }
        assert_eq!(generation.load(Ordering::Acquire), 1);
        assert!(tx.send((0, QuotaSnapshot::default(), DEFAULT_COOLDOWN)).is_err());
        let Some(mut cleared) = crate::QUOTA.take() else { panic!("editor disabled quota") };
        assert!(!cleared.take_ready());
        assert_eq!(*cleared.snapshot(), QuotaSnapshot { epoch: 1, ..Default::default() });
        unsafe { crate::reload_quota_after_edit(); }
        assert!(crate::QUOTA.take().is_none());
    }

    #[test]
    fn generation_cooldown_and_release_do_not_resurrect_old_rows() {
        let mut quota = Quota::default();
        let (tx, rx) = mpsc::channel();
        quota.inbox = Some(rx);
        let snapshot = QuotaSnapshot { rows: vec![QuotaRow::default()], ..Default::default() };
        assert!(tx.send((0, snapshot, DEFAULT_COOLDOWN)).is_ok());
        assert!(quota.take_ready());
        assert!(!quota.refresh(HWND::default()));
        assert_eq!(quota.snapshot().rows.len(), 1);
        assert!(!quota.should_refresh(Instant::now()));
        quota.last = Instant::now().checked_sub(DEFAULT_COOLDOWN);
        assert!(quota.should_refresh(Instant::now()));
        let (tx, rx) = mpsc::channel();
        quota.inbox = Some(rx);
        Rc::make_mut(&mut quota.snapshot).loading = true;
        assert!(!quota.refresh(HWND::default()));
        let outstanding_frame = quota.snapshot();
        quota.clear_and_shrink();
        assert_eq!(outstanding_frame.rows.len(), 1);
        assert!(tx.send((0, QuotaSnapshot::default(), DEFAULT_COOLDOWN)).is_err());
        assert!(!quota.take_ready());
        assert_eq!(*quota.snapshot(), QuotaSnapshot::default());
        assert_eq!(quota.snapshot().rows.capacity(), 0);
        assert!(quota.last.is_none());
        let mut bytes = *b"temporary";
        wipe(&mut bytes);
        assert!(bytes.iter().all(|b| *b == 0));
    }

    #[test]
    fn switching_away_detaches_late_results_and_manual_retry_cannot_skip_cooldown() {
        use crate::render::ActiveModule::{Music, Quota as Page};
        let now = Instant::now();
        let mut q = Quota::default();
        let Some((id, old)) = q.begin(now) else { panic!("missing first request") };
        assert!(q.begin(now).is_none());
        crate::CONFIG.with(|s| s.borrow_mut().enable_quota = true);
        crate::MODULE.set(Page);
        crate::QUOTA.set(Some(q));
        crate::select_module(Music);
        crate::select_module(Page); // passive return must not restart the worker
        let Some(mut q) = crate::QUOTA.take() else { panic!("quota engine dropped") };
        assert!(!q.snapshot().loading && !q.take_ready());
        assert!(old.send((id, QuotaSnapshot::default(), DEFAULT_COOLDOWN)).is_err());
        assert!(q.begin(now + Duration::from_secs(1)).is_none());
        q.invalidate_profile();
        assert!(q.begin(now + DEFAULT_COOLDOWN - Duration::from_millis(1)).is_none());
        let Some((current, tx)) = q.begin(now + DEFAULT_COOLDOWN) else { panic!("cooldown stuck") };
        assert_ne!(current, id);
        assert!(tx.send((id, QuotaSnapshot::default(), DEFAULT_COOLDOWN)).is_ok());
        assert!(!q.take_ready() && q.snapshot().loading);
        let result = QuotaSnapshot { rows: vec![QuotaRow { id: 73, ..Default::default() }], ..Default::default() };
        assert!(tx.send((current, result, DEFAULT_COOLDOWN)).is_ok());
        assert!(q.take_ready());
        assert_eq!(q.snapshot().rows[0].id, 73);
        assert_eq!(q.epoch(), current);
        assert!(q.begin(now + DEFAULT_COOLDOWN).is_none());
    }

}
