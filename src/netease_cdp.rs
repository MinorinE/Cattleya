//! Optional local CloudMusic transport. No background listener or timer. Calls
//! belong on the media worker and are scoped to the configured port and page.
use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Error {
    Unavailable,
    // A write may have reached the player. Never repeat a toggle via hotkey.
    Indeterminate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub(crate) timeline: Option<(i64, i64)>, // position, duration (ms)
    liked: Option<bool>,
}

impl Snapshot {
    pub(crate) fn get_liked(&self) -> Option<bool> { self.liked }
}

pub(crate) fn snapshot(port: u16, track_id: u64) -> Option<Snapshot> {
    let state = call(port, Action::Read, track_id).ok()?;
    (state.timeline.is_some() || state.liked.is_some()).then_some(state)
}

pub(crate) fn seek(port: u16, seconds: f64, track_id: u64) -> Result<(), Error> {
    if !seconds.is_finite() || seconds < 0.0 || seconds > 86_400.0 {
        return Err(Error::Unavailable);
    }
    call(port, Action::Seek(seconds), track_id).map(|_| ())
}

pub(crate) fn toggle_like(port: u16, track_id: u64) -> Result<Option<bool>, Error> {
    call(port, Action::Toggle, track_id).map(|s| s.liked)
}

enum Action { Read, Toggle, Seek(f64) }

fn call(port: u16, action: Action, track_id: u64) -> Result<Snapshot, Error> {
    use Error::{Indeterminate, Unavailable};
    let current = || crate::smtc::track_epoch() == track_id;
    if port < 1024 || !current() { return Err(Unavailable); }
    let until = Instant::now() + Duration::from_millis(1200);
    let pid = owner(port).ok_or(Unavailable)?;
    let session = Http::session().ok_or(Unavailable)?;
    let address = wide("127.0.0.1");
    let conn = Http::new(unsafe { WinHttpConnect(session.0, address.as_ptr(), port, 0) })
        .ok_or(Unavailable)?;
    let list = conn.get("/json/list", false, until).ok_or(Unavailable)?;
    let pages = list.receive(until).ok_or(Unavailable)?;
    let path = page(&pages, port).ok_or(Unavailable)?;
    drop(list);
    let upgrade = conn.get(path, true, until).ok_or(Unavailable)?;
    let socket = upgrade.upgrade().ok_or(Unavailable)?;
    drop(upgrade);
    let message = request(action);
    if owner(port) != Some(pid) || Instant::now() >= until || !current() {
        return Err(Unavailable);
    }
    // From this point a lost acknowledgement is not permission to retry.
    socket.send(message.as_bytes(), until).ok_or(Indeterminate)?;
    let body = socket.receive(until).ok_or(Indeterminate)?;
    reply(&body)
}

