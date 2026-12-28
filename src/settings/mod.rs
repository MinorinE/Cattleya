mod input;
mod layout;
mod mail_page;
mod mail_view;
mod quota_page;
mod quota_view;
mod scene;
mod schema;
mod state;
mod widgets;
mod welcome;
pub(super) use welcome::{is_dialog_message as is_welcome_message, open as open_welcome};

use input::Edits;
use mail_page::Action as MailAction;
pub(crate) use mail_page::mail_updated;
use quota_page::Action as QuotaAction;
pub(super) use input::{is_dialog_message, sync_external};
use scene::{Canvas, Graphics, CENTER, LEFT};
use state::{Fade, Hit, Motion, Ui};
pub(crate) use state::media_for_card;

use crate::{
    config::{
        color, CardStyle, Config, CoverTransition, DockMode, FontPreset, FpsMode, MiniStyle, SpectrumStyle, SurfaceStyle, Theme,
        MAX_ARTIST_SIZE, MAX_CORNER_RADIUS, MAX_EDGE_SNAP_DISTANCE, MAX_HEIGHT, MAX_ISLAND_WIDTH,
        MAX_CARD_SCALE, MAX_ISLAND_SCALE, MAX_MINI_SCALE, MAX_TITLE_SIZE, MAX_WIDTH,
        MIN_ARTIST_SIZE, MIN_CORNER_RADIUS, MIN_EDGE_SNAP_DISTANCE, MIN_ISLAND_WIDTH,
        MIN_CARD_SCALE, MIN_ISLAND_SCALE, MIN_MINI_SCALE, MIN_SETTINGS_HEIGHT, MIN_SETTINGS_WIDTH,
        MIN_TITLE_SIZE,
    },
    render::{
        card_size_within_budget, rasterize_text, Dib, GlyphMask, RectF, Renderer,
        Spring, Surface,
    },
    win32::mouse_xy,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};
use windows::{
    core::{w, Error, Result, HSTRING, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::{DirectWrite::*, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::*,
            WindowsAndMessaging::*,
        },
    },
};

