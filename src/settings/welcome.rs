//! Modeless first-run guide: native controls for input, shared settings canvas for pixels.
use super::*;
use widgets::ButtonTone;
use crate::win32::{track_mouse_leave, WM_MOUSELEAVE_MSG};
use windows::Win32::System::SystemServices::SS_NOPREFIX;

const TITLE: &str = "欢迎使用 Cattleya";
const DRAW_WELCOME: u32 = WM_APP + 41;
const START: u16 = IDOK.0 as u16;
const SETTINGS: u16 = 100;
const CLOSE: u16 = 101;
const BOUNDS: Box2 = Box2 { x: 0., y: 0., w: 448., h: 276. };
const GROUPS: [(&str, [&str; 2]); 2] = [
    ("桌面小卡片", ["点卡片空白处看详情，拖动空白处可移动卡片。", "收起后，悬停或单击可展开。"]),
    ("从托盘打开设置", ["双击任务栏通知区域的 Cattleya 图标。", "找不到图标时，先展开任务栏的隐藏图标。"]),
];
const ACTIONS: [(u16, &str, ButtonTone); 3] = [
    (START, "开始使用", ButtonTone::Primary),
    (SETTINGS, "打开设置", ButtonTone::Secondary),
    (CLOSE, "关闭", ButtonTone::Ghost),
];

type Visual = [(bool, bool, bool); ACTIONS.len()];

thread_local! {
    static DIALOG: Cell<Option<HWND>> = const { Cell::new(None) };
    static HOVER: Cell<Option<HWND>> = const { Cell::new(None) };
    static FRAME: RefCell<Option<Frame>> = const { RefCell::new(None) };
}

fn action_bounds(id: u16) -> Box2 {
    let footer_y = BOUNDS.h - FOOTER_HEIGHT + 12.;
    match id {
        START => area(324., footer_y, 100., 32.),
        SETTINGS => area(216., footer_y, 100., 32.),
        _ => area(BOUNDS.w - 40., 8., 28., 28.),
    }
}

fn group_bounds(index: usize) -> (Box2, Box2) {
    let y = 62. + 76. * index as f32;
    (area(74., y + 6., 338., 24.), area(74., y + 30., 338., 40.))
}

struct Frame {
    canvas: Canvas,
    dib: Dib,
    last: Option<Visual>,
}

impl Frame {
    unsafe fn new(scale: f32) -> Result<Self> {
        let size = SIZE { cx: (BOUNDS.w * scale).round() as i32, cy: (BOUNDS.h * scale).round() as i32 };
        Ok(Self { canvas: scene::window_canvas(scale, false)?, dib: Dib::new(size)?, last: None })
    }

    unsafe fn paint(&mut self, hwnd: HWND, at: Option<&POINT>) -> Result<()> {
        let focus = GetFocus();
        let visual = ACTIONS.map(|(id, _, _)| {
            let child = GetDlgItem(hwnd, id.into()).ok();
            let hovered = child.is_some() && child == HOVER.get();
            let pressed = child.is_some_and(|button| (SendMessageW(button, BM_GETSTATE, WPARAM(0), LPARAM(0)).0 as u32 & BST_PUSHED) != 0);
            (hovered, pressed, child == Some(focus))
        });
        if at.is_none() && self.last == Some(visual) { return Ok(()); }
        scene::paint_window(&mut self.dib, &mut self.canvas, BOUNDS, |surf, g| {
            let p = widgets::PALETTE;
            scene::window_title(surf, g, BOUNDS.w, "Cattleya  欢迎");
            for (index, &(title, description)) in GROUPS.iter().enumerate() {
                let (heading, lines) = group_bounds(index);
                let tile = area(24., heading.y + 2., 34., 34.);
                g.fill(surf, tile, 8., p.focus, 0.10);
                g.stroke(surf, tile, 8., p.focus, 0.18);
                g.text(surf, tile, ["01", "02"][index], 4, CENTER, p.focus, 1.);
                g.text(surf, heading, title, 2, LEFT, p.fg, 1.);
                for (row, line) in description.into_iter().enumerate() {
                    g.text(surf, area(lines.x, lines.y + row as f32 * 20., lines.w, 20.), line, 0, LEFT, p.label, 1.);
                }
            }
            g.fill(surf, area(74., 135., 338., 1. / g.s), 0., p.line, 0.75);
            scene::window_footer(surf, g, BOUNDS);
            for ((id, title, tone), (hover, press, focus)) in ACTIONS.into_iter().zip(visual) {
                let close = id == CLOSE;
                widgets::paint_button(g, surf, action_bounds(id), if close { "\u{E711}" } else { title }, tone, close, (flag(hover), flag(press), flag(focus)));
            }
            Ok(())
        })?;
        self.dib.publish(hwnd, 255, at)?;
        self.last = Some(visual);
        Ok(())
    }
}

