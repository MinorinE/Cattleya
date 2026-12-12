//! User-authorized toast mirror. Notifications never leave process memory.
//! Only the UI initiates consent; callbacks merely wake an interruptible worker.
use std::collections::HashSet;
use std::ffi::{c_char, c_void, OsString};
use std::fs::{self, File, OpenOptions};
use std::os::windows::{
    ffi::OsStringExt,
    fs::{MetadataExt, OpenOptionsExt},
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::{
    core::{Error, HRESULT, PCSTR, PCWSTR, PWSTR, Result, RuntimeType},
    Foundation::{Collections::IVectorView, AsyncOperationCompletedHandler, EventRegistrationToken, IAsyncOperation, TypedEventHandler},
    UI::Notifications::{
        Management::{UserNotificationListener as Listener, UserNotificationListenerAccessStatus as Access},
        KnownNotificationBindings, NotificationKinds, UserNotification, UserNotificationChangedEventArgs,
    },
    Win32::{
        Foundation::{
            FreeLibrary, APPMODEL_ERROR_NO_PACKAGE, E_ABORT, E_FAIL, HANDLE, HMODULE,
            HWND, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
        },
        Storage::FileSystem::{
            ReadDirectoryChangesW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_FILE_NAME,
            FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
        },
        System::{
            Com::CoTaskMemFree,
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
            LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
            RemoteDesktop::{
                WTSActive, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW, WTSRegisterSessionNotification,
                WTSSessionInfoEx, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
                WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_UNLOCK,
            },
            SystemInformation::{GetLocalTime, GetSystemDirectoryW},
            Threading::{CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, INFINITE},
            WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED, RO_INIT_SINGLETHREADED},
        },
        UI::{
            Shell::{SHGetKnownFolderPath, FOLDERID_LocalAppData, KF_FLAG_DEFAULT},
            WindowsAndMessaging::{PostMessageW, WM_APP},
        },
    },
};

pub(crate) const WM_NOTIFICATIONS_READY: u32 = WM_APP + 10;
const LIMIT: usize = 30;
const DENIED: &str = "未获授权";
const UNAVAILABLE: &str = "通知不可用";
const MERGE: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) id: u64,
    pub(crate) app: String,
    pub(crate) time: String,
    pub(crate) body: Option<String>,
    pub(crate) count: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub(crate) rows: Vec<Entry>,
    pub(crate) status: &'static str,
    pub(crate) revision: u64,
}

// Toast IDs can be reused or collide across apps. Keep only identity data
// between passes, never a second cache of old notification bodies.
#[derive(Clone, Hash, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    stamp: i64,
    id: u32,
    source: String,
}

struct Toast {
    key: Key,
    app: String,
    body: Option<String>,
}

#[derive(Default)]
struct Baseline {
    seen: HashSet<Key>,
    newest: i64,
}

impl Baseline {
    fn diff(&mut self, mut data: Vec<Toast>, reset: bool) -> Vec<Toast> {
        data.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        let mut current = HashSet::with_capacity(data.len());
        // A limited snapshot can expose older rows after a deletion.
        let watermark = data.last().map_or(0, |n| n.key.stamp);
        data.retain(|row| {
            current.insert(row.key.clone()) && !reset &&
                row.key.stamp >= self.newest && !self.seen.contains(&row.key)
        });
        self.seen = current;
        self.newest = if reset { watermark } else { self.newest.max(watermark) };
        data
    }
}

#[derive(Default)]
struct Pending {
    status: Option<&'static str>,
    rows: Vec<Toast>,
    failed: bool,
    posted: bool,
}

struct Channel {
    target: isize,
    generation: AtomicUsize,
    authorized: AtomicBool,
    stop: Event,
    subscription: Mutex<Option<EventRegistrationToken>>,
    pending: Mutex<Pending>,
}

impl Channel {
    fn post(&self, status: Option<&'static str>, mut rows: Vec<Toast>, failed: bool) {
        let mut q = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let generation = self.generation.load(Ordering::Acquire);
        if generation == 0 { return; }
        if let Some(value) = status { q.status = Some(value); }
        if failed {
            q.failed = true;
            q.rows.clear();
        } else {
            q.rows.append(&mut rows);
            let excess = q.rows.len().saturating_sub(LIMIT);
            q.rows.drain(..excess);
        }
        if !q.posted {
            q.posted = unsafe {
                PostMessageW(HWND(self.target as _), WM_NOTIFICATIONS_READY, WPARAM(generation), LPARAM(0))
            }.is_ok();
        }
    }

