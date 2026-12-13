use super::{invalid, DOWNLOAD, LATEST};
use std::ffi::c_void;
use std::io::{self, Result};
use std::ptr::{null, null_mut};
use std::time::Instant;

type Raw = *mut c_void;
#[link(name = "winhttp")]
extern "system" {
    fn WinHttpOpen(agent: *const u16, access: u32, proxy: *const u16, bypass: *const u16, flags: u32) -> Raw;
    fn WinHttpSetTimeouts(h: Raw, resolve: i32, connect: i32, send: i32, receive: i32) -> i32;
    fn WinHttpConnect(session: Raw, host: *const u16, port: u16, reserved: u32) -> Raw;
    fn WinHttpOpenRequest(conn: Raw, method: *const u16, path: *const u16, version: *const u16,
        referer: *const u16, accept: *const *const u16, flags: u32) -> Raw;
    fn WinHttpSetOption(h: Raw, option: u32, value: Raw, len: u32) -> i32;
    fn WinHttpSendRequest(req: Raw, headers: *const u16, len: u32, data: Raw, n: u32, total: u32, context: usize) -> i32;
    fn WinHttpReceiveResponse(req: Raw, reserved: Raw) -> i32;
    fn WinHttpQueryHeaders(req: Raw, info: u32, header: *const u16, data: Raw, len: *mut u32, index: *mut u32) -> i32;
    fn WinHttpReadData(req: Raw, data: Raw, len: u32, read: *mut u32) -> i32;
    fn WinHttpCloseHandle(h: Raw) -> i32;
}

struct Http(Raw);
impl Drop for Http {
    fn drop(&mut self) { unsafe { WinHttpCloseHandle(self.0); } }
}

impl Http {
    fn open(h: Raw) -> Result<Self> {
        if h.is_null() { Err(io::Error::last_os_error()) } else { Ok(Self(h)) }
    }

    fn location(&self) -> Result<String> {
        let mut buf = [0u16; 8193];
        let mut len = std::mem::size_of_val(&buf) as u32;
        unsafe {
            check(WinHttpQueryHeaders(self.0, 33, null(), buf.as_mut_ptr().cast(), &mut len, null_mut()))?;
        }
        String::from_utf16(&buf[..len as usize / 2]).map_err(|_| invalid())
    }
}

fn check(ok: i32) -> Result<()> {
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }

// The origin is constructed locally from a stable tag and an exact asset name,
// never from an untrusted API URL. Only its signed CDN hops may change host.
pub(super) fn endpoint<'a>(origin: &str, url: &'a str, hop: u8) -> Result<(&'a str, &'a str)> {
    if url.len() > 8192 || !url.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'#' | b'\\')) {
        return Err(invalid());
    }
    let rest = url.strip_prefix("https://").ok_or_else(invalid)?;
    let (host, path) = rest.split_at(rest.find('/').ok_or_else(invalid)?);
    let asset = origin.strip_prefix(DOWNLOAD).and_then(|s| s.strip_prefix('/'))
        .and_then(|s| s.split_once('/')).is_some_and(|(tag, name)| {
            super::version(tag).is_some() && (name == super::SUMS
                || name == format!("cattleya-{tag}-windows-x86_64.exe"))
        });
    let allowed = if hop == 0 {
        origin == url && (origin == LATEST || asset)
    } else {
        hop <= 3 && asset && matches!(host, "objects.githubusercontent.com" | "release-assets.githubusercontent.com")
    };
    if !allowed || path.starts_with("//") { return Err(invalid()); }
    Ok((host, path))
}

pub(super) fn remaining(deadline: Instant) -> Result<i32> {
    let ms = deadline.saturating_duration_since(Instant::now()).as_millis();
    if ms == 0 { return Err(io::Error::from(io::ErrorKind::TimedOut)); }
    Ok(ms.min(5000) as i32)
}

pub(super) fn text(url: &str, max: usize, deadline: Instant) -> Result<String> {
    let mut data = Vec::new();
    fetch(url, max, deadline, |chunk| { data.extend_from_slice(chunk); Ok(()) })?;
    String::from_utf8(data).map_err(|_| invalid())
}

pub(super) fn fetch(origin: &str, max: usize, deadline: Instant,
    mut consume: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
    let mut url = origin.to_owned();
    unsafe {
        let session = Http::open(WinHttpOpen(wide("Cattleya-Updater").as_ptr(), 1, null(), null(), 0))?;
        for hop in 0..=3 {
            let (host, path) = endpoint(origin, &url, hop)?;
            let ms = remaining(deadline)?;
            check(WinHttpSetTimeouts(session.0, ms, ms, ms, ms))?;
            let conn = Http::open(WinHttpConnect(session.0, wide(host).as_ptr(), 443, 0))?;
            // SECURE | ESCAPE_DISABLE preserves the CDN's signed query exactly.
            let req = Http::open(WinHttpOpenRequest(conn.0, null(), wide(path).as_ptr(),
                null(), null(), null(), 0x0080_0040))?;
            let mut disable = 1u32 | 2 | 4; // cookies, automatic redirects, authentication
            check(WinHttpSetOption(req.0, 63, (&mut disable as *mut u32).cast(), 4))?;
            check(WinHttpSendRequest(req.0, null(), 0, null_mut(), 0, 0, 0))?;
            remaining(deadline)?;
            check(WinHttpReceiveResponse(req.0, null_mut()))?;
            let (mut status, mut len) = (0u32, 4);
            check(WinHttpQueryHeaders(req.0, 19 | 0x20000000, null(),
                (&mut status as *mut u32).cast(), &mut len, null_mut()))?;
            match status {
                301 | 302 | 303 | 307 | 308 => { url = req.location()?; continue; }
                200 => {}
                _ => return Err(io::Error::other(format!("GitHub HTTP {status}"))),
            }
            let mut buf = [0u8; 32 * 1024];
            let mut left = max;
            loop {
                remaining(deadline)?;
                let mut read = 0;
                check(WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read))?;
                remaining(deadline)?;
                if read == 0 { return Ok(()); }
                left = left.checked_sub(read as usize).ok_or_else(invalid)?;
                consume(&buf[..read as usize])?;
            }
        }
    }
    Err(invalid())
}
