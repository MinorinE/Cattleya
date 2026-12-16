use crate::{
    config::{self, CardStyle, DockMode},
    frame::{modal, redraw, sync_dock_timer, sync_window_timer, PACE},
    interaction::{
        clear_pointer, dismiss_deep, dock_pinned, monitor_bounds, open_module,
        save_position, toggle_dock_pin,
    },
    log, reload, render::{self, ActiveModule, Pace}, reposition_dock, set_click_through, settings, smtc,
    sync_audio, warn, CONFIG, MAIN_HWND, RENDERER,
};
use std::{cell::Cell, io, os::windows::ffi::OsStrExt, path::Path, sync::{Mutex, MutexGuard}};
use windows::{
    core::{w, Error, Result, PCWSTR, PWSTR},
    Win32::{
        Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND,
            ERROR_SUCCESS, HANDLE, HINSTANCE, HWND, LPARAM, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            CreateBitmap, CreateDIBSection, DeleteObject, GetMonitorInfoW, MonitorFromWindow,
            BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        },
        System::Registry::{RegCloseKey, RegDeleteKeyValueW, RegOpenKeyExW,
            RegQueryValueExW, RegSetKeyValueW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
            REG_SZ, REG_VALUE_TYPE},
        System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION},
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, RegisterHotKey, SendInput, UnregisterHotKey, HOT_KEY_MODIFIERS,
                MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
                KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CONTROL, VK_F1,
                VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_SPACE,
            },
            Shell::{Shell_NotifyIconW, NOTIFYICONDATAW, NOTIFY_ICON_MESSAGE, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIF_MESSAGE, NIF_ICON, NIF_TIP},
            WindowsAndMessaging::*,
        },
    },
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Hotkey {
    modifiers: Vec<VIRTUAL_KEY>,
    key: VIRTUAL_KEY,
}

pub(crate) fn parse_hotkey(spec: &str) -> Option<Hotkey> {
    let mut parts = spec.split('+').map(str::trim);
    let name = parts.next_back()?;
    let key = match name.as_bytes() {
        [ch] if ch.is_ascii_alphanumeric() => VIRTUAL_KEY(u16::from(ch.to_ascii_uppercase())),
        [b'f' | b'F', n @ b'1'..=b'9'] => VIRTUAL_KEY(VK_F1.0 + u16::from(*n - b'1')),
        [b'f' | b'F', b'1', n @ b'0'..=b'2'] => VIRTUAL_KEY(VK_F1.0 + 9 + u16::from(*n - b'0')),
        _ if name.eq_ignore_ascii_case("space") => VK_SPACE,
        _ => return None,
    };
    let mut modifiers = Vec::with_capacity(4);
    for part in parts {
        let vk = if part.eq_ignore_ascii_case("ctrl") {
            VK_CONTROL
        } else if part.eq_ignore_ascii_case("alt") {
            VK_MENU
        } else if part.eq_ignore_ascii_case("shift") {
            VK_SHIFT
        } else if part.eq_ignore_ascii_case("win") {
            VK_LWIN
        } else {
            return None;
        };
        if modifiers.contains(&vk) { return None; }
        modifiers.push(vk);
    }
    // Never type a bare character into whichever app happens to have focus.
    if modifiers.is_empty() { return None; }
    Some(Hotkey { modifiers, key })
}

#[derive(Clone, Copy, Debug)]
enum Shortcut { Toggle, PlayPause, Open(ActiveModule) }

type HotkeyBinding = Option<(Shortcut, u32)>;
// Up to four existing chords plus four new chords staged before Apply commits.
const HOTKEY_SLOTS: usize = 8;

// Keep outbound player keys out of our own global shortcuts even during a
// settings preview. The worker can skip a send during a registration change;
// WM_HOTKEY dispatch uses only the committed UI-thread snapshot.
static RESERVED: Mutex<[u32; HOTKEY_SLOTS]> = Mutex::new([0; HOTKEY_SLOTS]);

thread_local! {
    static REGISTERED: Cell<[HotkeyBinding; HOTKEY_SLOTS]> = const { Cell::new([None; HOTKEY_SLOTS]) };
    static HIDDEN_BY_TOGGLE: Cell<bool> = const { Cell::new(false) };
}

fn global_chord(spec: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    parse_hotkey(spec)?.chord()
}

impl Hotkey {
    fn chord(&self) -> Option<(HOT_KEY_MODIFIERS, u32)> {
        let mut flags = HOT_KEY_MODIFIERS::default();
        for &vk in &self.modifiers {
            flags |= match vk {
                VK_CONTROL => MOD_CONTROL,
                VK_MENU => MOD_ALT,
                VK_SHIFT => MOD_SHIFT,
                VK_LWIN => MOD_WIN,
                _ => return None,
            };
        }
        Some((flags, u32::from(self.key.0)))
    }
}

fn requested_hotkeys(config: Option<&config::Config>, startup: bool) -> Result<[HotkeyBinding; 4]> {
    let mut requested = [None; 4];
    let Some(c) = config else { return Ok(requested); };
    let bindings = [
        (Shortcut::Toggle, "Toggle", &c.hotkey_toggle),
        (Shortcut::PlayPause, "Play-Pause", &c.hotkey_play_pause),
        (Shortcut::Open(ActiveModule::Todo), "Todo", &c.hotkey_todo),
        (Shortcut::Open(ActiveModule::Clipboard), "Clips", &c.hotkey_clipboard),
    ];
    let favorite = global_chord(&c.favorite_hotkey);
    for (index, (action, name, spec)) in bindings.into_iter().enumerate() {
        if spec.is_empty() || matches!(action, Shortcut::Open(module) if !module.enabled(c)) {
            continue;
        }
        let Some((flags, key)) = global_chord(spec) else {
            return Err(Error::new(windows::Win32::Foundation::E_INVALIDARG, format!("{name}: invalid shortcut {spec}")));
        };
        let chord = (key << 16) | flags.0;
        if favorite == Some((flags, key)) || requested.iter().flatten().any(|&(_, k)| k == chord) {
            if startup {
                log(format_args!("WARN {name}: duplicate shortcut"));
                continue;
            }
            return Err(Error::new(windows::Win32::Foundation::E_INVALIDARG,
                format!("{name}: shortcut {spec} is assigned more than once")));
        }
        requested[index] = Some((action, chord));
    }
    Ok(requested)
}

