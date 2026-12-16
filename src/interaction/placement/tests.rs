use super::*;
use super::super::{CardPress, DragTarget, Release};
use crate::config::MAX_CARD_SCALE;
use std::time::Duration;

#[test]
fn saved_dpi_seeds_the_monitor_for_floating_and_both_mini_edges() {
    for work in [
        RECT { left: 1920, top: 0, right: 3840, bottom: 1080 },
        RECT { left: -1920, top: -1080, right: 0, bottom: 0 },
    ] {
        let monitor = MONITORINFO { rcMonitor: work, rcWork: work, ..Default::default() };
        let dpi = 192;
        for edge in [None, Some(DockMode::MiniLeft), Some(DockMode::MiniRight)] {
            let mut c = config::Config { edge_snap_enabled: edge.is_some(), dock_mode: DockMode::Floating,
                ..Default::default() };
            assert!(startup_monitor_point(&c).is_none());
            let s = render::effective_scale(&c, dpi);
            let r = render::card_rect(&c, 1.0, s);
            let width = r.right - r.left;
            let x = match edge {
                Some(DockMode::MiniLeft) => work.left,
                Some(DockMode::MiniRight) => work.right - width,
                _ => work.left + 100,
            };
            let visible = RECT { left: x, right: x + width, top: work.top + 10,
                bottom: work.top + 10 + r.bottom - r.top };
            place_drop(&mut c, visible, &monitor, dpi, 1.0, 0.0, Instant::now());
            assert_eq!(c.dock_mode, edge.unwrap_or(DockMode::Floating));
            let Some(seed) = startup_monitor_point(&c) else { panic!("missing monitor seed") };
            assert!(work.left <= seed.x && seed.x < work.right && work.top <= seed.y && seed.y < work.bottom);
        }
    }
}

#[test]
fn drop_rejects_only_the_snap_that_would_exceed_the_target_bitmap_budget() {
    let work = RECT { left: -3840, top: 0, right: 0, bottom: 2160 };
    let monitor = MONITORINFO { rcMonitor: work, rcWork: work, ..Default::default() };
    for (dpi, expected) in [(192, DockMode::Floating), (144, DockMode::MiniRight)] {
        let mut c = config::Config { width: 1200, height: 400, enable_shelf: true, edge_snap_enabled: true,
            dock_mode: DockMode::Floating, ..Default::default() };
        assert!(render::card_size_within_budget(&c, dpi));
        let visible = RECT { left: -2400, top: 200, right: 0, bottom: 1060 };
        place_drop(&mut c, visible, &monitor, dpi, 1.0, 0.0, Instant::now());
        assert_eq!(c.dock_mode, expected);
        assert!(render::card_size_within_budget(&c, dpi));
        assert_eq!(c.display_anchor_dpi, Some(dpi));
    }
}

#[test]
fn right_mini_reanchors_after_changing_the_expanded_width() {
    let work = RECT { left: -1920, top: -1080, right: 0, bottom: 0 };
    let mut c = config::Config { dock_mode: DockMode::MiniRight, display_anchor_dpi: Some(144),
        ..Default::default() };
    save_mini_anchor(&mut c, -800, work, 144);
    c.width = 640;
    let y = saved_origin(&c, 144).y;
    save_mini_anchor(&mut c, y, work, 144);
    assert!(startup_monitor_point(&c).is_some_and(|p| p.x < 0 && p.x >= work.left && p.y < 0));
}

#[test]
fn taskbar_island_expands_inward_and_keeps_the_known_folded_anchor() {
    let c = config::Config { dock_mode: DockMode::Island, ..Default::default() };
    let screen = RECT { left: -1920, top: -120, right: 0, bottom: 960 };
    let top = RECT { bottom: -72, ..screen };
    let bottom = RECT { top: 912, ..screen };
    let side = RECT { right: -1872, ..screen };
    for (tray, work, expected) in [
        (top, RECT { top: -72, ..screen }, (true, -120, -72)),
        (bottom, RECT { bottom: 912, ..screen }, (false, 912, 960)),
        (side, RECT { left: -1872, ..screen }, (false, 912, 960)),
    ] {
        let band = taskbar_band(screen, work, Some(tray), 48);
        assert_eq!(band, expected);
        let height = render::TASKBAR_HEIGHT.get();
        let at_top = render::TASKBAR_TOP.get();
        let y = taskbar_island_y(&c, 96, band);
        let s = render::effective_scale(&c, 96);
        let folded = render::card_rect(&c, 0.0, s);
        let deep = render::card_rect_at(&c, 1.0, 1.0, s);
        render::TASKBAR_HEIGHT.set(height);
        render::TASKBAR_TOP.set(at_top);
        assert_eq!(y + folded.top, expected.1 + 6);
        assert!(y + deep.top >= screen.top && y + deep.bottom <= screen.bottom);
        if band.0 { assert_eq!(folded.top, deep.top); }
        else { assert_eq!(folded.bottom, deep.bottom); }
    }
}

