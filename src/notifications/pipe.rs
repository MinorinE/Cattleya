//! One local message per connection: UTF-8 title, NUL, optional UTF-8 body.
//! Success means accepted by the bounded UI inbox, not that a badge was shown.
use std::ffi::OsString;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use windows::{
    core::{HRESULT, HSTRING, PWSTR, Result},
    Win32::{
        Foundation::{LocalFree, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_CONNECTED,
            E_ABORT, HANDLE, HLOCAL, HWND, LPARAM, WAIT_OBJECT_0, WPARAM},
        Security::{
            Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SDDL_REVISION_1},
            GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
            TOKEN_QUERY, TOKEN_USER,
        },
        Storage::FileSystem::{CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE,
            FILE_FLAG_OVERLAPPED, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_NONE,
            FILE_WRITE_DATA, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT},
        System::{
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
            Pipes::{ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe,
                GetNamedPipeClientSessionId, GetNamedPipeServerProcessId, GetNamedPipeServerSessionId,
                PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE},
            RemoteDesktop::ProcessIdToSessionId,
            Threading::{CreateEventW, GetCurrentProcess, OpenProcessToken, ResetEvent,
                SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE},
        },
        UI::WindowsAndMessaging::PostMessageW,
    },
};

use super::{image_path, open_process, LIMIT, WM_NOTIFICATIONS_READY};

const MAX_BYTES: usize = 4096;
const TIMEOUT_MS: u32 = 1200;

pub(super) struct Push {
    pub title: String,
    pub body: Option<String>,
}

fn decode(bytes: &[u8], show_body: bool) -> Option<Push> {
    if bytes.len() > MAX_BYTES { return None; }
    let (title, body) = std::str::from_utf8(bytes).ok()?.split_once('\0')?;
    if title.trim().is_empty() || title.len() > 256 || title.chars().any(char::is_control)
        || body.contains('\0') { return None; }
    Some(Push {
        title: title.trim().to_owned(),
        body: (show_body && !body.trim().is_empty()).then(|| body.trim().to_owned()),
    })
}

fn parse_args(mut args: impl Iterator<Item = OsString>) -> Option<Vec<u8>> {
    let title = args.next()?.into_string().ok()?;
    let body = args.next().unwrap_or_default().into_string().ok()?;
    if args.next().is_some() || title.contains('\0') { return None; }
    let message = format!("{title}\0{body}").into_bytes();
    decode(&message, false)?;
    Some(message)
}

// Run before logging, config migration, tray registration or creation of any UI.
pub(crate) fn cli() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "--notify" { return None; }
    let Some(bytes) = parse_args(args) else { return Some(ExitCode::from(2)); };
    let sent = Address::current().is_some_and(|addr| addr.send(&bytes));
    Some(if sent { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn raw(h: &OwnedHandle) -> HANDLE { HANDLE(h.as_raw_handle()) }

fn user_sid(process: HANDLE) -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let token = OwnedHandle::from_raw_handle(token.0);
        // Aligned space for TOKEN_USER plus the largest Windows SID (68 bytes).
        let mut data = [0usize; 32];
        let mut needed = 0;
        GetTokenInformation(raw(&token), TokenUser, Some(data.as_mut_ptr().cast()),
            std::mem::size_of_val(&data) as u32, &mut needed).ok()?;
        let sid = (*data.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(sid, &mut text).ok()?;
        let value = text.to_string().ok();
        let _ = LocalFree(HLOCAL(text.0.cast()));
        value
    }
}

struct Address {
    sid: String,
    session: u32,
    name: HSTRING,
}

impl Address {
    fn current() -> Option<Self> {
        let mut session = 0;
        unsafe { ProcessIdToSessionId(std::process::id(), &mut session).ok()?; }
        let sid = user_sid(unsafe { GetCurrentProcess() })?;
        let name = HSTRING::from(format!(r"\\.\pipe\Cattleya.Notify.v1.{sid}.{session}"));
        Some(Self { sid, session, name })
    }

    fn listen(&self) -> Option<OwnedHandle> {
        // Explicit protected DACL: no inherited/world/anonymous access. The pipe
        // rejects remote opens, and the session ID is checked on both ends.
        let sddl = HSTRING::from(format!("D:P(A;;GRGW;;;{})", self.sid));
        unsafe {
            let mut sd = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(&sddl, SDDL_REVISION_1, &mut sd, None).ok()?;
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0, bInheritHandle: false.into(),
            };
            let h = CreateNamedPipeW(&self.name,
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_REJECT_REMOTE_CLIENTS,
                1, 1, MAX_BYTES as u32, TIMEOUT_MS, Some(&sa));
            let _ = LocalFree(HLOCAL(sd.0));
            if h.is_invalid() { return None; }
            Some(OwnedHandle::from_raw_handle(h.0))
        }
    }

    fn connect(&self) -> Option<OwnedHandle> {
        unsafe {
            // Do not let a squatter impersonate the CLI. Check the server before
            // sending any data: same account, session and executable as this CLI.
            let h = CreateFileW(&self.name, (FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES).0,
                FILE_SHARE_NONE, None, OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS, None).ok()?;
            let client = OwnedHandle::from_raw_handle(h.0);
            let (mut pid, mut session) = (0, 0);
            GetNamedPipeServerSessionId(h, &mut session).ok()?;
            GetNamedPipeServerProcessId(h, &mut pid).ok()?;
            let server = open_process(pid)?;
            if session != self.session || user_sid(raw(&server))? != self.sid
                || image_path(raw(&server))? != image_path(GetCurrentProcess())? { return None; }
            Some(client)
        }
    }

    fn send(&self, bytes: &[u8]) -> bool {
        let Some(io) = self.connect().and_then(Exchange::new) else { return false };
        let mut ack = [0u8; 1];
        io.transfer(None, TIMEOUT_MS, |h, ov| unsafe { WriteFile(h, Some(bytes), None, Some(ov)) })
            .is_ok_and(|n| n as usize == bytes.len())
            && io.transfer(None, TIMEOUT_MS, |h, ov| unsafe { ReadFile(h, Some(&mut ack), None, Some(ov)) })
                .is_ok_and(|n| n == 1 && ack == [1])
    }
}