pub(crate) struct HotkeyChange {
    hwnd: HWND,
    reserved: MutexGuard<'static, [u32; HOTKEY_SLOTS]>,
    next: [HotkeyBinding; HOTKEY_SLOTS],
    added: u8,
}

impl HotkeyChange {
    pub(crate) unsafe fn commit(mut self) {
        let old = REGISTERED.replace(self.next);
        *self.reserved = self.next.map(|v| v.map_or(0, |(_, chord)| chord));
        self.added = 0;
        for (id, previous) in old.into_iter().enumerate() {
            if previous.is_some() && self.next[id].is_none() {
                warn("unregister old hotkey", UnregisterHotKey(self.hwnd, id as i32));
            }
        }
        let has_toggle = self.next.iter().flatten().any(|(action, _)| matches!(action, Shortcut::Toggle));
        let hwnd = self.hwnd;
        drop(self);
        if !has_toggle && HIDDEN_BY_TOGGLE.replace(false) {
            warn("restore card", sync_fullscreen(hwnd));
        }
    }
}

impl Drop for HotkeyChange {
    fn drop(&mut self) {
        for id in 0..HOTKEY_SLOTS {
            if self.added & (1 << id) != 0 {
                unsafe { warn("discard new hotkey", UnregisterHotKey(self.hwnd, id as i32)); }
            }
        }
    }
}

pub(crate) unsafe fn prepare_hotkeys(hwnd: HWND, config: Option<&config::Config>, startup: bool) -> Result<HotkeyChange> {
    let reserved = RESERVED.try_lock().map_err(|_| Error::new(
        windows::Win32::Foundation::E_FAIL, "Shortcuts busy, try again"))?;
    let old = REGISTERED.get();
    let mut change = HotkeyChange { hwnd, reserved, next: [None; HOTKEY_SLOTS], added: 0 };
    for (action, chord) in requested_hotkeys(config, startup)?.into_iter().flatten() {
        // Keep previously registered chords reserved, even when two actions swap.
        if let Some(id) = old.iter().position(|v| v.is_some_and(|(_, key)| key == chord)) {
            change.next[id] = Some((action, chord));
        } else {
            let Some(id) = (0..HOTKEY_SLOTS).find(|&i| old[i].is_none() && change.next[i].is_none()) else {
                return Err(Error::from(windows::Win32::Foundation::E_FAIL));
            };
            let flags = HOT_KEY_MODIFIERS(chord & 0xffff);
            if let Err(err) = RegisterHotKey(hwnd, id as i32, flags | MOD_NOREPEAT, chord >> 16) {
                // Startup has no previous bindings to protect. Keep the usable ones.
                if startup {
                    log(format_args!("WARN {action:?}: cannot register shortcut ({err})"));
                    continue;
                }
                return Err(Error::new(err.code(), format!("{action:?}: cannot register shortcut ({err})")));
            }
            change.added |= 1 << id;
            change.next[id] = Some((action, chord));
        }
    }
    Ok(change)
}

pub(crate) unsafe fn sync_hotkeys(hwnd: HWND, config: Option<&config::Config>) -> Result<()> {
    prepare_hotkeys(hwnd, config, config.is_some())?.commit();
    Ok(())
}

pub(crate) unsafe fn on_hotkey(hwnd: HWND, id: usize, chord: LPARAM) -> Result<()> {
    let Some(Some((action, expected))) = REGISTERED.get().get(id).copied() else { return Ok(()) };
    if (chord.0 as u32 & !MOD_NOREPEAT.0) != expected { return Ok(()); }
    if matches!(action, Shortcut::PlayPause) {
        crate::interaction::send_media(smtc::MediaCommand::PlayPause);
        return Ok(());
    }
    let (locked, floating, hide_fullscreen) = CONFIG.with(|slot| {
        let c = slot.borrow();
        (c.click_through, c.dock_mode.is_free(), c.hide_on_fullscreen)
    });
    if locked || crate::inline_edit::is_open() || crate::interaction::pointer_busy()
        || crate::runtime::switching() || (hide_fullscreen && foreground_fullscreen(hwnd)) {
        return Ok(());
    }
    let hide = matches!(action, Shortcut::Toggle) && floating && !HIDDEN_BY_TOGGLE.get();
    if !set_manual_hidden(hwnd, hide)? { return Ok(()); }
    crate::notice::dismiss();
    if let Shortcut::Open(module) = action { return open_module(hwnd, module); }
    let _ = SetForegroundWindow(hwnd);
    if floating { return Ok(()); }
    crate::interaction::toggle_card();
    redraw(hwnd)
}

unsafe fn set_manual_hidden(hwnd: HWND, hidden: bool) -> Result<bool> {
    HIDDEN_BY_TOGGLE.set(hidden);
    sync_fullscreen(hwnd)?;
    Ok(!FULLSCREEN_HIDDEN.get())
}

unsafe fn open_tray_module(hwnd: HWND, module: ActiveModule) -> Result<()> {
    // An explicit tray selection can restore a manually hidden card, but
    // should not override the user's fullscreen suppression setting.
    if set_manual_hidden(hwnd, false)? { open_module(hwnd, module)?; }
    Ok(())
}

fn key_event(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let mut key = KEYBDINPUT { wVk: vk, ..Default::default() };
    if up { key.dwFlags = KEYEVENTF_KEYUP; }
    if vk == VK_LWIN { key.dwFlags |= KEYEVENTF_EXTENDEDKEY; }
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: key } }
}

