#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod clipboard;
#[cfg(test)]
mod startup_tests;
mod config;
mod desktop;
mod frame;
mod inline_edit;
mod interaction;
mod lyrics;
mod mail;
mod netease_cdp;
mod netease_log;
mod notice;
mod notifications;
mod quota;
mod render;
mod runtime;
mod settings;
mod shelf;
mod smtc;
mod todo;
mod updater;
mod win32;
mod winhttp;

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use clipboard::Clipboard as ClipboardStore;
use todo::TodoList as TodoStore;
use desktop::{apply_topmost, install_tray, menu, raise_above_taskbar, sync_fullscreen,
    FULLSCREEN_HIDDEN, WM_APP_SYNC_FOREGROUND, WM_APP_TRAY};
use frame::{dispatch_messages, redraw, refresh_hz, FrameTimer, PACE, REFRESH_HZ};
use interaction::{finish_resize, on_card, position, DEEP_T, MODULE, MORPH};
use render::{ActiveModule, Pace};
use runtime::{
    apply_modules, replay_lyrics, stop_lyrics, stop_notifications, stop_quota, sync_audio, sync_lyrics,
    CLIPBOARD, CONFIG, LYRICS, MAIN_HWND, NOTIFICATIONS, QUOTA, RENDERER, TODOS, WORKER,
};
use windows::core::{w, Error, Result};
use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize, RegisterDragDrop, RevokeDragDrop};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::*;

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> HANDLE;
    fn GetProcessHeap() -> HANDLE;
    fn HeapCompact(heap: HANDLE, flags: u32) -> usize;
    fn HeapSetInformation(heap: HANDLE, class: i32, info: *const core::ffi::c_void, len: usize) -> i32;
    fn SetProcessWorkingSetSize(process: HANDLE, min: usize, max: usize) -> i32;
}

pub(crate) unsafe fn trim_memory() {
    use windows::Win32::System::SystemServices::{HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION, HEAP_OPTIMIZE_RESOURCES_INFORMATION};
    // HeapOptimizeResources asks Windows to decommit unused heap pages,
    // including free LFH blocks left over from startup or the settings UI.
    let info = HEAP_OPTIMIZE_RESOURCES_INFORMATION { Version: HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION, Flags: 0 };
    if HeapSetInformation(HANDLE::default(), 3, std::ptr::from_ref(&info).cast(), std::mem::size_of_val(&info)) == 0 {
        let heap = GetProcessHeap();
        if !heap.is_invalid() { HeapCompact(heap, 0); }
    }
    SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
}

pub(crate) const WM_APP_MEDIA_UPDATE: u32 = WM_APP + 1;
pub(crate) const WM_APP_AUDIO_ACTIVE: u32 = WM_APP + 6;
const WM_APP_RELOAD_CONFIG: u32 = WM_APP + 4;
const VK_ESCAPE_KEY: usize = 0x1B;
static LOG: OnceLock<Mutex<File>> = OnceLock::new();
const WM_APP_DPI_REDRAW: u32 = WM_APP + 2;

pub(crate) fn log(message: std::fmt::Arguments<'_>) {
    if let Some(lock) = LOG.get() {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let mut file = lock.lock().unwrap_or_else(|err| err.into_inner());
        let _ = writeln!(file, "[{}.{:03}] {}", now.as_secs(), now.subsec_millis(), message);
        let _ = file.flush();
    }
}

// Session-local identity follows a row across insertions, sorts and snapshots.
// It is never derived from private text or added to the on-disk format.
fn next_row_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

// A frame may hold the old vector across a reentrant Win32 callback. Detach
// instead of cloning its strings just to free them.
fn clear_rows<T>(rows: &mut std::rc::Rc<Vec<T>>) {
    if let Some(items) = std::rc::Rc::get_mut(rows) {
        items.clear();
        items.shrink_to_fit();
    } else {
        *rows = Default::default();
    }
}

fn diagnostics_enabled(args: impl Iterator<Item = std::ffi::OsString>) -> bool {
    args.eq([std::ffi::OsString::from("--diagnostics")])
}

