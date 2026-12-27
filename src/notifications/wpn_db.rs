//! Opt-in read-only mirror of newly arrived Windows Toasts (private schema).
use super::{LIMIT, WM_WPN_READY};
use std::ffi::{c_char, c_void, CString, OsString};
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::windows::{
    ffi::OsStringExt,
    fs::OpenOptionsExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::{
    core::{Error, HRESULT, PCSTR, PCWSTR, Result},
    Win32::{
        Foundation::{FreeLibrary, E_FAIL, HANDLE, HMODULE, HWND, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM},
        Storage::FileSystem::{
            GetFileInformationByHandle, ReadDirectoryChangesW, BY_HANDLE_FILE_INFORMATION,
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
            FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
        },
        System::{
            Com::CoTaskMemFree,
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
            LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
            SystemInformation::GetSystemDirectoryW,
            Threading::{CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects},
        },
        UI::{
            Shell::{SHGetKnownFolderPath, FOLDERID_LocalAppData, KF_FLAG_DEFAULT},
            WindowsAndMessaging::PostMessageW,
        },
    },
};

const PROBE_INTERVAL: Duration = Duration::from_millis(1500);
const RETRY_INTERVAL: Duration = Duration::from_secs(5);
const DB: &str = "wpndatabase.db";
const WAL: &str = "wpndatabase.db-wal";
const SHM: &str = "wpndatabase.db-shm";
const UNAVAILABLE: &str = "通知库不可用";
const BUSY: &str = "通知库暂忙";
const NO_WAL: &str = "等待系统 WAL/SHM";
const READY: &str = "通知库已连接";
const WATCH_FAILED: &str = "通知库监听失败";
type ReadResult<T> = std::result::Result<T, &'static str>;
type FileId = (u32, u32, u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    stamp: i64,
    id: i64,
    handler: i64,
}

#[derive(Clone, Copy)]
pub(super) struct Policy {
    pub(super) general: bool,
    pub(super) details: bool,
    pub(super) mail: bool,
}

pub(super) struct Toast {
    key: Key,
    pub(super) code: Option<crate::mail::ToastCode>,
    pub(super) app: String,
    pub(super) target: Option<super::Target>,
    pub(super) body: Option<String>,
}

#[derive(Default)]
struct Baseline {
    file: Option<FileId>,
    newest: Option<Key>,
}

impl Baseline {
    fn finish(&mut self, file: FileId, mut data: Vec<Toast>) -> Vec<Toast> {
        data.sort_unstable_by_key(|row| row.key);
        data.dedup_by_key(|row| row.key);
        let newest = data.last().map(|row| row.key);
        if self.file != Some(file) {
            *self = Self { file: Some(file), newest };
            return Vec::new();
        }
        data.retain(|row| Some(row.key) > self.newest);
        self.newest = self.newest.max(newest);
        data
    }
}

pub(super) struct Update {
    pub(super) status: &'static str,
    pub(super) rows: Vec<Toast>,
}

pub(super) struct Reader {
    generation: usize,
    stop: Arc<Event>,
    worker: Option<JoinHandle<()>>,
    pending: Arc<Mutex<Option<Update>>>,
}

impl Reader {
    pub(super) fn start(hwnd: HWND, generation: usize, policy: Policy) -> Option<Self> {
        let stop = Arc::new(Event::new(true).ok()?);
        let pending = Arc::new(Mutex::new(None::<Update>));
        let (cancel, inbox, target) = (stop.clone(), pending.clone(), hwnd.0 as isize);
        let worker = thread::Builder::new().name("notification-db".into()).stack_size(512 * 1024)
            .spawn(move || {
                let post = |mut update: Update| {
                    let mut slot = inbox.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(queued) = slot.as_mut() {
                        queued.status = update.status;
                        queued.rows.append(&mut update.rows);
                        let excess = queued.rows.len().saturating_sub(LIMIT);
                        queued.rows.drain(..excess);
                    } else if unsafe {
                        PostMessageW(HWND(target as _), WM_WPN_READY, WPARAM(generation), LPARAM(0))
                    }.is_ok() {
                        *slot = Some(update);
                    }
                };
                if let Err(status) = directory_path().and_then(|dir| monitor(&dir, &cancel, policy, post)) {
                    post(Update { status, rows: Vec::new() });
                }
            }).ok()?;
        Some(Self { generation, stop, worker: Some(worker), pending })
    }

    pub(super) fn drain(&self, generation: usize) -> Option<Update> {
        if generation != self.generation { return None; }
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub(super) fn clear_pending(&self) {
        if let Some(update) = self.pending.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            update.rows = Vec::new();
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.stop.signal();
        if let Some(thread) = self.worker.take() { let _ = thread.join(); }
    }
}

fn directory_path() -> ReadResult<PathBuf> {
    let raw = unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None) }
        .map_err(|_| UNAVAILABLE)?;
    let base = PathBuf::from(OsString::from_wide(unsafe { raw.as_wide() }));
    unsafe { CoTaskMemFree(Some(raw.0.cast())) };
    Ok(base.join(r"Microsoft\Windows\Notifications"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Fingerprint {
    file: FileId,
    db: [u8; 100],
    wal: Option<([u8; 32], u64)>,
    shm: Option<[u8; 48]>,
}

#[derive(Default)]
enum Probe {
    #[default]
    Initial,
    Settled(Fingerprint),
    Retry(Fingerprint, Instant),
}

impl Probe {
    fn needs_read(&self, current: &Fingerprint, now: Instant) -> bool {
        match self {
            Self::Initial => true,
            Self::Settled(previous) => previous != current,
            Self::Retry(previous, retry_at) => previous != current || now >= *retry_at,
        }
    }

    fn finish(&mut self, current: Fingerprint, transient: bool, now: Instant) {
        *self = if transient { Self::Retry(current, now + RETRY_INTERVAL) }
            else { Self::Settled(current) };
    }
}

fn monitor(dir: &Path, stop: &Event, policy: Policy, post: impl Fn(Update)) -> ReadResult<()> {
    let mut watch = Watch::open(dir).map_err(|_| WATCH_FAILED)?;
    let mut base = Baseline::default();
    let mut probe = Probe::default();
    let mut last_status = "";
    let mut dirty = false;
    loop {
        if wait(stop, None, 0) == Wake::Stop { return Ok(()); }
        let result = match probe_files(dir) {
            Ok(before) if dirty || probe.needs_read(&before, Instant::now()) => {
                let sql = Sqlite::load().ok_or("系统 SQLite 不可用")?;
                let mut rows = sql.read_for(dir, before.file, &mut base, policy);
                for _ in 0..2 {
                    if !matches!(rows, Err(BUSY)) { break; }
                    if wait(stop, None, 40) == Wake::Stop { return Ok(()); }
                    rows = sql.read_for(dir, before.file, &mut base, policy);
                }
                probe.finish(before, matches!(rows, Err(BUSY | UNAVAILABLE)), Instant::now());
                Some(rows)
            }
            Ok(_) => None,
            Err(reason) => {
                probe = Probe::Initial;
                Some(Err(reason))
            }
        };
        if let Some(result) = result {
            let (status, rows) = match result {
                Ok(rows) => (READY, rows),
                Err(reason) => (reason, Vec::new()),
            };
            if last_status != status || !rows.is_empty() {
                post(Update { status, rows });
                last_status = status;
            }
        }

        dirty = false;
        let deadline = Instant::now() + PROBE_INTERVAL;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() { break; }
            match wait(stop, Some(&watch.event), left.as_millis() as u32) {
                Wake::Stop => return Ok(()),
                Wake::Timeout => break,
                Wake::Change => {}
            }
            let hint = watch.consume().map_err(|_| WATCH_FAILED)?;
            if hint == Hint::Ignore { continue; }
            if hint == Hint::Reset { base = Baseline::default(); }
            dirty = true;
            if wait(stop, None, 70) == Wake::Stop { return Ok(()); }
            if wait(stop, Some(&watch.event), 0) == Wake::Change
                && watch.consume().map_err(|_| WATCH_FAILED)? == Hint::Reset {
                base = Baseline::default();
            }
            break;
        }
    }
}

struct Event(OwnedHandle);

impl Event {
    fn new(manual: bool) -> Result<Self> {
        let handle = unsafe { CreateEventW(None, manual, false, None)? };
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(handle.0) }))
    }
    fn handle(&self) -> HANDLE { HANDLE(self.0.as_raw_handle()) }
    fn signal(&self) { unsafe { let _ = SetEvent(self.handle()); } }
}

