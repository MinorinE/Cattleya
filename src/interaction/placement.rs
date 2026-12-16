//! Map visible rectangles to monitor work areas and persisted DIP coordinates.
use std::time::Instant;
use windows::core::{w, Error, Result};
use windows::Win32::Foundation::{HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{self, DockMode};
use crate::frame::{refresh_hz, REFRESH_HZ};
use crate::{log, render, settings, sync_audio, CONFIG};
use super::{clear_dock_hover, frame_config, list_changed, Landing, DEEP, DEEP_T, DOCK, LANDING, MORPH};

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

pub(super) unsafe fn monitor_info(monitor: HMONITOR) -> Result<MONITORINFO> {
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

fn dock_origin(c: &config::Config, s: f32, work: RECT, saved: POINT, morph: f32, depth: f32) -> POINT {
    let folded = render::card_rect(c, 0.0, s);
    let x = match c.dock_mode {
        DockMode::MiniLeft => work.left - folded.left,
        DockMode::MiniRight => work.right - folded.right,
        _ => saved.x,
    };
    let anchor = fit_visible(POINT { x, y: saved.y }, folded, work);
    if morph == 0.0 { return anchor; }
    // Recompute from the folded anchor. Edge pushes during expansion are never saved.
    fit_visible(anchor, render::card_rect_at(c, morph, depth, s), work)
}

fn physical(logical: i32, dpi: u32) -> i32 {
    (f64::from(logical) * f64::from(dpi) / 96.0).round() as i32
}

// Convert parked coordinates using the DPI that produced them. Choose a
// point just inside the painted edge so an edge rounded outward still seeds
// the right monitor, regardless of the transparent canvas around the card.
pub(crate) fn startup_monitor_point(c: &config::Config) -> Option<POINT> {
    if !c.dock_mode.is_free() && !c.dock_mode.can_drag_folded() { return None; }
    let dpi = c.display_anchor_dpi.filter(|d| (48..=960).contains(d))?;
    let origin = saved_origin(c, dpi);
    let r = render::card_rect(c, 0.0, render::effective_scale(c, dpi));
    let inset = (dpi.div_ceil(96) + 1) as i32;
    let x = if c.dock_mode == DockMode::MiniRight { r.right - inset } else { r.left + inset };
    Some(POINT { x: origin.x.saturating_add(x), y: origin.y.saturating_add(r.top + inset) })
}

fn saved_origin(c: &config::Config, dpi: u32) -> POINT {
    let delta = render::anchor_delta(c, render::effective_scale(c, dpi));
    POINT { x: physical(c.x, dpi).saturating_add(delta.x), y: physical(c.y, dpi).saturating_add(delta.y) }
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
    let delta = render::anchor_delta(c, s);
    let snap = |p: i32, lo: i32, hi: i32, shift: i32| {
        let hi = hi.max(lo);
        let p = p.clamp(lo, hi);
        let nearest = if p - lo <= hi - p { lo } else { hi };
        let aligned = if (p - nearest).abs() <= tolerance { nearest } else { p };
        saved_axis(aligned - shift, lo - shift, hi - shift, dpi)
    };
    c.x = snap(origin.x, work.left - r.left, work.right - r.right, delta.x);
    c.y = snap(origin.y, work.top - r.top, work.bottom - r.bottom, delta.y);

    // The taskbar owns the island's vertical baseline. Carry the horizontal
    // center across modes; the open card can shift without moving this anchor.
    let anchor = fit_visible(saved_origin(c, dpi), r, work);
    let pill = (c.island_width as f32 * render::island_effective_scale(c, dpi)).round() as i32;
    let room = (monitor.right - monitor.left - pill).max(0);
    let offset = anchor.x + (r.left + r.right - pill) / 2 - monitor.left;
    let dip = 96.0 / f64::from(dpi);
    c.island_offset_x = (f64::from(offset) * dip).round().clamp(0.0, (f64::from(room) * dip).floor()) as i32;
}

pub(crate) unsafe fn dock_frame_origin(
    hwnd: HWND, c: &config::Config, dpi: u32, morph: f32, deep_t: f32,
) -> Result<POINT> {
    let monitor = monitor_bounds(hwnd)?;
    let s = render::effective_scale(c, dpi);
    if matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop) {
        let mut bounds = RECT::default();
        GetWindowRect(hwnd, &mut bounds)?;
        let (base, lo, hi) = island_axis(c, &monitor, s, morph, deep_t);
        return Ok(POINT { x: base.saturating_add(physical(c.island_offset_x, dpi)).clamp(lo, hi), y: bounds.top });
    }
    Ok(dock_origin(c, s, monitor.rcWork, saved_origin(c, dpi), morph, deep_t))
}

// Both settings and tray callers have already selected Floating. Compute the
// old Strip's visible L2 before storing the new free card's top-left.
pub(crate) unsafe fn float_from_strip(hwnd: HWND, c: &mut config::Config) -> Result<()> {
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let strip = config::Config { dock_mode: DockMode::Strip, ..c.clone() };
    let p = dock_frame_origin(hwnd, &strip, dpi, 1.0, 0.0)?;
    let r = render::card_rect(&strip, 1.0, render::effective_scale(c, dpi));
    c.x = (f64::from(p.x + r.left) * 96.0 / f64::from(dpi)).round() as i32;
    c.y = (f64::from(p.y + r.top) * 96.0 / f64::from(dpi)).round() as i32;
    c.display_anchor_dpi = Some(dpi);
    Ok(())
}

// Clamp the visible pill, not the clear L3 canvas. Expansion can temporarily
// move either island away from an edge without changing the saved DIP offset.
pub(super) fn island_axis(c: &config::Config, monitor: &MONITORINFO, s: f32, m: f32, d: f32) -> (i32, i32, i32) {
    let screen = monitor.rcMonitor;
    let work = monitor.rcWork;
    let base = if c.dock_mode == DockMode::IslandTop {
        screen.left + (screen.right - screen.left - render::physical_size(c, s).cx) / 2
    } else { screen.left };
    let r = render::card_rect_at(c, m, d, s);
    let lo = work.left - r.left;
    (base, lo, (work.right - r.right).max(lo))
}

// A horizontal taskbar is the real anchor. For a side taskbar (or when
// Explorer is unavailable), use a horizontal band inside the work area.
fn taskbar_band(screen: RECT, work: RECT, tray: Option<RECT>, fallback_height: i32) -> (bool, i32, i32) {
    if let Some(r) = tray {
        let top = r.top.max(screen.top);
        let bottom = r.bottom.min(screen.bottom);
        let left = r.left.max(screen.left);
        let right = r.right.min(screen.right);
        if top < bottom && right - left >= bottom - top && r.right - r.left >= r.bottom - r.top {
            return (top - screen.top < screen.bottom - bottom, top, bottom);
        }
    } else if work.top > screen.top {
        return (true, screen.top, work.top);
    } else if work.bottom < screen.bottom {
        return (false, work.bottom, screen.bottom);
    }
    (false, (work.bottom - fallback_height).max(work.top), work.bottom)
}

fn taskbar_island_y(c: &config::Config, dpi: u32, band: (bool, i32, i32)) -> i32 {
    let (top_edge, top, bottom) = band;
    let height = (bottom - top).max(1);
    render::TASKBAR_HEIGHT.set(height);
    render::TASKBAR_TOP.set(top_edge);
    let pill_h = (render::PILL_HEIGHT * render::island_effective_scale(c, dpi)).round() as i32;
    let slack = (height - pill_h).max(0);
    // The legacy default of six logical pixels is the centered position.
    let offset = physical(c.island_offset_y.saturating_sub(6), dpi);
    let y = top + (slack / 2).saturating_sub(offset).clamp(0, slack);
    y - render::card_rect(c, 0.0, render::effective_scale(c, dpi)).top
}

// One placement calculation for immediate moves, the switch destination and
// the island's folded anchor. An expanded island may be pushed away from an edge.
pub(crate) unsafe fn configured_origin(
    hwnd: HWND, c: &config::Config, dpi: u32, morph: f32, depth: f32,
) -> Result<POINT> {
    let px = |v| physical(v, dpi);
    let mi = monitor_bounds(hwnd)?;
    let work = mi.rcWork;
    match c.dock_mode {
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
                let bounds = match tray {
                    Ok(info) => { monitor = info; Some(tb) }
                    Err(err) => { log(format_args!("WARN taskbar bounds: {err}")); None }
                };
                let band = taskbar_band(monitor.rcMonitor, monitor.rcWork, bounds, px(48));
                taskbar_island_y(c, dpi, band)
            };
            let (base, lo, hi) = island_axis(c, &monitor, render::effective_scale(c, dpi), morph, depth);
            Ok(POINT { x: base.saturating_add(px(c.island_offset_x)).clamp(lo, hi), y })
        }
        DockMode::Floating | DockMode::MiniLeft | DockMode::MiniRight | DockMode::Strip => {
            Ok(dock_origin(c, render::effective_scale(c, dpi), work, saved_origin(c, dpi), morph, depth))
        }
    }
}