fn template() -> Vec<u32> {
    let style = WS_POPUP.0 | WS_SYSMENU.0 | DS_CENTER as u32;
    let mut words = vec![1, 0xffff, 0, 0, 0, (WS_EX_LAYERED.0 >> 16) as u16,
        style as u16, (style >> 16) as u16, 7, 0, 0, 236, 148, 0, 0];
    words.extend(TITLE.encode_utf16().chain([0]));
    let mut item = |id, class, style: u32, label: &str| {
        if words.len() % 2 != 0 { words.push(0); }
        words.extend([0, 0, 0, 0, style as u16, (style >> 16) as u16, 0, 0, 1, 1, id, 0, 0xffff, class]);
        words.extend(label.encode_utf16().chain([0, 0]));
    };
    let child = WS_CHILD.0 | WS_VISIBLE.0;
    for (i, &(title, body)) in GROUPS.iter().enumerate() {
        let id = 200 + i as u16 * 2;
        item(id, 0x82, child | SS_NOPREFIX.0, title);
        item(id + 1, 0x82, child | SS_NOPREFIX.0, &body.join("\r\n"));
    }
    for (id, title, _) in ACTIONS {
        let tab = if id == CLOSE { 0 } else { WS_TABSTOP.0 };
        let kind = if id == START { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
        item(id, 0x80, child | tab | (kind | BS_NOTIFY) as u32, title);
    }
    // Both the template and its variable-length control records require DWORD alignment.
    words.chunks(2).map(|p| u32::from(p[0]) | (u32::from(*p.get(1).unwrap_or(&0)) << 16)).collect()
}

unsafe fn place_controls(hwnd: HWND, scale: f32) -> Result<()> {
    let place = |id: u16, r: Box2| -> Result<()> {
        let r = r.physical(scale);
        SetWindowPos(GetDlgItem(hwnd, id.into())?, None, r.left.round() as i32, r.top.round() as i32,
            (r.right.round() - r.left.round()) as i32, (r.bottom.round() - r.top.round()) as i32,
            SWP_NOACTIVATE | SWP_NOZORDER)
    };
    for i in 0..GROUPS.len() {
        let id = 200 + i as u16 * 2;
        let (heading, body) = group_bounds(i);
        place(id, heading)?;
        place(id + 1, body)?;
    }
    for (id, _, _) in ACTIONS { place(id, action_bounds(id))?; }
    Ok(())
}

unsafe fn rebuild(hwnd: HWND, scale: f32, suggested: Option<&RECT>) -> Result<()> {
    let mut frame = Frame::new(scale)?;
    let at = if let Some(r) = suggested {
        POINT { x: r.left, y: r.top }
    } else {
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info).as_bool() {
            return Err(Error::from_win32());
        }
        let r = info.rcWork;
        POINT { x: r.left + ((r.right - r.left - frame.dib.size.cx) / 2).max(0),
                y: r.top + ((r.bottom - r.top - frame.dib.size.cy) / 2).max(0) }
    };
    place_controls(hwnd, scale)?;
    frame.paint(hwnd, Some(&at))?;
    FRAME.replace(Some(frame));
    Ok(())
}

