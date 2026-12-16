//! Transient native text input above the layered card. Only the UI thread owns these handles.
use std::cell::Cell;
use windows::{
    core::{w, Error, Result, HSTRING, PCWSTR},
    Win32::{
        Foundation::{COLORREF, E_FAIL, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::EM_SETMARGINS,
            Input::KeyboardAndMouse::{GetFocus, SetFocus, VK_ESCAPE, VK_RETURN},
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
};

pub(crate) const WM_TODO_SUBMIT: u32 = WM_APP + 7;
pub(crate) const WM_TODO_REDRAW: u32 = WM_APP + 13;
const WM_TODO_BLUR: u32 = WM_APP + 14;
const CLASS: PCWSTR = w!("CattleyaInlineTodo");

#[derive(Clone, Copy)]
struct Editor {
    host: HWND,
    edit: HWND,
    owner: HWND,
    bg: COLORREF,
    fg: COLORREF,
    bounds: (i32, i32, i32, i32),
    composing: bool,
    saving: bool,
    failed: bool,
    dpi: u32,
}

thread_local! {
    static INSTANCE: Cell<Option<HINSTANCE>> = const { Cell::new(None) };
    static CURRENT: Cell<Option<Editor>> = const { Cell::new(None) };
    static FONT: Cell<Option<EditFont>> = const { Cell::new(None) };
    static SUBMISSION: Cell<Option<String>> = const { Cell::new(None) };
}

struct EditFont(HFONT, HANDLE);

impl Drop for EditFont {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_invalid() { let _ = DeleteObject(self.0); }
            if !self.1.is_invalid() { let _ = RemoveFontMemResourceEx(self.1); }
        }
    }
}

unsafe fn edit_font(dpi: u32) -> Result<EditFont> {
    let family = crate::CONFIG.with(|c| c.borrow().effective_font_family().to_owned());
    // The main card's in-memory DirectWrite collection isn't visible to GDI.
    let bytes: &[u8] = match family.as_str() {
        "Inter" => include_bytes!("../assets/fonts/Inter-Regular.ttf"),
        "IBM Plex Sans" => include_bytes!("../assets/fonts/IBMPlexSans-Regular.ttf"),
        _ => &[],
    };
    let mut count = 0u32;
    let resource = if bytes.is_empty() {
        HANDLE::default()
    } else {
        AddFontMemResourceEx(bytes.as_ptr().cast(), bytes.len() as u32, None, &mut count)
    };
    let height = (13.0 * dpi as f32 / 96.0).round().max(1.0) as i32;
    let font = CreateFontW(-height, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0,
        DEFAULT_CHARSET.0 as u32, 0, 0, CLEARTYPE_QUALITY.0 as u32, 0,
        &HSTRING::from(family));
    let owned = EditFont(font, resource);
    if font.is_invalid() { return Err(Error::from_win32()); }
    Ok(owned)
}

fn bounds(r: RECT) -> (i32, i32, i32, i32) {
    let span = |a: i32, b: i32| a.abs_diff(b).clamp(1, i32::MAX as u32) as i32;
    (r.left.min(r.right), r.top.min(r.bottom), span(r.left, r.right), span(r.top, r.bottom))
}

fn color(rgb: u32) -> COLORREF {
    COLORREF((rgb & 0xff) << 16 | (rgb & 0xff00) | (rgb >> 16 & 0xff))
}

pub(crate) unsafe fn open(
    owner: HWND, screen_rect: RECT, bg_rgb: u32, fg_rgb: u32, dpi: u32,
) -> Result<()> {
    if is_open() { return Ok(()); }
    let instance = if let Some(instance) = INSTANCE.get() {
        instance
    } else {
        let instance = HINSTANCE::from(GetModuleHandleW(None)?);
        let class = WNDCLASSW {
            hInstance: instance, lpszClassName: CLASS, lpfnWndProc: Some(host_proc),
            hCursor: LoadCursorW(None, IDC_IBEAM)?, ..Default::default()
        };
        if RegisterClassW(&class) == 0 { return Err(Error::from_win32()); }
        INSTANCE.set(Some(instance));
        instance
    };

    let font = edit_font(dpi)?;
    let (x, y, width, height) = bounds(screen_rect);
    let host = CreateWindowExW(WS_EX_TOOLWINDOW, CLASS, None, WS_POPUP | WS_CLIPCHILDREN,
        x, y, width, height, owner, None, instance, None)?;
    let result = CreateWindowExW(WINDOW_EX_STYLE::default(), w!("EDIT"), None,
        WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        0, 0, width, height, host, None, instance, None).and_then(|edit| {
        if !SetWindowSubclass(edit, Some(edit_proc), 1, 0).as_bool() {
            return Err(Error::from_hresult(E_FAIL));
        }
        // ShowWindow can synchronously send WM_KILLFOCUS to the card.
        CURRENT.set(Some(Editor {
            host, edit, owner, bg: color(bg_rgb), fg: color(fg_rgb),
            bounds: (x, y, width, height), composing: false,
            saving: false, failed: false, dpi,
        }));
        let handle = font.0;
        FONT.set(Some(font));
        SendMessageW(edit, WM_SETFONT, WPARAM(handle.0 as usize), LPARAM(0));
        SendMessageW(edit, EM_SETMARGINS, WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize), LPARAM(0));
        let _ = ShowWindow(host, SW_SHOW);
        let _ = SetFocus(edit);
        if GetFocus() != edit { return Err(Error::from_hresult(E_FAIL)); }
        Ok(())
    });
    if result.is_err() { let _ = DestroyWindow(host); }
    result
}