impl Hotkey {
    fn dispatch(&self, mut send: impl FnMut(&[INPUT]) -> usize) -> bool {
        let keys = self.modifiers.iter().copied().chain([self.key]);
        let events: Vec<_> = keys.clone().map(|vk| key_event(vk, false))
            .chain(keys.rev().map(|vk| key_event(vk, true)))
            .collect();
        let sent = send(&events);
        if sent == events.len() { return true; }
        if sent > 0 {
            // A short write may end mid-chord. Only release keys still down;
            // never retry a missed key-down and accidentally trigger the action.
            let held = sent.min(events.len() - sent);
            send(&events[events.len() - held..]);
        }
        false
    }
}

pub(crate) unsafe fn send_hotkey(spec: &str) -> bool {
    let Some(hotkey) = parse_hotkey(spec) else { return false; };
    // Avoid releasing the user's keys or triggering a different combination.
    for key in [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN, hotkey.key] {
        if GetAsyncKeyState(i32::from(key.0)) < 0 { return false; }
    }
    let Ok(keys) = RESERVED.try_lock() else { return false };
    let Some((flags, key)) = hotkey.chord() else { return false };
    let chord = (key << 16) | flags.0;
    if keys.contains(&chord) { return false; }
    hotkey.dispatch(|events| SendInput(events, std::mem::size_of::<INPUT>() as i32) as usize)
}

#[cfg(test)]
mod hotkey_tests {
    use super::*;

    #[test]
    fn parses_case_whitespace_digits_and_function_keys() {
        assert_eq!(parse_hotkey("  cTrL + Alt + l "), Some(Hotkey {
            modifiers: vec![VK_CONTROL, VK_MENU], key: VIRTUAL_KEY(b'L' as u16),
        }));
        assert_eq!(parse_hotkey("win + SHIFT + 0"), Some(Hotkey {
            modifiers: vec![VK_LWIN, VK_SHIFT], key: VIRTUAL_KEY(b'0' as u16),
        }));
        for n in 1..=12 {
            let chord = parse_hotkey(&format!("Ctrl+f{n}"));
            assert_eq!(chord.map(|v| v.key), Some(VIRTUAL_KEY(VK_F1.0 + n - 1)));
        }
        assert_eq!(parse_hotkey("ALT+Space").map(|v| v.key), Some(VK_SPACE));
    }

    #[test]
    fn global_chords_map_modifiers_and_virtual_keys() {
        assert_eq!(global_chord("Alt+Shift+C"), Some((MOD_ALT | MOD_SHIFT, 0x43)));
        assert_eq!(global_chord("ctrl + ALT + p"), Some((MOD_CONTROL | MOD_ALT, 0x50)));
        assert_eq!(global_chord("Win+Alt+T"), Some((MOD_WIN | MOD_ALT, 0x54)));
        assert_eq!(global_chord("ctrl+0"), Some((MOD_CONTROL, 0x30)));
        assert_eq!(global_chord("shift+Space"), Some((MOD_SHIFT, 0x20)));
        assert_eq!(global_chord("Win+F12"), Some((MOD_WIN, 0x7B)));
        for bad in ["", "X", "Alt+Alt+C", "Win+F13", "Ctrl++P"] {
            assert_eq!(global_chord(bad), None);
        }
    }

    #[test]
    fn tray_module_selection_restores_a_manually_hidden_card() -> Result<()> {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        CONFIG.set(config::Config { dock_mode: DockMode::Floating, hide_on_fullscreen: false,
            enable_shelf: true, ..Default::default() });
        unsafe {
            let instance = HINSTANCE::from(GetModuleHandleW(None)?);
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP,
                -30000, -30000, 224, 126, None, None, instance, None)?;
            assert!(!set_manual_hidden(hwnd, true)?);
            assert!(FULLSCREEN_HIDDEN.get());
            open_tray_module(hwnd, ActiveModule::Shelf)?;
            assert!(!HIDDEN_BY_TOGGLE.get() && !FULLSCREEN_HIDDEN.get());
            assert!(IsWindowVisible(hwnd).as_bool());
            assert_eq!(crate::interaction::MODULE.get(), ActiveModule::Shelf);
            assert!(crate::interaction::DEEP.get());
            DestroyWindow(hwnd)?;
        }
        Ok(())
    }

    #[test]
    fn settings_reject_duplicate_chords_independent_of_modifier_order() {
        let mut c = config::Config { hotkey_toggle: "Ctrl+Alt+P".into(),
            hotkey_play_pause: "alt+CTRL+p".into(), ..Default::default() };
        assert!(requested_hotkeys(Some(&c), false).is_err());
        assert!(requested_hotkeys(Some(&c), true).is_ok_and(|keys| keys.into_iter().flatten().count() == 1));
        c.hotkey_play_pause = "Ctrl+Alt+Q".into();
        let Ok(requested) = requested_hotkeys(Some(&c), false) else { panic!("distinct chords rejected"); };
        assert_eq!(requested.into_iter().flatten().count(), 2);
    }

    #[test]
    fn disabled_modules_do_not_claim_keys_and_favorite_cannot_loop_back() {
        let mut c = config::Config {
            hotkey_todo: "Ctrl+Alt+X".into(), hotkey_clipboard: "Alt+Ctrl+x".into(),
            enable_todo: false, enable_clipboard: true, ..Default::default()
        };
        for startup in [true, false] {
            let Ok(keys) = requested_hotkeys(Some(&c), startup) else { panic!("inactive conflict") };
            assert!(keys[2].is_none());
            assert!(matches!(keys[3], Some((Shortcut::Open(ActiveModule::Clipboard), _))));
        }
        c.favorite_hotkey = " CTRL + alt + X ".into();
        assert!(requested_hotkeys(Some(&c), false).is_err());
        assert!(requested_hotkeys(Some(&c), true).is_ok_and(|keys| keys[3].is_none()));
    }

    #[test]
    fn rejects_disabled_incomplete_or_ambiguous_chords() {
        for spec in ["", " ", "Ctrl", "Ctrl+", "L", "+L", "Ctrl++L", "Ctrl+L+X",
            "Ctrl+ctrl+L", "Ctrl+Alt", "Meta+A", "Alt+F0", "Win+F13", "Alt+F01", "Alt+中"] {
            assert!(parse_hotkey(spec).is_none(), "{spec}");
        }
    }

    #[test]
    fn sends_one_balanced_chord_and_releases_only_unmatched_downs_on_short_write() {
        let Some(chord) = parse_hotkey("Ctrl+Alt+L") else { panic!("invalid default hotkey") };
        let key = VIRTUAL_KEY(b'L' as u16);
        let expected = [(VK_CONTROL, false), (VK_MENU, false), (key, false),
            (key, true), (VK_MENU, true), (VK_CONTROL, true)];
        for (sent, held) in [0, 1, 2, 3, 2, 1, 0].into_iter().enumerate() {
            let mut calls = 0;
            let ok = chord.dispatch(|events| {
                let actual: Vec<_> = events.iter().map(|e| {
                    assert_eq!(e.r#type, INPUT_KEYBOARD);
                    let k = unsafe { e.Anonymous.ki };
                    (k.wVk, k.dwFlags == KEYEVENTF_KEYUP)
                }).collect();
                calls += 1;
                if calls == 1 {
                    assert_eq!(actual.as_slice(), &expected[..]);
                    sent
                } else {
                    assert_eq!(actual.as_slice(), &expected[expected.len() - held..]);
                    events.len()
                }
            });
            assert_eq!(ok, sent == expected.len());
            assert_eq!(calls, if held == 0 { 1 } else { 2 });
        }
    }
}

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: PCWSTR = w!("Cattleya");