// Only fixed controls inside the player bar. No selectors, scripts, or URLs are
// taken from config. Unknown layouts fall back instead of guessing a like state.
const PLAYER: &str = r#"(async mode=>{
 if(location.href.split(/[?#]/)[0]!=='orpheus://orpheus/pub/app.html')return null;
 const bar=document.querySelector('[class*=DefaultBarWrapper_],#main-player,.m-player,.m-player-fm,[class*=VinylPageBarWrapper_]');
 if(!bar)return null;
 const find=s=>bar.querySelector(s);
 const heart=()=>find('[aria-label="喜欢"],[aria-label="取消喜欢"],[title="喜欢"],[title="取消喜欢"],[title="已喜欢"],[class*=LikeButton_],.btn-love,.btn-like,[data-action="like"]');
 const liked=h=>{
  if(!h)return null;
  const pressed=h.getAttribute('aria-pressed');
  if(pressed==='true'||pressed==='false')return pressed==='true';
  const label=h.getAttribute('aria-label')||h.getAttribute('title')||'';
  if(/^(取消喜欢|已喜欢|不再喜欢)/.test(label)||h.matches('.z-loved,.z-liked,.is-liked'))return true;
  return /^喜欢(\s|$)/.test(label)?false:null;
 };
 const before=liked(heart());
 if(mode==='toggle'){
  const h=heart();
  if(!h||h.disabled||h.getAttribute('aria-disabled')==='true'||typeof h.click!=='function')return null;
  h.click();
  await new Promise(done=>setTimeout(done,90));
  const now=liked(heart());
  return [now!==before?now:null,null,null];
 }
 const audio=[...document.querySelectorAll('audio')].filter(a=>Number.isFinite(a.duration)&&a.duration>0&&a.readyState>0);
 const track=audio.length===1?audio[0]:null;
 const times=[...bar.querySelectorAll('[class*=Time],[class*=time],[class*=Duration],.now,.all')]
  .filter(t=>!t.childElementCount).flatMap(t=>t.textContent.match(/(?:\d+:)?\d+:\d{2}/g)||[])
  .map(t=>t.split(':').reduce((s,v)=>s*60+Number(v),0));
 const duration=track?track.duration:times.length===2?times[1]:null;
 const position=track?track.currentTime:times.length===2?times[0]:null;
 if(mode==='read')return [before,position,duration];
 if(!duration||mode<0||mode>duration+1)return null;
 const sec=Math.min(mode,duration);
 if(track&&track.seekable.length){track.currentTime=sec;}
 else{
  const rail=find('[class*=Progress] .cmd-slider-rail,[class*=Progress] [role=slider],.m-pbar .prg,.m-pbar .bar,[class*=ProgressBar_][role=slider]');
  if(!rail||rail.closest('.cmd-slider-disabled,[aria-disabled=true]'))return null;
  const r=rail.getBoundingClientRect();
  if(r.width<80||r.height<=0)return null;
  const point={clientX:r.left+sec/duration*r.width,clientY:r.top+r.height/2,bubbles:true,button:0};
  rail.dispatchEvent(new MouseEvent('mousedown',{...point,buttons:1}));
  rail.dispatchEvent(new MouseEvent('mouseup',point));
 }
 return [before,null,null];
})"#;

fn request(action: Action) -> String {
    let mode = match action {
        Action::Read => "'read'".to_string(),
        Action::Toggle => "'toggle'".to_string(),
        Action::Seek(value) => format!("{value:.3}"),
    };
    let script = PLAYER.replace('\\', "\\\\").replace('"', "\\\"").replace(['\r', '\n'], "");
    format!(r#"{{"id":1,"method":"Runtime.evaluate","params":{{"expression":"{script}({mode})","returnByValue":true,"awaitPromise":true,"timeout":500}}}}"#)
}

fn page(body: &str, port: u16) -> Option<&str> {
    let root = Json::parse(body)?;
    let prefix = format!("ws://127.0.0.1:{port}");
    for node in root.array()? {
        if node.field("type").and_then(Json::string) != Some("page") { continue; }
        let url = node.field("url")?.string()?;
        if url.split(['#', '?']).next()? != "orpheus://orpheus/pub/app.html" { continue; }
        let path = node.field("webSocketDebuggerUrl")?.string()?.strip_prefix(&prefix)?;
        let id = path.strip_prefix("/devtools/page/")?;
        if (1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Some(path);
        }
    }
    None
}

fn reply(body: &str) -> Result<Snapshot, Error> {
    use Error::{Indeterminate, Unavailable};
    let root = Json::parse(body).ok_or(Indeterminate)?;
    if root.field("id") != Some(&Json::Atom("1")) || root.field("error").is_some() {
        return Err(Indeterminate);
    }
    let outer = root.field("result").ok_or(Indeterminate)?;
    if outer.field("exceptionDetails").is_some() { return Err(Indeterminate); }
    let value = outer.field("result").and_then(|obj| obj.field("value")).ok_or(Indeterminate)?;
    // Only our explicit pre-action null means it is safe to use a different route.
    if value == &Json::Atom("null") { return Err(Unavailable); }
    let [heart, pos, end] = value.array().ok_or(Indeterminate)? else { return Err(Indeterminate) };
    let liked = match heart {
        Json::Atom("true") => Some(true),
        Json::Atom("false") => Some(false),
        Json::Atom("null") => None,
        _ => return Err(Indeterminate),
    };
    let timeline = match (pos.millis(), end.millis()) {
        (Some(p), Some(d)) if d > 0 && p <= d => Some((p, d)),
        _ => None,
    };
    Ok(Snapshot { timeline, liked })
}

// Borrow bounded CDP and release metadata. Match only literal, unique fields;
// never unescape an address or a protocol key into an authorized one.
#[derive(Debug, PartialEq)]
pub(crate) enum Json<'a> {
    Object(Vec<(&'a str, Json<'a>)>),
    Array(Vec<Json<'a>>),
    String(&'a str),
    Atom(&'a str),
}

impl<'a> Json<'a> {
    pub(crate) fn parse(mut s: &'a str) -> Option<Self> {
        let value = Self::next(&mut s, 0)?;
        s.trim().is_empty().then_some(value)
    }

    fn next(s: &mut &'a str, depth: usize) -> Option<Self> {
        if depth > 16 { return None; }
        *s = s.trim_start();
        match s.as_bytes().first()? {
            b'{' | b'[' => {
                let object = s.starts_with('{');
                let end = if object { '}' } else { ']' };
                *s = s[1..].trim_start();
                let mut fields = Vec::new();
                let mut values = Vec::new();
                if !s.starts_with(end) {
                    loop {
                        if object {
                            let name = quoted(s)?;
                            *s = s.trim_start().strip_prefix(':')?;
                            fields.push((name, Self::next(s, depth + 1)?));
                        } else {
                            values.push(Self::next(s, depth + 1)?);
                        }
                        *s = s.trim_start();
                        if s.starts_with(end) { break; }
                        *s = s.strip_prefix(',')?.trim_start();
                    }
                }
                *s = &s[1..];
                Some(if object { Self::Object(fields) } else { Self::Array(values) })
            }
            b'"' => quoted(s).map(Self::String),
            _ => {
                let len = s.find(|c: char| c.is_ascii_whitespace() || ",]}".contains(c)).unwrap_or(s.len());
                let (word, rest) = s.split_at(len);
                *s = rest;
                if !matches!(word, "true" | "false" | "null") && !json_number(word) {
                    return None;
                }
                Some(Self::Atom(word))
            }
        }
    }

    pub(crate) fn array(&self) -> Option<&[Self]> {
        if let Self::Array(values) = self { Some(values) } else { None }
    }

    pub(crate) fn string(&self) -> Option<&'a str> {
        if let Self::String(value) = self { Some(*value) } else { None }
    }

    pub(crate) fn field(&self, name: &str) -> Option<&Self> {
        let Self::Object(fields) = self else { return None };
        let mut found = fields.iter().filter(|(key, _)| *key == name);
        let (_, result) = found.next()?;
        found.next().is_none().then_some(result)
    }

    fn millis(&self) -> Option<i64> {
        let Self::Atom(s) = self else { return None };
        let value = s.parse::<f64>().ok()?;
        (0.0..=86_400.0).contains(&value).then(|| (value * 1000.0).round() as i64)
    }
}

fn json_number(s: &str) -> bool {
    let abs = s.strip_prefix('-').unwrap_or(s);
    let Some(first) = abs.as_bytes().first() else { return false };
    first.is_ascii_digit()
        && !(*first == b'0' && abs.as_bytes().get(1).is_some_and(u8::is_ascii_digit))
        && !abs.ends_with('.') && !abs.contains(".e") && !abs.contains(".E")
        && abs.parse::<f64>().is_ok_and(f64::is_finite)
}

fn quoted<'a>(s: &mut &'a str) -> Option<&'a str> {
    let text = s.strip_prefix('"')?;
    let mut bytes = text.bytes().enumerate();
    while let Some((i, b)) = bytes.next() {
        match b {
            b'"' => {
                *s = &text[i + 1..];
                return Some(&text[..i]);
            }
            b'\\' => match bytes.next()?.1 {
                b'u' => for _ in 0..4 { if !bytes.next()?.1.is_ascii_hexdigit() { return None; } },
                b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => {}
                _ => return None,
            },
            0..=31 => return None,
            _ => {}
        }
    }
    None
}

#[link(name = "iphlpapi")]
extern "system" {
    fn GetExtendedTcpTable(buf: *mut c_void, size: *mut u32, sort: i32, af: u32, table: u32, reserved: u32) -> u32;
}

fn owner(port: u16) -> Option<u32> {
    // TCP_TABLE_OWNER_PID_LISTENER; reject wildcard, foreign and IPv6 bindings.
    let pid = listener(port, &tcp_table(2)?, &tcp_table(23)?)?;
    crate::netease_log::is_cloudmusic(pid).then_some(pid)
}

fn tcp_table(family: u32) -> Option<Vec<u32>> {
    let mut size = 0;
    let rc = unsafe { GetExtendedTcpTable(null_mut(), &mut size, 0, family, 3, 0) };
    if rc != 122 || !(4..=4_194_304).contains(&size) { return None; }
    let mut buffer = vec![0u32; (size as usize).div_ceil(4)];
    let rc = unsafe { GetExtendedTcpTable(buffer.as_mut_ptr().cast(), &mut size, 0, family, 3, 0) };
    (rc == 0).then_some(buffer)
}

fn listener(port: u16, v4: &[u32], v6: &[u32]) -> Option<u32> {
    if port < 1024 { return None; }
    let mut pid = None;
    // MIB_TCPROW_OWNER_PID: 6 DWORDs; MIB_TCP6ROW_OWNER_PID: 14.
    for (table, width, port_word) in [(v4, 6, 2), (v6, 14, 5)] {
        let (n, rows) = table.split_first()?;
        let used = (*n as usize).checked_mul(width)?;
        for entry in rows.get(..used)?.chunks_exact(width) {
            if u16::from_be(entry[port_word] as u16) != port { continue; }
            if width != 6 || entry[1].to_ne_bytes() != [127, 0, 0, 1] || entry[5] == 0
                || pid.is_some_and(|old| old != entry[5])
            {
                return None;
            }
            pid = Some(entry[5]);
        }
    }
    pid
}

type Raw = *mut c_void;
type Callback = unsafe extern "system" fn(Raw, usize, u32, Raw, u32);

#[link(name = "winhttp")]
extern "system" {
    fn WinHttpOpen(agent: *const u16, access: u32, proxy: *const u16, bypass: *const u16, flags: u32) -> Raw;
    fn WinHttpConnect(session: Raw, host: *const u16, port: u16, reserved: u32) -> Raw;
    fn WinHttpOpenRequest(conn: Raw, method: *const u16, path: *const u16, version: *const u16,
        referer: *const u16, types: *const *const u16, flags: u32) -> Raw;
    fn WinHttpSetTimeouts(h: Raw, resolve: i32, connect: i32, send: i32, receive: i32) -> i32;
    fn WinHttpSetStatusCallback(h: Raw, callback: Callback, flags: u32, reserved: usize) -> isize;
    fn WinHttpSetOption(h: Raw, option: u32, value: Raw, len: u32) -> i32;
    fn WinHttpSendRequest(req: Raw, headers: *const u16, len: u32, data: Raw, n: u32, total: u32, context: usize) -> i32;
    fn WinHttpReceiveResponse(req: Raw, reserved: Raw) -> i32;
    fn WinHttpQueryHeaders(req: Raw, info: u32, header: *const u16, data: Raw, len: *mut u32, index: *mut u32) -> i32;
    fn WinHttpReadData(req: Raw, data: Raw, len: u32, read: *mut u32) -> i32;
    fn WinHttpWebSocketCompleteUpgrade(req: Raw, context: usize) -> Raw;
    fn WinHttpWebSocketSend(ws: Raw, kind: u32, data: Raw, len: u32) -> u32;
    fn WinHttpWebSocketReceive(ws: Raw, data: Raw, len: u32, read: *mut u32, kind: *mut u32) -> u32;
    fn WinHttpCloseHandle(h: Raw) -> i32;
}

const CREATED: u32 = 0x400;
const CLOSING: u32 = 0x800;
const HEADERS: u32 = 0x20000;
const READ: u32 = 0x80000;
const WRITTEN: u32 = 0x100000;
const FAILED: u32 = 0x200000;
const SENT: u32 = 0x400000;
const CHUNK: usize = 8192;

struct Http(Raw);

impl Drop for Http {
    fn drop(&mut self) { unsafe { WinHttpCloseHandle(self.0); } }
}

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }

