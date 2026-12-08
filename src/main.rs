#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod render;
mod smtc;

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::process::ExitCode;
use std::cell::RefCell;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::{w, Error, Result};
use windows::Win32::Foundation::{RECT, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub(crate) const WM_APP_MEDIA_UPDATE: u32 = WM_APP + 1;
const VK_ESCAPE_KEY: usize = 0x1B;
static LOG: OnceLock<Mutex<File>> = OnceLock::new();
static CONFIG: OnceLock<config::Config> = OnceLock::new();
const WM_APP_DPI_REDRAW: u32 = WM_APP + 2;
thread_local! {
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
    let file = OpenOptions::new().create(true).append(true).open(exe.with_file_name("debug.log"))?;
    let _ = LOG.set(Mutex::new(file));
    std::panic::set_hook(Box::new(|info| {
        // PanicHookInfo's Display includes file:line:column and the panic message.
        log(format_args!("PANIC {info}"));
    }));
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
    let config = CONFIG.get_or_init(config::Config::load);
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
        let result = show_and_dispatch(hwnd, config);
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
    let Some(config) = CONFIG.get() else { return Ok(()) };
    let (_, media) = smtc::latest_snapshot();
    RENDERER.with(|slot| {
        if let Some(renderer) = slot.borrow_mut().as_mut() {
            renderer.paint(hwnd, config, dpi, media.as_ref())?;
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
    let result = dispatch_messages();
    smtc_handle.shutdown();
    result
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

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let reason = match message {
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
            smtc::log_update(wparam.0 as u64);
            if let Err(err) = redraw(hwnd) { log(format_args!("WARN media redraw: {err}")); }
            return LRESULT(0);
        }
        WM_RBUTTONUP => "right click",
        WM_KEYDOWN if wparam.0 == VK_ESCAPE_KEY => "Escape",
        WM_CLOSE => "WM_CLOSE",
        WM_DESTROY => {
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
