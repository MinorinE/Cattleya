use super::card::CONTROL_ORDER;
use super::{mini, portrait};
use super::surface::{check_dib_budget, rect, RectF, MAX_CARD_DIB_BYTES};
use crate::config::{
    CardStyle, Config, DockMode, MIN_CARD_SCALE, MAX_CARD_SCALE, MIN_ISLAND_SCALE, MAX_ISLAND_SCALE,
    MIN_ISLAND_WIDTH, MAX_ISLAND_WIDTH, MIN_MINI_SCALE, MAX_MINI_SCALE, MIN_WIDTH, MAX_WIDTH,
    MIN_HEIGHT, MAX_HEIGHT,
};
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

fn card_scale(c: &Config) -> f32 {
    c.card_scale.clamp(MIN_CARD_SCALE, MAX_CARD_SCALE)
}

// The canvas uses expanded-card coordinates; folded endpoints convert from their own scale.
pub(crate) fn effective_scale(c: &Config, dpi: u32) -> f32 {
    dpi as f32 / 96.0 * card_scale(c)
}

fn island_pixels_per_dip(c: &Config, dpi_scale: f32) -> f32 {
    let s = dpi_scale * c.island_scale.clamp(MIN_ISLAND_SCALE, MAX_ISLAND_SCALE);
    if c.dock_mode == DockMode::Island {
        s.min(TASKBAR_HEIGHT.get() as f32 / PILL_HEIGHT)
    } else {
        s
    }
}

pub(crate) fn island_effective_scale(c: &Config, dpi: u32) -> f32 {
    island_pixels_per_dip(c, dpi as f32 / 96.0)
}

pub(super) fn island_scale_ratio(c: &Config, s: f32) -> f32 {
    island_pixels_per_dip(c, s / card_scale(c)) / s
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
    c.mini_scale.clamp(MIN_MINI_SCALE, MAX_MINI_SCALE) / card_scale(c)
}

pub(crate) fn mini_base_width(c: &Config) -> f32 {
    mini::size(c.mini_style).0
}

fn mini_size(c: &Config) -> (f32, f32) {
    let (w, h) = mini::size(c.mini_style);
    let ratio = mini_scale_ratio(c);
    (w * ratio, h * ratio)
}

pub(super) fn canvas_size(c: &Config, s: f32) -> (f32, f32) {
    let (w, h) = expanded_size(c);
    match c.dock_mode {
        DockMode::Island | DockMode::IslandTop => (w.max(island_width(c) * island_scale_ratio(c, s)), h),
        DockMode::MiniLeft | DockMode::MiniRight => (w + 24.0, h.max(mini_size(c).1)),
        DockMode::Floating => (w, h),
    }
}

pub(crate) fn physical_size(c: &Config, scale: f32) -> SIZE {
    if matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop) {
        let mut size = scaled_size(expanded_size(c), scale);
        let island_s = island_pixels_per_dip(c, scale / card_scale(c));
        size.cx = size.cx.max((island_width(c) * island_s).round() as i32);
        size
    } else {
        scaled_size(canvas_size(c, scale), scale)
    }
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
pub(super) const COVER_INSET: f32 = 12.0;

pub(super) fn cover_radius(c: &Config, side: f32) -> f32 {
    (c.corner_radius - COVER_INSET).clamp(0.0, side * 0.5)
}