fn align_strip(c: &mut config::Config, island: &config::Config, p: POINT, work: RECT, dpi: u32) {
    let old = render::card_rect(island, 0.0, render::effective_scale(island, dpi));
    let s = render::effective_scale(c, dpi);
    let r = render::card_rect(c, 0.0, s);
    let delta = render::anchor_delta(c, s);
    let at = fit_visible(POINT {
        x: p.x + (old.left + old.right - r.left - r.right) / 2,
        y: p.y + (old.top + old.bottom - r.top - r.bottom) / 2,
    }, r, work);
    // Unlike a drag, switching does not snap a nearby center to an edge or
    // overwrite the original island_offset_x.
    c.x = saved_axis(at.x - delta.x, work.left - r.left - delta.x, work.right - r.right - delta.x, dpi);
    c.y = saved_axis(at.y - delta.y, work.top - r.top - delta.y, work.bottom - r.bottom - delta.y, dpi);
    c.display_anchor_dpi = Some(dpi);
}

pub(crate) unsafe fn align_new_strip(hwnd: HWND, c: &mut config::Config) -> Result<()> {
    if c.dock_mode != DockMode::Strip { return Ok(()); }
    let old = CONFIG.with(|slot| slot.borrow().clone());
    if !matches!(old.dock_mode, DockMode::Island | DockMode::IslandTop) { return Ok(()); }
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let origin = configured_origin(hwnd, &old, dpi, 0.0, 0.0)?;
    align_strip(c, &old, origin, monitor_bounds(hwnd)?.rcWork, dpi);
    Ok(())
}