fn is_normal_launch<I, S>(args: I, update_resume: bool) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    !update_resume && args.into_iter().next().is_none()
}

fn should_show_welcome(normal_launch: bool, source: config::ConfigSource) -> bool {
    normal_launch && source == config::ConfigSource::CreatedDefault
}

fn init_log() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let path = exe.with_file_name("debug.log");
    let old_size = path.metadata().map(|m| m.len()).unwrap_or(0);
    let rotate = old_size > 512 * 1024;
    let file = if rotate {
        OpenOptions::new().write(true).create(true).truncate(true).open(&path)?
    } else {
        OpenOptions::new().create(true).append(true).open(&path)?
    };
    let _ = LOG.set(Mutex::new(file));
    std::panic::set_hook(Box::new(|info| {
        if let Some(at) = info.location() {
            log(format_args!("PANIC {}:{}", at.file(), at.line()));
        }
    }));
    if rotate { log(format_args!("Rotated debug.log ({} KB)", old_size / 1024)); }
    log(format_args!("Starting Cattleya {} PID={}", updater::TAG, std::process::id()));
    Ok(())
}

fn main() -> ExitCode {
    if let Some(code) = notifications::cli() { return code; }
    let Ok(backup) = updater::resume() else { return ExitCode::FAILURE };
    if diagnostics_enabled(std::env::args_os().skip(1)) {
        // Installation folders are often read-only. Logging is never required.
        let _ = init_log();
    }
    let normal_launch = is_normal_launch(std::env::args_os().skip(1), backup.is_some());
    let recovery = backup.as_ref().map(|backup| backup.path().to_owned());
    match unsafe { run(backup, normal_launch) } {
        Ok(()) => {
            log(format_args!("Clean exit: window class unregistered and GDI resources released"));
            ExitCode::SUCCESS
        }
        Err(error) => {
            log(format_args!("Startup or message loop failed: {error}"));
            if let Some(path) = recovery.filter(|p| p.is_file()) {
                let text: Vec<u16> = format!(
                    "更新后启动失败：{error}\n\n旧版备份：{}\n关闭此窗口后，先移开新版 EXE，再把备份改回原 EXE 文件名。",
                    path.display(),
                ).encode_utf16().chain([0]).collect();
                unsafe {
                    let _ = MessageBoxW(HWND::default(), windows::core::PCWSTR(text.as_ptr()),
                        w!("Cattleya 更新"), MB_ICONERROR | MB_SETFOREGROUND);
                }
            }
            ExitCode::FAILURE
        }
    }
}

unsafe fn run(backup: Option<updater::Backup>, normal_launch: bool) -> Result<()> {
    let awareness = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    match awareness {
        Ok(()) => log(format_args!("SetProcessDpiAwarenessContext(PerMonitorAwareV2): OK")),
        Err(err) => log(format_args!("WARN SetProcessDpiAwarenessContext(PerMonitorAwareV2) failed: {err}")),
    }
    let module = GetModuleHandleW(None)?;
    let instance = HINSTANCE::from(module);
    let cursor = LoadCursorW(None, IDC_ARROW)?;
    let (loaded, config_source) = config::Config::load();
    let config = with_system_autostart(loaded);
    let show_welcome = should_show_welcome(normal_launch, config_source);
    CONFIG.with(|slot| *slot.borrow_mut() = config.clone());
    let class_name = w!("CattleyaWindowClass");
    let icon = desktop::window_icon(instance);
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        hIcon: icon.handle,
        hCursor: cursor,
        hbrBackground: HBRUSH::default(),
        lpszClassName: class_name,
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 {
        let error = Error::from_win32();

        return Err(error);
    }

    let mut style = WS_EX_TOOLWINDOW | WS_EX_LAYERED;
    if config.click_through { style |= WS_EX_TRANSPARENT; }
    let result = OleInitialize(None).and_then(|()| {
        let seed = interaction::startup_monitor_point(&config);
        let (x, y, width, height) = seed.map_or((config.x, config.y, config.width, config.height),
            |p| (p.x, p.y, 1, 1));
        let result = CreateWindowExW(
            style, class_name, w!("Cattleya"), WS_POPUP, x, y, width, height, None, None, instance, None,
        ).and_then(|hwnd| {
            let result = show_and_dispatch(hwnd, &config, backup, seed.is_some(), show_welcome);
            if IsWindow(hwnd).as_bool() { destroy_main(hwnd)?; }
            result
        });
        RENDERER.with(|slot| slot.borrow_mut().take());
        OleUninitialize();
        result
    });
    UnregisterClassW(class_name, instance)?;
    result
}

