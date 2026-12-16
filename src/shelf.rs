//! Session-only shelf. A file row owns its path, never the file or an open handle.
mod ole;
pub(crate) use ole::{drag, target, OUTGOING, REGISTERED};

use std::{cell::{Cell, RefCell}, os::windows::ffi::OsStrExt, path::PathBuf, rc::Rc};

const LIMIT: usize = 30;
const MAX_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub(crate) struct Row {
    pub(crate) id: u64,
    pub(crate) item: Item,
}

#[derive(Clone)]
pub(crate) enum Item {
    File(PathBuf),
    Text(String),
}

thread_local! {
    pub(crate) static ROWS: RefCell<Rc<Vec<Row>>> = RefCell::default();
    static ICONS_INVALID: Cell<bool> = const { Cell::new(false) };
}

impl Item {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::File(a), Self::File(b)) => a == b,
            (Self::Text(a), Self::Text(b)) => a == b,
            _ => false,
        }
    }

    fn text(words: impl Iterator<Item = u16>) -> Option<Self> {
        let mut text = String::new();
        for ch in char::decode_utf16(words) {
            let ch = ch.ok()?;
            if ch == '\0' { return (!text.trim().is_empty()).then_some(Self::Text(text)); }
            // Reject rather than mark an incomplete copy as successful.
            if text.len() + ch.len_utf8() > MAX_BYTES { return None; }
            text.push(ch);
        }
        None
    }

    // Keep Windows paths lossless, including non-Unicode filenames.
    pub(crate) fn unicode(&self) -> Vec<u8> {
        match self {
            Self::Text(text) => text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect(),
            Self::File(path) => path.as_os_str().encode_wide().chain([0]).flat_map(u16::to_le_bytes).collect(),
        }
    }
}

pub(crate) fn domain(text: &str) -> Option<&str> {
    let (scheme, url) = text.trim().split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || url.contains(char::is_whitespace) { return None; }
    let authority = url.split(['/', '?', '#']).next()?.rsplit('@').next()?;
    let (host, port) = if let Some(ip) = authority.strip_prefix('[') {
        let (ip, tail) = ip.split_once(']')?;
        ip.parse::<std::net::Ipv6Addr>().ok()?;
        (ip, if tail.is_empty() { None } else { Some(tail.strip_prefix(':')?) })
    } else {
        let (host, port) = authority.split_once(':').map_or((authority, None), |(h, p)| (h, Some(p)));
        if host.split('.').any(|label| label.is_empty() || label.starts_with('-') || label.ends_with('-')
            || !label.chars().all(|c| c.is_alphanumeric() || c == '-')) { return None; }
        (host, port)
    };
    if let Some(port) = port { port.parse::<u16>().ok()?; }
    Some(host)
}

fn merge(rows: &mut Vec<Row>, mut incoming: Vec<Row>) {
    // The batch is already unique and in newest-first order.
    rows.retain(|old| !incoming.iter().any(|r| r.item.same(&old.item)));
    incoming.append(rows);
    incoming.truncate(LIMIT);
    *rows = incoming;
}

fn push(rows: &mut Vec<Row>, item: Item) {
    if let Some(i) = rows.iter().position(|row| row.item.same(&item)) { rows.remove(i); }
    // A new drop is a new identity, even when it supersedes a drag in progress.
    rows.insert(0, Row { id: crate::next_row_id(), item });
    rows.truncate(LIMIT);
}

// Clear even if the Shelf is not the active page. If a COM callback re-enters
// paint, its next Shelf frame will apply the deferred invalidation.
fn invalidate_icons() {
    ICONS_INVALID.set(true);
    crate::runtime::try_update_renderer(crate::render::Renderer::invalidate_shelf_icons);
}

pub(crate) fn take_icon_invalidation() -> bool { ICONS_INVALID.replace(false) }

fn accept(incoming: Vec<Row>) {
    ROWS.with(|slot| merge(Rc::make_mut(&mut *slot.borrow_mut()), incoming));
    invalidate_icons();
}

pub(crate) fn clear() -> bool {
    if ROWS.take().is_empty() { return false; }
    invalidate_icons();
    true
}

