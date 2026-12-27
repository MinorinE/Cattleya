//! One ephemeral notification on top of the resident card. Never select a
//! module here: selecting the resident page again could start a quota request.
use std::{cell::RefCell, rc::Rc, time::{Duration, Instant}};
use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::IsWindowVisible};

use crate::config::{Config, DockMode};
use crate::interaction::{self, DEEP, DEEP_T, MODULE, MORPH};
use crate::{desktop::FULLSCREEN_HIDDEN, inline_edit, notifications::Snapshot, render, settings,
    ActiveModule, CONFIG, NOTIFICATIONS};

#[derive(Clone)]
pub(crate) struct Activity {
    id: u64,
    label: Rc<str>,
    // Only the service label is kept here. The expiring code is borrowed during paint.
    mail: Option<Rc<Snapshot>>,
    // The underlying task and its list stay in place; never save a stale lyric or row.
    home: ActiveModule,
    pub(crate) until: Option<Instant>, // None only after an explicit click.
}

thread_local! {
    static CURRENT: RefCell<Option<Activity>> = const { RefCell::new(None) };
}

pub(crate) fn active() -> bool { CURRENT.with(|slot| slot.borrow().is_some()) }

fn allowed(c: &Config, mail: bool) -> bool {
    (if mail { c.enable_mail } else { c.enable_notifications }) && matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop)
        && !FULLSCREEN_HIDDEN.get() && !DEEP.get() && DEEP_T.get() == 0.0
        && !inline_edit::is_open() && settings::preview_page().is_none()
}

pub(crate) fn eligible(c: &Config) -> bool {
    allowed(c, false) && MORPH.get() == 0.0 && !interaction::pointer_busy()
        && CURRENT.with(|slot| slot.borrow().as_ref().is_none_or(|a| a.until.is_some() && a.mail.is_none()))
}

pub(crate) fn show(id: u64, label: String, now: Instant) {
    CURRENT.replace(Some(Activity {
        id, label: label.into(), mail: None, home: MODULE.get(), until: Some(now + Duration::from_secs(3)),
    }));
}

pub(crate) fn show_mail(id: u64) {
    if !CONFIG.with(|c| allowed(&c.borrow(), true)) || MORPH.get() != 0.0 || interaction::pointer_busy()
        || CURRENT.with(|s| s.borrow().as_ref().is_some_and(|a| a.until.is_none())) { return; }
    let Some(view) = crate::mail::snapshot() else { return; };
    let Some(row) = view.rows.iter().find(|row| row.id == id) else { return; };
    let label = format!("{} · 收到验证码", row.service);
    let entry = crate::notifications::Entry { id, app: label.clone(), time: row.time.clone(), count: 1, ..Default::default() };
    let mail = Rc::new(Snapshot { rows: vec![entry], ..Default::default() });
    CURRENT.replace(Some(Activity { id, mail: Some(mail), label: label.into(), home: MODULE.get(),
        until: Some(Instant::now() + Duration::from_secs(5)) }));
}

pub(crate) fn dismiss_mail() {
    if CURRENT.with(|slot| slot.borrow().as_ref().is_some_and(|a| a.mail.is_some())) { dismiss(); }
}

pub(crate) fn dismiss() -> bool {
    let changed = CURRENT.take().is_some();
    if changed && MORPH.get() == 1.0 { crate::sync_audio(); }
    changed
}

pub(crate) fn current(c: &Config, now: Instant) -> Option<Activity> {
    let a = CURRENT.with(|slot| slot.borrow().clone())?;
    if !allowed(c, a.mail.is_some()) || a.home != MODULE.get() || !a.home.enabled(c)
        || interaction::is_dragging() || a.until.is_some_and(|until| now >= until) {
        dismiss();
        return None;
    }
    Some(a)
}

impl Activity {
    fn index(&self, snapshot: &Snapshot) -> Option<usize> {
        snapshot.rows.iter().position(|entry| entry.id == self.id)
    }

    pub(crate) fn mail_view(&self) -> Option<Rc<crate::mail::Snapshot>> {
        self.mail.as_ref()?;
        crate::mail::snapshot()
    }

    pub(crate) fn view<'a>(&'a self, snapshot: &'a Snapshot, index: usize) -> render::ModuleView<'a> {
        render::ModuleView {
            notification_badge: Some(&self.label),
            activity: Some((&snapshot.rows[index], self.until.is_none())),
            ..Default::default()
        }
    }
}

