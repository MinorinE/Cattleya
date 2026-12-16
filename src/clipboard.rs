//! Opt-in, in-memory clipboard history on the window thread.
mod image;

use image::{ClipImage, Dib};

use std::cell::RefCell;
use std::rc::Rc;
use std::mem::{forget, size_of};

use windows::core::Result;
use windows::Win32::Foundation::{GlobalFree, BOOL, HGLOBAL, HWND};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use crate::config::{MAX_CLIPBOARD_LIMIT, MIN_CLIPBOARD_LIMIT};

// DataExchange and Memory are not enabled in the project's windows feature set.
const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const MAX_IMAGE_ENTRIES: usize = 5;
const GMEM_MOVEABLE: u32 = 0x0002;
const GMEM_ZEROINIT: u32 = 0x0040;
const MAX_TEXT_UNITS: usize = 64 * 1024;
pub(crate) const RETRY_TIMER: usize = 3; // main HWND: 1 and 2 belong to frame.rs
const RETRY_MS: [u32; 3] = [40, 80, 160];

#[link(name = "user32")]
extern "system" {
    fn AddClipboardFormatListener(hwnd: HWND) -> BOOL;
    fn RemoveClipboardFormatListener(hwnd: HWND) -> BOOL;
    fn OpenClipboard(hwnd: HWND) -> BOOL;
    fn CloseClipboard() -> BOOL;
    fn GetClipboardOwner() -> HWND;
    fn GetClipboardSequenceNumber() -> u32;
    fn GetClipboardData(format: u32) -> HGLOBAL;
    fn EmptyClipboard() -> BOOL;
    fn SetClipboardData(format: u32, data: HGLOBAL) -> HGLOBAL;
}

#[link(name = "kernel32")]
extern "system" {
    pub(crate) fn GlobalSize(data: HGLOBAL) -> usize;
    fn GlobalLock(data: HGLOBAL) -> *mut u16;
    fn GlobalUnlock(data: HGLOBAL) -> BOOL;
    fn GlobalAlloc(flags: u32, bytes: usize) -> HGLOBAL;
}

#[derive(Clone)]
pub(crate) enum Payload {
    Text(String),
    Image(Rc<ClipImage>),
}

#[derive(Clone)]
pub(crate) struct Clip {
    pub(crate) id: u64,
    pub(crate) payload: Payload,
    pub(crate) pinned: bool,
}

#[derive(Default)]
pub(crate) struct Clipboard {
    listener: Option<HWND>,
    last_seen: u32,
    retry: Option<(u32, usize)>, // sequence, attempt
    limit: usize, // Zero disables all I/O, even if removing the listener failed.
    entries: Rc<Vec<Clip>>,
}

impl Clipboard {
    pub(crate) fn configure(&mut self, hwnd: HWND, enabled: bool, limit: u32) -> Result<()> {
        if !enabled || self.listener.is_some_and(|old| old != hwnd) {
            self.cancel_retry();
            crate::clear_rows(&mut self.entries);
            self.limit = 0;
            self.last_seen = 0;
            if let Some(old) = self.listener {
                unsafe { RemoveClipboardFormatListener(old) }.ok()?;
                self.listener = None;
            }
        }
        if !enabled { return Ok(()); }
        if self.limit == 0 {
            // Ignore queued notifications for content from before opt-in.
            self.last_seen = unsafe { GetClipboardSequenceNumber() };
            if self.listener.is_none() {
                unsafe { AddClipboardFormatListener(hwnd) }.ok()?;
                self.listener = Some(hwnd);
            }
        }
        self.set_limit(limit);
        Ok(())
    }

    fn set_limit(&mut self, limit: u32) {
        self.limit = limit.clamp(MIN_CLIPBOARD_LIMIT, MAX_CLIPBOARD_LIMIT) as usize;
        self.trim();
    }

    pub(crate) fn active(&self) -> Option<HWND> {
        self.listener.filter(|_| self.limit != 0)
    }

    fn cancel_retry(&mut self) {
        if let (Some(hwnd), Some(_)) = (self.listener, self.retry.take()) {
            unsafe { let _ = KillTimer(hwnd, RETRY_TIMER); }
        }
    }

