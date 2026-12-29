//! UI-thread resources. A synchronous Win32 callback may re-enter the window
//! procedure while a frame or a notification is borrowing one of these fields.

use std::cell::{Cell, RefCell};

use windows::core::{Error, Result};
use windows::Win32::Foundation::HWND;

use crate::{
    audio,
    config::{self, DockMode, MiniStyle},
    desktop::FULLSCREEN_HIDDEN,
    frame,
    interaction::{self, position, MODULE, MORPH},
    log, lyrics, notifications, quota, redraw, render, select_module, smtc, warn, ActiveModule,
    ClipboardStore, TodoStore,
};

// Never wrap the entire runtime in a RefCell. Each resource keeps its own
// borrow scope, and disabled engines stay absent until explicitly enabled.
#[derive(Default)]
struct Runtime {
    notifications: RefCell<Option<notifications::Notifications>>,
    lyrics: RefCell<Option<lyrics::Lyrics>>,
    quota: RefCell<Option<quota::Quota>>,
    clipboard: RefCell<ClipboardStore>,
    todos: RefCell<Option<TodoStore>>,
    audio: RefCell<Option<audio::Handle>>,
    worker: RefCell<Option<smtc::Handle>>,
    renderer: RefCell<Option<render::Renderer>>,
    config: RefCell<config::Config>,
}

thread_local! {
    static RUNTIME: Runtime = Runtime::default();
    // A hook can check the window without initializing any resources.
    pub(super) static MAIN_HWND: Cell<Option<HWND>> = const { Cell::new(None) };
}

// A selector owns no state. Keep the existing field-local access API for
// callers that must deliberately choose between borrow and try_borrow.
pub(super) struct Slot<T>(fn(&Runtime) -> &RefCell<T>);

impl<T> Slot<T> {
    pub(super) fn with<R>(&self, f: impl FnOnce(&RefCell<T>) -> R) -> R {
        RUNTIME.with(|rt| f((self.0)(rt)))
    }

    pub(super) fn replace(&self, value: T) -> T {
        self.with(|slot| slot.replace(value))
    }

    #[cfg(test)]
    pub(super) fn set(&self, value: T) {
        self.replace(value);
    }

    pub(super) fn take(&self) -> T
    where
        T: Default,
    {
        self.with(RefCell::take)
    }
}

pub(super) const NOTIFICATIONS: Slot<Option<notifications::Notifications>> = Slot(|rt| &rt.notifications);
pub(super) const LYRICS: Slot<Option<lyrics::Lyrics>> = Slot(|rt| &rt.lyrics);
pub(super) const QUOTA: Slot<Option<quota::Quota>> = Slot(|rt| &rt.quota);
pub(super) const CLIPBOARD: Slot<ClipboardStore> = Slot(|rt| &rt.clipboard);
pub(super) const TODOS: Slot<Option<TodoStore>> = Slot(|rt| &rt.todos);
const AUDIO: Slot<Option<audio::Handle>> = Slot(|rt| &rt.audio);
pub(super) const WORKER: Slot<Option<smtc::Handle>> = Slot(|rt| &rt.worker);
pub(super) const RENDERER: Slot<Option<render::Renderer>> = Slot(|rt| &rt.renderer);
pub(super) const CONFIG: Slot<config::Config> = Slot(|rt| &rt.config);

pub(super) fn try_update_renderer(update: impl FnOnce(&mut render::Renderer)) {
    RENDERER.with(|slot| {
        if let Ok(mut state) = slot.try_borrow_mut() {
            if let Some(renderer) = state.as_mut() {
                update(renderer);
            }
        }
    });
}

pub(super) fn switching() -> bool {
    RENDERER.with(|slot| slot.try_borrow().is_ok_and(|r| r.as_ref().is_some_and(render::Renderer::switching)))
}

pub(super) unsafe fn begin_switch(hwnd: HWND) {
    if !FULLSCREEN_HIDDEN.get() {
        try_update_renderer(|r| warn("capture card", r.begin_switch(hwnd)));
    }
}