#[derive(PartialEq, Eq)]
struct AutostartValue {
    kind: REG_VALUE_TYPE,
    data: Vec<u8>,
}

impl AutostartValue {
    fn command(exe: &Path) -> Self {
        let data = std::iter::once(b'"' as u16).chain(exe.as_os_str().encode_wide())
            .chain([b'"' as u16, 0]).flat_map(u16::to_le_bytes).collect();
        Self { kind: REG_SZ, data }
    }
}

pub(crate) fn autostart_enabled() -> io::Result<bool> {
    Ok(autostart_value()? == Some(AutostartValue::command(&std::env::current_exe()?)))
}

fn autostart_value() -> io::Result<Option<AutostartValue>> {
    struct RunKey(HKEY);
    impl Drop for RunKey {
        fn drop(&mut self) { unsafe { let _ = RegCloseKey(self.0); } }
    }
    let mut handle = HKEY::default();
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, 0, KEY_QUERY_VALUE, &mut handle) };
    match status {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return Ok(None),
        ERROR_SUCCESS => {}
        err => return Err(io::Error::from_raw_os_error(err.0 as i32)),
    }
    let key = RunKey(handle);
    let mut size = 0;
    let status = unsafe { RegQueryValueExW(key.0, RUN_NAME, None, None, None, Some(&mut size)) };
    match status {
        ERROR_FILE_NOT_FOUND => return Ok(None),
        ERROR_SUCCESS => {}
        err => return Err(io::Error::from_raw_os_error(err.0 as i32)),
    }
    let mut kind = REG_VALUE_TYPE::default();
    let mut data = Vec::new();
    data.try_reserve_exact(size as usize).map_err(io::Error::other)?;
    data.resize(size as usize, 0);
    let status = unsafe { RegQueryValueExW(key.0, RUN_NAME, None, Some(&mut kind),
        Some(data.as_mut_ptr()), Some(&mut size)) };
    if status != ERROR_SUCCESS { return Err(io::Error::from_raw_os_error(status.0 as i32)); }
    data.truncate(size as usize);
    Ok(Some(AutostartValue { kind, data }))
}

pub(crate) struct AutostartChange {
    previous: Option<AutostartValue>,
    written: Option<AutostartValue>,
}

impl AutostartChange {
    fn plan(previous: Option<AutostartValue>, command: AutostartValue, enabled: bool) -> io::Result<Self> {
        // Enabling explicitly adopts this executable. Disabling never removes another copy.
        if !enabled && previous.as_ref().is_some_and(|v| *v != command) {
            return Err(io::Error::other("Startup entry belongs to another executable"));
        }
        Ok(Self { previous, written: enabled.then_some(command) })
    }

    fn rollback_target(&self, current: Option<AutostartValue>) -> io::Result<Option<&AutostartValue>> {
        if current != self.written {
            return Err(io::Error::other("Startup entry changed; rollback cancelled"));
        }
        Ok(self.previous.as_ref())
    }
}

pub(crate) fn change_autostart(enabled: bool) -> io::Result<AutostartChange> {
    let command = AutostartValue::command(&std::env::current_exe()?);
    let change = AutostartChange::plan(autostart_value()?, command, enabled)?;
    if change.previous != change.written { set_autostart(change.written.as_ref())?; }
    Ok(change)
}

pub(crate) fn restore_autostart(change: AutostartChange) -> io::Result<()> {
    if change.previous == change.written { return Ok(()); }
    set_autostart(change.rollback_target(autostart_value()?)?)
}

fn set_autostart(value: Option<&AutostartValue>) -> io::Result<()> {
    let status = if let Some(v) = value {
        unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, v.kind.0,
                Some(v.data.as_ptr().cast()), v.data.len() as u32)
        }
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME) }
    };
    if status == ERROR_SUCCESS
        || (value.is_none() && matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND)) {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status.0 as i32))
    }
}

#[cfg(test)]
mod autostart_tests {
    use super::*;

    #[test]
    fn quotes_unicode_executable_and_terminates_reg_sz() {
        let path = Path::new(r"C:\音乐 播放\cattleya.exe");
        let expected: Vec<u16> = "\"C:\\音乐 播放\\cattleya.exe\"\0".encode_utf16().collect();
        let command = AutostartValue::command(path);
        assert_eq!(command.kind, REG_SZ);
        assert_eq!(command.data, expected.into_iter().flat_map(u16::to_le_bytes).collect::<Vec<_>>());
    }

