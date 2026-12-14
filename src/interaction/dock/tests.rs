use super::*;
use super::super::placement::island_axis;
use windows::Win32::Graphics::Gdi::MONITORINFO;

#[test]
fn shelf_drag_borrows_folded_docks_and_commits_only_on_drop() {
    use super::super::MODULE;
    for dock_mode in [DockMode::Island, DockMode::IslandTop, DockMode::Strip] {
        let c = config::Config { dock_mode, enable_clipboard: true, ..Default::default() };
        CONFIG.set(c.clone());
        MODULE.set(ActiveModule::Clipboard);
        MORPH.set(0.);
        reset_dock();
        assert!(shelf_hover(true, false));
        assert!(!shelf_hover(true, false));
        assert_eq!(shown_page(), (ActiveModule::Shelf, false));
        assert_eq!(held_level(), Some(true));
        assert!(shelf_hover(false, false));
        assert_eq!(shown_page(), (ActiveModule::Clipboard, false));
        assert_eq!(held_level(), None);
        DOCK.with(|s| {
            let mut dock = s.borrow_mut();
            assert_eq!(dock.advance(&c, true, 1., Instant::now()), (false, None));
            assert_eq!(dock.advance(&c, false, 0., Instant::now()), (false, None));
        });
        DEEP.set(true);
        assert!(shelf_hover(true, false));
        assert!(shelf_hover(false, false));
        assert_eq!(held_level(), Some(true));
        assert_eq!(MODULE.get(), ActiveModule::Clipboard);
        DEEP.set(false);
        assert!(shelf_hover(true, false));
        assert!(shelf_hover(false, true));
        assert!(!DROP_HOVER.get());
        assert_eq!(MODULE.get(), ActiveModule::Shelf);
        assert!(DOCK.with(|slot| slot.borrow_mut().advance(&c, true, 1., Instant::now()).0));
    }
}

#[test]
fn folded_body_capture_keeps_every_dock_until_release() {
    use DockMode::*;
    let work = RECT { left: 0, top: 0, right: 1920, bottom: 1000 };
    let monitor = MONITORINFO { rcWork: work, rcMonitor: work, ..Default::default() };
    let limit = SIZE { cx: 4, cy: 6 };
    let window = RECT { left: 500, top: 160, ..Default::default() };
    for dock_mode in [Island, IslandTop, Strip, MiniLeft, MiniRight] {
        let mut c = config::Config { dock_mode, ..Default::default() };
        let (base, _, _) = island_axis(&c, &monitor, 1.0, 0.0, 0.0);
        c.island_offset_x = window.left - base;
        CONFIG.with(|slot| *slot.borrow_mut() = c.clone());
        let r = render::card_rect(&c, 0.0, 1.0);
        let center = POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
        let press = CardPress::new(&c, 96, window, center, 0.0, r);
        CARD_PRESS.set(Some(press));
        assert_eq!(press.release(false), Release::Expand);
        let mut dragging = false;
        for (dx, dy) in [(4, 6), (5, 6), (90, 11), (-20, -30), (0, 0)] {
            let cursor = POINT { x: press.origin.x + dx, y: press.origin.y + dy };
            dragging = press.dragged(cursor, limit, dragging);
            assert_eq!(dragging, (dx, dy) != (4, 6));
            assert_eq!(held_level(), Some(false));
            assert_eq!(frame_config().dock_mode, dock_mode);
            if !dragging { continue; }
            match press.target {
                DragTarget::Island { top, offset } => {
                    assert!(matches!(dock_mode, Island | IslandTop));
                    let (x, saved) = island_drag(&c, &monitor, 96, offset, dx, 0.0, 0.0);
                    assert_eq!((x, top), (window.left + dx, window.top));
                    assert_eq!(base + saved, x);
                }
                DragTarget::Card { grip } => {
                    assert!(matches!(dock_mode, Strip | MiniLeft | MiniRight));
                    let p = drag_dock_origin(r, work, cursor, grip);
                    assert_eq!((p.x, p.y), (window.left + dx, window.top + dy));
                }
            }
        }
        assert_eq!(press.release(dragging), Release::Drop);
        CARD_PRESS.set(None);
        let mut state = DockInteraction { wait_for_leave: true, ..Default::default() };
        assert_eq!(state.advance(&c, true, 0.0, Instant::now()), (false, None));
        state.advance(&c, false, 0.0, Instant::now());
        assert!(!state.wait_for_leave);
    }
}

