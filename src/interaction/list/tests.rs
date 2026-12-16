use super::*;
use crate::config::DockMode;
use crate::interaction::frame_config;

fn plan(c: &config::Config, module: ActiveModule, scale: f32, depth: f32, view: ModuleView<'_>) -> CardManifest {
    CardManifest::sample(c, module, scale, 1.0, depth, view)
}

fn page(state: &mut ListState, c: &config::Config, module: ActiveModule, delta: i32) -> Option<ActiveModule> {
    state.page_by(&plan(c, module, 1.0, 0.0, ModuleView::default()), delta)
}

#[test]
fn wheel_cycles_enabled_pages_in_both_directions_without_skipping() {
    use ActiveModule::*;
    let mut state = ListState::default();
    let mut c = config::Config { enable_todo: true, enable_clipboard: true, ..Default::default() };
    for (current, next) in [(Music, Todo), (Todo, Clipboard), (Clipboard, Shelf), (Shelf, Music)] {
        assert_eq!(page(&mut state, &c, current, -120), Some(next));
        assert_eq!(page(&mut state, &c, next, 120), Some(current));
    }
    c.enable_shelf = false;
    c.enable_todo = false;
    assert_eq!(page(&mut state, &c, Music, -120), Some(Clipboard));
    assert_eq!(page(&mut state, &c, Clipboard, -120), Some(Music));
    c.enable_clipboard = false;
    c.enable_todo = true;
    assert_eq!(page(&mut state, &c, Music, 120), Some(Todo));
    assert_eq!(page(&mut state, &c, Todo, -120), Some(Music));
    c.enable_clipboard = false;
    c.enable_todo = false;
    assert_eq!(page(&mut state, &c, Music, -120), None);
    let r = render::card_rect_at(&c, 1.0, 1.0, 1.0);
    let p = POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
    assert_eq!(plan(&c, Music, 1.0, 1.0, ModuleView::default()).wheel(&c, p.x, p.y), None);
}

#[test]
fn quota_follows_enabled_pages_and_only_its_deep_viewport_scrolls() {
    use ActiveModule::*;
    use WheelRegion::*;
    let mut c = config::Config { enable_quota: true, enable_shelf: false, ..Default::default() };
    let mut state = ListState::default();
    assert_eq!(page(&mut state, &c, Music, -120), Some(Quota));
    assert_eq!(page(&mut state, &c, Quota, -120), Some(Music));
    c.enable_todo = true;
    c.enable_clipboard = true;
    for (from, to) in [(Music, Todo), (Todo, Clipboard), (Clipboard, Quota), (Quota, Music)] {
        assert_eq!(page(&mut state, &c, from, -120), Some(to));
        assert_eq!(page(&mut state, &c, to, 120), Some(from));
    }
    for scale in [0.75, 1.0, 1.5] {
        for depth in [0.0, 1.0] {
            let card = render::card_rect_at(&c, 1.0, depth, scale);
            let top = render::module_content_top(&c, 1.0, depth, scale);
            let x = (card.left + card.right) / 2;
            let shown = plan(&c, Quota, scale, depth, ModuleView::default());
            let route = |y| shown.wheel(&c, x, y);
            assert_eq!(route((top - 12.0 * scale) as i32), Some(Pages));
            assert_eq!(route((top + 18.0 * scale) as i32), (depth < 0.5).then_some(Pages));
            let center = (top as i32 + card.bottom) / 2;
            assert_eq!(route(center), Some(if depth < 0.5 { Pages } else { List }));
        }
    }
}

