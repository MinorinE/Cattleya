//! Card hit testing, media controls, seek capture and resize.
use std::time::{Duration, Instant};
use windows::core::Result;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use crate::config::{
    self, DockMode, MAX_CARD_SCALE, MAX_ISLAND_WIDTH, MAX_MINI_SCALE, MIN_CARD_SCALE,
    MIN_ISLAND_WIDTH, MIN_MINI_SCALE,
};
use crate::frame::redraw;
use crate::render::{self, ControlButton, ControlHit};
use crate::win32::mouse_xy;
use crate::{settings, smtc, warn, CONFIG, RENDERER};
use super::{position, DEEP_T, MODULE, MORPH, RESIZING, SEEK};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ResizeEdge {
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
pub(super) struct ResizeDrag {
    origin: POINT,
    pub(super) edge: ResizeEdge,
    target: ResizeTarget,
    last_frame: Instant,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct SeekDrag {
    pub(super) track_id: u64,
    pub(super) progress: f32,
}

pub(super) fn contains(c:&config::Config,s:f32,x:i32,y:i32)->bool {
    render::contains(c, MORPH.get(), DEEP_T.get(), s, x, y)
}

pub(crate) unsafe fn on_card(hwnd:HWND,l:LPARAM)->bool {
    let dpi = GetDpiForWindow(hwnd);
    let (x, y) = mouse_xy(l);
    CONFIG.with(|slot| {
        let c = slot.borrow();
        contains(&c, render::effective_scale(&c, dpi), x, y)
    })
}

pub(super) unsafe fn control_at(hwnd: HWND, x: i32, y: i32) -> Option<ControlHit> {
    if crate::notice::active() { return None; }
    if render::CardManifest::supports(MODULE.get()) {
        return super::list::presented(hwnd, |card| card.tab_at(x, y)).flatten().map(ControlHit::Module);
    }
    let dpi = GetDpiForWindow(hwnd);
    CONFIG.with(|slot| {
        let c = slot.borrow();
        if !contains(&c, render::effective_scale(&c, dpi), x, y) { return None; }
        render::hit_test(&c, dpi, MORPH.get(), DEEP_T.get(), MODULE.get(), x, y)
            .filter(|hit| matches!(hit, ControlHit::Module(_)) || render::details_visible(DEEP_T.get()))
    })
}

pub(crate) unsafe fn over_favorite(hwnd: HWND) -> bool {
    let mut p = POINT::default();
    GetCursorPos(&mut p).is_ok() && ScreenToClient(hwnd, &mut p).as_bool()
        && control_at(hwnd, p.x, p.y) == Some(ControlHit::Favorite)
}

pub(super) fn music_tap(hit: Option<ControlHit>) {
    RENDERER.with(|slot| {
        if let Ok(mut state) = slot.try_borrow_mut() {
            if let Some(renderer) = state.as_mut() { renderer.music_tap(hit, Instant::now()); }
        }
    });
}

pub(super) unsafe fn button_at(hwnd: HWND, lparam: LPARAM) -> Option<ControlButton> {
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
    if SEEK.get().is_none() && !render::details_visible(DEEP_T.get()) { return None; }
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return None; }
    CONFIG.with(|slot| render::progress_rect(&slot.borrow(), dpi, MORPH.get(), DEEP_T.get(), MODULE.get()))
}

pub(super) unsafe fn on_progress(hwnd: HWND, x: i32, y: i32) -> bool {
    progress_area(hwnd).is_some_and(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
}

pub(super) unsafe fn seek_at(hwnd: HWND, lparam: LPARAM, held: Option<SeekDrag>) -> Option<SeekDrag> {
    let r = progress_area(hwnd)?;
    let track = seek_track(smtc::shared_snapshot().1?.timeline)?;
    seek_target(r, mouse_xy(lparam), track, held)
}

pub(super) fn dock_resize_edge(c: &config::Config, dpi: u32, morph: f32, x: i32, y: i32) -> Option<ResizeEdge> {
    if morph != 0.0 || c.click_through || matches!(c.dock_mode, DockMode::Floating | DockMode::Strip) { return None; }
    let scale = render::effective_scale(c, dpi);
    if !render::contains(c, morph, 0.0, scale, x, y) { return None; }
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

pub(super) unsafe fn resize_grip(hwnd: HWND, x: i32, y: i32) -> Option<ResizeEdge> {
    let dpi = GetDpiForWindow(hwnd);
    CONFIG.with(|slot| {
        let c = slot.borrow();
        let morph = MORPH.get();
        if render::in_resize_grip(&c, dpi, morph, DEEP_T.get(), MODULE.get(), x, y) {
            Some(ResizeEdge::Corner)
        } else {
            dock_resize_edge(&c, dpi, morph, x, y)
        }
    })
}

pub(super) unsafe fn resize_origin(hwnd: HWND, edge: ResizeEdge) -> Option<ResizeDrag> {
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
                let r = render::card_rect(&c, 1.0, scale);
                ResizeTarget::Main { scale: c.card_scale, width: (r.right - r.left) as f32 / c.card_scale,
                    height: (r.bottom - r.top) as f32 / c.card_scale }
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

pub(super) unsafe fn update_resize(hwnd: HWND, drag: ResizeDrag) -> Result<bool> {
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn seek_requires_a_live_track_and_keeps_capture_beyond_the_bar() {
        let mut t = smtc::TimelineSnapshot {
            track_id: 21, frozen: false, start_ms: 300, position_ms: 350, end_ms: 300, captured_at: Instant::now(),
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
}
