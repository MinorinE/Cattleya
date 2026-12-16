//! A manual, portable updater. The manifest checks integrity, not authorship:
//! the release account and HTTPS remain the trust boundary.
mod http;
mod swap;
#[cfg(test)]
mod tests;

use crate::netease_cdp::Json;
use std::io::{self, Result};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    Security::Cryptography::*,
    UI::WindowsAndMessaging::*,
};

pub(crate) use swap::{resume, Backup};

pub(crate) const TAG: &str = match option_env!("CATTLEYA_RELEASE_TAG") {
    Some(tag) => tag,
    None => concat!("v", env!("CARGO_PKG_VERSION")),
};
pub(crate) const WM_UPDATE_READY: u32 = WM_APP + 12;
const LATEST: &str = "https://api.github.com/repos/MinorinE/Cattleya/releases/latest";
const DOWNLOAD: &str = "https://github.com/MinorinE/Cattleya/releases/download";
const SUMS: &str = "SHA256SUMS.txt";
const MAX_EXE: usize = 16 * 1024 * 1024;
const MAX_SUMS: usize = 4096;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "更新信息、文件或校验值不符合要求")
}

fn version(tag: &str) -> Option<[u32; 3]> {
    let mut parts = tag.strip_prefix('v')?.split('.');
    let mut result = [0; 3];
    for number in &mut result {
        let s = parts.next()?;
        if (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *number = s.parse().ok()?;
    }
    parts.next().is_none().then_some(result)
}

fn lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

struct Asset {
    name: String,
    url: String,
    bytes: usize,
    digest: Option<String>,
}

impl Asset {
    fn find(items: &[Json<'_>], tag: &str, name: String, max: usize) -> Option<Self> {
        let mut matches = items.iter().filter(|a| {
            a.field("name").and_then(Json::string) == Some(name.as_str())
        });
        let item = matches.next()?;
        let url = format!("{DOWNLOAD}/{tag}/{name}");
        let Json::Atom(size) = item.field("size")? else { return None };
        let bytes = size.parse::<usize>().ok()?;
        if matches.next().is_some() || !(1..=max).contains(&bytes)
            || item.field("browser_download_url")?.string()? != url
        {
            return None;
        }
        let digest = match item.field("digest") {
            None | Some(Json::Atom("null")) => None,
            Some(value) => {
                let hash = value.string()?.strip_prefix("sha256:")?;
                if !lower_hex(hash, 64) { return None; }
                Some(hash.to_owned())
            }
        };
        Some(Self { name, url, bytes, digest })
    }

    fn agrees(&self, digest: &str) -> bool {
        self.digest.as_deref().is_none_or(|d| d == digest)
    }
}

struct Release {
    tag: String,
    exe: Asset,
    zip: Asset,
    sums: Asset,
}

impl Release {
    fn parse(body: &str, installed: &str) -> Result<Option<Self>> {
        let doc = Json::parse(body).ok_or_else(invalid)?;
        if doc.field("draft") != Some(&Json::Atom("false"))
            || doc.field("prerelease") != Some(&Json::Atom("false"))
        {
            return Err(invalid());
        }
        let tag = doc.field("tag_name").and_then(Json::string).ok_or_else(invalid)?;
        if version(tag).ok_or_else(invalid)? <= version(installed).ok_or_else(invalid)? {
            return Ok(None);
        }
        let assets = doc.field("assets").and_then(Json::array).ok_or_else(invalid)?;
        let stem = format!("cattleya-{tag}-windows-x86_64");
        let find = |name, max| Asset::find(assets, tag, name, max).ok_or_else(invalid);
        Ok(Some(Self {
            tag: tag.to_owned(),
            exe: find(format!("{stem}.exe"), MAX_EXE)?,
            zip: find(format!("{stem}.zip"), MAX_EXE)?,
            sums: find(SUMS.to_owned(), MAX_SUMS)?,
        }))
    }

    fn expected<'a>(&self, sums: &'a str) -> Result<&'a str> {
        let (mut exe, mut zip) = (None, None);
        for line in sums.lines() {
            let (digest, label) = line.split_once("  ").ok_or_else(invalid)?;
            if !lower_hex(digest, 64) { return Err(invalid()); }
            if label == self.exe.name && self.exe.agrees(digest) && exe.is_none() {
                exe = Some(digest);
            } else if label == self.zip.name && self.zip.agrees(digest) && zip.is_none() {
                zip = Some(digest);
            } else {
                return Err(invalid());
            }
        }
        exe.filter(|_| zip.is_some()).ok_or_else(invalid)
    }

    fn install(self) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(60);
        let sums = http::text(&self.sums.url, self.sums.bytes, deadline)?;
        let mut hash = Sha256::new()?;
        hash.add(sums.as_bytes())?;
        if sums.len() != self.sums.bytes || !self.sums.agrees(&hash.finish()?) {
            return Err(invalid());
        }
        let expected = self.expected(&sums)?;
        swap::install(&self.exe, expected, deadline)
    }
}

