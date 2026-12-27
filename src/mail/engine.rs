//! All account edits, expiry, user actions and queue handoffs run on the UI
//! thread. Only live accounts have workers while the inbox is idle.
use super::{history::History, worker::{Event, Queue}, Account, Checked, Profile, Provider, Snapshot, ToastCode};
use crate::{config::Config, interaction, notice, render, MAIN_HWND, NOTIFICATIONS};
use std::{cell::{Cell, RefCell}, path::Path, rc::Rc, time::{Duration, Instant, SystemTime}};
use windows::{core::{w, PCWSTR}, Win32::{Foundation::HWND, UI::{Shell::ShellExecuteW,
    WindowsAndMessaging::{IsWindowVisible, KillTimer, SetTimer, SW_SHOWNORMAL, WM_APP}}}};

pub(crate) const WM_READY: u32 = WM_APP + 16;
pub(crate) const EXPIRY_TIMER: usize = 46;

struct Engine {
    profile: Profile,
    history: History,
    incoming: Queue,
    manual: Option<Queue>,
    last_check: Option<Instant>,
    toasts: bool,
    has_file: bool,
    startup_error: Option<&'static str>,
}

thread_local! {
    static MAIL: RefCell<Option<Engine>> = const { RefCell::new(None) };
    static AUTH: RefCell<Option<Queue>> = const { RefCell::new(None) };
    static AUTH_STATUS: Cell<&'static str> = const { Cell::new("") };
}

fn unlocked() -> bool {
    NOTIFICATIONS.with(|s| s.try_borrow().ok().is_some_and(|n| n.as_ref().is_some_and(|n| n.session_unlocked())))
}

fn update<T>(f: impl FnOnce(&mut Engine) -> T) -> Option<T> {
    MAIL.with(|slot| Some(f(slot.try_borrow_mut().ok()?.as_mut()?)))
}

pub(crate) fn snapshot() -> Option<Rc<Snapshot>> {
    MAIL.with(|slot| Some(slot.try_borrow().ok()?.as_ref()?.history.view.clone()))
}

fn redraw(hwnd: HWND) {
    let visible = interaction::MODULE.get() == render::ActiveModule::Mail;
    if visible { interaction::list_changed(false); }
    if (visible || notice::active()) && !crate::FULLSCREEN_HIDDEN.get() {
        unsafe { crate::warn("mail update", crate::redraw(hwnd)); }
    }
}

fn set_expiry(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(hwnd, EXPIRY_TIMER);
        if let Some(remaining) = update(|m| m.history.next_expiry()).flatten() {
            let delay = remaining.as_millis().clamp(1, 300_000) as u32;
            if SetTimer(hwnd, EXPIRY_TIMER, delay, None) == 0 {
                update(|m| { m.history = History::default(); m.history.change().status = "无法设置过期时间"; });
                notice::dismiss_mail();
            }
        }
    }
}

pub(crate) fn expire(hwnd: HWND) {
    let changed = update(|m| m.history.prune(SystemTime::now(), Instant::now())).unwrap_or(false);
    set_expiry(hwnd);
    if changed {
        crate::runtime::try_update_renderer(render::Renderer::release_modules);
        redraw(hwnd);
    }
}

fn sync_toasts(m: &mut Engine, toasts: bool) {
    if m.toasts == toasts { return; }
    m.toasts = toasts;
    if m.profile.accounts.is_empty() && unlocked() {
        m.history.change().status = if toasts { "等待邮件通知" } else { "请先配置邮箱" };
    }
}

fn start(hwnd: HWND, profile: Profile, has_file: bool, toasts: bool, error: Option<&'static str>) {
    let mut m = Engine { profile, has_file, startup_error: error, toasts, incoming: Queue::new(hwnd),
        manual: None, last_check: None, history: History::default() };
    let view = m.history.change();
    view.can_open = m.profile.accounts.iter().any(|a| a.inbox_url().is_some());
    view.status = if let Some(reason) = error { reason }
        else if m.profile.accounts.is_empty() && toasts { "等待邮件通知" }
        else if m.profile.accounts.is_empty() { "请先配置邮箱" }
        else if m.profile.accounts.iter().all(|a| a.sealed.is_empty()) { "请完成账号授权" }
        else { "按需查收 · 保留 5 分钟" };
    if unlocked() {
        for a in m.profile.accounts.iter().filter(|a| a.live && !a.sealed.is_empty()) {
            view.status = m.incoming.listen(a.clone()).err().unwrap_or("正在连接邮箱");
        }
    } else { view.status = "当前会话已锁定或不可用"; }
    MAIL.replace(Some(m));
    notice::dismiss_mail();
    set_expiry(hwnd);
}

