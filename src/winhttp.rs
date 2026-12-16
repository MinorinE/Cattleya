use std::ffi::c_void;
use std::ptr::{null, null_mut};

pub(crate) type Raw = *mut c_void;
pub(crate) type Callback = unsafe extern "system" fn(Raw, usize, u32, Raw, u32);

pub(crate) const DEFAULT_PROXY: u32 = 0;
pub(crate) const NO_PROXY: u32 = 1;
pub(crate) const AUTOMATIC_PROXY: u32 = 4;

#[link(name = "winhttp")]
extern "system" {
    pub(crate) fn WinHttpOpen(agent: *const u16, access: u32, proxy: *const u16, bypass: *const u16, flags: u32) -> Raw;
    pub(crate) fn WinHttpSetTimeouts(h: Raw, resolve: i32, connect: i32, send: i32, receive: i32) -> i32;
    pub(crate) fn WinHttpConnect(session: Raw, host: *const u16, port: u16, reserved: u32) -> Raw;
    pub(crate) fn WinHttpOpenRequest(
        conn: Raw, method: *const u16, path: *const u16, version: *const u16,
        referer: *const u16, types: *const *const u16, flags: u32,
    ) -> Raw;
    pub(crate) fn WinHttpSetOption(h: Raw, option: u32, value: Raw, len: u32) -> i32;
    pub(crate) fn WinHttpAddRequestHeaders(req: Raw, headers: *const u16, len: u32, modifiers: u32) -> i32;
    pub(crate) fn WinHttpSendRequest(
        req: Raw, headers: *const u16, len: u32, data: Raw, n: u32, total: u32, context: usize,
    ) -> i32;
    pub(crate) fn WinHttpReceiveResponse(req: Raw, reserved: Raw) -> i32;
    pub(crate) fn WinHttpQueryHeaders(
        req: Raw, info: u32, header: *const u16, data: Raw, len: *mut u32, index: *mut u32,
    ) -> i32;
    pub(crate) fn WinHttpReadData(req: Raw, data: Raw, len: u32, read: *mut u32) -> i32;
    pub(crate) fn WinHttpSetStatusCallback(h: Raw, callback: Callback, flags: u32, reserved: usize) -> isize;
    pub(crate) fn WinHttpWebSocketCompleteUpgrade(req: Raw, context: usize) -> Raw;
    pub(crate) fn WinHttpWebSocketSend(ws: Raw, kind: u32, data: Raw, len: u32) -> u32;
    pub(crate) fn WinHttpWebSocketReceive(ws: Raw, data: Raw, len: u32, read: *mut u32, kind: *mut u32) -> u32;
    pub(crate) fn WinHttpCloseHandle(h: Raw) -> i32;
}

pub(crate) struct Handle(pub(crate) Raw);

impl Drop for Handle {
    fn drop(&mut self) { unsafe { WinHttpCloseHandle(self.0); } }
}

impl Handle {
    pub(crate) fn new(raw: Raw) -> Option<Self> { (!raw.is_null()).then(|| Self(raw)) }

    pub(crate) unsafe fn open_auto(agent: &str) -> Option<Self> {
        let wide = wide(agent);
        Self::new(WinHttpOpen(wide.as_ptr(), AUTOMATIC_PROXY, null(), null(), 0))
            .or_else(|| Self::new(WinHttpOpen(wide.as_ptr(), DEFAULT_PROXY, null(), null(), 0)))
    }

    pub(crate) unsafe fn status_code(&self) -> Option<u32> {
        let (mut code, mut size) = (0u32, 4u32);
        (WinHttpQueryHeaders(
            self.0, 19 | 0x20000000, null(), (&mut code as *mut u32).cast(), &mut size, null_mut(),
        ) != 0).then_some(code)
    }
}

pub(crate) fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }
