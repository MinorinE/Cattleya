//! Pointer input, dock state, and window placement in physical screen coordinates.
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};
use windows::core::{w, Error, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, ScreenToClient, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{self, DockMode, MAX_ISLAND_WIDTH, MAX_MINI_SCALE, MAX_UI_SCALE,
    MIN_ISLAND_WIDTH, MIN_MINI_SCALE, MIN_UI_SCALE};
use crate::frame::{modal, redraw, redraw_frame, refresh_hz, REFRESH_HZ};
use crate::render::{self, ControlButton, ControlHit};
use crate::win32::{mouse_xy, track_mouse_leave, WM_MOUSELEAVE_MSG};
use crate::{log, settings, smtc, sync_audio, warn, CONFIG, RENDERER, WORKER};

#[derive(Default)]
struct DockInteraction {
    inside:bool, hover_expanded:bool, transition:Option<Instant>,
    pinned: bool, peek_end: Option<Instant>,
    peek:f32, last_tick:Option<Instant>, counting:bool,
    track:Option<(String,String,String)>, initialized:bool,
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
    static DOCK: RefCell<DockInteraction> = RefCell::new(DockInteraction::default());
    static MINI_PRESS: Cell<Option<POINT>> = const { Cell::new(None) };
    static DRAGGING: Cell<bool> = const {Cell::new(false)};
    pub(crate) static MORPH: Cell<f32> = const {Cell::new(1.0)};
    pub(crate) static HOVER: Cell<Option<ControlButton>> = const { Cell::new(None) };
    pub(crate) static PRESS: Cell<Option<ControlButton>> = const { Cell::new(None) };
}

pub(crate) fn dock_pinned() -> bool { DOCK.with(|slot| slot.borrow().pinned) }
pub(crate) fn toggle_dock_pin() {
    DOCK.with(|slot| { let mut dock = slot.borrow_mut(); dock.pinned = !dock.pinned; });
}
pub(crate) fn clear_dock_hover() {
    DOCK.with(|slot| {
        let mut dock = slot.borrow_mut();
        dock.pinned = false;
        dock.peek_end = None;
        dock.peek = 0.0;
        dock.hover_expanded = false;
        dock.transition = None;
        dock.inside = false;
    });
}
pub(crate) fn reset_dock() { DOCK.with(|slot| *slot.borrow_mut() = DockInteraction::default()); }
pub(crate) fn is_dragging() -> bool { DRAGGING.get() }

pub(crate) unsafe fn advance_dock(
    hwnd: HWND, config: &config::Config, dpi: u32, generation: u64, media: Option<&smtc::MediaSnapshot>,
) -> (bool, Option<Instant>) {
    let mut cursor=POINT::default();
    let resizing = RESIZING.get().is_some_and(|drag| drag.edge != ResizeEdge::Corner);
    let inside=!resizing && !config.dock_mode.is_free() && !config.click_through &&
        GetCursorPos(&mut cursor).is_ok() && ScreenToClient(hwnd,&mut cursor).as_bool() &&
        {
            let scale = render::effective_scale(config, dpi);
            (contains(config, scale, cursor.x, cursor.y)
                && dock_resize_edge(config, dpi, MORPH.get(), cursor.x, cursor.y).is_none()) || (config.dock_mode.is_mini()
                && DOCK.with(|slot| slot.borrow().inside)
                && render::contains(config, 0.0, scale, cursor.x, cursor.y))
        };
    if inside && !DOCK.with(|slot| slot.borrow().inside) {
        track_mouse_leave(hwnd);
    }
    if !config.dock_mode.is_free() {
        HOVER.set(if inside && media.is_some() {
            match render::hit_test(config, dpi, MORPH.get(), cursor.x, cursor.y) {
                Some(ControlHit::Playback(button)) => Some(button),
                _ => None,
            }
        } else { None });
    }
    DOCK.with(|slot| {
        let mut state=slot.borrow_mut();
        if generation!=0 {
            if let Some(snapshot)=media {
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
        state.advance(config, inside, MORPH.get(), Instant::now())
    })
}

pub(crate) fn arm_mini_peek(renderer: &render::Renderer) -> Option<Instant> {
    DOCK.with(|slot| {
        let mut dock = slot.borrow_mut();
        if dock.peek <= 0.0 || dock.peek_end.is_some() { return None; }
        let end = renderer.open_at().max(Instant::now()) + Duration::from_secs_f32(dock.peek);
        dock.peek_end = Some(end);
        Some(end)
    })
}

fn snap_mode(bounds: RECT, work: RECT, threshold: i32) -> DockMode {
    let near_left = bounds.left <= work.left.saturating_add(threshold);
    let near_right = bounds.right >= work.right.saturating_sub(threshold);
    match (near_left, near_right) {
        (true, true) if bounds.right.abs_diff(work.right) < bounds.left.abs_diff(work.left) => DockMode::MiniRight,
        (true, _) => DockMode::MiniLeft,
        (false, true) => DockMode::MiniRight,
        (false, false) => DockMode::Floating,
    }
}

pub(crate) unsafe fn monitor_bounds(hwnd:HWND)->Result<MONITORINFO> {
    let mut mi=MONITORINFO{cbSize:std::mem::size_of::<MONITORINFO>() as u32,..Default::default()};
    if !GetMonitorInfoW(MonitorFromWindow(hwnd,MONITOR_DEFAULTTONEAREST),&mut mi).as_bool() {
        SystemParametersInfoW(SPI_GETWORKAREA,0,Some((&mut mi.rcWork as *mut RECT).cast()),SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))?;
        mi.rcMonitor=mi.rcWork;
    }
    Ok(mi)
}

/// Choose a physical-pixel origin on this monitor. Keep a saved position when it
/// leaves the card clear; otherwise minimize overlap, then movement. Coordinates
/// stay signed throughout (a monitor may be left of or above the primary one).
pub(crate) fn settings_origin(card: RECT, work: RECT, size: SIZE, dpi: u32, preferred: Option<POINT>) -> POINT {
    let (w, h) = (i64::from(size.cx), i64::from(size.cy));
    let (l, t, r, b) = (i64::from(card.left), i64::from(card.top), i64::from(card.right), i64::from(card.bottom));
    let (xmin, ymin) = (i64::from(work.left), i64::from(work.top));
    let xmax = (i64::from(work.right) - w).max(xmin);
    let ymax = (i64::from(work.bottom) - h).max(ymin);
    let gap = (12 * i64::from(dpi) + 48) / 96;
    let (x0, y0) = preferred.map_or((r + gap, t), |p| (i64::from(p.x), i64::from(p.y)));
    let (x0, y0) = (x0.clamp(xmin, xmax), y0.clamp(ymin, ymax));
    // Each axis' overlap is flat or linear between rectangle edges; include
    // the work-area extremes so cramped displays choose the least overlap.
    let mut best = (i64::MAX, i64::MAX, i64::MAX);
    let mut point = POINT::default();
    for x in [x0, r + gap, l - w - gap, xmin, xmax] {
        let x = x.clamp(xmin, xmax);
        for y in [y0, b + gap, t - h - gap, ymin, ymax] {
            let y = y.clamp(ymin, ymax);
            let overlap = |pad: i64| {
                ((x + w).min(r + pad) - x.max(l - pad)).max(0)
                    * ((y + h).min(b + pad) - y.max(t - pad)).max(0)
            };
            let score = (overlap(0), overlap(gap), (x - x0).abs() + (y - y0).abs());
            if score < best {
                best = score;
                point = POINT { x: x as i32, y: y as i32 };
            }
        }
    }
    point
}

pub(crate) unsafe fn position(hwnd:HWND,c:&config::Config,move_floating:bool)->Result<()> {
    if c.dock_mode.is_free() && !move_floating {return Ok(());}
    let dpi=GetDpiForWindow(hwnd);
    if dpi==0 {return Err(Error::from_win32());}
    let px = |v: i32| (f64::from(v) * f64::from(dpi) / 96.0).round() as i32;
    let size = || render::physical_size(c, render::effective_scale(c, dpi));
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
            (tb.left.saturating_add(px(c.island_offset_x)), pill_bottom - size().cy)
        }
        DockMode::IslandTop=>(
            mi.rcMonitor.left + ((mi.rcMonitor.right - mi.rcMonitor.left) - size().cx) / 2,
            mi.rcMonitor.top,
        ),
        DockMode::Floating=>(px(c.x),px(c.y)),
        mode @ (DockMode::MiniLeft | DockMode::MiniRight) => {
            let size = size();
            (if mode == DockMode::MiniLeft { work.left } else { work.right.saturating_sub(size.cx) },
                px(c.y).clamp(work.top, work.bottom.saturating_sub(size.cy).max(work.top)))
        }
    };
    SetWindowPos(hwnd,None,x,y,0,0,SWP_NOZORDER|SWP_NOSIZE|SWP_NOACTIVATE)?;
    REFRESH_HZ.set(refresh_hz(hwnd));
    Ok(())
}