    fn unsubscribe(&self, listener: &Listener) {
        let token = self.subscription.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(token) = token { let _ = listener.RemoveNotificationChanged(token); }
    }
}

struct Running {
    listener: Listener,
    channel: Arc<Channel>,
    worker: JoinHandle<()>,
    session_window: Option<HWND>,
    _ui: Apartment,
}

#[derive(Default)]
pub(crate) struct Notifications {
    running: Option<Running>,
    snapshot: Rc<Snapshot>,
    last: Option<(String, Instant)>,
}

impl Notifications {
    // Must run on the main window thread, never from an async callback.
    pub(crate) fn start(hwnd: HWND, show_body: bool, db_fallback: bool) -> Self {
        let mut engine = Self::default();
        let status = match launch(hwnd, show_body, db_fallback) {
            Ok(running) => {
                engine.running = Some(running);
                "等待授权"
            }
            Err(status) => status,
        };
        engine.snapshot = Rc::new(Snapshot { status, revision: 1, rows: Vec::new() });
        engine
    }

    // A frame may outlive a reentrant UI message. Share immutable snapshots
    // without holding a RefCell borrow or copying notification bodies per frame.
    pub(crate) fn snapshot(&self) -> Rc<Snapshot> { self.snapshot.clone() }

    // One query at arrival only. The window receives WM_WTSSESSION_CHANGE
    // during the display interval; without that subscription, fail closed.
    pub(crate) fn session_unlocked(&self) -> bool {
        if self.running.as_ref().and_then(|r| r.session_window).is_none() { return false; }
        let mut raw = PWSTR::null();
        let mut bytes = 0;
        unsafe {
            if WTSQuerySessionInformationW(WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION,
                WTSSessionInfoEx, &mut raw, &mut bytes).is_err() || raw.is_null() { return false; }
            let unlocked = bytes as usize >= std::mem::size_of::<WTSINFOEXW>() && {
                let info = &*raw.0.cast::<WTSINFOEXW>();
                info.Level == 1 && info.Data.WTSInfoExLevel1.SessionState == WTSActive
                    && info.Data.WTSInfoExLevel1.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32
            };
            WTSFreeMemory(raw.0.cast());
            unlocked
        }
    }

    // Windows may revoke access without a notification or an error. Recheck
    // at existing UI activation/unlock boundaries as well as before delivery.
    pub(crate) fn check_access(&mut self) -> bool {
        let Some(r) = self.running.as_ref() else { return false; };
        if !r.channel.authorized.load(Ordering::Acquire) { return false; }
        if allowed(&r.listener) { return true; }
        self.fail(DENIED);
        false
    }

    pub(crate) fn drain(&mut self, generation: usize) -> bool {
        let Some(r) = &self.running else { return false; };
        if generation != r.channel.generation.load(Ordering::Acquire) { return false; }
        let q = std::mem::take(&mut *r.channel.pending.lock().unwrap_or_else(|e| e.into_inner()));
        if q.failed {
            self.fail(q.status.unwrap_or(UNAVAILABLE));
            return false;
        }
        if !self.check_access() || !q.posted { return false; }
        let snapshot = Rc::make_mut(&mut self.snapshot);
        if let Some(status) = q.status { snapshot.status = status; }
        snapshot.revision = snapshot.revision.wrapping_add(1);
        let fresh = !q.rows.is_empty();
        let t = unsafe { GetLocalTime() };
        let time = format!("{:02}:{:02}", t.wHour, t.wMinute);
        let now = Instant::now();
        for n in q.rows { self.push(n, now, &time); }
        fresh
    }

