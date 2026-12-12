#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod clipboard;
mod config;
mod desktop;
mod frame;
mod inline_edit;
mod interaction;
mod lyrics;
mod netease_cdp;
mod netease_log;
mod notifications;
mod quota;
mod render;
mod settings;
mod smtc;
mod todo;
mod win32;

use std::cell::{Cell, RefCell};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use clipboard::Clipboard as ClipboardStore;
use config::{DockMode, MiniStyle};
use todo::TodoList as TodoStore;
use desktop::{apply_topmost, install_tray, menu, raise_above_taskbar, sync_fullscreen,
    FULLSCREEN_HIDDEN, WM_APP_SYNC_FOREGROUND, WM_APP_TRAY};
use frame::{dispatch_messages, redraw, refresh_hz, FrameTimer, PACE, REFRESH_HZ};
use interaction::{finish_resize, on_card, position, DEEP_T, MODULE, MORPH};
use render::{ActiveModule, Pace};
use windows::core::{w, Error, Result};
use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HBRUSH;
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
    fn SetProcessWorkingSetSize(process: HANDLE, min: usize, max: usize) -> i32;
}

pub(crate) unsafe fn trim_memory() {
    let heap = GetProcessHeap();
    if !heap.is_invalid() {
        HeapCompact(heap, 0);
    }
    SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
}

pub(crate) const WM_APP_MEDIA_UPDATE: u32 = WM_APP + 1;
pub(crate) const WM_APP_AUDIO_ACTIVE: u32 = WM_APP + 6;
const WM_APP_RELOAD_CONFIG: u32 = WM_APP + 4;
const VK_ESCAPE_KEY: usize = 0x1B;
static LOG: OnceLock<Mutex<File>> = OnceLock::new();
const WM_APP_DPI_REDRAW: u32 = WM_APP + 2;

thread_local! {
    static MAIN_HWND: Cell<Option<HWND>> = const { Cell::new(None) };
    static LYRICS: RefCell<Option<lyrics::Lyrics>> = const { RefCell::new(None) };
    static QUOTA: RefCell<Option<quota::Quota>> = const { RefCell::new(None) };
    static NOTIFICATIONS: RefCell<Option<notifications::Notifications>> = const { RefCell::new(None) };
    static TODOS: RefCell<Option<TodoStore>> = const { RefCell::new(None) };
    static CLIPBOARD: RefCell<ClipboardStore> = RefCell::new(ClipboardStore::default());
    static AUDIO: RefCell<Option<audio::Handle>> = const { RefCell::new(None) };
    static CONFIG: RefCell<config::Config> = RefCell::new(config::Config::default());
    static WORKER: RefCell<Option<smtc::Handle>> = const { RefCell::new(None) };
    static RENDERER: RefCell<Option<render::Renderer>> = const { RefCell::new(None) };
}

pub(crate) fn log(message: std::fmt::Arguments<'_>) {
    if let Some(lock) = LOG.get() {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let mut file = lock.lock().unwrap_or_else(|err| err.into_inner());
        let _ = writeln!(file, "[{}.{:03}] {}", now.as_secs(), now.subsec_millis(), message);
        let _ = file.flush();
    }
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
        // PanicHookInfo's Display includes file:line:column and the panic message.
        log(format_args!("PANIC {info}"));
    }));
    if rotate { log(format_args!("Rotated debug.log ({} KB)", old_size / 1024)); }
    log(format_args!("Starting Cattleya {} PID={} exe={}", env!("CARGO_PKG_VERSION"), std::process::id(), exe.display()));
    Ok(())
}

fn main() -> ExitCode {
    if let Err(error) = init_log() {
        eprintln!("Cannot initialize debug.log: {error}");
        return ExitCode::FAILURE;
    }
    match unsafe { run() } {
        Ok(()) => {
            log(format_args!("Clean exit: window class unregistered and GDI resources released"));
            ExitCode::SUCCESS
        }
        Err(error) => {
            log(format_args!("Startup or message loop failed: {error}"));
            ExitCode::FAILURE
        }
    }
}

