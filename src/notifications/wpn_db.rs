//! Optional, local-only mirror of newly arrived Toasts for the current user.
//! This is a private Windows schema, not a supported notification API. Only
//! the explicit experiment switch starts this worker. Failure leaves the two
//! regular sources alone. No subscription, elevation, copy or log of content.
use super::{LIMIT, WM_WPN_READY};
use std::ffi::{c_char, c_void, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::windows::{
    ffi::OsStringExt,
    fs::{MetadataExt, OpenOptionsExt},
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::{
    core::{Error, HRESULT, PCSTR, PCWSTR, Result},
    Win32::{
        Foundation::{FreeLibrary, E_FAIL, HANDLE, HMODULE, HWND, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM},
        Storage::FileSystem::{
            GetDriveTypeW, GetFileInformationByHandle, ReadDirectoryChangesW,
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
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
const DB: &str = "wpndatabase.db";
const WAL: &str = "wpndatabase.db-wal";
const SHM: &str = "wpndatabase.db-shm";
const UNAVAILABLE: &str = "通知库不可用";
const UNSAFE_PATH: &str = "通知库路径不安全";
const BUSY: &str = "通知库暂忙";
const NO_WAL: &str = "等待系统 WAL/SHM";
const READY: &str = "通知库已连接";
const WATCH_FAILED: &str = "通知库监听失败";
type ReadResult<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    stamp: i64,
    id: i64,
    handler: i64,
}

pub(super) struct Toast {
    key: Key,
    pub(super) app: String,
    pub(super) body: Option<String>,
}

// The OS row id is not a local UI ID. The arrival timestamp also distinguishes
// replacements. Keep only a watermark, so deleting or clearing rows never
// replays older items exposed at the back of the limited query.
type FileId = (u32, u32, u32);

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
    pub(super) fn start(hwnd: HWND, generation: usize, show: bool) -> Option<Self> {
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
                if let Err(status) = directory_path().and_then(|dir| monitor(&dir, &cancel, show, &post)) {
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
    // Use the shell's current-user folder, never a configurable or inherited path.
    let raw = unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None) }
        .map_err(|_| UNAVAILABLE)?;
    let base = PathBuf::from(OsString::from_wide(unsafe { raw.as_wide() }));
    unsafe { CoTaskMemFree(Some(raw.0.cast())) };
    let Some(Component::Prefix(prefix)) = base.components().next() else { return Err(UNSAFE_PATH); };
    let Prefix::Disk(letter) = prefix.kind() else { return Err(UNSAFE_PATH); };
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    if !base.is_absolute() || unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != 3 { // DRIVE_FIXED
        return Err(UNSAFE_PATH);
    }
    Ok(base.join(r"Microsoft\Windows\Notifications"))
}

fn check_directory(dir: &Path) -> ReadResult<()> {
    for part in dir.ancestors() {
        let meta = fs::symlink_metadata(part).map_err(|_| UNAVAILABLE)?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(UNSAFE_PATH);
        }
    }
    Ok(())
}

// Capture before the snapshot: a commit racing the query must remain visible
// to the next probe. The first 48 SHM bytes cover iChange/mxFrame, not the
// read marks touched by a reader. Only this worker retains the fingerprint.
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
    Retry(Fingerprint),
}

impl Probe {
    fn needs_read(&self, current: &Fingerprint) -> bool {
        !matches!(self, Self::Settled(previous) if previous == current)
    }

    fn finish(&mut self, current: Fingerprint, transient: bool) {
        // A busy writer may outlast the short retries. Defer once per change;
        // a persistently locked or incompatible DB must not become a SQL poll.
        *self = if transient && !matches!(self, Self::Retry(prior) if *prior == current) {
            Self::Retry(current)
        } else {
            Self::Settled(current)
        };
    }
}

fn monitor(dir: &Path, stop: &Event, show: bool, post: impl Fn(Update)) -> ReadResult<()> {
    check_directory(dir)?;
    let watch = Watch::open(dir).map_err(|_| WATCH_FAILED)?;
    monitor_with_watch(dir, watch, stop, show, post)
}

fn monitor_with_watch(
    dir: &Path, mut watch: Watch, stop: &Event, show: bool, post: impl Fn(Update),
) -> ReadResult<()> {
    let mut base = Baseline::default();
    let mut probe = Probe::default();
    let mut last_status = "";
    let mut dirty = false;
    loop {
        if wait(stop, None, 0) == Wake::Stop { return Ok(()); }
        let result = match fingerprint(dir) {
            Ok(before) if dirty || probe.needs_read(&before) => {
                if wait(stop, None, 0) == Wake::Stop { return Ok(()); }
                let sql = Sqlite::load().ok_or("系统 SQLite 不可用")?;
                let mut rows = sql.read(dir, &mut base, show);
                for _ in 0..2 {
                    if !matches!(rows, Err(BUSY)) { break; }
                    if wait(stop, None, 40) == Wake::Stop { return Ok(()); }
                    rows = sql.read(dir, &mut base, show);
                }
                probe.finish(before, matches!(rows, Err(BUSY | UNAVAILABLE)));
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

        // Unrelated directory activity cannot postpone the fallback forever.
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

// FILE_NOTIFY_INFORMATION is a linked sequence of DWORD-aligned records.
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
        if name.eq_ignore_ascii_case(DB) && record[1] != 3 { // not FILE_ACTION_MODIFIED: new baseline
            return Hint::Reset;
        }
        if name.eq_ignore_ascii_case(DB) || name.eq_ignore_ascii_case(WAL) {
            found = Hint::Dirty;
        }
        if next == 0 { return found; }
        if next % 4 != 0 || next < 12 + len || next > bytes - offset { return Hint::Reset; }
        offset += next;
    }
}

struct Watch {
    dir: File,
    event: Event,
    // Addresses remain stable if Watch itself moves.
    io: Box<OVERLAPPED>,
    buffer: Box<[u32; 4096]>,
    pending: bool,
}

impl Watch {
    fn open(path: &Path) -> Result<Self> {
        let dir = OpenOptions::new().read(true).access_mode(FILE_LIST_DIRECTORY.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OVERLAPPED.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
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
            Err(e) if e.code() == HRESULT::from_win32(1022) => Hint::Reset, // ERROR_NOTIFY_ENUM_DIR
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
                // ERROR_NOT_FOUND means the operation may have raced cancellation.
                // Either way wait for terminal completion before freeing buffers.
                let _ = GetOverlappedResult(self.handle(), &*self.io, &mut ignored, true);
            }
        }
    }
}

fn regular(attrs: u32, file: bool) -> bool {
    file && attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
}

fn present(path: &Path) -> ReadResult<bool> {
    match fs::symlink_metadata(path) {
        Ok(info) if regular(info.file_attributes(), info.is_file()) => Ok(true),
        Ok(_) => Err(UNSAFE_PATH),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err(UNAVAILABLE),
    }
}

// All inputs are direct children of the checked directory. Do not follow
// reparse points, request write access or keep file handles between probes.
fn header<const N: usize>(path: &Path) -> ReadResult<(FileId, [u8; N], u64)> {
    let mut file = OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path).map_err(|_| UNAVAILABLE)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| UNAVAILABLE)?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 { return Err(UNSAFE_PATH); }
    let id = (info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow);
    let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    let mut bytes = [0; N];
    // A checkpoint can truncate the WAL to zero bytes.
    let n = size.min(N as u64) as usize;
    file.read_exact(&mut bytes[..n]).map_err(|_| UNAVAILABLE)?;
    Ok((id, bytes, size))
}

