//! Demand-driven frame scheduling: one waitable timer for the card and settings.
use std::cell::Cell;
use std::time::{Duration, Instant};
use windows::core::{Error, Result, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM, WAIT_OBJECT_0};
use windows::Win32::Graphics::Gdi::{
    EnumDisplaySettingsW, GetMonitorInfoW, MonitorFromWindow, DEVMODEW, ENUM_CURRENT_SETTINGS,
    MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{
    CancelWaitableTimer, SetWaitableTimer, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::desktop::FULLSCREEN_HIDDEN;
use crate::interaction::{self, advance_dock, arm_mini_peek, resize_frame_due, DEEP, DEEP_T,
    HOVER, MORPH};
#[cfg(test)]
use crate::interaction::MODULE;
use crate::render::{self, Pace};
use crate::{config, log, settings, smtc, sync_audio, warn, CONFIG, RENDERER, WM_APP_DPI_REDRAW};

#[link(name = "kernel32")]
extern "system" {
    fn CreateWaitableTimerExW(attrs: *const core::ffi::c_void, name: *const u16, flags: u32, access: u32) -> HANDLE;
}

thread_local! {
    pub(crate) static PACE: Cell<Pace> = const { Cell::new(Pace::Idle) };
    pub(crate) static REFRESH_HZ: Cell<u32> = const { Cell::new(60) };
    static MODAL: Cell<bool> = const { Cell::new(false) };
    pub(crate) static FALLBACK_TIMER: Cell<bool> = const { Cell::new(false) };
    static WINDOW_TIMER_MS: Cell<u32> = const { Cell::new(0) };
    static DOCK_DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
    static PAINT_AGAIN: Cell<bool> = const { Cell::new(false) };
}

pub(crate) use crate::notice::dismiss as dismiss_notification;

// The overlay owns only its expiry. On return sample live content at this
// frame's time instead of restoring the caption that was under the badge.
fn caption_for<T>(
    activity: Option<&crate::notice::Activity>,
    sample: impl FnOnce() -> (Option<T>, Option<Instant>),
) -> (Option<T>, Option<Instant>) {
    if let Some(a) = activity { (None, a.until) } else { sample() }
}

fn lyric_target(c: &config::Config, morph: f32, depth: f32, module: render::ActiveModule) -> Option<bool> {
    if !c.enable_lyrics { return None; }
    if module == render::ActiveModule::Music {
        if depth >= 0.5 { return Some(true); }
        if morph > 0.60 { return Some(false); }
    }
    let folded = match c.dock_mode {
        config::DockMode::Island | config::DockMode::IslandTop => c.lyrics_in_island,
        config::DockMode::Strip => c.strip_lyrics,
        _ => false,
    };
    (folded && morph < 0.30).then_some(false)
}

pub(crate) const KARAOKE_PERIOD: Duration = Duration::from_nanos(33_333_334);

pub(crate) fn hold_pixel(elapsed: Duration, delta: f32) -> bool {
    elapsed < KARAOKE_PERIOD || delta.abs() < 1.0
}

pub(crate) fn karaoke_time(caption: &Option<crate::lyrics::Caption>,
    media: Option<&smtc::MediaSnapshot>, now: Instant) -> Option<(Instant, i64)> {
    let crate::lyrics::Caption::Line { .. } = caption.as_ref()? else { return None };
    let t = media.filter(|m| m.advancing())?.timeline?;
    let pos = t.position_ms.saturating_add(now.saturating_duration_since(t.captured_at).as_millis() as i64);
    (pos < t.end_ms).then(|| (now, pos.saturating_sub(t.start_ms)))
}

pub(crate) unsafe fn redraw(hwnd: HWND) -> Result<()> {
    let result = redraw_inner(hwnd);
    if result.is_err() {
        crate::runtime::try_update_renderer(render::Renderer::suspend);
        crate::inline_edit::suspend();
    }
    result
}

unsafe fn redraw_inner(hwnd: HWND) -> Result<()> {
    if FULLSCREEN_HIDDEN.get() {
        dismiss_notification();
        PACE.set(Pace::Idle);
        sync_dock_timer(hwnd, None)?;
        RENDERER.with(|slot| {
            if let Ok(mut state) = slot.try_borrow_mut() {
                if let Some(renderer) = state.as_mut() { renderer.suspend(); }
            }
        });
        return sync_window_timer(hwnd);
    }
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let config = interaction::frame_config();
    let (generation, media) = smtc::shared_snapshot();
    let (expanded, deadline) = advance_dock(hwnd, &config, dpi, generation, media.as_deref());
    let now = Instant::now();
    let notice = crate::notice::presentation(&config, now);
    let (module, peek) = interaction::shown_page();
    let (caption, change) = caption_for(notice.as_ref().map(|n| &n.0), || {
        lyric_target(&config, MORPH.get(), DEEP_T.get(), module)
            .zip(media.as_deref()).and_then(|(deep, m)| {
                let preview = interaction::seek_preview(Some(m));
                crate::LYRICS.with(|slot| slot.borrow().as_ref()
                    .map(|engine| engine.sample(m, now, deep, preview)))
            }).unwrap_or_default()
    });
    // All discrete UI events share the earliest deadline.
    let list = if notice.is_none() { interaction::list_deadline() } else { None };
    let deadline = deadline.into_iter().chain(list).chain(change).min();
    RENDERER.with(|slot| -> Result<()> {
        // WIC/COM and Win32 can dispatch another window message during a frame.
        let Ok(mut state) = slot.try_borrow_mut() else {
            PAINT_AGAIN.set(true);
            return Ok(());
        };
        if let Some(renderer) = state.as_mut() {
            let preview = settings::preview_page();
            // On the docking page leave the chosen dock folded for its own live preview.
            let show_main = expanded || (!interaction::holding_card() && preview.is_some_and(|page| page != 1));
            let shown = settings::media_for_card(media.as_deref(), preview.is_some());
            let frame = if let Some((a, snapshot, index)) = &notice {
                let mail = a.mail_view();
                let view = render::ModuleView { mail: mail.as_deref(), ..a.view(snapshot, *index) };
                renderer.paint(hwnd, &config, dpi, shown, None, show_main || a.until.is_none(),
                    false, render::ActiveModule::Notifications, view, None, None)
            } else if interaction::DROP_HOVER.get() {
                let rows = crate::shelf::ROWS.with(|slot| slot.borrow().clone());
                let view = render::ModuleView { shelf: &rows, drop_hover: true, ..Default::default() };
                renderer.paint(hwnd, &config, dpi, shown, caption, show_main, DEEP.get(), module, view, None, None)
            } else {
                interaction::with_module_view(|view| renderer.paint(hwnd, &config, dpi, shown, caption,
                    show_main, DEEP.get(), module, render::ModuleView { peek, ..view },
                    HOVER.get(), interaction::pressed_button()))
            };
            if PAINT_AGAIN.get() || interaction::is_dragging() || interaction::settling() {
                renderer.presented = None;
            }
            let peek_end = if config.dock_mode.is_mini() && !interaction::holding_card() && frame.is_ok() {
                arm_mini_peek(renderer)
            } else { None };
            let pixel = renderer.lyric_deadline().filter(|_| frame.is_ok() && !FULLSCREEN_HIDDEN.get());
            let volume = renderer.volume.deadline.filter(|_| frame.is_ok() && !FULLSCREEN_HIDDEN.get());
            sync_dock_timer(hwnd, deadline.into_iter().chain(peek_end).chain(pixel).chain(volume).min())?;
            let previous_morph = MORPH.replace(renderer.morph());
            DEEP_T.set(renderer.deep_t());
            if !show_main && renderer.morph() == 0.0 && notice.is_none() {
                interaction::folded(&config);
            }
            if (previous_morph == 0.0) != (renderer.morph() == 0.0)
                || (previous_morph == 1.0) != (renderer.morph() == 1.0) {
                sync_audio();
            }
            let pace = match &frame {
                _ if FULLSCREEN_HIDDEN.get() => {
                    // A fullscreen notification can arrive while paint holds the renderer.
                    renderer.suspend();
                    Pace::Idle
                }
                Ok(_) if interaction::settling() => Pace::High,
                Ok(pace) => *pace,
                Err(_) => Pace::Idle,
            };
            if pace == Pace::Idle && frame.is_ok() && !PAINT_AGAIN.get() && !interaction::pointer_busy()
                && module == render::ActiveModule::Music && notice.is_none() && preview.is_none()
                && renderer.volume.deadline.is_none() && HOVER.get().is_none() {
                renderer.compact_idle_frame(config, media);
            }
            let previous = PACE.replace(pace);
            if IsWindow(hwnd).as_bool() {
                sync_window_timer(hwnd)?;
                if previous == Pace::Idle && pace != Pace::Idle {
                    PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0))?;
                }
            }
            frame?;
        }
        if PAINT_AGAIN.replace(false) {
            PostMessageW(hwnd, WM_APP_DPI_REDRAW, WPARAM(0), LPARAM(0))?;
        }
        Ok(())
    })?;
    if PAINT_AGAIN.get() { return Ok(()); }
    interaction::sync_inline(hwnd)
}