    fn push(&mut self, n: Toast, now: Instant, time: &str) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let merge = self.last.as_ref().is_some_and(|(app, at)|
            *app == n.key.source && now.saturating_duration_since(*at) < MERGE);
        let rows = &mut Rc::make_mut(&mut self.snapshot).rows;
        if merge && !rows.is_empty() {
            let row = &mut rows[0];
            row.count = row.count.saturating_add(1);
            row.time = time.to_owned();
            row.body = n.body;
        } else {
            rows.insert(0, Entry {
                id: NEXT.fetch_add(1, Ordering::Relaxed), app: n.app, time: time.to_owned(),
                body: n.body, count: 1,
            });
            rows.truncate(LIMIT);
        }
        self.last = Some((n.key.source, now));
    }

    pub(crate) fn remove(&mut self, id: u64) {
        if let Some(i) = self.snapshot.rows.iter().position(|r| r.id == id) {
            let snapshot = Rc::make_mut(&mut self.snapshot);
            snapshot.rows.remove(i);
            if i == 0 { self.last = None; }
            snapshot.revision = snapshot.revision.wrapping_add(1);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.last = None;
        let revision = self.snapshot.revision.wrapping_add(1);
        if let Some(snapshot) = Rc::get_mut(&mut self.snapshot) {
            snapshot.rows.clear();
            snapshot.rows.shrink_to_fit();
            snapshot.revision = revision;
        } else {
            self.snapshot = Rc::new(Snapshot { rows: Vec::new(), revision, status: self.snapshot.status });
        }
    }

    fn fail(&mut self, status: &'static str) {
        self.clear_and_shrink();
        Rc::make_mut(&mut self.snapshot).status = status;
    }

    pub(crate) fn clear_and_shrink(&mut self) {
        if let Some(r) = self.running.take() {
            r.channel.generation.store(0, Ordering::Release);
            r.channel.unsubscribe(&r.listener);
            r.channel.stop.signal();
            let _ = r.worker.join();
            *r.channel.pending.lock().unwrap_or_else(|e| e.into_inner()) = Pending::default();
            if let Some(hwnd) = r.session_window {
                unsafe { let _ = WTSUnRegisterSessionNotification(hwnd); }
            }
        }
        self.clear();
        Rc::make_mut(&mut self.snapshot).status = "";
    }
}

impl Drop for Notifications {
    fn drop(&mut self) {
        if self.running.is_some() { self.clear_and_shrink(); }
    }
}

struct Apartment;

impl Apartment {
    fn init(ui: bool) -> Result<Self> {
        unsafe { RoInitialize(if ui { RO_INIT_SINGLETHREADED } else { RO_INIT_MULTITHREADED })?; }
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) { unsafe { RoUninitialize() }; }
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

// No blocking .get() while the user is considering a consent prompt. Late
// completions can only signal a weak event, never reference released state.
fn complete<T: RuntimeType + 'static>(op: IAsyncOperation<T>, stop: &Event) -> Result<T> {
    let done = Arc::new(Event::new(false)?);
    let weak = Arc::downgrade(&done);
    op.SetCompleted(&AsyncOperationCompletedHandler::<T>::new(move |_, _| {
        if let Some(signal) = weak.upgrade() { signal.signal(); }
        Ok(())
    }))?;
    if wait(stop, Some(&done), INFINITE) != Wake::Change {
        let _ = op.Cancel();
        return Err(Error::from_hresult(E_ABORT));
    }
    op.GetResults()
}

fn allowed(listener: &Listener) -> bool {
    matches!(listener.GetAccessStatus(), Ok(Access::Allowed))
}

fn launch(hwnd: HWND, show: bool, fallback: bool) -> std::result::Result<Running, &'static str> {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let ui = Apartment::init(true).map_err(|_| UNAVAILABLE)?;
    let listener = Listener::Current().map_err(|_| UNAVAILABLE)?;
    let request = listener.RequestAccessAsync().map_err(|_| DENIED)?;
    let channel = Arc::new(Channel {
        target: hwnd.0 as isize,
        generation: AtomicUsize::new(NEXT.fetch_add(1, Ordering::Relaxed)),
        authorized: AtomicBool::new(false), stop: Event::new(true).map_err(|_| UNAVAILABLE)?,
        subscription: Mutex::new(None), pending: Mutex::new(Pending::default()),
    });
    let bus = channel.clone();
    let api = listener.clone();
    let worker = thread::Builder::new().name("notifications".into()).spawn(move || {
        let Ok(_mta) = Apartment::init(false) else {
            bus.post(Some(UNAVAILABLE), vec![], true);
            return;
        };
        let result = capture(&api, &bus, request, show, fallback);
        bus.unsubscribe(&api);
        if let Err(status) = result { bus.post(Some(status), vec![], true); }
        drop(api);
    }).map_err(|_| UNAVAILABLE)?;
    let session_window = unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) }
        .ok().map(|_| hwnd);
    Ok(Running { listener, channel, worker, session_window, _ui: ui })
}