fn event() -> Option<OwnedHandle> {
    unsafe { Some(OwnedHandle::from_raw_handle(CreateEventW(None, true, false, None).ok()?.0)) }
}

struct Exchange {
    pipe: OwnedHandle,
    done: OwnedHandle,
}

impl Exchange {
    fn new(pipe: OwnedHandle) -> Option<Self> { Some(Self { pipe, done: event()? }) }

    // Only one operation can be outstanding. Cancellation is a request; always
    // wait for completion before dropping the stack OVERLAPPED and borrowed buffer.
    fn transfer(&self, stop: Option<&OwnedHandle>, timeout: u32,
        start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> Result<()>) -> Result<u32> {
        let h = raw(&self.pipe);
        let mut ov = OVERLAPPED { hEvent: raw(&self.done), ..Default::default() };
        let mut bytes = 0;
        unsafe {
            ResetEvent(ov.hEvent)?;
            if let Err(e) = start(h, &mut ov) {
                if e.code() != HRESULT::from_win32(ERROR_IO_PENDING.0) { return Err(e); }
                let handles = [stop.map_or(HANDLE::default(), raw), ov.hEvent];
                let index = usize::from(stop.is_none());
                let wait = WaitForMultipleObjects(&handles[index..], false, timeout);
                if wait.0 != WAIT_OBJECT_0.0 + (1 - index) as u32 {
                    let _ = CancelIoEx(h, Some(&ov));
                    let _ = GetOverlappedResult(h, &ov, &mut bytes, true);
                    return Err(E_ABORT.into());
                }
            }
            GetOverlappedResult(h, &ov, &mut bytes, true)?;
        }
        Ok(bytes)
    }

    fn serve(&self, session: u32, stop: &OwnedHandle, mut accept: impl FnMut(&[u8]) -> bool) {
        let mut buf = [0u8; MAX_BYTES];
        while unsafe { WaitForSingleObject(raw(stop), 0) } != WAIT_OBJECT_0 {
            let connect = self.transfer(Some(stop), INFINITE, |h, ov| unsafe { ConnectNamedPipe(h, Some(ov)) });
            if let Err(e) = connect {
                if e.code() == HRESULT::from_win32(ERROR_NO_DATA.0) {
                    unsafe { let _ = DisconnectNamedPipe(raw(&self.pipe)); }
                    continue;
                }
                if e.code() != HRESULT::from_win32(ERROR_PIPE_CONNECTED.0) { break; }
            }
            let h = raw(&self.pipe);
            let mut client = 0;
            if unsafe { GetNamedPipeClientSessionId(h, &mut client) }.is_ok() && session == client {
                let read = self.transfer(Some(stop), TIMEOUT_MS, |h, ov| unsafe { ReadFile(h, Some(&mut buf), None, Some(ov)) });
                if let Ok(n) = read {
                    let ack = [u8::from(accept(&buf[..n as usize]))];
                    if self.transfer(Some(stop), TIMEOUT_MS, |h, ov| unsafe {
                        WriteFile(h, Some(&ack), None, Some(ov))
                    }).is_ok() {
                        // Disconnect discards unread bytes. Wait for the CLI to
                        // close after reading the ACK; never block on a flush.
                        let _ = self.transfer(Some(stop), TIMEOUT_MS, |h, ov| unsafe {
                            ReadFile(h, Some(&mut buf[..1]), None, Some(ov))
                        });
                    }
                }
                buf.fill(0);
            }
            unsafe { let _ = DisconnectNamedPipe(h); }
        }
    }
}