#[test]
fn expanded_islands_only_slide_even_after_a_vertical_or_large_drag() {
    let work = RECT { left: -1920, top: -144, right: 0, bottom: 900 };
    let monitor = MONITORINFO { rcWork: work, rcMonitor: work, ..Default::default() };
    for dock_mode in [DockMode::Island, DockMode::IslandTop] {
        let mut c = config::Config { dock_mode, enable_todo: true, ..Default::default() };
        for depth in [0.0, 1.0] {
            let (base, lo, hi) = island_axis(&c, &monitor, 1.0, 1.0, depth);
            let window = RECT { left: -1120, top: if dock_mode == DockMode::IslandTop { work.top } else { 320 },
                ..Default::default() };
            c.island_offset_x = window.left - base;
            let card = render::CardManifest::sample(&c, render::ActiveModule::Music,
                1.0, 1.0, depth, Default::default());
            let press = CardPress::new(&c, 96, window, POINT { x: 48, y: 56 }, 1.0, card.bounds);
            let DragTarget::Island { top, offset } = press.target else { panic!("island detached") };
            assert_eq!(top, window.top);
            for (dx, dy) in [(4, 0), (0, 4), (-5, 100), (4000, 600), (-4000, -600)] {
                let cursor = POINT { x: press.origin.x + dx, y: press.origin.y + dy };
                assert_eq!(press.release(press.dragged(cursor, SIZE { cx: 3, cy: 3 }, false)), Release::Drop);
                let (x, saved) = island_drag(&c, &monitor, 96, offset, dx, 1.0, depth);
                assert_eq!(x, (window.left + dx).clamp(lo, hi));
                assert_eq!((base + saved).clamp(lo, hi), x);
                if dx == 0 { assert_eq!(saved, offset); }
            }
        }
    }
}

#[test]
fn expanded_edge_fit_is_not_saved_as_a_pill_move() {
    let work = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
    let monitor = MONITORINFO { rcWork: work, rcMonitor: work, ..Default::default() };
    for dock_mode in [DockMode::Island, DockMode::IslandTop] {
        let c = config::Config { dock_mode, ..Default::default() };
        let s = render::effective_scale(&c, 144);
        let (base, _, pill_max) = island_axis(&c, &monitor, s, 0.0, 0.0);
        let (_, _, card_max) = island_axis(&c, &monitor, s, 1.0, 1.0);
        assert!(pill_max > card_max);
        let offset = saved_axis(pill_max - base, 0, pill_max - base, 144);
        let (x, saved) = island_drag(&c, &monitor, 144, offset, 0, 1.0, 1.0);
        assert_eq!((x, saved), (card_max, offset));
        let (_, nudged) = island_drag(&c, &monitor, 144, offset, -6, 1.0, 1.0);
        assert!(physical(nudged, 144).abs_diff(pill_max - base - 6) <= 1);
    }
}

#[test]
fn release_alone_snaps_or_tears_off_and_landing_uses_visible_pixels() {
    let work = RECT { left: -1920, top: -40, right: 0, bottom: 1040 };
    let monitor = MONITORINFO { rcWork: work, rcMonitor: work, ..Default::default() };
    let now = Instant::now();
    for dock_mode in [DockMode::MiniLeft, DockMode::MiniRight] {
        let mut c = config::Config { dock_mode, ..Default::default() };
        let mini = RECT { left: -1050, top: 240, right: -1018, bottom: 340 };
        let Some(drop) = place_drop(&mut c, mini, &monitor, 96, 0.0, 0.0, now) else {
            panic!("missing tear-off")
        };
        assert!(drop.opening());
        assert_eq!(c.dock_mode, DockMode::Floating);
        assert_eq!(drop.point(now, 0.0), (drop.from, false));
        assert_eq!(drop.point(now + Duration::from_millis(380), 1.0), (drop.to, true));
        let card = RECT { left: -340, top: 120, right: -4, bottom: 216 };
        let Some(drop) = place_drop(&mut c, card, &monitor, 96, 1.0, 0.0, now) else {
            panic!("missing right edge snap")
        };
        assert_eq!(c.dock_mode, DockMode::MiniRight);
        assert_eq!(drop.point(now, 1.0), (drop.from, false));
        let folded = render::card_rect(&c, 0.0, 1.0);
        let (to, done) = drop.point(now + Duration::from_millis(370), 0.0);
        assert!(done);
        assert_eq!(to.x + folded.right - folded.left, work.right);
    }
}