pub(crate) unsafe fn suspend() {
    if let Some(state) = CURRENT.get() {
        if IsWindowVisible(state.host).as_bool() { let _ = ShowWindow(state.host, SW_HIDE); }
    }
}

pub(crate) unsafe fn reposition(screen_rect: RECT, dpi: u32) -> Result<()> {
    let Some(state) = CURRENT.get() else { return Ok(()) };
    let next = bounds(screen_rect);
    if state.dpi != dpi {
        let font = edit_font(dpi)?;
        SendMessageW(state.edit, WM_SETFONT, WPARAM(font.0.0 as usize), LPARAM(1));
        let Some(now) = CURRENT.get().filter(|s| s.edit == state.edit) else { return Ok(()); };
        FONT.set(Some(font));
        CURRENT.set(Some(Editor { dpi, ..now }));
    }
    if state.bounds == next && IsWindowVisible(state.host).as_bool() { return Ok(()); }
    let (x, y, width, height) = next;
    let flags = SWP_NOACTIVATE | SWP_NOZORDER;
    SetWindowPos(state.host, None, x, y, width, height, flags | SWP_SHOWWINDOW)?;
    SetWindowPos(state.edit, None, 0, 0, width, height, flags)?;
    if let Some(now) = CURRENT.get().filter(|now| now.host == state.host) {
        CURRENT.set(Some(Editor { bounds: next, ..now }));
    }
    Ok(())
}

pub(crate) fn is_open() -> bool { CURRENT.get().is_some() }
pub(crate) fn save_failed() -> bool { CURRENT.get().is_some_and(|s| s.failed) }

pub(crate) unsafe fn hide() {
    if let Some(state) = CURRENT.take() {
        let font = FONT.take();
        let _ = DestroyWindow(state.host);
        drop(font);
    }
}

pub(crate) unsafe fn shutdown() {
    hide();
    if let Some(instance) = INSTANCE.take() { let _ = UnregisterClassW(CLASS, instance); }
}

pub(crate) fn take_submission() -> Option<String> { SUBMISSION.take() }

fn submission(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty() && !trimmed.contains('\0')).then(|| trimmed.to_owned())
}

// A single acknowledgement path for Enter, a card click and focus loss.
// Do not destroy the popup from WM_KILLFOCUS itself: Win32 is still changing focus.
pub(crate) unsafe fn finish(cancel: bool) -> bool {
    let Some(state) = CURRENT.get() else { return true };
    if state.composing || state.saving { return false; }
    if !cancel {
        let mut buf = vec![0; GetWindowTextLengthW(state.edit).max(0) as usize + 1];
        let len = GetWindowTextW(state.edit, &mut buf).max(0) as usize;
        if let Some(text) = submission(&String::from_utf16_lossy(&buf[..len])) {
            CURRENT.set(Some(Editor { saving: true, ..state }));
            SUBMISSION.set(Some(text));
            let saved = SendMessageW(state.owner, WM_TODO_SUBMIT, WPARAM(0), LPARAM(0)).0 == 1;
            SUBMISSION.set(None);
            let Some(now) = CURRENT.get().filter(|s| s.edit == state.edit && s.saving) else {
                return false;
            };
            if !saved {
                CURRENT.set(Some(Editor { saving: false, failed: true, ..now }));
                return false;
            }
        }
    }
    hide();
    true
}