pub(crate) fn presentation(c: &Config, now: Instant) -> Option<(Activity, Rc<Snapshot>, usize)> {
    let a = current(c, now)?;
    if let Some(label) = a.mail.clone() {
        if a.mail_view().is_some_and(|m| m.rows.iter().any(|r| r.id == a.id)) { return Some((a, label, 0)); }
        dismiss();
        return None;
    }
    let snapshot = NOTIFICATIONS.with(|slot| slot.try_borrow().ok()?.as_ref().map(|n| n.snapshot()));
    if let Some(snapshot) = snapshot {
        if let Some(index) = a.index(&snapshot) { return Some((a, snapshot, index)); }
    }
    // A new arrival can evict the focused row. Never substitute the new head.
    dismiss();
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hit { Open(u64), Back(u64), Body }

pub(crate) fn hit(c: &Config, dpi: u32, morph: f32, x: i32, y: i32) -> Option<Hit> {
    CURRENT.with(|slot| {
        let state = slot.borrow();
        let a = state.as_ref()?;
        Some(if a.until.is_some() {
            Hit::Open(a.id)
        } else if render::notice_back_hit(c, dpi, morph, x, y) {
            Hit::Back(a.id)
        } else { Hit::Body })
    })
}

fn finish<'a>(c: &Config, pressed: Hit, snapshot: &'a Snapshot, unlocked: bool, now: Instant)
    -> Option<&'a crate::notifications::Target>
{
    let mut a = current(c, now)?;
    let Some(index) = a.index(snapshot).filter(|_| unlocked && !c.click_through) else {
        dismiss();
        return None;
    };
    if pressed == Hit::Open(a.id) && a.until.is_some() {
        // Local reminders and activation failures keep the safe detail/back view.
        a.until = None;
        CURRENT.replace(Some(a));
        return snapshot.rows[index].target.as_ref();
    }
    if pressed == Hit::Back(a.id) && a.until.is_none() { dismiss(); }
    None
}

