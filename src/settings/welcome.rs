//! Modeless feature tour. The dialog owns input; the settings canvas owns pixels.
use super::*;
use widgets::ButtonTone;
use crate::win32::{track_mouse_leave, WM_MOUSELEAVE_MSG};
use windows::Win32::System::SystemServices::SS_NOPREFIX;

const TITLE: &str = "欢迎使用 Cattleya";
const DRAW_WELCOME: u32 = WM_APP + 41;
const NEXT: u16 = IDOK.0 as u16;
const SHORTCUT: u16 = 100;
const CLOSE: u16 = 101;
const BACK: u16 = 102;
const HEADING: u16 = 200;
const SUBTITLE: u16 = 201;
const TOP_LABEL: u16 = 202;
const TOP_BODY: u16 = 203;
const BOTTOM_LABEL: u16 = 204;
const BOTTOM_BODY: u16 = 205;
const COUNTER: u16 = 206;
const TEXTS: [u16; 6] = [HEADING, SUBTITLE, TOP_LABEL, TOP_BODY, BOTTOM_LABEL, BOTTOM_BODY];
const ACTIONS: [u16; 4] = [NEXT, BACK, SHORTCUT, CLOSE];
const BOUNDS: Box2 = Box2 { x: 0., y: 0., w: 512., h: 416. };
const ART: &[u8] = include_bytes!("../../assets/welcome-tour.png");
const ART_HEIGHT: f32 = 624.;
const TITLE_FONT: usize = 7;

// Native STATIC controls and the painted text consume the same strings, in TEXTS order.
const SLIDES: &[[&str; TEXTS.len()]] = &[
    ["欢迎使用 Cattleya", "在播放器里放首歌，试试桌面卡片。",
        "操作桌面卡片", "卡片收起后，悬停或单击就能展开。\r\n点空白处看详情，按住空白处拖动卡片。",
        "从托盘打开设置", "双击任务栏右侧的兰花图标。\r\n没看到兰花？点 ∧ 查看隐藏的图标。"],
    ["停靠与展开", "把音乐放在顺手的位置。",
        "贴在屏幕边缘", "在「设置 → 停靠」选择顶部或任务栏灵动岛。\r\n也可以选左侧或右侧的吸边 Mini。",
        "自由移动", "选择「自由悬浮」，按住空白处拖动。\r\n不想自动贴边？关闭「边缘吸附」。"],
    ["播放与歌词", "听到喜欢的一句，抬眼就能看见。",
        "在卡片上切歌", "用中间的按钮暂停或继续，两边的按钮切歌。\r\n播放器支持时，还能拖动进度条。",
        "让歌词跟着唱", "在「设置 → 交互」开启「同步歌词」并应用。\r\n有歌词时，灵动岛会显示当前这一句。"],
    ["暂存架", "把文件、链接或文字暂时放在这里。",
        "先放进来", "点卡片顶部的「暂存架」标签，拖入文件。\r\n也可以在快捷卡片上滚动滚轮切换标签。",
        "再拖出去", "把条目拖到接收它的窗口。\r\n拖出时按住 Ctrl，暂存架里会保留这一项。"],
    ["待办清单", "想起来就写下，做完就勾掉。",
        "记一件事", "在「设置 → 交互」开启「待办清单」并应用。\r\n进入待办详情，点「添加待办」。",
        "保存与完成", "输入后按 Enter 保存，按 Esc 取消。\r\n完成后，点事项左边的方框。"],
    ["剪贴板历史", "找回刚刚复制的文字和图片。",
        "只从开启后记录", "在「设置 → 交互」开启「剪贴板历史」。\r\n点「应用」后开始记录，退出程序就清空。",
        "在鼠标旁打开", "再开启「Win+V 鼠标旁弹出」并应用。\r\n按 Win+V 打开面板，点条目尝试粘贴。"],
    ["你的 Cattleya", "选个喜欢的样子，就可以开始了。",
        "换个配色", "在「设置 → 外观」选主题和卡片样式。\r\n看好效果后，点「应用」或「保存」。",
        "以后想再看一遍？", "右键单击任务栏里的兰花图标。\r\n选择「功能引导」，随时回来翻看。"],
];
const LAST: usize = SLIDES.len() - 1;

