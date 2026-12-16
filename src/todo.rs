//! One UTF-8 record per line: 0 (open) or 1 (done), tab, escaped text.
use crate::config::{app_data_dir, write_atomic};
use std::{fs, io, os::windows::fs::OpenOptionsExt, path::{Path, PathBuf}, rc::Rc};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TodoItem {
    pub(crate) id: u64,
    pub(crate) text: String,
    pub(crate) done: bool,
}

pub(crate) struct TodoList {
    path: PathBuf,
    items: Rc<Vec<TodoItem>>,
    saved: Option<String>,
}

fn read_saved(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn lock(path: &Path) -> io::Result<fs::File> {
    if let Some(dir) = path.parent() { fs::create_dir_all(dir)?; }
    // Keep this separate file in place: replacing the data file must not release
    // the lock. Windows releases the exclusive handle even if the process exits.
    fs::OpenOptions::new().write(true).create(true).truncate(false)
        .share_mode(0).open(path.with_extension("lock"))
}

impl TodoList {
    pub(crate) fn load() -> io::Result<Self> {
        Self::open(app_data_dir()?.join("todos.txt"))
    }

    pub(crate) fn open(path: PathBuf) -> io::Result<Self> {
        let saved = read_saved(&path)?;
        let items = parse(saved.as_deref().unwrap_or_default())?;
        Ok(Self { path, items: Rc::new(items), saved })
    }

    // Disabling the view is not a persistent edit.
    pub(crate) fn clear_and_shrink(&mut self) {
        crate::clear_rows(&mut self.items);
    }

    pub(crate) fn snapshot(&self) -> Rc<Vec<TodoItem>> {
        Rc::clone(&self.items)
    }

    pub(crate) fn items(&self) -> &[TodoItem] {
        &self.items
    }

    pub(crate) fn add(&mut self, text: &str) -> io::Result<bool> {
        if text.trim().is_empty() || text.contains('\0') {
            return Ok(false);
        }
        let mut next = self.items().to_vec();
        next.insert(0, TodoItem { id: crate::next_row_id(), text: text.to_owned(), done: false });
        self.commit(next)
    }

    pub(crate) fn toggle(&mut self, index: usize) -> io::Result<bool> {
        let mut next = self.items().to_vec();
        let Some(item) = next.get_mut(index) else { return Ok(false) };
        item.done = !item.done;
        next.sort_by_key(|item| item.done);
        self.commit(next)
    }

    pub(crate) fn remove(&mut self, index: usize) -> io::Result<bool> {
        if index >= self.items.len() {
            return Ok(false);
        }
        let mut next = self.items().to_vec();
        next.remove(index);
        self.commit(next)
    }

    pub(crate) fn clear_completed(&mut self) -> io::Result<bool> {
        let open = self.items.partition_point(|item| !item.done);
        if open == self.items.len() {
            return Ok(false);
        }
        self.commit(self.items[..open].to_vec())
    }

    // The UI must not show an edit as successful if the file could not be replaced.
    fn commit(&mut self, next: Vec<TodoItem>) -> io::Result<bool> {
        let _lock = lock(&self.path)?;
        let current = read_saved(&self.path)?;
        if self.saved != current {
            // Indexes from the old view cannot be applied to new rows. Publish
            // the latest view, reject this edit, and let the user retry it.
            self.items = Rc::new(parse(current.as_deref().unwrap_or_default())?);
            self.saved = current;
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "todos changed; retry the edit"));
        }
        let text = serialize(&next);
        write_atomic(&self.path, &text, true)?;
        self.items = Rc::new(next);
        self.saved = Some(text);
        Ok(true)
    }
}

fn serialize(items: &[TodoItem]) -> String {
    let mut out = String::new();
    for item in items {
        out.push_str(if item.done { "1\t" } else { "0\t" });
        for ch in item.text.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '\t' => out.push_str("\\t"),
                '\r' => out.push_str("\\r"),
                '\n' => out.push_str("\\n"),
                _ => out.push(ch),
            }
        }
        out.push('\n');
    }
    out
}

fn parse(text: &str) -> io::Result<Vec<TodoItem>> {
    let mut items = Vec::new();
    for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        if line.is_empty() { continue; }
        // Refuse a partial load rather than silently losing bad records on the next edit.
        let item = parse_line(line).ok_or_else(|| io::Error::new(
            io::ErrorKind::InvalidData, format!("invalid todos.txt line {}", index + 1),
        ))?;
        items.push(item);
    }
    items.sort_by_key(|item| item.done);
    Ok(items)
}

