//! No helper binary or path-taking cleanup command. The running image and
//! the verified candidate are renamed by handle, without replacing a name.
//! Only the new process receives authority to dispose of that exact old file.
use super::{http, invalid, lower_hex, Asset, Sha256, MAX_EXE};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Result, Seek, SeekFrom, Write};
use std::mem::{size_of, size_of_val};
use std::os::windows::{
    ffi::{OsStrExt, OsStringExt},
    fs::{MetadataExt, OpenOptionsExt},
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::OnceLock;
use std::time::Instant;
use windows::{
    core::{PCWSTR, PWSTR},
    Win32::{
        Foundation::{DuplicateHandle, GetHandleInformation, SetHandleInformation, DUPLICATE_HANDLE_OPTIONS,
            HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0},
        Security::Cryptography::{BCryptGenRandom, BCRYPT_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG},
        Storage::FileSystem::*,
        System::Threading::*,
    },
};

fn raw(h: &impl AsRawHandle) -> HANDLE { HANDLE(h.as_raw_handle()) }

fn wide(s: &OsStr) -> Vec<u16> { s.encode_wide().chain([0]).collect() }

fn nonce() -> Result<String> {
    let mut bytes = [0; 16];
    unsafe { BCryptGenRandom(BCRYPT_ALG_HANDLE::default(), &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG).ok()?; }
    Ok(super::hex(&bytes))
}

type Identity = (u32, u32, u32);
static ORIGINAL: OnceLock<Identity> = OnceLock::new();

fn identity(h: HANDLE) -> Result<Identity> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(h, &mut info)?; }
    if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT).0 != 0
        || info.nNumberOfLinks != 1 || (info.nFileIndexHigh == 0 && info.nFileIndexLow == 0)
    {
        return Err(invalid());
    }
    Ok((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
}

fn named_file(h: HANDLE, expected: &Path) -> Result<Identity> {
    let mut path = vec![0; 32768];
    let len = unsafe { GetFinalPathNameByHandleW(h, &mut path, FILE_NAME_NORMALIZED) } as usize;
    if len == 0 || len >= path.len() || PathBuf::from(OsString::from_wide(&path[..len])) != fs::canonicalize(expected)? {
        return Err(invalid());
    }
    let id = identity(h)?;
    if id != identity(raw(&File::open(expected)?))? { return Err(invalid()); }
    Ok(id)
}

fn pin_directory(live: &Path) -> Result<File> {
    let Some(Component::Prefix(prefix)) = live.components().next() else { return Err(invalid()) };
    let drive = match prefix.kind() {
        Prefix::Disk(d) | Prefix::VerbatimDisk(d) => d,
        _ => return Err(invalid()),
    };
    let root = [drive as u16, b':' as u16, b'\\' as u16, 0];
    if !matches!(unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) }, 2 | 3)
        || !live.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(invalid());
    }
    let dir = live.parent().ok_or_else(invalid)?;
    let pin = OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0).open(dir)?;
    for path in dir.ancestors() {
        if fs::symlink_metadata(path)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(invalid());
        }
    }
    if pin.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(invalid());
    }
    Ok(pin)
}

fn locked(path: &Path) -> Result<File> {
    OpenOptions::new().access_mode(0x8000_0000 | DELETE.0) // GENERIC_READ | DELETE
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).share_mode(FILE_SHARE_READ.0).open(path)
}

fn rename(file: &File, to: &Path) -> Result<()> {
    let name: Vec<u16> = to.as_os_str().encode_wide().collect();
    let bytes = size_of_val(name.as_slice());
    let len = size_of::<FILE_RENAME_INFO>() + bytes;
    let mut storage = vec![0usize; len.div_ceil(size_of::<usize>())];
    let info = storage.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // The zeroed union leaves ReplaceIfExists FALSE. FileName is variable length.
    unsafe {
        (*info).FileNameLength = bytes as u32;
        std::ptr::copy_nonoverlapping(name.as_ptr(), std::ptr::addr_of_mut!((*info).FileName).cast(), name.len());
        SetFileInformationByHandle(raw(file), FileRenameInfo, info.cast(), len as u32)?;
    }
    Ok(())
}

fn dispose(file: &File) -> Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true.into() };
    unsafe {
        SetFileInformationByHandle(raw(file), FileDispositionInfo,
            std::ptr::from_ref(&info).cast(), size_of_val(&info) as u32)?;
    }
    Ok(())
}