unsafe fn show_and_dispatch(
    hwnd: HWND, config: &config::Config, backup: Option<updater::Backup>, monitor_seeded: bool, show_welcome: bool,
) -> Result<()> {
    if !monitor_seeded {
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 { return Err(Error::from_win32()); }
        let scale = dpi as f32 / 96.0;
        SetWindowPos(hwnd, None, (config.x as f32 * scale).round() as i32, (config.y as f32 * scale).round() as i32,
            0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)?;
    }
    let initial=if config.dock_mode.is_free() {1.0} else {0.0};
    let renderer = render::Renderer::new(initial)?;
    MORPH.set(initial);
    if monitor_seeded {
        // Move the full canvas in one operation. A 1px HWND moved to a
        // transparent Mini/Strip origin alone can briefly enter another screen.
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 { return Err(Error::from_win32()); }
        let at = interaction::configured_origin(hwnd, config, dpi, initial, 0.0)?;
        let size = render::physical_size(config, render::effective_scale(config, dpi));
        SetWindowPos(hwnd, None, at.x, at.y, size.cx, size.cy, SWP_NOZORDER | SWP_NOACTIVATE)?;
    } else {
        position(hwnd, config, true)?;
    }
    RENDERER.with(|slot| *slot.borrow_mut() = Some(renderer));
    MAIN_HWND.set(Some(hwnd));
    match RegisterDragDrop(hwnd, &shelf::target(hwnd)) {
        Ok(()) => shelf::REGISTERED.set(Some(hwnd)),
        Err(err) => log(format_args!("WARN RegisterDragDrop: {err}")),
    }
    warn("register hotkeys", desktop::sync_hotkeys(hwnd, Some(config)));
    warn("configure modules", apply_modules(hwnd, config));
    let _hooks = desktop::install_event_hooks();
    apply_topmost(hwnd, config.always_on_top)?;
    sync_fullscreen(hwnd)?;
    if !FULLSCREEN_HIDDEN.get() {
        redraw(hwnd)?;
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    let dpi = GetDpiForWindow(hwnd);
    let mut bounds = RECT::default();
    GetWindowRect(hwnd, &mut bounds)?;
    let timer = FrameTimer::new();
    let hz = refresh_hz(hwnd);
    REFRESH_HZ.set(hz);
    let high_res = timer.as_ref().is_some_and(|t| t.high_res);
    log(format_args!("HWND={:?} Window DPI={dpi} scale={:.4} physical={}x{} px refresh={hz}Hz high_res_timer={high_res}",
        hwnd.0, render::effective_scale(config, dpi), bounds.right-bounds.left, bounds.bottom-bounds.top));
    raise_above_taskbar(hwnd);
    runtime::start_workers(hwnd, config)?;
    sync_audio();
    let result = install_tray(hwnd).and_then(|registered| {
        if let Some(old) = backup.filter(|_| registered) {
            if let Err(err) = old.cleanup() { log(format_args!("WARN retained update backup: {err}")); }
        }
        if show_welcome {
            warn("open welcome", settings::open_welcome(hwnd));
        }
        dispatch_messages(hwnd, timer)
    });
    runtime::after_dispatch();
    result
}

unsafe fn destroy_main(hwnd: HWND) -> Result<()> {
    if shelf::REGISTERED.take() == Some(hwnd) {
        warn("revoke shelf", RevokeDragDrop(hwnd));
    }
    DestroyWindow(hwnd)
}

fn warn(operation: &str, result: Result<()>) {
    if let Err(err) = result { log(format_args!("WARN {operation}: {err}")); }
}

unsafe fn set_click_through(hwnd: HWND, locked: bool) -> Result<()> {
    let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    let bit = WS_EX_TRANSPARENT.0 as isize;
    if style == 0 { return Err(Error::from_win32()); }
    let next = if locked { style | bit } else { style & !bit };
    if next != style && SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next) == 0 {
        return Err(Error::from_win32());
    }
    Ok(())
}

