//! Pointer input, dock state, and window placement in physical screen coordinates.
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};
use windows::core::{w, Error, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, ScreenToClient, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{self, DockMode, MAX_ISLAND_WIDTH, MAX_MINI_SCALE, MAX_CARD_SCALE,
    MIN_ISLAND_WIDTH, MIN_MINI_SCALE, MIN_CARD_SCALE};
use crate::frame::{modal, redraw, redraw_frame, refresh_hz, REFRESH_HZ};
use crate::render::{self, ControlButton, ControlHit};
use crate::toolbox::CONTROLLER;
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

#[derive(Clone, Copy)]
enum DragTarget {
    Window,
    // Relative grab point survives both a partially expanded dock and a DPI change.
    Dock { grip: (f32, f32) },
    IslandGrip { window: RECT, offset: i32 },
}

#[derive(Clone, Copy)]
struct CardPress {
    origin: POINT,
    target: DragTarget,
    expanded: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct SeekDrag {
    track_id: u64,
    progress: f32,
}

thread_local! {
    static SEEK: Cell<Option<SeekDrag>> = const { Cell::new(None) };
    static RESIZING: Cell<Option<ResizeDrag>> = const { Cell::new(None) };
    static DOCK: RefCell<DockInteraction> = RefCell::new(DockInteraction::default());
    static CARD_PRESS: Cell<Option<CardPress>> = const { Cell::new(None) };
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
    // Moving from a dock into its popup must not collapse it underneath the
    // pointer. A visibility message resumes normal hover on dismissal.
    if config.toolbox_enabled() {
        if let Some(expanded) = CONTROLLER.with(|t| t.dock_target()) {
            HOVER.set(None);
            return (expanded, None);
        }
    }
    if let Some(press) = CARD_PRESS.get() {
        if is_dragging() || matches!(press.target, DragTarget::IslandGrip { .. })
            || (!press.expanded && config.dock_mode == DockMode::Strip) {
            return (false, None);
        }
        // A held Level 2 card cannot fold while a click is pending.
        if press.expanded { return (true, None); }
    } else if is_dragging() {
        // The native caption loop owns an expanded card.
        return (true, None);
    }
    if SEEK.get().is_some() {
        if seek_preview(media).is_some() { return (true, None); }
        clear_pointer(hwnd);
    }
    let mut screen = POINT::default();
    let have_cursor = !config.dock_mode.is_free() && !config.click_through && GetCursorPos(&mut screen).is_ok();
    let mut cursor = screen;
    let resizing = RESIZING.get().is_some_and(|drag| drag.edge != ResizeEdge::Corner);
    let inside=!resizing && !config.dock_mode.is_free() && !config.click_through &&
        have_cursor && ScreenToClient(hwnd,&mut cursor).as_bool() &&
        {
            let scale = render::effective_scale(config, dpi);
            (contains(config, scale, cursor.x, cursor.y)
                && !(MORPH.get() == 0.0 && matches!(render::hit_test(config, dpi, 0.0, cursor.x, cursor.y),
                    Some(ControlHit::IslandGrip)))
                && dock_resize_edge(config, dpi, MORPH.get(), cursor.x, cursor.y).is_none()) || (config.dock_mode.can_drag_folded()
                && DOCK.with(|slot| slot.borrow().inside)
                && dock_frame_origin(hwnd, config, dpi, 0.0).is_ok_and(|base|
                    render::contains(config, 0.0, scale, screen.x - base.x, screen.y - base.y)))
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
    monitor_info(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST))
}

unsafe fn monitor_info(monitor: HMONITOR) -> Result<MONITORINFO> {
    let mut mi=MONITORINFO{cbSize:std::mem::size_of::<MONITORINFO>() as u32,..Default::default()};
    if !GetMonitorInfoW(monitor,&mut mi).as_bool() {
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

// Clamp only the painted rectangle. Negative canvas origins are valid, including
// above a top-docked Mini on the primary monitor.
fn fit_visible(origin: POINT, r: RECT, work: RECT) -> POINT {
    let fit = |value: i32, lo: i32, hi: i32| value.clamp(lo, hi.max(lo));
    POINT {
        x: fit(origin.x, work.left - r.left, work.right - r.right),
        y: fit(origin.y, work.top - r.top, work.bottom - r.bottom),
    }
}

fn dock_origin(c: &config::Config, s: f32, work: RECT, saved: POINT, morph: f32) -> POINT {
    let folded = render::card_rect(c, 0.0, s);
    let x = match c.dock_mode {
        DockMode::MiniLeft => work.left - folded.left,
        DockMode::MiniRight => work.right - folded.right,
        _ => saved.x,
    };
    let anchor = fit_visible(POINT { x, y: saved.y }, folded, work);
    if morph == 0.0 { return anchor; }
    // Recompute from the folded anchor. Edge pushes during expansion are never saved.
    fit_visible(anchor, render::card_rect(c, morph, s), work)
}

fn physical(logical: i32, dpi: u32) -> i32 {
    (f64::from(logical) * f64::from(dpi) / 96.0).round() as i32
}

fn saved_origin(c: &config::Config, dpi: u32) -> POINT {
    POINT { x: physical(c.x, dpi), y: physical(c.y, dpi) }
}

// Round outward at the endpoints; on restore fit_visible puts back the last
// physical pixel even at fractional DPI and on monitors with negative origins.
fn saved_axis(p: i32, lo: i32, hi: i32, dpi: u32) -> i32 {
    let dip = f64::from(p) * 96.0 / f64::from(dpi);
    (if p <= lo { dip.floor() } else if p >= hi { dip.ceil() } else { dip.round() }) as i32
}

fn save_strip_anchor(c: &mut config::Config, origin: POINT, work: RECT, monitor: RECT, dpi: u32) {
    let s = render::effective_scale(c, dpi);
    let r = render::card_rect(c, 0.0, s);
    let tolerance = if c.edge_snap_enabled { physical(c.edge_snap_distance, dpi) } else { 0 };
    let snap = |p: i32, lo: i32, hi: i32| {
        let hi = hi.max(lo);
        let p = p.clamp(lo, hi);
        let nearest = if p - lo <= hi - p { lo } else { hi };
        let aligned = if (p - nearest).abs() <= tolerance { nearest } else { p };
        saved_axis(aligned, lo, hi, dpi)
    };
    c.x = snap(origin.x, work.left - r.left, work.right - r.right);
    c.y = snap(origin.y, work.top - r.top, work.bottom - r.bottom);

    // The taskbar owns the island's vertical baseline. Carry the horizontal
    // center across modes, reserving enough space for its expanded canvas.
    let anchor = fit_visible(saved_origin(c, dpi), r, work);
    let pill = (c.island_width as f32 * render::island_effective_scale(c, dpi)).round() as i32;
    let room = (monitor.right - monitor.left - render::physical_size(c, s).cx.max(pill)).max(0);
    let offset = anchor.x + (r.left + r.right - pill) / 2 - monitor.left;
    let dip = 96.0 / f64::from(dpi);
    c.island_offset_x = (f64::from(offset) * dip).round().clamp(0.0, (f64::from(room) * dip).floor()) as i32;
}

pub(crate) unsafe fn dock_frame_origin(hwnd: HWND, c: &config::Config, dpi: u32, morph: f32) -> Result<POINT> {
    let work = monitor_bounds(hwnd)?.rcWork;
    Ok(dock_origin(c, render::effective_scale(c, dpi), work, saved_origin(c, dpi), morph))
}

// A strip can have a negative canvas origin at a corner. When converting to
// free-floating mode, keep the visible expanded card, not that clear margin.
pub(crate) unsafe fn float_from_strip(hwnd: HWND, c: &mut config::Config) -> Result<()> {
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let p = dock_frame_origin(hwnd, c, dpi, 1.0)?;
    c.x = (f64::from(p.x) * 96.0 / f64::from(dpi)).round() as i32;
    c.y = (f64::from(p.y) * 96.0 / f64::from(dpi)).round() as i32;
    Ok(())
}

// Keep both endpoints on screen: the canvas is as wide as the larger of
// the pill and the expanded card. Offsets are in display DIP, not card DIP.
fn island_axis(mode: DockMode, monitor: &MONITORINFO, width: i32) -> (i32, i32, i32) {
    let screen = monitor.rcMonitor;
    let work = monitor.rcWork;
    let base = if mode == DockMode::IslandTop {
        screen.left + (screen.right - screen.left - width) / 2
    } else {
        screen.left
    };
    (base, work.left, (work.right - width).max(work.left))
}

pub(crate) unsafe fn position(hwnd:HWND,c:&config::Config,move_floating:bool)->Result<()> {
    if c.dock_mode.is_free() && !move_floating {return Ok(());}
    let dpi=GetDpiForWindow(hwnd);
    if dpi==0 {return Err(Error::from_win32());}
    let px = |v| physical(v, dpi);
    let size = || render::physical_size(c, render::effective_scale(c, dpi));
    let mi=monitor_bounds(hwnd)?;
    let work=mi.rcWork;
    let (x,y)=match c.dock_mode {
        DockMode::Island | DockMode::IslandTop => {
            let mut monitor = mi;
            let y = if c.dock_mode == DockMode::IslandTop {
                monitor.rcMonitor.top
            } else {
                let mut tb = RECT::default();
                let tray = FindWindowW(w!("Shell_TrayWnd"), None).and_then(|tray| {
                    GetWindowRect(tray, &mut tb)?;
                    monitor_bounds(tray)
                });
                match tray {
                    Ok(info) => monitor = info,
                    Err(err) => {
                        log(format_args!("WARN taskbar bounds: {err}"));
                        tb = mi.rcMonitor;
                        tb.top = if work.bottom < tb.bottom { work.bottom } else { tb.bottom - px(48) };
                    }
                }
                let tb_h = (tb.bottom - tb.top).max(1);
                render::TASKBAR_HEIGHT.set(tb_h);
                let pill_h = (render::PILL_HEIGHT * render::island_effective_scale(c, dpi)).round() as i32;
                let slack = tb_h - pill_h;
                // The legacy default of six logical pixels is the centered position.
                let offset = px(c.island_offset_y.saturating_sub(6));
                let margin = (slack / 2).saturating_sub(offset).clamp(0, slack);
                tb.top + margin + pill_h - size().cy
            };
            let (base, lo, hi) = island_axis(c.dock_mode, &monitor, size().cx);
            (base.saturating_add(px(c.island_offset_x)).clamp(lo, hi), y)
        }
        DockMode::Floating=>(px(c.x),px(c.y)),
        DockMode::MiniLeft | DockMode::MiniRight | DockMode::Strip => {
            let p = dock_origin(c, render::effective_scale(c, dpi), work, saved_origin(c, dpi), MORPH.get());
            (p.x, p.y)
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
    let old_mode = c.dock_mode;
    let s = render::effective_scale(&c, dpi);
    let mut visible = bounds;
    let monitor = if snap && old_mode.can_drag_folded() {
        let local = render::card_rect(&c, 0.0, s);
        visible = RECT { left: bounds.left + local.left, right: bounds.left + local.right,
            top: bounds.top + local.top, bottom: bounds.top + local.bottom };
        let mut cursor = POINT::default();
        GetCursorPos(&mut cursor)?;
        monitor_info(MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST))?
    } else {
        monitor_bounds(hwnd)?
    };
    let work = monitor.rcWork;
    if snap && old_mode != DockMode::Strip {
        c.dock_mode = if c.edge_snap_enabled {
            snap_mode(visible, work, physical(c.edge_snap_distance, dpi))
        } else { DockMode::Floating };
    }
    if c.dock_mode != old_mode {
        reset_dock();
        let expanded = c.dock_mode.is_free() || old_mode.is_free();
        RENDERER.with(|slot| {
            if let Ok(mut state) = slot.try_borrow_mut() {
                if let Some(renderer) = state.as_mut() { renderer.reset_morph(expanded); }
            }
        });
        MORPH.set(if expanded { 1.0 } else { 0.0 });
    }
    if c.dock_mode == DockMode::Strip && snap {
        let origin = POINT { x: bounds.left, y: bounds.top };
        save_strip_anchor(&mut c, origin, work, monitor.rcMonitor, dpi);
        let p = dock_origin(&c, s, work, saved_origin(&c, dpi), 0.0);
        SetWindowPos(hwnd, None, p.x, p.y, 0, 0, SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE)?;
    } else if c.dock_mode.is_mini() {
        let folded = render::card_rect(&c, 0.0, s);
        let y = if !snap { physical(c.y, dpi) }
            else if visible.top <= work.top { work.top - folded.top }
            else if visible.bottom >= work.bottom { work.bottom - folded.bottom }
            else if old_mode.is_mini() { visible.top - folded.top }
            else { bounds.top };
        let anchor = dock_origin(&c, s, work, POINT { x: 0, y }, 0.0);
        c.y = saved_axis(anchor.y, work.top - folded.top, work.bottom - folded.bottom, dpi);
        let p = dock_origin(&c, s, work, saved_origin(&c, dpi), MORPH.get());
        SetWindowPos(hwnd, None, p.x, p.y, 0, 0, SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE)?;
    } else if c.dock_mode.is_free() {
        let mut p = POINT { x: bounds.left, y: bounds.top };
        if old_mode.is_mini() {
            let r = render::card_rect(&c, 1.0, s);
            p.x = if old_mode == DockMode::MiniRight { visible.right - r.right } else { visible.left };
            p = fit_visible(p, r, work);
            SetWindowPos(hwnd, None, p.x, p.y, 0, 0, SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE)?;
        }
        c.x = logical(p.x);
        c.y = logical(p.y);
    }
    let (mode, x, y, offset) = (c.dock_mode, c.x, c.y, c.island_offset_x);
    CONFIG.with(|slot| *slot.borrow_mut() = c);
    match mode {
        DockMode::Strip if snap => config::update_keys(&[
            ("dock_mode", mode.as_str()), ("x", &x.to_string()), ("y", &y.to_string()),
            ("island_offset_x", &offset.to_string()),
        ]),
        DockMode::Island | DockMode::IslandTop | DockMode::Strip => config::update_keys(&[("dock_mode", mode.as_str())]),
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
    RESIZING.set(None);
    clear_pointer(hwnd);
    DRAGGING.set(false);
}

pub(crate) unsafe fn clear_pointer(hwnd: HWND) {
    SEEK.set(None);
    if let Some(press) = CARD_PRESS.take() {
        if DRAGGING.replace(false) {
            let c = CONFIG.with(|slot| {
                let mut c = slot.borrow_mut();
                if let DragTarget::IslandGrip { offset, .. } = press.target {
                    c.island_offset_x = offset;
                }
                c.clone()
            });
            warn("restore cancelled drag", position(hwnd, &c, false));
        }
    }
    HOVER.set(None);
    PRESS.set(None);
    if GetCapture() == hwnd { let _ = ReleaseCapture(); }
}

fn contains(c:&config::Config,s:f32,x:i32,y:i32)->bool {
    render::contains(c, MORPH.get(), s, x, y)
}

pub(crate) unsafe fn card_screen_rect(main: HWND) -> Result<RECT> {
    let mut bounds = RECT::default();
    GetWindowRect(main, &mut bounds)?;
    let dpi = GetDpiForWindow(main);
    if dpi == 0 { return Err(Error::from_win32()); }
    let morph = MORPH.get();
    let target = morph.round(); // Same endpoint as Controller::dock_target for tray opens.
    let mut origin = POINT { x: bounds.left, y: bounds.top };
    let local = CONFIG.with(|slot| -> Result<RECT> {
        let c = slot.borrow();
        let scale = render::effective_scale(&c, dpi);
        let mut card = render::card_rect(&c, target, scale);
        if morph != target {
            if c.dock_mode.can_drag_folded() {
                origin = dock_frame_origin(main, &c, dpi, target)?;
            }
            // A tray command may arrive mid-morph. Keep the current frame clear too.
            let now = render::card_rect(&c, morph, scale);
            card.top = card.top.min(bounds.top - origin.y + now.top);
            card.bottom = card.bottom.max(bounds.top - origin.y + now.bottom);
        }
        Ok(card)
    })?;
    Ok(RECT {
        left: origin.x.saturating_add(local.left),
        right: origin.x.saturating_add(local.right),
        top: origin.y.saturating_add(local.top),
        bottom: origin.y.saturating_add(local.bottom),
    })
}

pub(crate) unsafe fn on_card(hwnd:HWND,l:LPARAM)->bool {
    let dpi = GetDpiForWindow(hwnd);
    let (x, y) = mouse_xy(l);
    CONFIG.with(|slot| {
        let c = slot.borrow();
        contains(&c, render::effective_scale(&c, dpi), x, y)
    })
}

unsafe fn control_at(hwnd: HWND, x: i32, y: i32) -> Option<ControlHit> {
    let dpi = GetDpiForWindow(hwnd);
    CONFIG.with(|slot| {
        let c = slot.borrow();
        if !contains(&c, render::effective_scale(&c, dpi), x, y) { return None; }
        render::hit_test(&c, dpi, MORPH.get(), x, y)
    })
}

unsafe fn button_at(hwnd: HWND, lparam: LPARAM) -> Option<ControlButton> {
    let (x, y) = mouse_xy(lparam);
    match control_at(hwnd, x, y) {
        Some(ControlHit::Playback(button)) if smtc::shared_snapshot().1.is_some() => Some(button),
        _ => None,
    }
}

fn seek_track(timeline: Option<smtc::TimelineSnapshot>) -> Option<u64> {
    timeline.filter(|t| t.end_ms > t.start_ms.max(0)).map(|t| t.track_id)
}

pub(crate) fn seek_preview(media: Option<&smtc::MediaSnapshot>) -> Option<f32> {
    let drag = SEEK.get()?;
    (seek_track(media?.timeline)? == drag.track_id).then_some(drag.progress)
}

fn seek_target(r: RECT, (x, y): (i32, i32), track_id: u64, held: Option<SeekDrag>) -> Option<SeekDrag> {
    if let Some(drag) = held {
        if drag.track_id != track_id { return None; }
    } else if x < r.left || x >= r.right || y < r.top || y >= r.bottom {
        return None;
    }
    let progress = (x - r.left) as f32 / (r.right - r.left - 1) as f32;
    Some(SeekDrag { track_id, progress: progress.clamp(0.0, 1.0) })
}

unsafe fn progress_area(hwnd: HWND) -> Option<RECT> {
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return None; }
    CONFIG.with(|slot| render::progress_rect(&slot.borrow(), dpi, MORPH.get()))
}

unsafe fn on_progress(hwnd: HWND, x: i32, y: i32) -> bool {
    progress_area(hwnd).is_some_and(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
}

unsafe fn seek_at(hwnd: HWND, lparam: LPARAM, held: Option<SeekDrag>) -> Option<SeekDrag> {
    let r = progress_area(hwnd)?;
    let track = seek_track(smtc::shared_snapshot().1?.timeline)?;
    seek_target(r, mouse_xy(lparam), track, held)
}

fn dock_resize_edge(c: &config::Config, dpi: u32, morph: f32, x: i32, y: i32) -> Option<ResizeEdge> {
    if morph != 0.0 || c.click_through || matches!(c.dock_mode, DockMode::Floating | DockMode::Strip) { return None; }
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
            DockMode::Strip => return None,
            DockMode::Floating => {
                let size = render::physical_size(&c, scale);
                ResizeTarget::Main { scale: c.card_scale, width: size.cx as f32 / c.card_scale, height: size.cy as f32 / c.card_scale }
            }
            DockMode::Island | DockMode::IslandTop => ResizeTarget::Island {
                width: c.island_width, offset: c.island_offset_x, scale: render::island_effective_scale(&c, dpi), dpi_scale,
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
                let next = hundredths((scale + delta).clamp(MIN_CARD_SCALE, MAX_CARD_SCALE));
                std::mem::replace(&mut c.card_scale, next) != next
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
            ResizeTarget::Main { .. } => config::update_keys(&[("card_scale", &format!("{:.2}", c.card_scale))]),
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

fn expand_on_click() {
    DOCK.with(|slot| {
        let mut dock = slot.borrow_mut();
        dock.hover_expanded = true;
        dock.transition = None;
    });
}

unsafe fn press_card(hwnd: HWND, x: i32, y: i32, island_grip: bool) -> Result<()> {
    let mut window = RECT::default();
    GetWindowRect(hwnd, &mut window)?;
    let origin = POINT { x: window.left + x, y: window.top + y };
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let morph = MORPH.get();
    let target = CONFIG.with(|slot| {
        let c = slot.borrow();
        if island_grip {
            DragTarget::IslandGrip { window, offset: c.island_offset_x }
        } else if c.dock_mode.can_drag_folded() {
            let r = render::card_rect(&c, morph, render::effective_scale(&c, dpi));
            let grip = ((x - r.left) as f32 / (r.right - r.left) as f32,
                (y - r.top) as f32 / (r.bottom - r.top) as f32);
            DragTarget::Dock { grip }
        } else {
            DragTarget::Window
        }
    });
    SetCapture(hwnd);
    if GetCapture() != hwnd { return Err(Error::from_win32()); }
    CARD_PRESS.set(Some(CardPress { origin, target, expanded: morph == 1.0 }));
    Ok(())
}

fn drag_dock_origin(r: RECT, work: RECT, cursor: POINT, grip: (f32, f32)) -> POINT {
    fit_visible(POINT {
        x: cursor.x - r.left - (grip.0 * (r.right - r.left) as f32).round() as i32,
        y: cursor.y - r.top - (grip.1 * (r.bottom - r.top) as f32).round() as i32,
    }, r, work)
}

unsafe fn move_island(hwnd: HWND, window: RECT, dx: i32) -> Result<()> {
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let mode = CONFIG.with(|slot| slot.borrow().dock_mode);
    let (base, lo, hi) = island_axis(mode, &monitor_bounds(hwnd)?, window.right - window.left);
    let x = window.left.saturating_add(dx).clamp(lo, hi);
    let offset = saved_axis(x - base, lo - base, hi - base, dpi);
    let changed = CONFIG.with(|slot| {
        std::mem::replace(&mut slot.borrow_mut().island_offset_x, offset) != offset
    });
    if changed {
        // No repaint, refresh-rate query or file I/O on the pointer's hot path.
        let x = base.saturating_add(physical(offset, dpi)).clamp(lo, hi);
        SetWindowPos(hwnd, None, x, window.top, 0, 0, SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE)?;
    }
    Ok(())
}

unsafe fn move_press(hwnd: HWND, press: CardPress, releasing: bool) -> Result<()> {
    let mut cursor = POINT::default();
    GetCursorPos(&mut cursor)?;
    let first = !is_dragging();
    if first {
        if cursor.x.abs_diff(press.origin.x) <= GetSystemMetrics(SM_CXDRAG).max(1) as u32
            && cursor.y.abs_diff(press.origin.y) <= GetSystemMetrics(SM_CYDRAG).max(1) as u32 {
            return Ok(());
        }
        CONTROLLER.with(|t| t.hide());
        if CARD_PRESS.get().is_none() { return Ok(()); }
        DRAGGING.set(true);
    }
    let grip = match press.target {
        DragTarget::Window => {
            // Never enter the native modal move loop after button-up.
            if !releasing { drag_card(hwnd); }
            return Ok(());
        }
        DragTarget::IslandGrip { window, .. } => {
            return move_island(hwnd, window, cursor.x.saturating_sub(press.origin.x));
        }
        DragTarget::Dock { grip } => grip,
    };
    if first {
        RENDERER.with(|slot| {
            if let Ok(mut state) = slot.try_borrow_mut() {
                if let Some(renderer) = state.as_mut() { renderer.reset_morph(false); }
            }
        });
        if CONFIG.with(|slot| slot.borrow().dock_mode == DockMode::Strip) {
            clear_dock_hover();
        }
        if MORPH.replace(0.0) != 0.0 { sync_audio(); }
    }
    let work = monitor_info(MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST))?.rcWork;
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let r = CONFIG.with(|slot| {
        let c = slot.borrow();
        render::card_rect(&c, 0.0, render::effective_scale(&c, dpi))
    });
    let p = drag_dock_origin(r, work, cursor, grip);
    SetWindowPos(hwnd, None, p.x, p.y, 0, 0, SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE)?;
    if first { redraw(hwnd)?; }
    Ok(())
}

unsafe fn drag_card(hwnd: HWND) {
    CARD_PRESS.set(None);
    if GetCapture() == hwnd { let _ = ReleaseCapture(); }
    modal(hwnd, || SendMessageW(hwnd, WM_NCLBUTTONDOWN, WPARAM(HTCAPTION as usize), LPARAM(0)));
    REFRESH_HZ.set(refresh_hz(hwnd));
    if DRAGGING.replace(false) && IsWindow(hwnd).as_bool() {
        warn("save position", save_position(hwnd, true));
        warn("snap redraw", redraw(hwnd));
    }
}

unsafe fn release_card(hwnd: HWND, press: CardPress, lparam: LPARAM) -> Result<()> {
    if GetCapture() != hwnd {
        clear_pointer(hwnd);
        return Ok(());
    }
    // A coalesced mouse move can leave the last motion visible only at button-up.
    move_press(hwnd, press, true)?;
    if CARD_PRESS.take().is_none() { return Ok(()); }
    let moved = DRAGGING.replace(false);
    ReleaseCapture()?;
    if moved {
        match press.target {
            DragTarget::IslandGrip { .. } => {
                let offset = CONFIG.with(|slot| slot.borrow().island_offset_x);
                config::update_keys(&[("island_offset_x", &offset.to_string())]);
                settings::sync_external();
            }
            DragTarget::Dock { .. } => {
                REFRESH_HZ.set(refresh_hz(hwnd));
                save_position(hwnd, true)?;
            }
            DragTarget::Window => {}
        }
    } else if press.expanded && MORPH.get() == 1.0 && CONFIG.with(|slot| slot.borrow().toolbox_enabled()) {
        let (x, y) = mouse_xy(lparam);
        if on_card(hwnd, lparam) && control_at(hwnd, x, y).is_none()
            && !on_progress(hwnd, x, y) && resize_grip(hwnd, x, y).is_none() {
            let card = card_screen_rect(hwnd)?;
            CONTROLLER.with(|t| t.toggle(hwnd, card))?;
        }
    } else if !press.expanded && CONFIG.with(|slot| slot.borrow().dock_mode == DockMode::Strip) {
        expand_on_click();
    }
    Ok(())
}

pub(crate) unsafe fn pointer_message(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if let Some(press) = CARD_PRESS.get() {
        let lost = matches!(message, WM_CAPTURECHANGED | WM_CANCELMODE | WM_KILLFOCUS
            | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN)
            || (message == WM_ACTIVATEAPP && wparam.0 == 0);
        let stale_grip = matches!(press.target, DragTarget::IslandGrip { .. })
            && matches!(message, WM_DPICHANGED | WM_DISPLAYCHANGE | WM_SETTINGCHANGE);
        let escape = message == WM_KEYDOWN && wparam.0 == crate::VK_ESCAPE_KEY;
        if lost || stale_grip || escape {
            clear_pointer(hwnd);
            warn("cancel card press", redraw(hwnd));
            if escape { return Some(LRESULT(0)); }
        }
    }
    if let Some(drag) = SEEK.get() {
        if matches!(message, WM_MOUSEMOVE | WM_LBUTTONUP) {
            let next = seek_at(hwnd, lparam, Some(drag));
            if let (WM_MOUSEMOVE, Some(target)) = (message, next) {
                if target != drag {
                    SEEK.set(Some(target));
                    warn("preview seek", redraw(hwnd));
                }
            } else {
                // Clear before ReleaseCapture can synchronously re-enter the window.
                clear_pointer(hwnd);
                if let (WM_LBUTTONUP, Some(target)) = (message, next) {
                    WORKER.with(|slot| {
                        if let Some(worker) = slot.borrow().as_ref() {
                            worker.command(smtc::MediaCommand::Seek {
                                track_id: drag.track_id, progress: target.progress,
                            });
                        }
                    });
                }
                warn("finish seek", redraw(hwnd));
            }
            return Some(LRESULT(0));
        }
        if matches!(message, WM_CAPTURECHANGED | WM_CANCELMODE)
            || (message == WM_KEYDOWN && wparam.0 == crate::VK_ESCAPE_KEY)
        {
            clear_pointer(hwnd);
            warn("cancel seek", redraw(hwnd));
            return Some(LRESULT(0));
        }
    }
    match message {
        // Keep the owned popup active until we know whether this is a
        // toggle. Otherwise WA_INACTIVE could close it before button-down.
        WM_MOUSEACTIVATE if CONTROLLER.with(|t| t.dock_target().is_some()) => {
            Some(LRESULT(MA_NOACTIVATE as isize))
        }
        WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
            CONTROLLER.with(|t| t.hide());
            None
        }
        WM_SETCURSOR if lparam.0 as u16 == HTCLIENT as u16 => {
            let mut point = POINT::default();
            let held = CARD_PRESS.get().is_some_and(|p| matches!(p.target, DragTarget::IslandGrip { .. }));
            let icon = if held {
                Some(IDC_SIZEALL)
            } else {
                let edge = if let Some(drag) = RESIZING.get() {
                    Some(drag.edge)
                } else if GetCursorPos(&mut point).is_ok() && ScreenToClient(hwnd, &mut point).as_bool() {
                    resize_grip(hwnd, point.x, point.y)
                } else {
                    return Some(DefWindowProcW(hwnd, message, wparam, lparam));
                };
                match edge {
                    Some(ResizeEdge::Corner) => Some(IDC_SIZENWSE),
                    Some(_) => Some(IDC_SIZEWE),
                    None if MORPH.get() == 0.0 && matches!(control_at(hwnd, point.x, point.y),
                        Some(ControlHit::IslandGrip)) => Some(IDC_SIZEALL),
                    None => None,
                }
            };
            if let Some(icon) = icon {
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
            if let Some(press) = CARD_PRESS.get() {
                if let Err(err) = move_press(hwnd, press, false) {
                    clear_pointer(hwnd);
                    log(format_args!("WARN card drag: {err}"));
                    warn("cancel card drag", redraw(hwnd));
                }
                return Some(LRESULT(0));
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
            let (x, y) = mouse_xy(lparam);
            let hit = control_at(hwnd, x, y);
            let mode = CONFIG.with(|slot| slot.borrow().dock_mode);
            if matches!(hit, Some(ControlHit::IslandGrip)) {
                CONTROLLER.with(|t| t.hide());
                clear_dock_hover();
                warn("press island grip", press_card(hwnd, x, y, true));
                warn("hold folded island", redraw(hwnd));
                return Some(LRESULT(0));
            }
            // The lane stays a control even if the current track cannot seek.
            if on_progress(hwnd, x, y) {
                CONTROLLER.with(|t| t.hide());
                if let Some(drag) = seek_at(hwnd, lparam, None) {
                    SetCapture(hwnd);
                    if GetCapture() == hwnd {
                        HOVER.set(None);
                        SEEK.set(Some(drag));
                        warn("begin seek", redraw(hwnd));
                    }
                }
                return Some(LRESULT(0));
            }
            if let Some(edge) = resize_grip(hwnd, x, y) {
                CONTROLLER.with(|t| t.hide());
                let Some(drag) = resize_origin(hwnd, edge) else { return Some(LRESULT(0)); };
                SetCapture(hwnd);
                if GetCapture() != hwnd { return Some(LRESULT(0)); }
                RESIZING.set(Some(drag));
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
            if !mode.is_free() && MORPH.get() < 1.0 && hit.is_none() {
                CONTROLLER.with(|t| t.hide());
                if mode.can_drag_folded() { warn("press dock", press_card(hwnd, x, y, false)); }
                if mode != DockMode::Strip { expand_on_click(); }
                warn("press folded dock", redraw(hwnd));
                return Some(LRESULT(0));
            }
            if hit.is_none() {
                warn("press card", press_card(hwnd, x, y, false));
                return Some(LRESULT(0));
            }
            CONTROLLER.with(|t| t.hide());
            if let (Some(ControlHit::Playback(button)), Some(media)) = (hit, smtc::shared_snapshot().1) {
                if button == ControlButton::Order && media.order.next().is_none() {
                    return Some(LRESULT(0));
                }
                SetCapture(hwnd);
                if GetCapture() != hwnd { return Some(LRESULT(0)); }
                HOVER.set(Some(button));
                PRESS.set(Some(button));
                warn("button down", redraw(hwnd));
            }
            Some(LRESULT(0))
        }
        WM_LBUTTONUP => {
            if let Some(drag) = RESIZING.get() {
                warn("final resize", update_resize(hwnd, drag).map(|_| ()));
                finish_resize(hwnd);
                return Some(LRESULT(0));
            }
            if let Some(press) = CARD_PRESS.get() {
                let result = release_card(hwnd, press, lparam);
                if result.is_err() { clear_pointer(hwnd); }
                warn("release card", result);
                warn("card release redraw", redraw(hwnd));
                return Some(LRESULT(0));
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
                (DockMode::Strip, false, false),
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
    fn maximum_card_scale_mini_can_drag_to_all_four_corners_and_return_after_expansion() {
        use config::{CardStyle, MiniStyle, MAX_CARD_SCALE};
        let work = RECT { left: -1920, top: -233, right: 0, bottom: 847 };
        for dpi in [96, 120, 144] {
            for dock_mode in [DockMode::MiniLeft, DockMode::MiniRight] {
                for card_style in [CardStyle::Horizontal, CardStyle::Portrait] {
                    for mini_style in [MiniStyle::Capsule, MiniStyle::Tab, MiniStyle::HalfDisc, MiniStyle::Vinyl] {
                        let c = config::Config { dock_mode, card_style, mini_style,
                            card_scale: MAX_CARD_SCALE, ..Default::default() };
                        let s = render::effective_scale(&c, dpi);
                        let r = render::card_rect(&c, 0.0, s);
                        let canvas = render::physical_size(&c, s);
                        let left = dock_mode == DockMode::MiniLeft;
                        for top in [true, false] {
                            let cursor = POINT { x: if left { work.left } else { work.right - 1 },
                                y: if top { work.top } else { work.bottom - 1 } };
                            let drag = drag_dock_origin(r, work, cursor, (0.5, 0.5));
                            let y = saved_axis(drag.y, work.top - r.top, work.bottom - r.bottom, dpi);
                            let saved = POINT { x: 0, y: physical(y, dpi) };
                            let anchor = dock_origin(&c, s, work, saved, 0.0);
                            assert_eq!((drag.x, drag.y), (anchor.x, anchor.y));
                            assert_eq!(if left { anchor.x + r.left } else { anchor.x + r.right },
                                if left { work.left } else { work.right });
                            assert_eq!(if top { anchor.y + r.top } else { anchor.y + r.bottom },
                                if top { work.top } else { work.bottom });
                            assert!(if top { anchor.y < work.top } else { anchor.y + canvas.cy > work.bottom });

                            let mut previous = anchor;
                            for frame in 1..=20 {
                                let m = frame as f32 / 20.0;
                                let p = dock_origin(&c, s, work, saved, m);
                                let visible = render::card_rect(&c, m, s);
                                assert!(p.x + visible.left >= work.left && p.x + visible.right <= work.right);
                                assert!(p.y + visible.top >= work.top && p.y + visible.bottom <= work.bottom);
                                assert!(p.y.abs_diff(previous.y) <= (canvas.cy / 20 + 2) as u32);
                                previous = p;
                            }
                            let closed = dock_origin(&c, s, work, saved, 0.0);
                            assert_eq!((closed.x, closed.y), (anchor.x, anchor.y));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn seek_requires_a_live_track_and_keeps_capture_beyond_the_bar() {
        let mut t = smtc::TimelineSnapshot {
            track_id: 21, start_ms: 300, position_ms: 350, end_ms: 300, captured_at: Instant::now(),
        };
        assert_eq!(seek_track(None), None);
        assert_eq!(seek_track(Some(t)), None);
        t.end_ms = 500;
        assert_eq!(seek_track(Some(t)), Some(21));
        let r = RECT { left: 20, top: 50, right: 121, bottom: 58 };
        for p in [(19, 50), (121, 50), (20, 49), (120, 58)] {
            assert!(seek_target(r, p, 21, None).is_none());
        }
        let start = seek_target(r, (70, 50), 21, None);
        assert_eq!(start.map(|s| s.progress), Some(0.5));
        for (x, progress) in [(-500, 0.0), (20, 0.0), (45, 0.25), (120, 1.0), (500, 1.0)] {
            assert_eq!(seek_target(r, (x, -10), 21, start).map(|s| s.progress), Some(progress));
        }
        assert!(seek_target(r, (70, 50), 22, start).is_none());
    }

    #[test]
    fn strip_drag_preserves_all_edges_through_open_close_at_fractional_dpi() {
        let work = RECT { left: -2153, top: -217, right: -19, bottom: 1031 };
        for dpi in [96, 120, 144, 168, 192] {
            for card_style in [config::CardStyle::Horizontal, config::CardStyle::Portrait] {
                let mut c = config::Config { dock_mode: DockMode::Strip, card_style,
                    card_scale: MAX_CARD_SCALE, ..Default::default() };
                let s = render::effective_scale(&c, dpi);
                let strip = render::card_rect(&c, 0.0, s);
                for x in [work.left, -1050, work.right - 1] {
                    for y in [work.top, 420, work.bottom - 1] {
                        let drag = drag_dock_origin(strip, work, POINT { x, y }, (0.3, 0.5));
                        save_strip_anchor(&mut c, drag, work, work, dpi);
                        let saved = saved_origin(&c, dpi);
                        let folded = dock_origin(&c, s, work, saved, 0.0);
                        assert_eq!(c.dock_mode, DockMode::Strip);
                        assert!(folded.x.abs_diff(drag.x) <= 1 && folded.y.abs_diff(drag.y) <= 1);
                        if x == work.left { assert_eq!(folded.x + strip.left, work.left); }
                        if x == work.right - 1 { assert_eq!(folded.x + strip.right, work.right); }
                        if y == work.top { assert_eq!(folded.y + strip.top, work.top); }
                        if y == work.bottom - 1 { assert_eq!(folded.y + strip.bottom, work.bottom); }
                        for m in [0.05, 0.25, 0.5, 0.95, 1.0, 0.5, 0.0] {
                            let p = dock_origin(&c, s, work, saved, m);
                            let r = render::card_rect(&c, m, s);
                            assert!(p.x + r.left >= work.left && p.x + r.right <= work.right);
                            assert!(p.y + r.top >= work.top && p.y + r.bottom <= work.bottom);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn strip_grip_moves_card_and_island_and_snap_is_optional() {
        let work = RECT { left: -1920, top: 0, right: 0, bottom: 1040 };
        let mut c = config::Config { dock_mode: DockMode::Strip, ..Default::default() };
        let r = render::card_rect(&c, 0.0, 1.0);
        let initial = POINT { x: -1100, y: 500 };
        let moved = POINT { x: -1010, y: 432 };
        let mut last = None;
        for cursor in [initial, moved] {
            let p = drag_dock_origin(r, work, cursor, (0.25, 0.5));
            save_strip_anchor(&mut c, p, work, work, 96);
            let card = dock_origin(&c, 1.0, work, saved_origin(&c, 96), 1.0);
            assert_eq!(card.x + r.left + 36, cursor.x);
            assert_eq!(card.y + r.top + 4, cursor.y);
            assert_eq!(work.left + c.island_offset_x + c.island_width / 2, card.x + c.width / 2);
            if let Some((x, y, offset)) = last {
                assert_eq!((c.x - x, c.y - y, c.island_offset_x - offset), (90, -68, 90));
            }
            last = Some((c.x, c.y, c.island_offset_x));
        }
        let near = POINT { x: work.left - r.left + 8, y: work.bottom - r.bottom - 8 };
        for enabled in [false, true] {
            c.edge_snap_enabled = enabled;
            save_strip_anchor(&mut c, near, work, work, 96);
            let gap = if enabled { 0 } else { 8 };
            assert_eq!((c.x + r.left, c.y + r.bottom), (work.left + gap, work.bottom - gap));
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
