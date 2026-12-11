use super::{mini, portrait};
use super::surface::{check_dib_budget, rect, RectF, MAX_CARD_DIB_BYTES};
use crate::config::{CardStyle, Config, DockMode, MIN_HEIGHT, MIN_ISLAND_WIDTH, MIN_MINI_SCALE, MIN_UI_SCALE, MIN_WIDTH, MAX_HEIGHT, MAX_ISLAND_WIDTH, MAX_MINI_SCALE, MAX_UI_SCALE, MAX_WIDTH};
use windows::Win32::Foundation::{RECT, SIZE};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ControlButton {
    Order,
    Previous,
    PlayPause,
    Next,
}

pub(crate) const PILL_HEIGHT: f32 = 36.0;

// Refreshed when the dock is positioned, including display and taskbar changes.
thread_local! {
    pub(crate) static TASKBAR_HEIGHT: std::cell::Cell<i32> = const { std::cell::Cell::new(i32::MAX) };
}

pub(crate) fn effective_scale(c: &Config, dpi: u32) -> f32 {
    let user = match c.dock_mode {
        DockMode::Island => c.ui_scale.clamp(MIN_UI_SCALE, 1.25),
        _ => c.ui_scale.clamp(MIN_UI_SCALE, MAX_UI_SCALE),
    };
    let scale = (dpi as f32 / 96.0) * user;
    if c.dock_mode == DockMode::Island {
        scale.min(TASKBAR_HEIGHT.get() as f32 / PILL_HEIGHT)
    } else {
        scale
    }
}

pub(super) fn island_width(c: &Config) -> f32 {
    c.island_width.clamp(MIN_ISLAND_WIDTH, MAX_ISLAND_WIDTH) as f32
}

pub(super) fn expanded_size(c: &Config) -> (f32, f32) {
    match c.card_style {
        CardStyle::Horizontal => (
            c.width.clamp(MIN_WIDTH, MAX_WIDTH) as f32,
            c.height.clamp(MIN_HEIGHT, MAX_HEIGHT) as f32,
        ),
        CardStyle::Portrait => (portrait::WIDTH, portrait::HEIGHT),
    }
}

pub(super) fn mini_scale_ratio(c: &Config) -> f32 {
    c.mini_scale.clamp(MIN_MINI_SCALE, MAX_MINI_SCALE) / c.ui_scale.clamp(MIN_UI_SCALE, MAX_UI_SCALE)
}

pub(crate) fn mini_base_width(c: &Config) -> f32 {
    mini::size(c.mini_style).0
}

fn mini_size(c: &Config) -> (f32, f32) {
    let (w, h) = mini::size(c.mini_style);
    let ratio = mini_scale_ratio(c);
    (w * ratio, h * ratio)
}

pub(super) fn canvas_size(c: &Config) -> (f32, f32) {
    let (w, h) = expanded_size(c);
    match c.dock_mode {
        DockMode::Island | DockMode::IslandTop => (w.max(island_width(c)), h),
        DockMode::MiniLeft | DockMode::MiniRight => (w + 24.0, h.max(mini_size(c).1)),
        DockMode::Floating => (w, h),
    }
}

pub(crate) fn physical_size(c: &Config, scale: f32) -> SIZE {
    scaled_size(canvas_size(c), scale)
}

pub(crate) fn card_size_within_budget(c: &Config, dpi: u32) -> bool {
    if dpi == 0 {
        return false;
    }
    let scale = effective_scale(c, dpi);
    if !scale.is_finite() || scale <= 0.0 {
        return false;
    }
    check_dib_budget(physical_size(c, scale), MAX_CARD_DIB_BYTES).is_some()
}