fn with_system_autostart(mut c: config::Config) -> config::Config {
    match desktop::autostart_enabled() {
        Ok(enabled) => c.autostart = enabled,
        Err(err) => log(format_args!("WARN reading autostart: {err}")),
    }
    c
}

pub(crate) fn select_module(requested: ActiveModule) {
    let module = CONFIG.with(|slot| requested.resolve(&slot.borrow()));
    if inline_edit::is_open() && module != MODULE.get() { return; }
    if module == ActiveModule::Todo {
        TODOS.with(|slot| {
            if slot.borrow().is_none() {
                match TodoStore::load() {
                    Ok(list) => *slot.borrow_mut() = Some(list),
                    Err(err) => log(format_args!("WARN loading todos: {err}")),
                }
            }
        });
    }
    if MODULE.replace(module) != module {
        interaction::list_changed(true);
        interaction::HOVER.set(None);
        sync_audio();
    }
}

// Only a clicked tab or tray command enters a task. Wheel navigation and
// presentation restoration use select_module, which never starts a request.
pub(crate) fn enter_module(requested: ActiveModule) {
    select_module(requested);
    if requested == ActiveModule::Quota && MODULE.get() == requested && refresh_quota(false) {
        interaction::list_changed(false);
    }
}

fn refresh_quota(manual: bool) -> bool {
    let Some(hwnd) = MAIN_HWND.get() else { return false };
    QUOTA.with(|slot| slot.borrow_mut().as_mut().is_some_and(|q| q.refresh(hwnd, manual)))
}

// Saving a profile replaces the entire request generation, even during a fetch.
// Only apply_modules may create an engine; editing cannot opt a user into quota.
unsafe fn reload_quota_after_edit() {
    QUOTA.with(|slot| {
        if let Some(engine) = slot.borrow_mut().as_mut() {
            engine.invalidate_profile();
        }
    });
    runtime::try_update_renderer(render::Renderer::invalidate_quota);
    if MODULE.get() == ActiveModule::Quota {
        interaction::list_changed(true);
        if let Some(hwnd) = MAIN_HWND.get().filter(|_| MORPH.get() > 0.0) {
            warn("quota profile changed", redraw(hwnd));
        }
    }
}

// Only the UI thread resolves a live window or drains an owned queue. No
// pointer or caller-supplied text is accepted through a window message.
unsafe fn receive_notification(event: notifications::Event) {
    let Some(hwnd) = MAIN_HWND.get() else { return };
    let change = NOTIFICATIONS.with(|slot| {
        let mut state = slot.try_borrow_mut().ok()?;
        let engine = state.as_mut()?;
        let before = engine.snapshot().rows.first().map(|r| r.id);
        if !engine.receive(event) { return None; }
        // A database status change is not a new notification.
        let snapshot = engine.snapshot();
        let badge = if before != snapshot.rows.first().map(|r| r.id)
            && CONFIG.with(|c| notice::eligible(&c.borrow()))
            && IsWindowVisible(hwnd).as_bool() && engine.session_unlocked()
        {
            snapshot.rows.first().map(|row| (row.id, render::island_badge(row)))
        } else { None };
        Some(badge)
    });
    let Some(badge) = change else { return };
    let mut repaint = notice::active(); // The active ID could have fallen out of the history.
    if let Some((id, text)) = badge {
        notice::show(id, text, std::time::Instant::now());
        repaint = true;
    }
    if MODULE.get() == ActiveModule::Notifications {
        interaction::list_changed(false);
        repaint |= MORPH.get() > 0.0;
    }
    if repaint && !FULLSCREEN_HIDDEN.get() { warn("notification ready", redraw(hwnd)); }
}

