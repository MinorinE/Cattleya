//! UI-thread toolbox. The popup is an ordinary clipped window, not layered:
//! Windows owns the EDIT's caret, selection, accessibility and IME composition.
use crate::{
    clipboard::Clipboard,
    render::{rasterize_text, Dib, RectF, Surface},
    todo::TodoList,
    win32::{mouse_xy, track_mouse_leave, WM_MOUSELEAVE_MSG},
};
use std::{cell::{Cell, RefCell}, rc::Rc};
use windows::{
    core::{w, Error, Result, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::{DirectWrite::*, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::*,
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
};

const CLASS: PCWSTR = w!("CattleyaToolbox");
const FACE: PCWSTR = w!("Microsoft YaHei UI");
const STATUS: usize = 1;
const BG: u32 = 0x121419;
const PANEL: u32 = 0x20232A;
const LINE: u32 = 0x343841;
const FG: u32 = 0xF1F3F7;
const DIM: u32 = 0x9099A8;
const ACCENT: u32 = 0xB7D6F6;
const RED: u32 = 0xE68D81;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Tab {
    #[default]
    Todo,
    Clipboard,
}

#[derive(Default)]
pub(crate) struct Controller {
    instance: Cell<Option<HINSTANCE>>,
    enabled: Cell<(bool, bool)>,
    last: Cell<Tab>,
    todos: RefCell<Option<TodoList>>,
    clips: RefCell<Clipboard>,
    popup: RefCell<Option<Rc<Popup>>>,
}

thread_local! {
    pub(crate) static CONTROLLER: Controller = Controller::default();
}

impl Controller {
    pub(crate) unsafe fn configure(&self, main: HWND, todo: bool, clipboard: bool, limit: u32) -> Result<()> {
        if self.enabled.replace((todo, clipboard)) != (todo, clipboard) {
            self.hide();
        }
        let listening = self.clips.borrow_mut().configure(main, clipboard, limit);
        if !todo {
            *self.todos.borrow_mut() = None;
        } else if self.todos.borrow().is_none() {
            // Never replace a damaged or inaccessible file with an empty list.
            match TodoList::load() {
                Ok(list) => *self.todos.borrow_mut() = Some(list),
                Err(e) => crate::log(format_args!("WARN loading todos: {e}")),
            }
        }
        if let Some(p) = self.active() {
            p.changed(self);
        }
        listening
    }

    pub(crate) unsafe fn on_clipboard_update(&self) {
        if self.enabled.get().1 && Clipboard::on_update(&self.clips) {
            if let Some(p) = self.active().filter(|p| p.tab.get() == Tab::Clipboard) {
                p.changed(self);
            }
        }
    }

    pub(crate) fn dock_target(&self) -> Option<bool> {
        self.popup.borrow().as_ref().map(|p| p.expanded)
    }

    fn active(&self) -> Option<Rc<Popup>> {
        self.popup.borrow().clone()
    }

    fn count(&self, tab: Tab) -> usize {
        match tab {
            Tab::Todo => self.todos.borrow().as_ref().map_or(0, |list| list.items().len()),
            Tab::Clipboard => self.clips.borrow().items().len(),
        }
    }

    pub(crate) unsafe fn toggle(&self, main: HWND, card: RECT) -> Result<()> {
        if self.active().is_some() {
            self.hide();
            return Ok(());
        }
        self.open(main, card, self.last.get())
    }

    pub(crate) unsafe fn hide(&self) {
        if let Some(p) = self.active() {
            crate::warn("close toolbox", DestroyWindow(p.hwnd));
        }
    }

    pub(crate) unsafe fn shutdown(&self) {
        self.hide();
        *self.todos.borrow_mut() = None;
        self.enabled.set((false, false));
        self.clips.take();
        if let Some(instance) = self.instance.take() {
            crate::warn("unregister toolbox", UnregisterClassW(CLASS, instance));
        }
    }

    /// card is the visible card in screen pixels, excluding transparent margins.
    pub(crate) unsafe fn open(&self, main: HWND, card: RECT, tab: Tab) -> Result<()> {
        let tab = match self.enabled.get() {
            (false, false) => return Ok(()),
            (true, false) => Tab::Todo,
            (false, true) => Tab::Clipboard,
            (true, true) => tab,
        };
        if let Some(p) = self.active() {
            p.select(self, tab);
            return Ok(());
        }
        let instance = if let Some(instance) = self.instance.get() {
            instance
        } else {
            let instance = HINSTANCE::from(GetModuleHandleW(None)?);
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: CLASS,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(Error::from_win32());
            }
            self.instance.set(Some(instance));
            instance
        };
        let mut monitor = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(MonitorFromRect(&card, MONITOR_DEFAULTTONEAREST), &mut monitor).ok()?;
        let Some((origin, layout)) = placement(card, monitor.rcWork, GetDpiForWindow(main)) else {
            return Ok(());
        };
        let size = layout.size;
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW, CLASS, w!("Cattleya 工具"), WS_POPUP | WS_CLIPCHILDREN,
            origin.x, origin.y, size.cx, size.cy, main, None, instance, None,
        )?;
        let has_todo = self.todos.borrow().is_some();
        let p = match Popup::new(hwnd, instance, layout, has_todo) {
            Ok(p) => Rc::new(p),
            Err(e) => {
                let _ = DestroyWindow(hwnd);
                return Err(e);
            }
        };
        *self.popup.borrow_mut() = Some(p.clone());
        let _ = ShowWindow(hwnd, SW_SHOW);
        p.select(self, tab);
        let _ = PostMessageW(main, crate::WM_APP_TOOLBOX_CHANGED, WPARAM(0), LPARAM(0));
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Hit {
    #[default]
    None,
    Tab(Tab),
    Close,
    Clear,
    Item(usize),
    Pin(usize),
    Delete(usize),
}

#[derive(Clone, Copy)]
struct Layout {
    size: SIZE,
    scale: f32,
}

const FOOT: f32 = 42.;
impl Layout {
    fn w(self) -> f32 { self.size.cx as f32 / self.scale }
    fn h(self) -> f32 { self.size.cy as f32 / self.scale }
    fn px(self, v: f32) -> i32 { (v * self.scale).round() as i32 }

    fn rows(self, tab: Tab) -> (f32, f32, usize) {
        let (top, row) = if tab == Tab::Todo { (90., 34.) } else { (48., 46.) };
        (top, row, ((self.h() - FOOT - top) / row) as usize)
    }

    fn hit(self, tab: Tab, both: bool, start: usize, count: usize, pt: (i32, i32)) -> Hit {
        let (x, y) = (pt.0 as f32 / self.scale, pt.1 as f32 / self.scale);
        let w = self.w();
        if !(10. ..w - 10.).contains(&x) || !(7. ..self.h() - 7.).contains(&y) {
            return Hit::None;
        }
        if y < 42. {
            return if x >= w - 42. {
                Hit::Close
            } else if both && x < 76. {
                Hit::Tab(Tab::Todo)
            } else if both && x < 154. {
                Hit::Tab(Tab::Clipboard)
            } else {
                Hit::None
            };
        }
        if y >= self.h() - FOOT && x >= w - 98. {
            return Hit::Clear;
        }
        let (top, row, page) = self.rows(tab);
        let slot = ((y - top) / row) as usize;
        let i = start + slot;
        if y < top || slot >= page || i >= count {
            Hit::None
        } else if x >= w - 44. {
            Hit::Delete(i)
        } else if tab == Tab::Clipboard && x >= w - 92. {
            Hit::Pin(i)
        } else {
            Hit::Item(i)
        }
    }
}

fn placement(card: RECT, work: RECT, dpi: u32) -> Option<(POINT, Layout)> {
    const GAP: i32 = 6; // Physical pixels, independent of text scaling.
    const MIN_WIDTH: f32 = 216.; // Both tabs and the close button.
    let width = work.right - work.left;
    let above = (card.top - GAP).min(work.bottom) - work.top;
    let below = work.bottom - (card.bottom + GAP).max(work.top);
    if width <= 0 || above.max(below) <= 0 {
        return None;
    }
    let scale = dpi.max(96) as f32 / 96.;
    let px = |dip: f32| (dip * scale).round() as i32;
    let card_width = card.right - card.left;
    let cx = card_width.clamp(px(MIN_WIDTH), px(640.)).min(width);
    let x = (card.left + (card_width - cx) / 2).clamp(work.left, work.right - cx);

    // Clip to one side, never clamp the origin back across the card.
    let height = px(348.);
    let (y, cy) = if below >= height || below >= above {
        (work.bottom - below, height.min(below))
    } else {
        let cy = height.min(above);
        (work.top + above - cy, cy)
    };
    // Keep one complete row usable even in a short work area.
    let scale = scale.min(cx as f32 / MIN_WIDTH).min(cy as f32 / 170.);
    Some((POINT { x, y }, Layout { size: SIZE { cx, cy }, scale }))
}

struct Popup {
    hwnd: HWND,
    edit: HWND,
    font: HFONT,
    layout: Layout,
    expanded: bool,
    write: IDWriteFactory2,
    text: IDWriteTextFormat,
    preview: IDWriteTextFormat,
    tab: Cell<Tab>,
    first: Cell<usize>,
    wheel: Cell<i32>,
    hot: Cell<Hit>,
    pressed: Cell<Hit>,
    composing: Cell<bool>,
    return_armed: Cell<bool>,
    status: Cell<Option<&'static str>>,
}

impl Drop for Popup {
    fn drop(&mut self) {
        if !self.font.is_invalid() {
            unsafe { let _ = DeleteObject(self.font); }
        }
    }
}

impl Popup {
    unsafe fn new(hwnd: HWND, instance: HINSTANCE, layout: Layout, todo: bool) -> Result<Self> {
        let write = crate::RENDERER.with(|r| {
            r.try_borrow().map_err(|_| E_FAIL)?.as_ref().map(|card| card.writer().clone()).ok_or(E_FAIL)
        })?;
        let format = |size: f32, wrap| -> Result<IDWriteTextFormat> {
            let f = write.CreateTextFormat(
                FACE, None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL, size * layout.scale, w!("zh-CN"),
            )?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            f.SetWordWrapping(wrap)?;
            let trim = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                ..Default::default()
            };
            f.SetTrimming(&trim, &write.CreateEllipsisTrimmingSign(&f)?)?;
            Ok(f)
        };
        let text = format(13., DWRITE_WORD_WRAPPING_NO_WRAP)?;
        let preview = format(12., DWRITE_WORD_WRAPPING_WRAP)?;
        preview.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, 17. * layout.scale, 13. * layout.scale)?;
        let diameter = layout.px(26.);
        let region = CreateRoundRectRgn(0, 0, layout.size.cx + 1, layout.size.cy + 1, diameter, diameter);
        if !region.is_invalid() && SetWindowRgn(hwnd, region, false) == 0 {
            let _ = DeleteObject(region);
        }
        let (edit, font) = if todo {
            let edit = CreateWindowExW(
                WINDOW_EX_STYLE::default(), w!("EDIT"), w!(""),
                WS_CHILD | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                layout.px(26.), layout.px(57.), layout.size.cx - layout.px(82.), layout.px(22.),
                hwnd, None, instance, None,
            )?;
            SetWindowSubclass(edit, Some(edit_proc), 1, 0).ok()?;
            let font = CreateFontW(-layout.px(14.), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 0, 0, FACE);
            if font.is_invalid() {
                return Err(Error::from_win32());
            }
            SendMessageW(edit, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(0));
            (edit, font)
        } else {
            (HWND::default(), HFONT::default())
        };
        Ok(Self {
            hwnd, edit, font, layout, write, text, preview,
            expanded: crate::interaction::MORPH.get() >= 0.5,
            tab: Cell::default(),
            first: Cell::default(),
            wheel: Cell::default(),
            hot: Cell::default(),
            pressed: Cell::default(),
            composing: Cell::default(),
            return_armed: Cell::default(),
            status: Cell::default(),
        })
    }

    unsafe fn select(&self, c: &Controller, tab: Tab) {
        c.last.set(tab);
        self.tab.set(tab);
        self.first.set(0);
        self.wheel.set(0);
        self.dismiss_status();
        self.changed(c);
        let input = tab == Tab::Todo && !self.edit.is_invalid();
        if !self.edit.is_invalid() {
            let _ = ShowWindow(self.edit, if input { SW_SHOW } else { SW_HIDE });
        }
        let _ = SetForegroundWindow(self.hwnd);
        let _ = SetFocus(if input { self.edit } else { self.hwnd });
    }

    unsafe fn redraw(&self) {
        let _ = InvalidateRect(self.hwnd, None, false);
    }

    unsafe fn changed(&self, c: &Controller) {
        // Clipboard notifications can reorder items between mouse-down and mouse-up.
        self.pressed.set(Hit::None);
        self.hot.set(Hit::None);
        let tab = self.tab.get();
        self.first.set(self.first.get().min(c.count(tab).saturating_sub(self.layout.rows(tab).2)));
        self.redraw();
    }

    unsafe fn scroll(&self, c: &Controller, w: WPARAM) {
        let delta = self.wheel.get() + (w.0 >> 16) as i16 as i32;
        self.wheel.set(delta % 120);
        let start = self.first.get();
        let limit = c.count(self.tab.get()).saturating_sub(self.layout.rows(self.tab.get()).2);
        let next = start.saturating_add_signed(-(delta / 120) as isize).min(limit);
        if next != start {
            self.first.set(next);
            self.changed(c);
        }
    }

    unsafe fn dismiss_status(&self) {
        if self.status.take().is_some() {
            let _ = KillTimer(self.hwnd, STATUS);
        }
    }

    unsafe fn notice(&self, message: &'static str) {
        self.status.set(Some(message));
        // Only a transient notice arms a timer. It is disarmed on the first tick.
        if SetTimer(self.hwnd, STATUS, 1200, None) == 0 {
            self.status.set(None);
        }
        self.redraw();
    }

    unsafe fn submit(&self, c: &Controller) {
        let mut buf = vec![0u16; GetWindowTextLengthW(self.edit) as usize + 1];
        let len = GetWindowTextW(self.edit, &mut buf) as usize;
        let text = String::from_utf16_lossy(&buf[..len]);
        let result = c.todos.borrow_mut().as_mut().map(|list| list.add(&text));
        match result {
            Some(Ok(true)) => {
                self.first.set(0);
                self.changed(c);
                crate::warn("clear todo input", SetWindowTextW(self.edit, w!("")));
            }
            Some(Err(_)) => self.notice("保存失败"),
            _ => {}
        }
    }

    unsafe fn click(&self, c: &Controller, hit: Hit) {
        match hit {
            Hit::None => return,
            Hit::Close => return c.hide(),
            Hit::Tab(tab) => return self.select(c, tab),
            Hit::Item(i) if self.tab.get() == Tab::Clipboard => {
                let copied = Clipboard::copy(&c.clips, i);
                if c.active().is_some_and(|p| std::ptr::eq(self, p.as_ref())) {
                    self.notice(if copied { "已复制" } else { "复制失败" });
                }
                return;
            }
            _ if self.tab.get() == Tab::Todo => {
                let result = {
                    let mut todos = c.todos.borrow_mut();
                    let Some(list) = todos.as_mut() else { return };
                    match hit {
                        Hit::Item(i) => list.toggle(i),
                        Hit::Delete(i) => list.remove(i),
                        Hit::Clear => list.clear_completed(),
                        _ => return,
                    }
                };
                if result.is_err() {
                    self.notice("保存失败");
                }
            }
            Hit::Pin(i) => { c.clips.borrow_mut().toggle_pin(i); }
            Hit::Delete(i) => { c.clips.borrow_mut().remove(i); }
            Hit::Clear => { c.clips.borrow_mut().clear_unpinned(); }
            Hit::Item(_) => return,
        }
        self.changed(c);
    }

    unsafe fn pointer(&self, c: &Controller, msg: u32, l: LPARAM) {
        let tab = self.tab.get();
        let hit = self.layout.hit(tab, c.enabled.get() == (true, true),
            self.first.get(), c.count(tab), mouse_xy(l));
        if msg == WM_MOUSEMOVE {
            track_mouse_leave(self.hwnd);
            if self.hot.replace(hit) != hit {
                self.redraw();
            }
        } else if msg == WM_LBUTTONDOWN {
            self.pressed.set(hit);
            let _ = SetCapture(self.hwnd);
        } else {
            let pressed = self.pressed.take();
            if GetCapture() == self.hwnd {
                let _ = ReleaseCapture();
            }
            if hit == pressed {
                self.click(c, hit);
            }
        }
    }
}