impl Http {
    fn new(h: Raw) -> Option<Self> { (!h.is_null()).then(|| Self(h)) }

    fn session() -> Option<Self> {
        unsafe {
            // NO_PROXY, ASYNC. The absolute receive deadline also covers websocket I/O.
            let h = Self::new(WinHttpOpen(wide("Cattleya").as_ptr(), 1, null(), null(), 0x10000000))?;
            let events = CREATED | CLOSING | HEADERS | READ | WRITTEN | FAILED | SENT;
            if WinHttpSetTimeouts(h.0, 180, 200, 300, 650) == 0
                || WinHttpSetStatusCallback(h.0, completed, events, 0) == -1
            {
                return None;
            }
            Some(h)
        }
    }

    fn get(&self, path: &str, upgrade: bool, until: Instant) -> Option<Exchange> {
        unsafe {
            let h = Self::new(WinHttpOpenRequest(self.0, null(), wide(path).as_ptr(), null(), null(), null(), 0))?;
            // DISABLE_FEATURE: cookies | redirects | authentication. Upgrade: no value.
            let mut disable = 7u32;
            if WinHttpSetOption(h.0, 63, (&mut disable as *mut u32).cast(), 4) == 0
                || (upgrade && WinHttpSetOption(h.0, 114, null_mut(), 0) == 0)
            {
                return None;
            }
            let (buffer, rx) = Io::new(false);
            let io = Box::into_raw(buffer);
            let mut context = io as usize;
            if WinHttpSetOption(h.0, 45, (&mut context as *mut usize).cast(), std::mem::size_of::<usize>() as u32) == 0 {
                drop(Box::from_raw(io));
                return None;
            }
            let ex = Exchange { h, rx, io };
            if WinHttpSendRequest(ex.h.0, null(), 0, null_mut(), 0, 0, context) == 0 { return None; }
            ex.wait(SENT, until)?;
            if WinHttpReceiveResponse(ex.h.0, null_mut()) == 0 { return None; }
            ex.wait(HEADERS, until)?;
            let mut code = 0u32;
            let mut size = 4;
            if WinHttpQueryHeaders(ex.h.0, 19 | 0x20000000, null(), (&mut code as *mut u32).cast(),
                &mut size, null_mut()) == 0 || code != if upgrade { 101 } else { 200 }
            {
                return None;
            }
            Some(ex)
        }
    }
}