pub(crate) unsafe fn refresh_hz(hwnd: HWND) -> u32 {
    monitor_refresh_hz(hwnd).clamp(60, 360)
}

pub(crate) unsafe fn monitor_refresh_hz(hwnd: HWND) -> u32 {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    let mut dm = DEVMODEW::default();
    dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let found = GetMonitorInfoW(monitor, (&mut mi as *mut MONITORINFOEXW).cast()).as_bool()
        && EnumDisplaySettingsW(PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool();
    if !found && !EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
        return 60;
    }
    if dm.dmDisplayFrequency > 1 { dm.dmDisplayFrequency } else { 60 }
}

pub(crate) struct FrameTimer { handle: HANDLE, pub(crate) high_res: bool }

impl FrameTimer {
    pub(crate) unsafe fn new() -> Option<Self> {
        for flags in [CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, 0] {
            let handle = CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), flags, TIMER_ALL_ACCESS.0);
            if !handle.is_invalid() { return Some(Self { handle, high_res: flags != 0 }); }
        }
        None
    }
}

impl Drop for FrameTimer {
    fn drop(&mut self) {
        unsafe { let _ = CloseHandle(self.handle); }
    }
}

fn frame_interval(pace: Pace) -> Option<Duration> {
    match pace {
        Pace::Idle => return None,
        Pace::Mini => return Some(render::MINI_PERIOD),
        Pace::Progress => return Some(render::PROGRESS_PERIOD),
        _ => (),
    }
    let mode = CONFIG.with(|slot| slot.borrow().fps_mode);
    Some(animation_interval(mode, REFRESH_HZ.get(), pace == Pace::High))
}

