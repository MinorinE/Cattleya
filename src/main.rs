#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod config;
mod render;
mod settings;
mod smtc;

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::process::ExitCode;
use std::cell::{Cell, RefCell};
use render::{ControlButton, ControlHit, Pace};
use config::{CardStyle, DockMode, MiniStyle, MAX_ISLAND_WIDTH, MAX_MINI_SCALE, MAX_UI_SCALE, MIN_ISLAND_WIDTH, MIN_MINI_SCALE, MIN_UI_SCALE};
use std::time::{Instant,Duration};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW,MonitorFromWindow,MONITORINFO,MONITOR_DEFAULTTONEAREST,ScreenToClient};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::{w, Error, Result, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsW, ENUM_CURRENT_SETTINGS, DEVMODEW, MONITORINFOEXW};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS, SetWaitableTimer, CancelWaitableTimer,
    INFINITE, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

#[link(name = "kernel32")]
extern "system" {
    fn CreateWaitableTimerExW(attrs: *const core::ffi::c_void, name: *const u16, flags: u32, access: u32) -> HANDLE;
    fn GetCurrentProcess() -> HANDLE;
    fn GetProcessHeap() -> HANDLE;
    fn HeapCompact(heap: HANDLE, flags: u32) -> usize;
    fn SetProcessWorkingSetSize(process: HANDLE, min: usize, max: usize) -> i32;
}

type WinEventProc = unsafe extern "system" fn(HANDLE, u32, HWND, i32, i32, u32, u32);

#[link(name = "user32")]
extern "system" {
    fn SetWinEventHook(min: u32, max: u32, module: HINSTANCE, proc: WinEventProc, pid: u32, tid: u32, flags: u32) -> HANDLE;
    fn UnhookWinEvent(hook: HANDLE) -> i32;
}

#[link(name = "dwmapi")]
extern "system" {
    fn DwmGetWindowAttribute(hwnd: HWND, attribute: u32, value: *mut core::ffi::c_void, size: u32) -> i32;
}

const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;
const DWMWA_CLOAKED: u32 = 14;

const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const EVENT_SYSTEM_CAPTUREEND: u32 = 0x0009;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;

pub(crate) unsafe fn trim_memory() {
    let heap = GetProcessHeap();
    if !heap.is_invalid() {
        HeapCompact(heap, 0);
    }
    SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
}

struct WinEventHook(HANDLE);
impl Drop for WinEventHook {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe { UnhookWinEvent(self.0); }
        }
    }
}

unsafe fn raise_above_taskbar(hwnd: HWND) {
    if FULLSCREEN_HIDDEN.get() || settings::holds_main() || !IsWindow(hwnd).as_bool() {
        return;
    }
    if CONFIG.with(|slot| { let c = slot.borrow(); !c.always_on_top || c.dock_mode != DockMode::Island }) {
        return;
    }
    let Ok(tray) = FindWindowW(w!("Shell_TrayWnd"), None) else {
        return;
    };
    let mut cur = GetWindow(hwnd, GW_HWNDPREV);
    while let Ok(prev) = cur {
        if prev.0.is_null() {
            break;
        }
        if prev == tray {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            break;
        }
        cur = GetWindow(prev, GW_HWNDPREV);
    }
}

unsafe fn apply_topmost(hwnd: HWND, enabled: bool) -> Result<()> {
    let order = if enabled { HWND_TOPMOST } else { HWND_NOTOPMOST };
    SetWindowPos(hwnd, order, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)
}

unsafe fn is_explorer_window(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 {
        return false;
    }
    let shell = GetShellWindow();
    if !shell.0.is_null() {
        let mut shell_pid = 0u32;
        GetWindowThreadProcessId(shell, Some(&mut shell_pid));
        if shell_pid != 0 && pid == shell_pid {
            return true;
        }
    }
    let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
        return false;
    };
    let mut path = [0u16; 512];
    let mut len = path.len() as u32;
    let ok = QueryFullProcessImageNameW(
        process,
        PROCESS_NAME_WIN32,
        PWSTR(path.as_mut_ptr()),
        &mut len,
    )
    .is_ok();
    let _ = CloseHandle(process);
    if !ok {
        return false;
    }
    let slice = &path[..(len as usize).min(path.len())];
    let start = slice
        .iter()
        .rposition(|&c| c == b'\\' as u16 || c == b'/' as u16)
        .map_or(0, |i| i + 1);
    let base = &slice[start..];
    base.len() == "explorer.exe".len()
        && base
            .iter()
            .zip("explorer.exe".bytes())
            .all(|(&w, b)| w <= 0x7f && (w as u8).to_ascii_lowercase() == b)
}

unsafe fn foreground_fullscreen(main: HWND) -> bool {
    let fg = GetForegroundWindow();
    if fg.0.is_null()
        || fg == main
        || fg == GetDesktopWindow()
        || fg == GetShellWindow()
        || !IsWindowVisible(fg).as_bool()
        || IsIconic(fg).as_bool()
    {
        return false;
    }
    let ex_style = GetWindowLongPtrW(fg, GWL_EXSTYLE) as u32;
    if (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) != 0 {
        return false;
    }
    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(
        fg,
        DWMWA_CLOAKED,
        (&mut cloaked as *mut u32).cast(),
        std::mem::size_of::<u32>() as u32,
    ) >= 0
        && cloaked != 0
    {
        return false;
    }
    let mut name = [0u16; 256];
    let len = GetClassNameW(fg, &mut name) as usize;
    if [
        "CattleyaSettingsClass",
        "Progman",
        "WorkerW",
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
        "TaskListThumbnailWnd",
        "XamlExplorerHostIslandWindow",
        "TopLevelWindowForOverflowXamlIsland",
        "NotifyIconOverflowWindow",
        "Windows.UI.Core.CoreWindow",
    ]
    .iter()
    .any(|class| name[..len].iter().copied().eq(class.encode_utf16()))
    {
        return false;
    }
    let mut bounds = RECT::default();
    let has_bounds = DwmGetWindowAttribute(
        fg,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        (&mut bounds as *mut RECT).cast(),
        std::mem::size_of::<RECT>() as u32,
    ) >= 0
        || GetWindowRect(fg, &mut bounds).is_ok();
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !has_bounds
        || !GetMonitorInfoW(MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST), &mut info).as_bool()
    {
        return false;
    }
    let screen = info.rcMonitor;
    if !(bounds.left <= screen.left
        && bounds.top <= screen.top
        && bounds.right >= screen.right
        && bounds.bottom >= screen.bottom)
    {
        return false;
    }
    !is_explorer_window(fg)
}