type Visual = [(bool, bool, bool); ACTIONS.len()];

thread_local! {
    static DIALOG: Cell<Option<HWND>> = const { Cell::new(None) };
    static HOVER: Cell<Option<HWND>> = const { Cell::new(None) };
    // A new DPI replaces the raster frame, not the user's place in the tour.
    static TOUR_PAGE: Cell<usize> = const { Cell::new(0) };
    static FRAME: RefCell<Option<Frame>> = const { RefCell::new(None) };
}

fn bounds(id: u16, page: usize) -> Box2 {
    match id {
        HEADING => area(32., 40., 258., 40.),
        SUBTITLE => area(32., 84., 264., 24.),
        TOP_LABEL => area(192., 168., 288., 24.),
        TOP_BODY => area(192., 192., 288., 40.),
        BOTTOM_LABEL => area(192., 250., 288., 24.),
        BOTTOM_BODY => area(192., 274., 288., 40.),
        COUNTER => area(212., 322., 88., 20.),
        NEXT if page == 0 => area(192., 352., 288., 40.),
        NEXT => area(320., 352., 160., 40.),
        BACK => area(192., 352., 116., 40.),
        SHORTCUT => area(32., 352., 136., 40.),
        CLOSE => area(472., 8., 28., 28.),
        _ => unreachable!(),
    }
}

fn action(page: usize, id: u16) -> (&'static str, ButtonTone) {
    match id {
        NEXT => (if page == LAST { "开始使用" } else { "下一步" }, ButtonTone::Primary),
        BACK => ("上一步", ButtonTone::Secondary),
        SHORTCUT if page == LAST => ("打开设置", ButtonTone::Secondary),
        SHORTCUT => ("跳过", ButtonTone::Ghost),
        CLOSE => ("关闭", ButtonTone::Ghost),
        _ => unreachable!(),
    }
}

fn counter(page: usize) -> String { format!("{} / {}", page + 1, SLIDES.len()) }

#[derive(Debug, PartialEq, Eq)]
enum Transition { Page(usize), Dismiss, Settings, Ignore }

fn transition(page: usize, id: u16) -> Transition {
    match id {
        NEXT if page < LAST => Transition::Page(page + 1),
        BACK if page > 0 => Transition::Page(page - 1),
        SHORTCUT if page == LAST => Transition::Settings,
        NEXT | SHORTCUT | CLOSE => Transition::Dismiss,
        _ if id == IDCANCEL.0 as u16 => Transition::Dismiss,
        _ => Transition::Ignore,
    }
}

struct Frame {
    canvas: Canvas,
    dib: Dib,
    art: Option<crate::render::Image>,
    last: Option<(usize, Visual)>,
}

impl Frame {
    unsafe fn new(scale: f32) -> Result<Self> {
        let size = SIZE { cx: (BOUNDS.w * scale).round() as i32, cy: (BOUNDS.h * scale).round() as i32 };
        let limit = (ART_HEIGHT * scale).round() as u32;
        let art = match crate::render::Image::from_embedded_png(ART, limit) {
            Ok(image) => Some(image),
            Err(err) => {
                crate::log(format_args!("WARN welcome artwork: {err}"));
                None
            }
        };
        Ok(Self { canvas: scene::window_canvas(scale, false)?, dib: Dib::new(size)?, art, last: None })
    }