    #[test]
    fn stale_autostart_disable_and_rollback_never_own_a_different_value() -> io::Result<()> {
        let ours = || AutostartValue::command(Path::new("our.exe"));
        let other = || AutostartValue::command(Path::new("other.exe"));
        assert!(AutostartChange::plan(Some(other()), ours(), false).is_err());
        let disabled = AutostartChange::plan(Some(ours()), ours(), false)?;
        assert!(disabled.written.is_none());
        assert!(disabled.rollback_target(None)? == Some(&ours()));
        assert!(disabled.rollback_target(Some(other())).is_err());
        let enabled = AutostartChange::plan(None, ours(), true)?;
        assert!(enabled.rollback_target(Some(other())).is_err());
        assert!(enabled.rollback_target(Some(ours()))?.is_none());
        Ok(())
    }
}

pub(crate) const WM_APP_SYNC_FOREGROUND: u32 = WM_APP + 5;
pub(crate) const WM_APP_TRAY: u32 = WM_APP + 3;

thread_local! {
    pub(crate) static FULLSCREEN_HIDDEN: Cell<bool> = const { Cell::new(false) };
    static TRAY: Cell<Option<Tray>> = const { Cell::new(None) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
}

type WinEventProc = unsafe extern "system" fn(HANDLE, u32, HWND, i32, i32, u32, u32);

#[link(name = "user32")]
extern "system" {
    fn SetWinEventHook(min: u32, max: u32, module: HINSTANCE, proc: WinEventProc, pid: u32, tid: u32, flags: u32) -> HANDLE;
    fn UnhookWinEvent(hook: HANDLE) -> i32;
}

#[link(name = "dwmapi")]
extern "system" {
    fn DwmGetWindowAttribute(hwnd: HWND, attribute: u32, value: *mut core::ffi::c_void, size: u32) -> i32;
}

const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;
const DWMWA_CLOAKED: u32 = 14;

const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const EVENT_SYSTEM_CAPTUREEND: u32 = 0x0009;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;

pub(crate) struct EventHooks([HANDLE; 2]);

impl Drop for EventHooks {
    fn drop(&mut self) {
        for &hook in self.0.iter().rev() {
            if !hook.is_invalid() { unsafe { UnhookWinEvent(hook); } }
        }
    }
}

pub(crate) unsafe fn install_event_hooks() -> EventHooks {
    EventHooks([
        SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_CAPTUREEND, HINSTANCE::default(),
            on_win_event, 0, 0, WINEVENT_OUTOFCONTEXT),
        SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, HINSTANCE::default(),
            on_win_event, 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS),
    ])
}

pub(crate) unsafe fn raise_above_taskbar(hwnd: HWND) {
    if FULLSCREEN_HIDDEN.get() || !IsWindow(hwnd).as_bool() {
        return;
    }
    if CONFIG.with(|slot| { let c = slot.borrow(); !c.always_on_top || c.dock_mode != DockMode::Island }) {
        return;
    }
    let Ok(tray) = FindWindowW(w!("Shell_TrayWnd"), None) else {
        return;
    };
    let mut cur = GetWindow(hwnd, GW_HWNDPREV);
    while let Ok(prev) = cur {
        if prev.0.is_null() {
            break;
        }
        if prev == tray {
            let _ = apply_topmost(hwnd, true);
            break;
        }
        cur = GetWindow(prev, GW_HWNDPREV);
    }
}

pub(crate) unsafe fn apply_topmost(hwnd: HWND, enabled: bool) -> Result<()> {
    let order = if enabled { HWND_TOPMOST } else { HWND_NOTOPMOST };
    SetWindowPos(hwnd, order, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)
}

unsafe fn is_explorer_window(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 {
        return false;
    }
    let shell = GetShellWindow();
    if !shell.0.is_null() {
        let mut shell_pid = 0u32;
        GetWindowThreadProcessId(shell, Some(&mut shell_pid));
        if shell_pid != 0 && pid == shell_pid {
            return true;
        }
    }
    let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
        return false;
    };
    let mut path = [0u16; 512];
    let mut len = path.len() as u32;
    let ok = QueryFullProcessImageNameW(
        process,
        PROCESS_NAME_WIN32,
        PWSTR(path.as_mut_ptr()),
        &mut len,
    )
    .is_ok();
    let _ = CloseHandle(process);
    if !ok {
        return false;
    }
    let slice = &path[..(len as usize).min(path.len())];
    let start = slice
        .iter()
        .rposition(|&c| c == b'\\' as u16 || c == b'/' as u16)
        .map_or(0, |i| i + 1);
    let base = &slice[start..];
    base.len() == "explorer.exe".len()
        && base
            .iter()
            .zip("explorer.exe".bytes())
            .all(|(&w, b)| w <= 0x7f && (w as u8).to_ascii_lowercase() == b)
}

unsafe fn foreground_fullscreen(main: HWND) -> bool {
    let fg = GetForegroundWindow();
    if fg.0.is_null()
        || fg == main
        || fg == GetDesktopWindow()
        || fg == GetShellWindow()
        || !IsWindowVisible(fg).as_bool()
        || IsIconic(fg).as_bool()
    {
        return false;
    }
    let ex_style = GetWindowLongPtrW(fg, GWL_EXSTYLE) as u32;
    if (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)) != 0 {
        return false;
    }
    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(
        fg,
        DWMWA_CLOAKED,
        (&mut cloaked as *mut u32).cast(),
        std::mem::size_of::<u32>() as u32,
    ) >= 0
        && cloaked != 0
    {
        return false;
    }
    let mut name = [0u16; 256];
    let len = GetClassNameW(fg, &mut name) as usize;
    if [
        "CattleyaSettingsClass",
        "Progman",
        "WorkerW",
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
        "TaskListThumbnailWnd",
        "XamlExplorerHostIslandWindow",
        "TopLevelWindowForOverflowXamlIsland",
        "NotifyIconOverflowWindow",
        "Windows.UI.Core.CoreWindow",
    ]
    .iter()
    .any(|class| name[..len].iter().copied().eq(class.encode_utf16()))
    {
        return false;
    }
    let mut bounds = RECT::default();
    let has_bounds = DwmGetWindowAttribute(
        fg,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        (&mut bounds as *mut RECT).cast(),
        std::mem::size_of::<RECT>() as u32,
    ) >= 0
        || GetWindowRect(fg, &mut bounds).is_ok();
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !has_bounds
        || !GetMonitorInfoW(MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST), &mut info).as_bool()
    {
        return false;
    }
    let screen = info.rcMonitor;
    if !(bounds.left <= screen.left
        && bounds.top <= screen.top
        && bounds.right >= screen.right
        && bounds.bottom >= screen.bottom)
    {
        return false;
    }
    !is_explorer_window(fg)
}

