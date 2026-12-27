//! The Win+V window is independent of the dock. The only shared model is the
//! existing in-memory history. Nothing in this module moves the music card.
use super::{panel::{Hit, View, HEIGHT, ROWS, WIDTH}, win_v, Clip, Clipboard, GetClipboardSequenceNumber};
use crate::{desktop, interaction, render::{self, ActiveModule, Dib, ModuleHit}, warn, win32, CLIPBOARD, CONFIG};
use std::{cell::{Cell, RefCell}, rc::Rc};
use windows::{
    core::{w, Error, Result, PCWSTR},
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        System::{LibraryLoader::GetModuleHandleW, RemoteDesktop::{WTSRegisterSessionNotification,
            WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION}},
        UI::{HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::{
            GetCapture, ReleaseCapture, SetCapture, VIRTUAL_KEY, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE,
            VK_HOME, VK_NEXT, VK_PRIOR, VK_RETURN, VK_UP,
        }, WindowsAndMessaging::*},
    },
};

const CLASS: PCWSTR = w!("CattleyaClipboardPopup");
thread_local! {
    static OPEN: RefCell<Option<Rc<Popup>>> = const { RefCell::new(None) };
    static INSTANCE: Cell<Option<HINSTANCE>> = const { Cell::new(None) };
}

// A 1px hidden window is seeded on the pointer's monitor before querying its
// effective DPI. rcWork excludes taskbars and may have a negative origin.
fn placement(cursor: POINT, work: RECT, dpi: u32) -> (POINT, SIZE, f32) {
    let w = (work.right - work.left).max(1);
    let h = (work.bottom - work.top).max(1);
    let scale = (dpi as f32 / 96.).min(w as f32 / WIDTH as f32).min(h as f32 / HEIGHT as f32);
    let px = |v: i32| (v as f32 * scale).round() as i32;
    let size = SIZE { cx: px(WIDTH).max(1), cy: px(HEIGHT).max(1) };
    let axis = |p: i32, start: i32, span: i32, length: i32| {
        let margin = px(6).min((span - length) / 2);
        let lo = start + margin;
        let hi = start + span - length - margin;
        let after = p + px(12);
        let before = p - px(12) - length;
        if after <= hi { after.max(lo) }
        else if before >= lo { before.min(hi) }
        else if p - start > span / 2 { lo } else { hi }
    };
    (POINT { x: axis(cursor.x, work.left, w, size.cx), y: axis(cursor.y, work.top, h, size.cy) }, size, scale)
}

#[derive(Default, Clone, Copy)]
struct Navigation {
    first: usize,
    selected: usize,
    wheel: i32,
}

impl Navigation {
    fn select(&mut self, index: usize, len: usize) {
        self.selected = index.min(len.saturating_sub(1));
        self.first = self.first.min(len.saturating_sub(ROWS)).min(self.selected)
            .max((self.selected + 1).saturating_sub(ROWS));
    }

    fn scroll(&mut self, delta: i32, len: usize) {
        self.wheel += delta;
        let rows = self.wheel / WHEEL_DELTA as i32;
        self.wheel %= WHEEL_DELTA as i32;
        self.first = self.first.saturating_add_signed(-rows as isize).min(len.saturating_sub(ROWS));
        self.selected = self.selected.clamp(self.first, self.first + ROWS - 1).min(len.saturating_sub(1));
    }
}

// Restoring a top-level window alone is insufficient: a different control or
// tab may have gained focus during a delayed clipboard write.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Target { window: HWND, thread: u32, focus: HWND }

impl Target {
    unsafe fn capture() -> Option<Self> {
        let window = GetForegroundWindow();
        let thread = GetWindowThreadProcessId(window, None);
        if thread == 0 { return None; }
        let mut gui = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        GetGUIThreadInfo(thread, &mut gui).ok()?;
        Some(Self { window, thread, focus: gui.hwndFocus })
    }

    fn matches(self, active: Option<Self>, written: u32, current: u32) -> bool {
        !self.focus.is_invalid() && active == Some(self) && written != 0 && written == current
    }

    unsafe fn paste_if_restored(self, written: u32) {
        // Foreground activation on another input queue is asynchronous. Wait
        // for one message, bounded even when the previous application hangs.
        if SendMessageTimeoutW(self.window, WM_NULL, WPARAM(0), LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK, 80, None).0 == 0 { return; }
        if self.matches(Self::capture(), written, GetClipboardSequenceNumber()) {
            // With held modifiers or insufficient privileges, keep the copy.
            let _ = desktop::send_hotkey("Ctrl+V");
        }
    }
}