pub(crate) unsafe fn reload_with(
    hwnd: HWND,
    loaded: config::Config,
    prepare_mail: impl FnOnce(&config::Config) -> mail::Checked<Option<mail::Profile>>,
    preview: impl FnOnce(HWND, &config::Config) -> Result<()>,
    apply: impl FnOnce(HWND, &config::Config, Option<mail::Profile>),
) -> Result<()> {
    if !render::card_size_within_budget(&loaded, GetDpiForWindow(hwnd)) {
        return Err(Error::new(windows::Win32::Foundation::E_INVALIDARG, "配置尺寸超出当前显示器的位图预算，未更改设置。"));
    }
    let mail = prepare_mail(&loaded).map_err(|reason| {
        Error::new(windows::Win32::Foundation::E_FAIL, format!("{reason}，未更改现有设置和记录。"))
    })?;
    let hotkeys = desktop::prepare_hotkeys(hwnd, Some(&loaded), false)?;
    if !loaded.enable_todo && !inline_edit::finish(false) {
        warn("show pending todo", redraw(hwnd));
        return Err(Error::new(windows::Win32::Foundation::E_FAIL, "请先保存或取消待办草稿。"));
    }
    preview(hwnd, &loaded)?;
    hotkeys.commit();
    apply(hwnd, &loaded, mail);
    Ok(())
}

unsafe fn reload(hwnd: HWND) -> Result<()> {
    let loaded = with_system_autostart(config::Config::reload().map_err(|err| {
        Error::new(windows::Win32::Foundation::E_FAIL, format!("无法读取 config.ini，未更改现有设置：{err}"))
    })?);
    reload_with(
        hwnd,
        loaded,
        mail::prepare_reload,
        |hwnd, loaded| unsafe { preview_settings(hwnd, loaded) },
        |hwnd, loaded, mail| unsafe {
            warn("reload modules", runtime::apply_checked_modules(hwnd, loaded, mail::ProfileSource::Checked(mail)));
            // Only explicit external changes are reconciled with an open editor.
            settings::sync_external();
        },
    )
}

/// Project a validated draft (or the editor's saved baseline) through the real card.
/// No disk I/O, editor callbacks, or synthesized pointer/resize completion.
pub(crate) unsafe fn preview_settings(hwnd: HWND, next: &config::Config) -> Result<()> {
    let previous = CONFIG.with(|slot| slot.borrow().clone());
    if let Err(err) = project_card(hwnd, &previous, next) {
        warn("restore previous card after failed preview", project_card(hwnd, next, &previous));
        return Err(err);
    }
    Ok(())
}