// Each HTTP request / upgraded socket owns a distinct completion context. Even
// on timeout, Windows may still use the buffer until its final HANDLE_CLOSING.
struct Io {
    tx: mpsc::Sender<(u32, u32, u32)>,
    websocket: bool,
    data: UnsafeCell<[u8; CHUNK]>,
}

impl Io {
    fn new(websocket: bool) -> (Box<Self>, mpsc::Receiver<(u32, u32, u32)>) {
        let (tx, rx) = mpsc::channel();
        (Box::new(Self { tx, websocket, data: UnsafeCell::new([0; CHUNK]) }), rx)
    }
}

unsafe extern "system" fn completed(_: Raw, context: usize, status: u32, info: Raw, len: u32) {
    if context == 0 || status == CREATED { return; }
    let ptr = context as *mut Io;
    if status == CLOSING {
        drop(Box::from_raw(ptr));
        return;
    }
    let io = &*ptr;
    let (size, kind) = if io.websocket && matches!(status, READ | WRITTEN) {
        if info.is_null() || len < 8 {
            let _ = io.tx.send((FAILED, 0, 0));
            return;
        }
        // WINHTTP_WEB_SOCKET_STATUS: dwBytesTransferred, eBufferType.
        let [size, kind] = info.cast::<[u32; 2]>().read_unaligned();
        (size, kind)
    } else {
        (len, 0)
    };
    let _ = io.tx.send((status, size, kind));
}

