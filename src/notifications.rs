//! Taskbar and local reminders; a separately opted-in, current-user Toast mirror.
mod activation;
pub(crate) mod icons;
mod pipe;
mod wpn_db;

pub(crate) use activation::Target;
pub(crate) use pipe::cli;

use std::cell::Cell;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use windows::{
    core::{w, PCWSTR, PWSTR},
    Win32::{
        Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        System::{
            LibraryLoader::GetModuleHandleW,
            RemoteDesktop::{
                WTSActive, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW,
                WTSSessionInfoEx, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
                NOTIFY_FOR_THIS_SESSION, WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION,
                WTS_SESSIONSTATE_UNLOCK,
            },
            SystemInformation::GetLocalTime,
            Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION},
        },
        UI::WindowsAndMessaging::*,
    },
};

pub(crate) const WM_NOTIFICATIONS_READY: u32 = WM_APP + 10;
pub(crate) const WM_WPN_READY: u32 = WM_APP + 11;
const LIMIT: usize = 30;
const DEBOUNCE: Duration = Duration::from_secs(5);
const CLASS: PCWSTR = w!("CattleyaAttentionWindow");
const FLASH: usize = (HSHELL_HIGHBIT | HSHELL_REDRAW) as usize;

fn open_process(pid: u32) -> Option<OwnedHandle> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        Some(OwnedHandle::from_raw_handle(handle.0))
    }
}

fn image_path(process: HANDLE) -> Option<Vec<u16>> {
    let mut path = vec![0; 1024];
    let mut len = path.len() as u32;
    unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut len).ok()?; }
    path.truncate(len as usize);
    Some(path)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Window {
    handle: isize,
    pid: u32,
    tid: u32,
    class: u32,
}

fn eligible(pid: u32, visible: bool, root: bool, tool: bool) -> bool {
    pid != 0 && pid != std::process::id() && visible && root && !tool
}

impl Window {
    fn identify(hwnd: HWND) -> Option<Self> {
        unsafe {
            let mut pid = 0;
            let tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if tid == 0 || !eligible(pid, IsWindowVisible(hwnd).as_bool(),
                GetAncestor(hwnd, GA_ROOT) == hwnd,
                GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0) {
                return None;
            }
            Some(Self { handle: hwnd.0 as isize, pid, tid, class: GetClassLongW(hwnd, GCW_ATOM) })
        }
    }

    // Never hold a UI-state borrow while restoring or foregrounding a window.
    fn activate(self) -> bool {
        let hwnd = HWND(self.handle as _);
        if Self::identify(hwnd) != Some(self) { return false; }
        unsafe {
            if IsIconic(hwnd).as_bool() { let _ = ShowWindowAsync(hwnd, SW_RESTORE); }
            SetForegroundWindow(hwnd).as_bool()
        }
    }
}

thread_local! { static SHELL_MESSAGE: Cell<u32> = const { Cell::new(0) }; }

struct Hook {
    window: HWND,
    instance: HINSTANCE,
}

impl Hook {
    fn install() -> Option<Self> {
        unsafe {
            let msg = RegisterWindowMessageW(w!("SHELLHOOK"));
            if msg == 0 { return None; }
            let instance = HINSTANCE::from(GetModuleHandleW(None).ok()?);
            let class = WNDCLASSW {
                hInstance: instance, lpszClassName: CLASS, lpfnWndProc: Some(hook_proc),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 { return None; }
            // Ordinary hidden top-level window: message-only windows miss shell broadcasts.
            let Ok(window) = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                CLASS, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, instance, None) else {
                let _ = UnregisterClassW(CLASS, instance);
                return None;
            };
            let hook = Self { window, instance };
            if !RegisterShellHookWindow(window).as_bool() { return None; }
            SHELL_MESSAGE.set(msg);
            Some(hook)
        }
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        SHELL_MESSAGE.set(0);
        unsafe {
            let _ = DeregisterShellHookWindow(self.window);
            let _ = DestroyWindow(self.window);
            let _ = UnregisterClassW(CLASS, self.instance);
        }
    }
}