pub(crate) unsafe fn sync_fullscreen(hwnd: HWND) -> Result<()> {
    let (enabled, topmost, can_hide) = CONFIG.with(|slot| {
        let c = slot.borrow();
        (c.hide_on_fullscreen, c.always_on_top, c.dock_mode.is_free() && !c.click_through)
    });
    // Both hide reasons use the same paint, audio, timer and SWP_SHOWWINDOW gate.
    if !can_hide { HIDDEN_BY_TOGGLE.set(false); }
    let hidden = HIDDEN_BY_TOGGLE.get() || (enabled && foreground_fullscreen(hwnd));
    if FULLSCREEN_HIDDEN.replace(hidden) == hidden { return Ok(()); }
    sync_audio();
    if hidden {
        crate::frame::dismiss_notification();
        dismiss_deep();
        crate::interaction::discard_pointer(hwnd);
        PACE.set(Pace::Idle);
        sync_dock_timer(hwnd, None)?;
        RENDERER.with(|slot| {
            if let Ok(mut state) = slot.try_borrow_mut() {
                if let Some(renderer) = state.as_mut() {
                    renderer.suspend();
                }
            }
        });
        let _ = ShowWindow(hwnd, SW_HIDE);
        sync_window_timer(hwnd)
    } else {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        if topmost { apply_topmost(hwnd, true)?; }
        redraw(hwnd)
    }
}

unsafe extern "system" fn on_win_event(_: HANDLE, event: u32, target: HWND, object: i32, child: i32, _: u32, _: u32) {
    if event == EVENT_OBJECT_LOCATIONCHANGE && (object != 0 || child != 0 || target != GetForegroundWindow()) {
        return;
    }
    if let Some(hwnd) = MAIN_HWND.get() {
        let _ = PostMessageW(hwnd, WM_APP_SYNC_FOREGROUND, WPARAM(0), LPARAM(0));
    }
}

#[derive(Clone, Copy)]
struct Tray { icon: HICON, owned: bool, registered: bool, retries: u8 }

pub(crate) const TRAY_RETRY: usize = 44;

pub(crate) fn click_through_allowed(requested: bool) -> bool {
    requested && TRAY.get().is_some_and(|tray| tray.registered)
}

#[test]
fn click_through_requires_a_working_tray() {
    let mut tray = Tray { icon: HICON::default(), owned: false, registered: false, retries: 3 };
    TRAY.set(Some(tray));
    assert!(!click_through_allowed(true));
    tray.registered = true;
    TRAY.set(Some(tray));
    assert!(click_through_allowed(true));
    assert!(!click_through_allowed(false));
    TRAY.set(None);
}

// Both window classes borrow this handle until shutdown. LoadIconW returns a
// shared resource, while CreateIconIndirect transfers ownership to us.
pub(crate) struct WindowIcon {
    pub(crate) handle: HICON,
    owned: bool,
}

impl Drop for WindowIcon {
    fn drop(&mut self) {
        if self.owned {
            unsafe { warn("destroy window icon", DestroyIcon(self.handle)); }
        }
    }
}

pub(crate) unsafe fn window_icon(instance: HINSTANCE) -> WindowIcon {
    match badge() {
        Ok(handle) => WindowIcon { handle, owned: true },
        Err(err) => {
            log(format_args!("WARN window PNG icon: {err}"));
            WindowIcon { handle: resource_icon(instance).unwrap_or_default(), owned: false }
        }
    }
}

pub(crate) unsafe fn resource_icon(instance: HINSTANCE) -> Result<HICON> {
    LoadIconW(instance, PCWSTR(std::ptr::without_provenance(1)))
}

#[test]
fn window_icon_uses_png_before_renderer_startup() {
    // No renderer or prior COM initialization. A null instance cannot supply our ICO.
    let icon = unsafe { window_icon(HINSTANCE::default()) };
    assert!(icon.owned && !icon.handle.is_invalid());
}

unsafe fn badge() -> Result<HICON> {
    let image = render::app_image(32)?;
    if (image.w, image.h) != (32, 32) {
        return Err(Error::new(windows::Win32::Foundation::E_FAIL, "Invalid tray image size"));
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: 32, biHeight: -32,
            biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default()
        }, ..Default::default()
    };
    let mut pixels = std::ptr::null_mut();
    let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut pixels, None, 0)?;
    if pixels.is_null() {
        let _ = DeleteObject(bitmap);
        return Err(Error::new(windows::Win32::Foundation::E_FAIL, "Null tray DIB"));
    }
    let pixels = std::slice::from_raw_parts_mut(pixels.cast::<u32>(), 32*32);
    pixels.copy_from_slice(&image.pixels);
    let mask_bits = [0u8; 128];
    let mask = CreateBitmap(32, 32, 1, 1, Some(mask_bits.as_ptr().cast()));
    let result = if mask.is_invalid() { Err(Error::from_win32()) } else {
        let icon = CreateIconIndirect(&ICONINFO { fIcon: true.into(), hbmColor: bitmap, hbmMask: mask, ..Default::default() });
        let _ = DeleteObject(mask);
        icon
    };
    let _ = DeleteObject(bitmap);
    result
}