struct Exchange {
    h: Http,
    rx: mpsc::Receiver<(u32, u32, u32)>,
    io: *mut Io,
}

impl Exchange {
    fn wait(&self, expected: u32, until: Instant) -> Option<(u32, u32)> {
        let (status, n, kind) = self.rx.recv_timeout(until.checked_duration_since(Instant::now())?).ok()?;
        (status == expected).then_some((n, kind))
    }

    fn upgrade(&self) -> Option<Self> {
        let (buffer, rx) = Io::new(true);
        let io = Box::into_raw(buffer);
        let Some(h) = Http::new(unsafe { WinHttpWebSocketCompleteUpgrade(self.h.0, io as usize) }) else {
            unsafe { drop(Box::from_raw(io)); }
            return None;
        };
        Some(Self { h, rx, io })
    }

    fn send(&self, message: &[u8], until: Instant) -> Option<()> {
        unsafe {
            let buf = (*self.io).data.get().cast::<u8>();
            if message.len() > CHUNK { return None; }
            std::ptr::copy_nonoverlapping(message.as_ptr(), buf, message.len());
            if WinHttpWebSocketSend(self.h.0, 2, buf.cast(), message.len() as u32) != 0 { return None; }
            let (n, _) = self.wait(WRITTEN, until)?;
            (n as usize == message.len()).then_some(())
        }
    }

