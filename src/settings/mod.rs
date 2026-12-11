mod input;
mod layout;
mod preview;
mod scene;
mod schema;
mod state;
mod widgets;

use input::EditFont;
pub(super) use input::{is_dialog_message, sync_external};
use scene::{Canvas, Graphics, CENTER, LEFT};
use state::{Fade, Hit, Motion, Ui};

use crate::{
    config::{
        color, CardStyle, Config, CoverTransition, DockMode, FontPreset, FpsMode, MiniStyle, Theme,
        MAX_ARTIST_SIZE, MAX_CORNER_RADIUS, MAX_EDGE_SNAP_DISTANCE, MAX_HEIGHT, MAX_ISLAND_WIDTH,
        MAX_MINI_SCALE, MAX_PEEK_DURATION_SEC, MAX_TITLE_SIZE, MAX_UI_SCALE, MAX_WIDTH,
        MIN_ARTIST_SIZE, MIN_CORNER_RADIUS, MIN_EDGE_SNAP_DISTANCE, MIN_HEIGHT, MIN_ISLAND_WIDTH,
        MIN_MINI_SCALE, MIN_PEEK_DURATION_SEC, MIN_TITLE_SIZE, MIN_UI_SCALE, MIN_WIDTH,
    },
    render::{
        card_rect, card_size_within_budget, rasterize_text, Dib, GlyphMask, Image, RectF, Renderer,
        Spring, Surface,
    },
    smtc::MediaSnapshot,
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
const PAGES: [&str; 7] = ["外观", "停靠", "交互", "画布", "文字", "位置", "播放源"];
const MIN_WINDOW_WIDTH: i32 = 780;
const MIN_WINDOW_HEIGHT: i32 = 560;
const TITLE_HEIGHT: f32 = 44.;
const SIDEBAR_WIDTH: f32 = 176.;
const FOOTER_HEIGHT: f32 = 56.;
const MODES: [DockMode; 5] = [
    DockMode::Floating,
    DockMode::Island,
    DockMode::MiniLeft,
    DockMode::MiniRight,
    DockMode::IslandTop,
];
const DOCK_NAMES: &[&str] = &[
    "自由悬浮",
    "任务栏灵动岛",
    "左吸边 Mini",
    "右吸边 Mini",
    "顶部灵动岛",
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
    fn at(self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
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
    fn segment_names(self) -> &'static [&'static str] {
        match self {
            ThemeKey => &Theme::LABELS,
            FontKey => &FontPreset::LABELS,
            Dock => DOCK_NAMES,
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
    static HIDDEN:Cell<bool>=const{Cell::new(false)};
}
pub(super) fn holds_main() -> bool {
    HIDDEN.get()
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
    font: RefCell<Option<EditFont>>,
    edits: Vec<(Key, HWND)>,
    timer: Cell<u32>,
    resize_modal: Cell<bool>,
    refresh_hz: Cell<u32>,
    animation_at: Cell<Option<Instant>>,
    effect_at: Cell<Option<Instant>>,
    queued: Cell<bool>,
    programmatic: Cell<bool>,
    painting: Cell<bool>,
}
unsafe fn card_screen_rect(main: HWND) -> Result<RECT> {
    let mut bounds = RECT::default();
    GetWindowRect(main, &mut bounds)?;
    let m = crate::interaction::MORPH.get();
    let dpi = GetDpiForWindow(main);
    if dpi == 0 {
        return Err(Error::from_win32());
    }
    let local = crate::CONFIG.with(|c| {
        let c = c.borrow();
        card_rect(&c, m, crate::render::effective_scale(&c, dpi))
    });
    let screen = RECT {
        left: bounds.left.saturating_add(local.left),
        right: bounds.left.saturating_add(local.right),
        top: bounds.top.saturating_add(local.top),
        bottom: bounds.top.saturating_add(local.bottom),
    };
    Ok(screen)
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
                self.restore();
                crate::warn("close failed canvas", DestroyWindow(self.hwnd));
            }
        }
    }

    unsafe fn rebuild_graphics(&self, scale: f32, size: SIZE) -> Result<()> {
        *self.graphics.borrow_mut() = Graphics::new(scale, size)?;
        Ok(())
    }

    unsafe fn capture_stage(&self) {
        let mut u = self.ui.borrow_mut();
        let g = self.graphics.borrow();
        let r = u.well().physical(self.scale.get());
        let left = (r.left as i32).clamp(0, g.dib.size.cx);
        let top = (r.top as i32).clamp(0, g.dib.size.cy);
        let width = (r.right as i32).clamp(left, g.dib.size.cx) - left;
        let height = (r.bottom as i32).clamp(top, g.dib.size.cy) - top;
        if width <= 0 || height <= 0 {
            return;
        }
        let mut pixels = Vec::new();
        if pixels
            .try_reserve_exact(width as usize * height as usize)
            .is_err()
        {
            return;
        }
        for y in top..top + height {
            let start = y as usize * g.dib.size.cx as usize + left as usize;
            pixels.extend_from_slice(std::slice::from_raw_parts(
                g.dib.pixels.add(start),
                width as usize,
            ));
        }
        u.resize_preview = Some(Image {
            w: width as u32,
            h: height as u32,
            pixels,
        });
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
            if size.cx != gfx.dib.size.cx || size.cy != gfx.dib.size.cy {
                gfx.dib = Dib::new(size)?;
                gfx.has_frame = false;
            }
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
                    .chain(u.cancel_armed)
                    .filter(|end| *end > u.now)
                    .min();
                let active = !done && (u.fade.is_some() || u.moving || self.dirty.get());
                let animation = active.then(|| {
                    let mode = crate::CONFIG.with(|c| c.borrow().fps_mode);
                    u.now + crate::frame::animation_interval(mode, self.refresh_hz.get(), true)
                });
                (alpha, animation, pending, done, redrawn)
            };
            if redrawn {
                self.composite_edit(&gfx.dib);
            }
            gfx.dib.present_alpha(self.hwnd, alpha)?;
            Ok((animation, pending, done))
        })();
        self.painting.set(false);
        let (animation, pending, done) = result?;
        self.animation_at.set(animation);
        self.effect_at.set(pending);
        self.sync_timer()?;
        if done {
            self.restore();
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
    unsafe fn restore(&self) {
        if HIDDEN.replace(false) {
            crate::resume_from_settings(self.main);
        }
    }
    unsafe fn close(&self) {
        if self.ui.borrow().fade.is_some_and(|f| f.to == 0) {
            return;
        }
        self.blur();
        let base = {
            let mut u = self.ui.borrow_mut();
            u.draft = u.base.clone();
            u.raw.clear();
            u.popup_open = false;
            u.popup = None;
            u.fade_to(0);
            u.pressed = None;
            u.base.clone()
        };
        let (_, live_media) = crate::smtc::shared_snapshot();
        crate::RENDERER.with(|r| {
            if let Some(card) = r.borrow_mut().as_mut() {
                card.finish_theme_preview(&base, live_media.as_deref());
            }
        });
        self.request();
    }
}