unsafe fn notify(hwnd: HWND, tray: Tray, operation: NOTIFY_ICON_MESSAGE) -> bool {
    let mut nid = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd, uID: 1, uCallbackMessage: WM_APP_TRAY, hIcon: tray.icon,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP, ..Default::default() };
    if operation != NIM_DELETE {
        let (_, snapshot) = smtc::shared_snapshot();
        let title = snapshot.as_ref().map(|s| s.title.as_str()).filter(|s| !s.is_empty()).unwrap_or("Cattleya");
        let mut tip = [0u16; 128];
        let mut used = 0;
        for ch in title.chars().take_while(|ch| *ch != '\0') {
            if used + ch.len_utf16() >= tip.len() { break; }
            used += ch.encode_utf16(&mut tip[used..]).len();
        }
        nid.szTip = tip;
    }
    Shell_NotifyIconW(operation, &nid).as_bool()
}

// If Explorer isn't ready yet, leave the card's right-click menu accessible.
// Keep the requested click-through setting intact and restore it on success.
unsafe fn register_tray(hwnd: HWND, mut tray: Tray, retries: u8) -> Result<bool> {
    if tray.retries != 0 { warn("cancel tray retry", KillTimer(hwnd, TRAY_RETRY)); }
    tray.registered = notify(hwnd, tray, NIM_ADD) || notify(hwnd, tray, NIM_MODIFY);
    tray.retries = 0;
    if !tray.registered {
        log(format_args!("WARN tray unavailable; keeping card menu accessible"));
        if retries > 0 && SetTimer(hwnd, TRAY_RETRY, 1000, None) != 0 { tray.retries = retries; }
    }
    TRAY.set(Some(tray));
    set_click_through(hwnd, CONFIG.with(|slot| slot.borrow().click_through))?;
    Ok(tray.registered)
}

pub(crate) unsafe fn retry_tray(hwnd: HWND) {
    if let Some(tray) = TRAY.get().filter(|t| t.retries > 0) {
        warn("retry tray", register_tray(hwnd, tray, tray.retries - 1).map(|_| ()));
    }
}

pub(crate) unsafe fn install_tray(hwnd: HWND) -> Result<bool> {
    TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
    let (icon, owned) = match badge() {
        Ok(icon) => (icon, true),
        Err(err) => {
            log(format_args!("WARN custom tray badge: {err}"));
            (LoadIconW(None, IDI_APPLICATION)?, false)
        }
    };
    register_tray(hwnd, Tray { icon, owned, registered: false, retries: 0 }, 3)
}

pub(crate) unsafe fn on_taskbar_created(hwnd: HWND, message: u32) -> bool {
    if message == 0 || message != TASKBAR_CREATED.get() { return false; }
    warn("taskbar position", reposition_dock(hwnd));
    if let Some(tray) = TRAY.get() {
        warn("restore tray", register_tray(hwnd, tray, 3).map(|_| ()));
    }
    true
}

pub(crate) unsafe fn on_tray(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) {
    if wparam.0 != 1 { return; }
    match lparam.0 as u32 {
        WM_LBUTTONDBLCLK => warn("open settings", settings::open(hwnd)),
        WM_RBUTTONUP => warn("tray menu", menu(hwnd)),
        _ => (),
    }
}

pub(crate) unsafe fn update_tray(hwnd: HWND) {
    if let Some(tray) = TRAY.get() {
        if tray.registered && !notify(hwnd, tray, NIM_MODIFY) {
            warn("update tray", register_tray(hwnd, tray, 3).map(|_| ()));
        }
    }
}

pub(crate) unsafe fn remove_tray(hwnd: HWND) {
    if let Some(tray) = TRAY.take() {
        if tray.retries != 0 { warn("cancel tray retry", KillTimer(hwnd, TRAY_RETRY)); }
        notify(hwnd, tray, NIM_DELETE);
        if tray.owned { warn("destroy tray icon", DestroyIcon(tray.icon)); }
    }
}