unsafe extern "system" fn hook_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg != 0 && msg == SHELL_MESSAGE.get() {
        if w.0 == FLASH || w.0 == HSHELL_WINDOWDESTROYED as usize {
            crate::receive_notification(Event::Shell { hook: hwnd, source: HWND(l.0 as _), flash: w.0 == FLASH });
        }
        return LRESULT(0);
    }
    if msg == WM_CLOSE { return LRESULT(0); }
    DefWindowProcW(hwnd, msg, w, l)
}

pub(crate) enum Event {
    Pipe(usize),
    Wpn(usize),
    Shell { hook: HWND, source: HWND, flash: bool },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) id: u64,
    pub(crate) app: String,
    pub(crate) time: String,
    pub(crate) body: Option<String>,
    pub(crate) count: u32,
    pub(crate) target: Option<Target>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub(crate) rows: Vec<Entry>,
    pub(crate) status: &'static str,
    pub(crate) db_status: &'static str,
    pub(crate) revision: u64,
}

#[derive(Default)]
pub(crate) struct Notifications {
    hook: Option<Hook>,
    pipe: Option<pipe::Server>,
    database: Option<wpn_db::Reader>,
    mail_toasts: bool,
    session_window: Option<HWND>,
    show_body: bool,
    snapshot: Rc<Snapshot>,
    recent: Vec<(Window, Instant)>,
}

