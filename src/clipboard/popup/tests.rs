use super::*;
use crate::clipboard::Payload;

#[test]
fn flips_at_each_edge_of_the_pointer_monitor_at_every_scale() {
    for dpi in [96, 120, 144, 192] {
        let work = RECT { left: -1920, top: -1440, right: 0, bottom: -40 };
        let gap = 12 * dpi as i32 / 96;
        for x in [work.left + 10, work.right - 10] {
            for y in [work.top + 10, work.bottom - 10] {
                let (p, s, scale) = placement(POINT { x, y }, work, dpi);
                assert_eq!(scale, dpi as f32 / 96.);
                assert_eq!(s.cx, WIDTH * dpi as i32 / 96);
                assert_eq!(s.cy, HEIGHT * dpi as i32 / 96);
                assert_eq!(p.x, if x == work.left + 10 { x + gap } else { x - gap - s.cx });
                assert_eq!(p.y, if y == work.top + 10 { y + gap } else { y - gap - s.cy });
                assert!(p.x >= work.left && p.x + s.cx <= work.right);
                assert!(p.y >= work.top && p.y + s.cy <= work.bottom);
            }
        }
    }
}

#[test]
fn stays_out_of_taskbars_and_scales_down_on_small_work_areas() {
    for (w, h) in [(320, 230), (1024, 720), (1280, 960), (2560, 1360)] {
        let work = RECT { left: 54, top: 48, right: 54 + w, bottom: 48 + h };
        for dpi in [96, 120, 144, 192, 288] {
            for x in [0, 60, 54 + w / 2, work.right + 19] {
                for y in [10, 48, 48 + h / 2, work.bottom + 40] {
                    let (p, s, _) = placement(POINT { x, y }, work, dpi);
                    assert!(p.x >= work.left && p.x + s.cx <= work.right);
                    assert!(p.y >= work.top && p.y + s.cy <= work.bottom);
                    assert!((s.cx * HEIGHT - s.cy * WIDTH).abs() <= HEIGHT);
                }
            }
        }
    }
}

#[test]
fn paste_requires_the_original_window_control_thread_and_clipboard_write() {
    let t = Target { window: HWND(1usize as _), thread: 1, focus: HWND(2usize as _) };
    assert!(t.matches(Some(t), 77, 77));
    for other in [None, Some(Target { thread: 2, ..t }), Some(Target { window: HWND(3usize as _), ..t }),
        Some(Target { focus: HWND(4usize as _), ..t })] {
        assert!(!t.matches(other, 77, 77));
    }
    assert!(!t.matches(Some(t), 77, 78));
    assert!(!t.matches(Some(t), 0, 0));
    let blank = Target { focus: HWND::default(), ..t };
    assert!(!blank.matches(Some(blank), 77, 77));
}

#[test]
fn high_resolution_wheel_keyboard_and_removed_rows_share_one_viewport() {
    let mut nav = Navigation::default();
    nav.scroll(-60, 9);
    assert_eq!((nav.first, nav.selected), (0, 0));
    nav.scroll(-60, 9);
    assert_eq!((nav.first, nav.selected), (1, 1));
    nav.select(usize::MAX, 9);
    assert_eq!((nav.first, nav.selected), (9 - ROWS, 8));
    nav.select(8, 2);
    assert_eq!((nav.first, nav.selected), (0, 1));
    nav.scroll(120, 0);
    assert_eq!((nav.first, nav.selected), (0, 0));
}

#[test]
fn layered_window_keeps_selection_on_update_and_closes_without_moving_card() -> Result<()> {
    // A hidden, unowned popup with a synthetic history. No clipboard listener,
    // global keystrokes, user files or foreground activation are involved.
    let mut history = Clipboard::default();
    history.set_limit(10);
    for text in ["会议记录", "明天上午十点见", "会前确认演示版本", "准备投影设备", "项目进度\r\n周五交付"] {
        history.record(Payload::Text(text.into()));
    }
    history.toggle_pin(3);
    CLIPBOARD.set(history);
    let original = CONFIG.with(|slot| slot.borrow().clone());
    let module = interaction::MODULE.get();
    unsafe {
        let cursor = POINT { x: 128, y: 120 };
        let hwnd = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOOLWINDOW, CLASS, None,
            WS_POPUP, cursor.x, cursor.y, 1, 1, None, None, instance()?, None)?;
        present(hwnd, cursor, None)?;
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect)?;
        let (origin, size, _) = placement(cursor, interaction::monitor_bounds(hwnd)?.rcWork, GetDpiForWindow(hwnd));
        assert_eq!((rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top),
            (origin.x, origin.y, size.cx, size.cy));
        let p = current().unwrap();
        assert!(!IsWindowVisible(hwnd).as_bool());
        SendMessageW(hwnd, WM_KEYDOWN, WPARAM(VK_DOWN.0.into()), LPARAM(0));
        assert_eq!(p.nav.get().selected, 1);
        let id = p.selected_id.get();
        p.pressed.set(Some(Hit::Pick(1)));
        CLIPBOARD.with(|slot| slot.borrow_mut().record(Payload::Text("新复制的内容".into())));
        refresh();
        assert_eq!(p.nav.get().selected, 2);
        assert_eq!(p.selected_id.get(), id);
        assert_eq!(p.pressed.get(), None);
        p.activate(Hit::Pin(2));
        assert_eq!(p.nav.get().selected, 1);
        p.activate(Hit::Clear);
        assert_eq!(snapshot().len(), 2);
        SendMessageW(hwnd, WM_KEYDOWN, WPARAM(VK_DELETE.0.into()), LPARAM(0));
        SendMessageW(hwnd, WM_KEYDOWN, WPARAM(VK_DELETE.0.into()), LPARAM(1 << 30));
        assert_eq!(snapshot().len(), 1);
        p.activate(Hit::Pick(0));
        assert!(p.note.get().is_some()); // No listener means copying must fail safely.
        SendMessageW(hwnd, WM_KEYDOWN, WPARAM(VK_ESCAPE.0.into()), LPARAM(0));
        assert!(!IsWindow(hwnd).as_bool() && current().is_none());
        // A stale queued toggle cannot reopen a disabled listener. Reusing
        // the class after Esc must also support outside clicks and locking.
        toggle()?;
        assert!(current().is_none());
        for msg in [WM_ACTIVATE, WM_WTSSESSION_CHANGE, WM_DISPLAYCHANGE] {
            let window = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOOLWINDOW, CLASS, None,
                WS_POPUP, cursor.x, cursor.y, 1, 1, None, None, instance()?, None)?;
            present(window, cursor, None)?;
            SendMessageW(window, msg, WPARAM(0), LPARAM(0));
            assert!(!IsWindow(window).as_bool() && current().is_none());
            assert_eq!(snapshot().len(), 1);
        }
        assert_eq!(interaction::MODULE.get(), module);
        assert!(CONFIG.with(|slot| *slot.borrow() == original));
        shutdown();
    }
    CLIPBOARD.take();
    Ok(())
}