unsafe fn run() -> Result<()> {
    let awareness = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    match awareness {
        Ok(()) => log(format_args!("SetProcessDpiAwarenessContext(PerMonitorAwareV2): OK")),
        Err(err) => log(format_args!("WARN SetProcessDpiAwarenessContext(PerMonitorAwareV2) failed: {err}")),
    }
    let module = GetModuleHandleW(None)?;
    let instance = HINSTANCE::from(module);
    let cursor = LoadCursorW(None, IDC_ARROW)?;
    let config = with_system_autostart(config::Config::load());
    CONFIG.with(|slot| *slot.borrow_mut() = config.clone());
    let class_name = w!("CattleyaWindowClass");
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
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
    let result = CreateWindowExW(
        style, class_name, w!("Cattleya"), WS_POPUP,
        config.x, config.y, config.width, config.height, None, None, instance, None,
    ).and_then(|hwnd| {
        let result = show_and_dispatch(hwnd, &config);
        if IsWindow(hwnd).as_bool() {
            DestroyWindow(hwnd)?;
        }
        RENDERER.with(|slot| slot.borrow_mut().take());
        result
    });
    UnregisterClassW(class_name, instance)?;
    result
}

unsafe fn show_and_dispatch(hwnd: HWND, config: &config::Config) -> Result<()> {
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let scale=dpi as f32/96.0;
    SetWindowPos(hwnd,None,(config.x as f32*scale).round() as i32,(config.y as f32*scale).round() as i32,
        0,0,SWP_NOSIZE|SWP_NOZORDER|SWP_NOACTIVATE)?;
    let initial=if config.dock_mode.is_free() {1.0} else {0.0};
    let renderer = render::Renderer::new(initial)?;
    MORPH.set(initial);
    position(hwnd,config,true)?;
    RENDERER.with(|slot| *slot.borrow_mut() = Some(renderer));
    MAIN_HWND.set(Some(hwnd));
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
    let smtc_handle = smtc::start(hwnd, config).map_err(|err| {
        Error::new(windows::Win32::Foundation::E_FAIL, format!("Cannot start SMTC thread: {err}"))
    })?;
    WORKER.with(|slot| *slot.borrow_mut() = Some(smtc_handle));
    match audio::start(hwnd) {
        Ok(handle) => AUDIO.with(|slot| *slot.borrow_mut() = Some(handle)),
        Err(err) => log(format_args!("WARN audio worker: {err}")),
    }
    sync_audio();
    trim_memory();
    let result = install_tray(hwnd).and_then(|_| dispatch_messages(hwnd, timer));
    MAIN_HWND.set(None);
    stop_lyrics();
    if let Some(handle) = AUDIO.with(|slot| slot.borrow_mut().take()) { handle.shutdown(); }
    if let Some(handle) = WORKER.with(|slot| slot.borrow_mut().take()) { handle.shutdown(); }
    result
}

pub(crate) fn sync_audio() {
    let active = !FULLSCREEN_HIDDEN.get()
        && CONFIG.with(|slot| {
            let c = slot.borrow();
            c.spectrum_enabled && (MORPH.get() < 1.0 || MODULE.get() == ActiveModule::Music)
                && (MORPH.get() > 0.0 || match c.dock_mode {
                DockMode::Strip => false,
                DockMode::MiniLeft | DockMode::MiniRight => c.mini_style == MiniStyle::Capsule,
                _ => true,
            })
        })
        && smtc::shared_snapshot().1.is_some_and(|media| media.status == "Playing");
    AUDIO.with(|slot| {
        if let Some(handle) = slot.borrow().as_ref() { handle.set_active(active); }
    });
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
    if module == ActiveModule::Notifications { update_notifications(None); }
    if MODULE.replace(module) != module {
        if module == ActiveModule::Quota { refresh_quota(false); }
        interaction::list_changed(true);
        unsafe { inline_edit::hide(); }
        interaction::HOVER.set(None);
        sync_audio();
    }
}

// Only page entry and explicit UI actions reach this function. No timer.
fn refresh_quota(force: bool) -> bool {
    let Some(hwnd) = MAIN_HWND.get() else { return false };
    QUOTA.with(|slot| slot.borrow_mut().as_mut().is_some_and(|q| q.refresh(hwnd, force)))
}