pub(super) fn geometry(c: &Config, m: f32, s: f32) -> Geometry {
    use DockMode::*;
    let (w, h) = expanded_size(c);
    let (canvas_w, canvas_h) = canvas_size(c, s);
    let island_ratio = island_scale_ratio(c, s);
    let pill_h = PILL_HEIGHT * island_ratio;
    let pill_w = island_width(c) * island_ratio;
    let left = if c.dock_mode == IslandTop { (canvas_w - w) * 0.5 } else if c.dock_mode == MiniLeft { 24.0 } else { 0.0 };
    let top = (canvas_h - h) * 0.5;
    let expanded_rect = rect(left, top, left + w, top + h);
    let (mini_w, mini_h) = mini_size(c);
    let mini_top = (canvas_h - mini_h) * 0.5;
    let folded = match c.dock_mode {
        Island => rect(0.0, h - pill_h, pill_w, h),
        IslandTop => rect((canvas_w - pill_w) * 0.5, 0.0, (canvas_w + pill_w) * 0.5, pill_h),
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
    let outer = match c.dock_mode {
        Island | IslandTop => lerp(pill_h * 0.5, c.corner_radius, m),
        _ => c.corner_radius,
    };
    let radius = outer.min(cw * 0.5).min(ch * 0.5);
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
    let r = geometry(c, m, s).card;
    let px = |v: f32| (v * s).round() as i32;
    if c.dock_mode.is_mini() && m == 0.0 {
        let (w, h) = mini_size(c);
        let left = if c.dock_mode == DockMode::MiniRight { px(r.right) - px(w) } else { 0 };
        let top = (px(canvas_size(c, s).1) - px(h)) / 2;
        return RECT { left, top, right: left + px(w), bottom: top + px(h) };
    }
    if matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop) && (m == 0.0 || m == 1.0) {
        let SIZE { cx: w, cy: h } = if m == 0.0 {
            scaled_size((island_width(c), PILL_HEIGHT), island_pixels_per_dip(c, s / card_scale(c)))
        } else {
            scaled_size(expanded_size(c), s)
        };
        let canvas = physical_size(c, s);
        let left = if c.dock_mode == DockMode::IslandTop { (canvas.cx - w) / 2 } else { 0 };
        let top = if c.dock_mode == DockMode::Island { canvas.cy - h } else { 0 };
        return RECT { left, top, right: left + w, bottom: top + h };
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
    let radius = (geometry(c, m, s).r_bottom * s)
        .min((r.right - r.left).min(r.bottom - r.top) as f32 * 0.5);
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

// Horizontal distance occupied by a circular corner at a given distance from the top/bottom.
pub(super) fn corner_inset(radius: f32, depth: f32) -> f32 {
    let dy = (radius - depth).max(0.0);
    radius - (radius * radius - dy * dy).max(0.0).sqrt()
}

pub(super) fn buttons(size: SIZE, s: f32, outer: f32) -> impl Iterator<Item = (usize, (ControlButton, RectF))> {
    let (w, h) = (size.cx as f32, size.cy as f32);
    let right = w - (12.0 * s).max(corner_inset(outer * s, 12.0 * s) + 2.0 * s);
    let area = move |i: f32| {
        let x = right + (36.0 * i - 104.0) * s;
        rect(x, h - 44.0 * s, x + 32.0 * s, h - 12.0 * s)
    };
    CONTROL_ORDER.into_iter().enumerate()
        .map(move |(i, button)| (i, (button, area(i as f32 - 1.0))))
        .filter(move |(_, (button, area))| {
            // Reserve the spectrum and its clearance on custom narrow cards.
            *button != ControlButton::Order || area.left + 0.5 >= 184.0 * s
        })
}

pub(super) fn favorite_rect(size: SIZE, s: f32, outer: f32) -> Option<RectF> {
    let margin = (12.0 * s).max(corner_inset(outer * s, 4.0 * s) + 2.0 * s);
    // Keep the same minimum text room when a rounded corner pushes the button inward.
    if size.cx as f32 + 0.5 < 198.0 * s + margin {
        return None;
    }
    let right = size.cx as f32 - margin;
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
    let g = geometry(c, if c.dock_mode.is_mini() { 1.0 } else { m }, scale);
    let (x, y) = ((x as f32 - g.ox * scale) / g.k, (y as f32 - g.oy * scale) / g.k);
    match c.card_style {
        CardStyle::Horizontal => hit_horizontal(scaled_size(expanded_size(c), scale), scale, c.corner_radius, x, y),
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

fn hit_horizontal(size: SIZE, scale: f32, outer: f32, x: f32, y: f32) -> Option<ControlHit> {
    let contains = |r: RectF| {
        x >= r.left - 2.0 * scale
            && x < r.right + 2.0 * scale
            && y >= r.top - 2.0 * scale
            && y < r.bottom + 2.0 * scale
    };
    if favorite_rect(size, scale, outer).is_some_and(contains) {
        return Some(ControlHit::Favorite);
    }
    buttons(size, scale, outer).find_map(|(_, (button, r))| {
        contains(r).then_some(ControlHit::Playback(button))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MAX_CORNER_RADIUS;

    #[test]
    fn both_card_styles_use_concentric_scaled_cover_corners() {
        for (style, cover) in [(CardStyle::Horizontal, 72.0), (CardStyle::Portrait, portrait::COVER_SIZE)] {
            for outer in [0.0, 8.0, COVER_INSET, 18.0, MAX_CORNER_RADIUS] {
                for factor in [0.75, 1.0, 1.6] {
                    let c = Config { card_style: style, corner_radius: outer, card_scale: factor,
                        dock_mode: DockMode::Floating, ..Config::default() };
                    let s = effective_scale(&c, 120);
                    let g = geometry(&c, 1.0, s);
                    assert_eq!(g.r_top, outer);
                    assert_eq!(g.r_bottom, outer);
                    let inner = cover_radius(&c, cover) * s;
                    let center = COVER_INSET * s + inner;
                    assert!((center - outer.max(COVER_INSET) * s).abs() < 0.001);
                }
            }
        }
    }

    #[test]
    fn island_endpoints_use_independent_scales_and_fit_the_canvas() {
        for mode in [DockMode::Island, DockMode::IslandTop] {
            for dpi in [96, 120, 144] {
                for card_scale in [0.75, 1.0, 1.6] {
                    for island_scale in [0.75, 1.0, 1.25] {
                        let c = Config { dock_mode: mode, card_style: CardStyle::Portrait, island_width: 300,
                            card_scale, island_scale, ..Config::default() };
                        let s = effective_scale(&c, dpi);
                        let z = island_effective_scale(&c, dpi);
                        for (m, size) in [(0.0, scaled_size((300.0, PILL_HEIGHT), z)),
                                          (1.0, scaled_size((portrait::WIDTH, portrait::HEIGHT), s))] {
                            let r = card_rect(&c, m, s);
                            let canvas = physical_size(&c, s);
                            assert_eq!((r.right - r.left, r.bottom - r.top), (size.cx, size.cy));
                            assert!(r.left >= 0 && r.top >= 0 && r.right <= canvas.cx && r.bottom <= canvas.cy);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn short_taskbar_caps_only_the_folded_island() {
        let c = Config { dock_mode: DockMode::Island, card_scale: 1.6, island_scale: 1.25, ..Config::default() };
        let old = TASKBAR_HEIGHT.replace(30);
        let s = effective_scale(&c, 144);
        let folded = card_rect(&c, 0.0, s);
        let expanded = card_rect(&c, 1.0, s);
        TASKBAR_HEIGHT.set(old);
        assert_eq!(folded.bottom - folded.top, 30);
        assert_eq!(expanded.bottom - expanded.top, (c.height as f32 * 2.4).round() as i32);
    }

    #[test]
    fn right_controls_clear_the_largest_outer_arc() {
        let c = Config { dock_mode: DockMode::Floating, card_style: CardStyle::Horizontal,
            corner_radius: MAX_CORNER_RADIUS, ..Config::default() };
        for dpi in [96, 120, 144] {
            let s = effective_scale(&c, dpi);
            let size = scaled_size(expanded_size(&c), s);
            let favorite = favorite_rect(size, s, c.corner_radius);
            assert!(favorite.is_some());
            for area in favorite.into_iter().chain(buttons(size, s, c.corner_radius).map(|(_, (_, r))| r)) {
                let right = area.right.ceil() as i32 - 1;
                assert!(contains(&c, 1.0, s, right, area.top.floor() as i32));
                assert!(contains(&c, 1.0, s, right, area.bottom.ceil() as i32 - 1));
            }
        }
    }
}