pub(crate) unsafe fn save_position(hwnd: HWND,snap:bool) -> Result<()> {
    let mut bounds = RECT::default();
    GetWindowRect(hwnd, &mut bounds)?;
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let logical = |p: i32| (p as f64 * 96.0 / dpi as f64).round() as i32;
    let mut c=CONFIG.with(|slot|slot.borrow().clone());
    if snap {
        let work=monitor_bounds(hwnd)?.rcWork;
        let threshold = (c.edge_snap_distance as f32 * dpi as f32 / 96.0).round() as i32;
        c.dock_mode = if c.edge_snap_enabled { snap_mode(bounds, work, threshold) } else { DockMode::Floating };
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

// Reconfiguring a card is not a mouse-up. In particular, ReleaseCapture can
// synchronously send WM_CAPTURECHANGED, which normally *saves* an active resize.
pub(crate) unsafe fn discard_pointer(hwnd: HWND) {
    DRAGGING.set(false);
    RESIZING.set(None);
    clear_pointer(hwnd);
}

pub(crate) unsafe fn clear_pointer(hwnd: HWND) {
    MINI_PRESS.set(None);
    HOVER.set(None);
    PRESS.set(None);
    if GetCapture() == hwnd { let _ = ReleaseCapture(); }
}

fn contains(c:&config::Config,s:f32,x:i32,y:i32)->bool {
    render::contains(c, MORPH.get(), s, x, y)
}
pub(crate) unsafe fn on_card(hwnd:HWND,l:LPARAM)->bool {
    let dpi = GetDpiForWindow(hwnd);
    let (x, y) = mouse_xy(l);
    CONFIG.with(|slot| {
        let c = slot.borrow();
        contains(&c, render::effective_scale(&c, dpi), x, y)
    })
}

unsafe fn control_at(hwnd: HWND, lparam: LPARAM) -> Option<ControlHit> {
    let (x, y) = mouse_xy(lparam);
    let dpi = GetDpiForWindow(hwnd);
    CONFIG.with(|slot| {
        let c = slot.borrow();
        if !contains(&c, render::effective_scale(&c, dpi), x, y) { return None; }
        render::hit_test(&c, dpi, MORPH.get(), x, y)
    })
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

pub(crate) fn resize_frame_due() -> bool {
    if let Some(mut drag) = RESIZING.get() {
        let now = Instant::now();
        if now.duration_since(drag.last_frame) < Duration::from_millis(16) { return false; }
        drag.last_frame = now;
        RESIZING.set(Some(drag));
    }
    true
}

pub(crate) unsafe fn rebase_resize(hwnd: HWND) {
    if let Some(active) = RESIZING.get() {
        if let Some(drag) = resize_origin(hwnd, active.edge) { RESIZING.set(Some(drag)); }
    }
}

pub(crate) unsafe fn finish_resize(hwnd: HWND) {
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
    if DRAGGING.replace(false) && IsWindow(hwnd).as_bool() {
        warn("save position", save_position(hwnd, true));
        warn("snap redraw", redraw(hwnd));
    }
}

pub(crate) unsafe fn pointer_message(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    match message {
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
                    return Some(LRESULT(1));
                }
            }
            Some(DefWindowProcW(hwnd, message, wparam, lparam))
        }
        WM_MOUSEMOVE => {
            if let Some(drag) = RESIZING.get() {
                let result = update_resize(hwnd, drag).and_then(|changed| {
                    if drag.edge == ResizeEdge::Corner { redraw_frame(hwnd) }
                    else if changed { redraw(hwnd) }
                    else { Ok(()) }
                });
                warn("resize", result);
                return Some(LRESULT(0));
            }
            if let Some(origin) = MINI_PRESS.get() {
                let mut point = POINT::default();
                if GetCursorPos(&mut point).is_ok() &&
                    ((point.x-origin.x).abs() >= GetSystemMetrics(SM_CXDRAG).max(1) ||
                     (point.y-origin.y).abs() >= GetSystemMetrics(SM_CYDRAG).max(1)) {
                    drag_card(hwnd);
                    return Some(LRESULT(0));
                }
            }
            track_mouse_leave(hwnd);
            let button = button_at(hwnd, lparam);
            if HOVER.replace(button) != button || CONFIG.with(|c| !c.borrow().dock_mode.is_free()) { warn("hover", redraw(hwnd)); }
            Some(LRESULT(0))
        }
        WM_MOUSELEAVE_MSG => {
            if HOVER.take().is_some() || CONFIG.with(|c| !c.borrow().dock_mode.is_free()) { warn("mouse leave", redraw(hwnd)); }
            Some(LRESULT(0))
        }
        WM_LBUTTONDOWN => {
            if !on_card(hwnd,lparam) {return Some(LRESULT(0));}
            let mode=CONFIG.with(|slot|slot.borrow().dock_mode);
            let (x, y) = mouse_xy(lparam);
            let edge = resize_grip(hwnd, x, y);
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
                return Some(LRESULT(0));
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
                warn("expand",redraw(hwnd));return Some(LRESULT(0));
            }
            let hit = control_at(hwnd, lparam);
            if matches!(hit, Some(ControlHit::Favorite)) {
                return Some(LRESULT(0));
            }
            if let (Some(ControlHit::Playback(button)), Some(media)) = (hit, smtc::shared_snapshot().1) {
                if button == ControlButton::Order && media.order.next().is_none() {
                    return Some(LRESULT(0));
                }
                SetCapture(hwnd);
                HOVER.set(Some(button));
                PRESS.set(Some(button));
                warn("button down", redraw(hwnd));
            } else if matches!(mode, DockMode::Floating | DockMode::MiniLeft | DockMode::MiniRight) {
                drag_card(hwnd);
            }
            Some(LRESULT(0))
        }
        WM_LBUTTONUP => {
            if let Some(drag) = RESIZING.get() {
                warn("final resize", update_resize(hwnd, drag).map(|_| ()));
                finish_resize(hwnd);
                return Some(LRESULT(0));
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
            Some(LRESULT(0))
        }
        WM_CAPTURECHANGED => {
            finish_resize(hwnd);
            MINI_PRESS.set(None);
            if PRESS.take().is_some() { HOVER.set(None); warn("capture changed", redraw(hwnd)); }
            Some(LRESULT(0))
        }
        _ => None,
    }
}