const CLASS: PCWSTR = w!("CattleyaSettingsClass");
const DRAW: u32 = WM_APP + 40;
const TIMER: usize = 1;
const WIN: u32 = widgets::PALETTE.bg;
const RAIL: u32 = widgets::PALETTE.panel;
const WHITE: u32 = widgets::PALETTE.hi;
const PAGES: [&str; 9] = ["外观", "停靠", "交互", "画布", "文字", "位置", "播放源", "额度配置", "邮箱配置"];
pub(crate) const QUOTA_PAGE: usize = 7;
pub(crate) const MAIL_PAGE: usize = 8;
const TITLE_HEIGHT: f32 = 44.;
const SIDEBAR_WIDTH: f32 = 176.;
const FOOTER_HEIGHT: f32 = 56.;
const DOCK_NAMES: [&str; DockMode::ALL.len()] = [
    "自由悬浮",
    "任务栏灵动岛",
    "左吸边 Mini",
    "右吸边 Mini",
    "顶部灵动岛",
    "极简条",
];
const STYLE_NAMES: &[&str] = &["横向卡片", "大封面主卡"];
const FPS_NAMES: &[&str] = &["自适应高刷", "显示器原生", "锁定 60", "锁定 30"];
fn mix(a: f32, b: f32, t: f32) -> f32 {
    if t <= 0. {
        a
    } else if t >= 1. {
        b
    } else {
        a + (b - a) * t
    }
}
fn flag(v: bool) -> f32 {
    if v {
        1.
    } else {
        0.
    }
}
#[derive(Clone, Copy, Default)]
struct Box2 {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}
fn area(x: f32, y: f32, w: f32, h: f32) -> Box2 {
    Box2 { x, y, w, h }
}
impl Box2 {
    fn offset(self, x: f32, y: f32) -> Self {
        area(self.x + x, self.y + y, self.w, self.h)
    }
    fn inset(self, d: f32) -> Self {
        area(self.x + d, self.y + d, self.w - 2. * d, self.h - 2. * d)
    }
    fn lerp(self, b: Self, t: f32) -> Self {
        area(
            mix(self.x, b.x, t),
            mix(self.y, b.y, t),
            mix(self.w, b.w, t),
            mix(self.h, b.h, t),
        )
    }
    fn physical(self, s: f32) -> RectF {
        RectF {
            left: (self.x * s).round(),
            top: (self.y * s).round(),
            right: ((self.x + self.w) * s).round(),
            bottom: ((self.y + self.h) * s).round(),
        }
    }
}
use schema::{Key, Key::*, Kind, Kind::*, Row, ROWS};
impl Key {
    fn field_note(self, c: &Config) -> Option<&'static str> {
        match self {
            CjkFamily => Some("填写已安装的字体名称，留空跟随系统。"),
            FavoriteHotkey => Some("与网易云音乐的全局快捷键保持一致，留空禁用。"),
            NeteaseCdpPort => Some("0 关闭，仅限本机端口 1024–65535。"),
            EnableQuota => Some("应用启用后可配置渠道。密钥由 Windows 加密，仅在刷新时使用。"),
            EnableMail => Some("应用启用后可配置邮箱账号（最多 8 个）。凭据由 Windows 加密保存，绝不写入 config.ini。"),
            MailNotifications => Some("需独立授权；仅从已识别邮箱应用的新 Windows 通知提取验证码，独立于普通提醒开关，不展示普通通知正文。"),
            EnableNotifications => Some("接收任务栏闪烁和本机 --notify 提醒，关闭即清空最近 30 条。"),
            NotificationsWpnDb => Some("只读当前用户新入库的系统通知。仅存内存，部分 Windows 版本不可用。"),
            NotificationsShowBody => Some("仅在展开页显示详情；关闭时不读取系统通知正文。"),
            EnableLyrics => Some("用歌曲 ID 查询 AMLL 和网易云，失败时向 LRCLIB 发送歌名、歌手和时长。"),
            KaraokeLyrics => Some(match crate::LYRICS.with(|slot| slot.borrow().as_ref().and_then(crate::lyrics::Lyrics::timed)) {
                Some(true) => "当前歌曲已获取逐字时间，开启后随播放进度高亮。",
                Some(false) => "当前歌曲仅有整句歌词，无法逐字高亮。",
                None => "有逐字时间时高亮，否则显示整句。",
            }),
            ClipboardWinV => Some("开启后用 Win+V 在鼠标旁打开剪贴板，关闭后由 Windows 处理。"),
            HotkeyClipboard => Some("此快捷键打开主卡。使用 Win+V 请开启上方的鼠标旁弹出开关。"),
            ClipboardLimit => Some("记录新复制的文本和图片。置顶不占条数，图片含置顶最多 5 张。关闭或退出即清空。"),
            Alpha if c.bg_alpha == 0 => Some("背景透明，文字带轻阴影，高光和描边保留。"),
            _ => None,
        }
    }

    fn segment_names(self) -> &'static [&'static str] {
        match self {
            ThemeKey => &Theme::LABELS,
            Material => &SurfaceStyle::LABELS,
            SpectrumLook => &SpectrumStyle::LABELS,
            FontKey => &FontPreset::LABELS,
            Dock => &DOCK_NAMES,
            Mini => &MiniStyle::LABELS,
            Transition => &CoverTransition::LABELS,
            Style => STYLE_NAMES,
            _ => FPS_NAMES,
        }
    }
}

thread_local! {
    static CLASS_INSTANCE:Cell<Option<HINSTANCE>>=const{Cell::new(None)};
    static PAGE:RefCell<Option<Rc<Page>>>=const{RefCell::new(None)};
}
pub(super) fn preview_page() -> Option<usize> {
    page().map(|p| p.ui.try_borrow().map_or(0, |ui| ui.page))
}

fn page() -> Option<Rc<Page>> {
    PAGE.with(|slot| slot.borrow().clone())
}
struct Page {
    dirty: Cell<bool>,
    hwnd: HWND,
    main: HWND,
    ui: RefCell<Ui>,
    graphics: RefCell<Graphics>,
    scale: Cell<f32>,
    edits: Edits,
    timer: Cell<u32>,
    resize_modal: Cell<bool>,
    refresh_hz: Cell<u32>,
    animation_at: Cell<Option<Instant>>,
    effect_at: Cell<Option<Instant>>,
    queued: Cell<bool>,
    programmatic: Cell<bool>,
    painting: Cell<bool>,
    shutting_down: Cell<bool>,
}
fn settings_placement(config: &Config, card: RECT, work: RECT, dpi: u32) -> (POINT, SIZE) {
    let px = |v: i32| (f64::from(v) * f64::from(dpi) / 96.).round() as i32;
    let size = Dib::fit_size(SIZE {
        cx: px(config.settings_w).min(work.right - work.left),
        cy: px(config.settings_h).min(work.bottom - work.top),
    }, px(MIN_SETTINGS_HEIGHT));
    let preferred = config.settings_x.zip(config.settings_y).map(|(x, y)| POINT {
        x: px(x),
        y: px(y),
    });
    (crate::interaction::settings_origin(card, work, size, dpi, preferred), size)
}

