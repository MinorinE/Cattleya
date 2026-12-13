use super::*;
use crate::{config::DockMode, render::ControlHit};

#[test]
fn wheel_cycles_enabled_pages_in_both_directions_without_skipping() {
    use ActiveModule::*;
    let mut state = ListState::default();
    let mut c = config::Config { enable_todo: true, enable_clipboard: true, ..Default::default() };
    for (current, next) in [(Music, Todo), (Todo, Clipboard), (Clipboard, Music)] {
        assert_eq!(state.page_by(&c, current, -120), Some(next));
        assert_eq!(state.page_by(&c, next, 120), Some(current));
    }
    c.enable_todo = false;
    assert_eq!(state.page_by(&c, Music, -120), Some(Clipboard));
    assert_eq!(state.page_by(&c, Clipboard, -120), Some(Music));
    c.enable_clipboard = false;
    c.enable_todo = true;
    assert_eq!(state.page_by(&c, Music, 120), Some(Todo));
    assert_eq!(state.page_by(&c, Todo, -120), Some(Music));
    c.enable_clipboard = false;
    c.enable_todo = false;
    assert_eq!(state.page_by(&c, Music, -120), None);
    let r = render::card_rect_at(&c, 1.0, 1.0, 1.0);
    let p = POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
    assert_eq!(wheel_region(&c, 1.0, 1.0, true, 1.0, Music, p), None);
}

#[test]
fn quota_follows_enabled_pages_and_only_its_deep_viewport_scrolls() {
    use ActiveModule::*;
    use WheelRegion::*;
    let mut c = config::Config { enable_quota: true, ..Default::default() };
    let mut state = ListState::default();
    assert_eq!(state.page_by(&c, Music, -120), Some(Quota));
    assert_eq!(state.page_by(&c, Quota, -120), Some(Music));
    c.enable_todo = true;
    c.enable_clipboard = true;
    for (from, to) in [(Music, Todo), (Todo, Clipboard), (Clipboard, Quota), (Quota, Music)] {
        assert_eq!(state.page_by(&c, from, -120), Some(to));
        assert_eq!(state.page_by(&c, to, 120), Some(from));
    }
    for scale in [0.75, 1.0, 1.5] {
        for depth in [0.0, 1.0] {
            let card = render::card_rect_at(&c, 1.0, depth, scale);
            let top = render::module_content_top(&c, 1.0, depth, scale);
            let x = (card.left + card.right) / 2;
            let route = |y| wheel_region(&c, scale, 1.0, depth > 0.5, depth, Quota, POINT { x, y });
            assert_eq!(route((top - 12.0 * scale) as i32), Some(Pages));
            assert_eq!(route((top + 18.0 * scale) as i32), Some(Pages));
            let center = (top as i32 + card.bottom) / 2;
            assert_eq!(route(center), Some(if depth > 0.5 { List } else { Pages }));
        }
    }
}

#[test]
fn notification_wheel_respects_enabled_order_and_deep_content_bounds() {
    use ActiveModule::*;
    use WheelRegion::*;
    let mut c = config::Config { enable_notifications: true, ..Default::default() };
    let mut state = ListState::default();
    assert_eq!(state.page_by(&c, Music, -120), Some(Notifications));
    assert_eq!(state.page_by(&c, Notifications, -120), Some(Music));
    c.enable_todo = true;
    c.enable_clipboard = true;
    c.enable_quota = true;
    for (from, to) in [(Music, Todo), (Todo, Clipboard), (Clipboard, Quota),
        (Quota, Notifications), (Notifications, Music)] {
        assert_eq!(state.page_by(&c, from, -120), Some(to));
        assert_eq!(state.page_by(&c, to, 120), Some(from));
    }
    for scale in [0.75, 1.0, 1.5] {
        for depth in [0.0, 1.0] {
            let card = render::card_rect_at(&c, 1.0, depth, scale);
            let top = render::module_content_top(&c, 1.0, depth, scale);
            let x = (card.left + card.right) / 2;
            let route = |y| wheel_region(&c, scale, 1.0, depth > 0.5, depth, Notifications, POINT { x, y });
            assert_eq!(route((top - 12.0 * scale) as i32), Some(Pages));
            assert_eq!(route((top + 18.0 * scale) as i32), Some(Pages));
            assert_eq!(route((top as i32 + card.bottom) / 2), Some(if depth > 0.5 { List } else { Pages }));
        }
    }
    c.enable_notifications = false;
    assert_eq!(state.page_by(&c, Quota, -120), Some(Music));
}

#[test]
fn wheel_accumulates_partial_ticks_but_never_carries_them_across_regions() {
    use ActiveModule::*;
    let c = config::Config { enable_todo: true, enable_clipboard: true, ..Default::default() };
    let mut state = ListState::default();
    for _ in 0..3 { assert_eq!(state.page_by(&c, Music, -30), None); }
    assert_eq!(state.page_by(&c, Music, -60), Some(Todo));
    assert_eq!(state.wheel, -30);
    assert_eq!(state.page_by(&c, Todo, -90), Some(Clipboard));
    assert_eq!(state.page_by(&c, Clipboard, 360), Some(Todo));
    assert_eq!(state.page_by(&c, Todo, -60), None);
    assert!(!state.scroll_by(-60, 8));
    assert_eq!(state.page_by(&c, Todo, -60), None);
    assert!(!state.scroll_by(-60, 8));
    assert!(state.scroll_by(-60, 8));
    assert_eq!(state.scroll, 1);
}