fn fingerprint(dir: &Path) -> ReadResult<Fingerprint> {
    check_directory(dir)?;
    if !present(&dir.join(DB))? { return Err("等待通知库"); }
    let (file, db, _) = header(&dir.join(DB))?;
    let wal = if present(&dir.join(WAL))? {
        let (_, bytes, size) = header(&dir.join(WAL))?;
        Some((bytes, size))
    } else { None };
    let shm = if present(&dir.join(SHM))? {
        Some(header(&dir.join(SHM))?.1)
    } else { None };
    Ok(Fingerprint { file, db, wal, shm })
}

// SQLite 3.22+: a read-only WAL connection may still create missing sidecars
// and use existing shared-memory read marks. Never request creation. An ordinary
// rollback database needs neither file. See sqlite.org/wal.html §5 and
// sqlite.org/fileformat2.html §1.3.3 (header offsets 18/19).
fn preflight(dir: &Path) -> ReadResult<FileId> {
    check_directory(dir)?;
    if !present(&dir.join(DB))? { return Err("等待通知库"); }
    let wal = present(&dir.join(WAL))?;
    let shm = present(&dir.join(SHM))?;
    present(&dir.join("wpndatabase.db-journal"))?;
    let (id, header, _) = header::<20>(&dir.join(DB))?;
    if &header[..16] != b"SQLite format 3\0" { return Err(UNAVAILABLE); }
    match (header[18], header[19]) {
        (2, 2) if !wal || !shm => return Err(NO_WAL),
        (1, 1) | (2, 2) => {}
        _ => return Err(UNAVAILABLE),
    }
    Ok(id)
}