pub(crate) unsafe fn open(main: HWND) -> Result<()> {
    let template = template();
    let instance = HINSTANCE::from(GetModuleHandleW(None)?);
    let hwnd = CreateDialogIndirectParamW(instance, template.as_ptr().cast(), main, Some(dialog_proc), LPARAM(0))?;
    DIALOG.set(Some(hwnd));
    if let Err(err) = rebuild(hwnd, (GetDpiForWindow(hwnd).max(96) as f32) / 96., None) {
        crate::warn("close welcome", DestroyWindow(hwnd));
        return Err(err);
    }
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = PostMessageW(hwnd, DRAW_WELCOME, WPARAM(0), LPARAM(0));
    Ok(())
}

pub(crate) unsafe fn is_dialog_message(msg: &MSG) -> bool {
    let Some(hwnd) = DIALOG.get() else { return false; };
    let child = msg.hwnd != hwnd && IsChild(hwnd, msg.hwnd).as_bool();
    if msg.hwnd != hwnd && !child { return false; }
    let previous = HOVER.get();
    if msg.message == WM_MOUSEMOVE {
        let id = if child { GetDlgCtrlID(msg.hwnd) as u16 } else { 0 };
        let now = ACTIONS.iter().any(|(action, _, _)| *action == id).then_some(msg.hwnd);
        if now != previous {
            HOVER.set(now);
            if let Some(button) = now { track_mouse_leave(button); }
        }
    } else if msg.message == WM_MOUSELEAVE_MSG && previous == Some(msg.hwnd) {
        HOVER.set(None);
    }
    if HOVER.get() != previous || (child && matches!(msg.message, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_KEYDOWN | WM_KEYUP)) {
        let _ = PostMessageW(hwnd, DRAW_WELCOME, WPARAM(0), LPARAM(0));
    }
    IsDialogMessageW(hwnd, msg).as_bool()
}

unsafe extern "system" fn dialog_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    match msg {
        WM_INITDIALOG => return 1,
        WM_COMMAND => {
            let id = w.0 as u16;
            let code = (w.0 >> 16) as u32;
            if code == BN_SETFOCUS || code == BN_KILLFOCUS {
                let _ = PostMessageW(hwnd, DRAW_WELCOME, WPARAM(0), LPARAM(0));
            } else if code == BN_CLICKED && (id == START || id == SETTINGS || id == CLOSE || id == IDCANCEL.0 as u16) {
                let owner = GetWindow(hwnd, GW_OWNER);
                let closed = DestroyWindow(hwnd);
                if id == SETTINGS && closed.is_ok() {
                    crate::warn("open settings from welcome", owner.and_then(|main| super::open(main)));
                }
                crate::warn("close welcome", closed);
            } else { return 0; }
        }
        WM_DPICHANGED if DIALOG.get() == Some(hwnd) => {
            let scale = (w.0 as u16).max(96) as f32 / 96.;
            crate::warn("welcome DPI", rebuild(hwnd, scale, (l.0 as *const RECT).as_ref()));
        }
        DRAW_WELCOME => FRAME.with(|slot| {
            if let Some(frame) = slot.borrow_mut().as_mut() {
                crate::warn("draw welcome", frame.paint(hwnd, None));
            }
        }),
        WM_NCHITTEST => {
            let (x, y) = mouse_xy(l);
            let mut p = POINT { x, y };
            if ScreenToClient(hwnd, &mut p).as_bool() {
                let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.;
                if p.x >= 0 && p.y >= 0 && (p.x as f32) < action_bounds(CLOSE).x * scale && (p.y as f32) < TITLE_HEIGHT * scale {
                    SetWindowLongPtrW(hwnd, WINDOW_LONG_PTR_INDEX(DWLP_MSGRESULT as i32), HTCAPTION as isize);
                    return 1;
                }
            }
            return 0;
        }
        WM_CLOSE => crate::warn("close welcome", DestroyWindow(hwnd)),
        WM_NCDESTROY => {
            if DIALOG.get() == Some(hwnd) {
                DIALOG.set(None);
                HOVER.set(None);
                FRAME.replace(None);
            }
            return 0;
        }
        _ => return 0,
    }
    1
}
