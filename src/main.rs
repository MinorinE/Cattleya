#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod smtc;

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::{w, Error, Result};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub(crate) const WM_APP_MEDIA_UPDATE: u32 = WM_APP + 1;
const VK_ESCAPE_KEY: usize = 0x1B;
static LOG: OnceLock<Mutex<File>> = OnceLock::new();
static BRUSH_DETACHED: AtomicBool = AtomicBool::new(false);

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
    let brush = CreateSolidBrush(COLORREF(0x00241E1E));
    if brush.is_invalid() {
        return Err(Error::from_win32());
    }
    let class_name = w!("FloatuneWindowClass");
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        hCursor: cursor,
        hbrBackground: brush,
        lpszClassName: class_name,
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 {
        let error = Error::from_win32();
        let _ = DeleteObject(brush);
        return Err(error);
    }

    let result = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW, class_name, w!("Floatune"), WS_POPUP,
        100, 100, 320, 84, None, None, instance, None,
    ).and_then(|hwnd| {
        let result = show_and_dispatch(hwnd);
        if IsWindow(hwnd).as_bool() {
            DestroyWindow(hwnd)?;
        }
        result
    });
    UnregisterClassW(class_name, instance)?;
    // If creation failed before detachment, unregistering releases the class brush.
    if BRUSH_DETACHED.load(Ordering::Relaxed) && !DeleteObject(brush).as_bool() {
        log(format_args!("WARN DeleteObject failed for the detached window class brush"));
    }
    result
}

unsafe fn show_and_dispatch(hwnd: HWND) -> Result<()> {
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 {
        return Err(Error::from_win32());
    }
    let width = ((320 * dpi + 48) / 96) as i32;
    let height = ((84 * dpi + 48) / 96) as i32;
    if dpi != 96 {
        SetWindowPos(hwnd, None, 0, 0, width, height, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE)?;
    }
    log(format_args!("HWND={:?} Window DPI={dpi} scale={:.4} physical={}x{} px", hwnd.0, dpi as f64 / 96.0, width, height));
    let _ = ShowWindow(hwnd, SW_SHOW);
    let smtc_handle = smtc::start(hwnd, None, true).map_err(|err| {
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
        WM_APP_MEDIA_UPDATE => {
            smtc::log_update(wparam.0 as u64);
            return LRESULT(0);
        }
        WM_RBUTTONUP => "right click",
        WM_KEYDOWN if wparam.0 == VK_ESCAPE_KEY => "Escape",
        WM_CLOSE => "WM_CLOSE",
        WM_DESTROY => {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            // Take ownership back while the last class window still has a valid HWND.
            if SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, 0) != 0 {
                BRUSH_DETACHED.store(true, Ordering::Relaxed);
            }
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        _ => return DefWindowProcW(hwnd, message, wparam, lparam),
    };
    log(format_args!("Close requested: {reason}"));
    if let Err(error) = DestroyWindow(hwnd) {
        log(format_args!("DestroyWindow failed: {error}"));
    }
    LRESULT(0)
}