fn verify(file: &mut File, size: usize, expected: &str) -> Result<()> {
    if !(64..=MAX_EXE).contains(&size) || file.metadata()?.len() != size as u64 { return Err(invalid()); }
    file.rewind()?;
    let mut header = [0; 64];
    file.read_exact(&mut header)?;
    let pe = u32::from_le_bytes([header[60], header[61], header[62], header[63]]) as usize;
    if !header.starts_with(b"MZ") || pe < 64 || pe + 26 > size { return Err(invalid()); }
    file.seek(SeekFrom::Start(pe as u64))?;
    file.read_exact(&mut header[..26])?;
    let flags = u16::from_le_bytes([header[22], header[23]]);
    if !header.starts_with(b"PE\0\0\x64\x86") || flags & 0x2002 != 2 || header[24..26] != [0x0b, 0x02] {
        return Err(invalid());
    }
    // Re-hash the actual non-writable, rename-locked file after closing its writer.
    file.rewind()?;
    let mut buf = [0; 32 * 1024];
    let mut hash = Sha256::new()?;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 { break; }
        hash.add(&buf[..n])?;
    }
    if hash.finish()? != expected { return Err(invalid()); }
    Ok(())
}

struct Candidate { file: File, temporary: bool }

impl Drop for Candidate {
    fn drop(&mut self) {
        if self.temporary { let _ = dispose(&self.file); }
    }
}

fn stage(path: &Path, size: usize, expected: &str, fill: impl FnOnce(&mut File) -> Result<()>) -> Result<Candidate> {
    let file = OpenOptions::new().write(true).create_new(true).access_mode(0x4000_0000 | DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).share_mode(0).open(path)?;
    let mut writer = Candidate { file, temporary: true };
    let id = identity(raw(&writer.file))?;
    fill(&mut writer.file)?;
    writer.file.sync_all()?;
    writer.temporary = false;
    drop(writer);
    let file = locked(path)?;
    if named_file(raw(&file), path)? != id { return Err(invalid()); }
    let mut candidate = Candidate { file, temporary: true };
    verify(&mut candidate.file, size, expected)?;
    Ok(candidate)
}

fn replace(live: &Path, key: &str, original: Identity, mut next: Candidate,
    run: impl FnOnce(&File) -> Result<()>) -> Result<()> {
    let old = locked(live)?;
    if named_file(raw(&old), live)? != original { return Err(invalid()); }
    let backup = live.with_file_name(format!(".cattleya-{key}.old"));
    rename(&old, &backup)?;
    let attempt = (|| {
        rename(&next.file, live)?;
        next.temporary = false;
        named_file(raw(&old), &backup)?;
        named_file(raw(&next.file), live)?;
        run(&old)
    })();
    if let Err(err) = attempt {
        // Never remove a contested destination. Keep the known old binary on
        // ambiguous errors, rather than risking deletion of the only copy.
        if !next.temporary {
            rename(&next.file, &live.with_file_name(format!(".cattleya-{key}.tmp")))?;
        }
        rename(&old, live)?;
        next.temporary = true;
        return Err(err);
    }
    Ok(())
}

pub(super) fn install(asset: &Asset, expected: &str, deadline: Instant) -> Result<()> {
    let live = std::env::current_exe()?;
    let _pin = pin_directory(&live)?;
    let id = *ORIGINAL.get().ok_or_else(invalid)?;
    let key = nonce()?;
    let temp = live.with_file_name(format!(".cattleya-{key}.tmp"));
    let next = stage(&temp, asset.bytes, expected, |file| {
        let mut hash = Sha256::new()?;
        http::fetch(&asset.url, asset.bytes, deadline, |chunk| {
            hash.add(chunk)?;
            file.write_all(chunk)
        })?;
        if hash.finish()? != expected { return Err(invalid()); }
        Ok(())
    })?;
    replace(&live, &key, id, next, |old| launch(&live, old, &key))
}

// Explicitly duplicate only the rights needed for the handoff. The child
// inherits no unrelated application handles, even if another one is inheritable.
fn inherit(source: HANDLE, rights: u32) -> Result<OwnedHandle> {
    unsafe {
        let me = GetCurrentProcess();
        let mut out = HANDLE::default();
        DuplicateHandle(me, source, me, &mut out, rights, true, DUPLICATE_HANDLE_OPTIONS(0))?;
        Ok(OwnedHandle::from_raw_handle(out.0))
    }
}