type CaptureResult = std::result::Result<(), &'static str>;

fn capture(api: &Listener, bus: &Channel, request: IAsyncOperation<Access>,
           show: bool, fallback: bool) -> CaptureResult {
    if !matches!(complete(request, &bus.stop), Ok(Access::Allowed)) || !allowed(api) {
        return Err(DENIED);
    }
    bus.authorized.store(true, Ordering::Release);
    let changed = Arc::new(Event::new(false).map_err(|_| UNAVAILABLE)?);
    let weak = Arc::downgrade(&changed);
    let handler = TypedEventHandler::<Listener, UserNotificationChangedEventArgs>::new(move |_, _| {
        if let Some(signal) = weak.upgrade() { signal.signal(); }
        Ok(())
    });
    // Probe the event and the enumeration independently. Subscribe before
    // the baseline, so an arriving notification also causes another pass.
    let subscribed = {
        let mut token = bus.subscription.lock().unwrap_or_else(|e| e.into_inner());
        if bus.generation.load(Ordering::Acquire) == 0 { return Ok(()); }
        *token = api.NotificationChanged(&handler).ok();
        token.is_some()
    };
    let first = enumerate(api, &bus.stop);
    if !allowed(api) { return Err(DENIED); }
    let mut base = Baseline::default();
    match first {
        Ok(view) if subscribed => {
            base.diff(read_view(view, false).map_err(|_| UNAVAILABLE)?, true);
            bus.post(Some("已连接"), vec![], false);
            while wait(&bus.stop, Some(&changed), INFINITE) == Wake::Change {
                let data = winrt(api, &bus.stop, show).map_err(|_| UNAVAILABLE)?;
                publish(api, bus, &mut base, data, false)?;
            }
            Ok(())
        }
        Ok(_) => directory(api, bus, show, false),
        Err(e) => {
            bus.unsubscribe(api);
            if !can_use_db(fallback, api.GetAccessStatus().ok(), e.code(), fallback && unpackaged()) {
                return Err("无法枚举通知");
            }
            directory(api, bus, show, true)
        }
    }
}

fn can_use_db(opted_in: bool, access: Option<Access>, error: HRESULT, no_package: bool) -> bool {
    // A generic E_ACCESSDENIED, missing broker or unknown consent is NOT
    // evidence that package identity was the only obstacle.
    opted_in && access == Some(Access::Allowed) && no_package &&
        error == HRESULT::from_win32(APPMODEL_ERROR_NO_PACKAGE.0)
}

fn unpackaged() -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentPackageFullName(length: *mut u32, name: *mut u16) -> i32;
    }
    let mut length = 0;
    unsafe { GetCurrentPackageFullName(&mut length, null_mut()) == APPMODEL_ERROR_NO_PACKAGE.0 as i32 }
}

fn publish(api: &Listener, bus: &Channel, base: &mut Baseline, data: Vec<Toast>,
           reset: bool) -> std::result::Result<bool, &'static str> {
    if !allowed(api) { return Err(DENIED); }
    let rows = base.diff(data, reset);
    let fresh = !rows.is_empty();
    if fresh { bus.post(None, rows, false); }
    Ok(fresh)
}

fn enumerate(api: &Listener, stop: &Event) -> Result<IVectorView<UserNotification>> {
    if !allowed(api) { return Err(Error::from_hresult(E_ABORT)); }
    let view = complete(api.GetNotificationsAsync(NotificationKinds::Toast)?, stop)?;
    if !allowed(api) { return Err(Error::from_hresult(E_ABORT)); }
    Ok(view)
}

fn winrt(api: &Listener, stop: &Event, show: bool) -> Result<Vec<Toast>> {
    read_view(enumerate(api, stop)?, show)
}