pub(crate) fn animation_interval(mode: config::FpsMode, hz: u32, adaptive_high: bool) -> Duration {
    use crate::config::FpsMode::*;
    Duration::from_nanos(match mode {
        Native => 1_000_000_000 / u64::from(hz),
        Adaptive if adaptive_high => 1_000_000_000 / u64::from(hz),
        Fps30 => 33_333_333,
        _ => 16_666_667,
    })
}

pub(crate) unsafe fn sync_dock_timer(hwnd: HWND, deadline: Option<Instant>) -> Result<()> {
    let previous = DOCK_DEADLINE.get();
    if previous == deadline { return Ok(()); }
    if let Some(deadline) = deadline {
        if previous.is_some_and(|old| old.max(deadline).duration_since(old.min(deadline)) < Duration::from_millis(1)) {
            return Ok(());
        }
        let delay = deadline.saturating_duration_since(Instant::now()).as_nanos().div_ceil(1_000_000);
        if SetTimer(hwnd, 2, delay.max(1) as u32, None) == 0 { return Err(Error::from_win32()); }
    } else {
        KillTimer(hwnd, 2)?;
    }
    DOCK_DEADLINE.set(deadline);
    Ok(())
}

fn window_timer_ms(pace: Pace, period: Option<Duration>, modal: bool, fallback: bool) -> u32 {
    match period {
        Some(_) if modal && !matches!(pace, Pace::Mini | Pace::Progress) => 15,
        Some(step) if (modal || fallback) && matches!(pace, Pace::Mini | Pace::Progress) =>
            step.as_nanos().div_ceil(1_000_000) as u32,
        Some(step) if fallback => ((step.as_nanos() + 500_000) / 1_000_000) as u32,
        _ => 0,
    }
}

