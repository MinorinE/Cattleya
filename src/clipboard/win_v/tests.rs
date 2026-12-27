use super::*;
use windows::Win32::Foundation::E_FAIL;

const V: u32 = VK_V.0 as u32;

fn mods(win: bool, other: bool) -> Modifiers {
    Modifiers { win, other }
}

#[test]
fn toggle_message_id_is_fixed() {
    assert_eq!(WM_TOGGLE, WM_APP + 42);
}

#[test]
fn filter_triggers_once_for_exact_win_v_and_suppresses_repeat_and_release() {
    let mut f = Filter::new();
    assert_eq!(f.handle(V, KeyKind::Down, false, mods(true, false)), Action::Trigger);
    assert_eq!(f.handle(V, KeyKind::Down, false, mods(true, false)), Action::Suppress);
    assert_eq!(f.handle(V, KeyKind::Down, false, mods(true, false)), Action::Suppress);
    assert_eq!(f.handle(V, KeyKind::Up, false, mods(true, false)), Action::Suppress);

    // A second Win+V while still holding Win triggers again.
    assert_eq!(f.handle(V, KeyKind::Down, false, mods(true, false)), Action::Trigger);
    // Releasing Win before V still swallows the orphaned V key-up.
    assert_eq!(f.handle(V, KeyKind::Up, false, mods(false, false)), Action::Suppress);
    // Subsequent plain V up passes through.
    assert_eq!(f.handle(V, KeyKind::Up, false, mods(false, false)), Action::Pass);
}

#[test]
fn filter_passes_through_paste_other_modifiers_other_keys_and_injected_events() {
    let mut f = Filter::new();
    // Plain V, Ctrl+V, Win+Ctrl/Alt/Shift+V all pass through untouched.
    for m in [mods(false, false), mods(false, true), mods(true, true)] {
        assert_eq!(f.handle(V, KeyKind::Down, false, m), Action::Pass);
        assert_eq!(f.handle(V, KeyKind::Up, false, m), Action::Pass);
    }
    // Non-V keys including Win, Ctrl, Alt, Shift, and the menu-mask key pass through.
    for vk in [
        u32::from(VK_LWIN.0),
        u32::from(VK_RWIN.0),
        u32::from(VK_CONTROL.0),
        u32::from(VK_MENU.0),
        u32::from(VK_SHIFT.0),
        u32::from(MENU_MASK_VK.0),
        u32::from(b'C'),
    ] {
        assert_eq!(f.handle(vk, KeyKind::Down, false, mods(true, false)), Action::Pass);
        assert_eq!(f.handle(vk, KeyKind::Up, false, mods(true, false)), Action::Pass);
    }
    // Injected V never triggers even if Win is down.
    assert_eq!(f.handle(V, KeyKind::Down, true, mods(true, false)), Action::Pass);
    assert_eq!(f.handle(V, KeyKind::Up, true, mods(true, false)), Action::Pass);
    assert!(is_injected(LLKHF_INJECTED));
    assert!(is_injected(LLKHF_LOWER_IL_INJECTED));
    assert!(!is_injected(KBDLLHOOKSTRUCT_FLAGS(0)));
    assert!(!is_injected(LLKHF_ALTDOWN));
    assert_eq!(KeyKind::from_message(WM_KEYDOWN), Some(KeyKind::Down));
    assert_eq!(KeyKind::from_message(WM_SYSKEYDOWN), Some(KeyKind::Down));
    assert_eq!(KeyKind::from_message(WM_KEYUP), Some(KeyKind::Up));
    assert_eq!(KeyKind::from_message(WM_SYSKEYUP), Some(KeyKind::Up));
    assert_eq!(KeyKind::from_message(0), None);
}

#[test]
fn releasing_win_before_v_does_not_leak_text_or_retrigger() {
    let mut f = Filter::new();
    assert_eq!(f.handle(V, KeyKind::Down, false, mods(true, false)), Action::Trigger);
    for m in [mods(false, false), mods(true, false), mods(false, true)] {
        assert_eq!(f.handle(V, KeyKind::Down, false, m), Action::Suppress);
    }
    assert_eq!(f.handle(V, KeyKind::Up, false, mods(false, false)), Action::Suppress);
    assert_eq!(f.handle(V, KeyKind::Down, false, mods(false, true)), Action::Pass);
    assert_eq!(f.handle(V, KeyKind::Up, false, mods(false, true)), Action::Pass);
    let mut state = STATE.get();
    state.filter.swallowed_v = true;
    STATE.set(state);
    reset_press();
    assert!(!STATE.get().filter.swallowed_v);
}