fn visible_body(show: bool, read: impl FnOnce() -> Option<String>) -> Option<String> {
    if show { read().filter(|s| !s.is_empty()) } else { None }
}

fn read_view(view: IVectorView<UserNotification>, show: bool) -> Result<Vec<Toast>> {
    let mut data = Vec::new();
    // Never interpret a partial enumeration as removals.
    let size = view.Size()?;
    if size > 4096 { return Err(Error::from_hresult(E_FAIL)); }
    for index in 0..size {
        let item = view.GetAt(index)?;
        let Ok(info) = item.AppInfo() else { continue; };
        let Ok(source) = info.AppUserModelId() else { continue; };
        let source = clean(&source.to_string_lossy(), 256);
        if source.is_empty() { continue; }
        let key = Key { source, id: item.Id()?, stamp: item.CreationTime()?.UniversalTime };
        let app = info.DisplayInfo().and_then(|d| d.DisplayName())
            .map(|s| clean(&s.to_string_lossy(), 64)).unwrap_or_default();
        let app = if app.is_empty() { app_label(&key.source) } else { app };
        data.push((key, app, index));
    }
    data.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    // Limit extraction even if another application floods Action Center.
    Ok(data.into_iter().take(LIMIT).map(|(key, app, index)| {
        let body = visible_body(show, || winrt_body(&view.GetAt(index).ok()?).ok());
        Toast { key, app, body }
    }).collect())
}

fn winrt_body(item: &UserNotification) -> Result<String> {
    let binding = item.Notification()?.Visual()?.GetBinding(&KnownNotificationBindings::ToastGeneric()?)?;
    let text = binding.GetTextElements()?;
    let mut lines = Vec::new();
    for i in 0..text.Size()?.min(3) {
        let line = clean(&text.GetAt(i)?.Text()?.to_string_lossy(), 160);
        if !line.is_empty() { lines.push(line); }
    }
    Ok(clean(&lines.join(" · "), 220))
}

fn clean(s: &str, limit: usize) -> String {
    s.trim().chars().filter(|c| !c.is_control() && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(limit).collect()
}

fn app_label(source: &str) -> String {
    let tail = source.rsplit(['/', '\\']).next().unwrap_or(source);
    clean(tail.split('!').next().unwrap_or(tail), 64)
}

const DB: &str = "wpndatabase.db";

fn directory_path() -> Option<PathBuf> {
    // Resolve the current user's known folder, not an environment override.
    let raw = unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None).ok()? };
    let mut dir = PathBuf::from(OsString::from_wide(unsafe { raw.as_wide() }));
    unsafe { CoTaskMemFree(Some(raw.0.cast())) };
    for part in ["Microsoft", "Windows", "Notifications"] {
        dir.push(part);
        let meta = fs::symlink_metadata(&dir).ok()?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 { return None; }
    }
    Some(dir)
}