pub(super) fn scaled_size((w, h): (f32, f32), scale: f32) -> SIZE {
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
    let (w, h) = expanded_size(c);
    let (canvas_w, canvas_h) = canvas_size(c);
    let pill_w = island_width(c);
    let left = if c.dock_mode == IslandTop { (canvas_w - w) * 0.5 } else if c.dock_mode == MiniLeft { 24.0 } else { 0.0 };
    let top = (canvas_h - h) * 0.5;
    let expanded_rect = rect(left, top, left + w, top + h);
    let (mini_w, mini_h) = mini_size(c);
    let mini_top = (canvas_h - mini_h) * 0.5;
    let folded = match c.dock_mode {
        Island => rect(0.0, h - PILL_HEIGHT, pill_w, h),
        IslandTop => rect((canvas_w - pill_w) * 0.5, 0.0, (canvas_w + pill_w) * 0.5, 36.0),
        MiniLeft => rect(0.0, mini_top, mini_w, mini_top + mini_h),
        MiniRight => rect(canvas_w - mini_w, mini_top, canvas_w, mini_top + mini_h),
        Floating => rect(0.0, 0.0, w, h),
    };
    let card = rect(
        lerp(folded.left, expanded_rect.left, m),
        lerp(folded.top, expanded_rect.top, m),
        lerp(folded.right, expanded_rect.right, m),
        lerp(folded.bottom, expanded_rect.bottom, m),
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
    if c.dock_mode.is_mini() && m == 0.0 {
        let (w, h) = mini_size(c);
        let left = if c.dock_mode == DockMode::MiniRight { px(r.right) - px(w) } else { 0 };
        let top = (px(canvas_size(c).1) - px(h)) / 2;
        return RECT { left, top, right: left + px(w), bottom: top + px(h) };
    }
    RECT {
        left: px(r.left),
        top: if c.dock_mode == DockMode::Island { px(r.bottom) - px(r.bottom - r.top) } else { px(r.top) },
        right: px(r.right),
        bottom: px(r.bottom),
    }
}

pub(crate) fn contains(c: &Config, m: f32, s: f32, x: i32, y: i32) -> bool {
    let r = card_rect(c, m, s);
    if x < r.left || x >= r.right || y < r.top || y >= r.bottom { return false; }
    let radius = card_radius(c).min((r.right - r.left) as f32 / (2.0 * s))
        .min((r.bottom - r.top) as f32 / (2.0 * s)) * s;
    if c.dock_mode.is_mini() && m < 1.0 {
        let bounds = rect(r.left as f32, r.top as f32, r.right as f32, r.bottom as f32);
        return mini::Shape::new(c, bounds, s * mini_scale_ratio(c)).contains(x as f32 + 0.5, y as f32 + 0.5, radius, m);
    }
    let edge_x = (x - r.left).min(r.right - 1 - x) as f32 + 0.5;
    let bottom = r.bottom - 1 - y;
    let edge_y = if c.dock_mode == DockMode::IslandTop { bottom } else { (y - r.top).min(bottom) };
    let dx = (radius - edge_x).max(0.0);
    let dy = (radius - edge_y as f32 - 0.5).max(0.0);
    dx * dx + dy * dy <= radius * radius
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
    let scale = effective_scale(c, dpi);
    let g = geometry(c, if c.dock_mode.is_mini() { 1.0 } else { m });
    let (x, y) = ((x as f32 - g.ox * scale) / g.k, (y as f32 - g.oy * scale) / g.k);
    match c.card_style {
        CardStyle::Horizontal => hit_horizontal(scaled_size(expanded_size(c), scale), scale, x, y),
        CardStyle::Portrait => portrait::hit_test(x / scale, y / scale),
    }
}

pub(crate) fn in_resize_grip(c: &Config, dpi: u32, m: f32, x: i32, y: i32) -> bool {
    if c.dock_mode != DockMode::Floating || m < 0.99 { return false; }
    let s = effective_scale(c, dpi);
    let card = card_rect(c, m, s);
    x < card.right && y < card.bottom
        && x as f32 >= card.right as f32 - 12.0 * s
        && y as f32 >= card.bottom as f32 - 12.0 * s
        && hit_test(c, dpi, m, x, y).is_none()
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
