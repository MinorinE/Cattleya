use super::portrait;
use super::surface::{rect, RectF};
use crate::config::{CardStyle, Config, DockMode};
use windows::Win32::Foundation::{RECT, SIZE};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ControlButton {
    Order,
    Previous,
    PlayPause,
    Next,
}

pub(super) fn logical_size(c: &Config) -> (f32, f32) {
    match c.card_style {
        CardStyle::Horizontal => (c.width.max(176) as f32, c.height.max(96) as f32),
        CardStyle::Portrait => (portrait::WIDTH, portrait::HEIGHT),
    }
}

pub(crate) fn physical_size(c: &Config, scale: f32) -> SIZE {
    let (w, h) = logical_size(c);
    SIZE {
        cx: (w * scale).round() as i32,
        cy: (h * scale).round() as i32,
    }
}

pub(super) fn lerp(a: f32, b: f32, m: f32) -> f32 {
    a + (b - a) * m
}
pub(super) fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(super) struct Geometry {
    pub(super) card: RectF,
    pub(super) r_top: f32,
    pub(super) r_bottom: f32,
    pub(super) k: f32,
    pub(super) ox: f32,
    pub(super) oy: f32,
}
pub(crate) fn card_radius(c: &Config) -> f32 {
    match c.card_style {
        CardStyle::Horizontal => c.corner_radius,
        CardStyle::Portrait => portrait::RADIUS,
    }
}

pub(super) fn geometry(c: &Config, m: f32) -> Geometry {
    use DockMode::*;
    let (w, h) = logical_size(c);
    let folded = match c.dock_mode {
        Island => rect(0.0, h - 36.0, 176.0, h),
        IslandTop => rect((w - 176.0) * 0.5, 0.0, (w + 176.0) * 0.5, 36.0),
        MiniLeft => rect(0.0, (h - 56.0) * 0.5, 56.0, (h + 56.0) * 0.5),
        MiniRight => rect(w - 56.0, (h - 56.0) * 0.5, w, (h + 56.0) * 0.5),
        Floating => rect(0.0, 0.0, w, h),
    };
    let card = rect(
        lerp(folded.left, 0.0, m),
        lerp(folded.top, 0.0, m),
        lerp(folded.right, w, m),
        lerp(folded.bottom, h, m),
    );
    let (cw, ch) = (card.right - card.left, card.bottom - card.top);
    let k = (cw / w).min(ch / h);
    let ox = match c.dock_mode {
        IslandTop => card.left + (cw - w * k) * 0.5,
        MiniRight => card.right - w * k,
        Floating | Island | MiniLeft => card.left,
    };
    let oy = match c.dock_mode {
        Island => card.bottom - h * k,
        IslandTop => 0.0,
        Floating | MiniLeft | MiniRight => (card.top + card.bottom - h * k) * 0.5,
    };
    let radius = card_radius(c).min(cw * 0.5).min(ch * 0.5);
    Geometry {
        card,
        r_top: if c.dock_mode == IslandTop { 0.0 } else { radius },
        r_bottom: radius,
        k,
        ox,
        oy,
    }
}
pub(crate) fn card_rect(c: &Config, m: f32, s: f32) -> RECT {
    let r = geometry(c, m).card;
    let px = |v: f32| (v * s).round() as i32;
    RECT {
        left: px(r.left),
        top: px(r.top),
        right: px(r.right),
        bottom: px(r.bottom),
    }
}

pub(super) fn buttons(size: SIZE, s: f32) -> impl Iterator<Item = (usize, (ControlButton, RectF))> {
    let (w, h) = (size.cx as f32, size.cy as f32);
    let right = w - 12.0 * s;
    let area = |i: f32| {
        let x = right + (36.0 * i - 104.0) * s;
        rect(x, h - 44.0 * s, x + 32.0 * s, h - 12.0 * s)
    };
    [
        (ControlButton::Order, area(-1.0)),
        (ControlButton::Previous, area(0.0)),
        (ControlButton::PlayPause, area(1.0)),
        (ControlButton::Next, area(2.0)),
    ].into_iter().enumerate().filter(move |(_, (button, area))| {
        // Reserve the spectrum and its clearance on custom narrow cards.
        *button != ControlButton::Order || area.left + 0.5 >= 184.0 * s
    })
}

pub(super) fn favorite_rect(size: SIZE, s: f32) -> Option<RectF> {
    // Keep at least 52 logical pixels for the title and its existing status-dot allowance.
    if size.cx as f32 + 0.5 < 210.0 * s {
        return None;
    }
    let right = size.cx as f32 - 12.0 * s;
    Some(rect(right - 32.0 * s, 4.0 * s, right, 36.0 * s))
}

pub(crate) enum ControlHit {
    Playback(ControlButton),
    Favorite,
}

pub(crate) fn hit_test(c: &Config, dpi: u32, m: f32, x: i32, y: i32) -> Option<ControlHit> {
    if m < 0.90 {
        return None;
    }
    let scale = dpi as f32 / 96.0;
    let g = geometry(c, m);
    let (x, y) = ((x as f32 - g.ox * scale) / g.k, (y as f32 - g.oy * scale) / g.k);
    match c.card_style {
        CardStyle::Horizontal => hit_horizontal(physical_size(c, scale), scale, x, y),
        CardStyle::Portrait => portrait::hit_test(x / scale, y / scale),
    }
}

fn hit_horizontal(size: SIZE, scale: f32, x: f32, y: f32) -> Option<ControlHit> {
    let contains = |r: RectF| {
        x >= r.left - 2.0 * scale
            && x < r.right + 2.0 * scale
            && y >= r.top - 2.0 * scale
            && y < r.bottom + 2.0 * scale
    };
    if favorite_rect(size, scale).is_some_and(contains) {
        return Some(ControlHit::Favorite);
    }
    buttons(size, scale).find_map(|(_, (button, r))| {
        contains(r).then_some(ControlHit::Playback(button))
    })
}