unsafe fn sync_fullscreen(hwnd: HWND) -> Result<()> {
    let (enabled, topmost) = CONFIG.with(|slot| {
        let c = slot.borrow();
        (c.hide_on_fullscreen, c.always_on_top)
    });
    let hidden = enabled && foreground_fullscreen(hwnd);
    if FULLSCREEN_HIDDEN.replace(hidden) == hidden { return Ok(()); }
    sync_audio();
    if hidden {
        PACE.set(Pace::Idle);
        sync_dock_timer(hwnd, None)?;
        RENDERER.with(|slot| {
            if let Ok(mut state) = slot.try_borrow_mut() {
                if let Some(renderer) = state.as_mut() {
                    renderer.suspend();
                }
            }
        });
        let _ = ShowWindow(hwnd, SW_HIDE);
        sync_window_timer(hwnd)
    } else {
        if !settings::holds_main() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            if topmost { apply_topmost(hwnd, true)?; }
        }
        redraw(hwnd)
    }
}

unsafe extern "system" fn on_win_event(_: HANDLE, event: u32, target: HWND, object: i32, child: i32, _: u32, _: u32) {
    if event == EVENT_OBJECT_LOCATIONCHANGE && (object != 0 || child != 0 || target != GetForegroundWindow()) {
        return;
    }
    if let Some(hwnd) = MAIN_HWND.get() {
        let _ = PostMessageW(hwnd, WM_APP_SYNC_FOREGROUND, WPARAM(0), LPARAM(0));
    }
}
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
pub(crate) const WM_APP_AUDIO_ACTIVE: u32 = WM_APP + 6;
const WM_APP_SYNC_FOREGROUND: u32 = WM_APP + 5;
const WM_APP_RELOAD_CONFIG: u32 = WM_APP + 4;
const VK_ESCAPE_KEY: usize = 0x1B;
static LOG: OnceLock<Mutex<File>> = OnceLock::new();
const WM_APP_TRAY: u32 = WM_APP + 3;
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
const WM_APP_DPI_REDRAW: u32 = WM_APP + 2;
#[derive(Default)]
struct DockInteraction {
    inside:bool, hover_expanded:bool, transition:Option<Instant>,
    pinned: bool, peek_end: Option<Instant>,
    peek:f32, last_tick:Option<Instant>, counting:bool,
    track:Option<(String,String,String)>, initialized:bool,
}
#[cfg(test)]
mod peek_tests {
    use super::*;

    #[test]
    fn dock_resize_hits_only_the_folded_inward_mini_edge_or_either_island_edge() {
        let dpi = 144;
        for (dock_mode, left, right) in [
            (DockMode::MiniLeft, false, true),
            (DockMode::MiniRight, true, false),
            (DockMode::Island, true, true),
            (DockMode::IslandTop, true, true),
        ] {
            let c = config::Config { dock_mode, ..Default::default() };
            let r = render::card_rect(&c, 0.0, render::effective_scale(&c, dpi));
            let y = (r.top + r.bottom) / 2;
            let hit = |m, x| dock_resize_edge(&c, dpi, m, x, y).is_some();
            assert_eq!(hit(0.0, r.left + 8), left);
            assert_eq!(hit(0.0, r.right - 9), right);
            assert!(!hit(0.0, (r.left + r.right) / 2));
            assert!(!hit(0.1, r.left + 8));
        }
    }

    #[test]
    fn mini_peek_expires_at_deadline_or_yields_to_hover_or_pin() {
        let c = config::Config { dock_mode: DockMode::MiniRight, ..Default::default() };
        let now = Instant::now();
        let end = now + Duration::from_millis(2080);
        for (hover, pin) in [(false, false), (true, false), (false, true)] {
            let mut dock = DockInteraction { peek: 1.7, peek_end: Some(end), ..Default::default() };
            assert_eq!(dock.advance(&c, false, 1.0, now), (true, Some(end)));
            dock.pinned = pin;
            if hover || pin {
                assert_eq!(dock.advance(&c, hover, 1.0, now), (true, None));
                assert_eq!(dock.advance(&c, hover, 1.0, end), (true, None));
            }
            dock.pinned = false;
            assert_eq!(dock.advance(&c, false, 1.0, end), (false, None));
        }
    }
}