#[test]
fn open_body_toggles_depth_only_for_a_click_even_after_returning_to_origin() {
    let threshold = SIZE { cx: 5, cy: 3 };
    for dock_mode in DockMode::ALL {
        let c = config::Config { dock_mode, ..Default::default() };
        for deep in [false, true] {
            DEEP.set(deep);
            let d = if deep { 1.0 } else { 0.0 };
            let card = render::CardManifest::sample(&c, ActiveModule::Music, 1.0, 1.0, d, Default::default());
            let r = card.bounds;
            let point = POINT { x: r.left + 50, y: r.top + 50 };
            assert!(CardTarget::on_card(&card, point.x, point.y).is_none());
            let press = CardPress::new(&c, 96, RECT::default(), point, 1.0, r);
            assert_eq!(matches!(press.target, DragTarget::Island { .. }),
                matches!(dock_mode, DockMode::Island | DockMode::IslandTop));
            CARD_PRESS.set(Some(press));
            assert_eq!(held_level(), Some(true));
            for (dx, dy) in [(6, 0), (0, -4)] {
                let p = POINT { x: point.x + dx, y: point.y + dy };
                let moved = press.dragged(p, threshold, false);
                assert_eq!(press.release(moved), Release::Drop);
                assert_eq!(press.release(press.dragged(point, threshold, moved)), Release::Drop);
                assert_eq!(DEEP.get(), deep);
            }
            let near = POINT { x: point.x - 5, y: point.y + 3 };
            assert_eq!(press.release(press.dragged(near, threshold, false)), Release::ToggleDepth);
            CARD_PRESS.set(None);
            toggle_depth();
            assert_eq!(DEEP.get(), !deep);
        }
    }
    DEEP.set(true);
    assert!(dismiss_deep());
    assert!(!dismiss_deep());
    DEEP_T.set(0.4);
    assert_eq!(held_level(), Some(true));
    DEEP_T.set(render::FOLD_DEPTH);
    assert_eq!(held_level(), None);
    DEEP_T.set(0.0);
    assert_eq!(held_level(), None);
}

#[test]
fn mini_peek_dwell_starts_once_after_the_plate_is_open() -> Result<()> {
    let mut renderer = unsafe { render::Renderer::new(0.0)? };
    DOCK.with(|slot| slot.borrow_mut().peek = 1.7);
    assert!(arm_mini_peek(&renderer).is_none());
    renderer.reset_morph(true);
    let before = Instant::now();
    let Some(end) = arm_mini_peek(&renderer) else { panic!("missing dwell deadline") };
    assert!(end >= before + Duration::from_millis(1700));
    assert!(arm_mini_peek(&renderer).is_none());
    assert_eq!(DOCK.with(|slot| slot.borrow().peek_end), Some(end));
    clear_dock_hover();
    Ok(())
}

#[test]
fn mini_peek_expires_at_deadline_or_yields_to_hover_or_pin() {
    let c = config::Config { dock_mode: DockMode::MiniRight, ..Default::default() };
    let now = Instant::now();
    let end = now + Duration::from_millis(2080);
    for (hover, pin) in [(false, false), (true, false), (false, true)] {
        let mut dock = DockInteraction { peek: 1.7, peek_end: Some(end), ..Default::default() };
        assert_eq!(dock.advance(&c, false, 1.0, now), (true, Some(end)));
        dock.pinned = pin;
        if hover || pin {
            assert_eq!(dock.advance(&c, hover, 1.0, now), (true, None));
            assert_eq!(dock.advance(&c, hover, 1.0, end), (true, None));
        }
        dock.pinned = false;
        assert_eq!(dock.advance(&c, false, 1.0, end), (false, None));
    }
}