impl Page {
    unsafe fn request(&self) {
        self.dirty.set(true);
        // Input updates state immediately; an already scheduled animation frame can paint it.
        if !self.painting.get()
            && (self.animation_at.get().is_some_and(|at| at > Instant::now())
                || self.resize_modal.get() && self.timer.get() != 0)
        {
            return;
        }
        if !self.queued.replace(true) {
            if let Err(e) = PostMessageW(self.hwnd, DRAW, WPARAM(0), LPARAM(0)) {
                self.queued.set(false);
                crate::log(format_args!("WARN settings redraw: {e}"));
            }
        }
    }
    unsafe fn clock(&self, delay: u32) -> Result<()> {
        if delay != self.timer.get() {
            if delay != 0 {
                if SetTimer(self.hwnd, TIMER, delay, None) == 0 {
                    return Err(Error::from_win32());
                }
            } else {
                KillTimer(self.hwnd, TIMER)?;
            }
            self.timer.set(delay);
        }
        Ok(())
    }
    fn deadline(&self) -> Option<Instant> {
        self.animation_at.get().into_iter().chain(self.effect_at.get()).min()
    }

    unsafe fn sync_timer(&self) -> Result<()> {
        let delay = if self.resize_modal.get() || crate::frame::FALLBACK_TIMER.get() {
            self.deadline().map_or(0, |at| {
                at.saturating_duration_since(Instant::now())
                    .as_nanos().div_ceil(1_000_000).max(1) as u32
            })
        } else {
            0
        };
        self.clock(delay)
    }

    unsafe fn paint(&self) {
        if let Err(e) = self.frame(false) {
            crate::log(format_args!("WARN settings frame: {e}"));
            // A lost software target can be rebuilt without invalidating edits.
            let recovery = (|| -> Result<()> {
                self.rebuild_graphics(self.scale.get(), self.client_size()?)?;
                self.frame(false)
            })();
            if let Err(e) = recovery {
                crate::log(format_args!("WARN settings recovery: {e}"));
                crate::warn("close failed canvas", DestroyWindow(self.hwnd));
            }
        }
    }

    unsafe fn rebuild_graphics(&self, scale: f32, size: SIZE) -> Result<()> {
        *self.graphics.borrow_mut() = Graphics::new(scale, size)?;
        Ok(())
    }

    unsafe fn client_size(&self) -> Result<SIZE> {
        let mut r = RECT::default();
        GetClientRect(self.hwnd, &mut r)?;
        Ok(SIZE {
            cx: r.right.max(1),
            cy: r.bottom.max(1),
        })
    }
    unsafe fn frame(&self, first: bool) -> Result<()> {
        if self.painting.replace(true) {
            return Ok(());
        }
        self.queued.set(false);
        let result = (|| -> Result<(Option<Instant>, Option<Instant>, bool)> {
            let mut gfx = self.graphics.borrow_mut();
            let size = self.client_size()?;
            gfx.ensure_dib(size)?;
            self.ui.borrow_mut().bounds = area(
                0.,
                0.,
                size.cx as f32 / self.scale.get(),
                size.cy as f32 / self.scale.get(),
            );
            let (alpha, animation, pending, done, redrawn) = {
                let mut u = self.ui.borrow_mut();
                u.now = Instant::now();
                let redrawn = !gfx.has_frame || u.fade.is_none();
                if redrawn {
                    gfx.draw(&mut u)?;
                    self.dirty.set(false);
                }
                if first {
                    // Start the clock after the full-size first frame is ready.
                    u.now = Instant::now();
                    u.fade = Some(Fade { start: u.now, from: 0, to: 255 });
                }
                let alpha = u.fade.map_or(255, |f| f.alpha(u.now));
                let done = u.fade.is_some_and(|f| f.to == 0) && alpha == 0;
                if alpha == 255 && u.fade.is_some_and(|f| f.to == 255) {
                    u.fade = None;
                }
                let pending = u.saved_until
                    .and_then(|t| t.checked_sub(Duration::from_millis(200)))
                    .into_iter()
                    .chain(u.pulses.values().copied())
                    .chain(u.scroll_until)
                    .chain(u.saved_until)
                    .chain(u.reset_armed)
                    .filter(|end| *end > u.now)
                    .min();
                let active = !done && (u.fade.is_some() || u.moving || self.dirty.get());
                let animation = active.then(|| {
                    let mode = crate::CONFIG.with(|c| c.borrow().fps_mode);
                    u.now + crate::frame::animation_interval(mode, self.refresh_hz.get(), true)
                });
                (alpha, animation, pending, done, redrawn)
            };
            let dib = gfx.dib.as_ref().ok_or(E_FAIL)?;
            if redrawn {
                self.composite_edit(dib);
            }
            dib.publish(self.hwnd, alpha, None)?;
            // Windows keeps the published pixels. A fade or continuous gesture
            // reuses its DIB, a settled page can redraw from the draft later.
            if animation.is_none() && !self.resize_modal.get() && self.ui.borrow().pressed.is_none() {
                gfx.release_dib();
            }
            Ok((animation, pending, done))
        })();
        self.painting.set(false);
        let (animation, pending, done) = result?;
        self.animation_at.set(animation);
        self.effect_at.set(pending);
        self.sync_timer()?;
        if done {
            DestroyWindow(self.hwnd)?;
        }
        Ok(())
    }
    unsafe fn main_dpi(&self) -> u32 {
        let dpi = GetDpiForWindow(self.main);
        if dpi != 0 {
            dpi
        } else {
            (self.scale.get() * 96.).round().max(96.) as u32
        }
    }
    unsafe fn push_draft(&self) {
        let dpi = self.main_dpi();
        let draft = crate::CONFIG.with(|shown| {
            self.ui.borrow().preview_candidate(&shown.borrow(), dpi)
        });
        if let Some(draft) = draft {
            if let Err(e) = crate::preview_settings(self.main, &draft) {
                self.ui.borrow_mut().error = Some((Width, e.to_string()));
                crate::log(format_args!("WARN preview settings: {e}"));
            }
        }
    }
    unsafe fn rollback(&self) {
        let saved = self.ui.borrow_mut().reset_to_saved();
        if IsWindow(self.main).as_bool() && crate::CONFIG.with(|slot| *slot.borrow() != saved) {
            crate::warn("rollback settings", crate::preview_settings(self.main, &saved));
        }
    }
    unsafe fn close(&self) {
        self.discard_quota();
        self.discard_mail();
        let edit = {
            let mut u = self.ui.borrow_mut();
            if u.fade.is_some_and(|f| f.to == 0) {
                return;
            }
            u.fade_to(0);
            u.editing.take()
        };
        // Do not validate or project the raw EDIT when the user discards it.
        if let Some(h) = edit.and_then(|k| self.edit(k)) {
            let _ = ShowWindow(h, SW_HIDE);
        }
        if GetCapture() == self.hwnd {
            let _ = ReleaseCapture();
        }
        self.rollback();
        self.request();
    }
}