struct Popup {
    hwnd: HWND,
    target: Option<Target>,
    scale: f32,
    light: bool,
    frame: RefCell<Dib>,
    nav: Cell<Navigation>,
    hover: Cell<Option<Hit>>,
    pressed: Cell<Option<Hit>>,
    note: Cell<Option<&'static str>>,
    selected_id: Cell<Option<u64>>,
}

fn current() -> Option<Rc<Popup>> { OPEN.with(|slot| slot.borrow().clone()) }
fn snapshot() -> Rc<Vec<Clip>> { CLIPBOARD.with(|slot| slot.borrow().snapshot()) }

impl Popup {
    fn view<'a>(&self, clips: &'a [Clip]) -> View<'a> {
        let nav = self.nav.get();
        View { clips, first: nav.first, selected: nav.selected, hover: self.hover.get(),
            note: self.note.get(), light: self.light }
    }

    fn hit(&self, pos: LPARAM) -> Option<Hit> {
        let (x, y) = win32::mouse_xy(pos);
        self.view(&snapshot()).hit(x, y, self.scale)
    }

    unsafe fn draw(&self, at: Option<&POINT>) -> Result<()> {
        let clips = snapshot();
        let view = self.view(&clips);
        self.selected_id.set(clips.get(view.selected).map(|c| c.id));
        let Ok(mut frame) = self.frame.try_borrow_mut() else { return Ok(()) };
        view.draw(&mut frame, self.scale)?;
        frame.publish(self.hwnd, 255, at)
    }

    unsafe fn repaint(&self) {
        if let Err(e) = self.draw(None) {
            crate::log(format_args!("WARN clipboard popup paint: {e}"));
            dismiss();
        }
    }

    unsafe fn navigate(&self, update: impl FnOnce(&mut Navigation, usize)) {
        let mut nav = self.nav.get();
        update(&mut nav, snapshot().len());
        self.nav.set(nav);
        self.pressed.set(None);
        self.hover.set(None);
        self.note.set(None);
        self.repaint();
    }

    unsafe fn pick(&self, index: usize) {
        // Clipboard I/O can dispatch window messages. Never hold a borrow or
        // paste on behalf of a panel which was dismissed in the meantime.
        let copied = CLIPBOARD.with(|slot| Clipboard::copy_sequence(slot, index));
        if current().is_none_or(|p| p.hwnd != self.hwnd) { return; }
        let Some(sequence) = copied else {
            self.note.set(Some("复制失败，请重试"));
            self.repaint();
            return;
        };
        let was_foreground = GetForegroundWindow() == self.hwnd;
        close(true);
        if was_foreground {
            if let Some(target) = self.target { target.paste_if_restored(sequence); }
        }
    }

    unsafe fn activate(&self, hit: Hit) {
        let action = match hit {
            Hit::Close => return close(true),
            Hit::Pick(i) => return self.pick(i),
            Hit::Clear => ModuleHit::ClipClearUnpinned,
            Hit::Pin(i) => ModuleHit::ClipPin(i),
            Hit::Delete(i) => ModuleHit::ClipDelete(i),
        };
        if interaction::apply_list_action(action) {
            refresh();
            if interaction::MODULE.get() == ActiveModule::Clipboard {
                if let Some(main) = crate::MAIN_HWND.get() { warn("clipboard card", crate::redraw(main)); }
            }
        }
    }

    unsafe fn key(&self, key: VIRTUAL_KEY, repeat: bool) {
        let n = self.nav.get().selected;
        let next = match key {
            VK_ESCAPE => return close(true),
            VK_RETURN if !repeat && self.selected_id.get().is_some() => return self.pick(n),
            VK_DELETE if !repeat && self.selected_id.get().is_some() => return self.activate(Hit::Delete(n)),
            VK_HOME => 0,
            VK_END => usize::MAX,
            VK_UP => n.saturating_sub(1),
            VK_DOWN => n + 1,
            VK_PRIOR => n.saturating_sub(ROWS),
            VK_NEXT => n + ROWS,
            _ => return,
        };
        self.navigate(|nav, len| nav.select(next, len));
    }
}

pub(crate) unsafe fn refresh() {
    let Some(p) = current() else { return };
    // Keep keyboard selection on the same object after insertions and pins.
    // Cancel a mouse press whenever the underlying list changes.
    let clips = snapshot();
    let next = p.selected_id.get().and_then(|id| clips.iter().position(|row| row.id == id))
        .unwrap_or(p.nav.get().selected);
    p.navigate(|nav, len| nav.select(next, len));
}