#[test]
fn wheel_respects_hover_depth_list_body_and_header_on_every_dock() {
    use ActiveModule::*;
    use WheelRegion::*;
    for dock_mode in DockMode::ALL {
        let c = config::Config { dock_mode, enable_todo: true, enable_clipboard: true, ..Default::default() };
        for s in [0.75, 1.0, 1.5] {
            for (deep, d) in [(false, 0.0), (true, 0.49), (true, 0.5), (true, 1.0), (false, 0.8)] {
                let r = render::card_rect_at(&c, 1.0, d, s);
                let top = render::module_content_top(&c, 1.0, d, s) as i32;
                let x = (r.left + r.right) / 2;
                let body = POINT { x, y: top };
                let header = POINT { x, y: top - 1 };
                for module in [Music, Todo, Clipboard] {
                    let route = |p| wheel_region(&c, s, 1.0, deep, d, module, p);
                    assert_eq!(route(header), Some(Pages));
                    assert_eq!(route(POINT { x: r.right, y: top }), None);
                    assert_eq!(wheel_region(&c, s, 0.89, deep, d, module, body), None);
                    if module != Music && deep && d >= 0.5 {
                        assert_eq!(route(body), Some(List));
                        let mut state = ListState::default();
                        assert!(!state.scroll_by(-120, 0));
                        assert_eq!(route(body), Some(List));
                    } else {
                        assert_eq!(route(body), Some(Pages));
                    }
                }
            }
        }
    }
}

#[test]
fn wheel_retains_fractional_detents_clamps_and_resets_on_switch() {
    let mut state = ListState::default();
    assert!(!state.scroll_by(120, 10));
    assert!(!state.scroll_by(-60, 10));
    assert!(state.scroll_by(-60, 10));
    assert_eq!(state.scroll, 1);
    assert!(state.scroll_by(-1200, 10));
    assert_eq!(state.scroll, 10);
    assert!(!state.scroll_by(-120, 10));
    assert!(state.scroll_by(120, 4));
    assert_eq!(state.scroll, 3);
    assert!(state.scroll_by(1200, 4));
    assert_eq!(state.scroll, 0);
    assert!(state.scroll_by(-240, 4));
    assert!(!state.scroll_by(-30, 4));
    LIST.set(state);
    CONFIG.with(|slot| slot.borrow_mut().enable_clipboard = true);
    MODULE.set(ActiveModule::Music);
    crate::select_module(ActiveModule::Clipboard);
    assert_eq!((LIST.get().scroll, LIST.get().wheel), (0, 0));
    crate::select_module(ActiveModule::Music);
}

#[test]
fn successful_copy_has_one_deadline_and_failed_copy_never_claims_success() {
    let mut state = ListState::default();
    let now = Instant::now();
    assert!(!state.copy_result(0, false, now));
    assert!(state.copy_result(2, true, now));
    assert_eq!(state.copied.map(|c| c.0), Some(2));
    let end = now + Duration::from_millis(900);
    assert_eq!(state.deadline(now), Some(end));
    assert_eq!(state.deadline(end), None);
    assert!(state.copied.is_none());
    assert!(state.copy_result(1, true, now));
    assert!(state.copy_result(1, false, now));
    assert!(state.copied.is_none());
}

#[test]
fn inline_input_lives_only_on_a_stationary_deep_todo_card() {
    use ActiveModule::*;
    for module in [Todo, Music, Clipboard, Quota, Notifications] {
        for deep in [false, true] {
            for dragging in [false, true] {
                assert_eq!(can_edit(module, deep, dragging), (module, deep, dragging) == (Todo, true, false));
            }
        }
    }
}

#[test]
fn switching_enabled_modules_keeps_depth_and_disabling_restores_music() {
    use ActiveModule::*;
    CONFIG.with(|slot| slot.borrow_mut().enable_clipboard = true);
    for deep in [false, true] {
        DEEP.set(deep);
        for requested in [Clipboard, Music, Clipboard] {
            crate::select_module(requested);
            assert_eq!(MODULE.get(), requested);
            assert_eq!(DEEP.get(), deep);
        }
    }
    CONFIG.with(|slot| slot.borrow_mut().enable_clipboard = false);
    crate::select_module(MODULE.get());
    assert_eq!(MODULE.get(), Music);
    let c = frame_config();
    let plate = render::card_rect(&c, 1.0, 1.0);
    assert_eq!(plate.bottom - plate.top, c.height);
    for x in plate.left..plate.right {
        assert!(!matches!(render::hit_test(&c, 96, 1.0, 0.0, Music, x, plate.top + 10),
            Some(ControlHit::Module(_))));
    }
    DEEP.set(false);
}