// Keep DLL, connection and cursor alive in reverse destruction order.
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
            ($name:literal, $ty:ty) => {{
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

    fn read(&self, dir: &Path, base: &mut Baseline, show: bool) -> ReadResult<Vec<Toast>> {
        let file = preflight(dir)?;
        let show = show && base.file == Some(file);
        let path = dir.join(DB);
        let path = std::ffi::CString::new(path.to_str().ok_or(UNAVAILABLE)?).map_err(|_| UNAVAILABLE)?;
        const SQLITE_OPEN_READONLY: i32 = 1;
        let mut db = Cursor(null_mut(), self.close);
        let rc = unsafe { (self.open)(path.as_ptr(), &mut db.0, SQLITE_OPEN_READONLY, null()) };
        if rc != 0 { return Err(sql_error(rc)); }

        // No raw payload in the baseline or in private mode. No SQL from input,
        // busy handler, PRAGMA, schema migration, immutable or nolock override.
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
                101 => break, // SQLITE_DONE
                100 => {      // SQLITE_ROW
                    let key = unsafe { Key {
                        id: (self.number)(stmt.0, 0), stamp: (self.number)(stmt.0, 2),
                        handler: (self.number)(stmt.0, 3),
                    } };
                    let Some(source) = self.text(stmt.0, 1, 1024) else { continue; };
                    let app = app_label(&source);
                    if app.is_empty() || key.stamp <= 0 { continue; }
                    let body = if show && Some(key) > base.newest {
                        self.text(stmt.0, 4, 65536)
                    } else { None };
                    data.push(Toast { key, app, body });
                }
                rc => return Err(sql_error(rc)),
            }
        }
        drop(stmt);
        drop(db);
        let mut rows = base.finish(file, data);
        for row in &mut rows { row.body = row.body.as_deref().and_then(toast_text); }
        Ok(rows)
    }
}

