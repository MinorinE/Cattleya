//! Handle-based atomic PE swap and inherited-handle backup cleanup.
use super::{http, invalid, lower_hex, Asset, Sha256, MAX_EXE};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Result, Seek, SeekFrom, Write};
use std::mem::{size_of, size_of_val};
use std::os::windows::{
    ffi::{OsStrExt, OsStringExt},
    fs::OpenOptionsExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::{Path, PathBuf};
use std::time::Instant;
use windows::{
    core::{PCWSTR, PWSTR},
    Win32::{
        Foundation::{DuplicateHandle, SetHandleInformation, DUPLICATE_HANDLE_OPTIONS,
            HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0},
        Security::Cryptography::{BCryptGenRandom, BCRYPT_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG},
        Storage::FileSystem::{
            FileDispositionInfo, FileRenameInfo, GetFileInformationByHandle,
            SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_DISPOSITION_INFO,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_READ,
        },
        System::Threading::{
            CreateEventW, CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess,
            GetCurrentProcessId, GetProcessId, InitializeProcThreadAttributeList,
            QueryFullProcessImageNameW, SetEvent, UpdateProcThreadAttribute,
            WaitForMultipleObjects, WaitForSingleObject, EXTENDED_STARTUPINFO_PRESENT,
            LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROCESS_NAME_WIN32,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTUPINFOEXW,
        },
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

fn identity(h: HANDLE) -> Result<Identity> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(h, &mut info)?; }
    Ok((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
}

fn locked(path: &Path) -> Result<File> {
    OpenOptions::new().access_mode(0x8000_0000 | DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).share_mode(FILE_SHARE_READ.0).open(path)
}

fn rename(file: &File, to: &Path) -> Result<()> {
    let name: Vec<u16> = to.as_os_str().encode_wide().collect();
    let bytes = size_of_val(name.as_slice());
    let len = size_of::<FILE_RENAME_INFO>() + bytes;
    let mut storage = vec![0usize; len.div_ceil(size_of::<usize>())];
    let info = storage.as_mut_ptr().cast::<FILE_RENAME_INFO>();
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
    fn drop(&mut self) { if self.temporary { let _ = dispose(&self.file); } }
}

fn stage(path: &Path, size: usize, expected: &str, fill: impl FnOnce(&mut File) -> Result<()>) -> Result<Candidate> {
    let file = OpenOptions::new().write(true).create_new(true).access_mode(0x4000_0000 | DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).share_mode(0).open(path)?;
    let mut writer = Candidate { file, temporary: true };
    fill(&mut writer.file)?;
    writer.file.sync_all()?;
    writer.temporary = false;
    drop(writer);
    let mut candidate = Candidate { file: locked(path)?, temporary: true };
    verify(&mut candidate.file, size, expected)?;
    Ok(candidate)
}

fn replace(live: &Path, key: &str, mut next: Candidate, run: impl FnOnce(&File) -> Result<()>) -> Result<()> {
    let old = locked(live)?;
    let backup = live.with_file_name(format!(".cattleya-{key}.old"));
    rename(&old, &backup)?;
    let attempt = (|| {
        rename(&next.file, live)?;
        next.temporary = false;
        run(&old)
    })();
    if let Err(err) = attempt {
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
    let key = nonce()?;
    let temp = live.with_file_name(format!(".cattleya-{key}.tmp"));
    let next = stage(&temp, asset.bytes, expected, |file| {
        http::fetch(&asset.url, asset.bytes, deadline, |chunk| file.write_all(chunk))
    })?;
    replace(&live, &key, next, |old| launch(&live, old, &key))
}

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
            let parent = inherit(GetCurrentProcess(), 0x0010_1000)?;
            let image = inherit(raw(old), FILE_READ_ATTRIBUTES.0 | DELETE.0 | 0x0010_0000)?;
            let ready = inherit(raw(&event), 2)?;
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
    path: PathBuf,
}

impl Backup {
    pub(crate) fn path(&self) -> &Path { &self.path }

    pub(crate) fn cleanup(self) -> Result<()> {
        dispose(&self.file)
    }
}

fn accept(packet: &str, live: &Path) -> Result<(Backup, OwnedHandle)> {
    let mut fields = packet.split('.');
    let key = fields.next().ok_or_else(invalid)?;
    if !lower_hex(key, 32) { return Err(invalid()); }
    let mut handles = [HANDLE::default(); 3];
    for handle in &mut handles {
        let value = fields.next().and_then(|s| s.parse::<usize>().ok()).filter(|&v| v != 0).ok_or_else(invalid)?;
        *handle = HANDLE(value as _);
    }
    let [process, image, event] = handles;
    if fields.next().is_some() || process == image || process == event || image == event {
        return Err(invalid());
    }
    let name = live.with_file_name(format!(".cattleya-{key}.old"));
    let expected_id = identity(raw(&File::open(&name)?))?;
    if identity(image)? != expected_id || expected_id == identity(raw(&File::open(live)?))? {
        return Err(invalid());
    }
    unsafe {
        let mut path = vec![0u16; 4096];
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
        // This acknowledges the handoff, not successful application startup.
        SetEvent(raw(&ready))?;
        Ok((Backup { file, path: name }, parent))
    }
}

fn wait_for_exit(parent: OwnedHandle, backup: Backup, timeout_ms: u32) -> Result<Backup> {
    if unsafe { WaitForSingleObject(raw(&parent), timeout_ms) } != WAIT_OBJECT_0 {
        return Err(io::Error::other(format!(
            "未确认原程序退出，新版未启动。请先退出旧进程，再手动启动新版。\n旧版备份：{}", backup.path.display()
        )));
    }
    Ok(backup)
}

pub(crate) fn resume() -> Result<Option<Backup>> {
    let mut args = std::env::args_os().skip(1);
    let arg = args.next().unwrap_or_default();
    let Some(packet) = arg.to_str().and_then(|s| s.strip_prefix("--cattleya-resume=")) else {
        return Ok(None);
    };
    if args.next().is_some() { return Err(invalid()); }
    // Before the ACK the parent owns recovery. Never prompt on an unverified packet.
    let (backup, parent) = accept(packet, &std::env::current_exe()?)?;
    wait_for_exit(parent, backup, 25_000).inspect_err(|e| crate::update_error(&e.to_string())).map(Some)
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
    fn staging_rejects_corrupt_pe_or_bad_hash_and_cleans_up() -> Result<()> {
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
        assert!(!temp.exists());
        let mut bad = data.clone();
        bad[64] ^= 1;
        assert!(stage_copy(&dir, &key, &bad).is_err());
        assert!(!temp.exists());
        fs::remove_dir(dir)
    }

    #[test]
    fn replace_restores_on_launch_failure_and_rejects_bad_resume() -> Result<()> {
        let key = nonce()?;
        let dir = scratch(&key);
        fs::create_dir(&dir)?;
        let live = dir.join("demo.exe");
        let backup = dir.join(format!(".cattleya-{key}.old"));
        let bytes = fixture();
        fs::write(&live, b"old")?;
        fs::write(&backup, b"unrelated")?;
        assert!(replace(&live, &key, stage_copy(&dir, &key, &bytes)?, |_| panic!("collision")).is_err());
        assert_eq!(fs::read(&backup)?, b"unrelated");
        fs::remove_file(&backup)?;
        let res = replace(&live, &key, stage_copy(&dir, &key, &bytes)?, |_| Err(io::Error::other("boom")));
        assert!(res.is_err());
        assert_eq!(fs::read(&live)?, b"old");
        assert!(!backup.exists());
        for bad in ["notes.txt", "../demo.exe", &format!("{key}.0.0.0")] {
            assert!(accept(bad, &live).is_err());
        }
        fs::remove_file(live)?;
        fs::remove_dir(dir)
    }

    #[test]
    fn handoff_timeout_preserves_backup_and_reports_its_path() -> Result<()> {
        let path = scratch(&nonce()?);
        fs::write(&path, b"previous")?;
        let backup = Backup { file: File::open(&path)?, path: path.clone() };
        let pending = unsafe { OwnedHandle::from_raw_handle(CreateEventW(None, true, false, None)?.0) };
        let Err(error) = wait_for_exit(pending, backup, 0) else { panic!("unconfirmed exit") };
        assert!(error.to_string().contains(path.to_string_lossy().as_ref()));
        assert_eq!(fs::read(&path)?, b"previous");
        fs::remove_file(path)
    }

    #[test]
    fn replacement_relaunch() -> Result<()> {
        use std::process::Command;
        use std::time::Duration;
        let image = std::env::current_exe()?;
        let label = "Cattleya portable.exe";
        let mode = std::env::args().find_map(|s| s.strip_prefix("--skip=").map(str::to_owned));
        if let Some(packet) = mode.as_deref().and_then(|s| s.strip_prefix("resume-")) {
            let (backup, parent) = accept(packet, &image)?;
            let backup = wait_for_exit(parent, backup, 25_000)?;
            let key = packet.split_once('.').ok_or_else(invalid)?.0;
            assert_eq!(backup.path(), image.with_file_name(format!(".cattleya-{key}.old")));
            assert!(backup.path().is_file());
            backup.cleanup()?;
            File::create_new(image.with_file_name("ready"))?;
            return Ok(());
        }
        if let Some(key) = mode.as_deref().and_then(|s| s.strip_prefix("start-")) {
            let dir = scratch(key);
            let next = stage_copy(&dir, key, &fs::read(&image)?)?;
            return replace(&image, key, next, |old| launch(&image, old, key));
        }
        let key = nonce()?;
        let dir = scratch(&key);
        fs::create_dir(&dir)?;
        let live = dir.join(label);
        let ready = dir.join("ready");
        fs::copy(image, &live)?;
        let id = identity(raw(&File::open(&live)?))?;
        let output = Command::new(&live).args(["--exact", RELAUNCH_TEST, "--nocapture"])
            .arg(format!("--skip=start-{key}")).output()?;
        assert!(output.status.success());
        let limit = Instant::now() + Duration::from_secs(10);
        while !ready.exists() && Instant::now() < limit { std::thread::sleep(Duration::from_millis(20)); }
        assert!(ready.exists());
        assert!(!dir.join(format!(".cattleya-{key}.old")).exists());
        assert_ne!(identity(raw(&File::open(&live)?))?, id);
        fs::remove_file(ready)?;
        while let Err(err) = fs::remove_file(&live) {
            if Instant::now() >= limit { return Err(err); }
            std::thread::sleep(Duration::from_millis(20));
        }
        fs::remove_dir(dir)
    }
}