// A requested close or restart is not permission to discard an unsaved todo.
pub(crate) unsafe fn prepare_exit(owner: HWND) -> bool {
    if finish(false) { return true; }
    crate::warn("keep unsaved todo", crate::frame::redraw(owner));
    if let Some(state) = CURRENT.get().filter(|state| IsWindowVisible(state.host).as_bool()) {
        let _ = SetForegroundWindow(state.host);
        let _ = SetFocus(state.edit);
    }
    false
}

unsafe fn finish_from_editor(state: Editor, cancel: bool) {
    finish(cancel);
    if PostMessageW(state.owner, WM_TODO_REDRAW, WPARAM(0), LPARAM(0)).is_err() {
        SendMessageW(state.owner, WM_TODO_REDRAW, WPARAM(0), LPARAM(0));
    }
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        // Alt+F4 targets the owned popup, not necessarily the main window.
        WM_CLOSE => {
            if let Some(state) = CURRENT.get().filter(|s| s.host == hwnd) {
                finish_from_editor(state, false);
            }
            return LRESULT(0);
        }
        WM_TODO_BLUR => {
            if let Some(state) = CURRENT.get().filter(|s| s.host == hwnd && s.edit.0 as usize == w.0) {
                if GetFocus() != state.edit && IsWindowVisible(hwnd).as_bool() {
                    finish_from_editor(state, false);
                }
            }
            return LRESULT(0);
        }
        WM_CTLCOLOREDIT => {
            if let Some(state) = CURRENT.get() {
                let dc = HDC(w.0 as *mut _);
                SetTextColor(dc, state.fg);
                SetBkColor(dc, state.bg);
                SetDCBrushColor(dc, state.bg);
                return LRESULT(GetStockObject(DC_BRUSH).0 as isize);
            }
        }
        WM_NCDESTROY => {
            // The child no longer selects the HFONT, even on implicit owner destruction.
            if CURRENT.get().is_some_and(|s| s.host == hwnd) {
                CURRENT.set(None);
                FONT.set(None);
            }
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, w, l)
}

unsafe extern "system" fn edit_proc(
    hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM, id: usize, _: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        let _ = RemoveWindowSubclass(hwnd, Some(edit_proc), id);
    }
    if let Some(mut state) = CURRENT.get().filter(|s| s.edit == hwnd) {
        match msg {
            WM_CLOSE => return SendMessageW(state.host, WM_CLOSE, w, l),
            WM_IME_STARTCOMPOSITION | WM_IME_ENDCOMPOSITION => {
                state.composing = msg == WM_IME_STARTCOMPOSITION;
                CURRENT.set(Some(state));
            }
            WM_KEYDOWN if !state.composing
                && (w.0 == VK_RETURN.0 as usize || w.0 == VK_ESCAPE.0 as usize) =>
            {
                // Do not turn a held candidate-confirmation key into a second Enter.
                if state.saving || l.0 & (1 << 30) != 0 { return LRESULT(0); }
                finish_from_editor(state, w.0 == VK_ESCAPE.0 as usize);
                return LRESULT(0);
            }
            WM_KILLFOCUS if !state.composing && !state.saving => {
                let _ = PostMessageW(state.host, WM_TODO_BLUR, WPARAM(hwnd.0 as usize), LPARAM(0));
            }
            WM_MOUSEWHEEL => return LRESULT(0),
            _ => {}
        }
    }
    DefSubclassProc(hwnd, msg, w, l)
}

#[cfg(test)]
mod tests {
    use super::*;