    fn attempt(&self, sequence: u32, timer: bool) -> Option<usize> {
        if sequence != 0 && sequence == self.last_seen { return None; }
        match self.retry {
            Some((pending, n)) if pending == sequence => Some(n),
            _ if timer => None, // stale WM_TIMER cannot capture a newer copy
            _ => Some(0),
        }
    }

    pub(crate) fn on_update(state: &RefCell<Self>, timer: bool) -> bool {
        let (hwnd, seen) = {
            let history = state.borrow();
            let Some(hwnd) = history.active() else { return false };
            (hwnd, history.last_seen)
        };
        let current = unsafe { GetClipboardSequenceNumber() };
        let attempt = {
            let mut history = state.borrow_mut();
            let next = history.attempt(current, timer);
            history.cancel_retry();
            let Some(attempt) = next else { return false };
            attempt
        };
        // Retry a busy clipboard only, not an unreadable or unsupported format.
        let Some(open) = Open::acquire(hwnd) else {
            if let Some(&ms) = RETRY_MS.get(attempt) {
                let mut history = state.borrow_mut();
                if current != 0 && history.active() == Some(hwnd) && history.last_seen == seen
                    && unsafe { SetTimer(hwnd, RETRY_TIMER, ms, None) } != 0 {
                    history.retry = Some((current, attempt + 1));
                }
            }
            return false;
        };
        // Delayed rendering can re-enter the window procedure. Keep no RefCell
        // borrow during clipboard I/O and discard a superseded read.
        if timer && unsafe { GetClipboardSequenceNumber() } != current { return false; }
        let Some((sequence, payload)) = read_clipboard(open, hwnd, seen) else { return false };
        if unsafe { GetClipboardSequenceNumber() } != sequence { return false; }
        let mut history = state.borrow_mut();
        if history.active() != Some(hwnd) || history.last_seen != seen { return false; }
        history.last_seen = sequence;
        history.record(payload)
    }

    pub(crate) fn copy(state: &RefCell<Self>, index: usize) -> bool {
        let (hwnd, seen, payload) = {
            let history = state.borrow();
            let Some(hwnd) = history.active() else { return false };
            let Some(entry) = history.items().get(index) else { return false };
            (hwnd, history.last_seen, entry.payload.clone())
        };
        let (format, bytes) = match payload {
            Payload::Text(text) => (CF_UNICODETEXT, text.encode_utf16().chain([0])
                .flat_map(u16::to_le_bytes).collect()),
            Payload::Image(image) => {
                let Ok(dib) = image.to_dib() else { return false };
                (CF_DIB, dib)
            }
        };
        let Some(sequence) = write_clipboard(hwnd, format, &bytes) else { return false };
        if unsafe { GetClipboardSequenceNumber() } != sequence { return false; }
        let history = state.borrow();
        history.active() == Some(hwnd) && history.last_seen == seen
    }

    // Most writes are uniquely owned. Copy only if Win32 re-enters while
    // the previous snapshot is still being drawn.
    pub(crate) fn snapshot(&self) -> Rc<Vec<Clip>> {
        Rc::clone(&self.entries)
    }

    pub(crate) fn items(&self) -> &[Clip] {
        &self.entries
    }

    fn pinned_count(&self) -> usize {
        self.entries.partition_point(|entry| entry.pinned)
    }

    fn trim(&mut self) {
        // Pins come first. Enforce the image cap before the general quota so
        // replacing the oldest image cannot also evict an unrelated text row.
        let keep = self.pinned_count() + self.limit;
        let entries = Rc::make_mut(&mut self.entries);
        let mut images = 0;
        entries.retain(|entry| {
            if matches!(entry.payload, Payload::Text(_)) { return true; }
            images += 1;
            images <= MAX_IMAGE_ENTRIES
        });
        entries.truncate(keep);
    }