pub(super) fn start_workers(hwnd: HWND, config: &config::Config) -> Result<()> {
    let smtc_handle = smtc::start(hwnd, config).map_err(|err| {
        Error::new(windows::Win32::Foundation::E_FAIL, format!("Cannot start SMTC thread: {err}"))
    })?;
    WORKER.with(|slot| *slot.borrow_mut() = Some(smtc_handle));
    Ok(())
}

// WM_DESTROY may already have stopped SMTC when dispatch returns.
pub(super) fn stop_smtc() {
    if let Some(handle) = WORKER.take() {
        handle.shutdown();
    }
}

pub(super) fn after_dispatch() {
    MAIN_HWND.set(None);
    stop_lyrics();
    if let Some(handle) = AUDIO.take() {
        handle.shutdown();
    }
    stop_smtc();
}

pub(crate) fn sync_audio() {
    let active = !FULLSCREEN_HIDDEN.get()
        && CONFIG.with(|slot| {
            let c = slot.borrow();
            c.spectrum_enabled && (MORPH.get() < 1.0
                || interaction::shown_page().0 == ActiveModule::Music && !crate::notice::active())
                && (MORPH.get() > 0.0 || match c.dock_mode {
                DockMode::Strip => c.strip_spectrum,
                DockMode::MiniLeft | DockMode::MiniRight => c.mini_style == MiniStyle::Capsule,
                _ => true,
            })
        })
        && smtc::shared_snapshot().1.is_some_and(|media| media.status == "Playing");
    // Avoid a dormant COM apartment and thread until a visible meter has
    // actual playback. Keep the worker across pauses and module changes.
    AUDIO.with(|slot| {
        if let Some(handle) = slot.borrow().as_ref() {
            handle.set_active(active);
            return;
        }
        if !active { return; }
        let Some(hwnd) = MAIN_HWND.get() else { return };
        match audio::start(hwnd) {
            Ok(handle) => {
                handle.set_active(true);
                *slot.borrow_mut() = Some(handle);
            }
            Err(err) => log(format_args!("WARN audio worker: {err}")),
        }
    });
}

pub(super) fn stop_quota() {
    if let Some(mut engine) = QUOTA.take() { engine.clear_and_shrink(); }
}

pub(super) fn stop_notifications() {
    if let Some(mut engine) = NOTIFICATIONS.take() { engine.clear_and_shrink(); }
    frame::dismiss_notification();
}

pub(super) fn sync_lyrics(hwnd: HWND) {
    if !CONFIG.with(|slot| slot.borrow().enable_lyrics) { return; }
    let (_, media) = smtc::shared_snapshot();
    LYRICS.with(|slot| slot.borrow_mut().get_or_insert_default().sync(hwnd, media.as_deref()));
}

pub(super) fn replay_lyrics(hwnd: HWND) {
    if !CONFIG.with(|slot| slot.borrow().enable_lyrics) { return; }
    let (_, media) = smtc::shared_snapshot();
    LYRICS.with(|slot| slot.borrow_mut().get_or_insert_default().replay(hwnd, media.as_deref()));
}

pub(super) fn stop_lyrics() {
    if let Some(mut engine) = LYRICS.take() { engine.clear_and_shrink(); }
}

// Only invoked for persisted settings. A preview cannot opt in to the listener,
// trim history or load a todo file. ClipboardStore clamps the limit and clears
// even pinned entries before unregistering, including on unregistration failure.
pub(super) unsafe fn apply_modules(hwnd: HWND, c: &config::Config) -> Result<()> {
    apply_checked_modules(hwnd, c, crate::mail::ProfileSource::Current)
}