#[test]
fn automatic_peek_is_music_without_navigation_and_only_the_preference_changes_home() {
    use super::super::MODULE;
    use render::{CardManifest, ControlHit, ModuleView, WheelRegion};
    let mut c = config::Config { dock_mode: DockMode::IslandTop, enable_todo: true, ..Default::default() };
    MODULE.set(ActiveModule::Todo);
    DOCK.with(|slot| *slot.borrow_mut() = DockInteraction { peeking: true, peek: 1.7, ..Default::default() });
    let card = || {
        let (module, peek) = shown_page();
        CardManifest::sample(&c, module, 1.0, 1.0, 0.0, ModuleView { peek, ..Default::default() })
    };
    let auto = card();
    assert_eq!(auto.pose.module, ActiveModule::Music);
    assert!(auto.tabs.is_empty());
    DOCK.with(|slot| assert!(slot.borrow_mut().advance(&c, true, 1.0, Instant::now()).0));
    let manual = card();
    assert_eq!(manual.pose.module, ActiveModule::Todo);
    let (tab, r) = manual.tabs[0];
    let (x, y) = (((r.left + r.right) / 2.) as i32, ((r.top + r.bottom) / 2.) as i32);
    assert_eq!(auto.wheel(&c, x, y), None);
    assert!(!matches!(auto.control(x, y), Some(ControlHit::Module(_))));
    assert_eq!(manual.control(x, y), Some(ControlHit::Module(tab)));
    assert_eq!(manual.wheel(&c, x, y), Some(WheelRegion::Pages));
    folded(&c);
    assert_eq!(MODULE.get(), ActiveModule::Todo);
    c.reset_to_music = true;
    folded(&c);
    assert_eq!(shown_page(), (ActiveModule::Music, false));
}

#[test]
fn frozen_press_never_retargets_and_capture_loss_or_drag_cancels_the_open() {
    use crate::notice::{self, Hit};
    let c = config::Config { dock_mode: DockMode::Island, enable_notifications: true, ..Default::default() };
    CONFIG.with(|slot| *slot.borrow_mut() = c.clone());
    super::super::MODULE.set(ActiveModule::Music);
    MORPH.set(0.0);
    let now = Instant::now();
    notice::show(41, "A".into(), now);
    let point = POINT { x: 60, y: 10 };
    let press = CardPress::new(&c, 96, RECT::default(), point, 0.0, render::card_rect(&c, 0.0, 1.0));
    CARD_PRESS.set(Some(press));
    assert!(!notice::eligible(&c)); // B can enter history, not replace A.
    assert_eq!(press.release(false), Release::Notice(Hit::Open(41)));
    let dragged = press.dragged(POINT { x: 66, y: 10 }, SIZE { cx: 4, cy: 4 }, false);
    assert_eq!(press.release(press.dragged(point, SIZE::default(), dragged)), Release::Drop);
    unsafe {
        super::super::pointer_message(HWND::default(), WM_CAPTURECHANGED,
            windows::Win32::Foundation::WPARAM(0), LPARAM(0));
    }
    assert!(!notice::active() && CARD_PRESS.get().is_none());
    assert!(!DEEP.get());
}

#[test]
fn toggle_opens_each_dock_without_hover_and_folds_from_details() {
    for dock_mode in DockMode::ALL.into_iter().filter(|mode| !mode.is_free()) {
        let c = config::Config { dock_mode, ..Default::default() };
        MORPH.set(0.0);
        toggle_card();
        DOCK.with(|slot| assert!(slot.borrow_mut().advance(&c, false, 0.0, Instant::now()).0));
        MORPH.set(1.0);
        DEEP.set(true);
        toggle_card();
        assert!(!DEEP.get() && !dock_pinned());
        DOCK.with(|slot| assert!(!slot.borrow_mut().advance(&c, true, 1.0, Instant::now()).0));
    }
}

#[test]
fn escape_cancels_hover_until_the_cursor_leaves() {
    let c = config::Config { dock_mode: DockMode::IslandTop, ..Default::default() };
    CONFIG.with(|slot| *slot.borrow_mut() = c.clone());
    expand_on_click();
    assert!(escape());
    DOCK.with(|slot| {
        let mut dock = slot.borrow_mut();
        let now = Instant::now();
        assert_eq!(dock.advance(&c, true, 1.0, now), (false, None));
        assert_eq!(dock.advance(&c, false, 0.0, now), (false, None));
        assert!(dock.advance(&c, true, 0.0, now).1.is_some());
    });
}