// An optional account file need not exist for a notification-only installation.
// Once an account file has been loaded a missing profile must abort the entire reload.
fn prepare_reload_from(c: &Config, path: &Path) -> Checked<Option<Profile>> {
    if !c.enable_mail { return Ok(None); }
    if update(|m| m.has_file || !m.profile.accounts.is_empty()).unwrap_or(false) {
        Profile::reload_from(path).map(Some)
    } else { Profile::load_optional_from(path) }
}

pub(crate) fn prepare_reload(c: &Config) -> Checked<Option<Profile>> {
    if !c.enable_mail { return Ok(None); }
    prepare_reload_from(c, &Profile::path()?)
}

pub(crate) fn apply(hwnd: HWND, c: &Config, source: super::ProfileSource) {
    apply_with(hwnd, c, source, Profile::load_optional);
}

fn apply_with(
    hwnd: HWND,
    c: &Config,
    source: super::ProfileSource,
    load: impl FnOnce() -> Checked<Option<Profile>>,
) {
    if !c.enable_mail {
        if MAIL.take().is_some() {
            notice::dismiss_mail();
            cancel_auth();
            set_expiry(hwnd);
        }
        return;
    }
    if let super::ProfileSource::Checked(checked) = source {
        let has_file = checked.is_some();
        let profile = checked.unwrap_or_default();
        let kept = update(|m| {
            if m.startup_error.is_none() && m.profile == profile {
                m.has_file = has_file;
                sync_toasts(m, c.mail_notifications);
                true
            } else { false }
        }).unwrap_or(false);
        if !kept { start(hwnd, profile, has_file, c.mail_notifications, None); }
        return;
    }
    if update(|m| {
        if m.startup_error.is_none() {
            sync_toasts(m, c.mail_notifications);
            true
        } else { false }
    }).unwrap_or(false) {
        return;
    }
    match load() {
        Ok(Some(profile)) => start(hwnd, profile, true, c.mail_notifications, None),
        Ok(None) => start(hwnd, Profile::default(), false, c.mail_notifications, None),
        Err(reason) => {
            let updated = update(|m| {
                m.toasts = c.mail_notifications;
                m.startup_error = Some(reason);
                if unlocked() { m.history.change().status = reason; }
            }).is_some();
            if !updated { start(hwnd, Profile::default(), false, c.mail_notifications, Some(reason)); }
        }
    }
}

pub(crate) fn clear_session(hwnd: HWND) {
    cancel_auth();
    if let Some(m) = MAIL.take() {
        let (profile, has_file, toasts, startup_error) = (m.profile, m.has_file, m.toasts, m.startup_error);
        drop(m.incoming);
        drop(m.manual);
        start(hwnd, profile, has_file, toasts, startup_error);
        crate::runtime::try_update_renderer(render::Renderer::release_modules);
        redraw(hwnd);
    }
}

pub(crate) fn shutdown() {
    MAIL.take();
    cancel_auth();
    notice::dismiss_mail();
    if let Some(hwnd) = MAIN_HWND.get() { unsafe { let _ = KillTimer(hwnd, EXPIRY_TIMER); } }
}

fn settings_changed_from(hwnd: HWND, path: &Path) {
    cancel_auth();
    AUTH_STATUS.set("");
    let Some(toasts) = update(|m| m.toasts) else { return; };
    match Profile::reload_from(path) {
        Ok(profile) => start(hwnd, profile, true, toasts, None),
        Err(reason) => { update(|m| m.history.change().status = reason); }
    }
    redraw(hwnd);
}