#[test]
fn transaction_lifecycle_covers_staging_rollback_commit_reuse_and_stop() {
    let state = Cell::new(State::<u32>::new());
    let hwnd_a = HWND(1usize as _);
    let hwnd_b = HWND(2usize as _);
    let mut next_id = 1u32;
    let mut unhooked = Vec::new();

    // Off -> On staged, then rolled back before commit: never enabled, staged hook released.
    let mut plan = prepare_in(&state, hwnd_a, true, false, || {
        let id = next_id;
        next_id += 1;
        Ok(id)
    })
    .unwrap();
    assert!(!state.get().enabled());
    discard_plan(&mut plan, |h| unhooked.push(h));
    assert!(!state.get().enabled());
    assert_eq!(unhooked, [1]);

    // Off -> On committed: becomes enabled only on commit.
    let mut plan = prepare_in(&state, hwnd_a, true, false, || {
        let id = next_id;
        next_id += 1;
        Ok(id)
    })
    .unwrap();
    assert!(!state.get().enabled());
    commit_in(&state, &mut plan, |h| unhooked.push(h));
    assert!(state.get().enabled());
    assert_eq!(state.get().active_target(), Some(hwnd_a));
    assert_eq!(state.get().hook, Some(2));
    // Double commit and drop after commit are no-ops.
    commit_in(&state, &mut plan, |h| unhooked.push(h));
    discard_plan(&mut plan, |h| unhooked.push(h));
    assert_eq!(unhooked, [1]);

    // On -> On reuses the existing hook without installing a second one.
    let mut installed_again = false;
    let mut plan = prepare_in(&state, hwnd_b, true, false, || {
        installed_again = true;
        Ok(99)
    })
    .unwrap();
    assert!(!installed_again);
    commit_in(&state, &mut plan, |h| unhooked.push(h));
    assert!(state.get().enabled());
    assert_eq!(state.get().hook, Some(2));
    assert_eq!(state.get().active_target(), Some(hwnd_b));

    // On -> Off rolled back: existing active takeover stays intact.
    let mut plan = prepare_in(&state, hwnd_b, false, false, || unreachable!()).unwrap();
    assert!(state.get().enabled());
    discard_plan(&mut plan, |h| unhooked.push(h));
    assert!(state.get().enabled());
    assert_eq!(unhooked, [1]);

    // On -> Off committed: unhooks and hands Win+V back to Windows.
    let mut plan = prepare_in(&state, hwnd_b, false, false, || unreachable!()).unwrap();
    commit_in(&state, &mut plan, |h| unhooked.push(h));
    assert!(!state.get().enabled());
    assert_eq!(unhooked, [1, 2]);

    // Re-enable, dirty the filter, then explicit stop() clears hook, target, and filter.
    let mut plan = prepare_in(&state, hwnd_a, true, false, || {
        let id = next_id;
        next_id += 1;
        Ok(id)
    })
    .unwrap();
    commit_in(&state, &mut plan, |h| unhooked.push(h));
    let mut s = state.get();
    s.filter.swallowed_v = true;
    state.set(s);
    stop_in(&state, |h| unhooked.push(h));
    stop_in(&state, |h| unhooked.push(h));
    assert!(!state.get().enabled());
    assert!(!state.get().filter.swallowed_v);
    assert_eq!(unhooked, [1, 2, 3]);
}

#[test]
fn install_failure_is_fatal_on_apply_and_tolerated_on_startup() {
    let state = Cell::new(State::<u32>::new());
    let hwnd = HWND(1usize as _);

    assert!(prepare_in(&state, hwnd, true, false, || Err(Error::from(E_FAIL))).is_err());
    assert!(!state.get().enabled());
    assert!(prepare_in(&state, HWND::default(), true, false, || Ok(1)).is_err());

    let mut startup_plan =
        prepare_in(&state, hwnd, true, true, || Err(Error::from(E_FAIL))).unwrap();
    let mut unhooked = Vec::new();
    commit_in(&state, &mut startup_plan, |h| unhooked.push(h));
    assert!(!state.get().enabled());
    assert!(unhooked.is_empty());
}