pub(super) unsafe fn on_media_update() {
    if let Some(p) = page() {
        p.request();
    }
}
pub(super) unsafe fn open(main: HWND) -> Result<()> {
    open_at(main, None)
}

pub(crate) unsafe fn open_page(main: HWND, index: usize) -> Result<()> {
    open_at(main, Some(index))
}

unsafe fn open_at(main: HWND, target: Option<usize>) -> Result<()> {
    if let Some(p) = page() {
        {
            let mut u = p.ui.borrow_mut();
            if u.fade.is_some_and(|f| f.to == 0) {
                u.fade_to(255);
            }
        }
        let _ = ShowWindow(p.hwnd, SW_RESTORE);
        let _ = SetForegroundWindow(p.hwnd);
        let _ = SetFocus(p.hwnd);
        sync_external();
        if let Some(i) = target {
            p.navigate(i);
        }
        p.request();
        return Ok(());
    }
    let instance = HINSTANCE::from(GetModuleHandleW(None)?);
    if CLASS_INSTANCE.get().is_none() {
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(proc),
            hInstance: instance,
            // WM_DESTROY unregisters this class before the main class icon is released.
            hIcon: HICON(GetClassLongPtrW(main, GCLP_HICON) as *mut _),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(Error::from_win32());
        }
        CLASS_INSTANCE.set(Some(instance));
    }
    let screen = crate::interaction::card_screen_rect(main)?;
    let mut monitor = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(MonitorFromRect(&screen, MONITOR_DEFAULTTONEAREST), &mut monitor).as_bool() {
        monitor = crate::interaction::monitor_bounds(main)?;
    }
    let work = monitor.rcWork;
    let config = crate::with_system_autostart(Config::read_saved()
        .unwrap_or_else(|_| crate::CONFIG.with(|slot| slot.borrow().clone())));
    let dpi = GetDpiForWindow(main);
    if dpi == 0 {
        return Err(Error::from_win32());
    }
    let (origin, size) = settings_placement(&config, screen, work, dpi);
    let hwnd = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_APPWINDOW,
        CLASS,
        w!("Cattleya 设置"),
        WS_POPUP,
        origin.x,
        origin.y,
        size.cx,
        size.cy,
        None,
        None,
        instance,
        None,
    )?;
    let result = (|| -> Result<()> {
        let window_dpi = GetDpiForWindow(hwnd);
        if window_dpi == 0 {
            return Err(Error::from_win32());
        }
        let size = if window_dpi != dpi {
            let (origin, size) = settings_placement(&config, screen, work, window_dpi);
            SetWindowPos(hwnd, None, origin.x, origin.y, size.cx, size.cy,
                SWP_NOZORDER | SWP_NOACTIVATE)?;
            size
        } else {
            size
        };
        let s = window_dpi as f32 / 96.;
        let p = Rc::new(Page {
            dirty: Cell::new(false),
            hwnd,
            main,
            edits: Edits::new(hwnd, instance),
            scale: Cell::new(s),
            ui: RefCell::new(Ui::new(config)),
            graphics: RefCell::new(Graphics::new(s, size)?),
            timer: Cell::new(0),
            resize_modal: Cell::new(false),
            refresh_hz: Cell::new(crate::frame::monitor_refresh_hz(hwnd)),
            animation_at: Cell::new(None),
            effect_at: Cell::new(None),
            queued: Cell::new(false),
            programmatic: Cell::new(false),
            painting: Cell::new(false),
            shutting_down: Cell::new(false),
        });
        PAGE.with(|slot| *slot.borrow_mut() = Some(p.clone()));
        if let Some(i) = target {
            p.navigate(i);
        }
        p.frame(true)?;
        crate::redraw(main)?;
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd);
        crate::log(format_args!("Settings opened"));
        Ok(())
    })();
    if result.is_err() {
        crate::warn("release incomplete settings", DestroyWindow(hwnd));
    }
    result
}
pub(super) fn frame_deadline() -> Option<Instant> {
    page().and_then(|p| p.deadline())
}