#[test]
fn notification_wheel_respects_enabled_order_and_deep_content_bounds() {
    use ActiveModule::*;
    use WheelRegion::*;
    let mut c = config::Config { enable_notifications: true, enable_shelf: false, ..Default::default() };
    let mut state = ListState::default();
    assert_eq!(page(&mut state, &c, Music, -120), Some(Notifications));
    assert_eq!(page(&mut state, &c, Notifications, -120), Some(Music));
    c.enable_todo = true;
    c.enable_clipboard = true;
    c.enable_quota = true;
    for (from, to) in [(Music, Todo), (Todo, Clipboard), (Clipboard, Quota),
        (Quota, Notifications), (Notifications, Music)] {
        assert_eq!(page(&mut state, &c, from, -120), Some(to));
        assert_eq!(page(&mut state, &c, to, 120), Some(from));
    }
    for scale in [0.75, 1.0, 1.5] {
        for depth in [0.0, 1.0] {
            let card = render::card_rect_at(&c, 1.0, depth, scale);
            let top = render::module_content_top(&c, 1.0, depth, scale);
            let x = (card.left + card.right) / 2;
            let shown = plan(&c, Notifications, scale, depth, ModuleView::default());
            let route = |y| shown.wheel(&c, x, y);
            assert_eq!(route((top - 12.0 * scale) as i32), Some(Pages));
            assert_eq!(route((top + 18.0 * scale) as i32), Some(Pages));
            assert_eq!(route((top as i32 + card.bottom) / 2), Some(if depth > 0.5 { List } else { Pages }));
        }
    }
    c.enable_notifications = false;
    assert_eq!(page(&mut state, &c, Quota, -120), Some(Music));
}

#[test]
fn wheel_accumulates_partial_ticks_but_never_carries_them_across_regions() {
    use ActiveModule::*;
    let c = config::Config { enable_todo: true, enable_clipboard: true, ..Default::default() };
    let mut state = ListState::default();
    for _ in 0..3 { assert_eq!(page(&mut state, &c, Music, -30), None); }
    assert_eq!(page(&mut state, &c, Music, -60), Some(Todo));
    assert_eq!(state.wheel, -30);
    assert_eq!(page(&mut state, &c, Todo, -90), Some(Clipboard));
    assert_eq!(page(&mut state, &c, Clipboard, 360), Some(Todo));
    assert_eq!(page(&mut state, &c, Todo, -60), None);
    assert!(!state.scroll_by(-60, 8));
    assert_eq!(page(&mut state, &c, Todo, -60), None);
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
            for d in [0.0, 0.49, 0.5, 1.0, 0.8] {
                let r = render::card_rect_at(&c, 1.0, d, s);
                let top = render::module_content_top(&c, 1.0, d, s) as i32;
                let x = (r.left + r.right) / 2;
                let body = POINT { x, y: (top + r.bottom) / 2 };
                let header = POINT { x, y: r.top + (17.0 * s) as i32 };
                for module in [Music, Todo, Clipboard] {
                    let card = plan(&c, module, s, d, ModuleView::default());
                    let route = |p: POINT| card.wheel(&c, p.x, p.y);
                    assert_eq!(route(header), Some(Pages));
                    assert_eq!(route(POINT { x: r.right, y: top }), None);
                    let folded = CardManifest::sample(&c, module, s, 0.89, d, ModuleView::default());
                    assert_eq!(folded.wheel(&c, body.x, body.y), None);
                    if module == Music || d < 0.5 {
                        assert_eq!(route(body), Some(Pages));
                    } else {
                        assert_eq!(route(body), render::details_visible(d).then_some(List));
                        assert_eq!(route(POINT { x, y: top }), None); // input or list margin
                    }
                }
            }
        }
    }
}