struct Sha256(BCRYPT_HASH_HANDLE);

impl Sha256 {
    fn new() -> Result<Self> {
        let mut h = BCRYPT_HASH_HANDLE::default();
        unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut h, None, None, 0).ok()?; }
        Ok(Self(h))
    }

    fn add(&mut self, bytes: &[u8]) -> Result<()> {
        unsafe { BCryptHashData(self.0, bytes, 0).ok()?; }
        Ok(())
    }

    fn finish(self) -> Result<String> {
        let mut bytes = [0; 32];
        unsafe { BCryptFinishHash(self.0, &mut bytes, 0).ok()?; }
        Ok(hex(&bytes))
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) { unsafe { let _ = BCryptDestroyHash(self.0); } }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

enum Outcome { Checked(Option<Box<Release>>), Restart }
enum Job { Idle, Checking, Asking, Installing, RestartRequired, Done(Result<Outcome>) }
static JOB: Mutex<Job> = Mutex::new(Job::Idle);

fn state() -> std::sync::MutexGuard<'static, Job> {
    JOB.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn menu_item() -> (PCWSTR, bool) {
    match &*state() {
        Job::Idle => (w!("检查更新…"), true),
        Job::RestartRequired => (w!("请手动重启"), false),
        Job::Installing | Job::Done(Ok(Outcome::Restart)) => (w!("正在更新…"), false),
        _ => (w!("正在检查更新…"), false),
    }
}

pub(crate) fn installing() -> bool {
    matches!(*state(),
        Job::Installing | Job::Done(Ok(Outcome::Restart)))
}

fn start(hwnd: HWND, release: Option<Box<Release>>) {
    let mut job = state();
    *job = match (&*job, &release) {
        (Job::Idle, None) => Job::Checking,
        (Job::Asking, Some(_)) => Job::Installing,
        _ => return,
    };
    drop(job);
    let target = hwnd.0 as isize;
    let finish = move |result| {
        *state() = Job::Done(result);
        unsafe {
            let hwnd = HWND(target as _);
            if PostMessageW(hwnd, WM_UPDATE_READY, WPARAM(0), LPARAM(0)).is_err()
                && SendNotifyMessageW(hwnd, WM_UPDATE_READY, WPARAM(0), LPARAM(0)).is_err()
            {
                // A lost notification must not trap the old process behind installing().
                let mut job = state();
                if let Job::Done(result) = &*job {
                    *job = if matches!(result, Ok(Outcome::Restart)) { Job::RestartRequired } else { Job::Idle };
                }
            }
        }
    };
    if let Err(err) = std::thread::Builder::new().name("update".into()).spawn(move || {
        let result = match release {
            None => http::text(LATEST, 256 * 1024, Instant::now() + Duration::from_secs(15))
                .and_then(|body| Release::parse(&body, TAG)).map(|r| Outcome::Checked(r.map(Box::new))),
            Some(r) => r.install().map(|_| Outcome::Restart),
        };
        finish(result);
    }) {
        finish(Err(err));
    }
}

pub(crate) fn check(hwnd: HWND) { start(hwnd, None); }

pub(crate) unsafe fn ready(hwnd: HWND) {
    let mut job = state();
    if !matches!(*job, Job::Done(_)) { return; }
    let Job::Done(result) = std::mem::replace(&mut *job, Job::Asking) else { return };
    drop(job);
    let show = |msg: &str, style| {
        let text: Vec<_> = msg.encode_utf16().chain([0]).collect();
        crate::frame::modal(hwnd, || MessageBoxW(hwnd, PCWSTR(text.as_ptr()), w!("Cattleya 更新"), style))
    };
    match result {
        Ok(Outcome::Checked(Some(r))) => {
            let question = format!("发现新版本 {}（当前 {}）。\n下载并校验后将替换当前程序，保留配置。\n现在更新并重启吗？", r.tag, TAG);
            if show(&question, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) == IDYES
                && IsWindow(hwnd).as_bool() && crate::inline_edit::prepare_exit(hwnd) {
                start(hwnd, Some(r));
                return;
            }
        }
        Ok(Outcome::Checked(None)) => { show(&format!("当前 {}，没有更新的稳定版。", TAG), MB_ICONINFORMATION); }
        Ok(Outcome::Restart) => {
            if let Err(err) = crate::destroy_main(hwnd) {
                *state() = Job::RestartRequired;
                show(&format!("新版已安装，但原程序退出失败：{err}。请手动退出并重启。"), MB_ICONWARNING);
                return;
            }
        }
        Err(err) => {
            show(&format!("更新未完成：{err}。\n请检查网络或目录写入权限，必要时保留原程序备份。"), MB_ICONWARNING);
        }
    }
    *state() = Job::Idle;
}