pub(super) unsafe fn draw_due() {
    if let Some(p) = page().filter(|p| p.deadline().is_some_and(|at| at <= Instant::now())) {
        p.paint();
    }
}

pub(super) unsafe fn enable_fallback_timer() {
    if let Some(p) = page() {
        crate::warn("fallback settings timer", p.sync_timer());
    }
}

pub(super) unsafe fn shutdown() {
    if let Some(p) = page() {
        p.shutting_down.set(true);
        crate::warn("close settings", DestroyWindow(p.hwnd));
    }
    if let Some(instance) = CLASS_INSTANCE.take() {
        crate::warn("unregister settings", UnregisterClassW(CLASS, instance));
    }
}
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let Some(p) = page().filter(|p| p.hwnd == hwnd) else {
        return DefWindowProcW(hwnd, msg, w, l);
    };
    match msg {
        WM_DWMCOLORIZATIONCOLORCHANGED | WM_SETTINGCHANGE => {
            crate::render::refresh_taskbar();
            p.request();
            return DefWindowProcW(hwnd, msg, w, l);
        }
        WM_CTLCOLOREDIT => {
            let dc = HDC(w.0 as *mut _);
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(WHITE));
            return LRESULT(GetStockObject(NULL_BRUSH).0 as isize);
        }
        WM_TIMER if w.0 == TIMER => {
            if p.timer.get() != 0 {
                crate::warn("consume settings timer", p.clock(0));
                if p.resize_modal.get() || p.deadline().is_some_and(|at| at <= Instant::now()) {
                    p.paint();
                } else {
                    crate::warn("rearm fallback settings timer", p.sync_timer());
                }
            }
        }
        DRAW => {
            if p.queued.get() {
                p.paint();
            }
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            p.request();
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_NCHITTEST => {
            let (x, y) = mouse_xy(l);
            let mut pos = POINT { x, y };
            if let Ok(u) = p.ui.try_borrow() {
                if u.fade.is_none() && ScreenToClient(hwnd, &mut pos).as_bool() {
                    let s = p.scale.get();
                    let (x, y) = (pos.x as f32 / s, pos.y as f32 / s);
                    let mut bounds = RECT::default();
                    let _ = GetClientRect(hwnd, &mut bounds);
                    let width = bounds.right as f32 / s;
                    let height = bounds.bottom as f32 / s;
                    let corner = (x < 12. || x >= width - 12.) && (y < 12. || y >= height - 12.);
                    let edge = if corner { 12. } else { 6. };
                    let left = x < edge;
                    let right = x >= width - edge;
                    let top = y < edge;
                    let bottom = y >= height - edge;
                    if left || right || top || bottom {
                        let hit = match (left, right, top, bottom) {
                            (true, _, true, _) => HTTOPLEFT,
                            (_, true, true, _) => HTTOPRIGHT,
                            (true, _, _, true) => HTBOTTOMLEFT,
                            (_, true, _, true) => HTBOTTOMRIGHT,
                            (true, _, _, _) => HTLEFT,
                            (_, true, _, _) => HTRIGHT,
                            (_, _, true, _) => HTTOP,
                            _ => HTBOTTOM,
                        };
                        return LRESULT(hit as isize);
                    }
                    if y < TITLE_HEIGHT && x < u.chrome(Hit::Advanced).x {
                        return LRESULT(HTCAPTION as isize);
                    }
                }
            }
            return LRESULT(HTCLIENT as isize);
        }
        WM_NCLBUTTONDBLCLK => return LRESULT(0),
        WM_ENTERSIZEMOVE => {
            p.blur();
        }
        WM_SIZE if w.0 != SIZE_MINIMIZED as usize => {
            if !p.painting.get() {
                p.request();
            }
        }
        WM_SIZING => {
            if let Some(rect) = (l.0 as *mut RECT).as_mut() {
                let dpi = GetDpiForWindow(hwnd).max(96) as f32 / 96.;
                let min_w = (MIN_SETTINGS_WIDTH as f32 * dpi).round() as i32;
                let min_h = (MIN_SETTINGS_HEIGHT as f32 * dpi).round() as i32;
                let size = Dib::fit_size(SIZE {
                    cx: (rect.right - rect.left).max(min_w),
                    cy: (rect.bottom - rect.top).max(min_h),
                }, min_h);
                if matches!(w.0, 1 | 4 | 7) {
                    rect.left = rect.right - size.cx;
                } else {
                    rect.right = rect.left + size.cx;
                }
                if matches!(w.0, 3..=5) {
                    rect.top = rect.bottom - size.cy;
                } else {
                    rect.bottom = rect.top + size.cy;
                }
            }
            // The system modal loop does not wait on the shared frame timer.
            // Queue one repaint for this resize burst; stop ticking when input stops.
            p.resize_modal.set(true);
            let mode = crate::CONFIG.with(|c| c.borrow().fps_mode);
            let delay = if mode == FpsMode::Fps30 { 33 } else { 15 };
            if p.timer.get() == 0 || p.timer.get() > delay {
                crate::warn("resize timer", p.clock(delay));
            }
            return LRESULT(1);
        }
        WM_EXITSIZEMOVE => {
            p.resize_modal.set(false);
            p.refresh_hz.set(crate::frame::monitor_refresh_hz(hwnd));
            crate::warn("stop resize timer", p.clock(0).and_then(|_| p.sync_timer()));
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok() {
                let dpi = GetDpiForWindow(hwnd).max(96) as f32;
                let logical = |v: i32| (f64::from(v) * 96. / f64::from(dpi)).round() as i32;
                let width = logical(rect.right - rect.left).clamp(MIN_SETTINGS_WIDTH, 3840);
                let height = logical(rect.bottom - rect.top).clamp(MIN_SETTINGS_HEIGHT, 2160);
                let x = logical(rect.left);
                let y = logical(rect.top);
                match crate::config::write_keys(&[
                    ("settings_w", &width.to_string()),
                    ("settings_h", &height.to_string()),
                    ("settings_x", &x.to_string()),
                    ("settings_y", &y.to_string()),
                ]) {
                    Ok(()) => {
                        let update = |c: &mut Config| {
                            c.settings_w = width;
                            c.settings_h = height;
                            c.settings_x = Some(x);
                            c.settings_y = Some(y);
                        };
                        let mut u = p.ui.borrow_mut();
                        update(&mut u.base);
                        update(&mut u.draft);
                        crate::CONFIG.with(|c| update(&mut c.borrow_mut()));
                    }
                    Err(e) => crate::log(format_args!("WARN saving settings geometry: {e}")),
                }
            }
            p.request();
        }
        WM_MOUSEWHEEL => p.wheel(w),
        WM_LBUTTONDBLCLK | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEMOVE => p.pointer(msg, l),
        crate::win32::WM_MOUSELEAVE_MSG => {
            p.ui.borrow_mut().hover = None;
            p.request();
        }
        WM_CAPTURECHANGED => {
            p.ui.borrow_mut().pressed = None;
            p.request();
        }
        WM_COMMAND => {
            let code = (w.0 >> 16) as u32;
            if code == EN_CHANGE || code == EN_KILLFOCUS {
                p.input(HWND(l.0 as *mut _), code == EN_KILLFOCUS);
            }
        }
        WM_DPICHANGED => {
            if let Some(rect) = (l.0 as *const RECT).as_ref() {
                let s = (w.0 & 0xffff) as f32 / 96.;
                let size = Dib::fit_size(SIZE { cx: rect.right - rect.left, cy: rect.bottom - rect.top },
                    (MIN_SETTINGS_HEIGHT as f32 * s).round() as i32);
                p.blur();
                let result = (|| -> Result<()> {
                    p.rebuild_graphics(s, size)?;
                    p.scale.set(s);
                    SetWindowPos(
                        hwnd,
                        None,
                        rect.left,
                        rect.top,
                        size.cx,
                        size.cy,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )?;
                    p.refresh_hz.set(crate::frame::monitor_refresh_hz(hwnd));
                    p.new_font()?;
                    p.request();
                    Ok(())
                })();
                crate::warn("settings DPI", result);
            }
        }
        WM_DISPLAYCHANGE => p.refresh_hz.set(crate::frame::monitor_refresh_hz(hwnd)),
        WM_CLOSE => p.close(),
        WM_DESTROY => {
            p.discard_quota();
            p.discard_mail();
            crate::warn("stop settings timer", p.clock(0));
            if !p.shutting_down.get() {
                p.rollback();
            }
        }
        WM_NCDESTROY => {
            PAGE.with(|slot| slot.borrow_mut().take());
            if !p.shutting_down.get() && IsWindow(p.main).as_bool() {
                crate::warn("end settings preview", crate::redraw(p.main));
            }
            drop(p);
            crate::trim_memory();
            crate::log(format_args!("Settings closed"));
            return DefWindowProcW(hwnd, msg, w, l);
        }
        _ => return DefWindowProcW(hwnd, msg, w, l),
    }
    LRESULT(0)
}