pub(crate) unsafe fn position(hwnd:HWND,c:&config::Config,move_floating:bool)->Result<()> {
    if c.dock_mode.is_free() && !move_floating {return Ok(());}
    let dpi=GetDpiForWindow(hwnd);
    if dpi==0 {return Err(Error::from_win32());}
    let POINT { x, y } = configured_origin(hwnd, c, dpi, MORPH.get(), DEEP_T.get())?;
    SetWindowPos(hwnd,None,x,y,0,0,SWP_NOZORDER|SWP_NOSIZE|SWP_NOACTIVATE)?;
    REFRESH_HZ.set(refresh_hz(hwnd));
    Ok(())
}

fn save_mini_anchor(c: &mut config::Config, y: i32, work: RECT, dpi: u32) {
    let s = render::effective_scale(c, dpi);
    let r = render::card_rect(c, 0.0, s);
    let delta = render::anchor_delta(c, s);
    let left = work.left - r.left;
    let right = (work.right - r.right).max(left);
    let top = work.top - r.top;
    let bottom = (work.bottom - r.bottom).max(top);
    let x = if c.dock_mode == DockMode::MiniLeft { left } else { right };
    c.x = saved_axis(x - delta.x, left - delta.x, right - delta.x, dpi);
    c.y = saved_axis(y.clamp(top, bottom) - delta.y, top - delta.y, bottom - delta.y, dpi);
}

// The saved MiniRight x is the expanded canvas origin, not the visible
// edge. Recompute it after a width/style change before persisting settings.
pub(crate) unsafe fn normalize_mini_anchor(hwnd: HWND, c: &mut config::Config) -> Result<()> {
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    if c.dock_mode.is_mini() {
        let y = saved_origin(c, dpi).y;
        save_mini_anchor(c, y, monitor_bounds(hwnd)?.rcWork, dpi);
    }
    c.display_anchor_dpi = Some(dpi);
    Ok(())
}

