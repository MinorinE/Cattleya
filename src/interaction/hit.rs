//! Card hit testing, media controls, seek capture and resize.
use std::time::{Duration, Instant};
use windows::core::Result;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use crate::config::{
    self, CardStyle, DockMode, MAX_CARD_SCALE, MAX_ISLAND_WIDTH, MAX_MINI_SCALE, MIN_CARD_SCALE,
    MIN_ISLAND_WIDTH, MIN_MINI_SCALE,
};
use crate::frame::redraw;
use crate::render::{self, ControlHit};
use crate::win32::mouse_xy;
use crate::{settings, smtc, warn, CONFIG, RENDERER};
use super::{position, DEEP_T, MORPH, RESIZING, SEEK};
use super::list::{presented, target_at, CardTarget};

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
    // The layered window may move while the spring settles. Freeze screen pixels.
    axis: RECT,
}

pub(super) fn contains(c:&config::Config,s:f32,x:i32,y:i32)->bool {
    render::contains(c, MORPH.get(), DEEP_T.get(), s, x, y)
}

pub(crate) unsafe fn on_card(hwnd:HWND,l:LPARAM)->bool {
    let (x, y) = mouse_xy(l);
    on_card_at(hwnd, x, y)
}

pub(super) unsafe fn on_card_at(hwnd: HWND, x: i32, y: i32) -> bool {
    if MORPH.get() >= 0.90 && !crate::notice::active() {
        return presented(hwnd, |card| CONFIG.with(|s| card.contains(&s.borrow(), x, y))) == Some(true);
    }
    let dpi = GetDpiForWindow(hwnd);
    CONFIG.with(|slot| {
        let c = slot.borrow();
        contains(&c, render::effective_scale(&c, dpi), x, y)
    })
}

pub(crate) unsafe fn over_favorite(hwnd: HWND) -> bool {
    let mut p = POINT::default();
    GetCursorPos(&mut p).is_ok() && ScreenToClient(hwnd, &mut p).as_bool()
        && matches!(target_at(hwnd, p.x, p.y), Some(CardTarget::Control(_, ControlHit::Favorite)))
}

pub(super) fn music_tap(hit: Option<ControlHit>) {
    RENDERER.with(|slot| {
        if let Ok(mut state) = slot.try_borrow_mut() {
            if let Some(renderer) = state.as_mut() { renderer.music_tap(hit, Instant::now()); }
        }
    });
}

fn seek_track(timeline: Option<smtc::TimelineSnapshot>) -> Option<u64> {
    timeline.filter(|t| t.end_ms > t.start_ms.max(0)).map(|t| t.track_id)
}

pub(crate) fn seek_preview(media: Option<&smtc::MediaSnapshot>) -> Option<f32> {
    let drag = SEEK.get()?;
    (seek_track(media?.timeline)? == drag.track_id).then_some(drag.progress)
}

impl SeekDrag {
    fn start(r: RECT, (x, y): (i32, i32), track_id: u64) -> Option<Self> {
        if x < r.left || x >= r.right || y < r.top || y >= r.bottom || r.right - r.left < 2 {
            return None;
        }
        Self { track_id, progress: 0.0, axis: r }.moved(x, track_id)
    }

    fn moved(mut self, x: i32, track_id: u64) -> Option<Self> {
        if self.track_id != track_id { return None; }
        let span = self.axis.right - self.axis.left - 1;
        self.progress = ((x - self.axis.left) as f32 / span as f32).clamp(0.0, 1.0);
        Some(self)
    }

    pub(super) unsafe fn begin(hwnd: HWND, r: RECT, p: (i32, i32), epoch: u64) -> Option<Self> {
        let mut origin = POINT::default();
        if !ClientToScreen(hwnd, &mut origin).as_bool() { return None; }
        let track = seek_track(smtc::shared_snapshot().1?.timeline)?;
        if track != epoch { return None; }
        let mut drag = Self::start(r, p, track)?;
        drag.axis.left += origin.x;
        drag.axis.right += origin.x;
        Some(drag)
    }