    fn record(&mut self, payload: Payload) -> bool {
        use Payload::*;
        if matches!(&payload, Text(text) if text.trim().is_empty()) { return false; }
        let first = self.pinned_count();
        if let Some(index) = self.entries.iter().position(|entry| match (&entry.payload, &payload) {
            (Text(a), Text(b)) => a == b,
            (Image(a), Image(b)) => (a.width, a.height, a.hash) == (b.width, b.height, b.hash),
            _ => false,
        }) {
            let front = if index < first && matches!(payload, Image(_)) { 0 } else { first };
            if index <= front { return false; }
            Rc::make_mut(&mut self.entries)[front..=index].rotate_right(1);
            return true;
        }
        let id = crate::next_row_id();
        Rc::make_mut(&mut self.entries).insert(first, Clip { id, payload, pinned: false });
        self.trim();
        // Five pinned images leave no slot for the incoming image.
        self.entries.get(first).is_some_and(|entry| entry.id == id)
    }

    pub(crate) fn toggle_pin(&mut self, index: usize) -> bool {
        if index >= self.entries.len() { return false; }
        let mut entry = Rc::make_mut(&mut self.entries).remove(index);
        entry.pinned = !entry.pinned;
        let boundary = self.pinned_count();
        Rc::make_mut(&mut self.entries).insert(boundary, entry);
        self.trim();
        true
    }

    pub(crate) fn remove(&mut self, index: usize) -> bool {
        if index >= self.entries.len() { return false; }
        Rc::make_mut(&mut self.entries).remove(index);
        true
    }

    pub(crate) fn clear_unpinned(&mut self) -> bool {
        let keep = self.pinned_count();
        if keep == self.entries.len() { return false; }
        Rc::make_mut(&mut self.entries).truncate(keep);
        true
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        self.cancel_retry();
        if let Some(hwnd) = self.listener {
            unsafe { let _ = RemoveClipboardFormatListener(hwnd); }
        }
    }
}

struct Open;

impl Open {
    fn acquire(hwnd: HWND) -> Option<Self> {
        unsafe { OpenClipboard(hwnd) }.as_bool().then(|| Self)
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        unsafe { let _ = CloseClipboard(); }
    }
}

pub(crate) struct Locked {
    handle: HGLOBAL,
    pub(crate) ptr: *mut u16,
}

impl Locked {
    pub(crate) fn acquire(handle: HGLOBAL) -> Option<Self> {
        let ptr = unsafe { GlobalLock(handle) };
        if ptr.is_null() { return None; }
        Some(Self { handle, ptr })
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        unsafe { let _ = GlobalUnlock(self.handle); }
    }
}

pub(crate) struct Allocation(pub(crate) HGLOBAL);

impl Allocation {
    pub(crate) fn copy(bytes: &[u8]) -> Option<Self> {
        let data = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len()) };
        if data.is_invalid() { return None; }
        let owned = Self(data);
        let locked = Locked::acquire(data)?;
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), locked.ptr.cast(), bytes.len()); }
        Some(owned)
    }
}

impl Drop for Allocation {
    fn drop(&mut self) {
        let _ = unsafe { GlobalFree(self.0) };
    }
}

// EmptyClipboard assigns the main HWND as owner. Unlike skipping the next
// notification, this also handles coalesced posts and consecutive writes.
fn new_external(hwnd: HWND, owner: HWND, seen: u32, sequence: u32) -> bool {
    owner != hwnd && (sequence == 0 || sequence != seen)
}

fn read_clipboard(open: Open, hwnd: HWND, seen: u32) -> Option<(u32, Payload)> {
    let owner = unsafe { GetClipboardOwner() };
    if !new_external(hwnd, owner, seen, unsafe { GetClipboardSequenceNumber() }) {
        return None;
    }
    let data = unsafe { GetClipboardData(CF_UNICODETEXT) };
    if !data.is_invalid() {
        let units = unsafe { GlobalSize(data) } / size_of::<u16>();
        let locked = Locked::acquire(data)?;
        // GlobalSize can include padding after the terminator.
        let words = (0..units).map(|i| unsafe { *locked.ptr.add(i) });
        let text = decode_text(words)?;
        if !text.is_empty() {
            return Some((unsafe { GetClipboardSequenceNumber() }, Payload::Text(text)));
        }
    }
    let data = unsafe { GetClipboardData(CF_DIB) };
    if data.is_invalid() { return None; }
    let size = unsafe { GlobalSize(data) };
    if size > isize::MAX as usize { return None; }
    let dib = {
        let locked = Locked::acquire(data)?;
        Dib::parse(unsafe { std::slice::from_raw_parts(locked.ptr.cast(), size) })?
    };
    // Delayed rendering can change the sequence inside GetClipboardData.
    let sequence = unsafe { GetClipboardSequenceNumber() };
    drop(open);
    Some((sequence, Payload::Image(Rc::new(dib.encode().ok()?))))
}

