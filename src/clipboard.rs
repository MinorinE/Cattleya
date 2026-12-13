//! Opt-in, in-memory Unicode clipboard history on the window thread.

use std::cell::RefCell;
use std::rc::Rc;
use std::mem::{forget, size_of, size_of_val};

use windows::core::Result;
use windows::Win32::Foundation::{GlobalFree, BOOL, HGLOBAL, HWND};

use crate::config::{MAX_CLIPBOARD_LIMIT, MIN_CLIPBOARD_LIMIT};

// DataExchange and Memory are not enabled in the project's windows feature set.
const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;
const GMEM_ZEROINIT: u32 = 0x0040;
const MAX_TEXT_UNITS: usize = 64 * 1024;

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
    fn GlobalSize(data: HGLOBAL) -> usize;
    fn GlobalLock(data: HGLOBAL) -> *mut u16;
    fn GlobalUnlock(data: HGLOBAL) -> BOOL;
    fn GlobalAlloc(flags: u32, bytes: usize) -> HGLOBAL;
}

#[derive(Clone)]
pub(crate) struct Clip {
    pub(crate) id: u64,
    pub(crate) text: String,
    pub(crate) pinned: bool,
}

#[derive(Default)]
pub(crate) struct Clipboard {
    listener: Option<HWND>,
    last_seen: u32,
    limit: usize, // Zero disables all I/O, even if removing the listener failed.
    entries: Rc<Vec<Clip>>,
}