fn spawn(live: &Path, handles: &[HANDLE; 3], key: &str) -> Result<OwnedHandle> {
    let packet = format!("{key}.{}.{}.{}", handles[0].0 as usize, handles[1].0 as usize, handles[2].0 as usize);
    #[cfg(not(test))]
    let command = format!("cattleya.exe --cattleya-resume={packet}");
    // libtest has its own entry point. Run the identical handoff in the
    // disposable copy of this test executable, not the developer's installation.
    #[cfg(test)]
    let command = format!("cattleya.exe --exact {RELAUNCH_TEST} --skip=resume-{packet}");
    let mut args = wide(OsStr::new(&command));
    let path = wide(live.as_os_str());
    unsafe {
        let mut len = 0;
        let _ = InitializeProcThreadAttributeList(LPPROC_THREAD_ATTRIBUTE_LIST::default(), 1, 0, &mut len);
        if len == 0 { return Err(io::Error::last_os_error()); }
        let mut storage = vec![0usize; len.div_ceil(size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(list, 1, 0, &mut len)?;
        let mut si = STARTUPINFOEXW { lpAttributeList: list, ..Default::default() };
        si.StartupInfo.cb = size_of_val(&si) as u32;
        let mut pi = PROCESS_INFORMATION::default();
        let result = UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(handles.as_ptr().cast()), size_of_val(handles), None, None)
            .and_then(|()| CreateProcessW(PCWSTR(path.as_ptr()), PWSTR(args.as_mut_ptr()), None, None,
                true, EXTENDED_STARTUPINFO_PRESENT, None, None, &si.StartupInfo, &mut pi));
        DeleteProcThreadAttributeList(list);
        result?;
        let _thread = OwnedHandle::from_raw_handle(pi.hThread.0);
        Ok(OwnedHandle::from_raw_handle(pi.hProcess.0))
    }
}

fn launch(live: &Path, old: &File, key: &str) -> Result<()> {
    unsafe {
        let event = OwnedHandle::from_raw_handle(CreateEventW(None, true, false, None)?.0);
        let child = {
            // A real, limited process handle, not a PID that can be reused.
            let parent = inherit(GetCurrentProcess(), 0x0010_1000)?; // SYNCHRONIZE | QUERY_LIMITED_INFORMATION
            let image = inherit(raw(old), FILE_READ_ATTRIBUTES.0 | DELETE.0 | 0x0010_0000)?;
            let ready = inherit(raw(&event), 2)?; // EVENT_MODIFY_STATE
            spawn(live, &[raw(&parent), raw(&image), raw(&ready)], key)?
        };
        if WaitForMultipleObjects(&[raw(&event), raw(&child)], false, 10_000) != WAIT_OBJECT_0 {
            return Err(io::Error::other("新版本未确认重启"));
        }
    }
    Ok(())
}

pub(crate) struct Backup {
    file: File,
    name: PathBuf,
}

impl Backup {
    // Called only after the normal window, workers and tray have initialized.
    pub(crate) fn cleanup(self) -> Result<()> {
        named_file(raw(&self.file), &self.name)?;
        dispose(&self.file)
    }
}

fn accept(packet: &str, live: &Path, current: Identity) -> Result<Backup> {
    let mut fields = packet.split('.');
    let key = fields.next().ok_or_else(invalid)?;
    if !lower_hex(key, 32) { return Err(invalid()); }
    let mut handles = [HANDLE::default(); 3];
    for handle in &mut handles {
        let value = fields.next().and_then(|s| s.parse::<usize>().ok()).ok_or_else(invalid)?;
        *handle = HANDLE(value as _);
        let mut flags = 0;
        unsafe { GetHandleInformation(*handle, &mut flags)?; }
        if flags & HANDLE_FLAG_INHERIT.0 == 0 { return Err(invalid()); }
    }
    let [process, image, event] = handles;
    if fields.next().is_some() || process == image || process == event || image == event {
        return Err(invalid());
    }
    let _pin = pin_directory(live)?;
    let name = live.with_file_name(format!(".cattleya-{key}.old"));
    // CLI text supplies no PID or path, and cannot confer DELETE. The
    // inherited file must already denote this unique, single-link sibling.
    if named_file(image, &name)? == current { return Err(invalid()); }
    unsafe {
        let mut path = vec![0u16; 32768];
        let mut len = path.len() as u32;
        QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut len)?;
        let parent_path = fs::canonicalize(OsString::from_wide(&path[..len as usize]))?;
        if GetProcessId(process) == GetCurrentProcessId()
            || (parent_path != fs::canonicalize(live)? && parent_path != fs::canonicalize(&name)?)
        {
            return Err(invalid());
        }
        for handle in handles {
            SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))?;
        }
        let parent = OwnedHandle::from_raw_handle(process.0);
        let ready = OwnedHandle::from_raw_handle(event.0);
        let file = File::from_raw_handle(image.0);
        SetEvent(raw(&ready))?;
        if WaitForSingleObject(raw(&parent), 25_000) != WAIT_OBJECT_0 {
            return Err(io::Error::other("原程序尚未退出，保留备份"));
        }
        // The parent may have rolled back instead of exiting immediately.
        named_file(raw(&file), &name)?;
        if identity(raw(&File::open(live)?))? != current { return Err(invalid()); }
        Ok(Backup { file, name })
    }
}

