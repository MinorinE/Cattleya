//! Opt-in exact Win+V takeover on the UI thread via `WH_KEYBOARD_LL`.
//!
//! No DLL is injected, only `VK_V` is inspected, and no keystrokes are stored
//! or logged. The hook only exists while committed and enabled, and only posts
//! `WM_TOGGLE` back to the target UI window.

use std::cell::Cell;
use std::mem::{replace, size_of};

use windows::core::{Error, Result};
use windows::Win32::Foundation::{E_INVALIDARG, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL,
    VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, PostMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HC_ACTION,
    HHOOK, KBDLLHOOKSTRUCT, KBDLLHOOKSTRUCT_FLAGS, LLKHF_ALTDOWN, LLKHF_INJECTED,
    LLKHF_LOWER_IL_INJECTED, WH_KEYBOARD_LL, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN,
    WM_SYSKEYUP,
};

pub(crate) const WM_TOGGLE: u32 = WM_APP + 42;

// Unassigned virtual key used to cancel the solo-Win Start Menu trigger after
// suppressing `V` while `LWin`/`RWin` is held.
const MENU_MASK_VK: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyKind {
    Down,
    Up,
}

impl KeyKind {
    fn from_message(message: u32) -> Option<Self> {
        match message {
            WM_KEYDOWN | WM_SYSKEYDOWN => Some(Self::Down),
            WM_KEYUP | WM_SYSKEYUP => Some(Self::Up),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Modifiers {
    win: bool,
    other: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Pass,
    Suppress,
    Trigger,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Filter {
    swallowed_v: bool,
}

impl Filter {
    const fn new() -> Self {
        Self { swallowed_v: false }
    }

    fn handle(&mut self, vk: u32, kind: KeyKind, injected: bool, mods: Modifiers) -> Action {
        if injected || vk != u32::from(VK_V.0) {
            return Action::Pass;
        }
        // A press belongs to one recipient through key-up. In particular, a
        // held V must not start typing when Win is released before it.
        if self.swallowed_v {
            if kind == KeyKind::Up { self.swallowed_v = false; }
            return Action::Suppress;
        }
        if kind == KeyKind::Down && mods.win && !mods.other {
            self.swallowed_v = true;
            Action::Trigger
        } else {
            Action::Pass
        }
    }
}

#[derive(Clone, Copy)]
struct State<H: Copy> {
    hook: Option<H>,
    target: HWND,
    filter: Filter,
}

impl<H: Copy> State<H> {
    const fn new() -> Self {
        Self {
            hook: None,
            target: HWND(std::ptr::null_mut()),
            filter: Filter::new(),
        }
    }

    fn enabled(&self) -> bool {
        self.hook.is_some() && !self.target.0.is_null()
    }

    fn active_target(&self) -> Option<HWND> {
        self.enabled().then_some(self.target)
    }
}

enum Plan<H> {
    Noop,
    Disable,
    Keep(HWND),
    Enable { target: HWND, hook: H },
}

fn prepare_in<H: Copy>(
    state: &Cell<State<H>>,
    hwnd: HWND,
    enable: bool,
    startup: bool,
    install: impl FnOnce() -> Result<H>,
) -> Result<Plan<H>> {
    if !enable {
        return Ok(Plan::Disable);
    }
    if hwnd.0.is_null() {
        if startup {
            crate::log(format_args!("WARN Win+V: missing target window"));
            return Ok(Plan::Disable);
        }
        return Err(Error::new(E_INVALIDARG, "Win+V: missing target window"));
    }
    if state.get().hook.is_some() {
        return Ok(Plan::Keep(hwnd));
    }
    match install() {
        Ok(hook) => Ok(Plan::Enable { target: hwnd, hook }),
        Err(err) if startup => {
            crate::log(format_args!("WARN Win+V: cannot install hook ({err})"));
            Ok(Plan::Disable)
        }
        Err(err) => Err(Error::new(err.code(), format!("Win+V: cannot install hook ({err})"))),
    }
}

fn commit_in<H: Copy>(state: &Cell<State<H>>, plan: &mut Plan<H>, mut unhook: impl FnMut(H)) {
    match replace(plan, Plan::Noop) {
        Plan::Noop => {}
        Plan::Disable => stop_in(state, unhook),
        Plan::Keep(target) => {
            let mut current = state.get();
            if current.hook.is_some() {
                current.target = target;
                state.set(current);
            }
        }
        Plan::Enable { target, hook } => {
            let previous = state.replace(State {
                hook: Some(hook),
                target,
                filter: Filter::new(),
            });
            if let Some(old) = previous.hook {
                unhook(old);
            }
        }
    }
}

fn discard_plan<H: Copy>(plan: &mut Plan<H>, mut unhook: impl FnMut(H)) {
    if let Plan::Enable { hook, .. } = replace(plan, Plan::Noop) {
        unhook(hook);
    }
}

fn stop_in<H: Copy>(state: &Cell<State<H>>, mut unhook: impl FnMut(H)) {
    let previous = state.replace(State::new());
    if let Some(hook) = previous.hook {
        unhook(hook);
    }
}

thread_local! {
    static STATE: Cell<State<HHOOK>> = const { Cell::new(State::new()) };
    static IN_CALLBACK: Cell<bool> = const { Cell::new(false) };
}

pub(crate) struct Change {
    plan: Plan<HHOOK>,
}

impl Change {
    pub(crate) const fn noop() -> Self {
        Self { plan: Plan::Noop }
    }

    pub(crate) fn commit(&mut self) {
        STATE.with(|slot| commit_in(slot, &mut self.plan, |hook| unhook(hook, "unhook Win+V")));
    }
}

impl Drop for Change {
    fn drop(&mut self) {
        discard_plan(&mut self.plan, |hook| unhook(hook, "discard staged Win+V"));
    }
}

pub(crate) fn enabled() -> bool {
    STATE.with(|slot| slot.get().enabled())
}

// A lock or desktop switch may discard the matching key-up event.
pub(crate) fn reset_press() {
    let mut current = STATE.get();
    current.filter = Filter::new();
    STATE.set(current);
}

pub(crate) fn stop() {
    STATE.with(|slot| stop_in(slot, |hook| unhook(hook, "unhook Win+V")));
}

pub(crate) unsafe fn prepare(hwnd: HWND, enable: bool, startup: bool) -> Result<Change> {
    let plan = STATE.with(|slot| prepare_in(slot, hwnd, enable, startup, || unsafe { install_hook() }))?;
    Ok(Change { plan })
}

unsafe fn install_hook() -> Result<HHOOK> {
    let instance = GetModuleHandleW(None).ok().map_or(HINSTANCE::default(), HINSTANCE::from);
    SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), instance, 0)
}

fn unhook(hook: HHOOK, label: &str) {
    unsafe { crate::warn(label, UnhookWindowsHookEx(hook)); }
}

fn is_injected(flags: KBDLLHOOKSTRUCT_FLAGS) -> bool {
    (flags.0 & (LLKHF_INJECTED.0 | LLKHF_LOWER_IL_INJECTED.0)) != 0
}

fn live_modifiers(flags: KBDLLHOOKSTRUCT_FLAGS) -> Modifiers {
    let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(i32::from(vk.0)) } < 0;
    Modifiers {
        win: down(VK_LWIN) || down(VK_RWIN),
        other: (flags.0 & LLKHF_ALTDOWN.0) != 0
            || down(VK_CONTROL)
            || down(VK_LCONTROL)
            || down(VK_RCONTROL)
            || down(VK_MENU)
            || down(VK_LMENU)
            || down(VK_RMENU)
            || down(VK_SHIFT)
            || down(VK_LSHIFT)
            || down(VK_RSHIFT),
    }
}

unsafe fn mask_start_menu() {
    let down = KEYBDINPUT { wVk: MENU_MASK_VK, ..Default::default() };
    let up = KEYBDINPUT { wVk: MENU_MASK_VK, dwFlags: KEYEVENTF_KEYUP, ..Default::default() };
    let inputs = [
        INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: down } },
        INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: up } },
    ];
    let _ = SendInput(&inputs, size_of::<INPUT>() as i32);
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 || lparam.0 == 0 {
        return CallNextHookEx(HHOOK::default(), code, wparam, lparam);
    }
    let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
    if kb.vkCode != u32::from(VK_V.0) || is_injected(kb.flags) {
        return CallNextHookEx(HHOOK::default(), code, wparam, lparam);
    }
    if IN_CALLBACK.replace(true) {
        return CallNextHookEx(HHOOK::default(), code, wparam, lparam);
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            IN_CALLBACK.set(false);
        }
    }
    let _guard = Guard;

    let Some(target) = STATE.with(|slot| slot.get().active_target()) else {
        return CallNextHookEx(HHOOK::default(), code, wparam, lparam);
    };
    let Some(kind) = KeyKind::from_message(wparam.0 as u32) else {
        return CallNextHookEx(HHOOK::default(), code, wparam, lparam);
    };
    let mods = live_modifiers(kb.flags);
    let action = STATE.with(|slot| {
        let mut state = slot.get();
        let action = state.filter.handle(kb.vkCode, kind, false, mods);
        slot.set(state);
        action
    });
    match action {
        Action::Pass => CallNextHookEx(HHOOK::default(), code, wparam, lparam),
        Action::Suppress => LRESULT(1),
        Action::Trigger => {
            if PostMessageW(target, WM_TOGGLE, WPARAM(0), LPARAM(0)).is_err() {
                reset_press();
                return CallNextHookEx(HHOOK::default(), code, wparam, lparam);
            }
            mask_start_menu();
            LRESULT(1)
        }
    }
}

#[cfg(test)]
mod tests;