    unsafe fn paint(&mut self, hwnd: HWND, at: Option<&POINT>) -> Result<()> {
        let page = TOUR_PAGE.get();
        let focus = GetFocus();
        let visual = ACTIONS.map(|id| {
            let child = GetDlgItem(hwnd, id.into()).ok();
            let hovered = child.is_some() && child == HOVER.get();
            let pressed = child.is_some_and(|button| (SendMessageW(button, BM_GETSTATE, WPARAM(0), LPARAM(0)).0 as u32 & BST_PUSHED) != 0);
            (hovered, pressed, child == Some(focus))
        });
        if at.is_none() && self.last == Some((page, visual)) { return Ok(()); }
        let art = self.art.as_ref();
        scene::paint_window(&mut self.dib, &mut self.canvas, BOUNDS, |surf, g| {
            let p = widgets::PALETTE;
            if let Some(img) = art { paint_art(surf, img, page, g.s); }
            for (id, text) in TEXTS.into_iter().zip(SLIDES[page]) {
                let r = bounds(id, page);
                match id {
                    HEADING => g.text(surf, r, text, TITLE_FONT, LEFT, WHITE, 1.),
                    SUBTITLE => g.text(surf, r, text, 0, LEFT, 0xE0DBED, 1.),
                    TOP_LABEL | BOTTOM_LABEL => g.text(surf, r, text, 2, LEFT, p.fg, 1.),
                    _ => {
                        for (i, line) in text.lines().enumerate() {
                            g.text(surf, area(r.x, r.y + 20. * i as f32, r.w, 20.), line, 0, LEFT, p.label, 1.);
                        }
                    }
                }
            }
            let mut x = (BOUNDS.w - (LAST as f32 * 12. + 16.)) / 2.;
            for i in 0..SLIDES.len() {
                let (w, color, alpha) = if i == page { (16., 0xD4B6FA, 1.) } else { (5., p.track, 0.6) };
                g.fill(surf, area(x, 330., w, 5.), 2.5, color, alpha);
                x += w + 7.;
            }
            for (id, (hover, press, focus)) in ACTIONS.into_iter().zip(visual) {
                if id == BACK && page == 0 { continue; }
                let (title, tone) = action(page, id);
                let close = id == CLOSE;
                let r = bounds(id, page);
                if close { g.fill(surf, r, 8., 0x100C20, 0.26); }
                widgets::paint_button(g, surf, r, if close { "\u{E711}" } else { title }, tone, close, (flag(hover), flag(press), flag(focus)));
            }
            Ok(())
        })?;
        self.dib.publish(hwnd, 255, at)?;
        self.last = Some((page, visual));
        Ok(())
    }
}

// The 2x sheet has a full-width sky followed by three columns of 160 × 160 examples.
// Clip the destination, not the source: blit_cover maps the complete image onto its bounds.
fn paint_art(surf: &mut Surface<'_>, img: &crate::render::Image, page: usize, scale: f32) {
    let sheet = area(0., 0., BOUNDS.w, ART_HEIGHT);
    surf.set_clip(area(0., 0., BOUNDS.w, 144.).physical(scale));
    surf.blit_cover(img, sheet.physical(scale), 0., 1.);
    let x = 20. - (page % 3) as f32 * 160.;
    let y = 16. - (page / 3) as f32 * 160.;
    surf.set_clip(area(20., 160., 160., 160.).physical(scale));
    surf.blit_cover(img, sheet.offset(x, y).physical(scale), 0., 1.);
    surf.set_clip(BOUNDS.physical(scale));
}