pub(crate) fn settings_changed() {
    cancel_auth();
    AUTH_STATUS.set("");
    let Some(hwnd) = MAIN_HWND.get() else { return; };
    if update(|m| m.toasts).is_none() { return; }
    match Profile::path() {
        Ok(path) => settings_changed_from(hwnd, &path),
        Err(reason) => {
            update(|m| m.history.change().status = reason);
            redraw(hwnd);
        }
    }
}

// Only an explicit click can start a manual check or put a token on the clipboard.
pub(crate) fn refresh() -> bool {
    let Some(hwnd) = MAIN_HWND.get().filter(|_| unlocked()) else { return false; };
    update(|m| {
        if m.manual.is_some() || m.last_check.is_some_and(|at| at.elapsed() < Duration::from_secs(3)) { return false; }
        let accounts: Vec<_> = m.profile.accounts.iter().filter(|a| !a.sealed.is_empty()).cloned().collect();
        let view = m.history.change();
        if accounts.is_empty() {
            view.status = if m.profile.accounts.is_empty() { "请先配置直连邮箱" } else { "请先完成邮箱授权" };
            return true;
        }
        let mut job = Queue::new(hwnd);
        if let Err(e) = job.check(accounts) { view.status = e; return true; }
        m.manual = Some(job);
        m.last_check = Some(Instant::now());
        view.busy = true;
        view.status = "正在查收";
        true
    }).unwrap_or(false)
}

pub(crate) fn copy(id: u64) -> bool {
    let Some(hwnd) = MAIN_HWND.get().filter(|_| unlocked()) else { return false; };
    let Some(view) = snapshot() else { return false; };
    let Some(row) = view.rows.iter().find(|r| r.id == id) else { return false; };
    if !update(|m| m.history.destination(id).is_some()).unwrap_or(false) { expire(hwnd); return false; }
    let success = crate::clipboard::copy_private_text(hwnd, &row.code);
    update(|m| m.history.copied(id, success));
    set_expiry(hwnd);
    true
}

pub(crate) fn open(id: Option<u64>) -> bool {
    if !unlocked() { return false; }
    let Some((url, app)) = update(|m| {
        if let Some(id) = id {
            let (account, app) = m.history.destination(id)?;
            let url = m.profile.accounts.iter().find(|a| Some(a.id) == account).and_then(Account::inbox_url);
            Some((url.map(str::to_owned), app))
        } else {
            Some((m.profile.accounts.iter().find_map(Account::inbox_url).map(str::to_owned), None))
        }
    }).flatten() else { return false; };
    let ok = if let Some(url) = url.filter(|url| url.starts_with("https://") && !url.contains(char::is_control)) {
        let wide: Vec<_> = url.encode_utf16().chain([0]).collect();
        unsafe { (ShellExecuteW(HWND::default(), w!("open"), PCWSTR(wide.as_ptr()), PCWSTR::null(),
            PCWSTR::null(), SW_SHOWNORMAL).0 as isize) > 32 }
    } else { app.is_some_and(|a| a.activate()) };
    if !ok { update(|m| m.history.change().status = "无法打开邮箱，请检查设置"); }
    !ok
}

pub(crate) fn authorize(id: u64) -> Checked<()> {
    let hwnd = MAIN_HWND.get().ok_or("主窗口不可用")?;
    let account = Profile::reload()?.accounts.into_iter().find(|a| a.id == id && a.provider == Provider::Outlook)
        .ok_or("请先保存 Outlook 账号")?;
    account.validate()?;
    cancel_auth();
    let mut job = Queue::new(hwnd);
    job.authorize(account)?;
    AUTH.replace(Some(job));
    AUTH_STATUS.set("请在系统浏览器中完成授权");
    Ok(())
}

pub(crate) fn auth_status() -> &'static str { AUTH_STATUS.get() }
pub(crate) fn cancel_auth() {
    if AUTH.take().is_some() { AUTH_STATUS.set("授权已取消"); }
}