fn sql_error(rc: i32) -> &'static str {
    match rc & 255 {
        5 | 6 => BUSY, // SQLITE_BUSY / SQLITE_LOCKED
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

// Text-only subset: never resolve DTDs, custom entities, actions or URLs.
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
    use std::sync::{atomic::{AtomicUsize, Ordering}, mpsc};

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    // Only a fresh test directory is writable. No real notification path,
    // package identity or system-wide Toast is needed by the test suite.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> std::io::Result<Self> {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("cattleya-wpn-{}-{seq}", std::process::id()));
            fs::create_dir(&dir)?;
            Ok(Self(dir))
        }

        fn create(&self, sql: &Sqlite) -> Cursor {
            let db = self.0.join(DB);
            assert!(!db.exists());
            let Ok(name) = std::ffi::CString::new(db.to_string_lossy().as_bytes()) else { panic!("path") };
            let mut writer = Cursor(null_mut(), sql.close);
            assert_eq!(unsafe { (sql.open)(name.as_ptr(), &mut writer.0, 2 | 4, null()) }, 0);
            exec(sql, &writer, "CREATE TABLE NotificationHandler(RecordId INTEGER PRIMARY KEY, PrimaryId TEXT)");
            exec(sql, &writer, "INSERT INTO NotificationHandler VALUES(1,'Demo!App')");
            exec(sql, &writer, "CREATE TABLE Notification(Id INTEGER PRIMARY KEY, HandlerId, ArrivalTime, Type, Payload)");
            exec(sql, &writer, "INSERT INTO Notification VALUES(1,1,100,'toast','<text>old</text>')");
            writer
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    fn exec(sql: &Sqlite, writer: &Cursor, query: &str) {
        let Ok(query) = std::ffi::CString::new(query) else { panic!("test SQL") };
        let mut stmt = Cursor(null_mut(), sql.finalize);
        assert_eq!(unsafe { (sql.prepare)(writer.0, query.as_ptr(), -1, &mut stmt.0, null_mut()) }, 0);
        let mut code = unsafe { (sql.step)(stmt.0) };
        while code == 100 { code = unsafe { (sql.step)(stmt.0) }; }
        assert_eq!(code, 101);
    }

    #[test]
    fn probe_detects_header_only_changes_but_not_read_marks_or_idle_ticks() -> TestResult {
        let tmp = Scratch::new()?;
        let sample = || fingerprint(&tmp.0);
        let mut db = [0; 100];
        let mut wal = [0; 64];
        let mut shm = [0; 160];
        fs::write(tmp.0.join(DB), db)?;
        fs::write(tmp.0.join(WAL), wal)?;
        fs::write(tmp.0.join(SHM), shm)?;
        let mut probe = Probe::default();
        assert!(probe.needs_read(&sample()?));
        probe.finish(sample()?, false);
        assert!(!probe.needs_read(&sample()?));

        shm[105] = 1; // A reader mark lies beyond the first WAL-index header.
        fs::write(tmp.0.join(SHM), shm)?;
        assert!(!probe.needs_read(&sample()?));
        shm[8] = 1;
        fs::write(tmp.0.join(SHM), shm)?;
        assert!(probe.needs_read(&sample()?));
        probe.finish(sample()?, false);
        assert!(!probe.needs_read(&sample()?));

        wal[31] = 2;
        fs::write(tmp.0.join(WAL), wal)?;
        assert!(probe.needs_read(&sample()?));
        probe.finish(sample()?, false);
        fs::write(tmp.0.join(WAL), &wal[..48])?;
        assert!(probe.needs_read(&sample()?));
        let before = sample()?;
        db[27] = 3; // A commit after the sample cannot be acknowledged by mistake.
        fs::write(tmp.0.join(DB), db)?;
        probe.finish(before, false);
        assert!(probe.needs_read(&sample()?));
        probe.finish(sample()?, true);
        assert!(probe.needs_read(&sample()?));
        probe.finish(sample()?, true);
        assert!(!probe.needs_read(&sample()?));
        fs::write(tmp.0.join(WAL), [])?;
        assert!(probe.needs_read(&sample()?));
        Ok(())
    }

    #[test]
    fn mixed_case_toasts_use_arrival_order_before_limiting_both_queries() -> TestResult {
        let tmp = Scratch::new()?;
        let sql = Sqlite::load().ok_or("winsqlite3")?;
        let db = tmp.create(&sql);
        exec(&sql, &db, "WITH RECURSIVE seq(n) AS (SELECT 10 UNION ALL SELECT n+1 FROM seq WHERE n<45)
             INSERT INTO Notification SELECT n,1,n,'toast',NULL FROM seq");
        let mut base = Baseline::default();
        assert!(sql.read(&tmp.0, &mut base, true)?.is_empty());
        assert_eq!(base.newest.map(|k| k.id), Some(1));
        exec(&sql, &db, "INSERT INTO Notification VALUES(2,1,101,'ToAsT','<text>new</text>')");
        let fresh = sql.read(&tmp.0, &mut base, true)?;
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].body.as_deref(), Some("new"));
        exec(&sql, &db, "INSERT INTO Notification VALUES(3,1,101,'TOAST','<text>private</text>')");
        let private = sql.read(&tmp.0, &mut base, false)?;
        assert_eq!(private.len(), 1);
        assert_eq!(private[0].key.id, 3);
        assert!(private[0].body.is_none());
        assert!(sql.read(&tmp.0, &mut base, true)?.is_empty());
        Ok(())
    }

    #[test]
    fn silent_watch_recovers_committed_wal_before_writer_closes() -> TestResult {
        let tmp = Scratch::new()?;
        let sql = Sqlite::load().ok_or("winsqlite3")?;
        let db = tmp.create(&sql);
        exec(&sql, &db, "PRAGMA journal_mode=WAL");
        exec(&sql, &db, "INSERT INTO Notification VALUES(2,1,101,'toast',NULL)");
        let stop = Arc::new(Event::new(true)?);
        let cancel = stop.clone();
        let dir = tmp.0.clone();
        let silent = dir.join("silent");
        fs::create_dir(&silent)?;
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            // No event from a sibling file can reach this watch. Exercise the
            // real timeout route regardless of the runner's NTFS flush timing.
            let Ok(watch) = Watch::open(&silent) else { panic!("test watch") };
            let result = monitor_with_watch(&dir, watch, &cancel, false, |u| { let _ = tx.send(u); });
            assert!(result.is_ok());
        });
        let reader = Reader { generation: 8, stop, worker: Some(worker), pending: Arc::new(Mutex::new(None)) };
        let baseline = rx.recv_timeout(Duration::from_secs(5))?;
        assert_eq!(baseline.status, READY);
        assert!(baseline.rows.is_empty());
        exec(&sql, &db, "INSERT INTO Notification VALUES(3,1,102,'Toast','<text>private</text>')");
        let update = rx.recv_timeout(Duration::from_secs(6))?;
        assert_eq!(update.status, READY);
        assert_eq!(update.rows.len(), 1);
        assert_eq!(update.rows[0].key.id, 3);
        assert!(update.rows[0].body.is_none());
        drop(reader);
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
        Ok(())
    }

    #[test]
    fn rollback_db_needs_no_sidecars_and_never_selects_hidden_payload() -> TestResult {
        let tmp = Scratch::new()?;
        let sql = Sqlite::load().ok_or("winsqlite3")?;
        let db = tmp.create(&sql);
        let mut base = Baseline::default();
        assert!(sql.read(&tmp.0, &mut base, true)?.is_empty());
        exec(&sql, &db, "DROP TABLE Notification");
        // A private-mode SELECT mentioning Payload, even in CASE, fails here.
        exec(&sql, &db, "CREATE TABLE Notification(Id INTEGER PRIMARY KEY, HandlerId, ArrivalTime, Type)");
        exec(&sql, &db, "INSERT INTO Notification VALUES (2,1,101,'tile'), (3,1,102,'toast')");
        let before = fs::read(tmp.0.join(DB))?;
        let result = sql.read(&tmp.0, &mut base, false)?;
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].app, "Demo");
        assert!(result[0].body.is_none());
        assert!(matches!(sql.read(&tmp.0, &mut base, true), Err("通知库结构不兼容")));
        assert_eq!(fs::read(tmp.0.join(DB))?, before);
        assert!(!tmp.0.join(WAL).exists() && !tmp.0.join(SHM).exists());
        exec(&sql, &db, "BEGIN EXCLUSIVE");
        assert!(matches!(sql.read(&tmp.0, &mut base, false), Err(BUSY)));
        exec(&sql, &db, "ROLLBACK");
        assert!(sql.read(&tmp.0, &mut base, false)?.is_empty());
        Ok(())
    }

    #[test]
    fn active_wal_reads_committed_toasts_and_missing_wal_never_creates_files() -> TestResult {
        let tmp = Scratch::new()?;
        let sql = Sqlite::load().ok_or("winsqlite3")?;
        let db = tmp.create(&sql);
        exec(&sql, &db, "PRAGMA journal_mode=WAL");
        exec(&sql, &db, "INSERT INTO Notification VALUES(2,1,101,'toast','<text>old too</text>')");
        assert!(tmp.0.join(WAL).exists() && tmp.0.join(SHM).exists());
        let mut base = Baseline::default();
        assert!(sql.read(&tmp.0, &mut base, true)?.is_empty());
        exec(&sql, &db, "INSERT INTO Notification VALUES(3,1,102,'toast','<toast><text>测试 &amp; OK</text></toast>')");
        let bytes = fs::read(tmp.0.join(WAL))?;
        let rows = sql.read(&tmp.0, &mut base, true)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].body.as_deref(), Some("测试 & OK"));
        assert!(sql.read(&tmp.0, &mut base, true)?.is_empty());
        assert_eq!(fs::read(tmp.0.join(WAL))?, bytes);
        drop(db);
        // Closing the last writer checkpoints the fixture. The file header
        // remains WAL-mode even though the sidecars are gone.
        assert!(!tmp.0.join(WAL).exists() && !tmp.0.join(SHM).exists());
        assert!(matches!(sql.read(&tmp.0, &mut base, true), Err(NO_WAL)));
        assert!(!tmp.0.join(WAL).exists() && !tmp.0.join(SHM).exists());
        Ok(())
    }

    #[test]
    fn unsafe_paths_and_incompatible_data_are_not_read() -> TestResult {
        let tmp = Scratch::new()?;
        assert!(!regular(FILE_ATTRIBUTE_REPARSE_POINT.0, true));
        assert!(!regular(0, false));
        assert!(regular(0, true));
        assert!(matches!(preflight(&tmp.0), Err("等待通知库")));
        fs::write(tmp.0.join(DB), [0; 20])?;
        assert!(matches!(preflight(&tmp.0), Err(UNAVAILABLE)));
        for file in [WAL, SHM, "wpndatabase.db-journal"] {
            fs::create_dir(tmp.0.join(file))?;
            assert!(matches!(preflight(&tmp.0), Err(UNSAFE_PATH)));
            fs::remove_dir(tmp.0.join(file))?;
        }
        Ok(())
    }

    #[test]
    fn watermark_deduplicates_per_source_and_resets_on_rotation_or_overflow() {
        let toast = |handler, id, stamp| Toast {
            key: Key { handler, id, stamp }, app: String::new(), body: None,
        };
        let mut base = Baseline::default();
        let file = (1, 2, 3);
        assert!(base.finish(file, vec![toast(1, 1, 5)]).is_empty());
        let rows = base.finish(file, vec![
            toast(1, 1, 6), toast(2, 1, 5), toast(2, 1, 5), toast(1, 1, 5),
        ]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].key.handler, 2);
        assert_eq!(rows[1].key.stamp, 6);
        assert!(base.finish(file, vec![toast(1, 1, 5)]).is_empty());
        assert!(base.finish(file, vec![toast(1, 1, 6)]).is_empty());
        assert!(base.finish((1, 2, 4), vec![toast(1, 3, 10)]).is_empty());
        base = Baseline::default();
        assert!(base.finish(file, vec![toast(1, 1, 1)]).is_empty());
        assert_eq!(base.finish(file, vec![toast(1, 1, 2)]).len(), 1);
    }

    #[test]
    fn isolated_worker_delivers_once_and_joins_while_watch_is_pending() -> TestResult {
        let tmp = Scratch::new()?;
        let sql = Sqlite::load().ok_or("winsqlite3")?;
        let db = tmp.create(&sql);
        let stop = Arc::new(Event::new(true)?);
        let cancel = stop.clone();
        let dir = tmp.0.clone();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let result = monitor(&dir, &cancel, true, |update| { let _ = tx.send(update); });
            assert!(result.is_ok());
        });
        let reader = Reader { generation: 7, stop, worker: Some(worker), pending: Arc::new(Mutex::new(None)) };
        let baseline = rx.recv_timeout(Duration::from_secs(5))?;
        assert_eq!(baseline.status, READY);
        assert!(baseline.rows.is_empty());
        exec(&sql, &db, "INSERT INTO Notification VALUES (2,1,111,'toast','<text>Test event</text>')");
        // Close the test writer to flush Windows' last-write notification.
        drop(db);
        let update = rx.recv_timeout(Duration::from_secs(5))?;
        assert_eq!(update.status, READY);
        assert_eq!(update.rows.len(), 1);
        assert_eq!(update.rows[0].body.as_deref(), Some("Test event"));
        *reader.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(update);
        assert!(reader.drain(6).is_none());
        reader.clear_pending();
        assert!(reader.drain(7).is_some_and(|u| u.rows.is_empty()));
        drop(reader);
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
        Ok(())
    }

    #[test]
    fn system_alerts_share_the_bounded_local_history_and_respect_generation() -> TestResult {
        use crate::notifications::{Event as Message, Notifications};
        let mut engine = Notifications::default();
        for i in 0..LIMIT { engine.push(format!("local {i}"), None, None); }
        let update = Update { status: READY, rows: vec![Toast {
            key: Key { id: 1, handler: 1, stamp: 100 }, app: "Demo".into(), body: None,
        }] };
        engine.database = Some(Reader {
            generation: 2, stop: Arc::new(Event::new(true)?), worker: None,
            pending: Arc::new(Mutex::new(Some(update))),
        });
        assert!(!engine.receive(Message::Wpn(1)));
        assert!(engine.receive(Message::Wpn(2)));
        assert!(!engine.receive(Message::Wpn(2)));
        assert_eq!(engine.snapshot().rows.len(), LIMIT);
        assert_eq!(engine.snapshot().rows[0].app, "系统 · Demo");
        assert!(engine.snapshot().rows[0].target.is_none());
        assert_eq!(engine.snapshot().rows[1].app, "local 29");
        engine.clear_and_shrink();
        assert_eq!(engine.snapshot().rows.capacity(), 0);
        assert!(engine.snapshot().db_status.is_empty());
        assert!(!engine.receive(Message::Wpn(2)));
        Ok(())
    }

    #[test]
    fn toast_xml_only_extracts_text_and_decodes_entities_once() {
        let data = r#"<toast launch="ignored"><visual><binding>
            <text id="1">A &amp; B &lt;3 &quot;&#x4E2D;&#25991;&quot;</text>
            <text>it&apos;s &amp;lt;</text></binding></visual><actions>
            <action content="ignore" /></actions></toast>"#;
        assert_eq!(toast_text(data).as_deref(), Some("A & B <3 \"中文\" · it's &lt;"));
        for invalid in [
            "<text>missing", "<text/>", "<text>&unknown;</text>", "<text>&#xD800;</text>",
            "<textured>abc</textured>", "<!DOCTYPE test><text>abc</text>",
            "<text><script>abc</script></text>",
        ] {
            assert!(toast_text(invalid).is_none());
        }
        assert!(toast_text(&"x".repeat(65537)).is_none());
        assert!(toast_text(&format!("<text>{}</text>", "&amp;".repeat(513))).is_none());
        assert_eq!(toast_text("<text>a\u{202e}b</text>").as_deref(), Some("ab"));
    }

    #[test]
    fn directory_filter_ignores_shm_and_detects_malformed_records() {
        for (s, expected) in [
            ("wpndatabase.db-shm", Hint::Ignore), ("misc.tmp", Hint::Ignore),
            ("wpndatabase.db-WAL", Hint::Dirty), (DB, Hint::Dirty),
        ] {
            let mut record = [0u32; 32];
            record[1] = 3;
            record[2] = s.len() as u32 * 2;
            for (i, c) in s.encode_utf16().enumerate() {
                record[3 + i / 2] |= (c as u32) << (16 * (i % 2));
            }
            let len = 12 + s.len() * 2;
            assert_eq!(hint(&record, len), expected);
            assert_eq!(hint(&record, len - 1), Hint::Reset);
            record[1] = 5;
            if s == DB { assert_eq!(hint(&record, len), Hint::Reset); }
        }
        assert_eq!(hint(&[], 0), Hint::Reset);
        assert_eq!(hint(&[u32::MAX, 0, 0], 12), Hint::Reset);
    }

    #[test]
    fn overlapped_close_cancel_and_normal_completion_in_isolated_directory() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("cattleya-watch-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let file = dir.join("wpndatabase.db-wal");
        for _ in 0..3 {
            let pending = Watch::open(&dir).map_err(std::io::Error::other)?;
            drop(pending);
        }
        let mut watch = Watch::open(&dir).map_err(std::io::Error::other)?;
        let stop = Event::new(true).map_err(std::io::Error::other)?;
        File::create(&file)?;
        assert!(wait(&stop, Some(&watch.event), 5000) == Wake::Change);
        assert_eq!(watch.consume().map_err(std::io::Error::other)?, Hint::Dirty);
        stop.signal();
        assert!(wait(&stop, Some(&watch.event), 0) == Wake::Stop);
        drop(watch);
        fs::remove_file(file)?;
        fs::remove_dir(dir)
    }
}
