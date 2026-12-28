use super::animation::ActiveModule;
use super::card::{horizontal_progress_bounds, CONTROL_ORDER};
use super::{mini, portrait};
use super::surface::{check_dib_budget, rect, RectF, MAX_CARD_DIB_BYTES, MAX_DIB_EDGE};
use crate::config::{
    CardStyle, Config, DockMode, MIN_CARD_SCALE, MAX_CARD_SCALE, MIN_ISLAND_SCALE, MAX_ISLAND_SCALE,
    MIN_ISLAND_WIDTH, MAX_ISLAND_WIDTH, MIN_MINI_SCALE, MAX_MINI_SCALE, MIN_WIDTH, MAX_WIDTH,
    MIN_HEIGHT, MAX_HEIGHT,
};
use windows::Win32::Foundation::{POINT, RECT, SIZE};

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

fn strip_size(c: &Config) -> (f32, f32) {
    match mini::strip_content(c) {
        (true, true) => (264.0, 26.0),
        (true, false) => (256.0, 28.0),
        (false, true) => (136.0, 18.0),
        (false, false) => (144.0, 8.0),
    }
}

// Refreshed when the dock is positioned, including display and taskbar changes.
thread_local! {
    pub(crate) static TASKBAR_HEIGHT: std::cell::Cell<i32> = const { std::cell::Cell::new(i32::MAX) };
    pub(crate) static TASKBAR_TOP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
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

const MINI_GAP: f32 = 24.0;
const MUSIC_ZOOM: f32 = 1.10;

pub(super) fn module_bar_height(c: &Config) -> f32 {
    if c.toolbox_enabled() { 30.0 } else { 0.0 }
}

// Round the three extents once in client pixels. Docked modes keep their
// transparent margins for anchoring throughout the opening animation.
struct Levels {
    folded: SIZE,
    open: SIZE,
    deep: SIZE,
    canvas: SIZE,
    gap: i32,
}

fn levels(c: &Config, s: f32) -> Levels {
    let (w, h) = expanded_size(c);
    let bar = (module_bar_height(c) * s).round() as i32;
    let mut open = scaled_size((w, h), s);
    open.cy = open.cy.saturating_add(bar);
    let folded = match c.dock_mode {
        DockMode::Island | DockMode::IslandTop =>
            scaled_size((island_width(c), PILL_HEIGHT), island_pixels_per_dip(c, s / card_scale(c))),
        DockMode::MiniLeft | DockMode::MiniRight => scaled_size(mini_size(c), s),
        DockMode::Strip => scaled_size(strip_size(c), s),
        DockMode::Floating => open,
    };
    let gap = if c.dock_mode.is_mini() { (MINI_GAP * s).round() as i32 } else { 0 };
    // Reserve list rows and subtitle space only for the features that need
    // them. The compact music-only canvas still fits cover, clock and controls.
    let deep_bounds = if c.enable_lyrics {
        ((w * MUSIC_ZOOM).max(320.0), (h + 180.0).max(408.0))
    } else if c.toolbox_enabled() {
        ((w * MUSIC_ZOOM).max(320.0), (h + 180.0).max(340.0))
    } else {
        (w.max(280.0), (h + 64.0).max(280.0))
    };
    let mut deep = scaled_size(deep_bounds, s);
    deep.cy = deep.cy.saturating_add(bar);

    // Large user sizes at high DPI can already approach the DIB limit. Spend
    // only the remaining budget on L3; never silently shrink the configured L2.
    let pixels = (MAX_CARD_DIB_BYTES / 4) as i32;
    let min_width = open.cx.saturating_add(gap).max(folded.cx);
    deep.cy = deep.cy.min(MAX_DIB_EDGE).min(pixels / min_width.max(1)).max(open.cy);
    let max_width = MAX_DIB_EDGE.min(pixels / deep.cy.max(folded.cy).max(1));
    deep.cx = deep.cx.min(max_width - gap).max(open.cx);
    let width = deep.cx.saturating_add(gap).max(folded.cx);
    let canvas = SIZE { cx: width, cy: deep.cy.max(folded.cy) };
    Levels { folded, open, deep, canvas, gap }
}

pub(crate) fn physical_size(c: &Config, scale: f32) -> SIZE {
    levels(c, scale).canvas
}

// A floating card always starts at (0, 0). Reserve the larger canvas only
// during L3 and its transition, never a different DIB on every spring tick.
pub(super) fn frame_size(c: &Config, s: f32, depth: f32) -> SIZE {
    let sizes = levels(c, s);
    if c.dock_mode == DockMode::Floating && depth == 0.0 { sizes.open } else { sizes.canvas }
}

pub(super) fn deep_content_size(c: &Config, s: f32) -> (f32, f32) {
    let size = levels(c, s).deep;
    (size.cx as f32, size.cy as f32 - (module_bar_height(c) * s).round())
}

// x/y in existing Mini and Strip configs describe the old, smaller canvas.
// Add this offset on load and subtract it on save to keep L1 at the same pixel.
pub(crate) fn anchor_delta(c: &Config, s: f32) -> POINT {
    let (w, h) = expanded_size(c);
    let prior = match c.dock_mode {
        DockMode::MiniLeft | DockMode::MiniRight => scaled_size((w + MINI_GAP, h.max(mini_size(c).1)), s),
        DockMode::Strip => scaled_size((w, h), s),
        _ => return POINT::default(),
    };
    let r = card_rect(c, 0.0, s);
    let x = match c.dock_mode {
        DockMode::MiniLeft => 0,
        DockMode::MiniRight => prior.cx - r.right,
        _ => (prior.cx - (r.right - r.left)) / 2 - r.left,
    };
    POINT { x, y: (prior.cy - (r.bottom - r.top)) / 2 - r.top }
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

#[derive(Clone, Copy)]
pub(super) struct Geometry {
    pub(super) content: RectF,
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

pub(crate) fn card_rect(c: &Config, m: f32, s: f32) -> RECT {
    card_rect_at(c, m, 0.0, s)
}

pub(crate) fn card_rect_at(c: &Config, open_t: f32, deep_t: f32, s: f32) -> RECT {
    use DockMode::*;
    let Levels { folded, open, deep, canvas, gap } = levels(c, s);
    let extent = |a: i32, b: i32, d: i32| {
        lerp(a as f32, lerp(b as f32, d as f32, deep_t), open_t).round() as i32
    };
    let w = extent(folded.cx, open.cx, deep.cx);
    let h = extent(folded.cy, open.cy, deep.cy);
    let inset = (gap as f32 * open_t).round() as i32;
    let left = match c.dock_mode {
        IslandTop | Strip => (canvas.cx - w) / 2,
        MiniLeft => inset,
        MiniRight => canvas.cx - inset - w,
        Floating | Island => 0,
    };
    let top = match c.dock_mode {
        Island if !TASKBAR_TOP.get() => canvas.cy - h,
        Island | IslandTop | Floating => 0,
        Strip | MiniLeft | MiniRight => (canvas.cy - h) / 2,
    };
    RECT { left, top, right: left + w, bottom: top + h }
}

// Both draw and hit testing use these exact client-pixel slots. With music
// alone there are no slots, and the full plate is available to the content.
pub(super) fn module_tabs(c: &Config, card: RECT, s: f32) -> impl Iterator<Item = (ActiveModule, RectF)> + '_ {
    let modules = ActiveModule::ORDER.into_iter()
        .filter(move |module| c.toolbox_enabled() && module.enabled(c));
    let count_n = modules.clone().count();
    let count = count_n.max(1) as f32;
    let w = (card.right - card.left) as f32;
    let dense = count_n > 6 && w < 208.0 * s;
    let gap = if dense { 1.0 * s } else { 2.0 * s };
    let margin = if dense { 20.0 * s } else { 24.0 * s };
    let pitch = ((w - margin + gap) / count).min(58.0 * s);
    let mut x = card.left as f32 + (w - pitch * count + gap) * 0.5;
    let top = card.top as f32 + 6.0 * s;
    modules.map(move |module| {
        let left = x;
        x += pitch;
        (module, rect(left, top, x - gap, top + 22.0 * s))
    })
}

pub(super) fn content_rect(c: &Config, card: RECT, s: f32) -> RectF {
    let top = card.top as f32 + (module_bar_height(c) * s).round();
    rect(card.left as f32, top.min(card.bottom as f32), card.right as f32, card.bottom as f32)
}

fn plate_radius(c: &Config, card: RECT, open_t: f32, s: f32) -> f32 {
    use DockMode::*;
    let limit = (card.right - card.left).min(card.bottom - card.top) as f32 * 0.5 / s;
    let outer = match c.dock_mode {
        Island | IslandTop => lerp(PILL_HEIGHT * island_scale_ratio(c, s) * 0.5, c.corner_radius, open_t),
        Strip if open_t == 0.0 => limit,
        Strip => lerp(strip_size(c).1 * 0.5, c.corner_radius, open_t),
        _ => c.corner_radius,
    };
    outer.min(limit)
}

pub(super) fn geometry_at(c: &Config, open_t: f32, deep_t: f32, s: f32, peek: bool) -> Geometry {
    geometry(c, card_rect_at(c, open_t, deep_t, s), open_t, deep_t, s, peek)
}

pub(super) fn geometry(c: &Config, card: RECT, open_t: f32, deep_t: f32, s: f32, peek: bool) -> Geometry {
    use DockMode::*;
    let radius = plate_radius(c, card, open_t, s);
    let mut content = content_rect(c, card, s);
    if peek { content.top = card.top as f32; }
    let size = scaled_size(expanded_size(c), s);
    let (w, h) = (size.cx as f32, size.cy as f32);
    let k = lerp(1.0, MUSIC_ZOOM, deep_t)
        .min((content.right - content.left) / w)
        .min((content.bottom - content.top) / h);
    let dx = content.right - content.left - w * k;
    let dy = content.bottom - content.top - h * k;
    // Keep the folded edge while opening, then center the music in L3.
    let ax = match c.dock_mode {
        IslandTop | Strip => 0.5,
        MiniRight => 1.0 - 0.5 * open_t,
        _ => 0.5 * open_t,
    };
    let ay = match c.dock_mode {
        Island if !TASKBAR_TOP.get() => 1.0 - 0.5 * open_t,
        Island | IslandTop => 0.5 * open_t,
        _ => 0.5,
    };
    Geometry {
        content,
        r_top: if c.dock_mode == IslandTop { 0.0 } else { radius },
        r_bottom: radius,
        k,
        ox: (content.left + ax * dx) / s,
        oy: (content.top + ay * dy) / s,
    }
}

#[cfg(test)]
pub(super) fn contains(c: &Config, m: f32, s: f32, x: i32, y: i32) -> bool {
    contains_at(c, m, 0.0, s, x, y)
}

pub(crate) fn contains_at(c: &Config, m: f32, deep_t: f32, s: f32, x: i32, y: i32) -> bool {
    contains_card(c, card_rect_at(c, m, deep_t, s), m, s, x, y)
}

pub(crate) fn contains_card(c: &Config, r: RECT, m: f32, s: f32, x: i32, y: i32) -> bool {
    if x < r.left || x >= r.right || y < r.top || y >= r.bottom { return false; }
    let radius = plate_radius(c, r, m, s) * s;
    if c.dock_mode.is_mini() && m < 1.0 {
        let bounds = RectF::from(r);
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlHit {
    Playback(ControlButton),
    Favorite,
    Module(ActiveModule),
}

pub(super) fn progress_track(c: &Config, size: SIZE, s: f32) -> RectF {
    match c.card_style {
        CardStyle::Horizontal => {
            let (left, right) = horizontal_progress_bounds(c, size, s);
            let h = size.cy as f32;
            rect(left, h - 8.0 * s, right, h - 6.0 * s)
        }
        // Between artist and transport controls.
        CardStyle::Portrait => rect(12.0 * s, 242.0 * s, 180.0 * s, 244.0 * s),
    }
}

// L2 draws in local pixels through this exact transform. Hidden order buttons
// keep their original indices so the animation slots never shift.
pub(super) struct CompactMusic {
    pub(super) size: SIZE,
    pub(super) transform: (f32, f32, f32),
    pub(super) track: RectF,
    pub(super) favorite: Option<RectF>,
    slots: [Option<RectF>; 4],
    pad: f32,
}

impl CompactMusic {
    pub(super) fn new(c: &Config, g: &Geometry, s: f32) -> Self {
        let size = scaled_size(expanded_size(c), s);
        let mut slots = [None; 4];
        let favorite = match c.card_style {
            CardStyle::Horizontal => {
                for (i, (_, r)) in buttons(size, s, c.corner_radius) { slots[i] = Some(r); }
                favorite_rect(size, s, c.corner_radius)
            }
            CardStyle::Portrait => {
                for (i, (_, r)) in portrait::buttons(s) { slots[i] = Some(r); }
                Some(portrait::favorite(s))
            }
        };
        Self { size, transform: (g.k, g.ox * s, g.oy * s), slots, favorite,
            track: progress_track(c, size, s), pad: 2.0 * s }
    }

    pub(super) fn buttons(&self) -> impl Iterator<Item = (usize, (ControlButton, RectF))> + '_ {
        CONTROL_ORDER.into_iter().zip(self.slots).enumerate()
            .filter_map(|(i, (button, r))| Some((i, (button, r?))))
    }

    pub(super) fn hit_test(&self, x: i32, y: i32) -> Option<ControlHit> {
        let (k, ox, oy) = self.transform;
        let (x, y) = ((x as f32 - ox) / k, (y as f32 - oy) / k);
        let contains = |r: RectF| x >= r.left - self.pad && x < r.right + self.pad
            && y >= r.top - self.pad && y < r.bottom + self.pad;
        if self.favorite.is_some_and(contains) { return Some(ControlHit::Favorite); }
        self.buttons().find_map(|(_, (button, r))| contains(r).then_some(ControlHit::Playback(button)))
    }

    pub(super) fn progress_rect(&self, style: CardStyle, s: f32) -> RECT {
        // Only pad vertically. Leave the real, exclusive endpoints intact.
        let (above, below) = match style {
            CardStyle::Horizontal => (2.0, 4.0),
            CardStyle::Portrait => (5.0, 5.0),
        };
        let (k, ox, oy) = self.transform;
        let x = |v: f32| (ox + v * k).ceil() as i32;
        let y = |v: f32| (oy + v * k).ceil() as i32;
        RECT { left: x(self.track.left), right: x(self.track.right),
            top: y(self.track.top - above * s), bottom: y(self.track.bottom + below * s) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MAX_CORNER_RADIUS;
    use super::super::{CardManifest, ModuleView};

    #[test]
    fn compact_floating_window_matches_the_visible_plate_then_grows_once_for_depth() {
        for card_style in CardStyle::ALL {
            for dpi in [96, 120, 144, 192] {
                let mut c = Config { card_style, dock_mode: DockMode::Floating, enable_shelf: true, ..Default::default() };
                let s = effective_scale(&c, dpi);
                let r = card_rect(&c, 1., s);
                assert_eq!((r.left, r.top), (0, 0));
                assert_eq!(frame_size(&c, s, 0.), SIZE { cx: r.right, cy: r.bottom });
                assert!(r.bottom < physical_size(&c, s).cy);
                for depth in [0.001, 0.5, 1.] {
                    assert_eq!(frame_size(&c, s, depth), physical_size(&c, s));
                }
                for dock in [DockMode::Island, DockMode::IslandTop, DockMode::MiniLeft, DockMode::MiniRight, DockMode::Strip] {
                    c.dock_mode = dock;
                    assert_eq!(frame_size(&c, s, 0.), physical_size(&c, s));
                }
            }
        }
    }

    fn plan(c: &Config, dpi: u32, morph: f32, depth: f32, module: ActiveModule) -> CardManifest {
        CardManifest::sample(c, module, effective_scale(c, dpi), morph, depth, ModuleView::default())
    }

    #[test]
    fn tabs_match_enabled_modules_and_share_their_drawn_bounds() {
        use ActiveModule::*;
        for (enable_todo, enable_clipboard, enable_quota, expected) in [
            (false, false, false, vec![]), (true, false, false, vec![Music, Todo]),
            (false, true, false, vec![Music, Clipboard]), (true, true, false, vec![Music, Todo, Clipboard]),
            (false, false, true, vec![Music, Quota]), (true, false, true, vec![Music, Todo, Quota]),
            (false, true, true, vec![Music, Clipboard, Quota]), (true, true, true, vec![Music, Todo, Clipboard, Quota]),
        ] {
            for dock_mode in DockMode::ALL {
                let c = Config { dock_mode, enable_todo, enable_clipboard, enable_quota, enable_shelf: false, width: MIN_WIDTH,
                    corner_radius: MAX_CORNER_RADIUS, ..Default::default() };
                let s = effective_scale(&c, 120);
                let l2 = card_rect(&c, 1.0, s);
                let bar = if expected.is_empty() { 0 } else { 38 };
                assert_eq!(l2.bottom - l2.top, scaled_size(expanded_size(&c), s).cy + bar);
                for depth in [0.0, 0.5, 1.0] {
                    let card = card_rect_at(&c, 1.0, depth, s);
                    let content = content_rect(&c, card, s);
                    assert_eq!(content.top, (card.top + bar) as f32);
                    let tabs: Vec<_> = module_tabs(&c, card, s).collect();
                    assert_eq!(tabs.iter().map(|(item, _)| *item).collect::<Vec<_>>(), expected);
                    for (item, r) in tabs {
                        assert!(r.bottom <= content.top);
                        let x = ((r.left + r.right) * 0.5) as i32;
                        let y = ((r.top + r.bottom) * 0.5) as i32;
                        assert!(contains_at(&c, 1.0, depth, s, x, y));
                        assert!(matches!(plan(&c, 120, 1.0, depth, Music).control(x, y),
                            Some(ControlHit::Module(hit)) if hit == item));
                        assert!(plan(&c, 120, 0.0, 0.0, Music).control(x, y).is_none());
                    }
                }
                assert_eq!(Todo.resolve(&c), if enable_todo { Todo } else { Music });
                assert_eq!(Clipboard.resolve(&c), if enable_clipboard { Clipboard } else { Music });
                assert_eq!(Quota.resolve(&c), if enable_quota { Quota } else { Music });
            }
        }
    }

    #[test]
    fn six_tabs_fit_default_and_minimum_width_and_share_hit_bounds() {
        use ActiveModule::*;
        for bits in 0..16 {
            let c = Config { enable_shelf: bits & 8 != 0, enable_notifications: true, enable_quota: bits & 4 != 0,
                enable_todo: bits & 1 != 0, enable_clipboard: bits & 2 != 0, width: MIN_WIDTH,
                ..Default::default() };
            let s = effective_scale(&c, 120);
            let expected: Vec<_> = [Music, Todo, Clipboard, Quota, Notifications, Shelf].into_iter()
                .filter(|m| m.enabled(&c)).collect();
            for depth in [0.0, 1.0] {
                let card = card_rect_at(&c, 1.0, depth, s);
                let tabs: Vec<_> = module_tabs(&c, card, s).collect();
                assert_eq!(tabs.iter().map(|(m, _)| *m).collect::<Vec<_>>(), expected);
                for (module, area) in tabs {
                    assert!(area.right - area.left >= 23.0 * s);
                    let x = ((area.left + area.right) * 0.5) as i32;
                    let y = ((area.top + area.bottom) * 0.5) as i32;
                    assert!(matches!(plan(&c, 120, 1.0, depth, Music).control(x, y),
                        Some(ControlHit::Module(hit)) if hit == module));
                }
            }
        }
        let c = Config { enable_todo: true, enable_clipboard: true, enable_quota: true,
            enable_notifications: true, ..Default::default() };
        let card = plan(&c, 96, 1., 0., Shelf);
        assert_eq!(card.tabs.len(), 6);
        assert!(card.tabs.iter().all(|(_, r)| r.right - r.left >= 48.));
    }

    #[test]
    fn seven_tabs_fit_default_and_minimum_width_and_share_hit_bounds() {
        use ActiveModule::*;
        for style in [CardStyle::Horizontal, CardStyle::Portrait] {
            for width in [MIN_WIDTH, 336] {
                let c = Config { card_style: style, enable_todo: true, enable_clipboard: true,
                    enable_quota: true, enable_notifications: true, enable_shelf: true,
                    enable_mail: true, width, ..Default::default() };
                for dpi in [96, 120, 144, 192] {
                    let s = effective_scale(&c, dpi);
                    for depth in [0.0, 1.0] {
                        let card = card_rect_at(&c, 1.0, depth, s);
                        let tabs: Vec<_> = module_tabs(&c, card, s).collect();
                        assert_eq!(tabs.len(), 7);
                        assert_eq!(tabs.iter().map(|(m, _)| *m).collect::<Vec<_>>(),
                            vec![Music, Todo, Clipboard, Quota, Notifications, Shelf, Mail]);
                        for (module, area) in tabs {
                            assert!(area.right - area.left >= 20.0 * s);
                            let x = ((area.left + area.right) * 0.5) as i32;
                            let y = ((area.top + area.bottom) * 0.5) as i32;
                            assert!(matches!(plan(&c, dpi, 1.0, depth, Music).control(x, y),
                                Some(ControlHit::Module(hit)) if hit == module));
                        }
                    }
                }
                let off = Config { enable_mail: false, ..c };
                let s = effective_scale(&off, 96);
                assert_eq!(module_tabs(&off, card_rect_at(&off, 1.0, 0.0, s), s).count(), 6);
            }
        }
    }

    #[test]
    fn compact_music_targets_follow_zoom_and_do_not_bleed_into_other_modules() {
        use ActiveModule::*;
        for dock_mode in DockMode::ALL {
            let c = Config { dock_mode, enable_todo: true, enable_clipboard: true, ..Default::default() };
            let s = effective_scale(&c, 144);
            let size = scaled_size(expanded_size(&c), s);
            for d in [0.0, 0.25, 0.49] {
                let g = geometry_at(&c, 1.0, d, s, false);
                let music = plan(&c, 144, 1.0, d, Music);
                let Some(track) = music.progress else { panic!("missing track") };
                let painted = progress_track(&c, size, s);
                assert_eq!(track.left, (g.ox * s + g.k * painted.left).ceil() as i32);
                assert_eq!(track.right, (g.ox * s + g.k * painted.right).ceil() as i32);
                for (_, (button, r)) in buttons(size, s, c.corner_radius) {
                    let x = (g.ox * s + g.k * (r.left + r.right) * 0.5) as i32;
                    let y = (g.oy * s + g.k * (r.top + r.bottom) * 0.5) as i32;
                    assert_eq!(music.control(x, y), Some(ControlHit::Playback(button)));
                    for module in [Todo, Clipboard] {
                        let other = plan(&c, 144, 1.0, d, module);
                        assert!(other.control(x, y).is_none());
                        assert!(other.progress.is_none());
                    }
                }
            }
        }
    }

    #[test]
    fn all_three_levels_interpolate_monotonically_inside_one_canvas() {
        for dock_mode in DockMode::ALL {
            for card_style in CardStyle::ALL {
                for s in [0.75, 1.0, 1.125, 1.6, 2.4] {
                    let c = Config { dock_mode, card_style, enable_todo: true, ..Default::default() };
                    let canvas = physical_size(&c, s);
                    let extent = |r: RECT| (r.right - r.left, r.bottom - r.top);
                    let folded = card_rect(&c, 0.0, s);
                    let open = card_rect(&c, 1.0, s);
                    let deep = card_rect_at(&c, 1.0, 1.0, s);
                    assert!(extent(deep).0 > extent(open).0 && extent(deep).1 > extent(open).1);
                    let mut previous = folded;
                    for step in 1..=80 {
                        let m = (step as f32 / 40.0).min(1.0);
                        let d = (step as f32 / 40.0 - 1.0).max(0.0);
                        let r = card_rect_at(&c, m, d, s);
                        let (w, h) = extent(r);
                        let (pw, ph) = extent(previous);
                        let (tw, th) = extent(if step <= 40 { open } else { deep });
                        assert!((pw.min(tw)..=pw.max(tw)).contains(&w));
                        assert!((ph.min(th)..=ph.max(th)).contains(&h));
                        assert!(r.left >= 0 && r.top >= 0 && r.right <= canvas.cx && r.bottom <= canvas.cy);
                        let (x, y) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
                        assert!(contains_at(&c, m, d, s, x, y));
                        assert!(!contains_at(&c, m, d, s, r.right, y));
                        assert!(!contains_at(&c, m, d, s, x, r.bottom));
                        match dock_mode {
                            DockMode::Island => assert_eq!((r.left, r.bottom), (0, canvas.cy)),
                            DockMode::IslandTop => assert_eq!(r.top, 0),
                            DockMode::Floating => assert_eq!((r.left, r.top), (0, 0)),
                            _ => assert!((r.top + r.bottom - canvas.cy).abs() <= 1),
                        }
                        previous = r;
                    }
                }
            }
        }
    }

    #[test]
    fn larger_canvas_preserves_saved_folded_positions() {
        for dock_mode in [DockMode::MiniLeft, DockMode::MiniRight, DockMode::Strip] {
            let c = Config { dock_mode, enable_clipboard: true, ..Default::default() };
            for s in [0.75, 1.0, 1.125, 2.4] {
                let r = card_rect(&c, 0.0, s);
                let delta = anchor_delta(&c, s);
                let prev = if dock_mode.is_mini() { (360.0, 100.0) } else { (336.0, 96.0) };
                let old = scaled_size(prev, s);
                assert_eq!(r.top + delta.y, (old.cy - (r.bottom - r.top)) / 2);
                match dock_mode {
                    DockMode::MiniLeft => assert_eq!(r.left + delta.x, 0),
                    DockMode::MiniRight => assert_eq!(r.right + delta.x, old.cx),
                    _ => assert_eq!(r.left + delta.x, (old.cx - (r.right - r.left)) / 2),
                }
            }
        }
    }

    #[test]
    fn high_dpi_l3_respects_dib_budget_without_shrinking_l2() {
        let c = Config { card_scale: MAX_CARD_SCALE, card_style: CardStyle::Portrait,
            enable_clipboard: true, ..Default::default() };
        let s = effective_scale(&c, 240);
        let open = card_rect(&c, 1.0, s);
        let deep = card_rect_at(&c, 1.0, 1.0, s);
        assert!(card_size_within_budget(&c, 240));
        assert_eq!((open.right, open.bottom), (768, 1304));
        assert!(deep.right >= open.right && deep.bottom > open.bottom);
    }

    #[test]
    fn strip_combinations_share_one_center_and_interpolate_the_actual_capsule() {
        for (strip_lyrics, strip_spectrum, w, h) in [
            (false, false, 144., 8.), (false, true, 136., 18.),
            (true, false, 256., 28.), (true, true, 264., 26.),
        ] {
            let c = Config { dock_mode: DockMode::Strip, strip_lyrics, strip_spectrum,
                enable_lyrics: true, ..Default::default() };
            for s in [1., 1.5, 2.] {
                let canvas = physical_size(&c, s);
                for t in [0., 0.5, 1.] {
                    let r = card_rect(&c, t, s);
                    if t == 0. {
                        assert_eq!((r.right - r.left, r.bottom - r.top), ((w * s) as i32, (h * s) as i32));
                    }
                    assert!((r.left + r.right - canvas.cx).abs() <= 1);
                    assert!((r.top + r.bottom - canvas.cy).abs() <= 1);
                    assert_eq!(plate_radius(&c, r, t, s), lerp(h * 0.5, c.corner_radius, t));
                }
            }
        }
    }

    #[test]
    fn strip_centers_its_visible_capsule_independently_of_the_clear_canvas() {
        for card_style in [CardStyle::Horizontal, CardStyle::Portrait] {
            let c = Config { dock_mode: DockMode::Strip, card_style, enable_shelf: false, corner_radius: 0.0, ..Default::default() };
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
                let open = scaled_size(expanded_size(&c), s);
                assert_eq!((full.right - full.left, full.bottom - full.top), (open.cx, open.cy));
                assert!((full.left + full.right - canvas.cx).abs() <= 1);
                assert!((full.top + full.bottom - canvas.cy).abs() <= 1);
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
                    let g = geometry_at(&c, 1.0, 0.0, s, false);
                    let size = scaled_size(expanded_size(&c), s);
                    let (left, right) = match card_style {
                        CardStyle::Horizontal => horizontal_progress_bounds(&c, size, s),
                        CardStyle::Portrait => (12.0 * s, 180.0 * s),
                    };
                    let music = plan(&c, dpi, 1.0, 0.0, ActiveModule::Music);
                    let Some(r) = music.progress else { panic!("missing seek target") };
                    assert_eq!(r.left, (g.ox * s + left).ceil() as i32);
                    assert_eq!(r.right, (g.ox * s + right).ceil() as i32);
                    for x in r.left..r.right {
                        assert!(music.control(x, r.top).is_none());
                        assert!(music.control(x, r.bottom - 1).is_none());
                    }
                    assert!(plan(&c, dpi, 0.0, 0.0, ActiveModule::Music).progress.is_none());
                }
                c.progress_enabled = false;
                assert!(plan(&c, 96, 1.0, 0.0, ActiveModule::Music).progress.is_none());
            }
        }
    }

    #[test]
    fn narrow_transport_controls_are_separate_and_clear_the_cover() {
        for width in [MIN_WIDTH, 208, 280, 336] {
            let c = Config { width, enable_shelf: false, ..Default::default() };
            let size = scaled_size(expanded_size(&c), 1.0);
            let mut previous_right = 84.0;
            for (_, (button, r)) in buttons(size, 1.0, c.corner_radius) {
                assert!(r.left >= previous_right + 3.99);
                previous_right = r.right;
                let x = ((r.left + r.right) * 0.5) as i32;
                let y = ((r.top + r.bottom) * 0.5) as i32;
                assert!(matches!(plan(&c, 96, 1.0, 0.0, ActiveModule::Music).control(x, y), Some(ControlHit::Playback(b)) if b == button));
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
                    let g = geometry_at(&c, 1.0, 0.0, s, false);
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
                        let c = Config { dock_mode: mode, card_style: CardStyle::Portrait, island_width: 300, enable_shelf: false,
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
        let c = Config { dock_mode: DockMode::Island, card_scale: 1.6, enable_shelf: false, island_scale: 1.25, ..Config::default() };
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
        let c = Config { dock_mode: DockMode::Floating, card_style: CardStyle::Horizontal, enable_shelf: false,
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