fn directory(api: &Listener, bus: &Channel, show: bool, db: bool) -> CaptureResult {
    let path = directory_path().ok_or("目录不可用")?;
    let mut watch = Watch::open(&path).map_err(|_| "目录不可用")?;
    let mut base = Baseline::default();
    let sql = if db { Some(Sqlite::load().ok_or("系统组件不可用")?) } else { None };
    if !allowed(api) { return Err(DENIED); }
    let mut reset = true;
    if let Some(sql) = sql.as_ref() {
        if let Some(data) = sql.read(&path, false)? {
            publish(api, bus, &mut base, data, true)?;
            reset = false;
        }
        bus.post(Some("无包兼容实验"), vec![], false);
    } else {
        let first = winrt(api, &bus.stop, false).map_err(|_| UNAVAILABLE)?;
        publish(api, bus, &mut base, first, true)?;
        reset = false;
        bus.post(Some("目录触发"), vec![], false);
    }
    while wait(&bus.stop, Some(&watch.event), INFINITE) == Wake::Change {
        let hint = watch.consume().map_err(|_| "目录监听失败")?;
        if hint == Hint::Ignore { continue; }
        reset |= hint == Hint::Overflow;
        if !allowed(api) { return Err(DENIED); }
        if let Some(sql) = sql.as_ref() {
            // At most twelve probes per actual dirty signal. SQLite returns
            // immediately on BUSY/LOCKED; waiting here is stop-interruptible.
            let until = Instant::now() + Duration::from_millis(480);
            for _ in 0..12 {
                if wait(&bus.stop, None, 40) == Wake::Stop { return Ok(()); }
                if Instant::now() > until { break; }
                if !allowed(api) { return Err(DENIED); }
                let Some(data) = sql.read(&path, show && !reset)? else { continue; };
                let fresh = publish(api, bus, &mut base, data, reset)?;
                let done = reset || fresh;
                reset = false;
                if done { break; }
            }
        } else {
            // One fixed coalescing window. The next overlapped read is already
            // armed, catching both more writes and directory buffer overflows.
            if wait(&bus.stop, None, 75) == Wake::Stop { return Ok(()); }
            if wait(&bus.stop, Some(&watch.event), 0) == Wake::Change {
                reset |= watch.consume().map_err(|_| "目录监听失败")? == Hint::Overflow;
            }
            let data = winrt(api, &bus.stop, show && !reset).map_err(|_| UNAVAILABLE)?;
            publish(api, bus, &mut base, data, reset)?;
            reset = false;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hint { Ignore, Dirty, Overflow }

// FILE_NOTIFY_INFORMATION is a linked sequence of DWORD-aligned records.
fn hint(words: &[u32], bytes: usize) -> Hint {
    if bytes == 0 || bytes > std::mem::size_of_val(words) { return Hint::Overflow; }
    let mut offset = 0;
    let mut found = Hint::Ignore;
    loop {
        if offset + 12 > bytes { return Hint::Overflow; }
        let record = &words[offset / 4..];
        let next = record[0] as usize;
        let len = record[2] as usize;
        if len % 2 != 0 || len > bytes - offset - 12 { return Hint::Overflow; }
        let name = unsafe { std::slice::from_raw_parts(record[3..].as_ptr().cast::<u16>(), len / 2) };
        let name = String::from_utf16_lossy(name);
        if name.eq_ignore_ascii_case(DB) || name.eq_ignore_ascii_case("wpndatabase.db-wal") {
            found = Hint::Dirty;
        }
        if next == 0 { return found; }
        if next % 4 != 0 || next < 12 + len || next > bytes - offset { return Hint::Overflow; }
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
            Err(e) if e.code() == HRESULT::from_win32(1022) => Hint::Overflow, // ERROR_NOTIFY_ENUM_DIR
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

// Only the explicit package-identity compatibility route loads SQLite.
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
        std::str::from_utf8(bytes).ok().map(str::to_owned)
    }

    fn read(&self, dir: &Path, show: bool) -> std::result::Result<Option<Vec<Toast>>, &'static str> {
        // A live WAL database can require sidecars even through a read-only
        // connection. Don't ask SQLite to create absent ones or follow links.
        for name in [DB, "wpndatabase.db-wal", "wpndatabase.db-shm"] {
            let Ok(meta) = fs::symlink_metadata(dir.join(name)) else { return Ok(None); };
            if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                return Err(UNAVAILABLE);
            }
        }
        const SQLITE_OPEN_READONLY: i32 = 1;
        const SQLITE_ROW: i32 = 100;
        const SQLITE_DONE: i32 = 101;
        let file = dir.join(DB);
        let path = std::ffi::CString::new(file.to_str().ok_or(UNAVAILABLE)?).map_err(|_| UNAVAILABLE)?;
        let mut db = Cursor(null_mut(), self.close);
        let rc = unsafe { (self.open)(path.as_ptr(), &mut db.0, SQLITE_OPEN_READONLY, null()) };
        if rc != 0 { return sql_error(rc); }
        // No busy handler, busy timeout, writes, PRAGMAs or SQL from the payload.
        // Exclude the payload column altogether during baseline and private mode.
        let query = if show {
            "SELECT n.Id,h.PrimaryId,n.ArrivalTime,CASE WHEN length(n.Payload)<=65536 THEN n.Payload END \
             FROM Notification n JOIN NotificationHandler h ON h.RecordId=n.HandlerId \
             WHERE n.Type='toast' ORDER BY n.Id DESC LIMIT 30\0"
        } else {
            "SELECT n.Id,h.PrimaryId,n.ArrivalTime \
             FROM Notification n JOIN NotificationHandler h ON h.RecordId=n.HandlerId \
             WHERE n.Type='toast' ORDER BY n.Id DESC LIMIT 30\0"
        };
        let mut stmt = Cursor(null_mut(), self.finalize);
        let rc = unsafe { (self.prepare)(db.0, query.as_ptr().cast(), -1, &mut stmt.0, null_mut()) };
        if rc != 0 { return sql_error(rc); }
        let mut data = Vec::new();
        let mut xml = Vec::new();
        loop {
            match unsafe { (self.step)(stmt.0) } {
                SQLITE_DONE => break,
                SQLITE_ROW => {
                    let Some(name) = self.text(stmt.0, 1, 1024) else { continue; };
                    let source = clean(&name, 256);
                    let id = unsafe { (self.number)(stmt.0, 0) };
                    let stamp = unsafe { (self.number)(stmt.0, 2) };
                    if source.is_empty() || stamp <= 0 { continue; }
                    let Ok(id) = u32::try_from(id) else { continue; };
                    let app = app_label(&source);
                    if show { xml.push(self.text(stmt.0, 3, 65536)); }
                    data.push(Toast { key: Key { stamp, id, source }, app, body: None });
                }
                rc => return sql_error(rc),
            }
        }
        drop(stmt);
        drop(db);
        for (row, payload) in data.iter_mut().zip(xml) {
            row.body = payload.as_deref().and_then(toast_text);
        }
        Ok(Some(data))
    }
}

fn sql_error(rc: i32) -> std::result::Result<Option<Vec<Toast>>, &'static str> {
    match rc & 255 {
        5 | 6 => Ok(None), // SQLITE_BUSY / SQLITE_LOCKED
        _ => Err("通知库不可用"),
    }
}