pub(crate) unsafe fn menu(hwnd: HWND) -> Result<()> {
    if dismiss_deep() { redraw(hwnd)?; }
    let mut point = POINT::default();
    GetCursorPos(&mut point)?;
    let _ = SetForegroundWindow(hwnd);
    let popup = CreatePopupMenu()?;
    let (locked, topmost, hide, todo, clipboard, shelf) = CONFIG.with(|slot| {
        let c = slot.borrow();
        (c.click_through, c.always_on_top, c.hide_on_fullscreen, c.enable_todo, c.enable_clipboard, c.enable_shelf)
    });
    let modes=[(DockMode::Floating,w!("自由悬浮")),(DockMode::Island,w!("任务栏灵动岛")),
        (DockMode::MiniLeft,w!("左侧吸边 Mini")),(DockMode::MiniRight,w!("右侧吸边 Mini")),
        (DockMode::IslandTop,w!("顶部灵动岛")),(DockMode::Strip,w!("极简条"))];
    let styles = [(CardStyle::Horizontal, w!("横向卡片")), (CardStyle::Portrait, w!("大封面主卡"))];
    let choice = (|| -> Result<i32> {
        AppendMenuW(popup, MF_STRING, 4, w!("设置..."))?;
        let (label, available) = crate::updater::menu_item();
        let state = if available { MF_STRING } else { MF_STRING | MF_GRAYED };
        AppendMenuW(popup, state, 30, label)?;
        if todo { AppendMenuW(popup, MF_STRING, 8, w!("待办清单"))?; }
        if clipboard { AppendMenuW(popup, MF_STRING, 9, w!("剪贴板历史"))?; }
        if shelf { AppendMenuW(popup, MF_STRING, 31, w!("暂存架 / Shelf"))?; }
        AppendMenuW(popup, MF_SEPARATOR, 0, None)?;
        let (mode, style) = CONFIG.with(|slot| {
            let c = slot.borrow();
            (c.dock_mode, c.card_style)
        });
        AppendMenuW(popup, MF_STRING | MF_GRAYED, 0, w!("停靠形态"))?;
        for (i,(item,label)) in modes.iter().enumerate() {
            AppendMenuW(popup,MF_STRING|if *item==mode {MF_CHECKED} else {MF_UNCHECKED},10+i,*label)?;
        }
        AppendMenuW(popup, MF_SEPARATOR, 0, None)?;
        AppendMenuW(popup, MF_STRING | MF_GRAYED, 0, w!("主卡样式"))?;
        for (i, (item, label)) in styles.iter().enumerate() {
            let check = if *item == style { MF_CHECKED } else { MF_UNCHECKED };
            AppendMenuW(popup, MF_STRING | check, 20 + i, *label)?;
        }
        AppendMenuW(popup,MF_SEPARATOR,0,None)?;
        AppendMenuW(popup, MF_STRING, 1, w!("重载配置"))?;
        for (id, label, enabled) in [(5, w!("窗口置顶"), topmost), (6, w!("全屏时自动隐藏"), hide)] {
            AppendMenuW(popup, MF_STRING | if enabled { MF_CHECKED } else { MF_UNCHECKED }, id, label)?;
        }
        if mode.is_mini() {
            let pinned = dock_pinned();
            AppendMenuW(popup, MF_STRING | if pinned { MF_CHECKED } else { MF_UNCHECKED }, 7, w!("固定展开"))?;
        }
        let check = if locked { MF_CHECKED } else { MF_UNCHECKED };
        AppendMenuW(popup, MF_STRING | check, 2, w!("锁定鼠标穿透"))?;
        AppendMenuW(popup, MF_SEPARATOR, 0, None)?;
        AppendMenuW(popup, MF_STRING, 3, w!("退出 Cattleya"))?;
        Ok(modal(hwnd, || TrackPopupMenu(popup, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            point.x, point.y, 0, hwnd, None).0))
    })();
    let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
    DestroyMenu(popup)?;
    match choice? {
        7 => {
            toggle_dock_pin();
            redraw(hwnd)?;
        }
        4 => settings::open(hwnd)?,
        31 => open_tray_module(hwnd, ActiveModule::Shelf)?,
        30 => crate::updater::check(hwnd),
        id @ (8 | 9) => {
            let module = if id == 8 { ActiveModule::Todo } else { ActiveModule::Clipboard };
            open_tray_module(hwnd, module)?;
        }
        id @ 10..=15=>{
            let mut c = CONFIG.with(|slot| slot.borrow().clone());
            let previous = c.dock_mode;
            c.dock_mode = modes[(id-10) as usize].0;
            let floating = c.dock_mode == DockMode::Floating;
            if floating && previous == DockMode::Strip {
                crate::interaction::float_from_strip(hwnd, &mut c)?;
            } else if floating && c.edge_snap_enabled {
                let dpi = GetDpiForWindow(hwnd);
                if dpi == 0 { return Err(Error::from_win32()); }
                let scale = dpi as f32 / 96.0;
                let plate = render::card_rect(&c, 1.0, render::effective_scale(&c, dpi));
                let work = monitor_bounds(hwnd)?.rcWork;
                let threshold = (c.edge_snap_distance as f32 * scale).round() as i32;
                let margin = threshold.saturating_add(8);
                let min_x = work.left.saturating_add(margin);
                let max_x = work.right.saturating_sub(plate.right - plate.left).saturating_sub(margin).max(min_x);
                let x = ((c.x as f32 * scale).round() as i32).clamp(min_x, max_x);
                let scale = f64::from(scale);
                let first = (f64::from(min_x) / scale).ceil();
                let last = (f64::from(max_x) / scale).floor();
                let logical = (f64::from(x) / scale).round();
                c.x = if first <= last { logical.clamp(first, last) } else { logical } as i32;
            }
            crate::interaction::align_new_strip(hwnd, &mut c)?;
            crate::preview_settings(hwnd, &c)?;
            save_position(hwnd, false)?;
        }
        id @ 20..=21 => {
            let mut c = CONFIG.with(|slot| slot.borrow().clone());
            c.card_style = styles[(id - 20) as usize].0;
            crate::preview_settings(hwnd, &c)?;
            let style = ("card_style", c.card_style.as_str());
            if c.dock_mode == DockMode::MiniRight {
                crate::interaction::normalize_mini_anchor(hwnd, &mut c)?;
                CONFIG.with(|slot| *slot.borrow_mut() = c.clone());
                let dpi = c.display_anchor_dpi.map_or_else(String::new, |v| v.to_string());
                settings::save_changes(&[style, ("x", &c.x.to_string()), ("y", &c.y.to_string()), ("display_anchor_dpi", &dpi)]);
            } else {
                settings::save_changes(&[style]);
            }
        }
        1 => {
            if let Err(err) = reload(hwnd) {
                let text = windows::core::HSTRING::from(err.to_string());
                modal(hwnd, || MessageBoxW(hwnd, &text, w!("Cattleya"), MB_OK | MB_ICONWARNING));
            }
        }
        2 => {
            let locked = !locked;
            clear_pointer(hwnd);
            set_click_through(hwnd, locked)?;
            CONFIG.with(|slot| slot.borrow_mut().click_through = locked);
            sync_fullscreen(hwnd)?;
            settings::save_changes(&[("click_through", if locked { "true" } else { "false" })]);
            redraw(hwnd)?;
        }
        5 => {
            apply_topmost(hwnd, !topmost)?;
            CONFIG.with(|slot| slot.borrow_mut().always_on_top = !topmost);
            settings::save_changes(&[("always_on_top", if topmost { "false" } else { "true" })]);
        }
        6 => {
            CONFIG.with(|slot| slot.borrow_mut().hide_on_fullscreen = !hide);
            settings::save_changes(&[("hide_on_fullscreen", if hide { "false" } else { "true" })]);
            sync_fullscreen(hwnd)?;
        }
        3 if !crate::updater::installing() && crate::inline_edit::prepare_exit(hwnd) => crate::destroy_main(hwnd)?,
        _ => (),
    }
    Ok(())
}