    static EDIT_CLASS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn native_edit_follows_field_and_only_accepts_a_committed_line() -> Result<()> {
        let _guard = EDIT_CLASS.lock().map_err(|_| Error::from(E_FAIL))?;
        thread_local! {
            static RECEIVED: Cell<Option<String>> = const { Cell::new(None) };
        }
        unsafe extern "system" fn receive(
            hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize,
        ) -> LRESULT {
            if msg == WM_TODO_SUBMIT {
                RECEIVED.set(take_submission());
                return LRESULT(1);
            }
            DefSubclassProc(hwnd, msg, w, l)
        }
        unsafe {
            // A throwaway owner outside the workspace. No user data, IME
            // installation, system clipboard or application event loop required.
            let instance = HINSTANCE::from(GetModuleHandleW(None)?);
            let owner = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP,
                -30000, -30000, 400, 400, None, None, instance, None)?;
            SetWindowSubclass(owner, Some(receive), 1, 0).ok()?;
            let r = RECT { left: -30000, top: -30000, right: -29750, bottom: -29980 };
            open(owner, r, 0xeeeeee, 0x111111, 96)?;
            let field = CURRENT.get().ok_or(E_FAIL)?.edit;
            assert_eq!(GetFocus(), field);
            let moved = RECT { left: r.left + 15, top: r.top + 3, ..r };
            reposition(moved, 96)?;
            let mut actual = RECT::default();
            GetWindowRect(field, &mut actual)?;
            assert_eq!(actual, moved);
            SetWindowTextW(field, w!("  任务 かな task  "))?;
            let enter = WPARAM(VK_RETURN.0 as usize);
            SendMessageW(field, WM_IME_STARTCOMPOSITION, WPARAM(0), LPARAM(0));
            assert!(!finish(false));
            SendMessageW(field, WM_KEYDOWN, enter, LPARAM(0));
            assert!(is_open() && RECEIVED.take().is_none());
            SendMessageW(field, WM_IME_ENDCOMPOSITION, WPARAM(0), LPARAM(0));
            SendMessageW(field, WM_KEYDOWN, enter, LPARAM(1 << 30));
            assert!(is_open());
            SendMessageW(field, WM_KEYDOWN, enter, LPARAM(0));
            assert_eq!(RECEIVED.take().as_deref(), Some("任务 かな task"));
            assert!(!is_open() && !IsWindow(field).as_bool());
            open(owner, r, 0xffffff, 0, 96)?;
            let field = CURRENT.get().ok_or(E_FAIL)?.edit;
            SetWindowTextW(field, w!("cancel"))?;
            SendMessageW(field, WM_KEYDOWN, WPARAM(VK_ESCAPE.0 as usize), LPARAM(0));
            assert!(!is_open() && RECEIVED.take().is_none());

            open(owner, r, 0xffffff, 0, 96)?;
            let field = CURRENT.get().ok_or(E_FAIL)?.edit;
            SetWindowTextW(field, w!("close"))?;
            SendMessageW(field, WM_CLOSE, WPARAM(0), LPARAM(0));
            assert!(!is_open() && RECEIVED.take().as_deref() == Some("close"));

            open(owner, r, 0xffffff, 0, 96)?;
            let state = CURRENT.get().ok_or(E_FAIL)?;
            SetWindowTextW(state.edit, w!("  外部焦点  "))?;
            let _ = SetFocus(HWND::default());
            let mut msg = MSG::default();
            assert!(PeekMessageW(&mut msg, state.host, WM_TODO_BLUR, WM_TODO_BLUR, PM_REMOVE).as_bool());
            DispatchMessageW(&msg);
            assert!(!is_open());
            assert_eq!(RECEIVED.take().as_deref(), Some("外部焦点"));

            open(owner, r, 0xffffff, 0, 96)?;
            let field = CURRENT.get().ok_or(E_FAIL)?.edit;
            SetWindowTextW(field, w!(" 　"))?;
            assert_eq!(crate::window_proc(owner, WM_MOUSEACTIVATE, WPARAM(0), LPARAM(0)).0, MA_NOACTIVATE as isize);
            assert!(finish(false) && !is_open() && RECEIVED.take().is_none());
            shutdown();
            DestroyWindow(owner)?;
        }
        Ok(())
    }

    #[test]
    fn native_failed_save_keeps_the_exact_draft_and_retry_commits_once()
        -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        use crate::interaction::{DEEP, MODULE};
        use crate::render::ActiveModule::{Clipboard, Todo};
        use crate::{CONFIG, TODOS, TodoStore};
        use std::{fs, time::{SystemTime, UNIX_EPOCH}};
        unsafe extern "system" fn receive(
            hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize,
        ) -> LRESULT {
            if msg == WM_TODO_SUBMIT { return crate::window_proc(hwnd, msg, w, l); }
            DefSubclassProc(hwnd, msg, w, l)
        }
        let _guard = EDIT_CLASS.lock().map_err(|_| Error::from(E_FAIL))?;
        let dir = std::env::temp_dir().join(format!("cattleya-retry-{}-{}",
            std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()));
        fs::create_dir(&dir)?;
        let path = dir.join("todos.txt");
        TODOS.set(Some(TodoStore::open(path.clone())?));
        fs::create_dir(&path)?; // fail atomic replacement, never touch an actual todo file
        CONFIG.with(|slot| {
            let mut c = slot.borrow_mut();
            c.enable_todo = true;
            c.enable_clipboard = true;
        });
        MODULE.set(Todo);
        DEEP.set(true);
        unsafe {
            let instance = HINSTANCE::from(GetModuleHandleW(None)?);
            let owner = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP,
                -30000, -30000, 400, 400, None, None, instance, None)?;
            SetWindowSubclass(owner, Some(receive), 1, 0).ok()?;
            let r = RECT { left: -30000, top: -30000, right: -29750, bottom: -29980 };
            open(owner, r, 0xffffff, 0, 96)?;
            let state = CURRENT.get().ok_or("missing draft")?;
            let edit = state.edit;
            SetWindowTextW(edit, w!("  草稿 かな  "))?;
            let enter = WPARAM(VK_RETURN.0 as usize);
            SendMessageW(edit, WM_IME_STARTCOMPOSITION, WPARAM(0), LPARAM(0));
            SendMessageW(edit, WM_KEYDOWN, enter, LPARAM(0));
            SendMessageW(edit, WM_MOUSEWHEEL, WPARAM(120 << 16), LPARAM(0));
            crate::window_proc(owner, WM_MOUSEWHEEL, WPARAM(120 << 16), LPARAM(0));
            crate::window_proc(owner, WM_ACTIVATEAPP, WPARAM(0), LPARAM(0));
            crate::select_module(Clipboard);
            SendMessageW(state.host, WM_CLOSE, WPARAM(0), LPARAM(0));
            assert!(is_open() && !save_failed() && DEEP.get() && MODULE.get() == Todo);
            SendMessageW(edit, WM_IME_ENDCOMPOSITION, WPARAM(0), LPARAM(0));
            // Synthetic IME messages need no installed input method.
            SetWindowTextW(edit, w!("  草稿 かな  "))?;
            SendMessageW(edit, WM_KEYDOWN, enter, LPARAM(0));
            assert!(is_open() && save_failed() && IsWindow(edit).as_bool());
            assert!(!prepare_exit(owner) && save_failed());
            SendMessageW(state.host, WM_CLOSE, WPARAM(0), LPARAM(0));
            assert!(save_failed() && IsWindow(edit).as_bool());
            assert!(TODOS.with(|s| s.borrow().as_ref().is_some_and(|v| v.items().is_empty())));
            let _ = SetFocus(owner);
            assert!(!PeekMessageW(&mut MSG::default(), state.host, WM_CLOSE, WM_CLOSE, PM_NOREMOVE).as_bool());
            suspend();
            reposition(r, 144)?;
            let _ = SetFocus(edit);
            let mut text = [0; 32];
            let len = GetWindowTextW(edit, &mut text) as usize;
            assert_eq!(String::from_utf16_lossy(&text[..len]), "  草稿 かな  ");
            fs::remove_dir(&path)?;
            SendMessageW(edit, WM_KEYDOWN, enter, LPARAM(1 << 30));
            assert!(save_failed() && !path.exists());
            SendMessageW(edit, WM_KEYDOWN, enter, LPARAM(0));
            assert!(!is_open() && !save_failed() && !IsWindow(edit).as_bool());
            assert_eq!(fs::read_to_string(&path)?, "0\t草稿 かな\n");
            assert!(TODOS.with(|s| s.borrow().as_ref().is_some_and(|v| v.items().len() == 1)));
            assert!(take_submission().is_none());
            shutdown();
            DestroyWindow(owner)?;
        }
        TODOS.take();
        fs::remove_file(path.with_extension("lock"))?;
        fs::remove_file(path)?;
        fs::remove_dir(dir)?;
        Ok(())
    }

    #[test]
    fn submit_only_nonblank_unicode() {
        for s in ["", "   ", "\t\r\n", "\u{3000}", "a\0b"] {
            assert_eq!(submission(s), None);
        }
        assert_eq!(submission("  待办 かな task  ").as_deref(), Some("待办 かな task"));
    }

    #[test]
    fn physical_bounds_keep_negative_monitor_coordinates_and_normalize_edges() {
        let r = RECT { left: -230, top: 44, right: -500, bottom: 20 };
        assert_eq!(bounds(r), (-500, 20, 270, 24));
        assert_eq!(bounds(RECT::default()), (0, 0, 1, 1));
        let extreme = RECT { left: i32::MIN, top: 5, right: i32::MAX, bottom: 5 };
        assert_eq!(bounds(extreme), (i32::MIN, 5, i32::MAX, 1));
    }

    #[test]
    fn palette_rgb_becomes_gdi_bgr() {
        assert_eq!(color(0x92abcd).0, 0xcdab92);
    }
}