#[test]
fn compact_pages_everywhere_but_deep_list_headers_only_page_over_tabs() {
    use WheelRegion::*;
    for module in [ActiveModule::Todo, ActiveModule::Clipboard] {
        let c = config::Config { enable_todo: module == ActiveModule::Todo,
            enable_clipboard: module == ActiveModule::Clipboard, enable_shelf: false, ..Default::default() };
        for depth in [0.0, 1.0] {
            for s in [0.75, 1.0, 1.5] {
                let card = plan(&c, module, s, depth, ModuleView::default());
                let r = render::card_rect_at(&c, 1.0, depth, s);
                let route = |x, y| card.wheel(&c, x, y);
                let x = (r.left + r.right) / 2;
                let y = r.top + (17.0 * s) as i32;
                assert_eq!(card.control(x, y), None);
                assert_eq!(route(x, y), Some(Pages));
                assert_eq!(route(x + (29.0 * s) as i32, y), Some(Pages));
                let compact = (depth < 0.5).then_some(Pages);
                assert_eq!(route(r.left + (38.0 * s) as i32, y), compact);
                assert_eq!(route(r.right - (38.0 * s) as i32, y), compact);
                assert_eq!(route(x, r.top + 1), compact);
                assert_eq!(route(x, r.top + (30.0 * s).round() as i32 - 1), compact);
                assert_eq!(route(x, r.bottom - 2), compact);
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
    CONFIG.set(config::Config { enable_clipboard: true, enable_shelf: false, ..Default::default() });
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
    let card = plan(&c, Music, 1.0, 0.0, ModuleView::default());
    for x in plate.left..plate.right {
        assert!(!matches!(card.control(x, plate.top + 10), Some(ControlHit::Module(_))));
    }
    DEEP.set(false);
}

#[test]
fn list_anchors_follow_objects_across_reorder_deletion_and_resize_then_drop_on_disable() {
    use crate::render::ActiveModule::{Clipboard, Todo};
    use crate::{clipboard::Clip, todo::TodoItem};
    let mut c = config::Config { enable_todo: true, enable_clipboard: true, ..Default::default() };
    let mut todos: Vec<_> = (1..=40).map(|id| TodoItem { id, text: "same".into(), done: false }).collect();
    let mut clips: Vec<_> = (101..=140).map(|id| Clip {
        id, payload: crate::clipboard::Payload::Text(id.to_string()), pinned: false,
    }).collect();
    let mut state = ListState::default();
    state.remember(Todo, Some(RowAnchor { id: 6, index: 5 }));
    state.remember(Clipboard, Some(RowAnchor { id: 110, index: 9 }));
    LIST.set(state);
    MODULE.set(ActiveModule::Music);
    list_changed(true);
    let mut state = LIST.get();
    assert_eq!(state.anchor(Todo), Some(RowAnchor { id: 6, index: 5 }));
    assert_eq!(state.anchor(Clipboard), Some(RowAnchor { id: 110, index: 9 }));
    todos.insert(0, TodoItem { id: 80, text: "same".into(), done: false });
    clips.remove(1);
    for depth in [0.0, 1.0] {
        for s in [0.75, 1.0, 1.5] {
            for (module, first) in [(Todo, 6), (Clipboard, 8)] {
                let view = ModuleView { todos: &todos, clips: &clips, anchor: state.anchor(module), ..Default::default() };
                let card = plan(&c, module, s, depth, view);
                assert_eq!(card.scroll().0, first);
                state.remember(module, view.resolved_anchor(module));
            }
        }
    }
    todos.remove(6);
    let view = ModuleView { todos: &todos, anchor: state.anchor(Todo), ..Default::default() };
    assert_eq!(view.resolved_anchor(Todo), Some(RowAnchor { id: 7, index: 6 }));
    let short = ModuleView { todos: &todos[..2], ..view };
    assert_eq!(plan(&c, Todo, 1.0, 1.0, short).scroll(), (0, 0));
    assert_eq!(short.resolved_anchor(Todo), Some(RowAnchor { id: 1, index: 1 }));
    c.enable_todo = false;
    release_disabled(&c);
    assert_eq!(LIST.get().anchor(Todo), None);
    assert_eq!(LIST.get().anchor(Clipboard), Some(RowAnchor { id: 110, index: 9 }));
    c.enable_clipboard = false;
    release_disabled(&c);
    assert_eq!(LIST.get().anchor(Clipboard), None);
}

fn find_hit(card: &CardManifest, hit: ModuleHit) -> Option<(i32, i32)> {
    let (width, height) = card.pose.size;
    for y in (0..height).step_by(3) {
        for x in (0..width).step_by(3) {
            if card.action(x, y).is_some_and(|a| a.hit == hit) { return Some((x, y)); }
        }
    }
    None
}

#[test]
fn shelf_actions_follow_manifest_identity_and_release_snapshots() {
    use crate::shelf::{Item, Row, ROWS};
    use ModuleHit::*;
    let c = config::Config::default();
    CONFIG.set(c.clone());
    MODULE.set(ActiveModule::Shelf);
    let rows: Vec<_> = (1..=30).map(|id| Row { id, item: Item::Text(format!("row {id}")) }).collect();
    ROWS.set(rows.into());
    let mut state = ListState::default();
    assert_eq!(page(&mut state, &c, ActiveModule::Music, -120), Some(ActiveModule::Shelf));
    for depth in [0., 1.] {
        with_module_view(|view| {
            let card = plan(&c, ActiveModule::Shelf, 1., depth, view);
            assert!(card.scroll().1 > 0);
            for hit in [ShelfCopy(0), ShelfDelete(0), ShelfClear] {
                let Some((x, y)) = find_hit(&card, hit) else { panic!("{hit:?}") };
                let Some(action) = card.action(x, y) else { panic!("action") };
                assert!(action.live(view));
                assert!(!action.live(ModuleView { shelf: &[], ..view }));
                assert_eq!(action.object.map(|o| o.id), (hit != ShelfClear).then_some(1));
                if hit == ShelfCopy(0) {
                    assert_eq!(card.wheel(&c, x, y), Some(if depth == 0. { WheelRegion::Pages } else { WheelRegion::List }));
                }
            }
        });
    }
    with_module_view(|v| {
        assert!(apply_list_action(ShelfDelete(0)));
        assert!(!crate::shelf::remove(v.shelf[0].id));
        assert_eq!(v.shelf.len(), 30);
        assert_eq!(with_module_view(|view| view.shelf[0].id), 2);
    });
    assert!(apply_list_action(ShelfClear));
    assert!(!apply_list_action(ShelfClear));
    assert!(with_module_view(|v| v.shelf.is_empty()));
}

#[test]
fn action_tokens_reject_invisible_changed_and_replaced_rows_even_with_identical_text() {
    use crate::{clipboard::Clip, todo::TodoItem};
    let c = config::Config { enable_todo: true, enable_clipboard: true, ..Default::default() };
    let todos = [TodoItem { id: 14, text: "abc".into(), done: false }];
    let clips = [Clip { id: 25, payload: crate::clipboard::Payload::Text("abc".into()), pinned: false }];
    let view = ModuleView { todos: &todos, clips: &clips, revision: 3, ..Default::default() };
    for (module, hit, id) in [(ActiveModule::Todo, ModuleHit::TodoToggle(0), 14),
        (ActiveModule::Clipboard, ModuleHit::ClipPin(0), 25)] {
        let card = plan(&c, module, 1.5, 1.0, view);
        let Some((x, y)) = find_hit(&card, hit) else { panic!("action absent") };
        let Some(CardTarget::Row(action)) = CardTarget::on_card(&card, x, y) else { panic!("row absent") };
        assert_eq!(action.object, Some(RowAnchor { id, index: 0 }));
        assert!(action.live(view));
        assert!(!action.live(ModuleView { revision: 4, ..view }));
        assert!(!action.live(ModuleView { todos: &[], clips: &[], ..view }));
        let new_todos = [TodoItem { id: 15, ..todos[0].clone() }];
        let new_clips = [Clip { id: 26, ..clips[0].clone() }];
        assert!(!action.live(ModuleView { todos: &new_todos, clips: &new_clips, ..view }));
        let fade = plan(&c, module, 1.5, 0.5, view);
        let Some((x, y)) = find_hit(&fade, hit) else { panic!("fading row absent") };
        assert_eq!(CardTarget::on_card(&fade, x, y), None);
        if let Some((rect, dpi)) = card.editor() {
            assert_eq!(module, ActiveModule::Todo);
            assert_eq!(dpi, 144);
            assert_eq!(card.action(rect.left, rect.top).map(|a| a.hit), Some(ModuleHit::TodoInput));
        } else { assert_eq!(module, ActiveModule::Clipboard); }
    }
}

#[test]
fn notification_controls_follow_the_visible_id_and_reject_stale_history() {
    use crate::notifications::{Entry, Snapshot};
    use render::NotificationHit::{ClearOne, ClearAll};
    let c = config::Config { enable_notifications: true, ..Default::default() };
    let mut history = Snapshot { revision: 7, rows: (10..30)
        .map(|id| Entry { id, ..Default::default() }).collect(), ..Default::default() };
    let view = ModuleView { notifications: Some(&history), scroll: 3, ..Default::default() };
    let card = plan(&c, ActiveModule::Notifications, 1.5, 1.0, view);
    assert_eq!(card.scroll().0, 3);
    let mut actions = Vec::new();
    for hit in [ClearOne(13), ClearAll] {
        let Some((x, y)) = find_hit(&card, ModuleHit::Notifications(hit)) else { panic!("missing action") };
        let Some(CardTarget::Row(a)) = CardTarget::on_card(&card, x, y) else { panic!("missing row") };
        assert!(a.live(view));
        actions.push(a);
    }
    history.rows.remove(3);
    assert!(!actions[0].live(ModuleView { notifications: Some(&history), ..Default::default() }));
    history.revision += 1;
    assert!(!actions[1].live(ModuleView { notifications: Some(&history), ..Default::default() }));
}

#[test]
fn presented_layered_card_reuses_the_map_then_invalidates_it_on_error_and_close() -> Result<()> {
    use windows::core::w;
    use windows::Win32::{Foundation::{E_FAIL, HINSTANCE}, System::LibraryLoader::GetModuleHandleW};
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        let instance = HINSTANCE::from(GetModuleHandleW(None)?);
        let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED, w!("STATIC"), None, WS_POPUP,
            -30000, -30000, 400, 400, None, None, instance, None)?;
        let c = config::Config { dock_mode: DockMode::Floating, enable_clipboard: true, ..Default::default() };
        let clips = [crate::clipboard::Clip { id: 221, payload: crate::clipboard::Payload::Text("abc".into()), pinned: false }];
        let view = ModuleView { clips: &clips, revision: 1, ..Default::default() };
        let mut renderer = render::Renderer::new(1.0)?;
        let draw = |r: &mut render::Renderer, host| r.paint(host, &c, 96, None, None,
            true, false, ActiveModule::Clipboard, view, None, None);
        assert!(draw(&mut renderer, hwnd)? == render::Pace::Idle);
        let first = renderer.presented.as_ref().ok_or(E_FAIL)?;
        let tabs = first.tabs.as_ptr();
        let pose = first.pose;
        let (x, y) = find_hit(first, ModuleHit::ClipCopy(0)).ok_or(E_FAIL)?;
        assert!(draw(&mut renderer, hwnd)? == render::Pace::Idle);
        let cached = renderer.presented_card(pose).ok_or(E_FAIL)?;
        assert_eq!(cached.tabs.as_ptr(), tabs);
        assert_eq!(cached.action(x, y).and_then(|a| a.object).map(|a| a.id), Some(221));
        for stale in [CardPose { dpi: 144, ..pose }, CardPose { depth: 0.9, ..pose },
            CardPose { module: ActiveModule::Todo, ..pose }, CardPose { revision: 2, ..pose },
            CardPose { size: (22, 33), ..pose }, CardPose { hwnd: HWND::default(), ..pose }] {
            assert!(renderer.presented_card(stale).is_none());
        }
        assert!(draw(&mut renderer, HWND::default()).is_err());
        assert!(renderer.presented.is_none());
        draw(&mut renderer, hwnd)?;
        assert!(renderer.presented_card(pose).is_some());
        renderer.suspend();
        assert!(renderer.presented.is_none());
        draw(&mut renderer, hwnd)?;
        renderer.release_modules();
        assert!(renderer.presented.is_none());
        DestroyWindow(hwnd)?;
    }
    Ok(())
}

#[test]
fn unreadable_todos_are_not_presented_as_an_empty_list() -> std::io::Result<()> {
    use std::{fs, io::Write};
    let path = std::env::temp_dir().join(format!("cattleya-unreadable-{}.txt", std::process::id()));
    MODULE.set(ActiveModule::Todo);
    fs::File::create_new(&path)?.write_all(b"malformed")?;
    TODOS.set(TodoStore::open(path.clone()).ok());
    with_module_view(|v| assert!(v.todo_unavailable && v.todos.is_empty()));
    assert_eq!(fs::read_to_string(&path)?, "malformed");
    fs::remove_file(&path)?;
    TODOS.set(Some(TodoStore::open(path)?));
    with_module_view(|v| assert!(!v.todo_unavailable && v.todos.is_empty()));
    TODOS.take();
    MODULE.set(ActiveModule::Music);
    Ok(())
}

#[test]
fn real_pointer_capture_rechecks_version_live_id_and_visibility_before_dispatch()
    -> std::result::Result<(), Box<dyn std::error::Error>>
{
    use windows::core::w;
    use windows::Win32::{Foundation::HINSTANCE, System::LibraryLoader::GetModuleHandleW};
    use windows::Win32::UI::{Input::KeyboardAndMouse::{GetCapture, ReleaseCapture}, WindowsAndMessaging::*};
    use std::{fs, time::{SystemTime, UNIX_EPOCH}};
    let path = std::env::temp_dir().join(format!("cattleya-press-{}-{}.txt",
        std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()));
    let mut store = TodoStore::open(path.clone())?;
    store.add("one")?;
    TODOS.set(Some(store));
    let mut c = config::Config { dock_mode: DockMode::Floating, enable_todo: true, ..Default::default() };
    CONFIG.set(c.clone());
    MODULE.set(ActiveModule::Todo);
    unsafe {
        let instance = HINSTANCE::from(GetModuleHandleW(None)?);
        let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED, w!("STATIC"), None, WS_POPUP,
            -30000, -30000, 400, 400, None, None, instance, None)?;
        RENDERER.set(Some(render::Renderer::new(1.0)?));
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        redraw(hwnd)?;
        let (x, y) = presented(hwnd, |card| find_hit(card, ModuleHit::TodoToggle(0)))
            .flatten().ok_or("missing rendered toggle")?;
        let click = |msg| crate::window_proc(hwnd, msg, WPARAM(0), LPARAM((x | y << 16) as isize));
        click(WM_LBUTTONDOWN);
        assert_eq!(GetCapture(), hwnd);
        list_changed(false);
        click(WM_LBUTTONUP);
        click(WM_LBUTTONDOWN); // invalid frame cannot fall through to a drag
        assert!(!pointer_busy());
        redraw(hwnd)?;
        click(WM_LBUTTONDOWN);
        ReleaseCapture()?;
        click(WM_CAPTURECHANGED);
        click(WM_LBUTTONUP);
        assert_eq!(fs::read_to_string(&path)?, "0\tone\n");
        click(WM_LBUTTONDOWN);
        assert!(todo_change(|store| store.add("two"))); // same index, stale ID, even without a bump
        click(WM_LBUTTONUP);
        assert_eq!(fs::read_to_string(&path)?, "0\ttwo\n0\tone\n");
        list_changed(false);
        redraw(hwnd)?;
        click(WM_LBUTTONDOWN);
        click(WM_LBUTTONUP);
        assert_eq!(fs::read_to_string(&path)?, "0\tone\n1\ttwo\n");
        let _ = ShowWindow(hwnd, SW_HIDE);
        assert!(presented(hwnd, |_| ()).is_none());
        c.enable_todo = false;
        crate::apply_modules(hwnd, &c)?;
        assert!(TODOS.with(|s| s.borrow().is_none()));
        assert_eq!(MODULE.get(), ActiveModule::Music);
        assert_eq!(fs::read_to_string(&path)?, "0\tone\n1\ttwo\n");
        RENDERER.take();
        DestroyWindow(hwnd)?;
    }
    fs::remove_file(path.with_extension("lock"))?;
    fs::remove_file(path)?;
    Ok(())
}