// Text-only subset: never resolve DTDs, custom entities, actions or URLs.
fn toast_text(xml: &str) -> Option<String> {
    if xml.len() > 65536 || xml.contains("<!") { return None; }
    let mut rest = xml;
    let mut lines = Vec::new();
    while let Some((_, tail)) = rest.split_once("<text") {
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
    while let Some((prefix, tail)) = input.split_once('&') {
        out.push_str(prefix);
        let (key, rest) = tail.split_once(';')?;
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

    fn toast(source: &str, id: u32, stamp: i64) -> Toast {
        Toast { key: Key { source: source.into(), id, stamp }, app: source.into(), body: None }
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
    }

    #[test]
    fn dedup_replacement_id_collisions_and_directory_overflow() {
        let mut base = Baseline::default();
        assert!(base.diff(vec![toast("A", 1, 5)], true).is_empty());
        let next = base.diff(vec![
            toast("A", 1, 5), toast("B", 1, 5), toast("B", 1, 5), toast("A", 1, 6),
        ], false);
        assert_eq!(next.len(), 2);
        assert_eq!(next[0].app, "B");
        assert_eq!(next[1].key.stamp, 6);
        assert!(base.diff(vec![toast("A", 1, 6), toast("B", 2, 4)], false).is_empty());
        assert!(base.diff(vec![toast("A", 5, 8)], true).is_empty());
        assert!(base.diff(vec![toast("A", 5, 8)], false).is_empty());
        assert_eq!(base.diff(vec![toast("A", 6, 9)], false).len(), 1);
    }

    #[test]
    fn merge_window_stable_id_local_delete_and_reclaim() {
        let mut n = Notifications::default();
        let now = Instant::now();
        n.push(toast("a", 1, 1), now, "12:01");
        let id = n.snapshot().rows[0].id;
        n.push(toast("a", 2, 2), now, "12:02");
        assert_eq!(n.snapshot().rows[0].id, id);
        assert_eq!(n.snapshot().rows[0].count, 2);
        n.push(toast("a", 3, 3), now + MERGE, "12:03");
        assert_eq!(n.snapshot().rows.len(), 2);
        n.remove(id);
        assert_eq!(n.snapshot().rows[0].time, "12:03");
        for i in 0..36 {
            n.push(toast(&format!("app{i}"), i, 10), now + MERGE, "12:04");
        }
        assert_eq!(n.snapshot().rows.len(), LIMIT);
        assert_eq!(n.snapshot().rows[0].app, "app35");
        assert_eq!(n.snapshot().rows[LIMIT - 1].app, "app6");
        n.clear_and_shrink();
        assert_eq!(n.snapshot().rows.capacity(), 0);
        assert!(n.last.is_none() && n.snapshot().status.is_empty());
    }

    #[test]
    fn local_ui_actions_use_stable_ids_and_never_need_a_live_listener() {
        use crate::interaction::apply_list_action;
        use crate::render::{ModuleHit, NotificationHit};
        let mut n = Notifications::default();
        n.push(toast("older", 1, 1), Instant::now(), "10:00");
        let id = n.snapshot().rows[0].id;
        n.push(toast("newer", 2, 2), Instant::now(), "10:01");
        crate::NOTIFICATIONS.replace(Some(n));
        let one = ModuleHit::Notifications(NotificationHit::ClearOne(id));
        assert!(apply_list_action(one));
        assert!(!apply_list_action(one));
        crate::NOTIFICATIONS.with(|slot| {
            assert!(slot.borrow().as_ref().is_some_and(|n| n.snapshot().rows[0].app == "newer"));
        });
        assert!(apply_list_action(ModuleHit::Notifications(NotificationHit::ClearAll)));
        assert!(crate::NOTIFICATIONS.take().is_some_and(|n| n.snapshot().rows.is_empty()));
    }

    #[test]
    fn closed_engine_never_delivers_and_in_flight_frames_keep_their_own_snapshot() {
        let mut n = Notifications::default();
        n.push(toast("A", 1, 1), Instant::now(), "10:00");
        let frame = n.snapshot();
        n.clear_and_shrink();
        assert!(!n.drain(1) && !n.check_access() && !n.session_unlocked());
        assert_eq!(n.snapshot().rows.capacity(), 0);
        assert_eq!(frame.rows[0].app, "A");
        assert_eq!(Rc::strong_count(&frame), 1);
    }

    #[test]
    fn body_opt_in_and_revocation_clear_sensitive_state() {
        let mut read = false;
        assert_eq!(visible_body(false, || { read = true; Some("test".into()) }), None);
        assert!(!read);
        let mut message = toast("app", 4, 5);
        message.body = visible_body(true, || toast_text("<text>test</text>"));
        let mut n = Notifications::default();
        n.push(message, Instant::now(), "12:00");
        assert_eq!(n.snapshot().rows[0].body.as_deref(), Some("test"));
        n.fail(DENIED);
        assert!(n.snapshot().rows.is_empty() && n.last.is_none());
        assert_eq!(n.snapshot().status, DENIED);
    }

    #[test]
    fn denied_unknown_generic_failure_and_packaged_never_read_database() {
        let missing = HRESULT::from_win32(APPMODEL_ERROR_NO_PACKAGE.0);
        for access in [None, Some(Access::Denied), Some(Access::Unspecified)] {
            assert!(!can_use_db(true, access, missing, true));
        }
        let yes = Some(Access::Allowed);
        assert!(!can_use_db(true, yes, HRESULT::from_win32(5), true));
        assert!(!can_use_db(true, yes, missing, false));
        assert!(!can_use_db(false, yes, missing, true));
        assert!(can_use_db(true, yes, missing, true));
        assert!(matches!(sql_error(5), Ok(None)));
        assert!(matches!(sql_error(6), Ok(None)));
        assert!(sql_error(1).is_err());
    }

    #[test]
    fn directory_filter_ignores_shm_and_detects_malformed_records() {
        for (s, expected) in [
            ("wpndatabase.db-shm", Hint::Ignore), ("misc.tmp", Hint::Ignore),
            ("wpndatabase.db-WAL", Hint::Dirty), (DB, Hint::Dirty),
        ] {
            let mut record = [0u32; 32];
            record[2] = s.len() as u32 * 2;
            for (i, c) in s.encode_utf16().enumerate() {
                record[3 + i / 2] |= (c as u32) << (16 * (i % 2));
            }
            let len = 12 + s.len() * 2;
            assert_eq!(hint(&record, len), expected);
            assert_eq!(hint(&record, len - 1), Hint::Overflow);
        }
        assert_eq!(hint(&[], 0), Hint::Overflow);
        assert_eq!(hint(&[u32::MAX, 0, 0], 12), Hint::Overflow);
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