impl Notifications {
    pub(crate) fn start(hwnd: HWND, c: &crate::config::Config) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let show_body = c.enable_notifications && c.notifications_show_body;
        let read_db = c.enable_notifications && c.notifications_wpn_db;
        let hook = c.enable_notifications.then(Hook::install).flatten();
        let generation = NEXT.fetch_add(1, Ordering::Relaxed);
        let pipe = if c.enable_notifications { pipe::Server::start(hwnd, generation, show_body) } else { None };
        let status = match (hook.is_some(), pipe.is_some()) {
            (true, true) => "任务栏 + 本机",
            (true, false) => "仅任务栏 · 推送不可用",
            (false, true) => "仅本机 · 闪烁不可用",
            (false, false) if read_db => "闪烁/本机不可用",
            (false, false) => "提醒不可用",
        };
        let session_window = unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) }
            .ok().map(|_| hwnd);
        let mut engine = Self { hook, pipe, session_window, show_body, mail_toasts: false,
            database: None, recent: Vec::new(), snapshot: Rc::new(Snapshot { status, revision: 1, ..Default::default() }) };
        engine.configure_reader(hwnd, c);
        engine
    }

    pub(crate) fn configure_reader(&mut self, hwnd: HWND, c: &crate::config::Config) {
        static READER: AtomicUsize = AtomicUsize::new(1);
        let general = c.enable_notifications && c.notifications_wpn_db;
        let mail = c.enable_mail && c.mail_notifications;
        let enabled = general || mail;
        if self.mail_toasts == mail && self.database.is_some() == enabled { return; }
        self.database = None;
        self.mail_toasts = mail;
        if enabled {
            self.database = wpn_db::Reader::start(hwnd, READER.fetch_add(1, Ordering::Relaxed),
                wpn_db::Policy { general, details: self.show_body, mail });
        }
        let s = Rc::make_mut(&mut self.snapshot);
        s.db_status = if !general { "" } else if self.database.is_some() { "通知库启动中" } else { "通知库不可用" };
        s.revision = s.revision.wrapping_add(1);
    }

    pub(crate) fn snapshot(&self) -> Rc<Snapshot> { self.snapshot.clone() }

    // Never display a badge unless we can also dismiss it on session change.
    pub(crate) fn session_unlocked(&self) -> bool {
        if self.session_window.is_none() { return false; }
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

    pub(crate) fn receive(&mut self, event: Event) -> bool {
        match event {
            Event::Wpn(id) => {
                let Some(update) = self.database.as_ref().and_then(|db| db.drain(id)) else { return false; };
                let before = self.snapshot.revision;
                if self.mail_toasts { crate::mail::notification_status(update.status); }
                if !self.snapshot.db_status.is_empty() && self.snapshot.db_status != update.status {
                    let snapshot = Rc::make_mut(&mut self.snapshot);
                    snapshot.db_status = update.status;
                    snapshot.revision = snapshot.revision.wrapping_add(1);
                }
                for row in update.rows {
                    if let Some(code) = row.code {
                        if self.mail_toasts && self.session_unlocked() { crate::mail::enqueue(code); }
                    } else {
                        self.push(format!("系统 · {}", row.app), row.body, row.target);
                    }
                }
                before != self.snapshot.revision
            }
            Event::Pipe(id) => {
                let Some(server) = &self.pipe else { return false; };
                let rows = server.drain(id);
                if rows.is_empty() { return false; }
                for row in rows { self.push(format!("本机 · {}", row.title), row.body, None); }
                true
            }
            Event::Shell { hook, source, flash } => {
                if !self.hook.as_ref().is_some_and(|h| h.window == hook) { return false; }
                if !flash { return self.forget_window(source.0 as isize); }
                let Some(key) = Window::identify(source) else { return false; };
                if unsafe { GetForegroundWindow() } == source || self.repeated(key, Instant::now()) {
                    return false;
                }
                let Some(path) = open_process(key.pid).and_then(|p| image_path(HANDLE(p.as_raw_handle())))
                    else { return false; };
                let image = String::from_utf16_lossy(&path);
                let name = image.rsplit(['\\', '/']).next().unwrap_or("应用");
                let name = name.strip_suffix(".exe").unwrap_or(name);
                let title = if self.show_body {
                    let mut text = [0u16; 256];
                    let n = unsafe { GetWindowTextW(source, &mut text) }.max(0) as usize;
                    (n > 0).then(|| format!("窗口标题：{}", String::from_utf16_lossy(&text[..n])))
                } else { None };
                if Window::identify(source) != Some(key) { return false; }
                self.push(name.to_owned(), title, Some(Target::Flash(key)));
                true
            }
        }
    }

    // A flashing taskbar button may pulse many times for one request for attention.
    // Do not inflate the displayed message count or restart the badge on each pulse.
    fn repeated(&mut self, key: Window, now: Instant) -> bool {
        self.recent.retain(|(_, t)| now.saturating_duration_since(*t) < DEBOUNCE);
        if let Some((_, last)) = self.recent.iter_mut().find(|(k, _)| *k == key) {
            *last = now;
            return true;
        }
        if self.recent.len() == LIMIT { self.recent.remove(0); }
        self.recent.push((key, now));
        false
    }

    fn forget_window(&mut self, handle: isize) -> bool {
        self.recent.retain(|(k, _)| k.handle != handle);
        let lost = |r: &Entry| matches!(&r.target, Some(Target::Flash(w)) if w.handle == handle);
        if !self.snapshot.rows.iter().any(lost) { return false; }
        let snapshot = Rc::make_mut(&mut self.snapshot);
        for row in &mut snapshot.rows {
            if lost(row) { row.target = None; }
        }
        snapshot.revision = snapshot.revision.wrapping_add(1);
        true
    }

    fn push(&mut self, app: String, body: Option<String>, target: Option<Target>) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let t = unsafe { GetLocalTime() };
        let snapshot = Rc::make_mut(&mut self.snapshot);
        if snapshot.rows.len() == LIMIT { snapshot.rows.pop(); }
        snapshot.rows.insert(0, Entry {
            id: NEXT.fetch_add(1, Ordering::Relaxed), app, time: format!("{:02}:{:02}", t.wHour, t.wMinute),
            body, count: 1, target,
        });
        snapshot.revision = snapshot.revision.wrapping_add(1);
    }

    pub(crate) fn remove(&mut self, id: u64) {
        if let Some(i) = self.snapshot.rows.iter().position(|r| r.id == id) {
            let snapshot = Rc::make_mut(&mut self.snapshot);
            snapshot.rows.remove(i);
            snapshot.revision = snapshot.revision.wrapping_add(1);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.recent = Vec::new();
        if let Some(db) = &self.database { db.clear_pending(); }
        self.snapshot = Rc::new(Snapshot { status: self.snapshot.status, db_status: self.snapshot.db_status, rows: Vec::new(),
            revision: self.snapshot.revision.wrapping_add(1) });
    }

    pub(crate) fn clear_and_shrink(&mut self) {
        self.hook = None;
        self.database = None;
        self.pipe = None;
        if let Some(hwnd) = self.session_window.take() {
            unsafe { let _ = WTSUnRegisterSessionNotification(hwnd); }
        }
        self.clear();
        let snapshot = Rc::make_mut(&mut self.snapshot);
        snapshot.status = "";
        snapshot.db_status = "";
    }
}