fn template() -> Vec<u32> {
    let style = WS_POPUP.0 | WS_SYSMENU.0 | DS_CENTER as u32;
    let count = (TEXTS.len() + 1 + ACTIONS.len()) as u16;
    let mut words = vec![1, 0xffff, 0, 0, 0, (WS_EX_LAYERED.0 >> 16) as u16,
        style as u16, (style >> 16) as u16, count, 0, 0, 236, 148, 0, 0];
    words.extend(TITLE.encode_utf16().chain([0]));
    let mut item = |id, class, style: u32, label: &str| {
        if words.len() % 2 != 0 { words.push(0); }
        words.extend([0, 0, 0, 0, style as u16, (style >> 16) as u16, 0, 0, 1, 1, id, 0, 0xffff, class]);
        words.extend(label.encode_utf16().chain([0, 0]));
    };
    let child = WS_CHILD.0 | WS_VISIBLE.0;
    let label = child | SS_NOPREFIX.0;
    for (id, text) in TEXTS.into_iter().zip(SLIDES[0]) {
        item(id, 0x82, label, text);
    }
    item(COUNTER, 0x82, label, &counter(0));
    for id in ACTIONS {
        let tab = if id == CLOSE { 0 } else { WS_TABSTOP.0 };
        let kind = if id == NEXT { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
        let visible = if id == BACK { WS_CHILD.0 } else { child };
        item(id, 0x80, visible | tab | (kind | BS_NOTIFY) as u32, action(0, id).0);
    }
    // Both the template and its variable-length control records require DWORD alignment.
    words.chunks(2).map(|p| u32::from(p[0]) | (u32::from(*p.get(1).unwrap_or(&0)) << 16)).collect()
}

unsafe fn place(hwnd: HWND, id: u16, page: usize, scale: f32) -> Result<()> {
    let r = bounds(id, page).physical(scale);
    SetWindowPos(GetDlgItem(hwnd, id.into())?, None, r.left as i32, r.top as i32,
        (r.right - r.left) as i32, (r.bottom - r.top) as i32, SWP_NOACTIVATE | SWP_NOZORDER)
}

unsafe fn turn(hwnd: HWND, page: usize) -> Result<()> {
    let set = |id: u16, text: &str| SetWindowTextW(GetDlgItem(hwnd, id.into())?, &HSTRING::from(text));
    for (id, text) in TEXTS.into_iter().zip(SLIDES[page]) { set(id, text)?; }
    set(COUNTER, &counter(page))?;
    set(NEXT, action(page, NEXT).0)?;
    set(SHORTCUT, action(page, SHORTCUT).0)?;
    if (page == 0) != (TOUR_PAGE.get() == 0) {
        place(hwnd, NEXT, page, GetDpiForWindow(hwnd).max(96) as f32 / 96.)?;
    }
    let back = GetDlgItem(hwnd, BACK.into())?;
    let next = GetDlgItem(hwnd, NEXT.into())?;
    TOUR_PAGE.set(page);
    HOVER.set(None);
    let _ = SetFocus(next);
    let _ = ShowWindow(back, if page == 0 { SW_HIDE } else { SW_SHOWNOACTIVATE });
    PostMessageW(hwnd, DRAW_WELCOME, WPARAM(0), LPARAM(0))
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
    for id in TEXTS.into_iter().chain([COUNTER]).chain(ACTIONS) {
        place(hwnd, id, TOUR_PAGE.get(), scale)?;
    }
    frame.paint(hwnd, Some(&at))?;
    FRAME.replace(Some(frame));
    Ok(())
}

pub(crate) unsafe fn open(main: HWND) -> Result<()> {
    if let Some(hwnd) = DIALOG.get() {
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = SetForegroundWindow(hwnd);
        return Ok(());
    }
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
    if msg.message == WM_KEYDOWN {
        let page = TOUR_PAGE.get();
        let key = VIRTUAL_KEY(msg.wParam.0 as u16);
        if key == VK_LEFT || key == VK_RIGHT {
            let target = if key == VK_LEFT { page.saturating_sub(1) } else { (page + 1).min(LAST) };
            if target != page { crate::warn("turn welcome", turn(hwnd, target)); }
            return true;
        }
        if key == VK_RETURN && msg.lParam.0 & (1 << 30) != 0 { return true; }
    }
    let previous = HOVER.get();
    if msg.message == WM_MOUSEMOVE {
        let id = if child { GetDlgCtrlID(msg.hwnd) as u16 } else { 0 };
        let now = ACTIONS.contains(&id).then_some(msg.hwnd);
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
            } else if code == BN_CLICKED {
                let step = transition(TOUR_PAGE.get(), id);
                match step {
                    Transition::Page(page) => crate::warn("turn welcome", turn(hwnd, page)),
                    Transition::Dismiss | Transition::Settings => {
                        let owner = GetWindow(hwnd, GW_OWNER);
                        let closed = DestroyWindow(hwnd);
                        if step == Transition::Settings && closed.is_ok() {
                            crate::warn("open settings from welcome", owner.and_then(|main| super::open(main)));
                        }
                        crate::warn("close welcome", closed);
                    }
                    Transition::Ignore => return 0,
                }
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
                if p.x >= 0 && p.y >= 0 && (p.x as f32) < bounds(CLOSE, TOUR_PAGE.get()).x * scale && (p.y as f32) < TITLE_HEIGHT * scale {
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
                TOUR_PAGE.set(0);
                FRAME.replace(None);
            }
            return 0;
        }
        _ => return 0,
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tour_backtracks_and_only_offers_settings_on_the_last_page() {
        assert_eq!(transition(0, BACK), Transition::Ignore);
        for page in 0..LAST {
            assert_eq!(transition(page, NEXT), Transition::Page(page + 1));
            assert_eq!(transition(page + 1, BACK), Transition::Page(page));
            assert_eq!(transition(page, SHORTCUT), Transition::Dismiss);
            assert_eq!(action(page, SHORTCUT).0, "跳过");
        }
        assert_eq!(transition(LAST, NEXT), Transition::Dismiss);
        assert_eq!(transition(LAST, SHORTCUT), Transition::Settings);
        assert_eq!(action(LAST, NEXT).0, "开始使用");
        assert_eq!(action(LAST, SHORTCUT).0, "打开设置");
        for page in 0..=LAST {
            assert_eq!(transition(page, CLOSE), Transition::Dismiss);
            assert_eq!(transition(page, IDCANCEL.0 as u16), Transition::Dismiss);
        }
    }

    #[test]
    fn tour_controls_are_separate_inside_the_window_at_each_dpi() {
        let controls: Vec<_> = TEXTS.into_iter().chain([COUNTER]).chain(ACTIONS).collect();
        assert_eq!(template()[4] as u16 as usize, controls.len());
        for scale in [1., 1.25, 1.5, 2.] {
            let window = BOUNDS.physical(scale);
            for page in 0..=LAST {
                let shown: Vec<_> = controls.iter().copied().filter(|&id| id != BACK || page != 0).collect();
                for (i, &id) in shown.iter().enumerate() {
                    let r = bounds(id, page).physical(scale);
                    assert!(r.left >= 0. && r.top >= 0. && r.right <= window.right && r.bottom <= window.bottom);
                    for &other in &shown[..i] {
                        let q = bounds(other, page).physical(scale);
                        assert!(r.right <= q.left || r.left >= q.right || r.bottom <= q.top || r.top >= q.bottom);
                    }
                }
            }
        }
    }

    #[test]
    fn tour_art_has_a_banner_and_two_illustrations_per_page() -> Result<()> {
        let image = unsafe { crate::render::Image::from_embedded_png(ART, 1248)? };
        assert_eq!((image.w, image.h), (1024, 1248));
        for page in 0..=LAST {
            let x = (page % 3) * 320;
            let y = 288 + (page / 3) * 320;
            for offset in [0, 160] {
                let ink = (y + offset..y + offset + 160).any(|row| {
                    let start = row * image.w as usize + x;
                    image.pixels[start..start + 320].iter().any(|pixel| pixel & 0xFF > 160)
                });
                assert!(ink, "missing illustration on page {}", page + 1);
            }
        }
        Ok(())
    }
}