fn parse_line(line: &str) -> Option<TodoItem> {
    let (flag, raw) = line.split_once('\t')?;
    let done = match flag {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    let mut text = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        text.push(match ch {
            '\\' => match chars.next()? {
                '\\' => '\\',
                't' => '\t',
                'r' => '\r',
                'n' => '\n',
                _ => return None,
            },
            '\0' | '\t' | '\r' => return None,
            _ => ch,
        });
    }
    if text.trim().is_empty() { return None; }
    Some(TodoItem { id: crate::next_row_id(), text, done })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_round_trips_without_creating_extra_records() -> io::Result<()> {
        let items = [
            TodoItem { id: 1, text: "\t中文 日本語 🌸\\n\\t\\r\r\n1\tmore\\".into(), done: false },
            TodoItem { id: 2, text: " end ".into(), done: true },
        ];
        let text = serialize(&items);
        assert_eq!(text, "0\t\\t中文 日本語 🌸\\\\n\\\\t\\\\r\\r\\n1\\tmore\\\\\n1\t end \n");
        assert_eq!(serialize(&parse(&text)?), serialize(&items));
        Ok(())
    }

    #[test]
    fn loading_groups_open_items_stably_and_accepts_bom_crlf() -> io::Result<()> {
        let items = parse("\u{feff}1\ta\r\n0\tb\r\n\r\n1\tc\r\n0\td")?;
        assert_eq!(serialize(&items), "0\tb\n0\td\n1\ta\n1\tc\n");
        assert!(parse("")?.is_empty());
        Ok(())
    }

    #[test]
    fn malformed_records_never_load_as_a_truncated_list() {
        for bad in ["x", "2\ttask", "0\t ", "0\t\\n", "0\ta\\", "0\t\\z", "1\ta\tb", "1\ta\0"] {
            let result = parse(&format!("0\tok\n{bad}\n1\tok\n"));
            assert_eq!(result.err().map(|e| e.kind()), Some(io::ErrorKind::InvalidData));
        }
    }

    #[test]
    fn list_commands_persist_and_keep_an_inflight_frame_consistent() -> io::Result<()> {
        use crate::interaction::{apply_list_action, submit_todo, with_module_view, MODULE};
        use crate::render::{ActiveModule, ModuleHit::*};
        let path = std::env::temp_dir().join(format!("cattleya-card-{}-{}.txt",
            std::process::id(), std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).map_err(io::Error::other)?.as_nanos()));
        MODULE.set(ActiveModule::Todo);
        crate::TODOS.set(Some(TodoList::open(path.clone())?));
        assert!(!submit_todo("   "));
        assert!(submit_todo("one"));
        assert!(submit_todo("two"));
        with_module_view(|view| {
            assert_eq!(view.todos[0].text, "two");
            assert!(apply_list_action(TodoToggle(0)));
            assert!(!view.todos[0].done);
            with_module_view(|updated| {
                assert_ne!(updated.revision, view.revision);
                assert_eq!(updated.todos[1].text, "two");
                assert!(updated.todos[1].done);
            });
        });
        assert!(apply_list_action(TodoDelete(0)));
        assert!(!apply_list_action(TodoDelete(1)));
        assert!(apply_list_action(TodoClearCompleted));
        assert!(TodoList::open(path.clone())?.items().is_empty());
        crate::TODOS.take();
        MODULE.set(ActiveModule::Music);
        fs::remove_file(path.with_extension("lock"))?;
        fs::remove_file(path)
    }

    #[test]
    fn two_stores_never_overwrite_an_edit_from_a_stale_view() -> io::Result<()> {
        let path = std::env::temp_dir().join(format!("cattleya-shared-{}-{}.txt",
            std::process::id(), std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).map_err(io::Error::other)?.as_nanos()));
        let mut a = TodoList::open(path.clone())?;
        let mut b = TodoList::open(path.clone())?;
        let guard = lock(&path)?;
        assert!(b.add("blocked").is_err());
        assert!(!path.exists());
        drop(guard);
        assert!(a.add("first")?);
        assert_eq!(b.add("second").err().map(|e| e.kind()), Some(io::ErrorKind::WouldBlock));
        assert_eq!(b.items()[0].text, "first");
        assert!(b.add("second")?);
        assert_eq!(a.toggle(0).err().map(|e| e.kind()), Some(io::ErrorKind::WouldBlock));
        assert_eq!(fs::read_to_string(&path)?, "0\tsecond\n0\tfirst\n");
        assert!(a.toggle(1)?);
        assert_eq!(fs::read_to_string(&path)?, "0\tsecond\n1\tfirst\n");
        fs::remove_file(path.with_extension("lock"))?;
        fs::remove_file(path)
    }

    #[test]
    fn edits_persist_and_failed_replacement_leaves_memory_intact() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("cattleya-todo-{}-{}",
            std::process::id(), std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).map_err(io::Error::other)?.as_nanos()));
        fs::create_dir(&dir)?;
        let path = dir.join("todos.txt");
        let mut list = TodoList::open(path.clone())?;
        assert!(list.items().is_empty());
        assert!(!list.add("  \t\r\n")?);
        assert!(!list.add("bad\0text")?);
        assert!(!list.toggle(0)?);
        assert!(!list.remove(usize::MAX)?);
        assert!(!list.clear_completed()?);
        assert!(!path.exists());

        assert!(list.add("first")?);
        assert!(list.add("second")?);
        assert!(list.toggle(0)?);
        assert_eq!(fs::read_to_string(&path)?, "0\tfirst\n1\tsecond\n");
        assert_eq!(serialize(TodoList::open(path.clone())?.items()), serialize(list.items()));
        let snapshot = list.snapshot();
        list.clear_and_shrink();
        assert_eq!(list.items.capacity(), 0);
        assert_eq!(snapshot.len(), 2);
        list = TodoList::open(path.clone())?;
        assert_eq!(serialize(list.items()), serialize(&snapshot));
        assert!(list.toggle(1)?);
        assert!(!list.items()[1].done);
        assert!(list.add("first")?);
        assert!(list.remove(1)?);
        assert!(list.toggle(0)?);
        assert!(list.clear_completed()?);
        assert_eq!(fs::read_to_string(&path)?, "0\tsecond\n");

        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        assert!(list.remove(0).is_err());
        assert_eq!(serialize(list.items()), "0\tsecond\n");
        assert_eq!(fs::read_dir(&dir)?.count(), 2);
        fs::remove_file(path.with_extension("lock"))?;
        fs::remove_dir(&path)?;
        fs::remove_dir(dir)
    }
}