// Only the compatibility path and system-owned modal loops use WM_TIMER for frames.
pub(crate) unsafe fn sync_window_timer(hwnd: HWND) -> Result<()> {
    let pace = PACE.get();
    let ms = window_timer_ms(pace, frame_interval(pace), MODAL.get(), FALLBACK_TIMER.get());
    if WINDOW_TIMER_MS.get() == ms { return Ok(()); }
    if ms == 0 {
        KillTimer(hwnd, 1)?;
    } else if SetTimer(hwnd, 1, ms, None) == 0 {
        return Err(Error::from_win32());
    }
    WINDOW_TIMER_MS.set(ms);
    Ok(())
}

pub(crate) unsafe fn modal<T>(hwnd: HWND, run: impl FnOnce() -> T) -> T {
    let previous = MODAL.replace(true);
    warn("modal timer", sync_window_timer(hwnd));
    let result = run();
    MODAL.set(previous);
    if IsWindow(hwnd).as_bool() { warn("restore frame timer", sync_window_timer(hwnd)); }
    result
}

unsafe fn is_dialog_message(msg: &MSG) -> bool {
    settings::is_dialog_message(msg) || settings::is_welcome_message(msg)
}

pub(crate) unsafe fn dispatch_messages(hwnd: HWND, mut timer: Option<FrameTimer>) -> Result<()> {
    let mut msg = MSG::default();
    let mut main_period = None;
    let mut main_deadline = Instant::now();
    let mut armed_for = None;
    let mut starting = true;
    FALLBACK_TIMER.set(timer.is_none());
    loop {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT { return Ok(()); }
            if is_dialog_message(&msg) { continue; }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        // Run the existing one-shot startup trim only after the tray, first
        // SMTC snapshot and cover animation have finished using their scratch
        // pages. No timer, per-track trims or repeated evictions during playback.
        if starting && PACE.get() != Pace::High && smtc::initial_scan_handled() {
            starting = false;
            crate::trim_memory();
        }
        sync_window_timer(hwnd)?;
        let interval = frame_interval(PACE.get());
        if let Some(step) = interval.filter(|_| main_period != interval) {
            main_deadline = Instant::now() + step;
        }
        main_period = interval;
        if let Some(clock) = timer.as_ref() {
            let deadline = interval.map(|_| main_deadline).into_iter()
                .chain(DOCK_DEADLINE.get()).chain(settings::frame_deadline()).min();
            if let Some(deadline) = deadline {
                if armed_for != Some(deadline) {
                    let due = -(deadline.saturating_duration_since(Instant::now())
                        .as_nanos().div_ceil(100) as i64).max(1);
                    if let Err(err) = SetWaitableTimer(clock.handle, &due, 0, None, None, false) {
                        log(format_args!("WARN frame timer unavailable: {err}"));
                        timer = None;
                        FALLBACK_TIMER.set(true);
                        settings::enable_fallback_timer();
                        continue;
                    }
                    armed_for = Some(deadline);
                }
                let wake = MsgWaitForMultipleObjects(Some(&[clock.handle]), false, INFINITE, QS_ALLINPUT);
                if wake == WAIT_OBJECT_0 {
                    armed_for = None;
                    // SetTimer also covers native modal loops and the low-res fallback.
                    // Consume the same deadline just once, bypassing the progress gate.
                    let now = Instant::now();
                    let timed = DOCK_DEADLINE.get().is_some_and(|due| due <= now);
                    if timed {
                        warn("card deadline", sync_dock_timer(hwnd, None).and_then(|_| redraw(hwnd)));
                    }
                    if let Some(step) = interval.filter(|_| main_deadline <= now) {
                        if !timed { warn("animation frame", redraw_timer(hwnd)); }
                        main_deadline += step;
                        let now = Instant::now();
                        if matches!(PACE.get(), Pace::Mini | Pace::Progress) || main_deadline <= now {
                            main_deadline = now + step;
                        }
                    }
                    settings::draw_due();
                } else if wake.0 != WAIT_OBJECT_0.0 + 1 {
                    return Err(Error::from_win32());
                }
                continue;
            }
            if armed_for.take().is_some() { CancelWaitableTimer(clock.handle)?; }
        }
        match GetMessageW(&mut msg, None, 0, 0).0 {
            -1 => return Err(Error::from_win32()),
            0 => return Ok(()),
            _ if !is_dialog_message(&msg) => {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            _ => (),
        }
    }
}

pub(crate) unsafe fn handle_timer(hwnd: HWND, id: usize) -> bool {
    match id {
        1 => {
            if WINDOW_TIMER_MS.get() != 0 { warn("animation frame", redraw_timer(hwnd)); }
        }
        2 => {
            if DOCK_DEADLINE.get().is_some() {
                warn("dock deadline", sync_dock_timer(hwnd, None).and_then(|_| redraw(hwnd)));
            }
        }
        _ => return false,
    }
    true
}

pub(crate) unsafe fn stop_timers(hwnd: HWND) {
    if WINDOW_TIMER_MS.replace(0) != 0 { warn("stop animation", KillTimer(hwnd, 1)); }
    warn("stop dock deadline", sync_dock_timer(hwnd, None));
}

fn timeline_visible(c: &config::Config, morph: f32, depth: f32, module: render::ActiveModule) -> bool {
    morph < 1.0 || (module == render::ActiveModule::Music && (c.progress_enabled || depth >= 0.5))
}

unsafe fn progress_due(hwnd: HWND, media: &smtc::MediaSnapshot, now: Instant) -> bool {
    let dpi = GetDpiForWindow(hwnd);
    RENDERER.with(|slot| {
        let Ok(renderer) = slot.try_borrow() else { return true };
        renderer.as_ref().is_none_or(|r| CONFIG.with(|c| r.progress_due(&c.borrow(), dpi, media, now)))
    })
}

// Do not restart a lyric lookup, audio capture or shell/settings work on
// position samples. A seek may change the line within a single progress pixel.
pub(crate) unsafe fn timeline_changed(hwnd: HWND, change: smtc::Change) -> Result<()> {
    if FULLSCREEN_HIDDEN.get() || crate::notice::active() || interaction::is_dragging() { return Ok(()); }
    let (m, d, module) = (MORPH.get(), DEEP_T.get(), interaction::shown_page().0);
    let (visible, lyric) = CONFIG.with(|s| {
        let c = s.borrow();
        (timeline_visible(&c, m, d, module), lyric_target(&c, m, d, module))
    });
    if !visible && lyric.is_none() { return Ok(()); }
    let Some(media) = smtc::shared_snapshot().1 else { return Ok(()) };
    let now = Instant::now();
    if change == smtc::Change::Clock || visible && progress_due(hwnd, &media, now) {
        return redraw_frame(hwnd);
    }
    if let Some(deep) = lyric {
        if change == smtc::Change::Seek { return redraw_frame(hwnd); }
        let preview = interaction::seek_preview(Some(&media));
        let (caption, next) = crate::LYRICS.with(|s| s.borrow().as_ref()
            .map(|l| l.sample(&media, now, deep, preview)).unwrap_or_default());
        let changed = RENDERER.with(|s| s.try_borrow().map_or(true, |r|
            r.as_ref().is_some_and(|r| r.caption_changed(&caption))));
        if changed { return redraw_frame(hwnd); }
        if let Some(at) = next {
            // Only shorten the deadline: never disarm an earlier dock event.
            sync_dock_timer(hwnd, Some(DOCK_DEADLINE.get().map_or(at, |old| old.min(at))))?;
        }
    }
    Ok(())
}

unsafe fn redraw_timer(hwnd: HWND) -> Result<()> {
    if PACE.get() == Pace::Progress && !interaction::is_dragging() {
        if let Some(media) = smtc::shared_snapshot().1 {
            if !progress_due(hwnd, &media, Instant::now()) { return Ok(()); }
        }
    }
    redraw_frame(hwnd)
}

pub(crate) unsafe fn redraw_frame(hwnd: HWND) -> Result<()> {
    if resize_frame_due() { redraw(hwnd) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notice::{current, eligible as notification_eligible, show as show_notification};

    #[test]
    fn disabled_lyrics_never_fetch_or_arm_a_frame_and_only_visible_views_request_lines() {
        use config::DockMode::*;
        use render::ActiveModule::*;
        let mut c = config::Config { dock_mode: Island, ..Default::default() };
        CONFIG.with(|slot| *slot.borrow_mut() = c.clone());
        crate::sync_lyrics(HWND::default());
        assert!(crate::LYRICS.with(|slot| slot.borrow().is_none()));
        assert_eq!(lyric_target(&c, 0.0, 0.0, Music), None);
        assert_eq!(lyric_target(&c, 1.0, 1.0, Music), None);
        c.enable_lyrics = true;
        for mode in [Island, IslandTop] {
            c.dock_mode = mode;
            assert_eq!(lyric_target(&c, 0.0, 0.0, Todo), Some(false));
            assert_eq!(lyric_target(&c, 1.0, 0.0, Music), Some(false));
            assert_eq!(lyric_target(&c, 1.0, 1.0, Clipboard), None);
        }
        c.lyrics_in_island = false;
        assert_eq!(lyric_target(&c, 0.0, 0.0, Music), None);
        assert_eq!(lyric_target(&c, 1.0, 1.0, Music), Some(true));
        c.dock_mode = Strip;
        assert_eq!(lyric_target(&c, 0.0, 0.0, Music), None);
        c.strip_lyrics = true;
        assert_eq!(lyric_target(&c, 0.0, 0.0, Todo), Some(false));
        assert_eq!(lyric_target(&c, 0.30, 0.0, Music), None);
        c.dock_mode = MiniRight;
        c.lyrics_in_island = true;
        assert_eq!(lyric_target(&c, 0.0, 0.0, Music), None);
    }

    #[test]
    fn notification_deadline_is_one_shot_and_never_replays_after_hiding() {
        use config::DockMode::*;
        let now = Instant::now();
        let mut c = config::Config { dock_mode: Island, enable_notifications: true, ..Default::default() };
        MORPH.set(0.0);
        for dock in [Island, IslandTop] {
            c.dock_mode = dock;
            assert!(notification_eligible(&c));
            show_notification(1, "1 条 · A".into(), now);
            let until = now + Duration::from_secs(3);
            assert_eq!(current(&c, now).and_then(|a| a.until), Some(until));
            let last = until - Duration::from_millis(1);
            let before = current(&c, last);
            let muted = caption_for(before.as_ref(), || (Some("old"), None));
            assert_eq!(muted, (None, Some(until)));
            let expired = current(&c, until);
            assert!(expired.is_none());
            assert_eq!(caption_for(expired.as_ref(), || (Some("current"), None)), (Some("current"), None));
            assert!(!dismiss_notification());
            show_notification(2, "1 条 · B".into(), now);
            FULLSCREEN_HIDDEN.set(true);
            assert!(current(&c, now).is_none());
            FULLSCREEN_HIDDEN.set(false);
            assert!(current(&c, now).is_none());
            show_notification(3, "1 条 · C".into(), now);
            DEEP.set(true);
            assert!(current(&c, now).is_none());
            DEEP.set(false);
            assert!(current(&c, now).is_none());
        }
        for dock in [MiniLeft, MiniRight, Strip, Floating] {
            c.dock_mode = dock;
            assert!(!notification_eligible(&c));
        }
        c.dock_mode = Island;
        c.enable_notifications = false;
        assert!(!notification_eligible(&c));
        assert!(PACE.get() == Pace::Idle);
    }

    #[test]
    fn closing_notifications_drops_the_snapshot_badge_and_expanded_canvas_requirement() {
        use render::ActiveModule::{Music, Notifications};
        let mut c = config::Config { enable_notifications: true, enable_shelf: false, ..Default::default() };
        for _ in 0..3 {
            c.enable_notifications = true;
            CONFIG.with(|slot| *slot.borrow_mut() = c.clone());
            crate::NOTIFICATIONS.replace(Some(crate::notifications::Notifications::default()));
            crate::select_module(Notifications);
            assert_eq!(MODULE.get(), Notifications);
            assert!(interaction::with_module_view(|v| v.notifications.is_some()));
            let large = render::physical_size(&c, 1.0);
            show_notification(4, "test".into(), Instant::now());
            crate::stop_notifications();
            assert!(!dismiss_notification());
            c.enable_notifications = false;
            CONFIG.with(|slot| *slot.borrow_mut() = c.clone());
            crate::select_module(MODULE.get());
            assert_eq!(MODULE.get(), Music);
            assert!(crate::NOTIFICATIONS.with(|slot| slot.borrow().is_none()));
            assert!(interaction::with_module_view(|v| v.notifications.is_none()));
            assert!(render::physical_size(&c, 1.0).cy < large.cy);
            assert_eq!(interaction::list_deadline(), None);
        }
    }

    #[test]
    fn quota_snapshots_are_event_only_and_detach_when_disabled() {
        use render::ActiveModule::{Music, Quota};
        let mut c = config::Config { enable_shelf: false, ..Default::default() };
        CONFIG.with(|slot| *slot.borrow_mut() = c.clone());
        crate::select_module(Quota);
        assert_eq!(MODULE.get(), Music);
        assert!(!crate::refresh_quota(false));
        assert!(crate::QUOTA.with(|slot| slot.borrow().is_none()));

        // Simulate an enabled engine without a window or provider I/O.
        c.enable_quota = true;
        CONFIG.with(|slot| *slot.borrow_mut() = c.clone());
        crate::QUOTA.with(|slot| *slot.borrow_mut() = Some(crate::quota::Quota::default()));
        crate::select_module(Quota);
        assert_eq!(MODULE.get(), Quota);
        assert!(interaction::with_module_view(|v| v.quota.is_some()));
        assert_eq!(interaction::list_deadline(), None);
        assert_eq!(lyric_target(&c, 1.0, 1.0, Quota), None);
        let expanded = render::physical_size(&c, 1.0);

        c.enable_quota = false;
        CONFIG.with(|slot| *slot.borrow_mut() = c.clone());
        crate::stop_quota();
        crate::select_module(MODULE.get());
        assert_eq!(MODULE.get(), Music);
        assert!(crate::QUOTA.with(|slot| slot.borrow().is_none()));
        assert!(interaction::with_module_view(|v| v.quota.is_none()));
        assert!(render::physical_size(&c, 1.0).cy < expanded.cy);
    }

    #[test]
    fn idle_never_arms_a_window_timer_and_native_frames_need_one_only_as_fallback() {
        for (modal, fallback) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(window_timer_ms(Pace::Idle, frame_interval(Pace::Idle), modal, fallback), 0);
        }
        let period = Some(animation_interval(config::FpsMode::Native, 165, true));
        assert_eq!(window_timer_ms(Pace::High, period, false, false), 0);
        assert_eq!(window_timer_ms(Pace::High, period, true, false), 15);
        assert_eq!(window_timer_ms(Pace::High, period, false, true), 6);
        for pace in [Pace::Mini, Pace::Progress] {
            let step = Some(Duration::from_micros(100_001));
            assert_eq!(window_timer_ms(pace, step, true, false), 101);
            assert_eq!(window_timer_ms(pace, step, false, true), 101);
        }
    }

    #[test]
    fn pure_position_samples_leave_unrelated_visible_cards_idle() {
        use render::ActiveModule::*;
        let mut c = config::Config { progress_enabled: true, enable_lyrics: true, ..Default::default() };
        for module in [Todo, Clipboard, Quota, Notifications, Shelf] {
            for depth in [0.0, 1.0] {
                assert!(!timeline_visible(&c, 1.0, depth, module));
                assert_eq!(lyric_target(&c, 1.0, depth, module), None);
            }
            assert!(timeline_visible(&c, 0.0, 0.0, module));
        }
        assert!(timeline_visible(&c, 1.0, 0.0, Music));
        c.progress_enabled = false;
        assert!(!timeline_visible(&c, 1.0, 0.0, Music));
        assert!(timeline_visible(&c, 1.0, 1.0, Music));
        assert_eq!(lyric_target(&c, 1.0, 1.0, Music), Some(true));
    }
}
