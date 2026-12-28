use super::*;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn diagnostics_require_one_explicit_switch() {
    let enabled = |args: &[&str]| diagnostics_enabled(args.iter().copied().map(std::ffi::OsString::from));
    assert!(!enabled(&[]));
    assert!(!enabled(&["--notify", "--diagnostics"]));
    assert!(!enabled(&["--diagnostics", "unexpected"]));
    assert!(enabled(&["--diagnostics"]));
}

#[test]
fn welcome_only_shows_on_normal_launch_with_created_default_config() {
    use config::ConfigSource::*;
    assert!(is_normal_launch(std::iter::empty::<&str>(), false));
    assert!(should_show_welcome(true, CreatedDefault));
    for source in [Existing, Migrated, FallbackDefault] {
        assert!(!should_show_welcome(true, source));
        assert!(!should_show_welcome(false, source));
    }

    assert!(!is_normal_launch(std::iter::empty::<&str>(), true));
    assert!(!should_show_welcome(is_normal_launch(["--cattleya-resume=abc"], true), CreatedDefault));
    assert!(!should_show_welcome(is_normal_launch(std::iter::empty::<&str>(), true), CreatedDefault));

    for args in [
        &["--diagnostics"][..],
        &["--notify"][..],
        &["--preview"][..],
        &["--unexpected"][..],
    ] {
        let normal = is_normal_launch(args, false);
        assert!(!normal, "unexpected normal launch for {args:?}");
        assert!(!should_show_welcome(normal, CreatedDefault));
    }
}

#[test]
fn suspending_a_presented_window_does_not_fall_through_to_close() -> Result<()> {
    unsafe {
        let instance = HINSTANCE::from(GetModuleHandleW(None)?);
        let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP,
            -30000, -30000, 320, 120, None, None, instance, None)?;
        window_proc(hwnd, WM_SHOWWINDOW, WPARAM(0), LPARAM(0));
        assert!(IsWindow(hwnd).as_bool());
        DestroyWindow(hwnd)?;
    }
    Ok(())
}

fn launch(exe: &Path, profile: &Path, diagnostic: bool) -> io::Result<()> {
    let mut command = Command::new(exe);
    command.current_dir(profile).env("APPDATA", profile).env("LOCALAPPDATA", profile)
        .env("USERPROFILE", profile).env("TEMP", profile).env("TMP", profile);
    if diagnostic { command.arg("--diagnostics"); }
    let mut child = command.spawn()?;
    let mut closed = false;
    let timeout = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait()? {
            return if closed && status.success() { Ok(()) } else {
                Err(io::Error::other(format!("unexpected startup exit {status}, closed={closed}")))
            };
        }
        if Instant::now() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("fixture window timed out"));
        }
        if !closed {
            unsafe {
                if let Ok(hwnd) = FindWindowW(w!("CattleyaWindowClass"), w!("Cattleya")) {
                    let mut pid = 0;
                    GetWindowThreadProcessId(hwnd, Some(&mut pid));
                    if pid == child.id() && IsWindowVisible(hwnd).as_bool() {
                        closed = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)).is_ok();
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

#[test]
fn hosted_release_exe_starts_without_a_log_and_survives_an_unwritable_directory() -> io::Result<()> {
    use std::{env, fs, os::windows::fs::MetadataExt};
    // Never exercise ACLs, launch a player worker or look for a window on
    // local machines. The release is built before tests in this hosted job.
    if cfg!(debug_assertions) || env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        || env::var("CATTLEYA_HOSTED_STARTUP_TEST").as_deref() != Ok("1") {
        return Ok(());
    }
    assert_eq!(env::var("RUNNER_ENVIRONMENT").as_deref(), Ok("github-hosted"));
    let temp = std::path::PathBuf::from(env::var_os("RUNNER_TEMP").ok_or_else(|| io::Error::other("runner temp"))?);
    assert!(temp.is_absolute());
    let root = temp.join(format!("cattleya-log-test-{}-{}", std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?.as_nanos()));
    fs::create_dir(&root)?;
    let bin = root.join("bin");
    let profile = root.join("profile");
    fs::create_dir(&bin)?;
    fs::create_dir(&profile)?;
    fs::create_dir(profile.join("Cattleya"))?;
    let config = profile.join("Cattleya").join("config.ini");
    fs::write(&config, "preferred_app=synthetic-no-player\nfallback_any_player=false\nhide_on_fullscreen=false\nspectrum_enabled=false\n\
        enable_lyrics=false\nenable_clipboard=false\nenable_quota=false\nenable_todo=false\n\
        enable_notifications=false\nnetease_log_progress=false\nnetease_cdp_port=0\n")?;
    // Cargo's internal test runner location is not stable. Use exactly the
    // artifact path built and uploaded by the Build Cattleya workflow.
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/x86_64-pc-windows-msvc/release");
    let exe = bin.join("cattleya.exe");
    fs::copy(release.join("cattleya.exe"), &exe)
        .map_err(|e| io::Error::other(format!("copy release: {e}")))?;
    let log = bin.join("debug.log");
    launch(&exe, &profile, false).map_err(|e| io::Error::other(format!("default launch: {e}")))?;
    assert!(!log.exists());
    launch(&exe, &profile, true).map_err(|e| io::Error::other(format!("diagnostic launch: {e}")))?;
    let text = fs::read_to_string(&log).map_err(|e| io::Error::other(format!("diagnostic log: {e}")))?;
    assert!(text.contains("Starting Cattleya") && text.contains("Clean exit"));
    assert!(!text.contains("title=") && !text.contains("artist=") && !text.contains("album="));
    fs::remove_file(&log)?;

    for path in [&root, &bin] {
        assert_eq!(fs::symlink_metadata(path)?.file_attributes() & 0x400, 0); // no reparse point
    }
    assert_eq!(root.canonicalize()?.parent(), Some(temp.canonicalize()?.as_path()));
    assert_eq!(bin.canonicalize()?, root.canonicalize()?.join("bin"));
    let acl = std::path::PathBuf::from(env::var_os("SystemRoot").ok_or_else(|| io::Error::other("SystemRoot"))?)
        .join("System32").join("icacls.exe");
    // Directory only. No inheritance or recursion. Existing EXE remains readable.
    assert!(Command::new(acl).arg(&bin).args(["/deny", "*S-1-1-0:(WD,AD)"]).status()?.success());
    assert_eq!(fs::write(bin.join("probe"), "").err().map(|e| e.kind()), Some(io::ErrorKind::PermissionDenied));
    launch(&exe, &profile, true).map_err(|e| io::Error::other(format!("read-only launch: {e}")))?;
    assert!(!log.exists());
    writeln!(io::stdout(), "Hosted EXE startup OK: default, diagnostics, denied write")?;
    fs::remove_file(exe)?;
    fs::remove_dir(bin)?;
    fs::remove_file(config)?;
    // System components may have created other private temp files. Never
    // recursively delete a profile; the hosted job owns RUNNER_TEMP.
    let _ = fs::remove_dir(profile.join("Cattleya"));
    let _ = fs::remove_dir(profile);
    let _ = fs::remove_dir(root);
    Ok(())
}