pub(super) struct Server {
    stop: Arc<OwnedHandle>,
    worker: Option<JoinHandle<()>>,
    inbox: Arc<Mutex<Vec<Push>>>,
    generation: usize,
}

impl Server {
    pub(super) fn start(hwnd: HWND, generation: usize, show_body: bool) -> Option<Self> {
        let addr = Address::current()?;
        let io = Exchange::new(addr.listen()?)?;
        let stop = Arc::new(event()?);
        let inbox = Arc::new(Mutex::new(Vec::new()));
        let (cancel, queue, target) = (stop.clone(), inbox.clone(), hwnd.0 as isize);
        let worker = thread::Builder::new().name("notification-pipe".into()).stack_size(256 * 1024)
            .spawn(move || io.serve(addr.session, &cancel, |bytes| {
                let Some(msg) = decode(bytes, show_body) else { return false };
                let mut rows = queue.lock().unwrap_or_else(|e| e.into_inner());
                if rows.len() >= LIMIT { return false; }
                if rows.is_empty() && unsafe {
                    PostMessageW(HWND(target as _), WM_NOTIFICATIONS_READY, WPARAM(generation), LPARAM(0))
                }.is_err() { return false; }
                rows.push(msg);
                true
            })).ok()?;
        Some(Self { stop, worker: Some(worker), inbox, generation })
    }

    pub(super) fn clear_pending(&self) {
        self.inbox.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub(super) fn drain(&self, generation: usize) -> Vec<Push> {
        if generation != self.generation { return Vec::new(); }
        std::mem::take(&mut *self.inbox.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        unsafe { let _ = SetEvent(raw(&self.stop)); }
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_disallows_invalid_or_ambiguous_messages() {
        let parse = |args: &[&str]| parse_args(args.iter().map(OsString::from));
        for input in [&[][..], &["  "], &["title", "body", "extra"], &["a\nb"], &["a", "b\0c"]] {
            assert!(parse(input).is_none());
        }
        assert_eq!(parse(&["编译完成"]), Some("编译完成\0".as_bytes().to_vec()));
        assert_eq!(parse(&["A", "行一\n行二"]), Some("A\0行一\n行二".as_bytes().to_vec()));
        assert!(parse(&["单", &"x".repeat(MAX_BYTES)]).is_none());
    }

    #[test]
    fn protocol_has_byte_limits_and_drops_body_before_queueing() {
        for bytes in [&b""[..], b"title", b"\0body", b"a\0x\0y", b"a\0\xff"] {
            assert!(decode(bytes, true).is_none());
        }
        let mut valid = format!("{}\0{}", "x".repeat(256), "y".repeat(MAX_BYTES - 257)).into_bytes();
        assert!(decode(&valid, true).is_some_and(|m| m.body.is_some()));
        assert!(decode(&valid, false).is_some_and(|m| m.body.is_none()));
        valid.push(b'z');
        assert!(decode(&valid, true).is_none());
        assert!(decode(format!("{}\0", "a".repeat(257)).as_bytes(), true).is_none());
    }

    #[test]
    fn clearing_history_discards_pending_reminders_but_keeps_the_next_arrival() -> Result<()> {
        use crate::notifications::{Event, Notifications};
        let inbox = Arc::new(Mutex::new(vec![Push { title: "old".into(), body: None }]));
        let mut history = Notifications::default();
        history.pipe.replace(Server {
            stop: Arc::new(event().ok_or(E_ABORT)?), worker: None, inbox: inbox.clone(), generation: 7,
        });
        history.clear();
        assert!(!history.receive(Event::Pipe(7)));
        inbox.lock().map_err(|_| E_ABORT)?.push(Push { title: "new".into(), body: None });
        assert!(history.receive(Event::Pipe(7)));
        assert_eq!(history.snapshot().rows.len(), 1);
        assert_eq!(history.snapshot().rows[0].app, "本机 · new");
        Ok(())
    }

    #[test]
    fn own_session_pipe_round_trip_exclusive_start_and_stop_under_stalled_read() {
        let Some(mut addr) = Address::current() else { panic!("no current user SID") };
        addr.name = HSTRING::from(format!(r"\\.\pipe\Cattleya.Test.{}", std::process::id()));
        for stalled in [false, true] {
            let Some(io) = addr.listen().and_then(Exchange::new) else { panic!("listen") };
            assert!(addr.listen().is_none());
            let Some(stop) = event().map(Arc::new) else { panic!("stop event") };
            let cancel = stop.clone();
            let session = addr.session;
            let worker = thread::spawn(move || {
                io.serve(session, &cancel, |b| b == b"hello\0world");
            });
            let client = if stalled {
                let c = addr.connect();
                assert!(c.is_some());
                c
            } else {
                assert!(addr.send(b"hello\0world"));
                None
            };
            assert!(unsafe { SetEvent(raw(&stop)) }.is_ok());
            assert!(worker.join().is_ok());
            drop(client);
            assert!(addr.connect().is_none());
        }
    }
}