#[test]
fn interrupted_tear_off_uses_relative_geometry_not_elapsed_time() {
    let work = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
    let monitor = MONITORINFO { rcWork: work, rcMonitor: work, ..Default::default() };
    let now = Instant::now();
    let mut c = config::Config { dock_mode: DockMode::MiniRight, ..Default::default() };
    let visible = RECT { left: 650, top: 280, right: 760, bottom: 380 };
    let Some(drop) = place_drop(&mut c, visible, &monitor, 96, 0.25, 0.0, now) else {
        panic!("missing tear-off")
    };
    assert_eq!(drop.point(now, 0.25), (drop.from, false));
    let (half, done) = drop.point(now + Duration::from_secs(5), 0.625);
    assert!(!done);
    assert!((2 * half.x - drop.from.x - drop.to.x).abs() <= 1);
    assert_eq!(drop.point(now + Duration::from_millis(201), 1.0), (drop.to, true));
}

#[test]
fn snapping_from_l3_tracks_the_painted_edge_and_center_during_overlap() {
    use super::super::landing_origin;
    let work = RECT { left: -1920, top: 0, right: 0, bottom: 1080 };
    let monitor = MONITORINFO { rcWork: work, rcMonitor: work, ..Default::default() };
    let now = Instant::now();
    for right in [false, true] {
        let mut c = config::Config { dock_mode: DockMode::Floating, enable_todo: true, ..Default::default() };
        let plate = render::card_rect_at(&c, 1.0, 1.0, 1.0);
        let x = if right { work.right - plate.right } else { work.left };
        let visible = RECT { left: x, top: 300, right: x + plate.right, bottom: 300 + plate.bottom };
        LANDING.set(place_drop(&mut c, visible, &monitor, 96, 1.0, 1.0, now));
        for (m, d) in [(1.0, 1.0), (1.0, 0.7), (0.95, 0.2), (0.4, 0.04), (0.0, 0.0)] {
            let Some(p) = landing_origin(&c, 1.0, m, d, now) else { panic!("landing ended early") };
            let r = render::card_rect_at(&c, m, d, 1.0);
            let dx = if right { p.x + r.right - work.right } else { p.x + r.left - work.left };
            assert!(dx.abs() <= 1);
            let dy = 2 * p.y + r.bottom + r.top - visible.top - visible.bottom;
            assert!(dy.abs() <= 3);
            assert_eq!(LANDING.get().is_none(), m == 0.0);
        }
    }
}

#[test]
fn temporary_deep_fit_returns_to_saved_l2_anchor() {
    let work = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
    let c = config::Config { dock_mode: DockMode::Floating, x: 1584, y: 954, ..Default::default() };
    let saved = saved_origin(&c, 96);
    for d in [0.0, 0.4, 1.0, 0.4, 0.0] {
        let p = dock_origin(&c, 1.0, work, saved, 1.0, d);
        let r = render::card_rect_at(&c, 1.0, d, 1.0);
        assert_eq!((p.x + r.right, p.y + r.bottom), (work.right, work.bottom));
        if d == 0.0 { assert_eq!(p, saved); }
    }
}