fn decode_text(words: impl IntoIterator<Item = u16>) -> Option<String> {
    let mut text = String::new();
    for ch in char::decode_utf16(words.into_iter().take(MAX_TEXT_UNITS + 1)) {
        let ch = ch.ok()?;
        if ch == '\0' { return Some(text); }
        text.push(ch);
    }
    None // Missing terminator or oversized text: never save a partial copy.
}

pub(crate) fn write_clipboard(hwnd: HWND, format: u32, bytes: &[u8]) -> Option<u32> {
    // Allocate and fill first: an allocation/lock failure must not empty the clipboard.
    let owned = Allocation::copy(bytes)?;
    let _open = Open::acquire(hwnd)?;
    if !unsafe { EmptyClipboard() }.as_bool() { return None; }
    if unsafe { SetClipboardData(format, owned.0) }.is_invalid() { return None; }
    forget(owned); // Only a successful SetClipboardData transfers the HGLOBAL.
    Some(unsafe { GetClipboardSequenceNumber() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Payload::{Image, Text};

    fn history(limit: usize, words: &[&str]) -> Clipboard {
        let mut history = Clipboard::default();
        history.limit = limit;
        for word in words { history.record(Text((*word).to_owned())); }
        history
    }

    fn texts(history: &Clipboard) -> Vec<&str> {
        history.items().iter().filter_map(|entry| match &entry.payload {
            Text(text) => Some(text.as_str()), Image(_) => None,
        }).collect()
    }

    fn picture(hash: u64) -> Rc<ClipImage> {
        Rc::new(ClipImage {
            width: 1, height: 1, hash, png: Box::new([hash as u8]),
            thumbnail: crate::render::Image { w: 1, h: 1, pixels: vec![0xff000000] },
        })
    }

    fn hashes(h: &Clipboard) -> Vec<u64> {
        h.items().iter().filter_map(|entry| match &entry.payload {
            Image(image) => Some(image.hash), Text(_) => None,
        }).collect()
    }

    #[test]
    fn sixth_image_evicts_oldest_unpinned_image_before_general_limit() {
        let mut h = history(6, &["oldest text"]);
        for hash in 1..=6 { assert!(h.record(Image(picture(hash)))); }
        assert_eq!(hashes(&h), [6, 5, 4, 3, 2]);
        assert_eq!(texts(&h), ["oldest text"]);
        assert!(h.toggle_pin(4));
        assert!(h.record(Image(picture(7))));
        assert_eq!(hashes(&h), [2, 7, 6, 5, 4]);
        assert_eq!(texts(&h), ["oldest text"]);
        h.limit = 2;
        h.trim();
        assert_eq!(hashes(&h), [2, 7, 6]);
    }

    #[test]
    fn five_pinned_images_refuse_new_images_but_accept_text() {
        let mut h = history(2, &["keep"]);
        for i in 0..5 {
            assert!(h.record(Image(picture(i as u64))));
            assert!(h.toggle_pin(i));
        }
        assert!(!h.record(Image(picture(99))));
        assert!(h.record(Text("new".into())));
        assert_eq!(hashes(&h), [0, 1, 2, 3, 4]);
        assert_eq!(texts(&h), ["new", "keep"]);
    }

    #[test]
    fn image_hash_promotes_existing_payload_and_preserves_pin_and_id() {
        let mut h = history(3, &[]);
        let original = picture(1);
        assert!(h.record(Image(original.clone())));
        let id = h.items()[0].id;
        assert!(h.record(Image(picture(2))));
        assert!(h.record(Image(picture(1))));
        assert_eq!(hashes(&h), [1, 2]);
        assert!(h.toggle_pin(1));
        assert!(h.toggle_pin(1));
        assert!(h.record(Image(picture(1))));
        assert!(!h.record(Image(picture(1))));
        assert_eq!(hashes(&h), [1, 2]);
        assert_eq!(h.pinned_count(), 2);
        assert_eq!(h.items()[0].id, id);
        assert!(matches!(&h.items()[0].payload, Image(p) if Rc::ptr_eq(p, &original)));
    }

    #[test]
    fn disabling_drops_pinned_and_recent_image_buffers() -> Result<()> {
        let mut h = history(3, &[]);
        let (a, b) = (picture(1), picture(2));
        let weak = [Rc::downgrade(&a), Rc::downgrade(&b)];
        h.record(Image(a));
        h.toggle_pin(0);
        h.record(Image(b));
        h.configure(HWND::default(), false, 30)?;
        assert_eq!(h.entries.capacity(), 0);
        assert!(weak.iter().all(|p| p.upgrade().is_none()));
        Ok(())
    }

    #[test]
    fn card_pin_delete_clear_update_real_indices_without_touching_system_clipboard() {
        use crate::interaction::{apply_list_action, with_module_view, MODULE};
        use crate::render::{ActiveModule, ModuleHit::*};
        MODULE.set(ActiveModule::Clipboard);
        crate::CLIPBOARD.set(history(3, &["keep", "delete", "clear"]));
        with_module_view(|before| {
            assert!(apply_list_action(ClipPin(2)));
            assert!(matches!(&before.clips[2].payload, Text(t) if t == "keep"));
            with_module_view(|after| {
                assert_ne!(before.revision, after.revision);
                assert!(matches!(&after.clips[0].payload, Text(t) if t == "keep"));
                assert!(after.clips[0].pinned);
            });
        });
        assert!(apply_list_action(ClipDelete(2)));
        assert!(apply_list_action(ClipClearUnpinned));
        assert!(!apply_list_action(ClipClearUnpinned));
        assert!(!apply_list_action(ClipCopy(0))); // No listener in this fixture.
        with_module_view(|view| {
            assert_eq!(view.clips.len(), 1);
            assert!(matches!(&view.clips[0].payload, Text(t) if t == "keep"));
            assert!(view.copied.is_none());
        });
        crate::CLIPBOARD.take();
        MODULE.set(ActiveModule::Music);
    }

    #[test]
    fn duplicates_move_to_the_front_but_not_above_pins() {
        let mut h = history(4, &["one", "two", "three", "four"]);
        assert!(h.toggle_pin(1));
        assert!(h.toggle_pin(2));
        assert!(h.record(Text("one".into())));
        assert_eq!(texts(&h), ["three", "two", "one", "four"]);
        assert!(!h.record(Text("two".into())));
        assert!(!h.record(Text("one".into())));
        assert_eq!(texts(&h), ["three", "two", "one", "four"]);
    }

    #[test]
    fn pins_survive_eviction_and_unpin_returns_to_recents() {
        let mut h = history(1, &["A"]);
        assert!(h.toggle_pin(0));
        h.record(Text("B".into()));
        assert!(h.toggle_pin(1));
        h.record(Text("C".into()));
        h.record(Text("D".into()));
        assert_eq!(texts(&h), ["A", "B", "D"]);
        assert!(h.toggle_pin(0));
        assert_eq!(texts(&h), ["B", "A"]);
        assert!(h.items()[0].pinned);
        assert!(!h.items()[1].pinned);
    }

    #[test]
    fn lowering_limit_trims_oldest_recents_immediately() {
        let mut h = history(30, &["keep"]);
        h.toggle_pin(0);
        for i in 0..20 { h.record(Text(i.to_string())); }
        h.set_limit(0);
        assert_eq!(h.items().len(), 11);
        let rows = texts(&h);
        assert_eq!((rows[0], rows[1], rows[10]), ("keep", "19", "10"));
        h.set_limit(u32::MAX);
        for i in 20..130 { h.record(Text(i.to_string())); }
        assert_eq!(h.items().len(), 101);
        assert_eq!(texts(&h)[100], "30");
    }

    #[test]
    fn clear_preserves_pins_but_explicit_delete_can_remove_them() {
        let mut h = history(3, &["a", "b", "c"]);
        assert!(!h.toggle_pin(3));
        assert!(!h.remove(usize::MAX));
        assert!(h.toggle_pin(2));
        assert!(h.remove(1));
        assert_eq!(texts(&h), ["a", "b"]);
        assert!(h.clear_unpinned());
        assert!(!h.clear_unpinned());
        assert_eq!(texts(&h), ["a"]);
        assert!(h.remove(0));
        assert!(h.items().is_empty());
    }

    #[test]
    fn own_writes_never_swallow_the_next_external_copy() {
        let hwnd = HWND(1usize as _);
        let other = HWND(2usize as _);
        assert!(!new_external(hwnd, hwnd, 8, 9));
        assert!(!new_external(hwnd, hwnd, 8, 10));
        assert!(new_external(hwnd, other, 8, 11));
        assert!(!new_external(hwnd, other, 11, 11));
        assert!(new_external(hwnd, HWND::default(), 11, 12));
        assert!(new_external(hwnd, other, u32::MAX, 0));
    }

    #[test]
    fn whitespace_only_is_ignored_without_trimming_real_content() {
        let mut h = history(2, &[]);
        assert!(!h.record(Text(String::new())));
        assert!(!h.record(Text(" \t\r\n\u{3000}".into())));
        assert!(h.record(Text(" 多行\r\n入力 \t".into())));
        assert_eq!(texts(&h), [" 多行\r\n入力 \t"]);
    }

    #[test]
    fn decoding_requires_terminated_well_formed_utf16() {
        assert!(decode_text([]).is_none());
        assert!(decode_text([65, 66]).is_none());
        assert!(decode_text([0xd800, 0]).is_none());
        assert_eq!(decode_text("文本🦀\0tail".encode_utf16()).as_deref(), Some("文本🦀"));
    }

    #[test]
    fn oversized_text_is_rejected_not_truncated() {
        let mut words = vec![65; MAX_TEXT_UNITS];
        words.push(0);
        assert_eq!(decode_text(words.iter().copied()).map(|s| s.len()), Some(MAX_TEXT_UNITS));
        words.insert(0, 65);
        assert!(decode_text(words).is_none());
    }

    #[test]
    fn busy_retries_are_bounded_and_belong_to_one_sequence() {
        let mut h = history(2, &[]);
        h.last_seen = 41;
        assert_eq!(h.attempt(41, false), None);
        assert_eq!(h.attempt(42, false), Some(0));
        assert_eq!(h.attempt(42, true), None);
        for attempt in 1..=3 {
            h.retry = Some((42, attempt));
            assert_eq!(h.attempt(42, true), Some(attempt));
            assert_eq!(h.attempt(42, false), Some(attempt));
            assert_eq!(RETRY_MS.get(attempt).is_some(), attempt < 3);
        }
        assert_eq!(h.attempt(43, true), None);
        assert_eq!(h.attempt(43, false), Some(0));
        h.last_seen = 42;
        assert_eq!(h.attempt(42, true), None);
    }

    #[test]
    fn disabling_clears_everything_and_ignores_queued_events() {
        // This synthetic history has no registered HWND and never accesses Win32.
        let mut h = history(2, &["pinned", "normal"]);
        h.toggle_pin(1);
        h.last_seen = 9;
        h.retry = Some((10, 1));
        assert!(h.configure(HWND::default(), false, 30).is_ok());
        assert!(h.items().is_empty());
        assert_eq!(h.entries.capacity(), 0);
        assert_eq!(h.last_seen, 0);
        let state = RefCell::new(h);
        assert!(state.borrow().retry.is_none());
        assert!(!Clipboard::on_update(&state, true));
        assert!(!Clipboard::on_update(&state, false));
        assert!(!Clipboard::copy(&state, 0));
    }
}
