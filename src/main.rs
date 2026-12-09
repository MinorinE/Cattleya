#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod config;
mod render;
mod smtc;

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::process::ExitCode;
use std::cell::{Cell, RefCell};
use render::ControlButton;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::{w, Error, Result};
use windows::Win32::Foundation::{POINT, RECT, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{HBRUSH, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, CreateDIBSection, CreateBitmap, DeleteObject};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture, TrackMouseEvent, TRACKMOUSEEVENT, TME_LEAVE};
use windows::Win32::UI::Shell::{Shell_NotifyIconW, NOTIFYICONDATAW, NOTIFY_ICON_MESSAGE, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIF_MESSAGE, NIF_ICON, NIF_TIP};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub(crate) const WM_APP_MEDIA_UPDATE: u32 = WM_APP + 1;
const VK_ESCAPE_KEY: usize = 0x1B;
static LOG: OnceLock<Mutex<File>> = OnceLock::new();
const WM_APP_TRAY: u32 = WM_APP + 3;
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
const WM_APP_DPI_REDRAW: u32 = WM_APP + 2;
thread_local! {
    static AUDIO: RefCell<Option<audio::Handle>> = const { RefCell::new(None) };
    static CONFIG: RefCell<config::Config> = RefCell::new(config::Config::default());
    static WORKER: RefCell<Option<smtc::Handle>> = const { RefCell::new(None) };
    static ANIMATION_TIMER: Cell<bool> = const { Cell::new(false) };
    static PAINT_AGAIN: Cell<bool> = const { Cell::new(false) };
    static HOVER: Cell<Option<ControlButton>> = const { Cell::new(None) };
    static PRESS: Cell<Option<ControlButton>> = const { Cell::new(None) };
    static TRAY: Cell<Option<Tray>> = const { Cell::new(None) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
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
    log(format_args!("Starting Floatune {} PID={} exe={}", env!("CARGO_PKG_VERSION"), std::process::id(), exe.display()));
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
    let config = config::Config::load();
    CONFIG.with(|slot| *slot.borrow_mut() = config.clone());
    let class_name = w!("FloatuneWindowClass");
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

    let mut style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED;
    if config.click_through { style |= WS_EX_TRANSPARENT; }
    let result = CreateWindowExW(
        style, class_name, w!("Floatune"), WS_POPUP,
        config.x, config.y, config.width, config.height, None, None, instance, None,
    ).and_then(|hwnd| {
        let result = show_and_dispatch(hwnd, &config);
        RENDERER.with(|slot| slot.borrow_mut().take());
        if IsWindow(hwnd).as_bool() {
            DestroyWindow(hwnd)?;
        }
        result
    });
    UnregisterClassW(class_name, instance)?;
    result
}

unsafe fn redraw(hwnd: HWND) -> Result<()> {
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let config = CONFIG.with(|slot| slot.borrow().clone());
    let (_, media) = smtc::latest_snapshot();
    RENDERER.with(|slot| {
        // WIC/COM and Win32 can dispatch another window message during a frame.
        let Ok(mut state) = slot.try_borrow_mut() else {
            PAINT_AGAIN.set(true);
            return Ok(());
        };
        if let Some(renderer) = state.as_mut() {
            let frame = renderer.paint(hwnd, &config, dpi, media.as_ref(), HOVER.get(), PRESS.get());
            let active = matches!(frame, Ok(true)) && IsWindow(hwnd).as_bool();
            if active && !ANIMATION_TIMER.get() {
                if SetTimer(hwnd, 1, 33, None) == 0 { return Err(Error::from_win32()); }
                ANIMATION_TIMER.set(true);
            } else if !active && ANIMATION_TIMER.get() {
                KillTimer(hwnd, 1)?;
                ANIMATION_TIMER.set(false);
            }
            frame?;
        }
        if PAINT_AGAIN.replace(false) {
            PostMessageW(hwnd, WM_APP_DPI_REDRAW, WPARAM(0), LPARAM(0))?;
        }
        Ok(())
    })
}

unsafe fn show_and_dispatch(hwnd: HWND, config: &config::Config) -> Result<()> {
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let scale = dpi as f64 / 96.0;
    SetWindowPos(hwnd, None, (config.x as f64 * scale).round() as i32,
        (config.y as f64 * scale).round() as i32, 0, 0,
        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)?;
    let renderer = render::Renderer::new()?;
    RENDERER.with(|slot| *slot.borrow_mut() = Some(renderer));
    redraw(hwnd)?;
    let dpi = GetDpiForWindow(hwnd);
    let mut bounds = RECT::default();
    GetWindowRect(hwnd, &mut bounds)?;
    log(format_args!("HWND={:?} Window DPI={dpi} scale={:.4} physical={}x{} px",
        hwnd.0, dpi as f64/96.0, bounds.right-bounds.left, bounds.bottom-bounds.top));
    let _ = ShowWindow(hwnd, SW_SHOW);
    let smtc_handle = smtc::start(hwnd, config.preferred_app.clone(), config.fallback_any_player).map_err(|err| {
        Error::new(windows::Win32::Foundation::E_FAIL, format!("Cannot start SMTC thread: {err}"))
    })?;
    WORKER.with(|slot| *slot.borrow_mut() = Some(smtc_handle));
    match audio::start() {
        Ok(handle) => AUDIO.with(|slot| *slot.borrow_mut() = Some(handle)),
        Err(err) => log(format_args!("WARN audio worker: {err}")),
    }
    sync_audio();
    let result = install_tray(hwnd).and_then(|_| dispatch_messages());
    if let Some(handle) = AUDIO.with(|slot| slot.borrow_mut().take()) { handle.shutdown(); }
    if let Some(handle) = WORKER.with(|slot| slot.borrow_mut().take()) { handle.shutdown(); }
    result
}

fn sync_audio() {
    let active = CONFIG.with(|slot| slot.borrow().spectrum_enabled)
        && smtc::latest_snapshot().1.is_some_and(|media| media.status == "Playing");
    AUDIO.with(|slot| {
        if let Some(handle) = slot.borrow().as_ref() { handle.set_active(active); }
    });
}

unsafe fn dispatch_messages() -> Result<()> {
    let mut msg = MSG::default();
    loop {
        match GetMessageW(&mut msg, None, 0, 0).0 {
            -1 => {
                let error = Error::from_win32();
                log(format_args!("GetMessageW failed: {error}"));
                return Err(error);
            }
            0 => return Ok(()),
            _ => {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

fn warn(operation: &str, result: Result<()>) {
    if let Err(err) = result { log(format_args!("WARN {operation}: {err}")); }
}

#[derive(Clone, Copy)]
struct Tray { icon: HICON, owned: bool }

unsafe fn badge() -> Result<HICON> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: 32, biHeight: -32,
            biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default()
        }, ..Default::default()
    };
    let mut pixels = std::ptr::null_mut();
    let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut pixels, None, 0)?;
    let pixels = std::slice::from_raw_parts_mut(pixels.cast::<u32>(), 32*32);
    for (i, pixel) in pixels.iter_mut().enumerate() {
        let x = (i % 32) as f32 + 0.5;
        let y = (i / 32) as f32 + 0.5;
        let dx = ((x-16.0).abs()-8.0).max(0.0);
        let dy = ((y-16.0).abs()-8.0).max(0.0);
        let alpha = (7.5-dx.hypot(dy)).clamp(0.0, 1.0);
        let play = x >= 12.0 && x + 1.6*(y-16.0).abs() <= 23.0;
        let (r,g,b) = if play { (255.0,255.0,255.0) } else { (244.0,93.0,98.0) };
        *pixel = ((255.0*alpha) as u32) << 24 | ((r*alpha) as u32) << 16
            | ((g*alpha) as u32) << 8 | (b*alpha) as u32;
    }
    let mask_bits = [0u8; 128];
    let mask = CreateBitmap(32, 32, 1, 1, Some(mask_bits.as_ptr().cast()));
    let result = if mask.is_invalid() { Err(Error::from_win32()) } else {
        let icon = CreateIconIndirect(&ICONINFO { fIcon: true.into(), hbmColor: bitmap, hbmMask: mask, ..Default::default() });
        let _ = DeleteObject(mask);
        icon
    };
    let _ = DeleteObject(bitmap);
    result
}

unsafe fn notify(hwnd: HWND, tray: Tray, operation: NOTIFY_ICON_MESSAGE) -> bool {
    let mut nid = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd, uID: 1, uCallbackMessage: WM_APP_TRAY, hIcon: tray.icon,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP, ..Default::default() };
    if operation != NIM_DELETE {
        let (_, snapshot) = smtc::latest_snapshot();
        let title = snapshot.as_ref().map(|s| s.title.as_str()).filter(|s| !s.is_empty()).unwrap_or("Floatune");
        let mut tip = [0u16; 128];
        let mut used = 0;
        for ch in title.chars().take_while(|ch| *ch != '\0') {
            if used + ch.len_utf16() >= tip.len() { break; }
            used += ch.encode_utf16(&mut tip[used..]).len();
        }
        nid.szTip = tip;
    }
    Shell_NotifyIconW(operation, &nid).as_bool()
}