#[cfg(test)]
mod frame_tests {
    use super::*;

    #[test]
    fn settings_restores_a_large_saved_window_within_the_high_dpi_budget() {
        let c = Config { settings_w: 1400, settings_h: 850, ..Default::default() };
        let work = RECT { left: -3840, top: 0, right: 0, bottom: 2160 };
        for (dpi, expected) in [(96, (1400, 850)), (192, (2800, 1497))] {
            let (at, size) = settings_placement(&c, RECT::default(), work, dpi);
            assert_eq!((size.cx, size.cy), expected);
            assert!(at.x >= work.left && at.x + size.cx <= work.right);
            assert!(at.y >= work.top && at.y + size.cy <= work.bottom);
        }
    }

    #[test]
    fn settings_animation_respects_refresh_rate_and_caps() {
        let period = |mode, hz| crate::frame::animation_interval(mode, hz, true);
        assert_eq!(period(FpsMode::Adaptive, 165), Duration::from_nanos(6_060_606));
        assert!(period(FpsMode::Native, 144) < Duration::from_millis(10));
        assert_eq!(period(FpsMode::Native, 240), Duration::from_nanos(4_166_666));
        assert_eq!(period(FpsMode::Native, 480), Duration::from_nanos(2_083_333));
        assert_eq!(period(FpsMode::Fps60, 165), Duration::from_nanos(16_666_667));
        assert_eq!(period(FpsMode::Fps30, 165), Duration::from_nanos(33_333_333));
    }