unsafe fn project_card(hwnd: HWND, old: &config::Config, c: &config::Config) -> Result<()> {
    let dock_changed = c.dock_mode != old.dock_mode;
    let moved = (c.x, c.y) != (old.x, old.y);
    let geometry = moved || dock_changed
        || (c.width, c.height, c.card_scale, c.card_style) != (old.width, old.height, old.card_scale, old.card_style)
        || (c.mini_style, c.mini_scale) != (old.mini_style, old.mini_scale)
        || (c.dock_mode == config::DockMode::Strip
            && render::card_rect(c, 0.0, 1.0) != render::card_rect(old, 0.0, 1.0))
        || (c.island_scale, c.island_width, c.island_offset_x, c.island_offset_y)
            != (old.island_scale, old.island_width, old.island_offset_x, old.island_offset_y);
    let player_changed = c.preferred_app != old.preferred_app || c.fallback_any_player != old.fallback_any_player
        || c.netease_log_progress != old.netease_log_progress || c.netease_cdp_port != old.netease_cdp_port
        || c.favorite_hotkey != old.favorite_hotkey;
    if geometry || player_changed || c.progress_enabled != old.progress_enabled || c.click_through != old.click_through {
        runtime::try_update_renderer(render::Renderer::clear_static_cache);
        interaction::discard_pointer(hwnd);
    }
    if dock_changed || c.card_style != old.card_style
        || (c.dock_mode.is_mini() && c.mini_style != old.mini_style)
        || (c.dock_mode == config::DockMode::Strip && geometry
            && (c.strip_lyrics != old.strip_lyrics || c.strip_has_spectrum() != old.strip_has_spectrum())) {
        runtime::begin_switch(hwnd);
    }
    if dock_changed {
        interaction::reset_dock();
        runtime::try_update_renderer(|card| {
            card.reset_morph(c.dock_mode.is_free());
            MORPH.set(card.morph());
            DEEP_T.set(card.deep_t());
        });
    }
    CONFIG.with(|slot| {
        let mut shown = slot.borrow_mut();
        let mut projected = c.clone();
        projected.copy_modules_from(&shown);
        *shown = projected;
    });
    if c.click_through != old.click_through {
        set_click_through(hwnd, c.click_through)?;
    }
    if c.always_on_top != old.always_on_top {
        apply_topmost(hwnd, c.always_on_top)?;
    }
    if geometry && !runtime::switching() {
        // Keep the current monitor when editing shape/scale or switching dock sides.
        // An explicit screen position can move the window across a DPI boundary.
        for _ in 0..2 {
            let dpi = GetDpiForWindow(hwnd);
            if dpi == 0 { return Err(Error::from_win32()); }
            if moved && c.dock_mode.can_drag_folded() {
                let px = |v: i32| (f64::from(v) * f64::from(dpi) / 96.0).round() as i32;
                SetWindowPos(hwnd, None, px(c.x), px(c.y), 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER)?;
            }
            position(hwnd, c, moved || dock_changed)?;
            if GetDpiForWindow(hwnd) == dpi { break; }
        }
    }
    if c.hide_on_fullscreen != old.hide_on_fullscreen || c.click_through != old.click_through || geometry {
        sync_fullscreen(hwnd)?;
    }
    if player_changed {
        WORKER.with(|slot| {
            if let Some(worker) = slot.borrow().as_ref() {
                worker.configure(c);
            }
        });
    }
    sync_audio();
    redraw(hwnd)
}