unsafe fn install_tray(hwnd: HWND) -> Result<()> {
    TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
    let tray = match badge() {
        Ok(icon) => Tray { icon, owned: true },
        Err(err) => {
            log(format_args!("WARN custom tray badge: {err}"));
            Tray { icon: LoadIconW(None, IDI_APPLICATION)?, owned: false }
        }
    };
    TRAY.set(Some(tray));
    if !notify(hwnd, tray, NIM_ADD) { log(format_args!("WARN tray registration failed")); }
    Ok(())
}

unsafe fn save_position(hwnd: HWND) -> Result<()> {
    let mut bounds = RECT::default();
    GetWindowRect(hwnd, &mut bounds)?;
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let logical = |p: i32| (p as f64 * 96.0 / dpi as f64).round() as i32;
    let (x, y) = (logical(bounds.left), logical(bounds.top));
    CONFIG.with(|slot| {
        let mut c = slot.borrow_mut();
        c.x = x;
        c.y = y;
    });
    config::update_keys(&[("x", &x.to_string()), ("y", &y.to_string())]);
    Ok(())
}

unsafe fn clear_pointer(hwnd: HWND) {
    HOVER.set(None);
    PRESS.set(None);
    if GetCapture() == hwnd { let _ = ReleaseCapture(); }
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

unsafe fn reload(hwnd: HWND) -> Result<()> {
    let c = config::Config::load();
    clear_pointer(hwnd);
    set_click_through(hwnd, c.click_through)?;
    CONFIG.with(|slot| *slot.borrow_mut() = c.clone());
    sync_audio();
    WORKER.with(|slot| {
        if let Some(worker) = slot.borrow().as_ref() { worker.set_filter(c.preferred_app.clone(), c.fallback_any_player); }
    });
    // Recalculate once if the requested position moves the window to another DPI.
    for _ in 0..2 {
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 { return Err(Error::from_win32()); }
        let physical = |v: i32| (v as f64 * dpi as f64 / 96.0).round() as i32;
        SetWindowPos(hwnd, None, physical(c.x), physical(c.y), 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER)?;
        if GetDpiForWindow(hwnd) == dpi { break; }
    }
    redraw(hwnd)
}

unsafe fn menu(hwnd: HWND) -> Result<()> {
    let mut point = POINT::default();
    GetCursorPos(&mut point)?;
    let _ = SetForegroundWindow(hwnd);
    let popup = CreatePopupMenu()?;
    let locked = CONFIG.with(|slot| slot.borrow().click_through);
    let choice = (|| -> Result<i32> {
        AppendMenuW(popup, MF_STRING, 1, w!("重载配置"))?;
        let check = if locked { MF_CHECKED } else { MF_UNCHECKED };
        AppendMenuW(popup, MF_STRING | check, 2, w!("锁定鼠标穿透"))?;
        AppendMenuW(popup, MF_SEPARATOR, 0, None)?;
        AppendMenuW(popup, MF_STRING, 3, w!("退出 Floatune"))?;
        Ok(TrackPopupMenu(popup, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            point.x, point.y, 0, hwnd, None).0)
    })();
    let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
    DestroyMenu(popup)?;
    match choice? {
        1 => reload(hwnd)?,
        2 => {
            let locked = !locked;
            clear_pointer(hwnd);
            set_click_through(hwnd, locked)?;
            CONFIG.with(|slot| slot.borrow_mut().click_through = locked);
            config::update_keys(&[("click_through", if locked { "true" } else { "false" })]);
            redraw(hwnd)?;
        }
        3 => DestroyWindow(hwnd)?,
        _ => (),
    }
    Ok(())
}

unsafe fn button_at(hwnd: HWND, lparam: LPARAM) -> Option<ControlButton> {
    if smtc::latest_snapshot().1.is_none() { return None; }
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    let dpi = GetDpiForWindow(hwnd);
    CONFIG.with(|slot| render::hit_test(&slot.borrow(), dpi, x, y))
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message != 0 && message == TASKBAR_CREATED.get() {
        if let Some(tray) = TRAY.get() {
            if !notify(hwnd, tray, NIM_ADD) { log(format_args!("WARN tray re-registration failed")); }
        }
        return LRESULT(0);
    }
    let reason = match message {
        WM_TIMER if wparam.0 == 1 => {
            if ANIMATION_TIMER.get() { warn("animation frame", redraw(hwnd)); }
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            let mut track = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE, hwndTrack: hwnd, ..Default::default() };
            let _ = TrackMouseEvent(&mut track);
            let button = button_at(hwnd, lparam);
            if HOVER.replace(button) != button { warn("hover", redraw(hwnd)); }
            return LRESULT(0);
        }
        WM_MOUSELEAVE_MSG => {
            if HOVER.take().is_some() { warn("mouse leave", redraw(hwnd)); }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            if let Some(button) = button_at(hwnd, lparam) {
                SetCapture(hwnd);
                HOVER.set(Some(button));
                PRESS.set(Some(button));
                warn("button down", redraw(hwnd));
            } else {
                let _ = ReleaseCapture();
                SendMessageW(hwnd, WM_NCLBUTTONDOWN, WPARAM(HTCAPTION as usize), LPARAM(0));
                if IsWindow(hwnd).as_bool() { warn("save position", save_position(hwnd)); }
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            if let Some(pressed) = PRESS.take() {
                if GetCapture() == hwnd { let _ = ReleaseCapture(); }
                let hit = button_at(hwnd, lparam);
                HOVER.set(hit);
                if hit == Some(pressed) {
                    let command = match pressed {
                        ControlButton::Previous => smtc::MediaCommand::Previous,
                        ControlButton::PlayPause => smtc::MediaCommand::PlayPause,
                        ControlButton::Next => smtc::MediaCommand::Next,
                    };
                    WORKER.with(|slot| {
                        if let Some(worker) = slot.borrow().as_ref() { worker.command(command); }
                    });
                }
                warn("button up", redraw(hwnd));
            }
            return LRESULT(0);
        }
        WM_CAPTURECHANGED => {
            if PRESS.take().is_some() { HOVER.set(None); warn("capture changed", redraw(hwnd)); }
            return LRESULT(0);
        }
        WM_APP_TRAY => {
            if wparam.0 == 1 && lparam.0 as u32 == WM_RBUTTONUP { warn("tray menu", menu(hwnd)); }
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            if let Some(pos) = (lparam.0 as *const RECT).as_ref().copied() {
                if let Err(err) = SetWindowPos(hwnd, None, pos.left, pos.top, 0, 0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) {
                    log(format_args!("WARN DPI reposition: {err}"));
                }
            }
            // Defer painting until the DPI transition and any synchronous messages finish.
            if let Err(err) = PostMessageW(hwnd, WM_APP_DPI_REDRAW, WPARAM(0), LPARAM(0)) {
                log(format_args!("WARN DPI redraw notification: {err}"));
            }
            return LRESULT(0);
        }
        WM_APP_DPI_REDRAW => {
            if let Err(err) = redraw(hwnd) { log(format_args!("WARN DPI redraw: {err}")); }
            return LRESULT(0);
        }
        WM_APP_MEDIA_UPDATE => {
            sync_audio();
            smtc::log_update(wparam.0 as u64);
            if let Some(tray) = TRAY.get() { notify(hwnd, tray, NIM_MODIFY); }
            if let Err(err) = redraw(hwnd) { log(format_args!("WARN media redraw: {err}")); }
            return LRESULT(0);
        }
        WM_RBUTTONUP => { warn("card menu", menu(hwnd)); return LRESULT(0); }
        WM_KEYDOWN if wparam.0 == VK_ESCAPE_KEY => "Escape",
        WM_CLOSE => "WM_CLOSE",
        WM_DESTROY => {
            if ANIMATION_TIMER.replace(false) { warn("stop animation", KillTimer(hwnd, 1)); }
            if let Some(tray) = TRAY.take() {
                notify(hwnd, tray, NIM_DELETE);
                if tray.owned { warn("destroy tray icon", DestroyIcon(tray.icon)); }
            }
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