    struct RendererGuard(Option<Renderer>);
    impl Drop for RendererGuard {
        fn drop(&mut self) {
            crate::RENDERER.with(|slot| {
                *slot.borrow_mut() = self.0.take();
            });
        }
    }

    unsafe fn test_page() -> Result<(HWND, Page, RendererGuard)> {
        let renderer = Renderer::new(1.0)?;
        let prev = crate::RENDERER.with(|slot| slot.replace(Some(renderer)));
        let guard = RendererGuard(prev);
        let instance = HINSTANCE::from(GetModuleHandleW(None)?);
        let owner = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            None,
            WS_POPUP,
            0,
            0,
            640,
            480,
            None,
            None,
            instance,
            None,
        )?;
        let mut config = crate::CONFIG.with(|slot| slot.borrow().clone());
        config.enable_quota = true;
        config.enable_mail = true;
        let graphics = Graphics::new(1.0, SIZE { cx: 640, cy: 480 })?;
        let page = Page {
            dirty: Cell::new(false),
            hwnd: owner,
            main: HWND::default(),
            ui: RefCell::new(Ui::new(config)),
            graphics: RefCell::new(graphics),
            scale: Cell::new(1.0),
            edits: Edits::new(owner, instance),
            timer: Cell::new(0),
            resize_modal: Cell::new(false),
            refresh_hz: Cell::new(60),
            animation_at: Cell::new(None),
            effect_at: Cell::new(None),
            queued: Cell::new(false),
            programmatic: Cell::new(false),
            painting: Cell::new(false),
            shutting_down: Cell::new(false),
        };
        Ok((owner, page, guard))
    }

    #[test]
    fn opening_and_closing_settings_without_editing_creates_no_native_edits_or_font() -> Result<()> {
        unsafe {
            let (owner, page, _guard) = test_page()?;
            assert_eq!(page.edits.created_count(), 0);
            assert!(!page.edits.has_font());
            assert!(!page.editing_secret());

            page.blur();
            page.input(HWND::default(), true);
            page.discard_quota();
            page.discard_mail();
            page.clear_mail_edits();
            page.new_font()?;
            page.close();

            assert!(page.ui.borrow().fade.is_some_and(|f| f.to == 0));
            assert_eq!(page.edits.created_count(), 0);
            assert!(!page.edits.has_font());

            DestroyWindow(owner)?;
            drop(page);
        }
        Ok(())
    }

    #[test]
    fn first_edit_paths_create_only_the_requested_native_edit_and_preserve_clearing_and_dpi() -> Result<()> {
        unsafe {
            let (owner, page, _guard) = test_page()?;
            page.ui.borrow_mut().fade = Some(Fade {
                start: Instant::now(),
                from: 0,
                to: 255,
            });
            page.show_edit(Width)?;
            assert_eq!(page.edits.created_count(), 0);
            assert!(!page.edits.has_font());

            page.ui.borrow_mut().fade = None;
            page.show_edit(Width)?;
            assert_eq!(page.edits.created_count(), 1);
            assert!(page.edits.has_font());
            let width = page.edits.field(Width).expect("Width edit created");
            assert_ne!(GetWindowLongW(width, GWL_STYLE) & WS_VISIBLE.0 as i32, 0);
            assert!(!page.editing_secret());
            page.blur();
            assert_eq!(GetWindowLongW(width, GWL_STYLE) & WS_VISIBLE.0 as i32, 0);
            assert!(page.ui.borrow().editing.is_none());

            page.ui.borrow_mut().page = QUOTA_PAGE;
            page.quota_action(QuotaAction::Input);
            assert_eq!(page.edits.created_count(), 2);
            assert!(page.editing_secret());
            assert_eq!(page.edits.mail_text(), None);
            assert_eq!(page.edits.mail_secret(), None);
            let quota = page.edits.quota_secret().expect("quota secret created");
            SetWindowTextW(quota, w!("fixture-secret"))?;
            page.discard_quota();
            assert_eq!(GetWindowTextLengthW(quota), 0);
            assert_eq!(GetWindowLongW(quota, GWL_STYLE) & WS_VISIBLE.0 as i32, 0);
            assert!(!page.ui.borrow().quota.editing);

            page.ui.borrow_mut().page = MAIL_PAGE;
            page.mail_action(MailAction::Input(mail_page::Field::Address));
            assert_eq!(page.edits.created_count(), 3);
            assert_eq!(page.edits.mail_secret(), None);
            assert!(!page.editing_secret());
            let mail_plain = page.edits.mail_text().expect("mail text created");
            page.blur();
            assert_eq!(GetWindowLongW(mail_plain, GWL_STYLE) & WS_VISIBLE.0 as i32, 0);

            page.mail_action(MailAction::Input(mail_page::Field::Secret));
            assert_eq!(page.edits.created_count(), 4);
            assert!(page.editing_secret());
            let mail_pw = page.edits.mail_secret().expect("mail secret created");
            SetWindowTextW(mail_pw, w!("fixture-mail-pw"))?;
            page.discard_mail();
            assert_eq!(GetWindowTextLengthW(mail_pw), 0);
            assert_eq!(GetWindowLongW(mail_pw, GWL_STYLE) & WS_VISIBLE.0 as i32, 0);

            let f1 = HFONT(SendMessageW(width, WM_GETFONT, WPARAM(0), LPARAM(0)).0 as *mut _);
            page.scale.set(1.5);
            page.new_font()?;
            assert_eq!(page.edits.created_count(), 4);
            let f2 = HFONT(SendMessageW(width, WM_GETFONT, WPARAM(0), LPARAM(0)).0 as *mut _);
            assert!(!f2.is_invalid());
            assert_ne!(f2, f1);
            for h in [width, quota, mail_plain, mail_pw] {
                assert_eq!(HFONT(SendMessageW(h, WM_GETFONT, WPARAM(0), LPARAM(0)).0 as *mut _), f2);
            }
            let mut logfont = LOGFONTW::default();
            let size = std::mem::size_of::<LOGFONTW>() as i32;
            assert_eq!(GetObjectW(f2, size, Some(std::ptr::addr_of_mut!(logfont).cast())), size);
            assert_eq!(logfont.lfHeight, -(13. * 1.5_f32).round() as i32);

            DestroyWindow(owner)?;
            drop(page);
        }
        Ok(())
    }
}