    pub(super) unsafe fn update(self, hwnd: HWND, lparam: LPARAM) -> Option<Self> {
        if GetCapture() != hwnd { return None; }
        let (x, y) = mouse_xy(lparam);
        let mut p = POINT { x, y };
        if !ClientToScreen(hwnd, &mut p).as_bool() { return None; }
        self.moved(p.x, seek_track(smtc::shared_snapshot().1?.timeline)?)
    }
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
    let morph = MORPH.get();
    if morph >= 0.99 && DEEP_T.get() == 0.0
        && CONFIG.with(|slot| slot.borrow().dock_mode == DockMode::Floating) {
        return presented(hwnd, |card| {
            let r = card.bounds;
            let grip = 12.0 * card.pose.scale;
            (x < r.right && y < r.bottom && x as f32 >= r.right as f32 - grip
                && y as f32 >= r.bottom as f32 - grip && CardTarget::on_card(card, x, y).is_none()
                && card.track_at(x, y).is_none()).then_some(ResizeEdge::Corner)
        }).flatten();
    }
    let dpi = GetDpiForWindow(hwnd);
    CONFIG.with(|s| dock_resize_edge(&s.borrow(), dpi, morph, x, y))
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

fn budgeted_card_scale(c: &config::Config, dpi: u32, requested: f32) -> Option<f32> {
    let step = |scale: f32| (scale * 100.0).round() as i32;
    let mut candidate = c.clone();
    // As in Settings, keep the horizontal geometry valid even while showing a portrait.
    for n in (step(MIN_CARD_SCALE)..=step(requested.clamp(MIN_CARD_SCALE, MAX_CARD_SCALE))).rev() {
        let scale = n as f32 / 100.0;
        candidate.card_scale = scale;
        candidate.card_style = CardStyle::Horizontal;
        if !render::card_size_within_budget(&candidate, dpi) { continue; }
        candidate.card_style = c.card_style;
        if candidate.card_style == CardStyle::Horizontal || render::card_size_within_budget(&candidate, dpi) {
            return Some(scale);
        }
    }
    None
}

pub(super) unsafe fn update_resize(hwnd: HWND, drag: ResizeDrag) -> Result<bool> {
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(windows::core::Error::from_win32()); }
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
                let Some(next) = budgeted_card_scale(&c, dpi, scale + delta) else { return false; };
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
            ResizeTarget::Main { .. } => {
                let dpi = GetDpiForWindow(hwnd);
                if budgeted_card_scale(&c, dpi, c.card_scale) == Some(c.card_scale) {
                    config::update_keys(&[("card_scale", &format!("{:.2}", c.card_scale))]);
                }
            }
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
    fn corner_scale_preserves_bitmap_budget_for_both_card_styles() {
        for card_style in [CardStyle::Horizontal, CardStyle::Portrait] {
            let c = config::Config { width: 1024, height: 500, enable_shelf: false, card_style, ..Default::default() };
            assert_eq!(budgeted_card_scale(&c, 192, 1.60), Some(1.01));
            assert_eq!(budgeted_card_scale(&c, 192, 0.90), Some(0.90));
            assert_eq!(budgeted_card_scale(&c, 0, 1.60), None);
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
            assert!(SeekDrag::start(r, p, 21).is_none());
        }
        assert!(SeekDrag::start(RECT { right: 21, ..r }, (20, 50), 21).is_none());
        let start = SeekDrag::start(r, (70, 50), 21);
        assert_eq!(start.map(|s| s.progress), Some(0.5));
        for (x, progress) in [(-500, 0.0), (20, 0.0), (45, 0.25), (120, 1.0), (500, 1.0)] {
            assert_eq!(start.and_then(|d| d.moved(x, 21)).map(|s| s.progress), Some(progress));
        }
        assert!(start.and_then(|d| d.moved(70, 22)).is_none());
    }
}