impl Clipboard {
    pub(crate) fn configure(&mut self, hwnd: HWND, enabled: bool, limit: u32) -> Result<()> {
        if !enabled || self.listener.is_some_and(|old| old != hwnd) {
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

    pub(crate) fn on_update(state: &RefCell<Self>) -> bool {
        let (hwnd, seen) = {
            let history = state.borrow();
            let Some(hwnd) = history.active() else { return false };
            (hwnd, history.last_seen)
        };
        // Delayed rendering can re-enter the window procedure. Keep no RefCell
        // borrow during clipboard I/O and discard a superseded read.
        let Some((sequence, text)) = read_text(hwnd, seen) else { return false };
        let mut history = state.borrow_mut();
        if history.active() != Some(hwnd) || history.last_seen != seen { return false; }
        history.last_seen = sequence;
        history.record(text)
    }

    pub(crate) fn copy(state: &RefCell<Self>, index: usize) -> bool {
        let (hwnd, units) = {
            let history = state.borrow();
            let Some(hwnd) = history.active() else { return false };
            let Some(entry) = history.items().get(index) else { return false };
            let units: Vec<u16> = entry.text.encode_utf16().chain([0]).collect();
            (hwnd, units)
        };
        write_text(hwnd, &units).is_some()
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
        // Pins form a stable prefix and do not consume the recent-history quota.
        let keep = self.pinned_count() + self.limit;
        Rc::make_mut(&mut self.entries).truncate(keep);
    }

    fn record(&mut self, text: String) -> bool {
        if text.trim().is_empty() { return false; }
        let first = self.pinned_count();
        if let Some(index) = self.entries.iter().position(|entry| entry.text == text) {
            if index <= first { return false; }
            Rc::make_mut(&mut self.entries)[first..=index].rotate_right(1);
        } else {
            Rc::make_mut(&mut self.entries).insert(first, Clip { id: crate::next_row_id(), text, pinned: false });
            self.trim();
        }
        true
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

struct Locked {
    handle: HGLOBAL,
    ptr: *mut u16,
}

impl Locked {
    fn acquire(handle: HGLOBAL) -> Option<Self> {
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

struct Allocation(HGLOBAL);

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

fn read_text(hwnd: HWND, seen: u32) -> Option<(u32, String)> {
    let _open = Open::acquire(hwnd)?;
    let owner = unsafe { GetClipboardOwner() };
    if !new_external(hwnd, owner, seen, unsafe { GetClipboardSequenceNumber() }) {
        return None;
    }
    let data = unsafe { GetClipboardData(CF_UNICODETEXT) };
    if data.is_invalid() { return None; }
    let units = unsafe { GlobalSize(data) } / size_of::<u16>();
    let locked = Locked::acquire(data)?;
    // GlobalSize may include padding after the NUL. Read only complete units
    // up to the terminator, while the allocation is locked.
    let words = (0..units).map(|i| unsafe { *locked.ptr.add(i) });
    let text = decode_text(words)?;
    // GetClipboardData may have rendered a delayed format and changed the sequence.
    Some((unsafe { GetClipboardSequenceNumber() }, text))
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

fn write_text(hwnd: HWND, units: &[u16]) -> Option<()> {
    // Allocate and fill first: an allocation/lock failure must not empty the clipboard.
    let data = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, size_of_val(units)) };
    if data.is_invalid() { return None; }
    let owned = Allocation(data);
    {
        let locked = Locked::acquire(data)?;
        unsafe { std::ptr::copy_nonoverlapping(units.as_ptr(), locked.ptr, units.len()); }
    }
    let _open = Open::acquire(hwnd)?;
    if !unsafe { EmptyClipboard() }.as_bool() { return None; }
    if unsafe { SetClipboardData(CF_UNICODETEXT, data) }.is_invalid() { return None; }
    forget(owned); // Only a successful SetClipboardData transfers the HGLOBAL.
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history(limit: usize, words: &[&str]) -> Clipboard {
        let mut history = Clipboard::default();
        history.limit = limit;
        for word in words { history.record((*word).to_owned()); }
        history
    }

    fn texts(history: &Clipboard) -> Vec<&str> {
        history.items().iter().map(|entry| entry.text.as_str()).collect()
    }

    #[test]
    fn card_pin_delete_clear_update_real_indices_without_touching_system_clipboard() {
        use crate::interaction::{apply_list_action, with_module_view, MODULE};
        use crate::render::{ActiveModule, ModuleHit::*};
        MODULE.set(ActiveModule::Clipboard);
        crate::CLIPBOARD.set(history(3, &["keep", "delete", "clear"]));
        with_module_view(|before| {
            assert!(apply_list_action(ClipPin(2)));
            assert_eq!(before.clips[2].text, "keep");
            with_module_view(|after| {
                assert_ne!(before.revision, after.revision);
                assert_eq!(after.clips[0].text, "keep");
                assert!(after.clips[0].pinned);
            });
        });
        assert!(apply_list_action(ClipDelete(2)));
        assert!(apply_list_action(ClipClearUnpinned));
        assert!(!apply_list_action(ClipClearUnpinned));
        assert!(!apply_list_action(ClipCopy(0))); // No listener in this fixture.
        with_module_view(|view| {
            assert_eq!(view.clips.len(), 1);
            assert_eq!(view.clips[0].text, "keep");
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
        assert!(h.record("one".into()));
        assert_eq!(texts(&h), ["three", "two", "one", "four"]);
        assert!(!h.record("two".into()));
        assert!(!h.record("one".into()));
        assert_eq!(texts(&h), ["three", "two", "one", "four"]);
    }

    #[test]
    fn pins_survive_eviction_and_unpin_returns_to_recents() {
        let mut h = history(1, &["A"]);
        assert!(h.toggle_pin(0));
        h.record("B".into());
        assert!(h.toggle_pin(1));
        h.record("C".into());
        h.record("D".into());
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
        for i in 0..20 { h.record(i.to_string()); }
        h.set_limit(0);
        assert_eq!(h.items().len(), 11);
        assert_eq!(h.items()[0].text, "keep");
        assert_eq!(h.items()[1].text, "19");
        assert_eq!(h.items()[10].text, "10");
        h.set_limit(u32::MAX);
        for i in 20..130 { h.record(i.to_string()); }
        assert_eq!(h.items().len(), 101);
        assert_eq!(h.items()[100].text, "30");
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
        assert!(!h.record(String::new()));
        assert!(!h.record(" \t\r\n\u{3000}".into()));
        assert!(h.record(" 多行\r\n入力 \t".into()));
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
    fn disabling_clears_everything_and_ignores_queued_events() {
        // This synthetic history has no registered HWND and never accesses Win32.
        let mut h = history(2, &["pinned", "normal"]);
        h.toggle_pin(1);
        h.last_seen = 9;
        assert!(h.configure(HWND::default(), false, 30).is_ok());
        assert!(h.items().is_empty());
        assert_eq!(h.entries.capacity(), 0);
        assert_eq!(h.last_seen, 0);
        let state = RefCell::new(h);
        assert!(!Clipboard::on_update(&state));
        assert!(!Clipboard::copy(&state, 0));
    }
}