#[cfg(test)]
mod peek_tests {
    use super::*;

    #[test]
    fn settings_obeys_signed_work_bounds_and_scales_only_the_gap() {
        let work = RECT { left: -2560, top: -320, right: 0, bottom: 1080 };
        let card = RECT { left: -2100, top: -200, right: -1620, bottom: -64 };
        let size = SIZE { cx: 1080, cy: 720 };
        let p = settings_origin(card, work, size, 144, None);
        assert_eq!((p.x, p.y), (-1602, -200));
        let saved = POINT { x: -2400, y: 50 };
        let p = settings_origin(card, work, size, 144, Some(saved));
        assert_eq!((p.x, p.y), (saved.x, saved.y));
        let p = settings_origin(card, work, size, 144, Some(POINT { x: -2150, y: -230 }));
        assert!(p.x >= card.right || p.y >= card.bottom || p.x + size.cx <= card.left || p.y + size.cy <= card.top);
    }

    #[test]
    fn cramped_settings_placement_minimizes_overlap_and_keeps_title_reachable() {
        let work = RECT { left: -1000, top: 0, right: 0, bottom: 650 };
        let card = RECT { left: -600, top: 200, right: -200, bottom: 500 };
        let p = settings_origin(card, work, SIZE { cx: 800, cy: 560 }, 96, None);
        assert_eq!(p.x, -1000); // Covers 400 x 300 on the right, but only 200 x 300 here.
        let p = settings_origin(card, work, SIZE { cx: 1200, cy: 700 }, 96, None);
        assert_eq!((p.x, p.y), (work.left, work.top));
    }

    #[test]
    fn dock_resize_hits_only_the_folded_inward_mini_edge_or_either_island_edge() {
        for dpi in [96, 144] {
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
                assert_eq!(hit(0.0, r.left + (5 * dpi / 96) as i32), left);
                assert_eq!(hit(0.0, r.right - 1 - (5 * dpi / 96) as i32), right);
                assert!(!hit(0.0, (r.left + r.right) / 2));
                assert!(!hit(0.1, r.left + (5 * dpi / 96) as i32));
            }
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

    #[test]
    fn snap_prefers_the_closer_edge_and_resolves_equal_distances_to_the_left() {
        let work = RECT { left: -1920, right: 0, ..Default::default() };
        for (left, right, mode) in [
            (-1915, -5, DockMode::MiniLeft), (-1912, -3, DockMode::MiniRight),
            (-1918, -7, DockMode::MiniLeft), (-1700, -20, DockMode::Floating),
        ] {
            assert_eq!(snap_mode(RECT { left, right, ..Default::default() }, work, 10), mode);
        }
    }
}