pub(crate) fn resume() -> Result<Option<Backup>> {
    let live = std::env::current_exe()?;
    // Remember identity, not an open file lock. Never overwrite a different
    // file later placed at the same path. Ordinary startup needs no network.
    let id = File::open(&live).and_then(|file| identity(raw(&file)));
    if let Ok(value) = &id { let _ = ORIGINAL.set(*value); }
    let mut args = std::env::args_os().skip(1);
    let arg = args.next().unwrap_or_default();
    let Some(packet) = arg.to_str().and_then(|s| s.strip_prefix("--cattleya-resume=")) else {
        return Ok(None);
    };
    if args.next().is_some() { return Err(invalid()); }
    accept(packet, &live, id?).map(Some)
}

#[cfg(test)]
const RELAUNCH_TEST: &str = "updater::swap::tests::replacement_relaunch";

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(key: &str) -> PathBuf {
        std::env::temp_dir().join(format!("cattleya-ci-{key}"))
    }

    fn fixture() -> Vec<u8> {
        let mut image = vec![0; 512];
        image[..2].copy_from_slice(b"MZ");
        image[60] = 64;
        image[64..70].copy_from_slice(b"PE\0\0\x64\x86");
        image[86] = 2;
        image[88..90].copy_from_slice(&[11, 2]);
        image
    }

    fn stage_copy(dir: &Path, key: &str, bytes: &[u8]) -> Result<Candidate> {
        let path = dir.join(format!(".cattleya-{key}.tmp"));
        let mut hash = Sha256::new()?;
        hash.add(bytes)?;
        stage(&path, bytes.len(), &hash.finish()?, |file| file.write_all(bytes))
    }

    #[test]
    fn corrupt_or_incomplete_staging_never_consumes_an_unrelated_file() -> Result<()> {
        let key = nonce()?;
        let dir = scratch(&key);
        fs::create_dir(&dir)?;
        let temp = dir.join(format!(".cattleya-{key}.tmp"));
        let data = fixture();
        fs::write(&temp, b"unrelated")?;
        assert!(stage_copy(&dir, &key, &data).is_err());
        assert_eq!(fs::read(&temp)?, b"unrelated");
        fs::remove_file(&temp)?;
        assert!(stage(&temp, data.len(), &"a".repeat(64), |f| f.write_all(&data)).is_err());
        assert!(stage(&temp, data.len(), "", |_| Err(io::ErrorKind::TimedOut.into())).is_err());
        for offset in [0, 60, 64, 68, 87, 88] {
            let mut bad = data.clone();
            bad[offset] ^= if offset == 87 { 32 } else { 1 };
            assert!(stage_copy(&dir, &key, &bad).is_err());
            assert!(!temp.exists());
        }
        fs::remove_dir(dir)
    }

    #[test]
    fn no_overwrite_on_collision_and_restore_on_launch_failure() -> Result<()> {
        let key = nonce()?;
        let dir = scratch(&key);
        fs::create_dir(&dir)?;
        let live = dir.join("renamed by user.exe");
        let backup = dir.join(format!(".cattleya-{key}.old"));
        let bytes = fixture();
        fs::write(&live, b"old")?;
        fs::write(&backup, b"unrelated")?;
        let id = identity(raw(&File::open(&live)?))?;
        let candidate = || stage_copy(&dir, &key, &bytes);
        assert!(replace(&live, &key, id, candidate()?, |_| panic!("collision")).is_err());
        assert_eq!(fs::read(&live)?, b"old");
        assert_eq!(fs::read(&backup)?, b"unrelated");
        fs::remove_file(&backup)?;
        assert!(replace(&live, &key, (0, 0, 0), candidate()?, |_| panic!("identity")).is_err());
        let mut reached_launch = false;
        let result = replace(&live, &key, id, candidate()?, |old| {
            reached_launch = true;
            assert_eq!(named_file(raw(old), &backup)?, id);
            assert_eq!(fs::read(&live)?, bytes);
            Err(io::Error::other("simulated CreateProcessW failure"))
        });
        assert!(reached_launch && result.is_err());
        assert_eq!(fs::read(&live)?, b"old");
        assert!(!backup.exists());
        fs::remove_file(live)?;
        fs::remove_dir(dir)
    }

    #[test]
    fn handoff_cannot_authorize_a_path_pid_or_unrelated_backup() -> Result<()> {
        let key = nonce()?;
        let dir = scratch(&key);
        fs::create_dir(&dir)?;
        let live = dir.join("demo.exe");
        let unrelated = dir.join("notes.txt");
        fs::write(&live, b"app")?;
        fs::write(&unrelated, b"keep")?;
        let id = identity(raw(&File::open(&live)?))?;
        for bad in ["notes.txt", "../demo.exe", "123", &format!("{key}.0.0.0")] {
            assert!(accept(bad, &live, id).is_err());
        }
        let wrong = Backup { file: locked(&unrelated)?, name: live.clone() };
        assert!(wrong.cleanup().is_err());
        assert_eq!(fs::read(&unrelated)?, b"keep");
        fs::remove_file(live)?;
        fs::remove_file(unrelated)?;
        fs::remove_dir(dir)
    }

    #[test]
    fn an_unrelated_parent_cannot_complete_the_handshake() -> Result<()> {
        // The new test PE is real but this launcher isn't the old sibling.
        // It must refuse to acknowledge; the original name must be restored.
        let key = nonce()?;
        let dir = scratch(&key);
        fs::create_dir(&dir)?;
        let live = dir.join("renamed.exe");
        fs::write(&live, b"old")?;
        let id = identity(raw(&File::open(&live)?))?;
        let next = stage_copy(&dir, &key, &fs::read(std::env::current_exe()?)?)?;
        let mut attempted = false;
        let result = replace(&live, &key, id, next, |old| {
            attempted = true;
            launch(&live, old, &key)
        });
        assert!(attempted && result.is_err());
        assert_eq!(fs::read(&live)?, b"old");
        assert!(!dir.join("ready").exists());
        assert!(!dir.join(format!(".cattleya-{key}.old")).exists());
        fs::remove_file(live)?;
        fs::remove_dir(dir)
    }

    #[test]
    fn replacement_relaunch() -> Result<()> {
        use std::process::Command;
        use std::time::Duration;
        let image = std::env::current_exe()?;
        let label = "Cattleya portable.exe";
        let mode = std::env::args().find_map(|s| s.strip_prefix("--skip=").map(str::to_owned));
        if let Some(packet) = mode.as_deref().and_then(|s| s.strip_prefix("resume-")) {
            let id = identity(raw(&File::open(&image)?))?;
            let old = accept(packet, &image, id)?;
            old.cleanup()?;
            File::create_new(image.with_file_name("ready"))?;
            return Ok(());
        }
        if let Some(key) = mode.as_deref().and_then(|s| s.strip_prefix("start-")) {
            assert!(lower_hex(key, 32));
            let dir = scratch(key);
            assert_eq!(fs::canonicalize(&image)?, fs::canonicalize(dir.join(label))?);
            let _pin = pin_directory(&image)?;
            let id = identity(raw(&File::open(&image)?))?;
            let next = stage_copy(&dir, key, &fs::read(&image)?)?;
            return replace(&image, key, id, next, |old| launch(&image, old, key));
        }

        // Rehearse an in-use PE swap, actual CreateProcessW handoff, parent
        // exit and cleanup. A disposable copy of libtest keeps this offline.
        assert_ne!(image.file_name(), Some(OsStr::new(label)));
        let key = nonce()?;
        let dir = scratch(&key);
        fs::create_dir(&dir)?;
        let live = dir.join(label);
        let config = dir.join("config.ini");
        let ready = dir.join("ready");
        fs::copy(image, &live)?;
        fs::write(&config, b"x=20\ny=80")?;
        let id = identity(raw(&File::open(&live)?))?;
        let output = Command::new(&live).args(["--exact", RELAUNCH_TEST, "--nocapture"])
            .arg(format!("--skip=start-{key}")).output()?;
        assert!(output.status.success(), "{} {}", String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr));
        let limit = Instant::now() + Duration::from_secs(10);
        while !ready.exists() && Instant::now() < limit { std::thread::sleep(Duration::from_millis(20)); }
        assert!(ready.exists(), "replacement did not accept handoff");
        assert!(!dir.join(format!(".cattleya-{key}.old")).exists());
        assert_ne!(identity(raw(&File::open(&live)?))?, id);
        assert_eq!(fs::read(&config)?, b"x=20\ny=80");
        fs::remove_file(config)?;
        fs::remove_file(ready)?;
        // The child may still be leaving libtest when its marker appears.
        while let Err(err) = fs::remove_file(&live) {
            if Instant::now() >= limit { return Err(err); }
            std::thread::sleep(Duration::from_millis(20));
        }
        fs::remove_dir(dir)
    }
}