fn store(account: &Account, previous: &[u8]) -> Checked<()> {
    // Discard stale results, including a refresh finishing after credentials changed.
    let mut latest = Profile::reload()?;
    let entry = latest.accounts.iter_mut().find(|a| a.same_credentials(account)
        && a.sealed == previous).ok_or("账号已修改，请重新授权")?;
    entry.sealed.clone_from(&account.sealed);
    latest.save()
}

pub(crate) fn enqueue(code: ToastCode) {
    update(|m| { if m.toasts { m.incoming.post(Event::Toast(code)); } });
}

pub(crate) fn notification_status(status: &'static str) {
    update(|m| { if m.toasts { m.incoming.post(Event::Database(status)); } });
}

fn recipient<'a>(code: &ToastCode, profile: &'a Profile) -> Option<&'a Account> {
    if let Some(address) = &code.recipient {
        return profile.accounts.iter().find(|a| a.address.eq_ignore_ascii_case(address));
    }
    let (_, provider) = super::client(&code.target)?;
    let mut candidates = profile.accounts.iter().filter(|a| Some(a.provider) == provider);
    let first = candidates.next()?;
    candidates.next().is_none().then_some(first)
}

impl Engine {
    fn process(&mut self, event: Event, badge: &mut Option<u64>, editor: &mut bool) {
        let (wall, now) = (SystemTime::now(), Instant::now());
        match event {
            Event::Authorized(_) => (),
            Event::Database(status) => {
                if self.toasts && self.profile.accounts.is_empty() { self.history.change().status = status; }
            }
            Event::Toast(code) => {
                if !self.toasts { return; }
                let account = recipient(&code, &self.profile);
                let added = self.history.add(code.incoming, account, Some(code.target), wall, now);
                *badge = added.or(*badge);
            }
            Event::Status(id, status) => {
                if self.profile.accounts.iter().any(|a| a.id == id) { self.history.change().status = status; }
            }
            Event::Delivery(id, batch) => {
                let Some(account) = self.profile.accounts.iter().find(|a| a.id == id) else { return; };
                if account.live && self.manual.is_none() { self.history.change().status = "正在监听新邮件"; }
                for incoming in batch {
                    let added = self.history.add(incoming, Some(account), None, wall, now);
                    *badge = added.or(*badge);
                }
            }
            Event::Finished(result) => {
                self.manual = None;
                let view = self.history.change();
                view.busy = false;
                view.status = result.err().unwrap_or(if view.rows.is_empty() { "最近 5 分钟没有验证码" } else { "查收完成" });
            }
            Event::Rotated(new, previous) => {
                if let Some(a) = self.profile.accounts.iter_mut().find(|a| a.id == new.id && a.sealed == previous) {
                    match store(&new, &previous) {
                        Ok(()) => { a.sealed = new.sealed; *editor = true; }
                        Err(reason) => self.history.change().status = reason,
                    }
                }
            }
        }
    }
}

pub(crate) fn drain(hwnd: HWND) {
    let auth = AUTH.with(|slot| slot.borrow().as_ref()?.events.try_recv().ok());
    let mut editor = false;
    if let Some(Event::Authorized(result)) = auth {
        AUTH.take();
        let result = result.and_then(|(account, old)| store(&account, &old));
        if result.is_ok() { settings_changed(); }
        AUTH_STATUS.set(result.err().unwrap_or("授权成功"));
        editor = true;
    }
    let available = unlocked();
    let mut badge = None;
    let changed = update(|m| {
        let revision = m.history.view.revision;
        let events: Vec<_> = m.incoming.events.try_iter()
            .chain(m.manual.iter().flat_map(|job| job.events.try_iter())).collect();
        for event in events {
            if !available && matches!(event, Event::Delivery(..) | Event::Toast(_)) { continue; }
            m.process(event, &mut badge, &mut editor);
        }
        revision != m.history.view.revision
    }).unwrap_or(false);
    if editor { unsafe { crate::settings::mail_updated(); } }
    if !changed { return; }
    set_expiry(hwnd);
    if let Some(id) = badge.filter(|_| available && unsafe { IsWindowVisible(hwnd).as_bool() }) {
        notice::show_mail(id);
    }
    redraw(hwnd);
}

#[cfg(test)]
mod tests;