fn place_drop(
    c: &mut config::Config, visible: RECT, monitor: &MONITORINFO, dpi: u32,
    morph: f32, depth: f32, now: Instant,
) -> Option<Landing> {
    let source = c.dock_mode;
    let expanded = morph == 1.0 || source.is_free();
    let work = monitor.rcWork;
    let from = POINT { x: visible.left, y: visible.top };
    let to = if !expanded && source == DockMode::Strip {
        let s = render::effective_scale(c, dpi);
        let strip = render::card_rect(c, 0.0, s);
        let origin = POINT { x: from.x - strip.left, y: from.y - strip.top };
        save_strip_anchor(c, origin, work, monitor.rcMonitor, dpi);
        let saved = dock_origin(c, s, work, saved_origin(c, dpi), 0.0, 0.0);
        POINT { x: saved.x + strip.left, y: saved.y + strip.top }
    } else {
        // The sole snap decision. This is called on button-up, never on move.
        c.dock_mode = if c.edge_snap_enabled {
            snap_mode(visible, work, physical(c.edge_snap_distance, dpi))
        } else { DockMode::Floating };
        // Mini adds a gutter even when Floating uses the entire DIB budget.
        if c.dock_mode.is_mini() && !render::card_size_within_budget(c, dpi) {
            c.dock_mode = DockMode::Floating;
        }
        let s = render::effective_scale(c, dpi);
        if c.dock_mode.is_mini() {
            let folded = render::card_rect(c, 0.0, s);
            let y = visible.top + (visible.bottom - visible.top - (folded.bottom - folded.top)) / 2 - folded.top;
            save_mini_anchor(c, y, work, dpi);
            let anchor = dock_origin(c, s, work, saved_origin(c, dpi), 0.0, 0.0);
            POINT { x: anchor.x + folded.left, y: anchor.y + folded.top }
        } else {
            let plate = render::card_rect_at(c, 1.0, depth, s);
            let point = if expanded { from } else {
                POINT {
                    x: if source == DockMode::MiniRight { visible.right - plate.right } else { visible.left },
                    y: visible.top + (visible.bottom - visible.top - plate.bottom) / 2,
                }
            };
            let p = fit_visible(point, plate, work);
            c.x = saved_axis(p.x, work.left, work.right - plate.right, dpi);
            c.y = saved_axis(p.y, work.top, work.bottom - plate.bottom, dpi);
            p
        }
    };
    c.display_anchor_dpi = Some(dpi);
    (source != c.dock_mode || from != to || (expanded && c.dock_mode.is_mini()))
        .then_some(Landing {
            from, to, source, target: c.dock_mode, start_morph: morph, start_depth: depth, start: now,
        })
}

pub(crate) unsafe fn save_position(hwnd: HWND, snap: bool) -> Result<()> {
    let mut c = CONFIG.with(|slot| slot.borrow().clone());
    if snap {
        let mut bounds = RECT::default();
        GetWindowRect(hwnd, &mut bounds)?;
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 { return Err(Error::from_win32()); }
        let mut cursor = POINT::default();
        GetCursorPos(&mut cursor)?;
        let target = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        let monitor = monitor_info(target)?;
        let depth = DEEP_T.get();
        let m = MORPH.get();
        let r = render::card_rect_at(&c, m, depth, render::effective_scale(&c, dpi));
        let visible = RECT { left: bounds.left + r.left, right: bounds.left + r.right,
            top: bounds.top + r.top, bottom: bounds.top + r.bottom };
        // A transparent canvas may still straddle the old monitor on button-up.
        let mut target_dpi = dpi;
        if target != MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) {
            let mut y = 0;
            GetDpiForMonitor(target, MDT_EFFECTIVE_DPI, &mut target_dpi, &mut y)?;
        }
        LANDING.set(place_drop(&mut c, visible, &monitor, target_dpi, m, depth, Instant::now()));
        if !c.dock_mode.is_free() { DEEP.set(false); list_changed(true); }
        clear_dock_hover();
        DOCK.with(|slot| slot.borrow_mut().wait_for_leave = true);
    }
    let mode = c.dock_mode;
    if !snap && (mode.is_free() || mode.can_drag_folded()) {
        normalize_mini_anchor(hwnd, &mut c)?;
    }
    let x = c.x.to_string();
    let y = c.y.to_string();
    let anchor_dpi = c.display_anchor_dpi.map_or_else(String::new, |dpi| dpi.to_string());
    let offset = c.island_offset_x.to_string();
    CONFIG.with(|slot| *slot.borrow_mut() = c);
    let mut keys = vec![("dock_mode", mode.as_str())];
    if mode.is_free() || mode.can_drag_folded() {
        keys.extend([("x", x.as_str()), ("y", y.as_str()), ("display_anchor_dpi", anchor_dpi.as_str())]);
        if mode == DockMode::Strip && snap { keys.push(("island_offset_x", &offset)); }
    }
    settings::save_changes(&keys);
    sync_audio();
    Ok(())
}