#[derive(PartialEq, Eq)]
enum Wake { Stop, Change, Timeout }

fn wait(stop: &Event, event: Option<&Event>, ms: u32) -> Wake {
    let handles = [stop.handle(), event.map_or(HANDLE::default(), Event::handle)];
    let n = if event.is_some() { 2 } else { 1 };
    let result = unsafe { WaitForMultipleObjects(&handles[..n], false, ms) };
    if result == WAIT_TIMEOUT { Wake::Timeout }
    else if result.0 == WAIT_OBJECT_0.0 + 1 { Wake::Change }
    else { Wake::Stop }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hint { Ignore, Dirty, Reset }

fn hint(words: &[u32], bytes: usize) -> Hint {
    if bytes == 0 || bytes > std::mem::size_of_val(words) { return Hint::Reset; }
    let mut offset = 0;
    let mut found = Hint::Ignore;
    loop {
        if offset + 12 > bytes { return Hint::Reset; }
        let record = &words[offset / 4..];
        let next = record[0] as usize;
        let len = record[2] as usize;
        if len % 2 != 0 || len > bytes - offset - 12 { return Hint::Reset; }
        let name = unsafe { std::slice::from_raw_parts(record[3..].as_ptr().cast::<u16>(), len / 2) };
        let name = String::from_utf16_lossy(name);
        if name.eq_ignore_ascii_case(DB) && record[1] != 3 { return Hint::Reset; }
        if name.eq_ignore_ascii_case(DB) || name.eq_ignore_ascii_case(WAL) { found = Hint::Dirty; }
        if next == 0 { return found; }
        if next % 4 != 0 || next < 12 + len || next > bytes - offset { return Hint::Reset; }
        offset += next;
    }
}

struct Watch {
    dir: File,
    event: Event,
    io: Box<OVERLAPPED>,
    buffer: Box<[u32; 4096]>,
    pending: bool,
}

impl Watch {
    fn open(path: &Path) -> Result<Self> {
        let dir = OpenOptions::new().read(true).access_mode(FILE_LIST_DIRECTORY.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OVERLAPPED.0)
            .open(path).map_err(|_| Error::from_hresult(E_FAIL))?;
        let mut watch = Self {
            dir, event: Event::new(true)?, io: Box::default(), buffer: Box::new([0; 4096]), pending: false,
        };
        watch.arm()?;
        Ok(watch)
    }

    fn handle(&self) -> HANDLE { HANDLE(self.dir.as_raw_handle()) }

    fn arm(&mut self) -> Result<()> {
        unsafe { ResetEvent(self.event.handle())?; }
        *self.io = OVERLAPPED::default();
        self.io.hEvent = self.event.handle();
        unsafe {
            ReadDirectoryChangesW(self.handle(), self.buffer.as_mut_ptr().cast(),
                std::mem::size_of_val(&*self.buffer) as u32, false,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE,
                None, Some(&mut *self.io), None)?;
        }
        self.pending = true;
        Ok(())
    }

    fn consume(&mut self) -> Result<Hint> {
        let mut count = 0;
        let result = unsafe { GetOverlappedResult(self.handle(), &*self.io, &mut count, true) };
        self.pending = false;
        let signal = match result {
            Ok(()) => hint(&self.buffer[..], count as usize),
            Err(e) if e.code() == HRESULT::from_win32(1022) => Hint::Reset,
            Err(e) => return Err(e),
        };
        self.arm()?;
        Ok(signal)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if self.pending {
            unsafe {
                let _ = CancelIoEx(self.handle(), Some(&*self.io));
                let mut ignored = 0;
                let _ = GetOverlappedResult(self.handle(), &*self.io, &mut ignored, true);
            }
        }
    }
}

fn header_opt<const N: usize>(path: &Path) -> ReadResult<Option<(FileId, [u8; N], u64)>> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(UNAVAILABLE),
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| UNAVAILABLE)?;
    let id = (info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow);
    let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    let mut bytes = [0; N];
    let n = size.min(N as u64) as usize;
    file.read_exact(&mut bytes[..n]).map_err(|_| UNAVAILABLE)?;
    Ok(Some((id, bytes, size)))
}