pub(crate) fn remove(id: u64) -> bool {
    let row = ROWS.with(|slot| {
        let mut rows = slot.borrow_mut();
        let i = rows.iter().position(|r| r.id == id)?;
        Some(Rc::make_mut(&mut *rows).remove(i))
    });
    if row.as_ref().is_some_and(|r| matches!(r.item, Item::File(_))) { invalidate_icons(); }
    row.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_oversized_text_preserve_spaces_and_require_nul() {
        for (prefix, tail) in [(MAX_BYTES - 3, "🎶"), (MAX_BYTES - 4, "🎶z"),
            (MAX_BYTES - 2, "中文"), (MAX_BYTES, "!")] {
            let start = "x".repeat(prefix);
            assert!(Item::text(format!("{start}{tail}\0").encode_utf16()).is_none());
        }
        let exact = format!("{}🎶", "x".repeat(MAX_BYTES - 4));
        assert!(matches!(Item::text(exact.encode_utf16().chain([0])), Some(Item::Text(s)) if s == exact));
        assert!(Item::text(exact.encode_utf16()).is_none());
        assert!(matches!(Item::text("  a\n\0b".encode_utf16()), Some(Item::Text(s)) if s == "  a\n"));
        assert!(Item::text(" \n\0".encode_utf16()).is_none());
        assert!(Item::text("unterminated".encode_utf16()).is_none());
        assert!(Item::text([0xd800, 0].into_iter()).is_none());
    }

    #[test]
    fn links_show_only_the_host() {
        assert_eq!(domain(" HTTPS://user@例子.中国:8080/a?b#c "), Some("例子.中国"));
        assert_eq!(domain("http://example.org?query"), Some("example.org"));
        assert_eq!(domain("http://[::1]:90/"), Some("::1"));
        for s in ["ftp://example.com", "https:///a", "http://.test", "https://host:abc", "https://a b", "plain"] {
            assert_eq!(domain(s), None);
        }
    }

    #[test]
    fn a_nested_drop_supersedes_the_outgoing_id_without_reordering_the_batch() {
        let mut old = Vec::new();
        push(&mut old, Item::Text("same".into()));
        let dragging = old[0].id;
        let mut incoming = Vec::new();
        push(&mut incoming, Item::Text("first".into()));
        push(&mut incoming, Item::Text("same".into()));
        let replacement = incoming[0].id;
        merge(&mut old, incoming);
        ROWS.set(old.into());
        assert!(!remove(dragging));
        let snapshot = ROWS.take();
        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot[0].id, replacement);
        assert!(matches!(&snapshot[1].item, Item::Text(s) if s == "first"));
    }

    #[test]
    fn clearing_and_removing_file_rows_invalidates_shelf_icons() {
        let mut rows = Vec::new();
        push(&mut rows, Item::File(r"C:\file".into()));
        let id = rows[0].id;
        ROWS.set(rows.into());
        assert!(remove(id));
        assert!(take_icon_invalidation());

        let mut rows = Vec::new();
        push(&mut rows, Item::File(r"C:\file".into()));
        accept(rows);
        assert!(take_icon_invalidation());
        assert!(clear());
        assert!(take_icon_invalidation());
        assert!(!clear());
        assert!(!take_icon_invalidation());
    }

    #[test]
    fn newest_first_dedup_by_kind_and_evict_oldest() {
        let mut rows = Vec::new();
        let file = |path: &str| Item::File(path.into());
        push(&mut rows, file(r"C:\a"));
        let old = rows[0].id;
        push(&mut rows, Item::Text(r"C:\a".into()));
        push(&mut rows, file(r"D:\a"));
        push(&mut rows, file(r"C:\a"));
        assert_eq!(rows.len(), 3);
        assert!(!rows.iter().any(|r| r.id == old));
        assert!(matches!(&rows[0].item, Item::File(path) if path == std::path::Path::new(r"C:\a")));
        for i in 0..30 { push(&mut rows, Item::Text(i.to_string())); }
        push(&mut rows, Item::Text("0".into()));
        assert_eq!(rows.len(), 30);
        assert!(matches!(&rows[0].item, Item::Text(t) if t == "0"));
        push(&mut rows, Item::Text("30".into()));
        assert_eq!(rows.len(), 30);
        assert!(matches!(&rows[29].item, Item::Text(t) if t == "2"));
    }
}