impl Drop for Notifications {
    fn drop(&mut self) {
        if self.hook.is_some() || self.pipe.is_some() || self.database.is_some() || self.session_window.is_some() {
            self.clear_and_shrink();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(handle: isize) -> Window {
        Window { handle, pid: 9, tid: 2, class: 3 }
    }

    #[test]
    fn ignore_invalid_hidden_child_and_tool_windows() {
        assert_eq!(FLASH, 0x8006);
        for pid in [0, std::process::id()] { assert!(!eligible(pid, true, true, false)); }
        let pid = std::process::id().wrapping_add(1);
        assert!(eligible(pid, true, true, false));
        assert!(!eligible(pid, false, true, false));
        assert!(!eligible(pid, true, false, false));
        assert!(!eligible(pid, true, true, true));
    }

    #[test]
    fn flashes_coalesce_by_window_not_by_process() {
        let mut n = Notifications::default();
        let now = Instant::now();
        assert!(!n.repeated(key(1), now));
        assert!(!n.repeated(key(2), now));
        assert!(n.repeated(key(1), now + Duration::from_secs(4)));
        assert!(n.repeated(key(1), now + Duration::from_secs(6)));
        assert!(!n.repeated(key(2), now + DEBOUNCE));
        assert!(!n.repeated(key(1), now + Duration::from_secs(11)));
        for hwnd in 3..100 { n.repeated(key(hwnd), now + Duration::from_secs(12)); }
        assert_eq!(n.recent.len(), LIMIT);
    }

    #[test]
    fn destroyed_windows_lose_target_and_do_not_suppress_reused_handles() {
        let mut n = Notifications::default();
        let now = Instant::now();
        n.repeated(key(1), now);
        n.push("chat".into(), None, Some(Target::Flash(key(1))));
        n.push("chat".into(), None, Some(Target::Flash(key(2))));
        let revision = n.snapshot.revision;
        assert!(n.forget_window(1));
        assert_eq!(n.snapshot.revision, revision + 1);
        assert!(!n.forget_window(1));
        assert_eq!(n.snapshot.rows[0].target, Some(Target::Flash(key(2))));
        assert_eq!(n.snapshot.rows[1].target, None);
        assert!(!n.repeated(key(1), now));
    }

    #[test]
    fn local_ui_actions_use_stable_ids_and_never_need_a_live_listener() {
        use crate::interaction::apply_list_action;
        use crate::render::{ModuleHit, NotificationHit};
        let mut n = Notifications::default();
        for i in 0..40 { n.push(i.to_string(), None, None); }
        let frame = n.snapshot();
        assert_eq!(frame.rows.len(), LIMIT);
        assert_eq!(frame.rows[29].app, "10");
        let id = frame.rows[2].id;
        crate::NOTIFICATIONS.replace(Some(n));
        let hit = ModuleHit::Notifications(NotificationHit::ClearOne(id));
        assert!(apply_list_action(hit));
        assert!(!apply_list_action(hit));
        assert!(apply_list_action(ModuleHit::Notifications(NotificationHit::ClearAll)));
        assert!(crate::NOTIFICATIONS.take().is_some_and(|v| v.snapshot.rows.is_empty()));
        assert_eq!(frame.rows.len(), LIMIT);
    }

    #[test]
    fn stale_wakes_cannot_repopulate_released_history() {
        let mut n = Notifications::default();
        for _ in 0..3 {
            n.repeated(key(4), Instant::now());
            n.push("app".into(), Some("preview".into()), Some(Target::Flash(key(4))));
            n.clear_and_shrink();
            assert!(!n.receive(Event::Pipe(1)));
            assert!(!n.receive(Event::Wpn(1)));
            assert_eq!(n.snapshot.rows.capacity(), 0);
            assert_eq!(n.recent.capacity(), 0);
        }
    }
}