// Settings opens before the preview animates. Reserve the expanded plate
// and the folded Mini shown on the docking page, not the clear L3 canvas.
fn mini_preview_rect(c: &config::Config, dpi: u32, work: RECT, depth: f32) -> RECT {
    let s = render::effective_scale(c, dpi);
    let saved = saved_origin(c, dpi);
    let bounds = |m, d| {
        let p = dock_origin(c, s, work, saved, m, d);
        let r = render::card_rect_at(c, m, d, s);
        RECT { left: p.x + r.left, top: p.y + r.top, right: p.x + r.right, bottom: p.y + r.bottom }
    };
    let open = bounds(1.0, depth);
    let folded = bounds(0.0, 0.0);
    RECT {
        left: open.left.min(folded.left), top: open.top.min(folded.top),
        right: open.right.max(folded.right), bottom: open.bottom.max(folded.bottom),
    }
}

pub(crate) unsafe fn card_screen_rect(main: HWND) -> Result<RECT> {
    let dpi = GetDpiForWindow(main);
    if dpi == 0 { return Err(Error::from_win32()); }
    let c = frame_config();
    if c.dock_mode.is_mini() {
        return Ok(mini_preview_rect(&c, dpi, monitor_bounds(main)?.rcWork, DEEP_T.get()));
    }
    let mut bounds = RECT::default();
    GetWindowRect(main, &mut bounds)?;
    let local = render::card_rect_at(&c, MORPH.get(), DEEP_T.get(), render::effective_scale(&c, dpi));
    Ok(RECT {
        left: bounds.left.saturating_add(local.left),
        right: bounds.left.saturating_add(local.right),
        top: bounds.top.saturating_add(local.top),
        bottom: bounds.top.saturating_add(local.bottom),
    })
}

pub(super) fn drag_dock_origin(r: RECT, work: RECT, cursor: POINT, grip: (f32, f32)) -> POINT {
    fit_visible(POINT {
        x: cursor.x - r.left - (grip.0 * (r.right - r.left) as f32).round() as i32,
        y: cursor.y - r.top - (grip.1 * (r.bottom - r.top) as f32).round() as i32,
    }, r, work)
}

pub(super) fn island_drag(
    c: &config::Config, monitor: &MONITORINFO, dpi: u32, offset: i32, dx: i32, morph: f32, depth: f32,
) -> (i32, i32) {
    // An expanded card near an edge may have been pushed inward. Apply the
    // delta to the original pill, never persist that temporary displacement.
    let s = render::effective_scale(c, dpi);
    let (base, lo, hi) = island_axis(c, monitor, s, 0.0, 0.0);
    let start = base.saturating_add(physical(offset, dpi)).clamp(lo, hi);
    let x = start.saturating_add(dx).clamp(lo, hi);
    let saved = if x == start { offset } else { saved_axis(x - base, lo - base, hi - base, dpi) };
    let (_, left, right) = island_axis(c, monitor, s, morph, depth);
    (x.clamp(left, right), saved)
}

#[cfg(test)]
mod tests;
