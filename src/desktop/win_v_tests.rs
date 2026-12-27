use super::*;

#[test]
fn win_v_requires_both_flags_deduplicates_clipboard_and_rejects_other_conflicts() {
    // Legacy unauthorized hotkey_clipboard=Win+V must NOT silently enable takeover.
    let legacy = config::Config {
        enable_clipboard: true,
        clipboard_win_v: false,
        hotkey_clipboard: "Win+V".into(),
        ..Default::default()
    };
    assert!(!win_v_requested(Some(&legacy)));
    let legacy_req = requested_hotkeys(Some(&legacy), false).unwrap();
    assert!(legacy_req.into_iter().all(|key| key.is_none()));

    // Dedicated switch alone without enable_clipboard stays off.
    let disabled_module = config::Config {
        enable_clipboard: false,
        clipboard_win_v: true,
        hotkey_clipboard: "Win+V".into(),
        ..Default::default()
    };
    assert!(!win_v_requested(Some(&disabled_module)));
    assert_eq!(requested_hotkeys(Some(&disabled_module), false).unwrap().into_iter().flatten().count(), 0);

    // With both switches enabled, hotkey_clipboard=Win+V deduplicates out of RegisterHotKey.
    let dedup = config::Config {
        enable_clipboard: true,
        clipboard_win_v: true,
        hotkey_clipboard: " win + v ".into(),
        hotkey_toggle: "Ctrl+Alt+P".into(),
        ..Default::default()
    };
    assert!(win_v_requested(Some(&dedup)));
    let dedup_req: Vec<_> = requested_hotkeys(Some(&dedup), false).unwrap().into_iter().flatten().collect();
    assert_eq!(dedup_req.len(), 1);
    assert!(matches!(dedup_req[0].0, Shortcut::Toggle));

    // Custom non-Win+V clipboard shortcut remains on RegisterHotKey (main card) alongside Win+V.
    let custom = config::Config {
        enable_clipboard: true,
        clipboard_win_v: true,
        hotkey_clipboard: "Alt+Shift+V".into(),
        ..Default::default()
    };
    let custom_req: Vec<_> = requested_hotkeys(Some(&custom), false).unwrap().into_iter().flatten().collect();
    assert_eq!(custom_req.len(), 1);
    assert!(matches!(custom_req[0].0, Shortcut::Open(ActiveModule::Clipboard)));

    // Any other action bound to Win+V conflicts explicitly on Apply/Reload and warns/skips on startup.
    for mut conflict in [
        config::Config { enable_clipboard: true, clipboard_win_v: true, hotkey_toggle: "Win+V".into(), ..Default::default() },
        config::Config { enable_clipboard: true, clipboard_win_v: true, hotkey_play_pause: "win+v".into(), ..Default::default() },
        config::Config { enable_clipboard: true, clipboard_win_v: true, hotkey_todo: "WIN + V".into(), ..Default::default() },
    ] {
        assert!(requested_hotkeys(Some(&conflict), false).is_err());
        let startup_req = requested_hotkeys(Some(&conflict), true).unwrap();
        assert_eq!(startup_req.into_iter().flatten().count(), 0);
        conflict.hotkey_clipboard = "Win+V".into();
        assert!(requested_hotkeys(Some(&conflict), false).is_err());
    }
}

#[test]
fn win_v_prepare_commit_rollback_and_shutdown_preserve_other_hotkeys() -> Result<()> {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;

    struct Cleanup(HWND);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            unsafe {
                let _ = sync_hotkeys(self.0, None);
                crate::clipboard::win_v::stop();
                REGISTERED.set([None; HOTKEY_SLOTS]);
                let _ = DestroyWindow(self.0);
            }
        }
    }

    let (toggle_flags, toggle_key) = global_chord("Ctrl+Alt+P").unwrap();
    let toggle_chord = (toggle_key << 16) | toggle_flags.0;
    let (clip_flags, clip_key) = global_chord("Alt+Shift+V").unwrap();
    let clip_chord = (clip_key << 16) | clip_flags.0;

    unsafe {
        let instance = HINSTANCE::from(GetModuleHandleW(None)?);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP,
            -30000, -30000, 64, 64, None, None, instance, None,
        )?;
        let _cleanup = Cleanup(hwnd);

        // Seed two existing non-Win+V bindings without touching OS RegisterHotKey.
        let mut seeded = [None; HOTKEY_SLOTS];
        seeded[0] = Some((Shortcut::Toggle, toggle_chord));
        seeded[1] = Some((Shortcut::Open(ActiveModule::Clipboard), clip_chord));
        REGISTERED.set(seeded);

        let on = config::Config {
            enable_clipboard: true,
            clipboard_win_v: true,
            hotkey_toggle: "Ctrl+Alt+P".into(),
            hotkey_clipboard: "Alt+Shift+V".into(),
            ..Default::default()
        };
        let off = config::Config { clipboard_win_v: false, ..on.clone() };

        // Staged enable must not activate early, and Drop must roll it back cleanly.
        let staged = prepare_hotkeys(hwnd, Some(&on), false)?;
        assert!(!crate::clipboard::win_v::enabled());
        drop(staged);
        assert!(!crate::clipboard::win_v::enabled());
        assert_eq!(REGISTERED.get()[0].map(|(_, c)| c), Some(toggle_chord));
        assert_eq!(REGISTERED.get()[1].map(|(_, c)| c), Some(clip_chord));

        // Commit activates Win+V without disturbing existing hotkeys.
        prepare_hotkeys(hwnd, Some(&on), false)?.commit();
        assert!(crate::clipboard::win_v::enabled());
        assert_eq!(REGISTERED.get()[0].map(|(_, c)| c), Some(toggle_chord));
        assert_eq!(REGISTERED.get()[1].map(|(_, c)| c), Some(clip_chord));

        // Staged disable rolled back keeps Win+V active.
        let disabling = prepare_hotkeys(hwnd, Some(&off), false)?;
        assert!(crate::clipboard::win_v::enabled());
        drop(disabling);
        assert!(crate::clipboard::win_v::enabled());

        // Committed disable stops Win+V while keeping other hotkeys untouched.
        prepare_hotkeys(hwnd, Some(&off), false)?.commit();
        assert!(!crate::clipboard::win_v::enabled());
        assert_eq!(REGISTERED.get()[0].map(|(_, c)| c), Some(toggle_chord));
        assert_eq!(REGISTERED.get()[1].map(|(_, c)| c), Some(clip_chord));

        // Startup sync enables Win+V and shutdown sync(None) releases everything.
        sync_hotkeys(hwnd, Some(&on))?;
        assert!(crate::clipboard::win_v::enabled());
        sync_hotkeys(hwnd, None)?;
        assert!(!crate::clipboard::win_v::enabled());
        assert!(REGISTERED.get().into_iter().all(|slot| slot.is_none()));
    }
    Ok(())
}