#[test]
fn quota_actions_anchor_and_epoch_come_from_the_presented_card() {
    use crate::quota::{QuotaRow, QuotaSnapshot};
    let c = config::Config { enable_quota: true, ..Default::default() };
    let mut q = QuotaSnapshot { epoch: 17, ..Default::default() };
    q.rows = (70..86).map(|id| QuotaRow { id, name: "same".into(), ..Default::default() }).collect();
    let module = ActiveModule::Quota;
    let mut state = ListState::default();
    state.remember(ActiveModule::Todo, Some(RowAnchor { id: 7, index: 2 }));
    state.remember(module, Some(RowAnchor { id: 75, index: 5 }));
    q.rows.remove(1);
    let view = ModuleView { revision: 8, quota: Some(&q), anchor: state.anchor(module), ..Default::default() };
    assert_eq!(view.resolved_anchor(module), Some(RowAnchor { id: 75, index: 4 }));
    for d in [0.0, 1.0] {
        let card = plan(&c, module, 1.25, d, view);
        assert_eq!(card.scroll().0, 4);
        assert!(card.editor().is_none());
        let hit = ModuleHit::Quota(render::QuotaHit::Refresh);
        let Some((x, y)) = find_hit(&card, hit) else { panic!("quota command missing") };
        let Some(CardTarget::Row(action)) = CardTarget::on_card(&card, x, y) else { panic!("missing action") };
        assert!(action.live(view));
        let newer = QuotaSnapshot { epoch: 18, ..q.clone() };
        assert!(!action.live(ModuleView { quota: Some(&newer), ..view }));
        assert!(!action.live(ModuleView { revision: 9, ..view }));
        assert!(!action.live(ModuleView { quota: None, ..view }));
        assert_eq!(find_hit(&card, ModuleHit::Quota(render::QuotaHit::Configure)).is_some(), d == 1.0);
    }
    LIST.set(state);
    release_disabled(&config::Config { enable_todo: true, ..Default::default() });
    assert!(LIST.get().anchor(module).is_none());
    assert_eq!(LIST.get().anchor(ActiveModule::Todo), state.todo);
}