// Single pass: fingerprint + SQLite header/WAL sidecar check so read-only open never creates sidecars.
fn probe_files(dir: &Path) -> ReadResult<Fingerprint> {
    let (file, db, size) = header_opt::<100>(&dir.join(DB))?.ok_or("等待通知库")?;
    if size < 20 || &db[..16] != b"SQLite format 3\0" { return Err(UNAVAILABLE); }
    let wal = header_opt::<32>(&dir.join(WAL))?.map(|(_, b, s)| (b, s));
    let shm = header_opt::<48>(&dir.join(SHM))?.map(|(_, b, _)| b);
    match (db[18], db[19]) {
        (2, 2) if wal.is_none() || shm.is_none() => return Err(NO_WAL),
        (1, 1) | (2, 2) => {}
        _ => return Err(UNAVAILABLE),
    }
    Ok(Fingerprint { file, db, wal, shm })
}

struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) { unsafe { let _ = FreeLibrary(self.0); } }
}

type Ptr = *mut c_void;
type Close = unsafe extern "system" fn(Ptr) -> i32;
type Open = unsafe extern "system" fn(*const c_char, *mut Ptr, i32, *const c_char) -> i32;
type Prepare = unsafe extern "system" fn(Ptr, *const c_char, i32, *mut Ptr, *mut *const c_char) -> i32;
type Number = unsafe extern "system" fn(Ptr, i32) -> i64;
type Blob = unsafe extern "system" fn(Ptr, i32) -> *const u8;
type Bytes = unsafe extern "system" fn(Ptr, i32) -> i32;