unsafe extern "system" fn edit_proc(
    hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM, id: usize, _: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        let _ = RemoveWindowSubclass(hwnd, Some(edit_proc), id);
    }
    CONTROLLER.with(|c| {
        if let Some(p) = c.active().filter(|p| p.edit == hwnd) {
            match msg {
                WM_IME_STARTCOMPOSITION | WM_IME_ENDCOMPOSITION | WM_KILLFOCUS => {
                    p.composing.set(msg == WM_IME_STARTCOMPOSITION);
                    p.return_armed.set(false);
                }
                // An IME can finish composition before delivering WM_CHAR. Only
                // pair it with an ordinary Return, never with VK_PROCESSKEY.
                WM_KEYDOWN if w.0 == VK_RETURN.0 as usize => p.return_armed.set(!p.composing.get()),
                WM_CHAR if w.0 == 13 => {
                    if p.return_armed.take() && !p.composing.get() { p.submit(c); }
                    return LRESULT(0);
                }
                WM_KEYDOWN if w.0 == VK_ESCAPE.0 as usize && !p.composing.get() => {
                    c.hide();
                    return LRESULT(0);
                }
                WM_MOUSEWHEEL => {
                    p.scroll(c, w);
                    return LRESULT(0);
                }
                _ => {}
            }
        }
        DefSubclassProc(hwnd, msg, w, l)
    })
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    CONTROLLER.with(|c| {
        let Some(p) = c.active().filter(|p| p.hwnd == hwnd) else {
            return DefWindowProcW(hwnd, msg, w, l);
        };
        match msg {
            WM_CTLCOLOREDIT => {
                let dc = HDC(w.0 as *mut _);
                let bg = COLORREF(PANEL.swap_bytes() >> 8);
                SetBkColor(dc, bg);
                SetTextColor(dc, COLORREF(FG.swap_bytes() >> 8));
                SetDCBrushColor(dc, bg);
                return LRESULT(GetStockObject(DC_BRUSH).0 as isize);
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                crate::warn("paint toolbox", p.paint(c, dc));
                let _ = EndPaint(hwnd, &ps);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => p.pointer(c, msg, l),
            WM_MOUSELEAVE_MSG => {
                p.hot.set(Hit::None);
                p.redraw();
            }
            WM_MOUSEWHEEL => p.scroll(c, w),
            WM_CAPTURECHANGED => p.pressed.set(Hit::None),
            WM_TIMER if w.0 == STATUS => {
                p.dismiss_status();
                p.redraw();
            }
            WM_KEYDOWN if w.0 == VK_ESCAPE.0 as usize => c.hide(),
            WM_ACTIVATE if w.0 & 0xffff == WA_INACTIVE as usize => {
                // Finish the focus transfer before destroying the native child.
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            WM_DPICHANGED | WM_DISPLAYCHANGE | WM_CLOSE => c.hide(),
            WM_DESTROY => p.dismiss_status(),
            WM_NCDESTROY => {
                *c.popup.borrow_mut() = None;
                if let Some(main) = crate::MAIN_HWND.get() {
                    let _ = PostMessageW(main, crate::WM_APP_TOOLBOX_CHANGED, WPARAM(0), LPARAM(0));
                }
                return DefWindowProcW(hwnd, msg, w, l);
            }
            _ => return DefWindowProcW(hwnd, msg, w, l),
        }
        LRESULT(0)
    })
}

// Bound shaping work without truncating the value copied back to Windows.
fn preview(value: &str) -> String {
    value.chars().take(160).map(|c| if c.is_whitespace() { ' ' } else { c }).collect()
}

impl Popup {
    unsafe fn paint(&self, c: &Controller, dc: HDC) -> Result<()> {
        let layout = self.layout;
        let (w, h, s) = (layout.w(), layout.h(), layout.scale);
        let size = layout.size;
        let mut dib = Dib::new(size)?;
        let mut surface = Surface::new(&mut dib);
        let rect = |x: f32, y: f32, width: f32, height: f32| RectF {
            left: (x * s).round(),
            top: (y * s).round(),
            right: ((x + width) * s).round(),
            bottom: ((y + height) * s).round(),
        };
        let label = |surface: &mut Surface<'_>, r: RectF, value: &str, color, fmt: &IDWriteTextFormat| -> Result<()> {
            let mask = rasterize_text(&self.write, value, fmt, r.right - r.left, r.bottom - r.top)?;
            surface.draw_mask(&mask, r.left, r.top, r, color, 1.);
            Ok(())
        };
        let text = |surf: &mut Surface<'_>, r, value: &str, color| label(surf, r, value, color, &self.text);
        let tab = self.tab.get();
        let hot = self.hot.get();
        let color = |hit| if hit == hot { ACCENT } else { DIM };
        let bounds = rect(0., 0., w, h);
        surface.fill_rounded_rect(bounds, 0., BG, 1.);
        surface.stroke_rounded_rect(bounds, 13. * s, LINE, 1.);
        if c.enabled.get() == (true, true) {
            for (key, x, width, title) in [(Tab::Todo, 12., 62., "待办"), (Tab::Clipboard, 76., 78., "剪贴板")] {
                let selected = key == tab;
                if selected {
                    surface.fill_rounded_rect(rect(x, 10., width, 30.), 9. * s, PANEL, 1.);
                }
                text(&mut surface, rect(x + 17., 10., width - 17., 30.), title,
                    if selected { FG } else { color(Hit::Tab(key)) })?;
            }
        } else {
            text(&mut surface, rect(20., 10., 150., 30.),
                if tab == Tab::Todo { "待办清单" } else { "剪贴板历史" }, FG)?;
        }
        text(&mut surface, rect(w - 32., 10., 22., 30.), "×", color(Hit::Close))?;
        if tab == Tab::Todo && !self.edit.is_invalid() {
            let input = rect(14., 48., w - 28., 36.);
            surface.fill_rounded_rect(input, 9. * s, PANEL, 1.);
            surface.stroke_rounded_rect(input, 9. * s, ACCENT, 0.4);
            text(&mut surface, rect(w - 48., 48., 32., 36.), "回车", DIM)?;
        }

        let (top, row, page) = layout.rows(tab);
        let count = c.count(tab);
        let start = self.first.get();
        if count == 0 {
            let empty = match tab {
                Tab::Todo if self.edit.is_invalid() => "无法读取待办文件",
                Tab::Todo => "输入待办，按回车添加",
                Tab::Clipboard if c.clips.borrow().active().is_none() => "监听失败，请重新应用设置",
                Tab::Clipboard => "复制文本后，历史会显示在这里",
            };
            text(&mut surface, rect(22., top, w - 44., row), empty, DIM)?;
        }
        for (slot, i) in (start..count).take(page).enumerate() {
            let y = top + slot as f32 * row;
            let cy = y + row / 2.;
            let hovered = matches!(hot, Hit::Item(n) | Hit::Pin(n) | Hit::Delete(n) if n == i);
            if hovered {
                surface.fill_rounded_rect(rect(10., y + 1., w - 20., row - 2.), 8. * s, PANEL, 1.);
            }
            if tab == Tab::Todo {
                let Some((title, done)) = c.todos.borrow().as_ref().and_then(|list| list.items().get(i))
                    .map(|item| (preview(&item.text), item.done)) else { break };
                surface.fill_circle(28. * s, cy * s, 8. * s, if done { ACCENT } else { DIM }, 1.);
                if done {
                    text(&mut surface, rect(23., y, 16., row), "✓", BG)?;
                } else {
                    surface.fill_circle(28. * s, cy * s, 6.5 * s, if hovered { PANEL } else { BG }, 1.);
                }
                let r = rect(46., y, w - 94., row);
                text(&mut surface, r, &title, if done { DIM } else { FG })?;
                if done {
                    let units: Vec<_> = title.encode_utf16().collect();
                    let line = self.write.CreateTextLayout(&units, &self.text, r.right - r.left, r.bottom - r.top)?;
                    let mut metrics = DWRITE_TEXT_METRICS::default();
                    line.GetMetrics(&mut metrics)?;
                    surface.fill_rounded_rect(rect(46., cy, metrics.width.min(r.right - r.left) / s, 1. / s), 0., DIM, 1.);
                }
            } else {
                let Some((title, pinned)) = c.clips.borrow().items().get(i)
                    .map(|clip| (preview(&clip.text), clip.pinned)) else { break };
                label(&mut surface, rect(20., y + 5., w - 116., 36.), &title, FG, &self.preview)?;
                let pin = if pinned && hot == Hit::Pin(i) { "取消" } else if pinned { "已置顶" } else { "置顶" };
                text(&mut surface, rect(w - 89., y, 45., row), pin, if pinned { ACCENT } else { color(Hit::Pin(i)) })?;
            }
            if hovered || tab == Tab::Clipboard {
                text(&mut surface, rect(w - 34., y, 20., row), "×", if hot == Hit::Delete(i) { RED } else { DIM })?;
            }
        }
        if count > page {
            let height = page as f32 * row;
            let thumb = (height * page as f32 / count as f32).max(12.);
            let y = top + (height - thumb) * start as f32 / (count - page) as f32;
            surface.fill_rounded_rect(rect(w - 7., y, 3., thumb), 1.5 * s, DIM, 0.6);
        }
        let footer = h - FOOT;
        surface.fill_rounded_rect(rect(16., footer, w - 32., 1. / s), 0., LINE, 1.);
        let count_label = if tab == Tab::Todo { format!("{count} 项") } else { format!("{count} 条 · 保留置顶") };
        let status = self.status.get();
        text(&mut surface, rect(20., footer, w - 130., FOOT), status.unwrap_or(&count_label),
            match status { Some("已复制") => ACCENT, Some(_) => RED, None => DIM })?;
        text(&mut surface, rect(w - 86., footer, 76., FOOT),
            if tab == Tab::Todo { "清除已完成" } else { "清空历史" }, color(Hit::Clear))?;
        BitBlt(dc, 0, 0, size.cx, size.cy, dib.dc, 0, 0, SRCCOPY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawer_tracks_card_width_and_prefers_below_unless_near_bottom() {
        let work = RECT { left: 0, top: 0, right: 1600, bottom: 1080 };
        for top in [0, 500, 940] {
            let card = RECT { left: 500, top, right: 836, bottom: top + 140 };
            let Some((p, layout)) = placement(card, work, 96) else { panic!("missing drawer") };
            assert_eq!((p.x, p.x + layout.size.cx), (card.left, card.right));
            assert_eq!(layout.size.cy, 348);
            if top == 940 {
                assert_eq!(p.y + layout.size.cy, card.top - 6);
            } else {
                assert_eq!(p.y, card.bottom + 6);
            }
        }
    }

    #[test]
    fn drawer_clips_to_larger_gap_or_stays_closed() {
        let work = RECT { left: 0, top: 0, right: 1200, bottom: 400 };
        for (top, y) in [(100, 246), (160, 0)] {
            let card = RECT { left: 400, top, right: 736, bottom: top + 140 };
            let Some((p, layout)) = placement(card, work, 96) else { panic!("missing drawer") };
            assert_eq!((p.y, layout.size.cy), (y, 154));
        }
        let card = RECT { left: 400, top: 6, right: 736, bottom: 394 };
        assert!(placement(card, work, 96).is_none());
    }

    #[test]
    fn placement_respects_negative_screen_coordinates_and_the_card() {
        let work = RECT { left: -1920, top: -80, right: 0, bottom: 860 };
        for dpi in [96, 120, 144, 192] {
            for top in [-80, 300, 720] {
                let card = RECT { left: -350, top, right: -10, bottom: top + 140 };
                let Some((p, layout)) = placement(card, work, dpi) else { panic!("missing drawer") };
                let (r, b) = (p.x + layout.size.cx, p.y + layout.size.cy);
                assert!(p.x >= work.left && p.y >= work.top && r <= work.right && b <= work.bottom);
                assert!(b <= card.top - 6 || p.y >= card.bottom + 6);
                assert!(layout.rows(Tab::Todo).2 >= 1 && layout.rows(Tab::Clipboard).2 >= 1);
            }
        }
    }

    #[test]
    fn tabs_and_rows_only_hit_visible_actions() {
        let l = Layout { size: SIZE { cx: 340, cy: 348 }, scale: 1. };
        let hit = |tab, both, pt| l.hit(tab, both, 3, 5, pt);
        assert_eq!(hit(Tab::Todo, false, (95, 22)), Hit::None);
        assert_eq!(hit(Tab::Todo, true, (95, 22)), Hit::Tab(Tab::Clipboard));
        assert_eq!(hit(Tab::Todo, true, (30, 70)), Hit::None);
        assert_eq!(hit(Tab::Todo, true, (30, 125)), Hit::Item(4));
        assert_eq!(hit(Tab::Clipboard, true, (258, 55)), Hit::Pin(3));
        assert_eq!(hit(Tab::Clipboard, true, (306, 55)), Hit::Delete(3));
        assert_eq!(hit(Tab::Clipboard, true, (306, 155)), Hit::None);
        assert_eq!(hit(Tab::Clipboard, true, (280, 318)), Hit::Clear);
    }

    #[test]
    fn preview_is_bounded_on_scalar_boundaries() {
        assert_eq!(preview("甲\n乙\t日"), "甲 乙 日");
        assert_eq!(preview(&"🌸".repeat(400)), "🌸".repeat(160));
    }
}