#[test]
fn mini_settings_avoid_both_the_preview_and_docking_page() {
    let work = RECT { left: -2560, top: -144, right: 0, bottom: 1296 };
    for dock_mode in [DockMode::MiniLeft, DockMode::MiniRight] {
        for y in [-300, 300, 960] {
            let c = config::Config { dock_mode, y, enable_todo: true, ..Default::default() };
            let area = mini_preview_rect(&c, 144, work, 0.0);
            let size = SIZE { cx: 1140, cy: 750 };
            let stale = POINT { x: if dock_mode == DockMode::MiniLeft { work.left + 66 } else { -1206 },
                y: area.top };
            for saved in [None, Some(stale)] {
                let p = settings_origin(area, work, size, 144, saved);
                for m in [0.0, 1.0] {
                    let origin = dock_origin(&c, 1.5, work, saved_origin(&c, 144), m, 0.0);
                    let plate = render::card_rect(&c, m, 1.5);
                    assert!(p.x >= origin.x + plate.right || p.x + size.cx <= origin.x + plate.left
                        || p.y >= origin.y + plate.bottom || p.y + size.cy <= origin.y + plate.top);
                }
            }
        }
    }
}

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
                        let anchor = dock_origin(&c, s, work, saved, 0.0, 0.0);
                        assert_eq!((drag.x, drag.y), (anchor.x, anchor.y));
                        assert_eq!(if left { anchor.x + r.left } else { anchor.x + r.right },
                            if left { work.left } else { work.right });
                        assert_eq!(if top { anchor.y + r.top } else { anchor.y + r.bottom },
                            if top { work.top } else { work.bottom });
                        assert!(if top { anchor.y < work.top } else { anchor.y + canvas.cy > work.bottom });

                        let mut previous = anchor;
                        for frame in 1..=20 {
                            let m = frame as f32 / 20.0;
                            let p = dock_origin(&c, s, work, saved, m, 0.0);
                            let visible = render::card_rect(&c, m, s);
                            assert!(p.x + visible.left >= work.left && p.x + visible.right <= work.right);
                            assert!(p.y + visible.top >= work.top && p.y + visible.bottom <= work.bottom);
                            assert!(p.y.abs_diff(previous.y) <= (canvas.cy / 20 + 2) as u32);
                            previous = p;
                        }
                        let closed = dock_origin(&c, s, work, saved, 0.0, 0.0);
                        assert_eq!((closed.x, closed.y), (anchor.x, anchor.y));
                    }
                }
            }
        }
    }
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
                    let folded = dock_origin(&c, s, work, saved, 0.0, 0.0);
                    assert_eq!(c.dock_mode, DockMode::Strip);
                    assert!(folded.x.abs_diff(drag.x) <= 1 && folded.y.abs_diff(drag.y) <= 1);
                    if x == work.left { assert_eq!(folded.x + strip.left, work.left); }
                    if x == work.right - 1 { assert_eq!(folded.x + strip.right, work.right); }
                    if y == work.top { assert_eq!(folded.y + strip.top, work.top); }
                    if y == work.bottom - 1 { assert_eq!(folded.y + strip.bottom, work.bottom); }
                    for m in [0.05, 0.25, 0.5, 0.95, 1.0, 0.5, 0.0] {
                        let p = dock_origin(&c, s, work, saved, m, 0.0);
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
fn strip_body_moves_card_and_island_and_snap_is_optional() {
    let work = RECT { left: -1920, top: 0, right: 0, bottom: 1040 };
    let mut c = config::Config { dock_mode: DockMode::Strip, ..Default::default() };
    let r = render::card_rect(&c, 0.0, 1.0);
    let initial = POINT { x: -1100, y: 500 };
    let moved = POINT { x: -1010, y: 432 };
    let mut last = None;
    for cursor in [initial, moved] {
        let p = drag_dock_origin(r, work, cursor, (0.25, 0.5));
        save_strip_anchor(&mut c, p, work, work, 96);
        let card = dock_origin(&c, 1.0, work, saved_origin(&c, 96), 1.0, 0.0);
        assert_eq!(card.x + r.left + 36, cursor.x);
        assert_eq!(card.y + r.top + 4, cursor.y);
        let main = render::card_rect(&c, 1.0, 1.0);
        assert_eq!(work.left + c.island_offset_x + c.island_width / 2, card.x + (main.left + main.right) / 2);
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
        let p = saved_origin(&c, 96);
        assert_eq!((p.x + r.left, p.y + r.bottom), (work.left + gap, work.bottom - gap));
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

#[test]
fn strip_restores_folded_island_center_or_nearest_safe_edge() {
    let work = RECT { left: -1920, top: -120, right: 0, bottom: 960 };
    for dock_mode in [DockMode::Island, DockMode::IslandTop] {
        let old = config::Config { dock_mode, island_offset_x: 92, ..Default::default() };
        for dpi in [96, 120, 144, 192] {
            let s = render::effective_scale(&old, dpi);
            let pill = render::card_rect(&old, 0., s);
            for (strip_lyrics, strip_spectrum) in [(false,false), (false,true), (true,false), (true,true)] {
                let mut c = config::Config { dock_mode: DockMode::Strip, enable_lyrics: true,
                    strip_lyrics, strip_spectrum, ..old.clone() };
                let strip = render::card_rect(&c, 0., s);
                for (cx, cy) in [(-955, 413), (-1919, work.top), (-1, work.bottom + 32)] {
                    let p = POINT { x: cx - (pill.left + pill.right) / 2, y: cy - (pill.top + pill.bottom) / 2 };
                    align_strip(&mut c, &old, p, work, dpi);
                    let anchor = dock_origin(&c, s, work, saved_origin(&c, dpi), 0., 0.);
                    let left = anchor.x + strip.left;
                    let top = anchor.y + strip.top;
                    let w = strip.right - strip.left;
                    let h = strip.bottom - strip.top;
                    assert!(left >= work.left && left + w <= work.right && top >= work.top && top + h <= work.bottom);
                    assert!(left.abs_diff((cx - w / 2).clamp(work.left, work.right - w)) <= 2);
                    assert!(top.abs_diff((cy - h / 2).clamp(work.top, work.bottom - h)) <= 2);
                    assert_eq!(c.island_offset_x, old.island_offset_x);
                }
            }
        }
    }
}