unsafe fn close(restore: bool) {
    let Some(p) = OPEN.take() else { return };
    if restore && GetForegroundWindow() == p.hwnd {
        if let Some(t) = p.target.filter(|t| GetWindowThreadProcessId(t.window, None) == t.thread) {
            let _ = SetForegroundWindow(t.window);
        }
    }
    warn("close clipboard popup", DestroyWindow(p.hwnd));
}

pub(crate) unsafe fn dismiss() { close(false); }

pub(crate) unsafe fn shutdown() {
    dismiss();
    if let Some(instance) = INSTANCE.take() {
        warn("unregister clipboard popup", UnregisterClassW(CLASS, instance));
    }
}

unsafe fn instance() -> Result<HINSTANCE> {
    if let Some(instance) = INSTANCE.get() { return Ok(instance); }
    let instance = HINSTANCE::from(GetModuleHandleW(None)?);
    let class = WNDCLASSW { lpfnWndProc: Some(window_proc), hInstance: instance,
        hCursor: LoadCursorW(None, IDC_ARROW)?, lpszClassName: CLASS, ..Default::default() };
    if RegisterClassW(&class) == 0 { return Err(Error::from_win32()); }
    INSTANCE.set(Some(instance));
    Ok(instance)
}

pub(crate) unsafe fn toggle() -> Result<()> {
    if !win_v::enabled() || !CLIPBOARD.with(|slot| slot.borrow().active().is_some()) { return Ok(()); }
    if current().is_some() { close(true); return Ok(()); }
    let mut cursor = POINT::default();
    GetCursorPos(&mut cursor)?;
    let target = Target::capture();
    let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED,
        CLASS, w!("剪贴板"), WS_POPUP, cursor.x, cursor.y, 1, 1, None, None, instance()?, None)?;
    if let Err(err) = present(hwnd, cursor, target) {
        warn("discard clipboard popup", DestroyWindow(hwnd));
        return Err(err);
    }
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    Ok(())
}

unsafe fn present(hwnd: HWND, cursor: POINT, target: Option<Target>) -> Result<()> {
    let work = interaction::monitor_bounds(hwnd)?.rcWork;
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let (at, size, scale) = placement(cursor, work, dpi);
    let bg = CONFIG.with(|slot| {
        let c = slot.borrow();
        if c.theme == crate::config::Theme::Taskbar { render::taskbar_palette().card } else { c.bg_color }
    });
    let popup = Rc::new(Popup { hwnd, target, scale,
        light: render::contrast_ratio(bg, 0) > render::contrast_ratio(bg, 0xffffff),
        frame: RefCell::new(Dib::new(size)?), nav: Cell::default(), hover: Cell::default(),
        pressed: Cell::default(), note: Cell::default(), selected_id: Cell::default() });
    popup.draw(Some(&at))?;
    // The main window receives these events only when notifications are on.
    warn("clipboard session", WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION));
    OPEN.set(Some(popup));
    Ok(())
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_DESTROY {
        let _ = WTSUnRegisterSessionNotification(hwnd);
    }
    let Some(p) = current().filter(|p| p.hwnd == hwnd) else { return DefWindowProcW(hwnd, msg, w, l) };
    match msg {
        WM_WTSSESSION_CHANGE => { win_v::reset_press(); dismiss(); }
        WM_ACTIVATE if w.0 as u16 == WA_INACTIVE as u16 => dismiss(),
        WM_CLOSE | WM_CANCELMODE | WM_DISPLAYCHANGE | WM_DPICHANGED => dismiss(),
        WM_NCDESTROY => { OPEN.take(); return DefWindowProcW(hwnd, msg, w, l); }
        WM_KEYDOWN => p.key(VIRTUAL_KEY(w.0 as u16), l.0 & (1 << 30) != 0),
        WM_MOUSEWHEEL => p.navigate(|nav, len| nav.scroll((w.0 >> 16) as i16 as i32, len)),
        WM_MOUSEMOVE => {
            let hit = p.hit(l);
            if p.hover.replace(hit) != hit {
                win32::track_mouse_leave(hwnd);
                p.repaint();
            }
        }
        win32::WM_MOUSELEAVE_MSG => { if p.hover.take().is_some() { p.repaint(); } }
        WM_LBUTTONDOWN => {
            p.pressed.set(p.hit(l));
            if p.pressed.get().is_some() { SetCapture(hwnd); }
        }
        WM_CAPTURECHANGED => p.pressed.set(None),
        WM_LBUTTONUP => {
            let pressed = p.pressed.take();
            if GetCapture() == hwnd { let _ = ReleaseCapture(); }
            if let Some(hit) = pressed.filter(|&h| Some(h) == p.hit(l)) { p.activate(hit); }
        }
        _ => return DefWindowProcW(hwnd, msg, w, l),
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests;
