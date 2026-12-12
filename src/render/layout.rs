use super::card::{horizontal_progress_bounds, CONTROL_ORDER};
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
pub(super) const ISLAND_COVER: f32 = 26.0;
pub(super) const ISLAND_INSET: f32 = (PILL_HEIGHT - ISLAND_COVER) * 0.5;
pub(super) const ISLAND_TEXT_GAP: f32 = 9.0;
pub(super) const ISLAND_METER_INSET: f32 = 20.0;
const STRIP_SIZE: (f32, f32) = (144.0, 8.0);
const TOOL_SIDE: f32 = 24.0;

pub(super) fn island_tool_space(c: &Config) -> f32 {
    if c.toolbox_enabled() { TOOL_SIDE + 2.0 } else { 0.0 }
}

pub(super) fn island_text_width(c: &Config, has_media: bool) -> f32 {
    let left = ISLAND_INSET + ISLAND_COVER + ISLAND_TEXT_GAP;
    let right = if has_media { ISLAND_METER_INSET + 7.0 + 8.0 } else { 14.0 };
    island_width(c) - left - right - island_tool_space(c)
}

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
        DockMode::Floating | DockMode::Strip => (w, h),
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
        Strip => {
            let (sw, sh) = STRIP_SIZE;
            rect((w - sw) * 0.5, (h - sh) * 0.5, (w + sw) * 0.5, (h + sh) * 0.5)
        }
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
        IslandTop | Strip => card.left + (cw - w * k) * 0.5,
        MiniRight => card.right - w * k,
        Floating | Island | MiniLeft => card.left,
    };
    let oy = match c.dock_mode {
        Island => card.bottom - h * k,
        IslandTop => 0.0,
        Floating | Strip | MiniLeft | MiniRight => (card.top + card.bottom - h * k) * 0.5,
    };
    let outer = match c.dock_mode {
        Island | IslandTop => lerp(pill_h * 0.5, c.corner_radius, m),
        Strip => lerp(STRIP_SIZE.1 * 0.5, c.corner_radius, m),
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
    if c.dock_mode == DockMode::Strip && m == 0.0 {
        // Round the extent once; the transparent canvas must not affect docking.
        let canvas = physical_size(c, s);
        let size = scaled_size(STRIP_SIZE, s);
        let left = (canvas.cx - size.cx) / 2;
        let top = (canvas.cy - size.cy) / 2;
        return RECT { left, top, right: left + size.cx, bottom: top + size.cy };
    }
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
    let max_radius = (r.right - r.left).min(r.bottom - r.top) as f32 * 0.5;
    let radius = if c.dock_mode == DockMode::Strip && m == 0.0 {
        max_radius
    } else {
        (geometry(c, m, s).r_bottom * s).min(max_radius)
    };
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
    // Keep all three transport targets clear of the cover on narrow custom cards.
    let pitch = (38.0 * s).min((right - 88.0 * s) / 3.0);
    let side = (32.0 * s).min(pitch - 4.0 * s);
    let cy = h - 29.0 * s;
    let area = move |i: f32| {
        let x = right - side - (3.0 - i) * pitch;
        rect(x, cy - side * 0.5, x + side, cy + side * 0.5)
    };
    CONTROL_ORDER.into_iter().enumerate()
        .map(move |(i, button)| (i, (button, area(i as f32))))
        .filter(move |(_, (button, area))| {
            // Reserve the spectrum and its clearance on custom narrow cards.
            *button != ControlButton::Order || area.left + 0.5 >= 178.0 * s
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
    Toolbox,
}

// Both drawing and picking use the same client-pixel square. On the full card
// the badge sits on the artwork, never in the transport or seek lanes.
pub(super) fn toolbox_rect(c: &Config, m: f32, s: f32) -> Option<RectF> {
    if !c.toolbox_enabled() { return None; }
    let (right, top, scale) = if m < 0.30 && matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop) {
        let plate = card_rect(c, m, s);
        let z = s * island_scale_ratio(c, s);
        (plate.right as f32 - 10.0 * z, (plate.top as f32 + plate.bottom as f32 - TOOL_SIDE * z) * 0.5, z)
    } else if m > 0.60 {
        let g = geometry(c, if c.dock_mode.is_mini() { 1.0 } else { m }, s);
        let cover = if c.card_style == CardStyle::Portrait { portrait::COVER_SIZE } else { 72.0 };
        let z = g.k * s;
        (g.ox * s + (COVER_INSET + cover - 4.0) * z, g.oy * s + (COVER_INSET + 4.0) * z, z)
    } else {
        return None;
    };
    let side = TOOL_SIDE * scale;
    Some(rect(right - side, top, right, top + side))
}

pub(crate) fn over_toolbox(c: &Config, m: f32, s: f32, x: i32, y: i32) -> bool {
    if m > 0.15 && m < 0.90 { return false; }
    let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
    toolbox_rect(c, m, s).is_some_and(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
}

pub(super) fn progress_track(c: &Config, size: SIZE, s: f32) -> RectF {
    match c.card_style {
        CardStyle::Horizontal => {
            let (left, right) = horizontal_progress_bounds(c, size, s);
            let h = size.cy as f32;
            rect(left, h - 8.0 * s, right, h - 6.0 * s)
        }
        // Matches portrait::draw_progress, between artist and transport controls.
        CardStyle::Portrait => rect(12.0 * s, 242.0 * s, 180.0 * s, 244.0 * s),
    }
}

// Client pixels, right/bottom exclusive. Only pad vertically: seeking must use
// the actual painted endpoints, including the inset for a large corner radius.
pub(crate) fn progress_rect(c: &Config, dpi: u32, m: f32) -> Option<RECT> {
    if !c.progress_enabled || m < 0.90 {
        return None;
    }
    let s = effective_scale(c, dpi);
    let g = geometry(c, if c.dock_mode.is_mini() { 1.0 } else { m }, s);
    let track = progress_track(c, scaled_size(expanded_size(c), s), s);
    let (above, below) = match c.card_style {
        CardStyle::Horizontal => (2.0, 4.0), // clear the buttons' 2 DIP hit slop
        CardStyle::Portrait => (5.0, 5.0),
    };
    let x = |v: f32| (g.ox * s + v * g.k).ceil() as i32;
    let y = |v: f32| (g.oy * s + v * g.k).ceil() as i32;
    Some(RECT {
        left: x(track.left),
        right: x(track.right),
        top: y(track.top - above * s),
        bottom: y(track.bottom + below * s),
    })
}

pub(crate) fn hit_test(c: &Config, dpi: u32, m: f32, x: i32, y: i32) -> Option<ControlHit> {
    let scale = effective_scale(c, dpi);
    if over_toolbox(c, m, scale, x, y) {
        return Some(ControlHit::Toolbox);
    }
    if m < 0.90 {
        return None;
    }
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
    fn toolbox_is_opt_in_and_never_moves_a_card_or_steals_a_seek() {
        for dock_mode in DockMode::ALL {
            for card_style in CardStyle::ALL {
                let mut c = Config { dock_mode, card_style, bg_alpha: 0, width: MIN_WIDTH,
                    island_width: MIN_ISLAND_WIDTH, card_scale: 0.75, island_scale: 1.25,
                    corner_radius: MAX_CORNER_RADIUS, ..Config::default() };
                for dpi in [96, 120, 144, 192] {
                    let s = effective_scale(&c, dpi);
                    for m in [0.0, 1.0] {
                        c.enable_todo = false;
                        c.enable_clipboard = false;
                        let bounds = card_rect(&c, m, s);
                        let track = progress_rect(&c, dpi, m);
                        assert!(toolbox_rect(&c, m, s).is_none());
                        assert_eq!(island_text_width(&c, true), 101.0);
                        assert_eq!(island_text_width(&c, false), 122.0);
                        for (todo, clips) in [(true, false), (false, true), (true, true)] {
                            c.enable_todo = todo;
                            c.enable_clipboard = clips;
                            assert_eq!(card_rect(&c, m, s), bounds);
                            assert_eq!(progress_rect(&c, dpi, m), track);
                            let r = toolbox_rect(&c, m, s);
                            if m == 0.0 && !matches!(dock_mode, DockMode::Island | DockMode::IslandTop) {
                                assert!(r.is_none());
                                continue;
                            }
                            let Some(r) = r else { panic!("missing toolbox") };
                            let x = ((r.left + r.right) * 0.5) as i32;
                            let y = ((r.top + r.bottom) * 0.5) as i32;
                            assert!(contains(&c, m, s, x, y));
                            assert!(matches!(hit_test(&c, dpi, m, x, y), Some(ControlHit::Toolbox)));
                            assert!(!over_toolbox(&c, m, s, r.right.ceil() as i32, y));
                            assert!(track.is_none_or(|bar| r.bottom <= bar.top as f32));
                            c.enable_todo = false;
                            c.enable_clipboard = false;
                            assert!(!matches!(hit_test(&c, dpi, m, x, y), Some(ControlHit::Toolbox)));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn strip_centers_its_visible_capsule_independently_of_the_clear_canvas() {
        for card_style in [CardStyle::Horizontal, CardStyle::Portrait] {
            let c = Config { dock_mode: DockMode::Strip, card_style, corner_radius: 0.0, ..Default::default() };
            for s in [0.75, 1.0, 1.125, 1.6, 2.4] {
                let r = card_rect(&c, 0.0, s);
                let canvas = physical_size(&c, s);
                assert_eq!(r.right - r.left, (144.0 * s).round() as i32);
                assert_eq!(r.bottom - r.top, (8.0 * s).round() as i32);
                assert!((r.left + r.right - canvas.cx).abs() <= 1);
                assert!((r.top + r.bottom - canvas.cy).abs() <= 1);
                let cy = (r.top + r.bottom) / 2;
                assert!(contains(&c, 0.0, s, r.left, cy));
                assert!(contains(&c, 0.0, s, r.right - 1, cy));
                assert!(!contains(&c, 0.0, s, r.left, r.top));
                assert!(!contains(&c, 0.0, s, r.right, cy));
                let full = card_rect(&c, 1.0, s);
                assert_eq!((full.left, full.top, full.right, full.bottom), (0, 0, canvas.cx, canvas.cy));
            }
        }
    }

    #[test]
    fn seek_tracks_painted_endpoints_without_stealing_transport_hits() {
        for card_style in [CardStyle::Horizontal, CardStyle::Portrait] {
            for dock_mode in [DockMode::Floating, DockMode::MiniLeft, DockMode::IslandTop, DockMode::Strip] {
                let mut c = Config { card_style, dock_mode, island_width: 300, corner_radius: MAX_CORNER_RADIUS,
                    progress_enabled: true, ..Default::default() };
                for dpi in [96, 120, 144] {
                    let s = effective_scale(&c, dpi);
                    let g = geometry(&c, 1.0, s);
                    let size = scaled_size(expanded_size(&c), s);
                    let (left, right) = match card_style {
                        CardStyle::Horizontal => horizontal_progress_bounds(&c, size, s),
                        CardStyle::Portrait => (12.0 * s, 180.0 * s),
                    };
                    let Some(r) = progress_rect(&c, dpi, 1.0) else { panic!("missing seek target") };
                    assert_eq!(r.left, (g.ox * s + left).ceil() as i32);
                    assert_eq!(r.right, (g.ox * s + right).ceil() as i32);
                    for x in r.left..r.right {
                        assert!(hit_test(&c, dpi, 1.0, x, r.top).is_none());
                        assert!(hit_test(&c, dpi, 1.0, x, r.bottom - 1).is_none());
                    }
                    assert!(progress_rect(&c, dpi, 0.0).is_none());
                }
                c.progress_enabled = false;
                assert!(progress_rect(&c, 96, 1.0).is_none());
            }
        }
    }

    #[test]
    fn narrow_transport_controls_are_separate_and_clear_the_cover() {
        for width in [MIN_WIDTH, 208, 280, 336] {
            let c = Config { width, ..Default::default() };
            let size = physical_size(&c, 1.0);
            let mut previous_right = 84.0;
            for (_, (button, r)) in buttons(size, 1.0, c.corner_radius) {
                assert!(r.left >= previous_right + 3.99);
                previous_right = r.right;
                let x = ((r.left + r.right) * 0.5) as i32;
                let y = ((r.top + r.bottom) * 0.5) as i32;
                assert!(matches!(hit_test(&c, 96, 1.0, x, y), Some(ControlHit::Playback(b)) if b == button));
            }
        }
    }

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