unsafe fn reposition_dock(hwnd:HWND)->Result<()> {
    let c=CONFIG.with(|slot|slot.borrow().clone());
    sync_fullscreen(hwnd)?;
    if !interaction::is_dragging() && !runtime::switching() { position(hwnd, &c, false)?; }
    redraw(hwnd)
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if desktop::on_taskbar_created(hwnd, message) { return LRESULT(0); }
    if message == WM_KEYDOWN && wparam.0 == VK_ESCAPE_KEY {
        // Normally the owned EDIT gets the key. Never tear down its IME session.
        if inline_edit::is_open() || lparam.0 & (1 << 30) != 0 { return LRESULT(0); }
    }
    if let Some(value) = interaction::pointer_message(hwnd, message, wparam, lparam) { return value; }
    match message {
        // Deliver this same click to the card; keep the owned EDIT out of the
        // activation exchange while its draft is being committed.
        WM_MOUSEACTIVATE if inline_edit::is_open() => return LRESULT(MA_NOACTIVATE as isize),
        WM_RBUTTONDOWN | WM_MBUTTONDOWN if inline_edit::is_open() => {
            inline_edit::finish(false);
            warn("finish todo", redraw(hwnd));
            return LRESULT(0);
        }
        WM_SHOWWINDOW if wparam.0 == 0 => {
            runtime::try_update_renderer(render::Renderer::clear_static_cache);
            inline_edit::suspend();
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        // Deliver the heart click without activating the card or focusing the player.
        WM_MOUSEACTIVATE if (lparam.0 >> 16) as u32 == WM_LBUTTONDOWN
            && interaction::over_favorite(hwnd) => return LRESULT(MA_NOACTIVATE as isize),
        mail::WM_READY => {
            mail::drain(hwnd);
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == mail::EXPIRY_TIMER => {
            mail::expire(hwnd);
            return LRESULT(0);
        }
        WM_TIMER if frame::handle_timer(hwnd, wparam.0) => return LRESULT(0),
        WM_APP_SYNC_FOREGROUND => {
            warn("fullscreen visibility", sync_fullscreen(hwnd));
            raise_above_taskbar(hwnd);
            return LRESULT(0);
        }
        WM_WINDOWPOSCHANGING if FULLSCREEN_HIDDEN.get() => {
            if let Some(pos) = (lparam.0 as *mut WINDOWPOS).as_mut() {
                pos.flags &= !SWP_SHOWWINDOW;
            }
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        clipboard::win_v::WM_TOGGLE => {
            warn("Win+V", clipboard::popup::toggle());
            return LRESULT(0);
        }
        WM_CLIPBOARDUPDATE => {
            if CONFIG.with(|slot| slot.borrow().enable_clipboard) && CLIPBOARD.with(ClipboardStore::on_update) {
                clipboard::popup::refresh();
                if MODULE.get() == ActiveModule::Clipboard {
                    interaction::list_changed(false);
                    if MORPH.get() > 0.0 { warn("clipboard history", redraw(hwnd)); }
                }
            }
            return LRESULT(0);
        }
        inline_edit::WM_TODO_SUBMIT => {
            let saved = inline_edit::take_submission().is_some_and(|text|
                MODULE.get() == ActiveModule::Todo && CONFIG.with(|c| c.borrow().enable_todo)
                    && interaction::submit_todo(&text));
            return LRESULT(saved as isize);
        }
        inline_edit::WM_TODO_REDRAW => {
            warn("refresh todo", redraw(hwnd));
            return LRESULT(0);
        }
        WM_HOTKEY => {
            warn("global hotkey", desktop::on_hotkey(hwnd, wparam.0, lparam));
            return LRESULT(0);
        }
        WM_APP_TRAY => {
            desktop::on_tray(hwnd, wparam, lparam);
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            runtime::try_update_renderer(render::Renderer::clear_static_cache);
            if let Some(pos) = (lparam.0 as *const RECT).as_ref().copied() {
                if let Err(err) = SetWindowPos(hwnd, None, pos.left, pos.top, 0, 0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) {
                    log(format_args!("WARN DPI reposition: {err}"));
                }
            }
            REFRESH_HZ.set(refresh_hz(hwnd));
            // Defer painting until the DPI transition and any synchronous messages finish.
            interaction::rebase_resize(hwnd);
            if let Err(err) = PostMessageW(hwnd, WM_APP_DPI_REDRAW, WPARAM(0), LPARAM(0)) {
                log(format_args!("WARN DPI redraw notification: {err}"));
            }
            return LRESULT(0);
        }
        WM_WTSSESSION_CHANGE => {
            mail::clear_session(hwnd);
            clipboard::win_v::reset_press();
            clipboard::popup::dismiss();
            if frame::dismiss_notification() { warn("notification session", redraw(hwnd)); }
            return LRESULT(0);
        }
        WM_DWMCOLORIZATIONCOLORCHANGED => {
            render::refresh_taskbar();
            warn("taskbar colors", redraw(hwnd));
            return LRESULT(0);
        }
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
            render::refresh_taskbar();
            runtime::try_update_renderer(render::Renderer::clear_static_cache);
            REFRESH_HZ.set(refresh_hz(hwnd));
            warn("display position",reposition_dock(hwnd));return LRESULT(0);
        }
        WM_APP_DPI_REDRAW => {
            if let Err(err) = reposition_dock(hwnd) { log(format_args!("WARN DPI redraw: {err}")); }
            return LRESULT(0);
        }
        WM_APP_RELOAD_CONFIG => {
            let result = reload(hwnd);
            let applied = result.is_ok();
            warn("reload settings", result);
            return LRESULT(applied as isize);
        }
        WM_APP_AUDIO_ACTIVE => {
            if !FULLSCREEN_HIDDEN.get() && matches!(PACE.get(), Pace::Idle | Pace::Progress)
                && CONFIG.with(|slot| slot.borrow().spectrum_enabled)
            {
                warn("spectrum wake", redraw(hwnd));
            }
            return LRESULT(0);
        }
        notifications::icons::READY => {
            if matches!(interaction::shown_page().0, ActiveModule::Notifications | ActiveModule::Shelf) && MORPH.get() > 0.0
                && !FULLSCREEN_HIDDEN.get() && !notice::active() {
                warn("module icons", redraw(hwnd));
            }
            return LRESULT(0);
        }
        notifications::WM_WPN_READY => {
            receive_notification(notifications::Event::Wpn(wparam.0));
            return LRESULT(0);
        }
        notifications::WM_NOTIFICATIONS_READY => {
            receive_notification(notifications::Event::Pipe(wparam.0));
            return LRESULT(0);
        }
        updater::WM_UPDATE_READY => {
            updater::ready(hwnd);
            return LRESULT(0);
        }
        quota::WM_QUOTA_READY => {
            if QUOTA.with(|slot| slot.borrow_mut().as_mut().is_some_and(quota::Quota::take_ready)) {
                if MODULE.get() == ActiveModule::Quota {
                    interaction::list_changed(false);
                    if MORPH.get() > 0.0 { warn("quota ready", redraw(hwnd)); }
                }
                settings::on_media_update();
            }
            return LRESULT(0);
        }
        lyrics::WM_LYRICS_READY => {
            let ready = LYRICS.with(|slot| slot.borrow_mut().as_mut().is_some_and(lyrics::Lyrics::take_ready));
            if ready {
                settings::on_media_update();
                warn("lyrics ready", redraw(hwnd));
            }
            return LRESULT(0);
        }
        WM_APP_MEDIA_UPDATE => {
            use smtc::Change;
            match smtc::take_update() {
                Change::None => {}
                Change::Track | Change::Playback => {
                    sync_lyrics(hwnd);
                    sync_audio();
                    smtc::log_update();
                    desktop::update_tray(hwnd);
                    settings::on_media_update();
                    warn("media redraw", redraw(hwnd));
                }
                Change::Replay => {
                    replay_lyrics(hwnd);
                    warn("repeat redraw", frame::timeline_changed(hwnd, Change::Seek));
                }
                change => {
                    // The log can supply the NCM ID after the native clock.
                    if change == Change::Clock {
                        sync_lyrics(hwnd);
                        settings::on_media_update();
                    }
                    warn("timeline redraw", frame::timeline_changed(hwnd, change));
                }
            }
            return LRESULT(0);
        }
        WM_RBUTTONUP => { if !inline_edit::is_open() && on_card(hwnd,lparam) {warn("card menu", menu(hwnd));} return LRESULT(0); }
        WM_KILLFOCUS | WM_ACTIVATEAPP if inline_edit::is_open() => {
            // Showing the owned EDIT and switching IME candidates can both move focus.
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        WM_KILLFOCUS | WM_ACTIVATEAPP if message == WM_KILLFOCUS || wparam.0 == 0 => {
            if interaction::dismiss_deep() { warn("leave deep card", redraw(hwnd)); }
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        WM_KEYDOWN if wparam.0 == VK_ESCAPE_KEY => {
            if interaction::escape() { warn("return to card", redraw(hwnd)); }
            return LRESULT(0);
        }
        WM_CLOSE => (),
        WM_DESTROY => {
            warn("remove hotkeys", desktop::sync_hotkeys(hwnd, None));
            clipboard::popup::shutdown();
            mail::shutdown();
            stop_notifications();
            inline_edit::shutdown();
            stop_lyrics();
            stop_quota();
            CLIPBOARD.take();
            shelf::ROWS.take();
            interaction::DROP_HOVER.set(false);
            TODOS.take();
            finish_resize(hwnd);
            interaction::discard_pointer(hwnd);
            settings::shutdown();
            frame::stop_timers(hwnd);
            desktop::remove_tray(hwnd);
            runtime::stop_smtc();
            PostQuitMessage(0);
            return LRESULT(0);
        }
        _ => return DefWindowProcW(hwnd, message, wparam, lparam),
    };
    if updater::installing() || !inline_edit::prepare_exit(hwnd) { return LRESULT(0); }
    log(format_args!("Close requested: WM_CLOSE"));
    if let Err(error) = destroy_main(hwnd) {
        log(format_args!("DestroyWindow failed: {error}"));
    }
    LRESULT(0)
}