struct Cursor(Ptr, Close);
impl Drop for Cursor {
    fn drop(&mut self) {
        if !self.0.is_null() { unsafe { (self.1)(self.0); } }
    }
}

struct Sqlite {
    _lib: Library,
    open: Open,
    close: Close,
    prepare: Prepare,
    step: Close,
    finalize: Close,
    number: Number,
    blob: Blob,
    bytes: Bytes,
}

impl Sqlite {
    fn load() -> Option<Self> {
        let mut path = [0u16; 512];
        let len = unsafe { GetSystemDirectoryW(Some(&mut path)) } as usize;
        if len == 0 || len >= path.len() { return None; }
        let mut full = path[..len].to_vec();
        full.extend("\\winsqlite3.dll\0".encode_utf16());
        let lib = Library(unsafe {
            LoadLibraryExW(PCWSTR(full.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?
        });
        macro_rules! symbol {
            ($name:literal,$ty:ty) => {{
                let name = PCSTR(concat!("sqlite3_", $name, "\0").as_ptr());
                let proc = unsafe { GetProcAddress(lib.0, name)? };
                unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(proc) }
            }};
        }
        let version = symbol!("libversion_number", unsafe extern "system" fn() -> i32);
        if unsafe { version() } < 3_022_000 { return None; }
        Some(Self {
            open: symbol!("open_v2", Open), close: symbol!("close", Close),
            prepare: symbol!("prepare_v2", Prepare), step: symbol!("step", Close),
            finalize: symbol!("finalize", Close), number: symbol!("column_int64", Number),
            blob: symbol!("column_blob", Blob), bytes: symbol!("column_bytes", Bytes), _lib: lib,
        })
    }

    fn text(&self, stmt: Ptr, i: i32, limit: usize) -> Option<String> {
        let p = unsafe { (self.blob)(stmt, i) };
        let n = unsafe { (self.bytes)(stmt, i) } as usize;
        if p.is_null() || n == 0 || n > limit { return None; }
        let bytes = unsafe { std::slice::from_raw_parts(p, n) };
        if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(b"<\0") {
            if n % 2 != 0 { return None; }
            let words = bytes.chunks_exact(2).map(|w| u16::from_le_bytes([w[0], w[1]]));
            char::decode_utf16(words).collect::<std::result::Result<String, _>>().ok()
        } else {
            std::str::from_utf8(bytes).ok().map(str::to_owned)
        }
    }

    #[cfg(test)]
    fn read(&self, dir: &Path, file: FileId, base: &mut Baseline, show: bool) -> ReadResult<Vec<Toast>> {
        self.read_for(dir, file, base, Policy { general: true, details: show, mail: false })
    }

    fn read_for(&self, dir: &Path, file: FileId, base: &mut Baseline, policy: Policy) -> ReadResult<Vec<Toast>> {
        let show = (policy.general && policy.details || policy.mail) && base.file == Some(file);
        let path = CString::new(dir.join(DB).to_str().ok_or(UNAVAILABLE)?).map_err(|_| UNAVAILABLE)?;
        const SQLITE_OPEN_READONLY: i32 = 1;
        let mut db = Cursor(null_mut(), self.close);
        let rc = unsafe { (self.open)(path.as_ptr(), &mut db.0, SQLITE_OPEN_READONLY, null()) };
        if rc != 0 { return Err(sql_error(rc)); }

        let query = if show {
            "SELECT n.Id,h.PrimaryId,n.ArrivalTime,n.HandlerId, \
             CASE WHEN length(n.Payload)<=65536 THEN n.Payload END \
             FROM Notification n JOIN NotificationHandler h ON h.RecordId=n.HandlerId \
             WHERE LOWER(n.Type)='toast' ORDER BY n.ArrivalTime DESC,n.Id DESC,n.HandlerId DESC LIMIT 30\0"
        } else {
            "SELECT n.Id,h.PrimaryId,n.ArrivalTime,n.HandlerId \
             FROM Notification n JOIN NotificationHandler h ON h.RecordId=n.HandlerId \
             WHERE LOWER(n.Type)='toast' ORDER BY n.ArrivalTime DESC,n.Id DESC,n.HandlerId DESC LIMIT 30\0"
        };
        let mut stmt = Cursor(null_mut(), self.finalize);
        let rc = unsafe { (self.prepare)(db.0, query.as_ptr().cast(), -1, &mut stmt.0, null_mut()) };
        if rc != 0 { return Err(sql_error(rc)); }
        let mut data = Vec::new();
        loop {
            match unsafe { (self.step)(stmt.0) } {
                101 => break,
                100 => {
                    let key = unsafe { Key {
                        id: (self.number)(stmt.0, 0), stamp: (self.number)(stmt.0, 2),
                        handler: (self.number)(stmt.0, 3),
                    } };
                    let Some(source) = self.text(stmt.0, 1, 1024) else { continue; };
                    let app = app_label(&source);
                    if app.is_empty() || key.stamp <= 0 { continue; }
                    let target = super::Target::from_handler(source);
                    let email = policy.mail && target.as_ref().and_then(crate::mail::client).is_some();
                    let body = if show && Some(key) > base.newest && (email || policy.general && policy.details) {
                        self.text(stmt.0, 4, 65536)
                    } else { None };
                    data.push(Toast { key, app, body, target, code: None });
                }
                rc => return Err(sql_error(rc)),
            }
        }
        drop(stmt);
        drop(db);
        let mut rows = base.finish(file, data);
        // One reader, two independent permissions. Never enqueue mail text in
        // the general history when it has been routed to the expiring inbox.
        rows.retain_mut(|row| {
            let text = row.body.take().as_deref().and_then(toast_text);
            if policy.mail {
                if let (Some(target), Some(text)) = (row.target.as_ref(), text.as_deref()) {
                    row.code = crate::mail::toast(target, text, row.key.stamp, row.key.id, row.key.handler);
                }
            }
            if row.code.is_some() { return true; }
            if policy.general && policy.details { row.body = text; }
            policy.general
        });
        Ok(rows)
    }
}

fn sql_error(rc: i32) -> &'static str {
    match rc & 255 {
        5 | 6 => BUSY,
        1 => "通知库结构不兼容",
        _ => UNAVAILABLE,
    }
}