pub(super) unsafe fn apply_checked_modules(hwnd: HWND, c: &config::Config, mail: crate::mail::ProfileSource) -> Result<()> {
    // Preview isolates module permissions. Enabling lyrics can therefore
    // change the folded Strip for the first time only on Apply.
    let resize_strip = CONFIG.with(|slot| {
        let old = slot.borrow();
        old.dock_mode == DockMode::Strip && old.strip_lyrics && old.enable_lyrics != c.enable_lyrics
    });
    if resize_strip { begin_switch(hwnd); }
    let (changed, closing, lyrics_changed, reset_notifications) = CONFIG.with(|slot| {
        let mut shown = slot.borrow_mut();
        let flags = |v: &config::Config| (v.enable_shelf, v.enable_todo, v.enable_clipboard, v.clipboard_limit,
            v.enable_quota, v.enable_lyrics, v.lyrics_in_island, v.lyrics_translation, v.karaoke_lyrics,
            v.enable_mail, v.mail_notifications);
        let notification_options = |v: &config::Config|
            (v.enable_notifications, v.notifications_show_body, v.notifications_wpn_db);
        let reset_notifications = notification_options(&shown) != notification_options(c);
        let changed = flags(&shown) != flags(c) || reset_notifications;
        let closing = (shown.enable_notifications && reset_notifications)
            || (shown.enable_shelf && !c.enable_shelf)
            || (shown.enable_todo && !c.enable_todo)
            || (shown.enable_clipboard && !c.enable_clipboard)
            || (shown.enable_mail && !c.enable_mail)
            || (shown.enable_quota && !c.enable_quota)
            || (shown.enable_lyrics && !c.enable_lyrics);
        let lyrics_changed = shown.enable_lyrics != c.enable_lyrics;
        shown.copy_modules_from(c);
        shown.karaoke_lyrics = c.karaoke_lyrics;
        (changed, closing, lyrics_changed, reset_notifications)
    });
    interaction::release_disabled(c);
    if !c.enable_shelf {
        crate::shelf::ROWS.take();
        interaction::DROP_HOVER.set(false);
    }
    if !c.enable_todo { crate::inline_edit::hide(); }
    let session = c.enable_notifications || c.enable_mail;
    if reset_notifications || !session { stop_notifications(); }
    if closing { try_update_renderer(render::Renderer::release_modules); }
    if session {
        if NOTIFICATIONS.with(|slot| slot.borrow().is_none()) {
            NOTIFICATIONS.replace(Some(notifications::Notifications::start(hwnd, c)));
        } else {
            NOTIFICATIONS.with(|slot| {
                if let Some(engine) = slot.borrow_mut().as_mut() { engine.configure_reader(hwnd, c); }
            });
        }
    }
    crate::mail::apply(hwnd, c, mail);
    if c.enable_quota {
        QUOTA.with(|slot| {
            // The initial CONFIG already contains the saved flags on startup.
            slot.borrow_mut().get_or_insert_with(|| {
                let mut engine = quota::Quota::default();
                engine.invalidate_profile();
                engine
            });
        });
    } else {
        stop_quota();
    }
    if lyrics_changed {
        WORKER.with(|slot| {
            if let Some(worker) = slot.borrow().as_ref() { worker.configure(c); }
        });
        if c.enable_lyrics { sync_lyrics(hwnd); } else { stop_lyrics(); }
    }
    let listening = CLIPBOARD.with(|slot| slot.borrow_mut().configure(hwnd, c.enable_clipboard, c.clipboard_limit));
    if listening.is_err() || !c.enable_clipboard || !c.clipboard_win_v {
        crate::clipboard::win_v::stop();
        crate::clipboard::popup::dismiss();
    } else {
        crate::clipboard::popup::refresh();
    }
    if !c.enable_todo {
        if let Some(mut store) = TODOS.take() { store.clear_and_shrink(); }
    }
    if changed {
        interaction::list_changed(true);
        interaction::discard_pointer(hwnd);
        select_module(MODULE.get());
        let shown = CONFIG.with(|slot| slot.borrow().clone());
        if !switching() { warn("place modules", position(hwnd, &shown, true)); }
        warn("update modules", redraw(hwnd));
    }
    listening
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_callback_borrows_only_its_own_slot() {
        NOTIFICATIONS.with(|slot| {
            let _draining = slot.borrow_mut();
            assert!(NOTIFICATIONS.with(|nested| nested.try_borrow_mut().is_err()));
            assert!(CONFIG.with(|config| config.try_borrow().is_ok()));
            assert!(RENDERER.with(|renderer| renderer.try_borrow_mut().is_ok()));
        });
    }
}
