use super::super::account::{MISSING_ERROR, PROFILE_ERROR, PROFILE_FILE, SECRET_ERROR};
use super::super::Incoming;
use super::*;
use crate::config::Theme;
use crate::notifications::Target;
use crate::CONFIG;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use std::{fs, io};
use windows::Win32::Foundation::HINSTANCE;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WS_EX_TOOLWINDOW, WS_POPUP,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> io::Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "cattleya-mail-engine-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct TestWindow {
    hwnd: HWND,
    prev_config: Config,
    prev_hwnd: Option<HWND>,
}

impl TestWindow {
    fn new() -> Self {
        let hwnd = unsafe {
            let instance = HINSTANCE::from(GetModuleHandleW(None).expect("module handle"));
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                None,
                WS_POPUP,
                -30000,
                -30000,
                1,
                1,
                None,
                None,
                instance,
                None,
            )
            .expect("test window")
        };
        let prev_config = CONFIG.with(|slot| slot.borrow().clone());
        let prev_hwnd = MAIN_HWND.replace(Some(hwnd));
        AUTH.take();
        AUTH_STATUS.set("");
        MAIL.take();
        Self {
            hwnd,
            prev_config,
            prev_hwnd,
        }
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        shutdown();
        MAIN_HWND.set(self.prev_hwnd);
        CONFIG.with(|slot| *slot.borrow_mut() = self.prev_config.clone());
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn fixture_qq(address: &str) -> Checked<Account> {
    let mut account = Account::new(Provider::Qq);
    account.address = address.to_owned();
    account.live = false;
    account.set_secret(b"fixture-qq-code")?;
    Ok(account)
}

fn fixture_custom(address: &str) -> Checked<Account> {
    let mut account = Account::new(Provider::Custom);
    account.address = address.to_owned();
    account.host = "imap.example.com".to_owned();
    account.port = 1993;
    account.webmail = "https://mail.example.com/inbox".to_owned();
    account.live = false;
    account.set_secret(b"fixture-custom-pw")?;
    Ok(account)
}

fn mail_config(mail_notifications: bool) -> Config {
    Config {
        enable_mail: true,
        mail_notifications,
        ..Config::default()
    }
}

fn candidate_config(base: &Config, mail_notifications: bool) -> Config {
    Config {
        width: base.width + 48,
        theme: Theme::Paper,
        mail_notifications,
        ..base.clone()
    }
}

fn set_running_config(config: &Config) {
    CONFIG.with(|slot| *slot.borrow_mut() = config.clone());
}

fn running_config() -> Config {
    CONFIG.with(|slot| slot.borrow().clone())
}

fn attempt_reload(hwnd: HWND, next: &Config, path: &Path) -> windows::core::Result<()> {
    unsafe {
        crate::reload_with(
            hwnd,
            next.clone(),
            |c| prepare_reload_from(c, path),
            |_hwnd, c| {
                CONFIG.with(|slot| *slot.borrow_mut() = c.clone());
                Ok(())
            },
            |hwnd, c, mail| {
                CONFIG.with(|slot| slot.borrow_mut().copy_modules_from(c));
                apply_with(hwnd, c, super::super::ProfileSource::Checked(mail), || {
                    panic!("an explicit reload must not read the profile a second time")
                });
            },
        )
    }
}

fn seed_direct_code(account: &Account, identity: &str, code: &str, wall: SystemTime) -> u64 {
    let now = Instant::now();
    update(|m| {
        m.history
            .add(
                Incoming {
                    identity: identity.to_owned(),
                    service: "example.org".to_owned(),
                    code: code.to_owned(),
                    received: wall,
                },
                Some(account),
                None,
                wall,
                now,
            )
            .expect("seed direct code")
    })
    .expect("engine running")
}

fn seed_toast_code(identity: &str, code: &str, wall: SystemTime) -> u64 {
    let now = Instant::now();
    update(|m| {
        m.history
            .add(
                Incoming {
                    identity: identity.to_owned(),
                    service: "Outlook".to_owned(),
                    code: code.to_owned(),
                    received: wall,
                },
                None,
                Some(Target::App("Outlook".to_owned())),
                wall,
                now,
            )
            .expect("seed toast code")
    })
    .expect("engine running")
}

fn assert_code_retained(id: u64, expected_code: &str) {
    let view = snapshot().expect("mail snapshot");
    let row = view
        .rows
        .iter()
        .find(|r| r.id == id)
        .expect("verification code row preserved");
    assert_eq!(row.code, expected_code);
    assert_eq!(
        update(|m| m.history.destination(id).is_some()),
        Some(true)
    );
}

fn assert_profile_state(expected: &Profile, expected_has_file: bool, expected_toasts: bool) {
    let state = update(|m| {
        (
            &m.profile == expected,
            m.has_file,
            m.toasts,
            m.startup_error,
        )
    })
    .expect("engine running");
    assert!(state.0);
    assert_eq!(state.1, expected_has_file);
    assert_eq!(state.2, expected_toasts);
    assert_eq!(state.3, None);
}

fn flip_first_ciphertext_nibble(saved: &str) -> Vec<u8> {
    let mut lines: Vec<String> = saved.lines().map(str::to_owned).collect();
    let mut fields: Vec<String> = lines[1].split('\t').map(str::to_owned).collect();
    assert!(fields.len() == 9 && !fields[8].is_empty());
    let replacement = if fields[8].starts_with('0') { "1" } else { "0" };
    fields[8].replace_range(..1, replacement);
    lines[1] = fields.join("\t");
    let mut out = lines.join("\n");
    out.push('\n');
    out.into_bytes()
}

fn alter_bound_address(saved: &str) -> Vec<u8> {
    let mut lines: Vec<String> = saved.lines().map(str::to_owned).collect();
    let mut fields: Vec<String> = lines[1].split('\t').map(str::to_owned).collect();
    assert!(fields.len() == 9 && !fields[8].is_empty());
    fields[2] = "other@qq.com".to_owned();
    lines[1] = fields.join("\t");
    let mut out = lines.join("\n");
    out.push('\n');
    out.into_bytes()
}

#[test]
fn failed_reload_preserves_accounts_history_and_running_settings() -> Checked<()> {
    let dir = TempDir::new("preserve").expect("temp dir");
    let path = dir.path(PROFILE_FILE);
    let win = TestWindow::new();

    let qq = fixture_qq("one@qq.com")?;
    let custom = fixture_custom("two@example.com")?;
    let initial = Profile {
        accounts: vec![qq.clone(), custom],
    };
    initial.save_to(&path)?;
    let saved_text = fs::read_to_string(&path).expect("read fixture profile");

    let running = mail_config(true);
    set_running_config(&running);
    start(win.hwnd, initial.clone(), true, true, None);
    let wall = SystemTime::now();
    // Insert in delivery order. History only signals a badge for the newest row.
    let toast_id = seed_toast_code("wpn/1/2/3", "485766", wall - Duration::from_secs(1));
    let direct_id = seed_direct_code(&qq, "imap/1", "102938", wall);

    let next = candidate_config(&running, false);

    // Deleting a previously loaded account file must abort reload without recreating it.
    fs::remove_file(&path).expect("delete fixture profile");
    let missing_err = attempt_reload(win.hwnd, &next, &path).expect_err("missing reload must fail");
    assert!(missing_err.to_string().contains(MISSING_ERROR));
    assert!(!path.exists());
    assert!(running_config() == running);
    assert_profile_state(&initial, true, true);
    assert_code_retained(direct_id, "102938");
    assert_code_retained(toast_id, "485766");

    settings_changed_from(win.hwnd, &path);
    assert_eq!(snapshot().expect("snapshot").status, MISSING_ERROR);
    assert!(!path.exists());
    assert_profile_state(&initial, true, true);
    assert_code_retained(direct_id, "102938");
    assert_code_retained(toast_id, "485766");

    let hex_garbage = format!(
        "cattleya-mail-v1\n{}\tqq\tone@qq.com\t\t993\t\t\t0\tdeadbeef01020304\n",
        qq.id
    )
    .into_bytes();
    let flipped = flip_first_ciphertext_nibble(&saved_text);
    let rebound = alter_bound_address(&saved_text);

    let cases: [(&[u8], &str); 9] = [
        (b"", PROFILE_ERROR),
        (b"  \r\n\t\n", PROFILE_ERROR),
        (b"wrong-header\n", PROFILE_ERROR),
        (b"cattleya-mail-v1\n1\tqq\tu@qq.com\t\t993\t\t\t0\n", PROFILE_ERROR),
        (&[0xff, 0xfe, 0x80], PROFILE_ERROR),
        (
            b"cattleya-mail-v1\n1\tqq\tu@qq.com\t\t993\t\t\t0\tZZZZ\n",
            PROFILE_ERROR,
        ),
        (&hex_garbage, SECRET_ERROR),
        (&flipped, SECRET_ERROR),
        (&rebound, SECRET_ERROR),
    ];

    for (payload, expected_err) in cases {
        fs::write(&path, payload).expect("write bad fixture");
        let err = attempt_reload(win.hwnd, &next, &path).expect_err("bad reload must fail");
        assert!(err.to_string().contains(expected_err));
        assert_eq!(fs::read(&path).expect("read bad fixture"), payload);
        assert!(running_config() == running);
        assert_profile_state(&initial, true, true);
        assert_code_retained(direct_id, "102938");
        assert_code_retained(toast_id, "485766");

        settings_changed_from(win.hwnd, &path);
        assert_eq!(snapshot().expect("snapshot").status, expected_err);
        assert_eq!(fs::read(&path).expect("read bad fixture"), payload);
        assert_profile_state(&initial, true, true);
        assert_code_retained(direct_id, "102938");
        assert_code_retained(toast_id, "485766");
    }
    Ok(())
}

#[test]
fn notification_only_first_use_never_creates_file_and_distinguishes_deleted_loaded_file() {
    let dir = TempDir::new("notify-only").expect("temp dir");
    let path = dir.path(PROFILE_FILE);
    let win = TestWindow::new();

    let running = mail_config(true);
    set_running_config(&running);
    apply_with(win.hwnd, &running, super::super::ProfileSource::Current, || Profile::load_optional_from(&path));
    assert!(!path.exists());
    assert_profile_state(&Profile::default(), false, true);

    let toast_id = seed_toast_code("wpn/10/1/1", "739204", SystemTime::now());

    // Reloading while the account file never existed succeeds and creates nothing.
    let updated = candidate_config(&running, true);
    attempt_reload(win.hwnd, &updated, &path).expect("notification-only reload succeeds");
    assert!(!path.exists());
    assert!(running_config() == updated);
    assert_profile_state(&Profile::default(), false, true);
    assert_code_retained(toast_id, "739204");

    // Once a bad file appears, reload must reject it without touching memory or disk.
    let bad_cases: [(&[u8], &str); 3] = [
        (b"", PROFILE_ERROR),
        (b"broken-header\n", PROFILE_ERROR),
        (
            b"cattleya-mail-v1\n1\tqq\tu@qq.com\t\t993\t\t\t0\tdeadbeef01020304\n",
            SECRET_ERROR,
        ),
    ];
    let rejected = candidate_config(&updated, false);
    for (payload, expected_err) in bad_cases {
        fs::write(&path, payload).expect("write bad fixture");
        let err = attempt_reload(win.hwnd, &rejected, &path).expect_err("bad file must fail");
        assert!(err.to_string().contains(expected_err));
        assert_eq!(fs::read(&path).expect("read bad fixture"), payload);
        assert!(running_config() == updated);
        assert_profile_state(&Profile::default(), false, true);
        assert_code_retained(toast_id, "739204");
    }

    // Loading a valid zero-account file marks has_file so later deletion aborts reload.
    fs::write(&path, "cattleya-mail-v1\n").expect("write empty account profile");
    let loaded_empty = candidate_config(&updated, true);
    attempt_reload(win.hwnd, &loaded_empty, &path).expect("empty valid profile loads");
    assert!(running_config() == loaded_empty);
    assert_profile_state(&Profile::default(), true, true);
    assert_code_retained(toast_id, "739204");

    fs::remove_file(&path).expect("delete loaded empty profile");
    let err = attempt_reload(win.hwnd, &rejected, &path).expect_err("deleted loaded file fails");
    assert!(err.to_string().contains(MISSING_ERROR));
    assert!(!path.exists());
    assert!(running_config() == loaded_empty);
    assert_profile_state(&Profile::default(), true, true);
    assert_code_retained(toast_id, "739204");
}

#[test]
fn valid_reload_keeps_history_when_profile_unchanged_and_replaces_when_changed() -> Checked<()> {
    let dir = TempDir::new("valid").expect("temp dir");
    let path = dir.path(PROFILE_FILE);
    let win = TestWindow::new();

    let first = fixture_qq("first@qq.com")?;
    let first_profile = Profile {
        accounts: vec![first.clone()],
    };
    first_profile.save_to(&path)?;

    let running = mail_config(true);
    set_running_config(&running);
    start(win.hwnd, first_profile.clone(), true, true, None);
    let code_id = seed_direct_code(&first, "imap/7", "605142", SystemTime::now());

    // Same account file with updated config retains accounts and verification history.
    let updated = candidate_config(&running, false);
    attempt_reload(win.hwnd, &updated, &path).expect("unchanged profile reload succeeds");
    assert!(running_config() == updated);
    assert_profile_state(&first_profile, true, false);
    assert_code_retained(code_id, "605142");

    // Replaced valid account file swaps in the new profile and tracks has_file.
    let second = fixture_custom("second@example.com")?;
    let second_profile = Profile {
        accounts: vec![second],
    };
    second_profile.save_to(&path)?;
    let next = candidate_config(&updated, true);
    attempt_reload(win.hwnd, &next, &path).expect("changed profile reload succeeds");
    assert!(running_config() == next);
    assert_profile_state(&second_profile, true, true);
    assert!(snapshot().expect("snapshot").rows.is_empty());

    // Deleting after replacing must still abort reload and preserve the active account.
    fs::remove_file(&path).expect("delete replaced profile");
    let err = attempt_reload(win.hwnd, &updated, &path).expect_err("missing reload must fail");
    assert!(err.to_string().contains(MISSING_ERROR));
    assert!(!path.exists());
    assert!(running_config() == next);
    assert_profile_state(&second_profile, true, true);
    Ok(())
}

#[test]
fn enabling_mail_via_reload_without_file_stays_notification_only_and_rejects_broken_file() {
    let dir = TempDir::new("enable").expect("temp dir");
    let path = dir.path(PROFILE_FILE);
    let win = TestWindow::new();

    let disabled = Config::default();
    assert!(!disabled.enable_mail);
    set_running_config(&disabled);
    assert!(MAIL.with(|slot| slot.borrow().is_none()));

    let enabled = mail_config(true);
    fs::write(
        &path,
        "cattleya-mail-v1\n1\tqq\tu@qq.com\t\t993\t\t\t0\tdeadbeef01020304\n",
    )
    .expect("write invalid ciphertext");
    let err = attempt_reload(win.hwnd, &enabled, &path).expect_err("invalid ciphertext must fail");
    assert!(err.to_string().contains(SECRET_ERROR));
    assert!(running_config() == disabled);
    assert!(MAIL.with(|slot| slot.borrow().is_none()));

    fs::remove_file(&path).expect("remove invalid fixture");
    attempt_reload(win.hwnd, &enabled, &path).expect("enable without file succeeds");
    assert!(!path.exists());
    assert!(running_config() == enabled);
    assert_profile_state(&Profile::default(), false, true);
}

#[test]
fn clear_session_preserves_loaded_file_tracking_for_subsequent_reload() -> Checked<()> {
    let dir = TempDir::new("session").expect("temp dir");
    let path = dir.path(PROFILE_FILE);
    let win = TestWindow::new();

    let profile = Profile::default();
    profile.save_to(&path)?;
    let running = mail_config(true);
    set_running_config(&running);
    apply_with(win.hwnd, &running, super::super::ProfileSource::Current, || Profile::load_optional_from(&path));
    assert_profile_state(&profile, true, true);

    clear_session(win.hwnd);
    assert_profile_state(&profile, true, true);

    fs::remove_file(&path).expect("delete loaded profile");
    let next = candidate_config(&running, false);
    let err = attempt_reload(win.hwnd, &next, &path).expect_err("missing reload must fail");
    assert!(err.to_string().contains(MISSING_ERROR));
    assert!(!path.exists());
    assert!(running_config() == running);
    assert_profile_state(&profile, true, true);
    Ok(())
}