fn clean(s: &str, limit: usize) -> String {
    s.trim().chars().filter(|c| !c.is_control() && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(limit).collect()
}

fn app_label(source: &str) -> String {
    let tail = source.rsplit(['/', '\\']).next().unwrap_or(source);
    clean(tail.split('!').next().unwrap_or(tail), 64)
}

fn toast_text(xml: &str) -> Option<String> {
    if xml.len() > 65536 || xml.contains("<!") { return None; }
    let mut rest = xml;
    let mut lines = Vec::new();
    for _ in 0..64 {
        let Some((_, tail)) = rest.split_once("<text") else { break; };
        rest = tail;
        if !tail.starts_with('>') && !tail.starts_with(char::is_whitespace) { continue; }
        let (_, start) = tail.split_once('>')?;
        let (body, next) = start.split_once("</text>")?;
        if body.contains('<') { return None; }
        let text = clean(&entities(body)?, 160);
        if !text.is_empty() { lines.push(text); }
        if lines.len() == 3 { break; }
        rest = next;
    }
    let value = clean(&lines.join(" · "), 220);
    (!value.is_empty()).then_some(value)
}

fn entities(mut input: &str) -> Option<String> {
    let mut out = String::new();
    let mut budget = 512;
    while let Some((prefix, tail)) = input.split_once('&') {
        if budget == 0 { return None; }
        budget -= 1;
        out.push_str(prefix);
        let (key, rest) = tail.split_once(';')?;
        if key.len() > 10 { return None; }
        let ch = match key {
            "amp" => '&', "lt" => '<', "gt" => '>', "quot" => '"', "apos" => '\'',
            _ => {
                let code = if let Some(hex) = key.strip_prefix("#x") {
                    u32::from_str_radix(hex, 16).ok()?
                } else {
                    key.strip_prefix('#')?.parse::<u32>().ok()?
                };
                char::from_u32(code)?
            }
        };
        out.push(ch);
        input = rest;
    }
    out.push_str(input);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> std::io::Result<Self> {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!("cattleya-wpn-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir(&dir)?;
            Ok(Self(dir))
        }
        fn create(&self, sql: &Sqlite) -> Cursor {
            let Ok(name) = CString::new(self.0.join(DB).to_string_lossy().as_bytes()) else { panic!("path") };
            let mut writer = Cursor(null_mut(), sql.close);
            assert_eq!(unsafe { (sql.open)(name.as_ptr(), &mut writer.0, 2 | 4, null()) }, 0);
            exec(sql, &writer, "CREATE TABLE NotificationHandler(RecordId INTEGER PRIMARY KEY, PrimaryId TEXT)");
            exec(sql, &writer, "INSERT INTO NotificationHandler VALUES(1,'Demo!App')");
            exec(sql, &writer, "CREATE TABLE Notification(Id INTEGER PRIMARY KEY, HandlerId, ArrivalTime, Type, Payload)");
            exec(sql, &writer, "INSERT INTO Notification VALUES(1,1,100,'toast','<text>old</text>')");
            writer
        }
    }
    impl Drop for Scratch { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    fn exec(sql: &Sqlite, writer: &Cursor, query: &str) {
        let Ok(query) = CString::new(query) else { panic!("sql") };
        let mut stmt = Cursor(null_mut(), sql.finalize);
        assert_eq!(unsafe { (sql.prepare)(writer.0, query.as_ptr(), -1, &mut stmt.0, null_mut()) }, 0);
        let mut code = unsafe { (sql.step)(stmt.0) };
        while code == 100 { code = unsafe { (sql.step)(stmt.0) }; }
        assert_eq!(code, 101);
    }

    #[test]
    fn transient_failures_retry_even_if_file_headers_do_not_change() {
        let now = Instant::now();
        let fp = Fingerprint { file: (1, 2, 3), db: [0; 100], wal: None, shm: None };
        let changed = Fingerprint { file: (1, 2, 4), ..fp };
        let mut probe = Probe::default();
        assert!(probe.needs_read(&fp, now));
        for n in 0..3 {
            let attempt = now + RETRY_INTERVAL * n;
            probe.finish(fp, true, attempt);
            assert!(!probe.needs_read(&fp, attempt));
            assert!(probe.needs_read(&changed, attempt));
            assert!(probe.needs_read(&fp, attempt + RETRY_INTERVAL));
        }
        probe.finish(fp, false, now + RETRY_INTERVAL * 3);
        assert!(!probe.needs_read(&fp, now + RETRY_INTERVAL * 4));
    }

    #[test]
    fn sqlite_read_watermark_private_mode_and_wal() -> TestResult {
        let tmp = Scratch::new()?;
        assert!(matches!(probe_files(&tmp.0), Err("等待通知库")));
        let sql = Sqlite::load().ok_or("winsqlite3")?;
        let db = tmp.create(&sql);
        exec(&sql, &db, "PRAGMA journal_mode=WAL");
        exec(&sql, &db, "INSERT INTO Notification VALUES(2,1,101,'toast','<text>old</text>')");
        let fp = probe_files(&tmp.0)?;
        let mut base = Baseline::default();
        assert!(sql.read(&tmp.0, fp.file, &mut base, true)?.is_empty());
        exec(&sql, &db, "INSERT INTO Notification VALUES(3,1,102,'ToAsT','<toast><text>测试 &amp; OK</text></toast>')");
        let rows = sql.read(&tmp.0, fp.file, &mut base, true)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].app, "Demo");
        assert_eq!(rows[0].body.as_deref(), Some("测试 & OK"));
        exec(&sql, &db, "INSERT INTO Notification VALUES(4,1,103,'TOAST','<text>private</text>')");
        let private = sql.read(&tmp.0, fp.file, &mut base, false)?;
        assert_eq!(private.len(), 1);
        assert!(private[0].body.is_none());
        assert_eq!(private[0].target, Some(crate::notifications::Target::App("Demo!App".into())));
        assert!(sql.read(&tmp.0, fp.file, &mut base, true)?.is_empty());
        drop(db);
        assert!(matches!(probe_files(&tmp.0), Err(NO_WAL)));
        assert!(!tmp.0.join(WAL).exists() && !tmp.0.join(SHM).exists());
        Ok(())
    }

    #[test]
    fn mail_permission_routes_only_new_mail_and_never_forwards_codes_as_general_text() -> TestResult {
        let tmp = Scratch::new()?;
        let sql = Sqlite::load().ok_or("winsqlite3")?;
        let db = tmp.create(&sql);
        exec(&sql, &db, "PRAGMA journal_mode=WAL");
        exec(&sql, &db, "INSERT INTO NotificationHandler VALUES(2,'Microsoft.OutlookForWindows_8wekyb3d8bbwe!Microsoft.OutlookForWindows')");
        let insert = |id, handler, text: &str| exec(&sql, &db, &format!(
            "INSERT INTO Notification VALUES({id},{handler},133000000000000000+{id},'toast','<toast><text>{text}</text></toast>')"));
        insert(2, 2, "验证码 100002");
        let file = probe_files(&tmp.0)?.file;
        let mut base = Baseline::default();
        let only_mail = Policy { general: false, details: false, mail: true };
        assert!(sql.read_for(&tmp.0, file, &mut base, only_mail)?.is_empty());
        insert(3, 1, "验证码 100003");
        insert(4, 2, "普通邮件");
        insert(5, 2, "验证码 100005");
        let rows = sql.read_for(&tmp.0, file, &mut base, only_mail)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key.id, 5);
        assert!(rows[0].code.is_some() && rows[0].body.is_none());
        assert!(sql.read_for(&tmp.0, file, &mut base, only_mail)?.is_empty());

        insert(6, 2, "普通邮件");
        insert(7, 2, "Your verification code is 100007");
        let both = Policy { general: true, details: true, mail: true };
        let rows = sql.read_for(&tmp.0, file, &mut base, both)?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].body.as_deref(), Some("普通邮件"));
        assert!(rows[0].code.is_none());
        assert!(rows[1].code.is_some() && rows[1].body.is_none());

        insert(8, 2, "验证码 100008");
        let private = Policy { general: true, details: false, mail: false };
        let rows = sql.read_for(&tmp.0, file, &mut base, private)?;
        assert_eq!(rows.len(), 1);
        assert!(rows[0].code.is_none() && rows[0].body.is_none());
        Ok(())
    }

    #[test]
    fn system_alerts_share_bounded_history_and_respect_generation() -> TestResult {
        use crate::notifications::{Event as Message, Notifications};
        let mut engine = Notifications::default();
        for i in 0..LIMIT { engine.push(format!("local {i}"), None, None); }
        let update = Update { status: READY, rows: vec![Toast {
            key: Key { id: 1, handler: 1, stamp: 100 }, app: "Demo".into(), body: None, target: None, code: None,
        }] };
        engine.database = Some(Reader {
            generation: 2, stop: Arc::new(Event::new(true)?), worker: None,
            pending: Arc::new(Mutex::new(Some(update))),
        });
        assert!(!engine.receive(Message::Wpn(1)));
        assert!(engine.receive(Message::Wpn(2)));
        assert_eq!(engine.snapshot().rows.len(), LIMIT);
        assert_eq!(engine.snapshot().rows[0].app, "系统 · Demo");
        engine.clear_and_shrink();
        assert_eq!(engine.snapshot().rows.capacity(), 0);
        Ok(())
    }

    #[test]
    fn toast_xml_and_directory_filter_handle_untrusted_input() {
        let data = r#"<toast><visual><binding><text id="1">A &amp; B &lt;3 &quot;&#x4E2D;&#25991;&quot;</text><text>it&apos;s &amp;lt;</text></binding></visual></toast>"#;
        assert_eq!(toast_text(data).as_deref(), Some("A & B <3 \"中文\" · it's &lt;"));
        for bad in ["<text>missing", "<text>&unknown;</text>", "<!DOCTYPE x><text>a</text>", "<text><x/></text>"] {
            assert!(toast_text(bad).is_none());
        }
        assert_eq!(toast_text("<text>a\u{202e}b</text>").as_deref(), Some("ab"));
        assert_eq!(hint(&[], 0), Hint::Reset);
        let mut record = [0u32; 32];
        record[1] = 3;
        record[2] = DB.len() as u32 * 2;
        for (i, c) in DB.encode_utf16().enumerate() { record[3 + i / 2] |= (c as u32) << (16 * (i % 2)); }
        assert_eq!(hint(&record, 12 + DB.len() * 2), Hint::Dirty);
        record[1] = 5;
        assert_eq!(hint(&record, 12 + DB.len() * 2), Hint::Reset);
    }
}