#[test]
fn quota_waits_for_a_released_tab_and_rejects_cached_buttons_after_epoch_change() -> Result<()> {
    use windows::core::w;
    use windows::Win32::{Foundation::{E_FAIL, HINSTANCE}, System::LibraryLoader::GetModuleHandleW};
    use windows::Win32::UI::{Input::KeyboardAndMouse::GetCapture, WindowsAndMessaging::*};
    let c = config::Config { dock_mode: DockMode::Floating, enable_quota: true,
        spectrum_enabled: false, ..Default::default() };
    CONFIG.set(c.clone());
    MODULE.set(ActiveModule::Music);
    crate::QUOTA.set(Some(crate::quota::Quota::default()));
    // No worker target: a valid click may enter the view but cannot do I/O.
    assert!(crate::MAIN_HWND.get().is_none());
    unsafe {
        let instance = HINSTANCE::from(GetModuleHandleW(None)?);
        let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED, w!("STATIC"), None, WS_POPUP,
            -30000, -30000, 400, 400, None, None, instance, None)?;
        RENDERER.set(Some(render::Renderer::new(1.0)?));
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        redraw(hwnd)?;
        let scale = render::effective_scale(&c, GetDpiForWindow(hwnd));
        let card = plan(&c, ActiveModule::Quota, scale, 0.0, ModuleView::default());
        let (_, tab) = card.tabs.iter().find(|(m, _)| *m == ActiveModule::Quota).ok_or(E_FAIL)?;
        let p = (((tab.left + tab.right) * 0.5) as i32, ((tab.top + tab.bottom) * 0.5) as i32);
        let click = |msg, (x, y): (i32, i32)| crate::window_proc(hwnd, msg, WPARAM(0), LPARAM((x | y << 16) as isize));
        click(WM_LBUTTONDOWN, p);
        assert_eq!(GetCapture(), hwnd);
        assert_eq!(MODULE.get(), ActiveModule::Music);
        click(WM_LBUTTONUP, (1, 1));
        assert_eq!(MODULE.get(), ActiveModule::Music);
        click(WM_LBUTTONDOWN, p);
        click(WM_LBUTTONUP, p);
        assert_eq!(MODULE.get(), ActiveModule::Quota);
        let hit = ModuleHit::Quota(render::QuotaHit::Refresh);
        let (pose, tabs, pos) = presented(hwnd, |card|
            (card.pose, card.tabs.as_ptr(), find_hit(card, hit))).ok_or(E_FAIL)?;
        let pos = pos.ok_or(E_FAIL)?;
        redraw(hwnd)?;
        assert_eq!(presented(hwnd, |card| card.tabs.as_ptr()), Some(tabs));
        click(WM_LBUTTONDOWN, pos);
        assert_eq!(GetCapture(), hwnd);
        crate::QUOTA.with(|slot| {
            if let Some(q) = slot.borrow_mut().as_mut() { q.invalidate_profile(); }
        });
        assert!(presented(hwnd, |_| ()).is_none());
        click(WM_LBUTTONUP, pos);
        assert!(!pointer_busy());
        redraw(hwnd)?;
        let fresh = presented(hwnd, |card| card.pose).ok_or(E_FAIL)?;
        assert_ne!(fresh.epoch, pose.epoch);
        assert_eq!(fresh.revision, pose.revision); // epoch alone invalidated the old map
        RENDERER.take();
        crate::QUOTA.take();
        DestroyWindow(hwnd)?;
    }
    Ok(())
}