// Called only after the captured gesture has ended on the same target.
pub(crate) unsafe fn release(hwnd: HWND, pressed: Hit) {
    let live = NOTIFICATIONS.with(|slot| {
        let state = slot.try_borrow().ok()?;
        let engine = state.as_ref()?;
        Some((engine.snapshot(), engine.session_unlocked()))
    });
    let Some((snapshot, unlocked)) = live else { dismiss(); return };
    let c = CONFIG.with(|slot| slot.borrow().clone());
    if let Some(mut mail) = current(&c, Instant::now()).filter(|a| a.mail.is_some()) {
        if unlocked && !c.click_through && IsWindowVisible(hwnd).as_bool() && pressed == Hit::Open(mail.id)
            && crate::mail::copy(mail.id) && crate::mail::snapshot().is_some_and(|v| v.copied == Some(mail.id)) {
            mail.until = Some(Instant::now() + Duration::from_millis(900));
            mail.label = "验证码已复制".into();
            CURRENT.replace(Some(mail));
        }
        return;
    }
    let target = finish(&c, pressed, &snapshot, unlocked && IsWindowVisible(hwnd).as_bool(), Instant::now());
    if target.is_some_and(|t| t.activate()) && dismiss() {
        interaction::escape(); // collapse until the pointer leaves the old notification
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::Entry;
    use windows::core::{w, Result};
    use windows::Win32::Foundation::{HINSTANCE, LPARAM, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::*;

    fn island(home: ActiveModule) -> Config {
        let c = Config { dock_mode: DockMode::IslandTop, enable_notifications: true,
            enable_todo: true, enable_clipboard: true, enable_quota: true, enable_mail: true, ..Default::default() };
        CONFIG.with(|slot| *slot.borrow_mut() = c.clone());
        MODULE.set(home);
        MORPH.set(0.0);
        c
    }

    fn history(ids: &[u64]) -> Snapshot {
        Snapshot { rows: ids.iter().map(|&id| Entry {
            id, app: format!("App {id}"), count: 1, time: "11:34".into(), ..Default::default()
        }).collect(), ..Default::default() }
    }

    #[test]
    fn hover_and_focus_stay_on_a_after_b_arrives_and_back_keeps_the_resident_task() {
        let now = Instant::now();
        for home in ActiveModule::ORDER {
            let c = island(home);
            let revision = interaction::with_module_view(|v| v.revision);
            assert!(eligible(&c));
            show(12, "A".into(), now);
            let Some(press) = hit(&c, 96, 0.0, 20, 10) else { panic!("badge missing") };
            assert_eq!(press, Hit::Open(12));
            MORPH.set(1.0);
            let Some(a) = current(&c, now) else { panic!("hover lost the ID") };
            assert!(a.until.is_some() && !eligible(&c));
            assert_eq!(MODULE.get(), home);
            let mut n = history(&[13, 12]);
            n.rows[0].target = Some(crate::notifications::Target::App("Other!App".into()));
            n.rows[1].target = Some(crate::notifications::Target::App("Right!App".into()));
            assert_eq!(finish(&c, press, &n, true, now + Duration::from_millis(250)), n.rows[1].target.as_ref());
            let Some(a) = current(&c, now + Duration::from_secs(5)) else { panic!("lost focus") };
            assert_eq!(a.until, None);
            assert_eq!(a.index(&n), Some(1));
            assert_eq!(a.view(&n, 1).activity.map(|(row, open)| (row.id, open)), Some((12, true)));
            assert_eq!(MODULE.get(), home);
            let r = render::card_rect(&c, 1.0, 1.0);
            let back = hit(&c, 96, 1.0, r.right - 40, r.top + 20);
            assert_eq!(back, Some(Hit::Back(12)));
            assert!(finish(&c, Hit::Back(12), &n, true, now + Duration::from_secs(6)).is_none());
            assert!(!active() && MODULE.get() == home && !DEEP.get());
            assert_eq!(interaction::with_module_view(|v| v.revision), revision);
            assert!(crate::TODOS.with(|s| s.borrow().is_none()));
            assert!(crate::QUOTA.with(|s| s.borrow().is_none()));
        }
    }

    #[test]
    fn release_rejects_expired_evicted_disabled_locked_and_replaced_targets() {
        let now = Instant::now();
        let mut c = island(ActiveModule::Music);
        let n = history(&[12]);
        for (enabled, unlocked, elapsed, rows) in [
            (true, false, 500, &n), (false, true, 500, &n),
            (true, true, 3000, &n), (true, true, 500, &history(&[13])),
        ] {
            c.enable_notifications = enabled;
            show(12, "A".into(), now);
            assert!(finish(&c, Hit::Open(12), rows, unlocked, now + Duration::from_millis(elapsed)).is_none());
            assert!(!active());
        }
        show(13, "B".into(), now);
        assert!(finish(&c, Hit::Open(12), &history(&[13]), true, now).is_none());
        assert!(current(&c, now).is_some_and(|a| a.id == 13 && a.until.is_some()));
        assert!(presentation(&c, now).is_none()); // listener gone
        assert!(!active());
    }

    #[test]
    fn focused_notification_settles_idle_and_repeated_escape_never_closes_the_host() -> Result<()> {
        let c = island(ActiveModule::Quota);
        let n = history(&[12]);
        let now = Instant::now();
        show(12, "A".into(), now);
        assert!(finish(&c, Hit::Open(12), &n, true, now).is_none());
        let Some(a) = current(&c, now) else { panic!("expected a focused notification") };
        MORPH.set(1.0);
        unsafe {
            // Exercise the real paint and Escape paths without a listener or a visible window.
            let instance = HINSTANCE::from(GetModuleHandleW(None)?);
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED, w!("STATIC"), None, WS_POPUP,
                -30000, -30000, 400, 400, None, None, instance, None)?;
            let mut renderer = render::Renderer::new(1.0)?;
            let pace = renderer.paint(hwnd, &c, 96, None, None, true, false,
                ActiveModule::Notifications, a.view(&n, 0), None, None)?;
            assert!(pace == render::Pace::Idle && a.until.is_none());
            for repeated in [true, false, false, false] {
                crate::window_proc(hwnd, WM_KEYDOWN, WPARAM(crate::VK_ESCAPE_KEY),
                    LPARAM(if repeated { 1 << 30 } else { 0 }));
                assert_eq!(active(), repeated);
                assert!(IsWindow(hwnd).as_bool());
                assert_eq!(MODULE.get(), ActiveModule::Quota);
            }
            DestroyWindow(hwnd)?;
        }
        Ok(())
    }
}