    fn receive(&self, until: Instant) -> Option<String> {
        let mut body = Vec::new();
        let socket = unsafe { (*self.io).websocket };
        let buf = unsafe { (*self.io).data.get().cast::<u8>() };
        loop {
            let started = unsafe {
                if socket {
                    WinHttpWebSocketReceive(self.h.0, buf.cast(), CHUNK as u32, null_mut(), null_mut()) == 0
                } else {
                    WinHttpReadData(self.h.0, buf.cast(), CHUNK as u32, null_mut()) != 0
                }
            };
            if !started { return None; }
            let (n, kind) = self.wait(READ, until)?;
            let n = n as usize;
            if n > CHUNK || body.len() + n > 128 * 1024 || (socket && !matches!(kind, 2 | 3)) {
                return None;
            }
            body.extend_from_slice(unsafe { std::slice::from_raw_parts(buf, n) });
            if (socket && kind == 2) || (!socket && n == 0) { break; }
        }
        String::from_utf8(body).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(port: u16, ip: [u8; 4], pid: u32) -> [u32; 7] {
        [1, 2, u32::from_ne_bytes(ip), u32::from(port.to_be()), 0, 0, pid]
    }

    #[test]
    fn off_reserved_and_invalid_seek_never_open_a_socket() {
        assert!(snapshot(0, 0).is_none());
        assert_eq!(toggle_like(1023, 0), Err(Error::Unavailable));
        for value in [f64::NAN, f64::INFINITY, -0.1, 86401.0] {
            assert_eq!(seek(9223, value, 0), Err(Error::Unavailable));
        }
        for port in [1024, 9223, 65535] {
            assert_eq!(listener(port, &row(port, [127,0,0,1], 42), &[0]), Some(42));
        }
    }

    #[test]
    fn rejects_exposed_ambiguous_and_unowned_listeners() {
        let v4 = row(9223, [127,0,0,1], 42);
        for ip in [[0,0,0,0], [127,0,0,2], [10,0,0,2]] {
            assert_eq!(listener(9223, &row(9223, ip, 42), &[0]), None);
        }
        assert_eq!(listener(9223, &row(9223, [127,0,0,1], 0), &[0]), None);
        let mut ambiguous = v4.to_vec();
        ambiguous[0] = 2;
        ambiguous.extend_from_slice(&row(9223, [127,0,0,1], 43)[1..]);
        assert_eq!(listener(9223, &ambiguous, &[0]), None);
        let mut v6 = [0u32; 15];
        v6[0] = 1;
        v6[6] = v4[3];
        assert_eq!(listener(9223, &v4, &v6), None);
        assert_eq!(listener(9223, &v4[..6], &[0]), None);
        assert_eq!(listener(9222, &v4, &[0]), None);
    }

    #[test]
    fn only_the_local_player_page_can_be_selected() {
        let list = r#"[{"type":"page","url":"https://invalid.example"},
          {"type":"page","url":"orpheus://orpheus/pub/app.html#/discover",
           "webSocketDebuggerUrl":"ws://127.0.0.1:9223/devtools/page/abcd-321"}]"#;
        assert_eq!(page(list, 9223), Some("/devtools/page/abcd-321"));
        for (from, to) in [("127.0.0.1", "localhost"), ("9223/", "9223@evil/"),
            ("app.html", "app.html.else"), ("abcd-321", "../wrong"), ("page/", "browser/")] {
            assert!(page(&list.replace(from, to), 9223).is_none());
        }
        for action in [Action::Read, Action::Toggle, Action::Seek(17.07)] {
            let packet = request(action);
            assert!(packet.len() < CHUNK && Json::parse(&packet).is_some());
        }
    }

    #[test]
    fn reads_typed_values_and_never_retries_an_ambiguous_toggle() {
        let response = r#"{"id":1,"result":{"result":{"type":"object","value":[true,1.234,300]}}}"#;
        let state = reply(response).ok();
        assert_eq!(state.and_then(|s| s.get_liked()), Some(true));
        assert_eq!(state.and_then(|s| s.timeline), Some((1234, 300000)));
        let replace = |s: &str| reply(&response.replace("[true,1.234,300]", s));
        assert_eq!(replace("[false,null,null]").ok().and_then(|s| s.get_liked()), Some(false));
        assert_eq!(replace("null"), Err(Error::Unavailable));
        assert_eq!(replace("[null,3,2]"), Ok(Snapshot { timeline: None, liked: None }));
        for invalid in ["[]", "[1,2,3]", "[false,NaN,4]", "[true,-,4]", "[false,0,4,]"] {
            assert_eq!(replace(invalid), Err(Error::Indeterminate));
        }
        for invalid in ["", "null", r#"{"id":1,"error":{"message":"timeout"}}"#,
            r#"{"id":1,"result":{"exceptionDetails":{},"result":{"value":null}}}"#] {
            assert_eq!(reply(invalid), Err(Error::Indeterminate));
        }
        assert_eq!(reply(&response.replace(r#""id":1"#, r#""id":2"#)), Err(Error::Indeterminate));
    }
}