// Saving a profile replaces the entire request generation, even during a fetch.
// Only apply_modules may create an engine; editing cannot opt a user into quota.
unsafe fn reload_quota_after_edit(refresh: bool) {
    QUOTA.with(|slot| {
        if let Some(engine) = slot.borrow_mut().as_mut() {
            engine.clear_and_shrink();
        }
    });
    RENDERER.with(|slot| {
        if let Ok(mut state) = slot.try_borrow_mut() {
            if let Some(renderer) = state.as_mut() { renderer.invalidate_quota(); }
        }
    });
    if refresh { refresh_quota(true); }
    if MODULE.get() == ActiveModule::Quota {
        interaction::list_changed(true);
        if let Some(hwnd) = MAIN_HWND.get().filter(|_| MORPH.get() > 0.0) {
            warn("quota profile changed", redraw(hwnd));
        }
    }
}

fn open_quota_config() {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::ShellExecuteW;
    let Some(owner) = MAIN_HWND.get() else { return };
    let opened = quota::config_path().is_ok_and(|path| {
        let file: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let result = unsafe {
            ShellExecuteW(owner, w!("open"), PCWSTR(file.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL)
        };
        result.0 as isize > 32
    });
    if !opened {
        unsafe { let _ = MessageBoxW(owner, w!("无法打开 quota.ini，请检查配置目录和文件关联。"), w!("Cattleya"), MB_ICONWARNING); }
    }
}

fn stop_quota() {
    if let Some(mut engine) = QUOTA.take() { engine.clear_and_shrink(); }
}

fn stop_notifications() {
    if let Some(mut engine) = NOTIFICATIONS.take() { engine.clear_and_shrink(); }
    frame::dismiss_notification();
}

fn release_module_pixels() {
    RENDERER.with(|slot| {
        if let Ok(mut state) = slot.try_borrow_mut() {
            if let Some(renderer) = state.as_mut() { renderer.release_modules(); }
        }
    });
}

// WM_NOTIFICATIONS_READY delivers a generation, not a pointer or toast data.
// Existing activation events recheck consent without an idle timer.
fn update_notifications(generation: Option<usize>) -> bool {
    let change = NOTIFICATIONS.with(|slot| {
        let mut state = slot.try_borrow_mut().ok()?;
        let engine = state.as_mut()?;
        let (revision, had_rows) = {
            let old = engine.snapshot();
            (old.revision, !old.rows.is_empty())
        };
        let fresh = match generation {
            Some(id) => engine.drain(id),
            None => { engine.check_access(); false }
        };
        let snapshot = engine.snapshot();
        if revision == snapshot.revision { return None; }
        let badge = if fresh && CONFIG.with(|c| frame::notification_eligible(&c.borrow()))
            && MAIN_HWND.get().is_some_and(|hwnd| unsafe { IsWindowVisible(hwnd).as_bool() })
            && engine.session_unlocked()
        {
            snapshot.rows.first().map(render::island_badge)
        } else { None };
        Some((had_rows && snapshot.rows.is_empty(), badge))
    });
    let Some((revoked, badge)) = change else { return false };
    let mut repaint = false;
    if revoked {
        repaint = frame::dismiss_notification();
        release_module_pixels();
    }
    if let Some(text) = badge {
        frame::show_notification(text, std::time::Instant::now());
        repaint = true;
    }
    // Never invalidate a pressed todo/clipboard row for an unrelated toast.
    if MODULE.get() == ActiveModule::Notifications {
        interaction::list_changed(false);
        repaint |= MORPH.get() > 0.0;
    }
    repaint && !FULLSCREEN_HIDDEN.get()
}

fn sync_lyrics(hwnd: HWND) {
    if !CONFIG.with(|slot| slot.borrow().enable_lyrics) { return; }
    let (_, media) = smtc::shared_snapshot();
    LYRICS.with(|slot| slot.borrow_mut().get_or_insert_default().sync(hwnd, media.as_deref()));
}

fn stop_lyrics() {
    if let Some(mut engine) = LYRICS.take() { engine.clear_and_shrink(); }
}

// Only invoked for persisted settings. A preview cannot opt in to the listener,
// trim history or load a todo file. ClipboardStore clamps the limit and clears
// even pinned entries before unregistering, including on unregistration failure.
unsafe fn apply_modules(hwnd: HWND, c: &config::Config) -> Result<()> {
    let (changed, closing, start_lyrics, reset_notifications) = CONFIG.with(|slot| {
        let mut shown = slot.borrow_mut();
        let flags = |v: &config::Config| (v.enable_todo, v.enable_clipboard, v.clipboard_limit,
            v.enable_quota, v.enable_lyrics, v.lyrics_in_island, v.lyrics_translation);
        let notification_options = |v: &config::Config|
            (v.enable_notifications, v.notifications_show_body, v.notifications_db_fallback);
        let reset_notifications = notification_options(&shown) != notification_options(c);
        let changed = flags(&shown) != flags(c) || reset_notifications;
        let closing = (shown.enable_notifications && reset_notifications)
            || (shown.enable_todo && !c.enable_todo)
            || (shown.enable_clipboard && !c.enable_clipboard)
            || (shown.enable_quota && !c.enable_quota)
            || (shown.enable_lyrics && !c.enable_lyrics);
        let start_lyrics = !shown.enable_lyrics && c.enable_lyrics;
        shown.copy_modules_from(c);
        (changed, closing, start_lyrics, reset_notifications)
    });
    if reset_notifications || !c.enable_notifications { stop_notifications(); }
    if closing { release_module_pixels(); }
    if c.enable_notifications && NOTIFICATIONS.with(|slot| slot.borrow().is_none()) {
        // Consent is requested on this UI thread only after applying settings.
        let engine = notifications::Notifications::start(hwnd, c.notifications_show_body, c.notifications_db_fallback);
        NOTIFICATIONS.replace(Some(engine));
    }
    if c.enable_quota {
        QUOTA.with(|slot| {
            // The initial CONFIG already contains the saved flags on startup.
            slot.borrow_mut().get_or_insert_with(|| {
                let mut engine = quota::Quota::default();
                engine.prepare();
                engine
            });
        });
    } else {
        stop_quota();
    }
    if !c.enable_lyrics { stop_lyrics(); }
    if start_lyrics { sync_lyrics(hwnd); }
    let listening = CLIPBOARD.with(|slot| slot.borrow_mut().configure(hwnd, c.enable_clipboard, c.clipboard_limit));
    if !c.enable_todo {
        if let Some(mut store) = TODOS.take() { store.clear_and_shrink(); }
    }
    if changed {
        interaction::list_changed(true);
        interaction::discard_pointer(hwnd);
        select_module(MODULE.get());
        let shown = CONFIG.with(|slot| slot.borrow().clone());
        warn("place modules", position(hwnd, &shown, true));
        warn("update modules", redraw(hwnd));
    }
    listening
}

unsafe fn reload(hwnd: HWND) -> Result<()> {
    let loaded = with_system_autostart(config::Config::load());
    warn("reload modules", apply_modules(hwnd, &loaded));
    preview_settings(hwnd, &loaded)?;
    // Only explicit external changes are reconciled with an open editor.
    settings::sync_external();
    Ok(())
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
        || (c.island_scale, c.island_width, c.island_offset_x, c.island_offset_y)
            != (old.island_scale, old.island_width, old.island_offset_x, old.island_offset_y);
    let player_changed = c.preferred_app != old.preferred_app || c.fallback_any_player != old.fallback_any_player
        || c.netease_log_progress != old.netease_log_progress || c.netease_cdp_port != old.netease_cdp_port
        || c.favorite_hotkey != old.favorite_hotkey;
    if geometry || player_changed || c.progress_enabled != old.progress_enabled || c.click_through != old.click_through {
        inline_edit::hide();
        interaction::discard_pointer(hwnd);
    }
    if dock_changed {
        interaction::reset_dock();
        RENDERER.with(|slot| {
            if let Ok(mut state) = slot.try_borrow_mut() {
                if let Some(card) = state.as_mut() {
                    card.reset_morph(c.dock_mode.is_free());
                    MORPH.set(card.morph());
                    DEEP_T.set(card.deep_t());
                }
            }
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
    if geometry {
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
    if c.hide_on_fullscreen != old.hide_on_fullscreen || geometry {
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
    if !interaction::is_dragging() {position(hwnd,&c,false)?;}
    redraw(hwnd)
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if desktop::on_taskbar_created(hwnd, message) { return LRESULT(0); }
    if let Some(value) = interaction::pointer_message(hwnd, message, wparam, lparam) { return value; }
    let reason = match message {
        // Deliver the heart click without activating the card or focusing the player.
        WM_MOUSEACTIVATE if (lparam.0 >> 16) as u32 == WM_LBUTTONDOWN
            && interaction::over_favorite(hwnd) => return LRESULT(MA_NOACTIVATE as isize),
        WM_TIMER if frame::handle_timer(hwnd, wparam.0) => return LRESULT(0),
        WM_APP_SYNC_FOREGROUND => {
            let changed = wparam.0 != 0 && update_notifications(None);
            warn("fullscreen visibility", sync_fullscreen(hwnd));
            if changed { warn("notification access", redraw(hwnd)); }
            raise_above_taskbar(hwnd);
            return LRESULT(0);
        }
        WM_WINDOWPOSCHANGING if FULLSCREEN_HIDDEN.get() => {
            if let Some(pos) = (lparam.0 as *mut WINDOWPOS).as_mut() {
                pos.flags &= !SWP_SHOWWINDOW;
            }
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        WM_CLIPBOARDUPDATE => {
            if CONFIG.with(|slot| slot.borrow().enable_clipboard)
                && CLIPBOARD.with(ClipboardStore::on_update)
                && MODULE.get() == ActiveModule::Clipboard
            {
                interaction::list_changed(false);
                if MORPH.get() > 0.0 { warn("clipboard history", redraw(hwnd)); }
            }
            return LRESULT(0);
        }
        inline_edit::WM_TODO_SUBMIT => {
            if let Some(text) = inline_edit::take_submission() {
                if MODULE.get() == ActiveModule::Todo && interaction::submit_todo(&text) {
                    warn("add todo", redraw(hwnd));
                }
            }
            return LRESULT(0);
        }
        WM_APP_TRAY => {
            desktop::on_tray(hwnd, wparam, lparam);
            return LRESULT(0);
        }
        WM_DPICHANGED => {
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
            let dismissed = frame::dismiss_notification();
            if update_notifications(None) || dismissed { warn("notification session", redraw(hwnd)); }
            return LRESULT(0);
        }
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
            if message == WM_SETTINGCHANGE { update_notifications(None); }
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
        notifications::WM_NOTIFICATIONS_READY => {
            if update_notifications(Some(wparam.0)) { warn("notification ready", redraw(hwnd)); }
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
            if ready { warn("lyrics ready", redraw(hwnd)); }
            return LRESULT(0);
        }
        WM_APP_MEDIA_UPDATE => {
            sync_lyrics(hwnd);
            sync_audio();
            smtc::log_update(wparam.0 as u64);
            desktop::update_tray(hwnd);
            settings::on_media_update();
            if let Err(err) = redraw(hwnd) { log(format_args!("WARN media redraw: {err}")); }
            return LRESULT(0);
        }
        WM_RBUTTONUP => { if on_card(hwnd,lparam) {warn("card menu", menu(hwnd));} return LRESULT(0); }
        WM_KILLFOCUS if inline_edit::is_open() => {
            // The owned EDIT takes focus synchronously during ShowWindow.
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        WM_KILLFOCUS | WM_ACTIVATEAPP if message == WM_KILLFOCUS || wparam.0 == 0 => {
            inline_edit::hide();
            if interaction::dismiss_deep() { warn("leave deep card", redraw(hwnd)); }
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        WM_KEYDOWN if wparam.0 == VK_ESCAPE_KEY && lparam.0 & (1 << 30) == 0 => {
            if interaction::dismiss_deep() || DEEP_T.get() > 0.0 {
                warn("collapse deep card", redraw(hwnd));
                return LRESULT(0);
            }
            "Escape"
        }
        WM_CLOSE => "WM_CLOSE",
        WM_DESTROY => {
            stop_notifications();
            inline_edit::shutdown();
            stop_lyrics();
            stop_quota();
            CLIPBOARD.take();
            TODOS.take();
            finish_resize(hwnd);
            interaction::discard_pointer(hwnd);
            settings::shutdown();
            frame::stop_timers(hwnd);
            desktop::remove_tray(hwnd);
            if let Some(handle) = WORKER.with(|slot| slot.borrow_mut().take()) { handle.shutdown(); }
            PostQuitMessage(0);
            return LRESULT(0);
        }
        _ => return DefWindowProcW(hwnd, message, wparam, lparam),
    };
    log(format_args!("Close requested: {reason}"));
    if let Err(error) = DestroyWindow(hwnd) {
        log(format_args!("DestroyWindow failed: {error}"));
    }
    LRESULT(0)
}