impl DockInteraction {
    fn advance(&mut self,c:&config::Config,inside:bool,m:f32,now:Instant)->(bool,Option<Instant>) {
        let elapsed=self.last_tick.replace(now).map_or(0.0,|t|now.duration_since(t).as_secs_f32());
        if c.dock_mode.is_free() {
            self.inside = false;
            self.hover_expanded = false;
            self.transition = None;
            self.counting = false;
            self.peek = 0.0;
            return (true, None);
        }
        if !c.peek_on_track_change || c.peek_duration_sec<=0.0 {self.peek=0.0;}
        if c.dock_mode.is_mini() {
            self.inside = inside;
            self.hover_expanded = inside;
            self.transition = None;
            if inside || self.pinned || self.peek_end.is_some_and(|end| now >= end) { self.peek = 0.0; }
            if self.peek == 0.0 { self.peek_end = None; }
            return (inside || self.pinned || self.peek > 0.0, self.peek_end);
        }
        self.peek_end = None;
        if self.counting && m >= 0.95 {self.peek=(self.peek-elapsed).max(0.0);}
        if inside!=self.inside {
            self.inside=inside;
            self.transition=None;
            if !inside && self.peek>0.0 {self.peek=self.peek.max(0.30);}
        }
        if inside == self.hover_expanded {
            self.transition = None;
        } else if self.transition.is_none() {
            self.transition = Some(now + Duration::from_millis(if inside { 150 } else { 300 }));
        }
        if self.transition.is_some_and(|deadline|now>=deadline) {
            self.hover_expanded=inside;
            self.transition=None;
        }
        self.counting=self.peek>0.0 && m>=0.95 && !inside;
        let peek_end = self.counting.then(|| now + Duration::from_secs_f32(self.peek));
        let deadline = self.transition.into_iter().chain(peek_end).min();
        (self.hover_expanded || self.peek > 0.0, deadline)
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum ResizeEdge {
    Corner,
    Left,
    Right,
}

#[derive(Clone, Copy)]
enum ResizeTarget {
    Main { scale: f32, width: f32, height: f32 },
    Island { width: i32, offset: i32, scale: f32, dpi_scale: f32, centered: bool },
    Mini { scale: f32, width: f32 },
}

#[derive(Clone, Copy)]
struct ResizeDrag {
    origin: POINT,
    edge: ResizeEdge,
    target: ResizeTarget,
    last_frame: Instant,
}

thread_local! {
    static RESIZING: Cell<Option<ResizeDrag>> = const { Cell::new(None) };
    static FULLSCREEN_HIDDEN: Cell<bool> = const { Cell::new(false) };
    static MAIN_HWND: Cell<Option<HWND>> = const { Cell::new(None) };
    static DOCK: RefCell<DockInteraction> = RefCell::new(DockInteraction::default());
    static MINI_PRESS: Cell<Option<POINT>> = const { Cell::new(None) };
    static DRAGGING: Cell<bool> = const {Cell::new(false)};
    static MORPH: Cell<f32> = const {Cell::new(1.0)};
    static AUDIO: RefCell<Option<audio::Handle>> = const { RefCell::new(None) };
    static CONFIG: RefCell<config::Config> = RefCell::new(config::Config::default());
    static WORKER: RefCell<Option<smtc::Handle>> = const { RefCell::new(None) };
    static PACE: Cell<Pace> = const { Cell::new(Pace::Idle) };
    static REFRESH_HZ: Cell<u32> = const { Cell::new(60) };
    static MODAL: Cell<bool> = const { Cell::new(false) };
    static FALLBACK_TIMER: Cell<bool> = const { Cell::new(false) };
    static WINDOW_TIMER_MS: Cell<u32> = const { Cell::new(0) };
    static DOCK_DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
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
    let config = config::Config::load();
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
    if FULLSCREEN_HIDDEN.get() || settings::holds_main() {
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
    let config = CONFIG.with(|slot| slot.borrow().clone());
    let (generation, media) = smtc::shared_snapshot();
    let mut cursor=POINT::default();
    let resizing = RESIZING.get().is_some_and(|drag| drag.edge != ResizeEdge::Corner);
    let inside=!resizing && !config.dock_mode.is_free() && !config.click_through &&
        GetCursorPos(&mut cursor).is_ok() && ScreenToClient(hwnd,&mut cursor).as_bool() &&
        {
            let scale = render::effective_scale(&config, dpi);
            (contains(&config, scale, cursor.x, cursor.y)
                && dock_resize_edge(&config, dpi, MORPH.get(), cursor.x, cursor.y).is_none()) || (config.dock_mode.is_mini()
                && DOCK.with(|slot| slot.borrow().inside)
                && render::contains(&config, 0.0, scale, cursor.x, cursor.y))
        };
    if inside && !DOCK.with(|slot| slot.borrow().inside) {
        let mut track = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE, hwndTrack: hwnd, ..Default::default()
        };
        let _ = TrackMouseEvent(&mut track);
    }
    if !config.dock_mode.is_free() {
        HOVER.set(if inside && media.is_some() {
            match render::hit_test(&config, dpi, MORPH.get(), cursor.x, cursor.y) {
                Some(ControlHit::Playback(button)) => Some(button),
                _ => None,
            }
        } else { None });
    }
    let (expanded, deadline) = DOCK.with(|slot| {
        let mut state=slot.borrow_mut();
        if generation!=0 {
            if let Some(snapshot)=media.as_ref() {
                let changed=!state.track.as_ref().is_some_and(|(a,t,r)|a==&snapshot.app && t==&snapshot.title && r==&snapshot.artist);
                if changed {
                    if state.initialized && !resizing && !config.dock_mode.is_free() && config.peek_on_track_change {
                        state.peek=config.peek_duration_sec;
                        state.counting=false;
                        state.peek_end=None;
                    }
                    state.track=Some((snapshot.app.clone(),snapshot.title.clone(),snapshot.artist.clone()));
                }
                state.initialized=true;
            } else {state.track=None;state.peek=0.0;}
        }
        state.advance(&config, inside, MORPH.get(), Instant::now())
    });
    sync_dock_timer(hwnd, deadline)?;
    RENDERER.with(|slot| {
        // WIC/COM and Win32 can dispatch another window message during a frame.
        let Ok(mut state) = slot.try_borrow_mut() else {
            PAINT_AGAIN.set(true);
            return Ok(());
        };
        if let Some(renderer) = state.as_mut() {
            let frame = renderer.paint(hwnd, &config, dpi, media.as_deref(), expanded,HOVER.get(), PRESS.get());
            if config.dock_mode.is_mini() && frame.is_ok() {
                let end = DOCK.with(|slot| {
                    let mut dock = slot.borrow_mut();
                    if dock.peek <= 0.0 || dock.peek_end.is_some() { return None; }
                    let end = renderer.open_at().max(Instant::now()) + Duration::from_secs_f32(dock.peek);
                    dock.peek_end = Some(end);
                    Some(end)
                });
                if end.is_some() { sync_dock_timer(hwnd, end)?; }
            }
            let previous_morph = MORPH.replace(renderer.morph());
            if config.dock_mode.is_mini() && (previous_morph == 0.0) != (renderer.morph() == 0.0) {
                sync_audio();
            }
            let pace = match &frame {
                _ if FULLSCREEN_HIDDEN.get() || settings::holds_main() => {
                    // A fullscreen notification can arrive while paint holds the renderer.
                    renderer.suspend();
                    Pace::Idle
                }
                Ok(pace) => *pace,
                Err(_) => Pace::Idle,
            };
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
    })
}

unsafe fn show_and_dispatch(hwnd: HWND, config: &config::Config) -> Result<()> {
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let scale=dpi as f32/96.0;
    SetWindowPos(hwnd,None,(config.x as f32*scale).round() as i32,(config.y as f32*scale).round() as i32,
        0,0,SWP_NOSIZE|SWP_NOZORDER|SWP_NOACTIVATE)?;
    position(hwnd,config,true)?;
    let initial=if config.dock_mode.is_free() {1.0} else {0.0};
    let renderer = render::Renderer::new(initial)?;
    MORPH.set(initial);
    RENDERER.with(|slot| *slot.borrow_mut() = Some(renderer));
    MAIN_HWND.set(Some(hwnd));
    let _hook = WinEventHook(SetWinEventHook(
        EVENT_SYSTEM_FOREGROUND,
        EVENT_SYSTEM_CAPTUREEND,
        HINSTANCE::default(),
        on_win_event,
        0,
        0,
        WINEVENT_OUTOFCONTEXT,
    ));
    let _location_hook = WinEventHook(SetWinEventHook(
        EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, HINSTANCE::default(),
        on_win_event, 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
    ));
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
    let smtc_handle = smtc::start(hwnd, config.preferred_app.clone(), config.fallback_any_player).map_err(|err| {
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
    if let Some(handle) = AUDIO.with(|slot| slot.borrow_mut().take()) { handle.shutdown(); }
    if let Some(handle) = WORKER.with(|slot| slot.borrow_mut().take()) { handle.shutdown(); }
    result
}

pub(crate) fn sync_audio() {
    let active = !FULLSCREEN_HIDDEN.get()
        && !settings::holds_main()
        && CONFIG.with(|slot| {
            let c = slot.borrow();
            c.spectrum_enabled && (!c.dock_mode.is_mini() || MORPH.get() > 0.0 || c.mini_style == MiniStyle::Capsule)
        })
        && smtc::shared_snapshot().1.is_some_and(|media| media.status == "Playing");
    AUDIO.with(|slot| {
        if let Some(handle) = slot.borrow().as_ref() { handle.set_active(active); }
    });
}

pub(crate) unsafe fn resume_from_settings(hwnd: HWND) {
    if !IsWindow(hwnd).as_bool() {
        sync_audio();
        return;
    }
    warn("fullscreen visibility", sync_fullscreen(hwnd));
    sync_audio();
    if !FULLSCREEN_HIDDEN.get() {
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        if CONFIG.with(|slot| slot.borrow().always_on_top) {
            warn("restore topmost", apply_topmost(hwnd, true));
        }
        raise_above_taskbar(hwnd);
        warn("resume main card", redraw(hwnd));
    }
}

unsafe fn refresh_hz(hwnd: HWND) -> u32 {
    monitor_refresh_hz(hwnd).clamp(60, 360)
}

unsafe fn monitor_refresh_hz(hwnd: HWND) -> u32 {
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

struct FrameTimer { handle: HANDLE, high_res: bool }

impl FrameTimer {
    unsafe fn new() -> Option<Self> {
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

fn animation_interval(mode: config::FpsMode, hz: u32, adaptive_high: bool) -> Duration {
    use config::FpsMode::*;
    Duration::from_nanos(match mode {
        Native => 1_000_000_000 / u64::from(hz),
        Adaptive if adaptive_high => 1_000_000_000 / u64::from(hz),
        Fps30 => 33_333_333,
        _ => 16_666_667,
    })
}

unsafe fn sync_dock_timer(hwnd: HWND, deadline: Option<Instant>) -> Result<()> {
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

// Only the compatibility path and system-owned modal loops use WM_TIMER for frames.
unsafe fn sync_window_timer(hwnd: HWND) -> Result<()> {
    let ms = match frame_interval(PACE.get()) {
        Some(_) if MODAL.get() && !matches!(PACE.get(), Pace::Mini | Pace::Progress) => 15,
        Some(period) if (MODAL.get() || FALLBACK_TIMER.get()) && matches!(PACE.get(), Pace::Mini | Pace::Progress) =>
            period.as_nanos().div_ceil(1_000_000) as u32,
        Some(period) if FALLBACK_TIMER.get() => ((period.as_nanos()+500_000)/1_000_000) as u32,
        _ => 0,
    };
    if WINDOW_TIMER_MS.get() == ms { return Ok(()); }
    if ms == 0 {
        KillTimer(hwnd, 1)?;
    } else if SetTimer(hwnd, 1, ms, None) == 0 {
        return Err(Error::from_win32());
    }
    WINDOW_TIMER_MS.set(ms);
    Ok(())
}

unsafe fn modal<T>(hwnd: HWND, run: impl FnOnce() -> T) -> T {
    let previous = MODAL.replace(true);
    warn("modal timer", sync_window_timer(hwnd));
    let result = run();
    MODAL.set(previous);
    if IsWindow(hwnd).as_bool() { warn("restore frame timer", sync_window_timer(hwnd)); }
    result
}

unsafe fn dispatch_messages(hwnd: HWND, mut timer: Option<FrameTimer>) -> Result<()> {
    let mut msg = MSG::default();
    let mut main_period = None;
    let mut main_deadline = Instant::now();
    let mut armed_for = None;
    FALLBACK_TIMER.set(timer.is_none());
    loop {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT { return Ok(()); }
            if settings::is_dialog_message(&msg) { continue; }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        sync_window_timer(hwnd)?;
        let interval = frame_interval(PACE.get());
        if let Some(step) = interval.filter(|_| main_period != interval) {
            main_deadline = Instant::now() + step;
        }
        main_period = interval;
        if let Some(clock) = timer.as_ref() {
            let deadline = interval.map(|_| main_deadline).into_iter()
                .chain(settings::frame_deadline()).min();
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
                    if let Some(step) = interval.filter(|_| main_deadline <= Instant::now()) {
                        warn("animation frame", redraw_frame(hwnd));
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
            _ if !settings::is_dialog_message(&msg) => {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            _ => (),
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
    if pixels.is_null() {
        let _ = DeleteObject(bitmap);
        return Err(Error::new(windows::Win32::Foundation::E_FAIL, "Null tray DIB"));
    }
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
        let (_, snapshot) = smtc::shared_snapshot();
        let title = snapshot.as_ref().map(|s| s.title.as_str()).filter(|s| !s.is_empty()).unwrap_or("Cattleya");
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

unsafe fn monitor_bounds(hwnd:HWND)->Result<MONITORINFO> {
    let mut mi=MONITORINFO{cbSize:std::mem::size_of::<MONITORINFO>() as u32,..Default::default()};
    if !GetMonitorInfoW(MonitorFromWindow(hwnd,MONITOR_DEFAULTTONEAREST),&mut mi).as_bool() {
        SystemParametersInfoW(SPI_GETWORKAREA,0,Some((&mut mi.rcWork as *mut RECT).cast()),SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))?;
        mi.rcMonitor=mi.rcWork;
    }
    Ok(mi)
}

unsafe fn position(hwnd:HWND,c:&config::Config,move_floating:bool)->Result<()> {
    if c.dock_mode.is_free() && !move_floating {return Ok(());}
    let dpi=GetDpiForWindow(hwnd);
    if dpi==0 {return Err(Error::from_win32());}
    let scale=dpi as f32/96.0;
    let px=|v:i32|(v as f32*scale).round() as i32;
    let size = render::physical_size(c, render::effective_scale(c, dpi));
    let mi=monitor_bounds(hwnd)?;
    let work=mi.rcWork;
    let (x,y)=match c.dock_mode {
        DockMode::Island=>{
            let mut tb=RECT::default();
            if let Err(err)=FindWindowW(w!("Shell_TrayWnd"),None).and_then(|tray|GetWindowRect(tray,&mut tb)) {
                log(format_args!("WARN taskbar bounds: {err}"));
                tb = mi.rcMonitor;
                tb.top = if work.bottom < tb.bottom { work.bottom } else { tb.bottom - px(48) };
            }
            let tb_h = (tb.bottom - tb.top).max(1);
            render::TASKBAR_HEIGHT.set(tb_h);
            let pill_h = (render::PILL_HEIGHT * render::effective_scale(c, dpi)).round() as i32;
            let slack = tb_h - pill_h;
            // The legacy default of six logical pixels is the centered position.
            let offset = px(c.island_offset_y.saturating_sub(6));
            let margin = (slack / 2).saturating_sub(offset).clamp(0, slack);
            let pill_bottom = tb.top + margin + pill_h;
            let size = render::physical_size(c, render::effective_scale(c, dpi));
            (tb.left.saturating_add(px(c.island_offset_x)), pill_bottom - size.cy)
        }
        DockMode::IslandTop=>(
            mi.rcMonitor.left + ((mi.rcMonitor.right - mi.rcMonitor.left) - size.cx) / 2,
            mi.rcMonitor.top,
        ),
        DockMode::Floating=>(px(c.x),px(c.y)),
        mode @ (DockMode::MiniLeft | DockMode::MiniRight)=>(if mode==DockMode::MiniLeft {work.left} else {work.right.saturating_sub(size.cx)},
            px(c.y).clamp(work.top,work.bottom.saturating_sub(size.cy).max(work.top))),
    };
    SetWindowPos(hwnd,None,x,y,0,0,SWP_NOZORDER|SWP_NOSIZE|SWP_NOACTIVATE)?;
    REFRESH_HZ.set(refresh_hz(hwnd));
    Ok(())
}

unsafe fn save_position(hwnd: HWND,snap:bool) -> Result<()> {
    let mut bounds = RECT::default();
    GetWindowRect(hwnd, &mut bounds)?;
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let logical = |p: i32| (p as f64 * 96.0 / dpi as f64).round() as i32;
    let mut c=CONFIG.with(|slot|slot.borrow().clone());
    if snap {
        let work=monitor_bounds(hwnd)?.rcWork;
        let threshold = (c.edge_snap_distance as f32 * dpi as f32 / 96.0).round() as i32;
        let near_left = bounds.left <= work.left.saturating_add(threshold);
        let near_right = bounds.right >= work.right.saturating_sub(threshold);
        c.dock_mode = if !c.edge_snap_enabled {
            DockMode::Floating
        } else {
            match (near_left, near_right) {
                (true, true) if bounds.right.abs_diff(work.right) < bounds.left.abs_diff(work.left) => DockMode::MiniRight,
                (true, _) => DockMode::MiniLeft,
                (false, true) => DockMode::MiniRight,
                (false, false) => DockMode::Floating,
            }
        };
        c.y=logical(bounds.top);
        position(hwnd,&c,false)?;
        GetWindowRect(hwnd,&mut bounds)?;
    }
    let mode = c.dock_mode;
    let x = logical(bounds.left);
    let y = logical(bounds.top);
    CONFIG.with(|slot| {
        let mut c = slot.borrow_mut();
        c.dock_mode = mode;
        if mode.is_free() { c.x = x; }
        if !matches!(mode, DockMode::Island | DockMode::IslandTop) { c.y = y; }
    });
    match mode {
        DockMode::Island | DockMode::IslandTop => config::update_keys(&[("dock_mode", mode.as_str())]),
        DockMode::MiniLeft | DockMode::MiniRight =>
            config::update_keys(&[("dock_mode", mode.as_str()), ("y", &y.to_string())]),
        DockMode::Floating =>
            config::update_keys(&[("dock_mode", mode.as_str()), ("x", &x.to_string()), ("y", &y.to_string())]),
    }
    settings::sync_external();
    sync_audio();
    Ok(())
}

unsafe fn clear_pointer(hwnd: HWND) {
    MINI_PRESS.set(None);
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
    apply_settings(hwnd, config::Config::load())
}

unsafe fn apply_settings(hwnd: HWND, c: config::Config) -> Result<()> {
    finish_resize(hwnd);
    let keep_monitor = CONFIG.with(|slot| {
        let old = slot.borrow();
        (c.card_style != old.card_style || c.mini_style != old.mini_style || c.mini_scale != old.mini_scale)
            && (c.dock_mode, c.x, c.y) == (old.dock_mode, old.x, old.y)
    });
    clear_pointer(hwnd);
    set_click_through(hwnd, c.click_through)?;
    if CONFIG.with(|slot| slot.borrow().dock_mode != c.dock_mode) {
        DOCK.with(|slot| *slot.borrow_mut() = DockInteraction::default());
        if settings::holds_main() {
            RENDERER.with(|slot| {
                if let Some(card) = slot.borrow_mut().as_mut() {
                    card.reset_morph(c.dock_mode.is_free());
                    MORPH.set(card.morph());
                }
            });
        }
    }
    CONFIG.with(|slot| *slot.borrow_mut() = c.clone());
    settings::sync_external();
    apply_topmost(hwnd, c.always_on_top)?;
    sync_fullscreen(hwnd)?;
    sync_audio();
    WORKER.with(|slot| {
        if let Some(worker) = slot.borrow().as_ref() { worker.set_filter(c.preferred_app.clone(), c.fallback_any_player); }
    });
    // Recalculate once if the requested position moves the window to another DPI.
    for _ in 0..2 {
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 { return Err(Error::from_win32()); }
        let physical = |v: i32| (v as f64 * dpi as f64 / 96.0).round() as i32;
        if !keep_monitor && !matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop) {
            SetWindowPos(hwnd,None,physical(c.x),physical(c.y),0,0,SWP_NOSIZE|SWP_NOACTIVATE|SWP_NOZORDER)?;
        }
        position(hwnd,&c,true)?;
        if GetDpiForWindow(hwnd) == dpi { break; }
    }
    redraw(hwnd)
}

unsafe fn menu(hwnd: HWND) -> Result<()> {
    let mut point = POINT::default();
    GetCursorPos(&mut point)?;
    let _ = SetForegroundWindow(hwnd);
    let popup = CreatePopupMenu()?;
    let (locked, topmost, hide) = CONFIG.with(|slot| {
        let c = slot.borrow();
        (c.click_through, c.always_on_top, c.hide_on_fullscreen)
    });
    let modes=[(DockMode::Floating,w!("自由悬浮")),(DockMode::Island,w!("任务栏灵动岛")),
        (DockMode::MiniLeft,w!("左侧吸边 Mini")),(DockMode::MiniRight,w!("右侧吸边 Mini")),
        (DockMode::IslandTop,w!("顶部灵动岛"))];
    let styles = [(CardStyle::Horizontal, w!("横向卡片")), (CardStyle::Portrait, w!("大封面主卡"))];
    let choice = (|| -> Result<i32> {
        AppendMenuW(popup, MF_STRING, 4, w!("设置..."))?;
        AppendMenuW(popup, MF_SEPARATOR, 0, None)?;
        let (mode, style) = CONFIG.with(|slot| {
            let c = slot.borrow();
            (c.dock_mode, c.card_style)
        });
        AppendMenuW(popup, MF_STRING | MF_GRAYED, 0, w!("停靠形态"))?;
        for (i,(item,label)) in modes.iter().enumerate() {
            AppendMenuW(popup,MF_STRING|if *item==mode {MF_CHECKED} else {MF_UNCHECKED},10+i,*label)?;
        }
        AppendMenuW(popup, MF_SEPARATOR, 0, None)?;
        AppendMenuW(popup, MF_STRING | MF_GRAYED, 0, w!("主卡样式"))?;
        for (i, (item, label)) in styles.iter().enumerate() {
            let check = if *item == style { MF_CHECKED } else { MF_UNCHECKED };
            AppendMenuW(popup, MF_STRING | check, 20 + i, *label)?;
        }
        AppendMenuW(popup,MF_SEPARATOR,0,None)?;
        AppendMenuW(popup, MF_STRING, 1, w!("重载配置"))?;
        for (id, label, enabled) in [(5, w!("窗口置顶"), topmost), (6, w!("全屏时自动隐藏"), hide)] {
            AppendMenuW(popup, MF_STRING | if enabled { MF_CHECKED } else { MF_UNCHECKED }, id, label)?;
        }
        if mode.is_mini() {
            let pinned = DOCK.with(|slot| slot.borrow().pinned);
            AppendMenuW(popup, MF_STRING | if pinned { MF_CHECKED } else { MF_UNCHECKED }, 7, w!("固定展开"))?;
        }
        let check = if locked { MF_CHECKED } else { MF_UNCHECKED };
        AppendMenuW(popup, MF_STRING | check, 2, w!("锁定鼠标穿透"))?;
        AppendMenuW(popup, MF_SEPARATOR, 0, None)?;
        AppendMenuW(popup, MF_STRING, 3, w!("退出 Cattleya"))?;
        Ok(modal(hwnd, || TrackPopupMenu(popup, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            point.x, point.y, 0, hwnd, None).0))
    })();
    let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
    DestroyMenu(popup)?;
    match choice? {
        7 => {
            DOCK.with(|slot| { let mut dock = slot.borrow_mut(); dock.pinned = !dock.pinned; });
            redraw(hwnd)?;
        }
        4 => settings::open(hwnd)?,
        id @ 10..=14=>{
            let mut c = CONFIG.with(|slot| slot.borrow().clone());
            c.dock_mode = modes[(id-10) as usize].0;
            let floating = c.dock_mode == DockMode::Floating;
            if floating && c.edge_snap_enabled {
                let dpi = GetDpiForWindow(hwnd);
                if dpi == 0 { return Err(Error::from_win32()); }
                let scale = dpi as f32 / 96.0;
                let size = render::physical_size(&c, render::effective_scale(&c, dpi));
                let work = monitor_bounds(hwnd)?.rcWork;
                let threshold = (c.edge_snap_distance as f32 * scale).round() as i32;
                let margin = threshold.saturating_add(8);
                let min_x = work.left.saturating_add(margin);
                let max_x = work.right.saturating_sub(size.cx).saturating_sub(margin).max(min_x);
                let x = ((c.x as f32 * scale).round() as i32).clamp(min_x, max_x);
                let scale = f64::from(scale);
                let first = (f64::from(min_x) / scale).ceil();
                let last = (f64::from(max_x) / scale).floor();
                let logical = (f64::from(x) / scale).round();
                c.x = if first <= last { logical.clamp(first, last) } else { logical } as i32;
            }
            DOCK.with(|slot| {
                let mut dock = slot.borrow_mut();
                dock.pinned = false;
                dock.peek_end = None;
                dock.peek = 0.0;
                dock.hover_expanded = false;
                dock.transition = None;
                dock.inside = false;
            });
            position(hwnd, &c, c.dock_mode.is_free())?;
            CONFIG.with(|slot| *slot.borrow_mut() = c);
            save_position(hwnd, false)?;
            redraw(hwnd)?;
        }
        id @ 20..=21 => {
            let mut c = CONFIG.with(|slot| slot.borrow().clone());
            c.card_style = styles[(id - 20) as usize].0;
            clear_pointer(hwnd);
            position(hwnd, &c, true)?;
            let style = c.card_style;
            CONFIG.with(|slot| *slot.borrow_mut() = c);
            config::update_keys(&[("card_style", style.as_str())]);
            settings::sync_external();
            redraw(hwnd)?;
        }
        1 => reload(hwnd)?,
        2 => {
            let locked = !locked;
            clear_pointer(hwnd);
            set_click_through(hwnd, locked)?;
            CONFIG.with(|slot| slot.borrow_mut().click_through = locked);
            settings::sync_external();
            config::update_keys(&[("click_through", if locked { "true" } else { "false" })]);
            redraw(hwnd)?;
        }
        5 => {
            apply_topmost(hwnd, !topmost)?;
            CONFIG.with(|slot| slot.borrow_mut().always_on_top = !topmost);
            config::update_keys(&[("always_on_top", if topmost { "false" } else { "true" })]);
            settings::sync_external();
        }
        6 => {
            CONFIG.with(|slot| slot.borrow_mut().hide_on_fullscreen = !hide);
            config::update_keys(&[("hide_on_fullscreen", if hide { "false" } else { "true" })]);
            settings::sync_external();
            sync_fullscreen(hwnd)?;
        }
        3 => DestroyWindow(hwnd)?,
        _ => (),
    }
    Ok(())
}

fn contains(c:&config::Config,s:f32,x:i32,y:i32)->bool {
    render::contains(c, MORPH.get(), s, x, y)
}
unsafe fn on_card(hwnd:HWND,l:LPARAM)->bool {
    let dpi = GetDpiForWindow(hwnd);
    CONFIG.with(|slot| {
        let c = slot.borrow();
        contains(&c, render::effective_scale(&c, dpi), l.0 as i16 as i32, (l.0 >> 16) as i16 as i32)
    })
}
unsafe fn reposition_dock(hwnd:HWND)->Result<()> {
    let c=CONFIG.with(|slot|slot.borrow().clone());
    sync_fullscreen(hwnd)?;
    if !DRAGGING.get() {position(hwnd,&c,false)?;}
    redraw(hwnd)
}
unsafe fn control_at(hwnd: HWND, lparam: LPARAM) -> Option<ControlHit> {
    if !on_card(hwnd, lparam) { return None; }
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    let dpi = GetDpiForWindow(hwnd);
    CONFIG.with(|slot| render::hit_test(&slot.borrow(), dpi,MORPH.get(), x, y))
}

unsafe fn button_at(hwnd: HWND, lparam: LPARAM) -> Option<ControlButton> {
    match control_at(hwnd, lparam) {
        Some(ControlHit::Playback(button)) if smtc::shared_snapshot().1.is_some() => Some(button),
        _ => None,
    }
}

fn dock_resize_edge(c: &config::Config, dpi: u32, morph: f32, x: i32, y: i32) -> Option<ResizeEdge> {
    if morph != 0.0 || c.click_through || c.dock_mode.is_free() { return None; }
    let scale = render::effective_scale(c, dpi);
    if !render::contains(c, morph, scale, x, y) { return None; }
    let bounds = render::card_rect(c, morph, scale);
    let zone = (7.0 * dpi as f32 / 96.0).round() as i32;
    if c.dock_mode != DockMode::MiniLeft && x - bounds.left < zone {
        Some(ResizeEdge::Left)
    } else if c.dock_mode != DockMode::MiniRight && bounds.right - 1 - x < zone {
        Some(ResizeEdge::Right)
    } else {
        None
    }
}

unsafe fn resize_grip(hwnd: HWND, x: i32, y: i32) -> Option<ResizeEdge> {
    let dpi = GetDpiForWindow(hwnd);
    CONFIG.with(|slot| {
        let c = slot.borrow();
        let morph = MORPH.get();
        if render::in_resize_grip(&c, dpi, morph, x, y) {
            Some(ResizeEdge::Corner)
        } else {
            dock_resize_edge(&c, dpi, morph, x, y)
        }
    })
}

unsafe fn resize_origin(hwnd: HWND, edge: ResizeEdge) -> Option<ResizeDrag> {
    let mut origin = POINT::default();
    GetCursorPos(&mut origin).ok()?;
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return None; }
    CONFIG.with(|slot| {
        let c = slot.borrow();
        let scale = render::effective_scale(&c, dpi);
        let dpi_scale = dpi as f32 / 96.0;
        let target = match c.dock_mode {
            DockMode::Floating => {
                let size = render::physical_size(&c, scale);
                ResizeTarget::Main { scale: c.ui_scale, width: size.cx as f32 / c.ui_scale, height: size.cy as f32 / c.ui_scale }
            }
            DockMode::Island | DockMode::IslandTop => ResizeTarget::Island {
                width: c.island_width, offset: c.island_offset_x, scale, dpi_scale,
                centered: c.dock_mode == DockMode::IslandTop,
            },
            DockMode::MiniLeft | DockMode::MiniRight => ResizeTarget::Mini {
                scale: c.mini_scale, width: render::mini_base_width(&c) * dpi_scale,
            },
        };
        Some(ResizeDrag { origin, edge, target, last_frame: Instant::now() })
    })
}

unsafe fn update_resize(hwnd: HWND, drag: ResizeDrag) -> Result<bool> {
    let mut point = POINT::default();
    GetCursorPos(&mut point)?;
    let dx = point.x as f32 - drag.origin.x as f32;
    let dy = point.y as f32 - drag.origin.y as f32;
    let outward = if drag.edge == ResizeEdge::Left { -dx } else { dx };
    let hundredths = |v: f32| (v * 100.0).round() / 100.0;
    let changed = CONFIG.with(|slot| {
        let mut c = slot.borrow_mut();
        match drag.target {
            ResizeTarget::Main { scale, width, height } => {
                let delta = (dx * width + dy * height) / (width * width + height * height);
                let next = hundredths((scale + delta).clamp(MIN_UI_SCALE, MAX_UI_SCALE));
                std::mem::replace(&mut c.ui_scale, next) != next
            }
            ResizeTarget::Island { width, offset, scale, dpi_scale, centered } => {
                let multiplier = if centered { 2.0 } else { 1.0 };
                let next = (width as f32 + multiplier * outward / scale).round() as i32;
                let next = next.clamp(MIN_ISLAND_WIDTH, MAX_ISLAND_WIDTH);
                if !centered && drag.edge == ResizeEdge::Left {
                    // Hold the opposite edge until the island reaches the taskbar's left edge.
                    let shift = ((width - next) as f32 * scale / dpi_scale).round() as i32;
                    c.island_offset_x = offset.saturating_add(shift).max(offset.min(0));
                }
                std::mem::replace(&mut c.island_width, next) != next
            }
            ResizeTarget::Mini { scale, width } => {
                let next = hundredths((scale + outward / width).clamp(MIN_MINI_SCALE, MAX_MINI_SCALE));
                std::mem::replace(&mut c.mini_scale, next) != next
            }
        }
    });
    if changed && drag.edge != ResizeEdge::Corner {
        let c = CONFIG.with(|slot| slot.borrow().clone());
        position(hwnd, &c, false)?;
    }
    Ok(changed)
}

unsafe fn redraw_frame(hwnd: HWND) -> Result<()> {
    if let Some(mut drag) = RESIZING.get() {
        let now = Instant::now();
        if now.duration_since(drag.last_frame) < Duration::from_millis(16) { return Ok(()); }
        drag.last_frame = now;
        RESIZING.set(Some(drag));
    }
    redraw(hwnd)
}

unsafe fn finish_resize(hwnd: HWND) {
    let Some(drag) = RESIZING.take() else { return; };
    if GetCapture() == hwnd { let _ = ReleaseCapture(); }
    CONFIG.with(|slot| {
        let c = slot.borrow();
        match drag.target {
            ResizeTarget::Main { .. } => config::update_keys(&[("ui_scale", &format!("{:.2}", c.ui_scale))]),
            ResizeTarget::Mini { .. } => config::update_keys(&[("mini_scale", &format!("{:.2}", c.mini_scale))]),
            ResizeTarget::Island { centered, .. } => {
                let width = c.island_width.to_string();
                if !centered && drag.edge == ResizeEdge::Left {
                    config::update_keys(&[("island_width", &width), ("island_offset_x", &c.island_offset_x.to_string())]);
                } else {
                    config::update_keys(&[("island_width", &width)]);
                }
            }
        }
    });
    settings::sync_external();
    warn("resize complete", redraw(hwnd));
}

unsafe fn drag_card(hwnd: HWND) {
    MINI_PRESS.set(None);
    if GetCapture() == hwnd { let _ = ReleaseCapture(); }
    DRAGGING.set(true);
    modal(hwnd, || SendMessageW(hwnd, WM_NCLBUTTONDOWN, WPARAM(HTCAPTION as usize), LPARAM(0)));
    REFRESH_HZ.set(refresh_hz(hwnd));
    DRAGGING.set(false);
    if IsWindow(hwnd).as_bool() {
        warn("save position", save_position(hwnd, true));
        warn("snap redraw", redraw(hwnd));
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message != 0 && message == TASKBAR_CREATED.get() {
        warn("taskbar position",reposition_dock(hwnd));
        if let Some(tray) = TRAY.get() {
            if !notify(hwnd, tray, NIM_ADD) { log(format_args!("WARN tray re-registration failed")); }
        }
        return LRESULT(0);
    }
    let reason = match message {
        WM_TIMER if wparam.0 == 1 => {
            if WINDOW_TIMER_MS.get() != 0 { warn("animation frame", redraw_frame(hwnd)); }
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == 2 => {
            if DOCK_DEADLINE.get().is_some() {
                warn("dock deadline", sync_dock_timer(hwnd, None).and_then(|_| redraw(hwnd)));
            }
            return LRESULT(0);
        }
        WM_SETCURSOR if lparam.0 as u16 == HTCLIENT as u16 => {
            let mut point = POINT::default();
            let edge = RESIZING.get().map(|drag| drag.edge).or_else(|| {
                (GetCursorPos(&mut point).is_ok() && ScreenToClient(hwnd, &mut point).as_bool())
                    .then(|| resize_grip(hwnd, point.x, point.y)).flatten()
            });
            if let Some(edge) = edge {
                let icon = if edge == ResizeEdge::Corner { IDC_SIZENWSE } else { IDC_SIZEWE };
                if let Ok(cursor) = LoadCursorW(None, icon) {
                    SetCursor(cursor);
                    return LRESULT(1);
                }
            }
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        WM_MOUSEMOVE => {
            if let Some(drag) = RESIZING.get() {
                let result = update_resize(hwnd, drag).and_then(|changed| {
                    if drag.edge == ResizeEdge::Corner { redraw_frame(hwnd) }
                    else if changed { redraw(hwnd) }
                    else { Ok(()) }
                });
                warn("resize", result);
                return LRESULT(0);
            }
            if let Some(origin) = MINI_PRESS.get() {
                let mut point = POINT::default();
                if GetCursorPos(&mut point).is_ok() &&
                    ((point.x-origin.x).abs() >= GetSystemMetrics(SM_CXDRAG).max(1) ||
                     (point.y-origin.y).abs() >= GetSystemMetrics(SM_CYDRAG).max(1)) {
                    drag_card(hwnd);
                    return LRESULT(0);
                }
            }
            let mut track = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE, hwndTrack: hwnd, ..Default::default() };
            let _ = TrackMouseEvent(&mut track);
            let button = button_at(hwnd, lparam);
            if HOVER.replace(button) != button || CONFIG.with(|c| !c.borrow().dock_mode.is_free()) { warn("hover", redraw(hwnd)); }
            return LRESULT(0);
        }
        WM_MOUSELEAVE_MSG => {
            if HOVER.take().is_some() || CONFIG.with(|c| !c.borrow().dock_mode.is_free()) { warn("mouse leave", redraw(hwnd)); }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            if !on_card(hwnd,lparam) {return LRESULT(0);}
            let mode=CONFIG.with(|slot|slot.borrow().dock_mode);
            let edge = resize_grip(hwnd, lparam.0 as i16 as i32, (lparam.0 >> 16) as i16 as i32);
            if let Some(drag) = edge.and_then(|edge| resize_origin(hwnd, edge)) {
                SetCapture(hwnd);
                RESIZING.set(Some(drag));
                MINI_PRESS.set(None);
                if !mode.is_free() {
                    DOCK.with(|slot| {
                        let mut dock = slot.borrow_mut();
                        dock.peek = 0.0;
                        dock.peek_end = None;
                        dock.transition = None;
                    });
                }
                return LRESULT(0);
            }
            if !mode.is_free() && MORPH.get()<0.90 {
                DOCK.with(|slot|{let mut d=slot.borrow_mut();d.hover_expanded=true;d.transition=None;});
                if matches!(mode, DockMode::MiniLeft | DockMode::MiniRight) {
                    let mut point = POINT::default();
                    if GetCursorPos(&mut point).is_ok() {
                        SetCapture(hwnd);
                        MINI_PRESS.set(Some(point));
                    }
                }
                warn("expand",redraw(hwnd));return LRESULT(0);
            }
            let hit = control_at(hwnd, lparam);
            if matches!(hit, Some(ControlHit::Favorite)) {
                return LRESULT(0);
            }
            if let (Some(ControlHit::Playback(button)), Some(media)) = (hit, smtc::shared_snapshot().1) {
                if button == ControlButton::Order && media.order.next().is_none() {
                    return LRESULT(0);
                }
                SetCapture(hwnd);
                HOVER.set(Some(button));
                PRESS.set(Some(button));
                warn("button down", redraw(hwnd));
            } else if matches!(mode, DockMode::Floating | DockMode::MiniLeft | DockMode::MiniRight) {
                drag_card(hwnd);
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            if let Some(drag) = RESIZING.get() {
                warn("final resize", update_resize(hwnd, drag).map(|_| ()));
                finish_resize(hwnd);
                return LRESULT(0);
            }
            if MINI_PRESS.take().is_some() {
                if GetCapture() == hwnd { let _ = ReleaseCapture(); }
                if PRESS.get().is_none() { warn("mini release", redraw(hwnd)); }
            }
            if let Some(pressed) = PRESS.take() {
                if GetCapture() == hwnd { let _ = ReleaseCapture(); }
                let hit = button_at(hwnd, lparam);
                HOVER.set(hit);
                if hit == Some(pressed) {
                    let command = match pressed {
                        ControlButton::Order => smtc::MediaCommand::CycleOrder,
                        ControlButton::Previous => smtc::MediaCommand::Previous,
                        ControlButton::PlayPause => smtc::MediaCommand::PlayPause,
                        ControlButton::Next => smtc::MediaCommand::Next,
                    };
                    if matches!(pressed, ControlButton::Previous | ControlButton::Next) {
                        RENDERER.with(|slot| {
                            if let Ok(mut state) = slot.try_borrow_mut() {
                                if let Some(renderer) = state.as_mut() {
                                    renderer.record_navigation(pressed == ControlButton::Previous);
                                }
                            }
                        });
                    }
                    WORKER.with(|slot| {
                        if let Some(worker) = slot.borrow().as_ref() { worker.command(command); }
                    });
                }
                warn("button up", redraw(hwnd));
            }
            return LRESULT(0);
        }
        WM_CAPTURECHANGED => {
            finish_resize(hwnd);
            MINI_PRESS.set(None);
            if PRESS.take().is_some() { HOVER.set(None); warn("capture changed", redraw(hwnd)); }
            return LRESULT(0);
        }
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
        WM_APP_TRAY => {
            if wparam.0 == 1 && lparam.0 as u32 == WM_LBUTTONDBLCLK { warn("open settings", settings::open(hwnd)); }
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
            REFRESH_HZ.set(refresh_hz(hwnd));
            // Defer painting until the DPI transition and any synchronous messages finish.
            if let Some(active) = RESIZING.get() {
                if let Some(drag) = resize_origin(hwnd, active.edge) { RESIZING.set(Some(drag)); }
            }
            if let Err(err) = PostMessageW(hwnd, WM_APP_DPI_REDRAW, WPARAM(0), LPARAM(0)) {
                log(format_args!("WARN DPI redraw notification: {err}"));
            }
            return LRESULT(0);
        }
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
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
            if !FULLSCREEN_HIDDEN.get() && !settings::holds_main() && MORPH.get() == 0.0
                && matches!(PACE.get(), Pace::Idle | Pace::Progress)
                && CONFIG.with(|slot| {
                    let c = slot.borrow();
                    c.dock_mode.is_mini() && c.mini_style == MiniStyle::Capsule && c.spectrum_enabled
                })
            {
                warn("Mini spectrum wake", redraw(hwnd));
            }
            return LRESULT(0);
        }
        WM_APP_MEDIA_UPDATE => {
            sync_audio();
            smtc::log_update(wparam.0 as u64);
            if let Some(tray) = TRAY.get() { notify(hwnd, tray, NIM_MODIFY); }
            settings::on_media_update();
            if let Err(err) = redraw(hwnd) { log(format_args!("WARN media redraw: {err}")); }
            return LRESULT(0);
        }
        WM_RBUTTONUP => { if on_card(hwnd,lparam) {warn("card menu", menu(hwnd));} return LRESULT(0); }
        WM_KEYDOWN if wparam.0 == VK_ESCAPE_KEY => "Escape",
        WM_CLOSE => "WM_CLOSE",
        WM_DESTROY => {
            finish_resize(hwnd);
            settings::shutdown();
            if WINDOW_TIMER_MS.replace(0) != 0 { warn("stop animation", KillTimer(hwnd, 1)); }
            warn("stop dock deadline", sync_dock_timer(hwnd, None));
            if let Some(tray) = TRAY.take() {
                notify(hwnd, tray, NIM_DELETE);
                if tray.owned { warn("destroy tray icon", DestroyIcon(tray.icon)); }
            }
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