pub(super) unsafe fn on_media_update() {
    if let Some(p) = page() {
        p.request();
    }
}
pub(super) unsafe fn open(main: HWND) -> Result<()> {
    if let Some(p) = page() {
        {
            let mut u = p.ui.borrow_mut();
            if u.fade.is_some_and(|f| f.to == 0) {
                u.fade_to(255);
            }
        }
        let _ = ShowWindow(p.hwnd, SW_RESTORE);
        let _ = SetForegroundWindow(p.hwnd);
        p.request();
        return Ok(());
    }
    let instance = HINSTANCE::from(GetModuleHandleW(None)?);
    if CLASS_INSTANCE.get().is_none() {
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(Error::from_win32());
        }
        CLASS_INSTANCE.set(Some(instance));
    }
    let screen = card_screen_rect(main)?;
    let work = crate::interaction::monitor_bounds(main)?.rcWork;
    let config = crate::CONFIG.with(|slot| slot.borrow().clone());
    let s = GetDpiForWindow(main) as f32 / 96.;
    if s <= 0. {
        return Err(Error::from_win32());
    }
    let px = |v: f32| (v * s).round() as i32;
    let width = config.settings_w.clamp(MIN_WINDOW_WIDTH, 3840);
    let height = config.settings_h.clamp(MIN_WINDOW_HEIGHT, 2160);
    let default_x = (((i64::from(screen.left) + i64::from(screen.right)) / 2) as i32)
        .saturating_sub(px(width as f32 / 2.));
    let default_y = (((i64::from(screen.top) + i64::from(screen.bottom)) / 2) as i32)
        .saturating_sub(px(height as f32 / 2.));
    let x = config.settings_x.map_or(default_x, |v| px(v as f32)).clamp(
        work.left,
        work.right.saturating_sub(px(width as f32)).max(work.left),
    );
    let y = config.settings_y.map_or(default_y, |v| px(v as f32)).clamp(
        work.top,
        work.bottom.saturating_sub(px(height as f32)).max(work.top),
    );
    let hwnd = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_APPWINDOW,
        CLASS,
        w!("Cattleya 设置"),
        WS_POPUP,
        x,
        y,
        px(width as f32),
        px(height as f32),
        None,
        None,
        instance,
        None,
    )?;
    let result = (|| -> Result<()> {
        let edits = input::create_edits(hwnd, instance)?;
        crate::RENDERER.with(|r| {
            if let Some(card) = r.borrow_mut().as_mut() {
                card.reset_preview_theme();
            }
        });
        let s = GetDpiForWindow(hwnd) as f32 / 96.;
        let p = Rc::new(Page {
            dirty: Cell::new(false),
            hwnd,
            main,
            edits,
            scale: Cell::new(s),
            font: RefCell::default(),
            ui: RefCell::new(Ui::new(crate::CONFIG.with(|s| s.borrow().clone()))),
            graphics: RefCell::new(Graphics::new(
                s,
                SIZE {
                    cx: px(width as f32),
                    cy: px(height as f32),
                },
            )?),
            timer: Cell::new(0),
            resize_modal: Cell::new(false),
            refresh_hz: Cell::new(crate::frame::monitor_refresh_hz(hwnd)),
            animation_at: Cell::new(None),
            effect_at: Cell::new(None),
            queued: Cell::new(false),
            programmatic: Cell::new(false),
            painting: Cell::new(false),
        });
        PAGE.with(|slot| *slot.borrow_mut() = Some(p.clone()));
        p.new_font()?;
        p.frame(true)?;
        let _ = ShowWindow(hwnd, SW_SHOW);
        HIDDEN.set(true);
        let _ = ShowWindow(main, SW_HIDE);
        crate::sync_audio();
        crate::warn("pause hidden card", crate::frame::redraw(main));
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
    HIDDEN.set(false);
    crate::sync_audio();
    if let Some(p) = page() {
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
            if p.ui.try_borrow().is_ok_and(|u| u.fade.is_none())
                && ScreenToClient(hwnd, &mut pos).as_bool()
            {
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
                if y < TITLE_HEIGHT && x < width - 168. {
                    return LRESULT(HTCAPTION as isize);
                }
            }
            return LRESULT(HTCLIENT as isize);
        }
        WM_NCLBUTTONDBLCLK => return LRESULT(0),
        WM_ENTERSIZEMOVE => {
            p.blur();
            p.capture_stage();
        }
        WM_SIZE if w.0 != SIZE_MINIMIZED as usize => {
            if !p.painting.get() && p.ui.try_borrow().is_ok_and(|u| u.resize_preview.is_none()) {
                p.request();
            }
        }
        WM_SIZING => {
            if let Some(rect) = (l.0 as *mut RECT).as_mut() {
                let dpi = GetDpiForWindow(hwnd).max(96) as f32 / 96.;
                let min_w = (MIN_WINDOW_WIDTH as f32 * dpi).round() as i32;
                let min_h = (MIN_WINDOW_HEIGHT as f32 * dpi).round() as i32;
                if rect.right - rect.left < min_w {
                    if matches!(w.0, 1 | 4 | 7) {
                        rect.left = rect.right - min_w;
                    } else {
                        rect.right = rect.left + min_w;
                    }
                }
                if rect.bottom - rect.top < min_h {
                    if matches!(w.0, 3 | 4 | 5) {
                        rect.top = rect.bottom - min_h;
                    } else {
                        rect.bottom = rect.top + min_h;
                    }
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
            p.ui.borrow_mut().resize_preview = None;
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok() {
                let dpi = GetDpiForWindow(hwnd).max(96) as f32;
                let logical = |v: i32| (f64::from(v) * 96. / f64::from(dpi)).round() as i32;
                let update = |c: &mut Config| {
                    c.settings_w = logical(rect.right - rect.left).clamp(MIN_WINDOW_WIDTH, 3840);
                    c.settings_h = logical(rect.bottom - rect.top).clamp(MIN_WINDOW_HEIGHT, 2160);
                    c.settings_x = Some(logical(rect.left));
                    c.settings_y = Some(logical(rect.top));
                };
                {
                    let mut u = p.ui.borrow_mut();
                    update(&mut u.base);
                    update(&mut u.draft);
                }
                crate::CONFIG.with(|c| update(&mut c.borrow_mut()));
                let width = logical(rect.right - rect.left)
                    .clamp(MIN_WINDOW_WIDTH, 3840)
                    .to_string();
                let height = logical(rect.bottom - rect.top)
                    .clamp(MIN_WINDOW_HEIGHT, 2160)
                    .to_string();
                let x = logical(rect.left).to_string();
                let y = logical(rect.top).to_string();
                if let Err(error) = crate::config::write_keys(&[
                    ("settings_w", &width),
                    ("settings_h", &height),
                    ("settings_x", &x),
                    ("settings_y", &y),
                ]) {
                    crate::log(format_args!("WARN saving settings geometry: {error}"));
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
                p.blur();
                let result = (|| -> Result<()> {
                    p.rebuild_graphics(
                        s,
                        SIZE {
                            cx: rect.right - rect.left,
                            cy: rect.bottom - rect.top,
                        },
                    )?;
                    p.scale.set(s);
                    SetWindowPos(
                        hwnd,
                        None,
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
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
        WM_CLOSE => p.cancel(),
        WM_DESTROY => {
            crate::warn("stop settings timer", p.clock(0));
            p.restore();
        }
        WM_NCDESTROY => {
            PAGE.with(|slot| slot.borrow_mut().take());
            drop(p);
            crate::RENDERER.with(|r| {
                if let Ok(mut slot) = r.try_borrow_mut() {
                    if let Some(card) = slot.as_mut() {
                        card.release_preview();
                    }
                }
            });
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
    fn settings_animation_respects_refresh_rate_and_caps() {
        let period = |mode, hz| crate::frame::animation_interval(mode, hz, true);
        assert_eq!(period(FpsMode::Adaptive, 165), Duration::from_nanos(6_060_606));
        assert!(period(FpsMode::Native, 144) < Duration::from_millis(10));
        assert_eq!(period(FpsMode::Native, 240), Duration::from_nanos(4_166_666));
        assert_eq!(period(FpsMode::Native, 480), Duration::from_nanos(2_083_333));
        assert_eq!(period(FpsMode::Fps60, 165), Duration::from_nanos(16_666_667));
        assert_eq!(period(FpsMode::Fps30, 165), Duration::from_nanos(33_333_333));
    }
}
