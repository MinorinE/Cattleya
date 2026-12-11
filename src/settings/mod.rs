mod layout;
mod preview;
mod schema;
mod widgets;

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
            Controls::EM_SETSEL, HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::*,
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
const FULL: Box2 = Box2 {
    x: 0.,
    y: 0.,
    w: 860.,
    h: 620.,
};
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
fn smooth(t: f32) -> f32 {
    let v = t.clamp(0., 1.);
    v * v * (3. - 2. * v)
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
use schema::{copy_field, Key, Key::*, Kind, Kind::*, Row, ROWS};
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
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Hit {
    Field(Key),
    Swatch(Key),
    ResetColor(Key),
    Segment(Key, usize),
    Nav(usize),
    Stage(usize),
    Readout(Key),
    Status,
    PreviewCollapse,
    Advanced,
    Button(usize),
    Close,
    Preset(usize),
}
#[derive(Clone, Copy, Hash, PartialEq, Eq)]
enum Motion {
    Hover(Hit),
    Press(Hit),
    Focus(Hit),
    Value(Key),
    Dim(Key),
    Pulse(Key),
    Notice,
    Nav,
    Page,
    Stage,
    Scale,
    Preview,
    PreviewStyle,
    StageDim,
    Collapse,
    Scroll,
    ScrollBar,
    Advanced,
    NavFade(usize),
    Saved,
}

struct Tween {
    from: f32,
    to: f32,
    value: f32,
    start: Instant,
}

struct Ui {
    tweens: HashMap<Motion, Tween>,
    defaults: Config,
    bounds: Box2,
    stage_h: f32,
    scroll: f32,
    scroll_goal: f32,
    scroll_until: Option<Instant>,
    stage_mode: usize,
    resize_preview: Option<Image>,
    draft: Config,
    base: Config,
    preview_style: CardStyle,
    alternate_cover: bool,
    preview_mini: bool,
    raw: HashMap<Key, String>,
    error: Option<(Key, String)>,
    notice: String,
    page: usize,
    old_page: usize,
    advanced: bool,
    preview_collapsed: bool,
    cancel_armed: Option<Instant>,
    reset_armed: Option<Instant>,
    saved_until: Option<Instant>,
    saved_to_disk: bool,
    manual: Option<bool>,
    focus: Option<Hit>,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    popup: Option<Key>,
    popup_open: bool,
    editing: Option<Key>,
    springs: HashMap<Motion, Spring>,
    u: Spring,
    closing: bool,
    origin: Box2,
    far: bool,
    pulses: HashMap<Key, Instant>,
    hint: Option<Instant>,
    moving: bool,
    now: Instant,
}
impl Ui {
    fn new(c: Config) -> Self {
        let now = Instant::now();
        let advanced = c.settings_advanced;
        let preview_collapsed = c.settings_preview_collapsed;
        Self {
            tweens: HashMap::new(),
            defaults: Config::default(),
            bounds: area(0., 0., c.settings_w as f32, c.settings_h as f32),
            stage_h: preview::stage_height(c.settings_h as f32, preview_collapsed),
            scroll: 0.,
            scroll_goal: 0.,
            scroll_until: None,
            stage_mode: 0,
            resize_preview: None,
            base: c.clone(),
            preview_style: c.card_style,
            alternate_cover: false,
            preview_mini: false,
            draft: c,
            raw: HashMap::new(),
            error: None,
            notice: String::new(),
            page: 0,
            old_page: 0,
            advanced,
            preview_collapsed,
            cancel_armed: None,
            reset_armed: None,
            saved_until: None,
            saved_to_disk: false,
            manual: None,
            focus: None,
            hover: None,
            pressed: None,
            popup: None,
            popup_open: false,
            editing: None,
            springs: HashMap::new(),
            u: Spring::fixed(0., now),
            closing: false,
            origin: FULL,
            far: false,
            pulses: HashMap::new(),
            hint: None,
            moving: false,
            now,
        }
    }
    fn tween(&mut self, id: Motion, to: f32, duration: f32, delay: f32) -> f32 {
        let t = self.tweens.entry(id).or_insert(Tween {
            from: to,
            to,
            value: to,
            start: self.now,
        });
        if to != t.to {
            t.from = t.value;
            t.to = to;
            t.start = self.now;
        }
        let time = ((self.now.saturating_duration_since(t.start).as_secs_f32() * 1000. - delay)
            / duration)
            .clamp(0., 1.);
        t.value = mix(t.from, t.to, crate::render::shape_ease(time));
        self.moving |= t.from != t.to && time < 1.;
        t.value
    }
    fn anim(&mut self, id: Motion, to: f32, omega: f32, initial: f32) -> f32 {
        let sp = self
            .springs
            .entry(id)
            .or_insert_with(|| Spring::fixed(initial, self.now));
        self.moving |= sp.update(to, omega, self.now);
        sp.value
    }
    fn change_page(&mut self, page: usize) {
        if page >= self.page_count() {
            return;
        }
        if self.page != page {
            self.reset_armed = None;
            self.springs.remove(&Motion::Scroll);
            self.scroll = 0.;
            self.scroll_goal = 0.;
            self.old_page = self.page;
            self.page = page;
            self.manual = None;
            self.preview_mini = false;
            self.springs
                .insert(Motion::Page, Spring::fixed(0., Instant::now()));
        }
        self.popup_open = false;
    }
    fn value(&self, k: Key) -> String {
        self.raw
            .get(&k)
            .cloned()
            .unwrap_or_else(|| k.value(&self.draft))
    }
    fn restart_preview(&mut self) {
        self.springs
            .insert(Motion::Preview, Spring::fixed(0., Instant::now()));
    }
    fn set(&mut self, k: Key, v: String) {
        let previous = k.value(&self.draft);
        let prev_font = self.draft.effective_font_family().to_owned();
        if k.assign(&mut self.draft, &v).is_ok() {
            self.raw.remove(&k);
            if k == ThemeKey {
                for ck in [Bg, TitleColor, ArtistColor, Accent] {
                    self.raw.remove(&ck);
                }
            } else if k == FontKey {
                self.raw.remove(&Family);
            }
            let changed = k.value(&self.draft) != previous
                || (matches!(k, FontKey | Family)
                    && self.draft.effective_font_family() != prev_font);
            if matches!(
                k,
                Radius
                    | Alpha
                    | Bg
                    | TitleColor
                    | ArtistColor
                    | Accent
                    | FontKey
                    | Family
                    | TitleSize
                    | ArtistSize
                    | Spectrum
                    | Progress
            ) && changed
            {
                self.restart_preview();
            }
        } else {
            self.raw.insert(k, v);
        }
        self.saved_until = None;
        self.cancel_armed = None;
        self.reset_armed = None;
        self.notice.clear();
        self.error = None;
    }
    fn invalid(&self, main_dpi: u32) -> Option<(Key, String)> {
        let mut checked = self.draft.clone();
        for row in ROWS {
            let value = self.value(row.key);
            if let Err(err) = row.key.assign(&mut checked, &value) {
                return Some((row.key, err));
            }
            if let Slider(lo, hi, _) = row.kind {
                if !value.parse::<f32>().is_ok_and(|n| (lo..=hi).contains(&n)) {
                    return Some((row.key, format!("{}必须在 {lo} 到 {hi} 之间。", row.label)));
                }
            }
        }
        let mut horiz = checked.clone();
        horiz.card_style = CardStyle::Horizontal;
        if !card_size_within_budget(&checked, main_dpi)
            || !card_size_within_budget(&horiz, main_dpi)
        {
            Some((Width, "画布尺寸在当前缩放与 DPI 下超过位图预算。".into()))
        } else {
            None
        }
    }
    fn dirty(&self) -> usize {
        let theme_changed = self.value(ThemeKey) != ThemeKey.value(&self.base);
        let theme_preset_only = theme_changed
            && !self.draft.has_custom_colors()
            && [Bg, TitleColor, ArtistColor, Accent]
                .into_iter()
                .all(|k| !self.raw.contains_key(&k));
        let font_changed = self.value(FontKey) != FontKey.value(&self.base);
        let font_preset_only = font_changed
            && !self.raw.contains_key(&Family)
            && self.value(Family) == self.draft.font.family();
        ROWS.iter()
            .filter(|r| {
                if theme_preset_only && matches!(r.key, Bg | TitleColor | ArtistColor | Accent) {
                    return false;
                }
                if font_preset_only && r.key == Family {
                    return false;
                }
                self.value(r.key) != r.key.value(&self.base)
            })
            .count()
    }
    fn open_color(&mut self, key: Key) {
        self.popup = Some(key);
        self.popup_open = true;
    }
    fn tokens(&self) -> [u32; 6] {
        let (bg, title, artist, accent) = self.draft.theme.preset_colors();
        [bg, title, artist, accent, WIN, WHITE]
    }
    fn token_rect(&self, i: usize) -> Box2 {
        self.popup
            .map(|k| {
                let (_, r) = self.boxes(k);
                area(r.x + 22. * i as f32, r.y + r.h + 5., 14., 14.)
            })
            .unwrap_or_default()
    }
    fn scroll_by(&mut self, delta: f32) {
        self.scroll_goal = (self.scroll_goal + delta).clamp(0., self.scroll_limit());
        self.scroll_until = Some(Instant::now() + Duration::from_millis(800));
    }
    fn page_count(&self) -> usize {
        if self.advanced {
            PAGES.len()
        } else {
            3
        }
    }
    fn drag(&mut self, id: Hit, x: f32, _y: f32) {
        match id {
            Hit::Field(k) => {
                if let Slider(min, max, step) = k.row().kind {
                    let (_, r) = self.boxes(k);
                    let fraction = ((x - r.x) / (r.w - 90.).max(1.)).clamp(0., 1.);
                    let value = min + ((max - min) * fraction / step).round() * step;
                    self.set(k, ((value * 100.).round() / 100.).to_string());
                }
            }
            _ => (),
        }
    }
}

// All chrome coordinates are logical. Only the canvas converts them to physical pixels.
struct Canvas {
    font_fallbacks: [bool; 5],
    write: IDWriteFactory2,
    formats: Vec<IDWriteTextFormat>,
    masks: HashMap<(usize, u8, i32, i32, String), GlyphMask>,
    s: f32,
    alpha: f32,
    dx: f32,
    dy: f32,
}
impl Canvas {
    unsafe fn new(card: &Renderer, s: f32) -> Result<Self> {
        let write = card.writer().clone();
        let mut formats = Vec::new();
        for (size, bold, icon) in [
            (13., false, false),
            (11., false, false),
            (16., true, false),
            (15., true, false),
            (15., false, false),
            (14., false, true),
            (18., false, false),
        ] {
            let family = if icon {
                card.symbols()
            } else {
                w!("Microsoft YaHei UI")
            };
            let fmt = write.CreateTextFormat(
                family,
                None,
                if bold {
                    DWRITE_FONT_WEIGHT_SEMI_BOLD
                } else {
                    DWRITE_FONT_WEIGHT_NORMAL
                },
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size * s,
                w!("zh-CN"),
            )?;
            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            formats.push(fmt);
        }
        let mut font_fallbacks = [false; 5];
        for (i, preset) in FontPreset::ALL.iter().enumerate() {
            let (resolved, missing) = card.resolve_font_family(preset.family())?;
            font_fallbacks[i] = missing;
            let family = HSTRING::from(resolved);
            let fmt = write.CreateTextFormat(
                &family,
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                13. * s,
                w!("zh-CN"),
            )?;
            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            formats.push(fmt);
        }
        Ok(Self {
            write,
            formats,
            masks: HashMap::new(),
            font_fallbacks,
            s,
            alpha: 1.,
            dx: 0.,
            dy: 0.,
        })
    }
    fn layer(&mut self, a: f32, x: f32, y: f32) {
        self.alpha = a;
        self.dx = x;
        self.dy = y;
    }
    fn rect(&self, r: Box2) -> RectF {
        r.offset(self.dx, self.dy).physical(self.s)
    }
    fn fill(&self, surf: &mut Surface<'_>, r: Box2, rad: f32, c: u32, a: f32) {
        if self.alpha * a <= 0. || r.w <= 0. || r.h <= 0. {
            return;
        }
        surf.fill_rounded_rect(self.rect(r), rad * self.s, c, a * self.alpha);
    }
    fn stroke(&self, surf: &mut Surface<'_>, r: Box2, rad: f32, c: u32, a: f32) {
        if self.alpha * a <= 0. || r.w <= 0. || r.h <= 0. {
            return;
        }
        surf.stroke_rounded_rect(self.rect(r), rad * self.s, c, a * self.alpha);
    }
    #[allow(clippy::too_many_arguments)]
    unsafe fn text(
        &mut self,
        surf: &mut Surface<'_>,
        r: Box2,
        v: &str,
        font: usize,
        align: DWRITE_TEXT_ALIGNMENT,
        c: u32,
        a: f32,
    ) {
        if v.is_empty() || self.alpha * a <= 0. {
            return;
        }
        let phys = self.rect(r);
        let rw = (phys.right - phys.left).round() as i32;
        let rh = (phys.bottom - phys.top).round() as i32;
        if rw <= 0 || rh <= 0 {
            return;
        }
        let key = (font, align.0 as u8, rw, rh, v.to_owned());
        if !self.masks.contains_key(&key) {
            if self.masks.len() >= 256 {
                self.masks.clear();
            }
            let fmt = &self.formats[font];
            let _ = fmt.SetTextAlignment(align);
            if let Ok(mask) = rasterize_text(&self.write, v, fmt, rw as f32, rh as f32) {
                self.masks.insert(key.clone(), mask);
            }
        }
        if let Some(mask) = self.masks.get(&key) {
            surf.draw_mask(mask, phys.left, phys.top, phys, c, self.alpha * a);
        }
    }
    fn zoom(&self, surf: &mut Surface<'_>, k: f32, x: f32, y: f32) {
        surf.set_transform(k, x * self.s * (1. - k), y * self.s * (1. - k));
    }
}
const LEFT: DWRITE_TEXT_ALIGNMENT = DWRITE_TEXT_ALIGNMENT_LEADING;
const CENTER: DWRITE_TEXT_ALIGNMENT = DWRITE_TEXT_ALIGNMENT_CENTER;
use preview::preview_cover;
use widgets::{button, effects, row_draw};
struct Graphics {
    canvas: Canvas,
    dib: Dib,
    sample: MediaSnapshot,
    alternate: std::sync::Arc<[u8]>,
    desktop: Option<Image>,
    transition: Option<Image>,
    font_check: Option<(String, (String, bool))>,
}
impl Graphics {
    unsafe fn new(s: f32, size: SIZE) -> Result<Self> {
        let canvas = crate::RENDERER.with(|r| {
            let slot = r.borrow();
            let card = slot.as_ref().ok_or(E_FAIL)?;
            Canvas::new(card, s)
        })?;
        let dib = Dib::new(size)?;
        let sample = MediaSnapshot {
            order: Default::default(),
            timeline: None,
            app: String::new(),
            status: "Playing",
            title: "ヒッチコック".into(),
            artist: "ヨルシカ".into(),
            album: String::new(),
            cover_bytes: preview_cover([
                [35, 62, 76],
                [50, 95, 105],
                [89, 146, 157],
                [194, 204, 169],
            ]),
            cover_hash: 1,
        };
        Ok(Self {
            canvas,
            dib,
            sample,
            alternate: preview_cover([
                [102, 37, 45],
                [205, 101, 72],
                [244, 189, 130],
                [63, 44, 71],
            ]),
            desktop: None,
            transition: None,
            font_check: None,
        })
    }
    unsafe fn capture(&mut self, src: RECT) {
        self.desktop = crate::RENDERER.with(|r| {
            r.try_borrow().ok().and_then(|v| {
                v.as_ref().and_then(|card| match card.snapshot_rect(src) {
                    Ok(bitmap) => Some(bitmap),
                    Err(e) => {
                        crate::log(format_args!("WARN settings handoff bitmap: {e}"));
                        None
                    }
                })
            })
        });
    }
    unsafe fn capture_transition(&mut self, u: &mut Ui) -> Result<()> {
        self.transition = None;
        let w = self.dib.size.cx as u32;
        let h = self.dib.size.cy as u32;
        let len = w as usize * h as usize;
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(len)
            .map_err(|_| Error::from(E_OUTOFMEMORY))?;
        pixels.resize(len, 0);
        let mut snapshot = Image { w, h, pixels };
        u.now = Instant::now();
        Self::scene(
            &mut Surface::from_image(&mut snapshot),
            &mut self.canvas,
            &self.sample,
            &self.alternate,
            &mut self.font_check,
            u,
        )?;
        self.transition = Some(snapshot);
        Ok(())
    }
    unsafe fn draw(&mut self, u: &mut Ui, opening_frame: bool) -> Result<u8> {
        if self.transition.is_none() && (u.u.value < 1. || u.closing) {
            self.capture_transition(u)?;
        }
        u.now = Instant::now();
        u.moving = false;
        if !opening_frame {
            u.moving =
                u.u.update(flag(!u.closing), if u.closing { 26. } else { 20. }, u.now);
        }
        let t = u.u.value;
        let shell = u.origin.lerp(u.bounds, t);
        let rad = mix(
            u.base
                .corner_radius
                .min(u.origin.w / 2.)
                .min(u.origin.h / 2.),
            16.,
            t,
        )
        .min(shell.w / 2.)
        .min(shell.h / 2.);
        let s = self.canvas.s;
        let clip = shell.physical(s);
        let mut surf = Surface::new(&mut self.dib);
        surf.set_clip(clip);
        let mut alpha = 255;
        if t >= 1. && !u.closing {
            self.transition = None;
            self.desktop = None;
            Self::scene(
                &mut surf,
                &mut self.canvas,
                &self.sample,
                &self.alternate,
                &mut self.font_check,
                u,
            )?;
        } else {
            surf.clear();
            let image_bounds =
                |img: &Image| crate::render::rect(0., 0., img.w as f32, img.h as f32);
            let desktop = self.desktop.as_ref().filter(|_| !u.far);
            let handoff = smooth(t / 0.36);
            // The exact desktop pixels sit below the fading settings snapshot.
            if let Some(img) = desktop.filter(|_| handoff < 1.) {
                surf.blit_image_rect(img, image_bounds(img), clip, 1.);
            }
            let snapshot = self.transition.as_ref().ok_or(E_FAIL)?;
            let opacity = if desktop.is_some() { handoff } else { 1. };
            surf.blit_image_rect(snapshot, image_bounds(snapshot), clip, opacity);
            if desktop.is_none() {
                alpha = (255. * smooth(t)).round() as u8;
            }
            if t == 0. && u.closing {
                self.transition = None;
                self.desktop = None;
            }
        }
        surf.reset_transform();
        surf.set_opacity(1.);
        surf.mask_rounded_corners(clip, rad * s);
        surf.stroke_rounded_rect(clip, rad * s, widgets::PALETTE.line, smooth(t / 0.24));
        Ok(alpha)
    }
    #[allow(clippy::too_many_arguments)]
    unsafe fn scene(
        surf: &mut Surface<'_>,
        g: &mut Canvas,
        sample: &MediaSnapshot,
        alternate: &std::sync::Arc<[u8]>,
        font_check: &mut Option<(String, (String, bool))>,
        u: &mut Ui,
    ) -> Result<()> {
        let palette = widgets::PALETTE;
        let bounds = u.bounds;
        g.layer(1., 0., 0.);
        g.fill(surf, bounds, 0., WIN, 1.);
        let shine = g.rect(area(0., 0., bounds.w, bounds.h * 0.4));
        surf.fill_linear_gradient(
            shine,
            0.,
            (0., 0.),
            (0., shine.bottom),
            &[(WHITE, 0.03), (WHITE, 0.)],
            1.,
        );
        let footer = bounds.h - FOOTER_HEIGHT;
        g.fill(
            surf,
            area(0., TITLE_HEIGHT, SIDEBAR_WIDTH, footer - TITLE_HEIGHT),
            0.,
            RAIL,
            1.,
        );
        g.fill(
            surf,
            area(SIDEBAR_WIDTH, TITLE_HEIGHT, 1., footer - TITLE_HEIGHT),
            0.,
            palette.line,
            1.,
        );
        g.text(
            surf,
            area(24., 4., 134., 36.),
            "Cattleya  设置",
            3,
            LEFT,
            WHITE,
            1.,
        );
        let adv = u.chrome(Hit::Advanced);
        let enabled = flag(u.advanced);
        let t = u.tween(Motion::Advanced, enabled, 160., 0.);
        g.text(surf, adv, "高级模式", 1, LEFT, palette.label, 1.);
        widgets::toggle(g, surf, area(adv.x + 76., adv.y + 7., 28., 14.), t, 0.);
        let close = u.chrome(Hit::Close);
        button(g, surf, u, Hit::Close, close, "\u{E711}", false);
        g.fill(surf, area(20., 168., 136., 1.), 0., palette.line, 1.);
        for (i, title) in PAGES.iter().enumerate() {
            let alpha = if i >= 3 {
                u.tween(
                    Motion::NavFade(i),
                    enabled,
                    if u.advanced { 120. } else { 90. },
                    if u.advanced { 30. * (i - 3) as f32 } else { 0. },
                )
            } else {
                1.
            };
            if alpha == 0. {
                continue;
            }
            g.alpha = alpha;
            let id = Hit::Nav(i);
            let r = u.chrome(id);
            let (hover, _, focus) = effects(u, id);
            g.text(
                surf,
                r.offset(12., 0.),
                title,
                0,
                LEFT,
                if i == u.page { WHITE } else { palette.label },
                1.,
            );
            g.stroke(surf, r, 4., WHITE, focus * 0.5 + hover * 0.1);
            if i == u.page {
                g.fill(surf, area(r.x, r.y + 9., 2., 14.), 1., palette.knob, 1.);
            }
        }
        g.alpha = 1.;
        let n = schema::advanced_custom_count(&u.draft, &u.defaults);
        if n > 0 && !u.advanced {
            g.text(
                surf,
                area(18., 175., 150., 24.),
                &format!("{n} 项高级参数已自定义"),
                1,
                LEFT,
                palette.label,
                1.,
            );
        }
        g.text(
            surf,
            area(24., footer - 32., 132., 24.),
            concat!("v", env!("CARGO_PKG_VERSION")),
            1,
            LEFT,
            palette.dim,
            1.,
        );
        let height = preview::stage_height(bounds.h, u.preview_collapsed);
        u.stage_h = u.tween(Motion::Collapse, height, 240., 0.);
        preview::draw(g, surf, u, sample, alternate)?;
        let requested = u.draft.effective_font_family().to_owned();
        if font_check.as_ref().map(|(f, _)| f) != Some(&requested) {
            let resolved = crate::RENDERER.with(|r| {
                r.borrow()
                    .as_ref()
                    .ok_or(E_FAIL)?
                    .resolve_font_family(&requested)
            })?;
            *font_check = Some((requested, resolved));
        }
        let fallback = font_check
            .as_ref()
            .is_some_and(|(_, (_, fallback))| *fallback);
        let view = u.viewport();
        let limit = u.scroll_limit();
        u.scroll_goal = u.scroll_goal.clamp(0., limit);
        u.scroll = u
            .anim(Motion::Scroll, u.scroll_goal, 55., u.scroll)
            .clamp(0., limit);
        surf.set_clip(view.physical(g.s));
        g.text(
            surf,
            area(view.x + 24., view.y - u.scroll, view.w - 48., 28.),
            PAGES[u.page],
            2,
            LEFT,
            WHITE,
            1.,
        );
        for (row, label, field) in u.rows(u.page) {
            if field.y + field.h < view.y || label.y >= view.y + view.h {
                continue;
            }
            row_draw(g, surf, u, row, label, field);
            if fallback && matches!(row.key, FontKey | Family) {
                g.fill(
                    surf,
                    area(label.x + label.w - 9., label.y + label.h / 2. - 2., 4., 4.),
                    2.,
                    palette.warn,
                    1.,
                );
            }
            if u.popup_open && u.popup == Some(row.key) {
                for (i, color) in u.tokens().into_iter().enumerate() {
                    let r = u.token_rect(i);
                    g.fill(surf, r, 7., color, 1.);
                    g.stroke(surf, r, 7., palette.label, 0.7);
                }
            }
        }
        if limit > 0. {
            let active = u.scroll_until.is_some_and(|end| end > u.now);
            let alpha = u.anim(Motion::ScrollBar, flag(active), 22., 0.);
            let h = view.h * view.h / (view.h + limit);
            g.fill(
                surf,
                area(
                    bounds.w - 6.,
                    view.y + (view.h - h) * u.scroll / limit,
                    2.,
                    h,
                ),
                1.,
                palette.label,
                alpha,
            );
        }
        surf.set_clip(bounds.physical(g.s));
        g.fill(surf, area(0., footer, bounds.w, 1.), 0., palette.line, 1.);
        for (i, title) in ["恢复默认", "应用", "保存", "取消"].into_iter().enumerate() {
            let r = u.chrome(Hit::Button(i));
            let text = if i == 0 && u.reset_armed.is_some_and(|end| end > u.now) {
                "再次点击以恢复默认"
            } else {
                title
            };
            button(g, surf, u, Hit::Button(i), r, text, i == 2);
        }
        let dirty = u.dirty();
        let (_, media) = crate::smtc::latest_snapshot();
        let player = media.as_ref().filter(|m| {
            u.draft.fallback_any_player
                && u.draft
                    .preferred_app
                    .as_ref()
                    .is_some_and(|p| !m.app.to_lowercase().contains(&p.to_lowercase()))
        });
        let saved = u.saved_until.is_some_and(|end| end > u.now);
        use widgets::StatusKind::*;
        let (msg, tint) = match widgets::status_priority(
            u.error.is_some(),
            fallback,
            player.is_some(),
            saved,
            dirty > 0,
        ) {
            Error => (
                u.error.as_ref().map(|(_, s)| s.clone()).unwrap_or_default(),
                palette.err,
            ),
            FontFallback => (
                font_check
                    .as_ref()
                    .map(|(f, (actual, _))| format!("字体「{f}」未安装 → 当前使用 {actual}"))
                    .unwrap_or_default(),
                palette.warn,
            ),
            PlayerFallback => (
                player
                    .map(|m| format!("首选播放器未运行，已回退到 {}", m.app))
                    .unwrap_or_default(),
                palette.label,
            ),
            _ if u.cancel_armed.is_some_and(|end| end > u.now) => {
                ("有未保存的修改，再按一次取消将丢弃".into(), palette.warn)
            }
            Saved => (
                if u.saved_to_disk {
                    "已保存"
                } else {
                    "已应用"
                }
                .into(),
                palette.ok,
            ),
            _ if !u.notice.is_empty() => (u.notice.clone(), palette.warn),
            _ if widgets::contrast(u.draft.title_color, u.draft.bg_color) < 4.5 => {
                ("歌名与背景的对比度低于 4.5:1".into(), palette.warn)
            }
            Dirty => (format!("{dirty} 项未保存"), palette.label),
            _ => (String::new(), palette.label),
        };
        let r = u.chrome(Hit::Status);
        if saved && !fallback && u.error.is_none() && player.is_none() {
            let remaining = u
                .saved_until
                .map(|end| end.saturating_duration_since(u.now).as_secs_f32())
                .unwrap_or(0.);
            g.alpha = (remaining / 0.2).clamp(0., 1.);
            u.moving |= remaining <= 0.2;
        }
        if !msg.is_empty() {
            let dot = area(r.x, r.y + 13., 6., 6.);
            if fallback && u.error.is_none() {
                g.stroke(surf, dot, 3., tint, 1.);
            } else {
                g.fill(surf, dot, 3., tint, 1.);
            }
            g.text(
                surf,
                area(r.x + 12., r.y, r.w - 12., r.h),
                &msg,
                1,
                LEFT,
                tint,
                1.,
            );
        }
        Ok(())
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
struct EditFont(HFONT);
impl Drop for EditFont {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.0);
        }
    }
}
struct Page {
    moved: Cell<bool>,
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
unsafe fn desktop(main: HWND) -> Result<(RECT, RECT)> {
    let mut bounds = RECT::default();
    GetWindowRect(main, &mut bounds)?;
    let m = crate::MORPH.get();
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
    Ok((screen, local))
}
impl Page {
    fn edit(&self, want: Key) -> Option<HWND> {
        self.edits.iter().find(|(k, _)| *k == want).map(|(_, h)| *h)
    }
    unsafe fn request(&self) {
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
        let delay = if self.resize_modal.get() || crate::FALLBACK_TIMER.get() {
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
                self.anchor()?;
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
        let mut next = Graphics::new(scale, size)?;
        let mut current = self.graphics.borrow_mut();
        next.transition = current.transition.take();
        *current = next;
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
    unsafe fn anchor(&self) -> Result<()> {
        let (screen, src) = desktop(self.main)?;
        let mut bounds = RECT::default();
        GetWindowRect(self.hwnd, &mut bounds)?;
        let s = self.scale.get();
        let bounds_ui = self.ui.borrow().bounds;
        let w = ((screen.right as f64 - screen.left as f64) as f32 / s).clamp(1., bounds_ui.w);
        let h = ((screen.bottom as f64 - screen.top as f64) as f32 / s).clamp(1., bounds_ui.h);
        let x = (screen.left as f64 - bounds.left as f64) as f32 / s;
        let y = (screen.top as f64 - bounds.top as f64) as f32 / s;
        let origin = area(
            x.clamp(0., bounds_ui.w - w),
            y.clamp(0., bounds_ui.h - h),
            w,
            h,
        );
        {
            let mut u = self.ui.borrow_mut();
            u.origin = origin;
            u.far = x + w <= 0.
                || x >= bounds_ui.w
                || y + h <= 0.
                || y >= bounds_ui.h
                || self.moved.get()
                    && (x < 0. || y < 0. || x + w > bounds_ui.w || y + h > bounds_ui.h);
        }
        self.graphics.borrow_mut().capture(src);
        Ok(())
    }
    unsafe fn new_font(&self) -> Result<()> {
        let font = CreateFontW(
            -(13. * self.scale.get()).round() as i32,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            0,
            0,
            CLEARTYPE_QUALITY.0 as u32,
            0,
            w!("Microsoft YaHei UI"),
        );
        if font.is_invalid() {
            return Err(Error::from_win32());
        }
        for (_, h) in &self.edits {
            SendMessageW(*h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
        *self.font.borrow_mut() = Some(EditFont(font));
        Ok(())
    }
    // ULW presents the DIB, not a redirected child-window surface. Let the real EDIT
    // paint its own glyphs and selection into the same DIB before presentation.
    unsafe fn composite_edit(&self, dib: &Dib) {
        let key = {
            let u = self.ui.borrow();
            if u.u.value < 1. || u.closing { return; }
            u.editing
        };
        let Some(key) = key else { return; };
        let Some(edit) = self.edit(key) else {
            return;
        };
        let mut pos = POINT::default();
        if !ClientToScreen(edit, &mut pos).as_bool()
            || !ScreenToClient(self.hwnd, &mut pos).as_bool()
        {
            return;
        }
        let mut rect = RECT::default();
        if GetClientRect(edit, &mut rect).is_err() {
            return;
        }
        let saved = SaveDC(dib.dc);
        if saved == 0 {
            return;
        }
        let _ = SetViewportOrgEx(dib.dc, pos.x, pos.y, None);
        IntersectClipRect(dib.dc, 0, 0, rect.right, rect.bottom);
        SendMessageW(
            edit,
            WM_PRINTCLIENT,
            WPARAM(dib.dc.0 as usize),
            LPARAM(PRF_CLIENT as isize),
        );
        let _ = RestoreDC(dib.dc, saved);
        let _ = GdiFlush();
        // GDI text can zero the alpha byte. The focused field lies on opaque chrome.
        for y in pos.y.max(0)..(pos.y + rect.bottom).min(dib.size.cy) {
            for x in pos.x.max(0)..(pos.x + rect.right).min(dib.size.cx) {
                *dib.pixels
                    .add(y as usize * dib.size.cx as usize + x as usize) |= 0xff000000;
            }
        }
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
            }
            self.ui.borrow_mut().bounds = area(
                0.,
                0.,
                size.cx as f32 / self.scale.get(),
                size.cy as f32 / self.scale.get(),
            );
            let (alpha, animation, pending, done) = {
                let mut u = self.ui.borrow_mut();
                let alpha = gfx.draw(&mut u, first)?;
                let pending = u
                    .hint
                    .into_iter()
                    .chain(
                        u.saved_until
                            .and_then(|t| t.checked_sub(Duration::from_millis(200))),
                    )
                    .chain(u.pulses.values().copied())
                    .chain(u.scroll_until)
                    .chain(u.saved_until)
                    .chain(u.reset_armed)
                    .chain(u.cancel_armed)
                    .filter(|end| *end > u.now)
                    .min();
                let animation = u.moving.then(|| {
                    let mode = crate::CONFIG.with(|c| c.borrow().fps_mode);
                    u.now + crate::animation_interval(mode, self.refresh_hz.get(), true)
                });
                (alpha, animation, pending, u.closing && u.u.value == 0.)
            };
            self.composite_edit(&gfx.dib);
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
        if self.ui.borrow().closing {
            return;
        }
        self.blur();
        let base = {
            let mut u = self.ui.borrow_mut();
            u.draft = u.base.clone();
            u.raw.clear();
            u.popup_open = false;
            u.popup = None;
            u.closing = true;
            u.pressed = None;
            u.base.clone()
        };
        let (_, live_media) = crate::smtc::latest_snapshot();
        crate::RENDERER.with(|r| {
            if let Some(card) = r.borrow_mut().as_mut() {
                card.finish_theme_preview(&base, live_media.as_ref());
            }
        });
        // Refresh the hidden surface once so a saved dock/DPI/size change becomes the return target.
        HIDDEN.set(false);
        crate::warn("refresh return card", crate::redraw(self.main));
        HIDDEN.set(true);
        crate::warn("settings return anchor", self.anchor());
        crate::warn("pause hidden card", crate::redraw(self.main));
        self.request();
    }
    unsafe fn show_edit(&self, k: Key) -> Result<()> {
        let Some(h) = self.edit(k) else {
            return Ok(());
        };
        let (value, r) = {
            let mut u = self.ui.borrow_mut();
            if u.u.value < 1. || u.closing {
                return Ok(());
            }
            u.editing = Some(k);
            (u.value(k), u.edit_rect(k))
        };
        self.programmatic.set(true);
        let result = SetWindowTextW(h, &HSTRING::from(value));
        self.programmatic.set(false);
        result?;
        let s = self.scale.get();
        let r = area(r.x + 10., r.y + (r.h - 20.) / 2., r.w - 20., 20.).physical(s);
        SetWindowPos(
            h,
            HWND_TOP,
            r.left as i32,
            r.top as i32,
            (r.right - r.left) as i32,
            (r.bottom - r.top) as i32,
            SWP_NOACTIVATE,
        )?;
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetFocus(h);
        SendMessageW(h, EM_SETSEL, WPARAM(0), LPARAM(-1));
        self.request();
        Ok(())
    }
    unsafe fn input(&self, h: HWND, finish: bool) {
        if self.programmatic.get() {
            return;
        }
        let editing = self.ui.borrow().editing;
        let Some(k) = editing else { return };
        if Some(h) != self.edit(k) {
            return;
        }
        let mut buf = vec![0; GetWindowTextLengthW(h).max(0) as usize + 1];
        let len = GetWindowTextW(h, &mut buf);
        let text = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
        {
            let mut u = self.ui.borrow_mut();
            u.set(k, text);
            if finish {
                u.error = u.invalid(self.main_dpi());
                u.editing = None;
            }
        }
        if finish {
            let _ = ShowWindow(h, SW_HIDE);
        }
        self.request();
    }
    unsafe fn blur(&self) {
        let editing = self.ui.borrow().editing;
        if let Some(h) = editing.and_then(|k| self.edit(k)) {
            self.input(h, true);
            if GetFocus() == h {
                let _ = SetFocus(self.hwnd);
            }
        }
    }
    unsafe fn apply(&self, close: bool) {
        self.blur();
        let err = self.ui.borrow().invalid(self.main_dpi());
        if let Some((k, msg)) = err {
            self.ui.borrow_mut().error = Some((k, msg));
            self.locate(k);
            self.request();
            return;
        }
        let draft = self.ui.borrow().draft.clone();
        let result = if close {
            draft.save().map_err(|e| e.to_string()).and_then(|_| {
                if SendMessageW(self.main, crate::WM_APP_RELOAD_CONFIG, WPARAM(0), LPARAM(0)).0 != 0
                {
                    Ok(())
                } else {
                    Err("主卡重载失败".into())
                }
            })
        } else {
            crate::apply_settings(self.main, draft.clone()).map_err(|e| e.to_string())
        };
        if let Err(err) = result {
            self.ui.borrow_mut().error = Some((Width, err));
            self.request();
            return;
        }
        {
            let mut u = self.ui.borrow_mut();
            u.base = draft;
            u.raw.clear();
            u.notice.clear();
            u.saved_to_disk = close;
            u.saved_until = Some(Instant::now() + Duration::from_millis(1600));
        }
        if close {
            self.close();
        } else {
            self.request();
        }
    }
    unsafe fn cancel(&self) {
        self.blur();
        let mut u = self.ui.borrow_mut();
        let now = Instant::now();
        if u.dirty() > 0 && !u.cancel_armed.is_some_and(|end| end > now) {
            u.cancel_armed = Some(now + Duration::from_secs(3));
            drop(u);
            self.request();
            return;
        }
        drop(u);
        self.close();
    }
    fn preference(&self, advanced: bool) {
        let mut u = self.ui.borrow_mut();
        let (key, value) = if advanced {
            ("settings_advanced", !u.advanced)
        } else {
            ("settings_preview_collapsed", !u.preview_collapsed)
        };
        if let Err(e) = crate::config::write_keys(&[(key, if value { "true" } else { "false" })]) {
            u.error = Some((Width, e.to_string()));
            return;
        }
        let update = |c: &mut Config| {
            if advanced {
                c.settings_advanced = value
            } else {
                c.settings_preview_collapsed = value
            }
        };
        update(&mut u.base);
        update(&mut u.draft);
        crate::CONFIG.with(|s| update(&mut s.borrow_mut()));
        if advanced {
            u.advanced = value;
            if !value && u.page >= 3 {
                u.change_page(0);
            }
        } else {
            u.preview_collapsed = value;
        }
    }
    unsafe fn select_segment(&self, k: Key, i: usize) {
        let mut u = self.ui.borrow_mut();
        u.set(k, i.to_string());
        if k == Transition {
            u.alternate_cover = !u.alternate_cover;
        }
    }
    unsafe fn locate(&self, k: Key) {
        if k.row().page >= 3 && !self.ui.borrow().advanced {
            self.preference(true);
        }
        {
            let mut u = self.ui.borrow_mut();
            u.change_page(k.row().page);
            u.reveal(k);
            u.springs.remove(&Motion::Scroll);
            u.focus = Some(Hit::Field(k));
        }
        if matches!(k.row().kind, Number | Text | Color | Slider(..)) {
            crate::warn("focus invalid field", self.show_edit(k));
        }
    }
    unsafe fn activate(&self, id: Hit) {
        match id {
            Hit::Close | Hit::Button(3) => self.cancel(),
            Hit::Button(1) | Hit::Button(2) => self.apply(id == Hit::Button(2)),
            Hit::Button(0) => {
                let mut u = self.ui.borrow_mut();
                let now = Instant::now();
                if u.reset_armed.is_some_and(|end| end > now) {
                    let all = GetKeyState(VK_SHIFT.0 as i32) < 0;
                    let page = u.page;
                    let defaults = Config::default();
                    for r in ROWS.iter().filter(|r| all || r.page == page) {
                        copy_field(&mut u.draft, &defaults, r.key);
                        u.raw.remove(&r.key);
                    }
                    u.reset_armed = None;
                    u.error = u.invalid(self.main_dpi());
                } else {
                    u.reset_armed = Some(now + Duration::from_secs(3));
                }
            }
            Hit::Advanced => self.preference(true),
            Hit::PreviewCollapse => self.preference(false),
            Hit::Status => {
                let err = self.ui.borrow().error.clone();
                if let Some((k, _)) = err {
                    self.locate(k);
                }
            }
            Hit::Readout(k) => crate::warn("edit slider value", self.show_edit(k)),
            Hit::ResetColor(k) => self.ui.borrow_mut().set(k, String::new()),
            Hit::Nav(i) => self.ui.borrow_mut().change_page(i),
            Hit::Stage(i) => self.ui.borrow_mut().stage_mode = i,
            Hit::Segment(k, i) => self.select_segment(k, i),
            Hit::Swatch(k) => self.ui.borrow_mut().open_color(k),
            Hit::Field(k) => match k.row().kind {
                Color | Text | Number => crate::warn("edit field", self.show_edit(k)),
                Switch => {
                    let mut u = self.ui.borrow_mut();
                    let on = k.value(&u.draft) != "true";
                    u.set(k, on.to_string());
                }
                _ => (),
            },
            Hit::Preset(i) => {
                let mut u = self.ui.borrow_mut();
                if let Some(k) = u.popup {
                    let color = u.tokens()[i];
                    u.set(k, format!("#{color:06X}"));
                    u.popup_open = false;
                }
            }
            _ => (),
        }
        self.request();
    }
    unsafe fn pointer(&self, msg: u32, l: LPARAM) {
        let s = self.scale.get();
        let x = l.0 as i16 as f32 / s;
        let y = (l.0 >> 16) as i16 as f32 / s;
        if self.ui.borrow().u.value < 1. || self.ui.borrow().closing {
            return;
        }
        let hit = self.ui.borrow().hit(x, y);
        match msg {
            WM_LBUTTONDBLCLK => {
                if let Some(Hit::Field(k)) = hit {
                    if matches!(k.row().kind, Slider(..)) {
                        let value = k.value(&Config::default());
                        self.ui.borrow_mut().set(k, value);
                    }
                }
            }
            WM_LBUTTONDOWN => {
                self.blur();
                let _ = SetFocus(self.hwnd);
                {
                    let mut u = self.ui.borrow_mut();
                    if u.popup_open && !matches!(hit, Some(Hit::Preset(_))) {
                        u.popup_open = false;
                        if !matches!(hit, Some(Hit::Swatch(_))) {
                            drop(u);
                            self.request();
                            return;
                        }
                    }
                    u.focus = hit;
                    u.pressed = hit;
                    if let Some(id) = hit {
                        u.drag(id, x, y);
                    }
                }
                if hit.is_some() {
                    SetCapture(self.hwnd);
                }
            }
            WM_MOUSEMOVE => {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: self.hwnd,
                    ..Default::default()
                };
                let _ = TrackMouseEvent(&mut track);
                let mut u = self.ui.borrow_mut();
                if u.hover == hit && u.pressed.is_none() {
                    return;
                }
                u.hover = hit;
                if let Some(id) = u.pressed {
                    u.drag(id, x, y);
                }
            }
            WM_LBUTTONUP => {
                let pressed = self.ui.borrow_mut().pressed.take();
                if GetCapture() == self.hwnd {
                    let _ = ReleaseCapture();
                }
                match pressed {
                    Some(Hit::Field(k)) if matches!(k.row().kind, Slider(..)) => (),
                    Some(id) if Some(id) == hit => self.activate(id),
                    _ => (),
                }
            }
            _ => (),
        }
        self.request();
    }
    unsafe fn key(&self, v: usize) -> bool {
        let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
        let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
        let alt = GetKeyState(VK_MENU.0 as i32) < 0;
        let focus = self.ui.borrow().focus;
        if v == 27 {
            if self.ui.borrow().popup_open {
                self.blur();
                self.ui.borrow_mut().popup_open = false;
                self.request();
            } else {
                self.cancel();
            }
            return true;
        }
        if self.ui.borrow().u.value < 1. || self.ui.borrow().closing {
            return true;
        }
        if alt && (49..49 + self.ui.borrow().page_count()).contains(&v) {
            self.blur();
            self.ui.borrow_mut().change_page(v - 49);
            self.request();
            return true;
        }
        if ctrl && shift && v == 65 {
            self.blur();
            self.activate(Hit::Advanced);
            return true;
        }
        if v == 33 || v == 34 {
            self.blur();
            let mut u = self.ui.borrow_mut();
            let dy = u.viewport().h * if v == 33 { -1. } else { 1. };
            u.scroll_by(dy);
            drop(u);
            self.request();
            return true;
        }
        if ctrl && (v == 13 || v == 83) {
            self.apply(true);
            return true;
        }
        let editing = self.ui.borrow().editing.is_some();
        if v == 9 || (v == 13 && editing) {
            self.blur();
            let targets: Vec<_> = self
                .ui
                .borrow()
                .targets()
                .into_iter()
                .map(|(h, _)| h)
                .filter(|h| {
                    if self.ui.borrow().popup_open {
                        matches!(h, Hit::Preset(_))
                    } else {
                        true
                    }
                })
                .collect();
            if targets.is_empty() {
                return true;
            }
            let next = targets
                .iter()
                .position(|h| Some(*h) == focus)
                .map(|i| (i + if shift { targets.len() - 1 } else { 1 }) % targets.len())
                .unwrap_or(0);
            let id = targets[next];
            if let Hit::Field(k)
            | Hit::Readout(k)
            | Hit::Swatch(k)
            | Hit::Segment(k, _)
            | Hit::ResetColor(k) = id
            {
                let mut u = self.ui.borrow_mut();
                u.reveal(k);
                u.springs.remove(&Motion::Scroll);
            }
            self.ui.borrow_mut().focus = Some(id);
            if matches!(id, Hit::Readout(_))
                || matches!(id,Hit::Field(k) if matches!(k.row().kind,Text|Number|Color))
            {
                self.activate(id);
            } else {
                let _ = SetFocus(self.hwnd);
            }
            self.request();
            return true;
        }
        if editing {
            return false;
        }
        match (v, focus) {
            (38 | 40, Some(Hit::Nav(i))) => {
                let n = self.ui.borrow().page_count();
                let next = (i + if v == 38 { n - 1 } else { 1 }) % n;
                self.ui.borrow_mut().focus = Some(Hit::Nav(next));
                self.activate(Hit::Nav(next));
            }
            (37 | 39, Some(Hit::Segment(k, i))) => {
                let n = if v == 37 {
                    i.saturating_sub(1)
                } else {
                    (i + 1).min(k.segment_names().len() - 1)
                };
                let id = Hit::Segment(k, n);
                self.ui.borrow_mut().focus = Some(id);
                self.activate(id);
            }
            (35 | 36 | 37 | 39, Some(Hit::Field(k))) => {
                if let Slider(lo, hi, step) = k.row().kind {
                    let mut u = self.ui.borrow_mut();
                    let n = k.value(&u.draft).parse::<f32>().unwrap_or(lo);
                    let by = step * if shift { 10. } else { 1. };
                    let v = match v {
                        35 => hi,
                        36 => lo,
                        37 => (n - by).max(lo),
                        _ => (n + by).min(hi),
                    };
                    let v = (v * 100.).round() / 100.;
                    u.set(k, v.to_string());
                    drop(u);
                } else {
                    return false;
                }
            }
            (32, Some(id)) => self.activate(id),
            (13, Some(id @ Hit::Field(k))) if matches!(k.row().kind, Switch) => self.activate(id),
            (13, Some(id @ Hit::Button(_))) => self.activate(id),
            (13, _) => self.apply(true),
            _ => return false,
        }
        self.request();
        true
    }
}

pub(super) unsafe fn sync_external() {
    let Some(p) = page() else { return };
    let c = crate::CONFIG.with(|slot| slot.borrow().clone());
    let mut replace_edit = None;
    let mut should_redraw = false;
    {
        let mut u = p.ui.borrow_mut();
        let now = Instant::now();
        let mut conflicts = 0usize;
        for row in ROWS {
            let k = row.key;
            let base_val = k.value(&u.base);
            let ext_val = k.value(&c);
            if ext_val == base_val {
                continue;
            }
            let has_raw = u.raw.contains_key(&k);
            let draft_val = k.value(&u.draft);
            let same_as_draft = !has_raw && draft_val == ext_val;
            let field_dirty = has_raw || draft_val != base_val;
            copy_field(&mut u.base, &c, k);
            should_redraw = true;
            if same_as_draft {
                continue;
            }
            if field_dirty {
                conflicts += 1;
                continue;
            }
            copy_field(&mut u.draft, &c, k);
            if matches!(
                k,
                Style
                    | Radius
                    | Alpha
                    | ThemeKey
                    | Bg
                    | TitleColor
                    | ArtistColor
                    | Accent
                    | FontKey
                    | Family
                    | TitleSize
                    | ArtistSize
                    | Spectrum
                    | Progress
            ) {
                u.restart_preview();
            }
            u.pulses.insert(k, now + Duration::from_millis(200));
            if matches!(k, Dock | X | Y | IslandWidth | MiniScale) && u.page != 2 {
                u.hint = Some(now + Duration::from_millis(1200));
            }
            if let Some(ek) = u.editing {
                if ek == k {
                    replace_edit = Some((k, ext_val));
                }
            }
        }
        if conflicts > 0 {
            u.notice = format!("外部配置已变更，已保留 {conflicts} 项未保存草稿。");
        }
    }
    if let Some((k, value)) = replace_edit {
        if let Some(h) = p.edit(k) {
            p.programmatic.set(true);
            crate::warn(
                "sync settings edit",
                SetWindowTextW(h, &HSTRING::from(value)),
            );
            p.programmatic.set(false);
        }
    }
    if should_redraw {
        p.request();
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
            if u.closing {
                u.closing = false;
                u.far = false;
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
    let (screen, _) = desktop(main)?;
    let work = crate::monitor_bounds(main)?.rcWork;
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
        let mut edits = Vec::new();
        let fields = ROWS
            .iter()
            .filter(|r| matches!(r.kind, Color | Number | Text | Slider(..)))
            .map(|r| r.key);
        for (i, key) in fields.enumerate() {
            let num = if matches!(key, Width | Height) {
                ES_NUMBER
            } else {
                0
            };
            let edit = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("EDIT"),
                None,
                WS_CHILD | WINDOW_STYLE((ES_AUTOHSCROLL | num) as u32),
                0,
                0,
                0,
                0,
                hwnd,
                HMENU((100 + i) as *mut _),
                instance,
                None,
            )?;
            edits.push((key, edit));
        }
        crate::RENDERER.with(|r| {
            if let Some(card) = r.borrow_mut().as_mut() {
                card.reset_preview_theme();
            }
        });
        let s = GetDpiForWindow(hwnd) as f32 / 96.;
        let p = Rc::new(Page {
            moved: Cell::new(false),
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
            refresh_hz: Cell::new(crate::monitor_refresh_hz(hwnd)),
            animation_at: Cell::new(None),
            effect_at: Cell::new(None),
            queued: Cell::new(false),
            programmatic: Cell::new(false),
            painting: Cell::new(false),
        });
        PAGE.with(|slot| *slot.borrow_mut() = Some(p.clone()));
        p.new_font()?;
        p.anchor()?;
        p.frame(true)?;
        let _ = ShowWindow(hwnd, SW_SHOW);
        HIDDEN.set(true);
        let _ = ShowWindow(main, SW_HIDE);
        crate::sync_audio();
        crate::warn("pause hidden card", crate::redraw(main));
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd);
        p.request();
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

pub(super) unsafe fn is_dialog_message(msg: &MSG) -> bool {
    let Some(p) = page() else { return false };
    let child = IsChild(p.hwnd, msg.hwnd).as_bool();
    if !child && msg.hwnd != p.hwnd {
        return false;
    }
    if child
        && matches!(
            msg.message,
            WM_KEYDOWN | WM_CHAR | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK
        )
        || child && msg.message == WM_MOUSEMOVE && msg.wParam.0 & 1 != 0
    {
        p.request();
    }
    matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN) && p.key(msg.wParam.0)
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
            let mut pos = POINT {
                x: l.0 as i16 as i32,
                y: (l.0 >> 16) as i16 as i32,
            };
            if ScreenToClient(hwnd, &mut pos).as_bool() {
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
                if p.ui
                    .try_borrow()
                    .is_ok_and(|u| u.u.value == 1. && !u.closing)
                    && y < TITLE_HEIGHT
                    && x < width - 168.
                {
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
            p.refresh_hz.set(crate::monitor_refresh_hz(hwnd));
            crate::warn("stop resize timer", p.clock(0).and_then(|_| p.sync_timer()));
            p.moved.set(true);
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
        WM_MOUSEWHEEL => {
            p.blur();
            let delta = (w.0 >> 16) as i16 as f32 / 120.;
            p.ui.borrow_mut().scroll_by(-48. * delta);
            p.request();
        }
        WM_LBUTTONDBLCLK | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEMOVE => p.pointer(msg, l),
        crate::WM_MOUSELEAVE_MSG => {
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
                    p.refresh_hz.set(crate::monitor_refresh_hz(hwnd));
                    p.new_font()?;
                    p.anchor()?;
                    p.request();
                    Ok(())
                })();
                crate::warn("settings DPI", result);
            }
        }
        WM_DISPLAYCHANGE => p.refresh_hz.set(crate::monitor_refresh_hz(hwnd)),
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
        let period = |mode, hz| crate::animation_interval(mode, hz, true);
        assert_eq!(period(FpsMode::Adaptive, 165), Duration::from_nanos(6_060_606));
        assert!(period(FpsMode::Native, 144) < Duration::from_millis(10));
        assert_eq!(period(FpsMode::Native, 240), Duration::from_nanos(4_166_666));
        assert_eq!(period(FpsMode::Native, 480), Duration::from_nanos(2_083_333));
        assert_eq!(period(FpsMode::Fps60, 165), Duration::from_nanos(16_666_667));
        assert_eq!(period(FpsMode::Fps30, 165), Duration::from_nanos(33_333_333));
    }
}
