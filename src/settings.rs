use crate::{
    config::{
        color, CardStyle, Config, CoverTransition, DockMode, FontPreset, FpsMode, MiniStyle, Theme, MAX_ARTIST_SIZE,
        MAX_CORNER_RADIUS, MAX_EDGE_SNAP_DISTANCE, MAX_HEIGHT, MAX_ISLAND_WIDTH,
        MAX_MINI_SCALE, MAX_PEEK_DURATION_SEC, MAX_TITLE_SIZE, MAX_UI_SCALE, MAX_WIDTH, MIN_ARTIST_SIZE,
        MIN_CORNER_RADIUS, MIN_EDGE_SNAP_DISTANCE, MIN_HEIGHT, MIN_ISLAND_WIDTH,
        MIN_MINI_SCALE, MIN_PEEK_DURATION_SEC, MIN_TITLE_SIZE, MIN_UI_SCALE, MIN_WIDTH,
    },
    render::{
        card_rect, card_size_within_budget, rasterize_text, Dib, GlyphMask,
        Image, RectF, Renderer, Spring, Surface,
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
const WIN: u32 = 0x0f0f11;
const RAIL: u32 = 0x0a0a0c;
const WHITE: u32 = 0xffffff;
const PAGES: [&str; 4] = ["外观", "字体", "位置与停靠", "播放与交互"];
const PRESETS: [u32; 6] = [0x141416, 0x0b0b0c, 0x3a3a40, 0x8a8a93, 0xf2f2f4, WHITE];
const THEME_WEIGHTS: [f32; 6] = [68., 56., 56., 56., 80., 68.];
const FONT_WEIGHTS: [f32; 5] = [112., 40., 86., 84., 62.];
const MODES: [DockMode; 5] = [
    DockMode::Floating,
    DockMode::Island,
    DockMode::MiniLeft,
    DockMode::MiniRight,
    DockMode::IslandTop,
];
const DOCK_NAMES: &[&str] = &["自由悬浮", "任务栏灵动岛", "左吸边 Mini", "右吸边 Mini", "顶部灵动岛"];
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
const FULL: Box2 = Box2 {
    x: 0.,
    y: 0.,
    w: 784.,
    h: 560.,
};
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Key {
    Width,
    Height,
    Radius,
    Alpha,
    ThemeKey,
    Bg,
    TitleColor,
    ArtistColor,
    Accent,
    FontKey,
    Style,
    UiScale,
    Family,
    TitleSize,
    ArtistSize,
    Dock,
    X,
    Y,
    OffsetX,
    OffsetY,
    Snap,
    Peek,
    Distance,
    DurationSec,
    IslandWidth,
    Mini,
    Fps,
    App,
    Fallback,
    Spectrum,
    Progress,
    Through,
    AlwaysOnTop,
    HideOnFullscreen,
    Transition,
    MiniScale,
}
use Key::*;
#[derive(Clone, Copy)]
enum Kind {
    Number,
    Text,
    Slider(f32, f32, f32),
    Color,
    Switch,
    Segments,
}
use Kind::*;
#[derive(Clone, Copy)]
struct Row {
    key: Key,
    label: &'static str,
    page: usize,
    line: usize,
    col: u8,
    kind: Kind,
}
macro_rules! row {
    ($key:ident,$label:literal,$page:literal,$line:literal,$col:literal,$kind:expr) => {
        Row {
            key: $key,
            label: $label,
            page: $page,
            line: $line,
            col: $col,
            kind: $kind,
        }
    };
}
const ROWS: &[Row] = &[
    row!(Width, "画布宽度", 0, 0, 1, Number),
    row!(Height, "画布高度", 0, 0, 2, Number),
    row!(Radius, "圆角", 0, 1, 0, Slider(0., 48., 1.)),
    row!(Alpha, "不透明度", 0, 2, 0, Slider(0., 255., 1.)),
    row!(ThemeKey, "配色主题", 0, 3, 0, Segments),
    row!(Bg, "背景色", 0, 4, 1, Color),
    row!(TitleColor, "歌名色", 0, 4, 2, Color),
    row!(ArtistColor, "歌手色", 0, 5, 1, Color),
    row!(Accent, "强调色", 0, 5, 2, Color),
    row!(FontKey, "字体预设", 0, 6, 0, Segments),
    row!(Style, "主卡样式", 0, 7, 0, Segments),
    row!(UiScale, "整体缩放", 0, 8, 0, Slider(0.75, 1.60, 0.01)),
    row!(Family, "字体名称", 1, 0, 0, Text),
    row!(TitleSize, "歌名字号", 1, 1, 0, Slider(10., 32., 0.5)),
    row!(ArtistSize, "歌手字号", 1, 2, 0, Slider(8., 24., 0.5)),
    row!(Dock, "停靠形态", 2, 0, 0, Segments),
    row!(X, "位置 X", 2, 1, 1, Number),
    row!(Y, "位置 Y", 2, 1, 2, Number),
    row!(OffsetX, "岛偏移 X", 2, 2, 1, Number),
    row!(OffsetY, "岛偏移 Y", 2, 2, 2, Number),
    row!(Snap, "边缘吸附", 2, 3, 1, Switch),
    row!(Peek, "切歌展开", 2, 3, 2, Switch),
    row!(Distance, "吸附距离", 2, 4, 0, Slider(0., 96., 1.)),
    row!(DurationSec, "展开时长", 2, 5, 0, Slider(0., 15., 0.1)),
    row!(IslandWidth, "胶囊宽度", 2, 6, 0, Slider(176., 300., 1.)),
    row!(Mini, "Mini 形态", 2, 7, 0, Segments),
    row!(Fps, "帧率档位", 3, 0, 0, Segments),
    row!(App, "首选播放器", 3, 1, 0, Text),
    row!(Fallback, "允许回退到其他播放器", 3, 2, 0, Switch),
    row!(Spectrum, "显示频谱", 3, 3, 1, Switch),
    row!(Progress, "显示进度条", 3, 3, 2, Switch),
    row!(Through, "鼠标穿透", 3, 4, 0, Switch),
    row!(AlwaysOnTop, "窗口置顶", 3, 5, 0, Switch),
    row!(HideOnFullscreen, "全屏时隐藏", 3, 6, 0, Switch),
    row!(Transition, "封面转场", 0, 9, 0, Segments),
    row!(MiniScale, "Mini 缩放", 2, 8, 0, Slider(MIN_MINI_SCALE, MAX_MINI_SCALE, 0.01)),
];
impl Row {
    fn boxes(self) -> (Box2, Box2) {
        let (y, h) = if self.page == 0 {
            (238. + 26. * self.line as f32, 25.)
        } else if self.page == 2 {
            (240. + 29. * self.line as f32, 28.)
        } else {
            (240. + 36. * self.line as f32, 28.)
        };
        let (x, label, field, w) = match self.col {
            1 => (200., 76., 284., 188.),
            2 => (488., 76., 572., 188.),
            _ => (200., 152., 368., 392.),
        };
        (area(x, y, label, h), area(field, y, w, h))
    }
    fn edit(self) -> Box2 {
        let (_, r) = self.boxes();
        if matches!(self.kind, Color) {
            area(r.x + 40., r.y, 148., r.h)
        } else {
            r
        }
    }
}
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

    fn segment_weights(self) -> Option<&'static [f32]> {
        match self {
            ThemeKey => Some(&THEME_WEIGHTS),
            FontKey => Some(&FONT_WEIGHTS),
            _ => None,
        }
    }

    fn segment_bounds(self, r: Box2, index: usize) -> (f32, f32) {
        let inner = r.w - 8.;
        if let Some(weights) = self.segment_weights() {
            let total: f32 = weights.iter().sum();
            let before: f32 = weights.iter().take(index).sum();
            (r.x + 4. + inner * before / total, inner * weights[index] / total)
        } else {
            let width = inner / self.segment_names().len() as f32;
            (r.x + 4. + width * index as f32, width)
        }
    }

    fn row(self) -> Row {
        ROWS[self as usize]
    }
    fn value(self, c: &Config) -> String {
        match self {
            Transition => (c.cover_transition as usize).to_string(),
            Width => c.width.to_string(),
            Height => c.height.to_string(),
            Radius => c.corner_radius.to_string(),
            Alpha => c.bg_alpha.to_string(),
            ThemeKey => (c.theme as usize).to_string(),
            Bg => format!("#{:06X}", c.bg_color),
            TitleColor => format!("#{:06X}", c.title_color),
            ArtistColor => format!("#{:06X}", c.artist_color),
            Accent => format!("#{:06X}", c.accent_color),
            FontKey => (c.font as usize).to_string(),
            Style => (c.card_style as usize).to_string(),
            UiScale => format!("{:.2}", c.ui_scale),
            MiniScale => format!("{:.2}", c.mini_scale),
            Family => c.font_family.to_string(),
            TitleSize => c.title_size.to_string(),
            ArtistSize => c.artist_size.to_string(),
            Dock => (c.dock_mode as usize).to_string(),
            Mini => (c.mini_style as usize).to_string(),
            X => c.x.to_string(),
            Y => c.y.to_string(),
            OffsetX => c.island_offset_x.to_string(),
            OffsetY => c.island_offset_y.to_string(),
            Snap => c.edge_snap_enabled.to_string(),
            Peek => c.peek_on_track_change.to_string(),
            Distance => c.edge_snap_distance.to_string(),
            DurationSec => c.peek_duration_sec.to_string(),
            IslandWidth => c.island_width.to_string(),
            Fps => (c.fps_mode as usize).to_string(),
            App => c.preferred_app.clone().unwrap_or_default(),
            Fallback => c.fallback_any_player.to_string(),
            Spectrum => c.spectrum_enabled.to_string(),
            Progress => c.progress_enabled.to_string(),
            Through => c.click_through.to_string(),
            AlwaysOnTop => c.always_on_top.to_string(),
            HideOnFullscreen => c.hide_on_fullscreen.to_string(),
        }
    }
    fn assign(self, c: &mut Config, v: &str) -> std::result::Result<(), String> {
        let v = v.trim();
        let bad = || format!("{}必须是有效整数。", self.row().label);
        match self {
            Width => {
                c.width = {
                    let n = v.parse().map_err(|_| bad())?;
                    if !(MIN_WIDTH..=MAX_WIDTH).contains(&n) {
                        return Err(format!("画布宽度必须在 {MIN_WIDTH} 到 {MAX_WIDTH} 之间。"));
                    }
                    n
                }
            }
            Height => {
                c.height = {
                    let n = v.parse().map_err(|_| bad())?;
                    if !(MIN_HEIGHT..=MAX_HEIGHT).contains(&n) {
                        return Err(format!("画布高度必须在 {MIN_HEIGHT} 到 {MAX_HEIGHT} 之间。"));
                    }
                    n
                }
            }
            Radius => {
                c.corner_radius = v
                    .parse::<f32>()
                    .ok()
                    .filter(|n| n.is_finite() && (MIN_CORNER_RADIUS..=MAX_CORNER_RADIUS).contains(n))
                    .ok_or_else(|| format!("圆角必须在 {MIN_CORNER_RADIUS} 到 {MAX_CORNER_RADIUS} 之间。"))?;
            }
            Alpha => c.bg_alpha = v.parse().map_err(|_| bad())?,
            ThemeKey => {
                let theme = *Theme::ALL
                    .get(v.parse::<usize>().map_err(|_| bad())?)
                    .ok_or_else(bad)?;
                c.apply_theme_preset(theme);
            }
            Bg => c.bg_color = color(v).ok_or("颜色必须使用 #RRGGBB 格式。")?,
            TitleColor => c.title_color = color(v).ok_or("颜色必须使用 #RRGGBB 格式。")?,
            ArtistColor => c.artist_color = color(v).ok_or("颜色必须使用 #RRGGBB 格式。")?,
            Accent => c.accent_color = color(v).ok_or("颜色必须使用 #RRGGBB 格式。")?,
            FontKey => {
                let preset = *FontPreset::ALL
                    .get(v.parse::<usize>().map_err(|_| bad())?)
                    .ok_or_else(bad)?;
                c.apply_font_preset(preset);
            }
            Mini => {
                c.mini_style = *MiniStyle::ALL
                    .get(v.parse::<usize>().map_err(|_| bad())?)
                    .ok_or_else(bad)?;
            }
            Transition => {
                c.cover_transition = *CoverTransition::ALL.get(v.parse::<usize>().map_err(|_| bad())?).ok_or_else(bad)?;
            }
            Style => {
                c.card_style = *CardStyle::ALL
                    .get(v.parse::<usize>().map_err(|_| bad())?)
                    .ok_or_else(bad)?
            }
            UiScale => {
                c.ui_scale = v
                    .parse::<f32>()
                    .ok()
                    .filter(|n| n.is_finite() && (MIN_UI_SCALE..=MAX_UI_SCALE).contains(n))
                    .ok_or_else(|| format!("整体缩放必须在 {MIN_UI_SCALE:.2} 到 {MAX_UI_SCALE:.2} 之间。"))?;
            }
            MiniScale => {
                c.mini_scale = v
                    .parse::<f32>()
                    .ok()
                    .filter(|n| (MIN_MINI_SCALE..=MAX_MINI_SCALE).contains(n))
                    .ok_or_else(|| format!("Mini 缩放必须在 {MIN_MINI_SCALE:.2} 到 {MAX_MINI_SCALE:.2} 之间。"))?;
            }
            Family => {
                if v.is_empty() || v.contains('\0') {
                    return Err("请输入字体名称。".into());
                }
                c.set_font_family(v.to_owned());
            }
            TitleSize => {
                c.title_size = v
                    .parse::<f32>()
                    .ok()
                    .filter(|n| n.is_finite() && (MIN_TITLE_SIZE..=MAX_TITLE_SIZE).contains(n))
                    .ok_or_else(|| format!("歌名字号必须在 {MIN_TITLE_SIZE} 到 {MAX_TITLE_SIZE} 之间。"))?;
            }
            ArtistSize => {
                c.artist_size = v
                    .parse::<f32>()
                    .ok()
                    .filter(|n| n.is_finite() && (MIN_ARTIST_SIZE..=MAX_ARTIST_SIZE).contains(n))
                    .ok_or_else(|| format!("歌手字号必须在 {MIN_ARTIST_SIZE} 到 {MAX_ARTIST_SIZE} 之间。"))?;
            }
            Dock => {
                c.dock_mode = *MODES
                    .get(v.parse::<usize>().map_err(|_| bad())?)
                    .ok_or_else(bad)?
            }
            X => c.x = v.parse().map_err(|_| bad())?,
            Y => c.y = v.parse().map_err(|_| bad())?,
            OffsetX => c.island_offset_x = v.parse().map_err(|_| bad())?,
            OffsetY => c.island_offset_y = v.parse().map_err(|_| bad())?,
            Snap => c.edge_snap_enabled = v.parse().map_err(|_| bad())?,
            Peek => c.peek_on_track_change = v.parse().map_err(|_| bad())?,
            Distance => {
                c.edge_snap_distance = v
                    .parse::<i32>()
                    .ok()
                    .filter(|n| (MIN_EDGE_SNAP_DISTANCE..=MAX_EDGE_SNAP_DISTANCE).contains(n))
                    .ok_or_else(|| format!("吸附距离必须在 {MIN_EDGE_SNAP_DISTANCE} 到 {MAX_EDGE_SNAP_DISTANCE} 之间。"))?;
            }
            DurationSec => {
                c.peek_duration_sec = v
                    .parse::<f32>()
                    .ok()
                    .filter(|n| n.is_finite() && (MIN_PEEK_DURATION_SEC..=MAX_PEEK_DURATION_SEC).contains(n))
                    .ok_or_else(|| format!("展开时长必须在 {MIN_PEEK_DURATION_SEC} 到 {MAX_PEEK_DURATION_SEC} 之间。"))?;
            }
            IslandWidth => {
                c.island_width = v
                    .parse::<i32>()
                    .ok()
                    .filter(|n| (MIN_ISLAND_WIDTH..=MAX_ISLAND_WIDTH).contains(n))
                    .ok_or_else(|| format!("胶囊宽度必须在 {MIN_ISLAND_WIDTH} 到 {MAX_ISLAND_WIDTH} 之间。"))?;
            }
            Fps => {
                c.fps_mode = *FpsMode::ALL
                    .get(v.parse::<usize>().map_err(|_| bad())?)
                    .ok_or_else(bad)?
            }
            App => c.preferred_app = (!v.is_empty()).then(|| v.to_owned()),
            Fallback => c.fallback_any_player = v.parse().map_err(|_| bad())?,
            Spectrum => c.spectrum_enabled = v.parse().map_err(|_| bad())?,
            Progress => c.progress_enabled = v.parse().map_err(|_| bad())?,
            Through => c.click_through = v.parse().map_err(|_| bad())?,
            AlwaysOnTop => c.always_on_top = v.parse().map_err(|_| bad())?,
            HideOnFullscreen => c.hide_on_fullscreen = v.parse().map_err(|_| bad())?,
        }
        Ok(())
    }
    fn live_ini_key(self) -> Option<&'static str> {
        match self {
            UiScale => Some("ui_scale"),
            MiniScale => Some("mini_scale"),
            IslandWidth => Some("island_width"),
            AlwaysOnTop => Some("always_on_top"),
            HideOnFullscreen => Some("hide_on_fullscreen"),
            _ => None,
        }
    }
    fn dim(self, c: &Config) -> bool {
        match self {
            IslandWidth => !matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop),
            OffsetX | OffsetY => c.dock_mode != DockMode::Island,
            Distance => !c.edge_snap_enabled,
            DurationSec => !c.peek_on_track_change,
            Fallback => c.preferred_app.is_none(),
            Bg | TitleColor | ArtistColor | Accent => c.theme == Theme::Ambient,
            _ => false,
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Hit {
    Field(Key),
    Swatch(Key),
    Segment(Key, usize),
    Nav(usize),
    Stage(usize),
    Button(usize),
    Close,
    Popup,
    Hex,
    Sv,
    Hue,
    Preset(usize),
}
const BUTTONS: [(&str, f32, f32); 4] = [
    ("恢复默认", 24., 104.),
    ("应用", 496., 88.),
    ("保存", 592., 88.),
    ("取消", 688., 72.),
];
fn pop_box(key: Key) -> Box2 {
    let (_, r) = key.row().boxes();
    area(
        if r.x < 400. { r.x + 36. } else { r.x - 204. },
        (r.y + r.h / 2. - 124.).clamp(48., 248.),
        200.,
        248.,
    )
}
fn rgb(h: f32, s: f32, v: f32) -> u32 {
    let channel = |n: f32| {
        let k = (n + h / 60.) % 6.;
        ((v - v * s * k.min(4. - k).clamp(0., 1.)) * 255.).round() as u32
    };
    channel(5.) << 16 | channel(3.) << 8 | channel(1.)
}
fn hsv(c: u32, old: f32) -> [f32; 3] {
    let (r, g, b) = (
        ((c >> 16) & 255) as f32 / 255.,
        ((c >> 8) & 255) as f32 / 255.,
        (c & 255) as f32 / 255.,
    );
    let v = r.max(g).max(b);
    let d = v - r.min(g).min(b);
    let h = if d == 0. {
        old
    } else {
        60. * (if v == r {
            (g - b) / d
        } else if v == g {
            (b - r) / d + 2.
        } else {
            (r - g) / d + 4.
        })
        .rem_euclid(6.)
    };
    [h, if v == 0. { 0. } else { d / v }, v]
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
    Popup,
    Stage,
    Scale,
    Preview,
    PreviewStyle,
    StageDim,
}

struct Ui {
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
    manual: Option<bool>,
    focus: Option<Hit>,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    popup: Option<Key>,
    popup_open: bool,
    hsv: [f32; 3],
    editing: Option<(Key, bool)>,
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
        Self {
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
            manual: None,
            focus: None,
            hover: None,
            pressed: None,
            popup: None,
            popup_open: false,
            hsv: [0.; 3],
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
    fn anim(&mut self, id: Motion, to: f32, omega: f32, initial: f32) -> f32 {
        let sp = self
            .springs
            .entry(id)
            .or_insert_with(|| Spring::fixed(initial, self.now));
        self.moving |= sp.update(to, omega, self.now);
        sp.value
    }
    fn change_page(&mut self, page: usize) {
        if self.page != page {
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
        self.springs.insert(Motion::Preview, Spring::fixed(0., Instant::now()));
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
                if let Some(pk) = self.popup {
                    self.hsv = hsv(color(&pk.value(&self.draft)).unwrap_or(0), self.hsv[0]);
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
        self.hsv = hsv(color(&key.value(&self.draft)).unwrap_or(0), 0.);
    }
    fn targets(&self) -> Vec<(Hit, Box2)> {
        let mut out = Vec::new();
        for row in ROWS.iter().filter(|r| r.page == self.page) {
            let (_, r) = row.boxes();
            match row.kind {
                Color if row.key.dim(&self.draft) => (),
                Color => {
                    out.push((Hit::Swatch(row.key), area(r.x, r.y, 32., r.h)));
                    out.push((Hit::Field(row.key), row.edit()));
                }
                Segments => {
                    let count = row.key.segment_names().len();
                    for i in 0..count {
                        let (sx, sw) = row.key.segment_bounds(r, i);
                        out.push((Hit::Segment(row.key, i), area(sx, r.y, sw, r.h)));
                    }
                }
                Slider(..) => out.push((
                    Hit::Field(row.key),
                    area(r.x, r.y + (r.h - 24.) / 2., 320., 24.),
                )),
                Switch => out.push((Hit::Field(row.key), area(r.x + r.w - 40., r.y, 44., r.h))),
                _ => out.push((Hit::Field(row.key), r)),
            }
        }
        for i in 0..4 {
            out.push((Hit::Nav(i), area(12., 56. + 40. * i as f32, 152., 36.)));
        }
        for (i, (_, x, w)) in BUTTONS.iter().enumerate() {
            out.push((Hit::Button(i), area(*x, 516., *w, 32.)));
        }
        out.push((Hit::Close, area(724., 2., 36., 36.)));
        for i in 0..2 {
            out.push((Hit::Stage(i), area(664. + 44. * i as f32, 52., 44., 28.)));
        }
        if let Some(k) = self.popup.filter(|_| self.popup_open) {
            let p = pop_box(k);
            out.push((Hit::Popup, p));
            for (id, r) in [
                (Hit::Sv, area(16., 16., 144., 144.)),
                (Hit::Hue, area(172., 16., 12., 144.)),
                (Hit::Hex, area(16., 172., 168., 28.)),
            ] {
                out.push((id, r.offset(p.x, p.y)));
            }
            for i in 0..6 {
                out.push((
                    Hit::Preset(i),
                    area(p.x + 16. + 28. * i as f32, p.y + 212., 20., 20.),
                ));
            }
        }
        out
    }
    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.targets()
            .into_iter()
            .rev()
            .find(|(_, r)| r.at(x, y))
            .map(|(id, _)| id)
    }
    fn drag(&mut self, id: Hit, x: f32, y: f32) {
        match id {
            Hit::Field(k) => {
                if let Slider(min, max, step) = k.row().kind {
                    let fraction = ((x - 368.) / 320.).clamp(0., 1.);
                    let value = min + ((max - min) * fraction / step).round() * step;
                    self.set(k, ((value * 100.).round() / 100.).to_string());
                }
            }
            Hit::Sv | Hit::Hue => {
                if let Some(k) = self.popup {
                    let p = pop_box(k);
                    if id == Hit::Sv {
                        self.hsv[1] = ((x - p.x - 16.) / 144.).clamp(0., 1.);
                        self.hsv[2] = 1. - ((y - p.y - 16.) / 144.).clamp(0., 1.);
                    } else {
                        self.hsv[0] = 360. * ((y - p.y - 16.) / 144.).clamp(0., 1.);
                    }
                    let [h, s, v] = self.hsv;
                    self.set(k, format!("#{:06X}", rgb(h, s, v)));
                }
            }
            _ => (),
        }
    }
}

// All chrome coordinates are logical. Only the canvas converts them to physical pixels.
const STAGE_STOPS: [(u32, f32); 2] = [(0x08080a, 1.), (0x3a3a40, 1.)];
const HUE_STOPS: [(u32, f32); 7] = [
    (0xff0000, 1.),
    (0xffff00, 1.),
    (0x00ff00, 1.),
    (0x00ffff, 1.),
    (0x0000ff, 1.),
    (0xff00ff, 1.),
    (0xff0000, 1.),
];
const SHADE_STOPS: [(u32, f32); 2] = [(0, 0.), (0, 1.)];

struct Canvas {
    brand_end: f32,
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
        let brand: Vec<u16> = "Cattleya".encode_utf16().collect();
        let layout = write.CreateTextLayout(&brand, &formats[3], 76. * s, 20. * s)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut metrics)?;
        let brand_end = 48. + metrics.width / s + 6.;
        Ok(Self {
            write,
            formats,
            masks: HashMap::new(),
            brand_end,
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
fn effects(u: &mut Ui, id: Hit) -> (f32, f32, f32) {
    let hover = u.hover == Some(id);
    let press = u.pressed == Some(id);
    let focus = u.focus == Some(id);
    (
        u.anim(
            Motion::Hover(id),
            flag(hover),
            if hover { 50. } else { 40. },
            0.,
        ),
        u.anim(
            Motion::Press(id),
            flag(press),
            if press {
                if matches!(id,Hit::Field(k) if matches!(k.row().kind,Slider(..))) {
                    60.
                } else {
                    70.
                }
            } else {
                40.
            },
            0.,
        ),
        u.anim(
            Motion::Focus(id),
            flag(focus),
            if focus { 40. } else { 34. },
            0.,
        ),
    )
}
unsafe fn button(
    g: &mut Canvas,
    surf: &mut Surface<'_>,
    u: &mut Ui,
    id: Hit,
    r: Box2,
    title: &str,
    primary: bool,
) {
    let (h, p, f) = effects(u, id);
    g.zoom(surf, 1. - 0.03 * p, r.x + r.w / 2. + g.dx, r.y + r.h / 2. + g.dy);
    let secondary = id == Hit::Button(1);
    let close = id == Hit::Close;
    g.fill(
        surf,
        r,
        8.,
        WHITE,
        if primary {
            0.92 + 0.08 * h
        } else {
            (if secondary { 0.05 } else { 0. }) + 0.06 * h + 0.10 * p
        },
    );
    if !primary && (!close || f > 0.) {
        g.stroke(surf, r, 8., WHITE, if close { 0.55 * f } else { 0.1 + 0.45 * f });
    }
    g.text(
        surf,
        r,
        title,
        if close { 5 } else { 0 },
        CENTER,
        if primary { WIN } else { WHITE },
        if primary || secondary {
            1.
        } else {
            0.62 + 0.38 * h
        },
    );
    g.zoom(surf, 1., 0., 0.);
}
unsafe fn field_box(g: &mut Canvas, surf: &mut Surface<'_>, u: &mut Ui, k: Key, id: Hit, r: Box2) {
    let (h, p, f) = effects(u, id);
    let invalid = u.error.as_ref().is_some_and(|e| e.0 == k);
    g.fill(surf, r, 6., WHITE, 0.05 + 0.03 * h + 0.02 * f + 0.04 * p);
    g.stroke(surf, r, 6., WHITE, if invalid { 0.55 } else { 0.10 + 0.45 * f });
    if u.editing != Some((k, id == Hit::Hex)) {
        g.text(
            surf,
            area(r.x + 10., r.y, r.w - 20., r.h),
            &u.value(k),
            0,
            LEFT,
            WHITE,
            1.,
        );
    }
}
unsafe fn row_draw(g: &mut Canvas, surf: &mut Surface<'_>, u: &mut Ui, row: Row) {
    let (label, r) = row.boxes();
    let k = row.key;
    let v = k.value(&u.draft);
    let dim = flag(k.dim(&u.draft));
    let dim = u.anim(Motion::Dim(k), dim, 30., dim);
    let parent = g.alpha;
    g.text(
        surf,
        label,
        row.label,
        0,
        LEFT,
        WHITE,
        if u.error.as_ref().is_some_and(|e| e.0 == k) {
            1.
        } else {
            0.62 * (1. - 0.45 * dim)
        },
    );
    g.alpha *= 1. - 0.55 * dim;
    match row.kind {
        Text | Number => field_box(g, surf, u, k, Hit::Field(k), r),
        Color => {
            let sw = area(r.x, r.y, 32., r.h);
            let (h, _, f) = effects(u, Hit::Swatch(k));
            g.fill(surf, sw, 6., color(&v).unwrap_or(0), 1.);
            g.stroke(surf, sw, 6., WHITE, 0.14 + 0.2 * h + 0.2 * f);
            field_box(g, surf, u, k, Hit::Field(k), row.edit());
        }
        Slider(min, max, _) => {
            let (h, p, f) = effects(u, Hit::Field(k));
            let val = v.parse::<f32>().unwrap_or(min);
            let width = 320. * ((val - min) / (max - min)).clamp(0., 1.);
            let cy = r.y + r.h / 2.;
            g.fill(surf, area(368., cy - 2., 320., 4.), 2., WHITE, 0.14);
            g.fill(surf, area(368., cy - 2., width, 4.), 2., WHITE, 0.92);
            let radius = 7. * (1. + 0.18 * p);
            let thumb = area(368. + width - radius, cy - radius, 2. * radius, 2. * radius);
            g.fill(surf, thumb, radius, WHITE, 0.92 + 0.08 * h);
            g.stroke(surf, thumb.inset(-2.), radius + 2., WHITE, 0.55 * f);
            let read = if k == DurationSec {
                format!("{val:.1} 秒")
            } else {
                v
            };
            g.text(
                surf,
                area(704., r.y, 56., r.h),
                &read,
                0,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                WHITE,
                1.,
            );
        }
        Switch => {
            let (h, p, f) = effects(u, Hit::Field(k));
            let to = flag(v == "true");
            let t = u.anim(Motion::Value(k), to, 30., to);
            let track = area(r.x + r.w - 36., r.y + (r.h - 20.) / 2., 36., 20.);
            g.fill(surf, track, 10., WHITE, 0.14 + 0.78 * t + 0.04 * h + 0.04 * p);
            let width = 16. + 4. * (1. - (2. * t - 1.).abs());
            let knob = area(
                track.x + 2. + 16. * t - (width - 16.) / 2.,
                track.y + 2.,
                width,
                16.,
            );
            g.fill(surf, knob, 8., WHITE, 0.62);
            g.fill(surf, knob, 8., WIN, t);
            g.stroke(surf, track.inset(-2.), 12., WHITE, 0.55 * f);
        }
        Segments => {
            let names = k.segment_names();
            let index = v.parse::<usize>().unwrap_or(0);
            let t = u.anim(Motion::Value(k), index as f32, 30., index as f32);
            let pad = if r.h < 27. { 3. } else { 4. };
            let seg_y = r.y + pad;
            let seg_h = r.h - 2. * pad;
            let font = if matches!(k, ThemeKey | FontKey) { 1 } else { 0 };
            let max_idx = names.len().saturating_sub(1);
            let clamped = t.clamp(0., max_idx as f32);
            let lo = clamped.floor() as usize;
            let hi = (lo + 1).min(max_idx);
            let frac = clamped - lo as f32;
            let (x0, w0) = k.segment_bounds(r, lo);
            let (x1, w1) = k.segment_bounds(r, hi);
            g.fill(surf, r, 6., WHITE, 0.05);
            g.fill(
                surf,
                area(mix(x0, x1, frac), seg_y, mix(w0, w1, frac), seg_h),
                6.,
                WHITE,
                0.92,
            );
            for (i, name) in names.iter().enumerate() {
                let id = Hit::Segment(k, i);
                let (h, press, f) = effects(u, id);
                let (sx, sw) = k.segment_bounds(r, i);
                let seg = area(sx, seg_y, sw, seg_h);
                g.fill(
                    surf,
                    seg,
                    6.,
                    WHITE,
                    if i != index {
                        0.06 * h + 0.04 * press
                    } else {
                        0.04 * press
                    },
                );
                g.text(
                    surf,
                    seg,
                    name,
                    font,
                    CENTER,
                    if i == index { WIN } else { WHITE },
                    if i == index { 1. } else { 0.62 },
                );
                g.stroke(surf, seg, 6., WHITE, 0.55 * f);
            }
        }
    }
    let until = u.pulses.get(&k).copied();
    let active = until.is_some_and(|end| end > u.now);
    let pulse = u.anim(
        Motion::Pulse(k),
        flag(active),
        if active { 40. } else { 14. },
        0.,
    );
    if pulse > 0. {
        g.stroke(surf, r.inset(-2.), 8., WHITE, 0.30 * pulse);
    }
    g.alpha = parent;
}
unsafe fn popup(g: &mut Canvas, surf: &mut Surface<'_>, u: &mut Ui) -> Result<()> {
    let Some(k) = u.popup else { return Ok(()) };
    let on = u.popup_open;
    let a = u.anim(Motion::Popup, flag(on), if on { 30. } else { 40. }, 0.);
    if a == 0. && !on {
        u.popup = None;
        return Ok(());
    }
    let p = pop_box(k);
    let (_, r) = k.row().boxes();
    g.layer(a, 0., 0.);
    g.fill(surf, area(176., 212., 608., 292.), 0., WIN, 0.30);
    g.zoom(surf, 0.96 + 0.04 * a, r.x + 32., r.y + r.h / 2.);
    g.fill(surf, p, 12., 0x1c1c20, 1.);
    g.stroke(surf, p, 12., WHITE, 0.16);
    let [h, s, v] = u.hsv;
    let tint = rgb(h, 1., 1.);
    let sv = g.rect(area(p.x + 16., p.y + 16., 144., 144.));
    surf.fill_linear_gradient(
        sv,
        6. * g.s,
        (sv.left, sv.top),
        (sv.right, sv.top),
        &[(WHITE, 1.), (tint, 1.)],
        a,
    );
    surf.fill_linear_gradient(
        sv,
        6. * g.s,
        (sv.left, sv.top),
        (sv.left, sv.bottom),
        &SHADE_STOPS,
        a,
    );
    let hue = g.rect(area(p.x + 172., p.y + 16., 12., 144.));
    surf.fill_linear_gradient(
        hue,
        6. * g.s,
        (hue.left, hue.top),
        (hue.left, hue.bottom),
        &HUE_STOPS,
        a,
    );
    let ring = area(
        p.x + 16. + 144. * s - 6.,
        p.y + 16. + 144. * (1. - v) - 6.,
        12.,
        12.,
    );
    g.stroke(surf, ring.inset(-1.), 7., 0, 0.35);
    g.stroke(surf, ring, 6., WHITE, 1.);
    g.stroke(surf, ring.inset(1. / g.s), 5., WHITE, 1.);
    let handle = area(p.x + 169., p.y + 14. + 144. * h / 360., 18., 4.);
    g.fill(surf, handle, 2., WHITE, 1.);
    g.stroke(surf, handle, 2., 0, 0.35);
    field_box(g, surf, u, k, Hit::Hex, area(p.x + 16., p.y + 172., 168., 28.));
    for (i, c) in PRESETS.iter().enumerate() {
        let sw = area(p.x + 16. + 28. * i as f32, p.y + 212., 20., 20.);
        g.fill(surf, sw, 4., *c, 1.);
        g.stroke(surf, sw, 4., WHITE, 0.14);
    }
    g.zoom(surf, 1., 0., 0.);
    g.layer(1., 0., 0.);
    Ok(())
}

// Two diagonal color studies keep the settings demonstration available without media.
fn preview_cover(colors: [[u8; 3]; 4]) -> std::sync::Arc<[u8]> {
    let mut bmp = [0u8; 70];
    bmp[..2].copy_from_slice(b"BM");
    bmp[2] = 70;
    bmp[10] = 54;
    bmp[14] = 40;
    bmp[18] = 2;
    bmp[22] = 2;
    bmp[26] = 1;
    bmp[28] = 24;
    for (i, [r, g, b]) in colors.into_iter().enumerate() {
        let offset = 54 + (i / 2) * 8 + (i % 2) * 3;
        bmp[offset..offset + 3].copy_from_slice(&[b, g, r]);
    }
    std::sync::Arc::from(&bmp[..])
}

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
    unsafe fn new(s: f32) -> Result<Self> {
        let canvas = crate::RENDERER.with(|r| {
            let slot = r.borrow();
            let card = slot.as_ref().ok_or(E_FAIL)?;
            Canvas::new(card, s)
        })?;
        let dib = Dib::new(SIZE {
            cx: (784. * s).round() as i32,
            cy: (560. * s).round() as i32,
        })?;
        let sample = MediaSnapshot {
            order: Default::default(),
            timeline: None,
            app: String::new(),
            status: "Playing",
            title: "ヒッチコック".into(),
            artist: "ヨルシカ".into(),
            album: String::new(),
            cover_bytes: preview_cover([[35, 62, 76], [50, 95, 105], [89, 146, 157], [194, 204, 169]]),
            cover_hash: 1,
        };
        Ok(Self {
            canvas,
            dib,
            sample,
            alternate: preview_cover([[102, 37, 45], [205, 101, 72], [244, 189, 130], [63, 44, 71]]),
            desktop: None,
            transition: None,
            font_check: None,
        })
    }
    unsafe fn capture(&mut self, src: RECT) {
        self.desktop = crate::RENDERER.with(|r| {
            r.try_borrow().ok().and_then(|v| {
                v.as_ref()
                    .and_then(|card| match card.snapshot_rect(src) {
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
        pixels.try_reserve_exact(len).map_err(|_| Error::from(E_OUTOFMEMORY))?;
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
        let shell = u.origin.lerp(FULL, t);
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
            Self::scene(&mut surf, &mut self.canvas, &self.sample, &self.alternate, &mut self.font_check, u)?;
        } else {
            surf.clear();
            let image_bounds = |img: &Image| crate::render::rect(0., 0., img.w as f32, img.h as f32);
            let desktop = self.desktop.as_ref().filter(|_| !u.far);
            let handoff = smooth(t / 0.36);
            // The exact desktop pixels sit below the fading settings snapshot.
            if let Some(img) = desktop.filter(|_| handoff < 1.) {
                surf.blit_image_rect(img, image_bounds(img), clip, 1.);
            }
            if let Some(snapshot) = &self.transition {
                let opacity = if desktop.is_some() { handoff } else { 1. };
                surf.blit_image_rect(snapshot, image_bounds(snapshot), clip, opacity);
            }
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
        surf.stroke_rounded_rect(clip, rad * s, WHITE, 0.08 * smooth(t / 0.24));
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
        g.layer(1., 0., 0.);
        g.fill(surf, FULL, 0., RAIL, 1.);
        g.fill(surf, area(176., 40., 608., 464.), 0., WIN, 1.);
        g.text(surf, area(48., 12., 76., 20.), "Cattleya", 3, LEFT, WHITE, 1.);
        g.text(
            surf,
            area(g.brand_end, 12., 76., 20.),
            "设置",
            4,
            LEFT,
            WHITE,
            0.38,
        );
        button(
            g,
            surf,
            u,
            Hit::Close,
            area(728., 4., 32., 32.),
            "\u{E711}",
            false,
        );
        g.fill(surf, area(176., 40., 1. / g.s, 464.), 0., WHITE, 0.06);
        let pos = u.anim(Motion::Nav, u.page as f32, 30., 0.);
        g.fill(surf, area(0., 64. + pos * 40., 4., 20.), 2., WHITE, 0.92);
        for (i, title) in PAGES.iter().enumerate() {
            let (h, p, f) = effects(u, Hit::Nav(i));
            let r = area(12., 56. + 40. * i as f32, 152., 36.);
            g.fill(
                surf,
                r,
                8.,
                WHITE,
                if u.page == i {
                    0.05
                } else {
                    0.04 * h + 0.04 * p
                },
            );
            g.stroke(surf, r, 8., WHITE, 0.55 * f);
            g.text(
                surf,
                area(24., r.y, 132., 36.),
                title,
                0,
                LEFT,
                WHITE,
                if u.page == i { 1. } else { 0.62 },
            );
        }
        let hint = u.hint.is_some_and(|end| end > u.now);
        let a = u.anim(Motion::Notice, flag(hint), if hint { 40. } else { 14. }, 0.);
        g.fill(surf, area(148., 152., 4., 4.), 2., WHITE, a * 0.92);
        g.text(
            surf,
            area(24., 476., 140., 20.),
            concat!("v", env!("CARGO_PKG_VERSION")),
            1,
            LEFT,
            WHITE,
            0.38,
        );
        let well = area(200., 52., 560., 144.);
        let rect = g.rect(well);
        surf.fill_linear_gradient(
            rect,
            12. * g.s,
            (rect.left, rect.bottom),
            (rect.right, rect.top),
            &STAGE_STOPS,
            1.,
        );
        g.stroke(surf, well, 12., WHITE, 0.08);
        let mut c = u.draft.clone();
        if u.preview_mini && !c.dock_mode.is_mini() {
            c.dock_mode = DockMode::MiniRight;
        }
        let desired_style = c.card_style;
        let mut style_alpha = u.anim(Motion::PreviewStyle, flag(u.preview_style == desired_style), 48., 1.);
        if style_alpha == 0. && u.preview_style != desired_style {
            u.preview_style = desired_style;
            style_alpha = u.anim(Motion::PreviewStyle, 1., 48., 0.);
        }
        c.card_style = u.preview_style;
        let preview = u.anim(Motion::Preview, 1., 32., 1.);
        let requested_font = c.effective_font_family().to_owned();
        if font_check.as_ref().map(|(f, _)| f) != Some(&requested_font) {
            let resolved = crate::RENDERER.with(|r| {
                r.borrow().as_ref().ok_or(E_FAIL)?.resolve_font_family(&requested_font)
            })?;
            *font_check = Some((requested_font, resolved));
        }
        let expanded = c.dock_mode.is_free() || u.manual.unwrap_or(u.page != 2);
        let m = u.anim(
            Motion::Stage,
            flag(expanded),
            if expanded { 24. } else { 18. },
            1.,
        );
        // Leave the preview header clear and fit the visible card rather than the full canvas.
        let preview_area = area(well.x + 12., well.y + 28., well.w - 24., well.h - 36.);
        let fit = |m| {
            let card = card_rect(&c, m, 1.);
            (preview_area.w / (card.right - card.left) as f32)
                .min(preview_area.h / (card.bottom - card.top) as f32)
        };
        let preferred = c.ui_scale * if u.page == 2 && !expanded { 1.65 } else { 1. };
        let goal = preferred.min(fit(flag(expanded)));
        let scale = u.anim(Motion::Scale, goal, 30., goal).min(fit(m))
            * mix(0.94, 1., style_alpha * preview);
        let caption = if goal >= 1. {
            "实时预览".to_string()
        } else {
            format!("缩放 {}%", (scale * 100.).round())
        };
        g.text(surf, area(216., 56., 110., 20.), &caption, 1, LEFT, WHITE, 0.38);
        let dim = flag(c.dock_mode.is_free());
        let d = u.anim(Motion::StageDim, dim, 30., dim);
        g.alpha *= 1. - 0.55 * d;
        g.fill(surf, area(664., 56., 88., 20.), 6., WHITE, 0.05);
        g.fill(surf, area(664. + (1. - m) * 44., 56., 44., 20.), 6., WHITE, 0.92);
        for (i, title) in ["展开", "折叠"].iter().enumerate() {
            let (h, _, f) = effects(u, Hit::Stage(i));
            let seg = area(664. + 44. * i as f32, 56., 44., 20.);
            g.fill(surf, seg, 6., WHITE, 0.06 * h);
            g.stroke(surf, seg, 6., WHITE, 0.55 * f);
            g.text(
                surf,
                seg,
                title,
                1,
                CENTER,
                if (i == 0) == expanded { WIN } else { WHITE },
                1.,
            );
        }
        let page = u.anim(Motion::Page, 1., 30., 1.);
        for (id, a, dx) in [
            (u.old_page, 1. - page, -12. * page),
            (u.page, page, 12. * (1. - page)),
        ] {
            if a <= 0. {
                continue;
            }
            g.layer(a, dx, 0.);
            g.text(surf, area(200., 212., 560., 24.), PAGES[id], 2, LEFT, WHITE, 1.);
            for row in ROWS.iter().filter(|r| r.page == id) {
                row_draw(g, surf, u, *row);
            }
        }
        g.layer(1., 0., 0.);
        g.fill(surf, area(0., 504., 784., 1. / g.s), 0., WHITE, 0.06);
        for (i, (title, x, w)) in BUTTONS.iter().enumerate() {
            button(g, surf, u, Hit::Button(i), area(*x, 516., *w, 32.), title, i == 2);
        }
        let dirty = u.dirty();
        if let Some((_, msg)) = &u.error {
            g.text(surf, area(144., 524., 16., 16.), "\u{E7BA}", 5, CENTER, WHITE, 1.);
            g.text(surf, area(164., 516., 320., 32.), msg, 0, LEFT, WHITE, 1.);
        } else if let Some((requested, (actual, true))) = font_check.as_ref() {
            let warning = 0xc9a46a;
            g.stroke(surf, area(149., 529., 6., 6.), 3., warning, 1.);
            g.text(
                surf,
                area(162., 516., 324., 32.),
                &format!("字体「{requested}」未安装 → 当前使用 {actual}"),
                1,
                LEFT,
                warning,
                1.,
            );
        } else {
            let mut msg = Vec::new();
            if dirty > 0 {
                g.fill(surf, area(148., 528., 8., 8.), 4., WHITE, 0.92);
                msg.push(format!("{dirty} 项修改未保存"));
            }
            if !u.notice.is_empty() {
                msg.push(u.notice.clone());
            }
            g.text(
                surf,
                area(162., 516., 324., 32.),
                &msg.join("  "),
                0,
                LEFT,
                WHITE,
                0.62,
            );
        }
        g.layer(1., 0., 0.);
        if style_alpha > 0. {
            let visible = card_rect(&c, m, g.s * scale);
            let w = (visible.right - visible.left) as f32;
            let h = (visible.bottom - visible.top) as f32;
            let x = preview_area.x * g.s + (preview_area.w * g.s - w) / 2.;
            let y = preview_area.y * g.s + (preview_area.h * g.s - h) / 2.;
            let (_, current) = crate::smtc::latest_snapshot();
            let mut preview_media = sample.clone();
            if u.alternate_cover && !u.closing {
                preview_media.cover_bytes = alternate.clone();
                preview_media.cover_hash = 2;
            } else if let Some(current) = current.as_ref().filter(|m| !m.cover_bytes.is_empty()) {
                preview_media.cover_bytes = current.cover_bytes.clone();
                preview_media.cover_hash = current.cover_hash;
            }
            let (x, y) = if (scale - goal).abs() < 1e-4 { (x.round(), y.round()) } else { (x, y) };
            let preview_dst = crate::render::rect(x, y, x + w, y + h);
            surf.set_opacity(style_alpha);
            let result = crate::RENDERER.with(|r| {
                r.borrow_mut().as_mut().ok_or(E_FAIL)?.preview(
                    surf,
                    &c,
                    g.s * goal,
                    m,
                    preview_dst,
                    &preview_media,
                    current.as_ref(),
                )
            });
            surf.set_opacity(1.);
            u.moving |= result?;
        }
        popup(g, surf, u)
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
    edits: Vec<(Option<Key>, HWND)>,
    timer: Cell<u32>,
    queued: Cell<bool>,
    programmatic: Cell<bool>,
    painting: Cell<bool>,
}
unsafe fn desktop(main: HWND) -> Result<(RECT, RECT)> {
    let mut bounds = RECT::default();
    GetWindowRect(main, &mut bounds)?;
    let m = crate::MORPH.get();
    let dpi = GetDpiForWindow(main);
    if dpi == 0 { return Err(Error::from_win32()); }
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
    fn edit(&self, key: Key, pop: bool) -> Option<HWND> {
        let want = if pop { None } else { Some(key) };
        self.edits.iter().find(|(k, _)| *k == want).map(|(_, h)| *h)
    }
    unsafe fn request(&self) {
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
    unsafe fn anchor(&self) -> Result<()> {
        let (screen, src) = desktop(self.main)?;
        let mut bounds = RECT::default();
        GetWindowRect(self.hwnd, &mut bounds)?;
        let s = self.scale.get();
        let w = ((screen.right as f64 - screen.left as f64) as f32 / s).clamp(1., 784.);
        let h = ((screen.bottom as f64 - screen.top as f64) as f32 / s).clamp(1., 560.);
        let x = (screen.left as f64 - bounds.left as f64) as f32 / s;
        let y = (screen.top as f64 - bounds.top as f64) as f32 / s;
        let origin = area(x.clamp(0., 784. - w), y.clamp(0., 560. - h), w, h);
        {
            let mut u = self.ui.borrow_mut();
            u.origin = origin;
            u.far = x + w <= 0.
                || x >= 784.
                || y + h <= 0.
                || y >= 560.
                || self.moved.get() && (x < 0. || y < 0. || x + w > 784. || y + h > 560.);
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
        let Some((key, popup)) = self.ui.borrow().editing else {
            return;
        };
        let Some(edit) = self.edit(key, popup) else {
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
        let result = (|| -> Result<(u32, bool)> {
            let mut gfx = self.graphics.borrow_mut();
            let (alpha, delay, done) = {
                let mut u = self.ui.borrow_mut();
                let alpha = gfx.draw(&mut u, first)?;
                let pending = u
                    .hint
                    .into_iter()
                    .chain(u.pulses.values().copied())
                    .filter(|end| *end > u.now)
                    .min();
                let delay = if u.moving {
                    10
                } else {
                    pending.map_or(0, |end| (end - u.now).as_millis() as u32 + 1)
                };
                (alpha, delay, u.closing && u.u.value == 0.)
            };
            self.composite_edit(&gfx.dib);
            gfx.dib.present_alpha(self.hwnd, alpha)?;
            Ok((delay, done))
        })();
        self.painting.set(false);
        let (delay, done) = result?;
        self.clock(delay)?;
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
        crate::warn("capture settings for close", self.graphics.borrow_mut().capture_transition(&mut self.ui.borrow_mut()));
        self.request();
    }
    unsafe fn show_edit(&self, k: Key, pop: bool) -> Result<()> {
        let Some(h) = self.edit(k, pop) else {
            return Ok(());
        };
        let (value, r) = {
            let mut u = self.ui.borrow_mut();
            if u.u.value < 1. || u.closing {
                return Ok(());
            }
            u.editing = Some((k, pop));
            (
                u.value(k),
                if pop {
                    let p = pop_box(k);
                    area(p.x + 16., p.y + 172., 168., 28.)
                } else {
                    k.row().edit()
                },
            )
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
        let Some((k, pop)) = editing else { return };
        if Some(h) != self.edit(k, pop) {
            return;
        }
        let mut buf = vec![0; GetWindowTextLengthW(h).max(0) as usize + 1];
        let len = GetWindowTextW(h, &mut buf);
        let text = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
        {
            let mut u = self.ui.borrow_mut();
            let validate = u.error.is_some();
            u.set(k, text);
            if matches!(k.row().kind, Color) {
                if let Some(c) = color(&u.value(k)) {
                    u.hsv = hsv(c, u.hsv[0]);
                } else if finish {
                    u.raw.remove(&k);
                }
            }
            if validate {
                u.error = u.invalid(self.main_dpi());
            }
            if finish {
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
        if let Some(h) = editing.and_then(|(k, p)| self.edit(k, p)) {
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
            {
                let mut u = self.ui.borrow_mut();
                u.change_page(k.row().page);
                u.focus = Some(Hit::Field(k));
                u.error = Some((k, msg));
            }
            if matches!(k.row().kind, Number | Text | Color) {
                crate::warn("focus invalid field", self.show_edit(k, false));
            }
            self.request();
            return;
        }
        let draft = self.ui.borrow().draft.clone();
        if let Err(e) = draft.save() {
            crate::log(format_args!("WARN saving settings: {e}"));
            self.ui.borrow_mut().error = Some((Width, format!("无法写入 config.ini：{e}")));
            self.request();
            return;
        }
        // No RefCell borrow crosses the synchronous reload and its external-sync callback.
        {
            let mut u = self.ui.borrow_mut();
            u.base = draft;
            u.raw.clear();
        }
        if SendMessageW(self.main, crate::WM_APP_RELOAD_CONFIG, WPARAM(0), LPARAM(0)).0 == 0 {
            self.ui.borrow_mut().notice = "配置已保存，主卡重载失败。".into();
            self.request();
            return;
        }
        crate::log(format_args!("Settings applied"));
        if close {
            self.close()
        } else {
            self.request()
        }
    }
    unsafe fn commit_live(&self, key: Key) {
        let Some(name) = key.live_ini_key() else { return };
        let value = {
            let u = self.ui.borrow();
            let value = key.value(&u.draft);
            if value == key.value(&u.base) { return; }
            value
        };
        if let Err(err) = crate::config::write_keys(&[(name, &value)]) {
            self.ui.borrow_mut().error = Some((key, format!("无法写入 config.ini：{err}")));
            return;
        }
        let _ = key.assign(&mut self.ui.borrow_mut().base, &value);
        if SendMessageW(self.main, crate::WM_APP_RELOAD_CONFIG, WPARAM(0), LPARAM(0)).0 == 0 {
            self.ui.borrow_mut().notice = "配置已保存，主卡重载失败。".into();
        }
    }
    unsafe fn select_segment(&self, key: Key, index: usize) {
        let mut u = self.ui.borrow_mut();
        u.set(key, index.to_string());
        match key {
            Transition => u.alternate_cover = !u.alternate_cover,
            Mini => {
                u.preview_mini = true;
                u.manual = Some(false);
            }
            Dock => u.preview_mini = false,
            _ => (),
        }
        let result = match key {
            ThemeKey => {
                let (bg, title, artist, accent) = u.draft.theme.preset_colors();
                crate::config::write_keys(&[
                    ("theme", u.draft.theme.as_str()),
                    ("bg_color", &format!("#{bg:06X}")),
                    ("title_color", &format!("#{title:06X}")),
                    ("artist_color", &format!("#{artist:06X}")),
                    ("accent_color", &format!("#{accent:06X}")),
                ])
            }
            FontKey => crate::config::write_keys(&[
                ("font", u.draft.font.as_str()),
                ("font_family", u.draft.font.family()),
            ]),
            _ => return,
        };
        if let Err(err) = result {
            u.error = Some((key, format!("无法写入 config.ini：{err}")));
            return;
        }
        let value = key.value(&u.draft);
        let _ = key.assign(&mut u.base, &value);
        drop(u);
        if SendMessageW(self.main, crate::WM_APP_RELOAD_CONFIG, WPARAM(0), LPARAM(0)).0 == 0 {
            self.ui.borrow_mut().notice = "配置已保存，主卡重载失败。".into();
        }
    }
    unsafe fn activate(&self, id: Hit) {
        match id {
            Hit::Close | Hit::Button(3) => self.close(),
            Hit::Button(1) | Hit::Button(2) => self.apply(id == Hit::Button(2)),
            Hit::Button(0) => {
                let mut u = self.ui.borrow_mut();
                u.draft = Config::default();
                u.raw.clear();
                u.popup_open = false;
                u.error = None;
                u.notice.clear();
            }
            Hit::Nav(i) => self.ui.borrow_mut().change_page(i),
            Hit::Stage(i) => self.ui.borrow_mut().manual = Some(i == 0),
            Hit::Segment(k, i) => self.select_segment(k, i),
            Hit::Swatch(k) => self.ui.borrow_mut().open_color(k),
            Hit::Hex => {
                let key = self.ui.borrow().popup;
                if let Some(k) = key {
                    crate::warn("edit popup color", self.show_edit(k, true));
                }
            }
            Hit::Field(k) => match k.row().kind {
                Color | Text | Number => crate::warn("edit field", self.show_edit(k, false)),
                Switch => {
                    {
                        let mut u = self.ui.borrow_mut();
                        let on = k.value(&u.draft) != "true";
                        u.set(k, on.to_string());
                    }
                    self.commit_live(k);
                }
                _ => (),
            },
            Hit::Preset(i) => {
                let mut u = self.ui.borrow_mut();
                if let Some(k) = u.popup {
                    u.hsv = hsv(PRESETS[i], u.hsv[0]);
                    u.set(k, format!("#{:06X}", PRESETS[i]));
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
            WM_LBUTTONDOWN => {
                self.blur();
                let _ = SetFocus(self.hwnd);
                {
                    let mut u = self.ui.borrow_mut();
                    if u.popup_open
                        && !matches!(
                            hit,
                            Some(Hit::Popup | Hit::Hex | Hit::Sv | Hit::Hue | Hit::Preset(_))
                        )
                    {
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
                    Some(Hit::Field(k)) if matches!(k.row().kind, Slider(..)) => self.commit_live(k),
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
                self.close();
            }
            return true;
        }
        if self.ui.borrow().u.value < 1. || self.ui.borrow().closing {
            return true;
        }
        if alt && (49..=52).contains(&v) {
            self.blur();
            self.ui.borrow_mut().change_page(v - 49);
            self.request();
            return true;
        }
        if ctrl && v == 13 {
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
                        matches!(h, Hit::Hex | Hit::Preset(_))
                    } else {
                        !matches!(h, Hit::Popup)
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
            self.ui.borrow_mut().focus = Some(id);
            if matches!(id, Hit::Hex)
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
                let next = (i + if v == 38 { 3 } else { 1 }) % 4;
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
                    self.commit_live(k);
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

fn copy_field(dst: &mut Config, src: &Config, key: Key) {
    match key {
        Width => dst.width = src.width,
        Height => dst.height = src.height,
        Radius => dst.corner_radius = src.corner_radius,
        Alpha => dst.bg_alpha = src.bg_alpha,
        ThemeKey => dst.theme = src.theme,
        Bg => dst.bg_color = src.bg_color,
        TitleColor => dst.title_color = src.title_color,
        ArtistColor => dst.artist_color = src.artist_color,
        Accent => dst.accent_color = src.accent_color,
        FontKey => dst.font = src.font,
        Transition => dst.cover_transition = src.cover_transition,
        Style => dst.card_style = src.card_style,
        UiScale => dst.ui_scale = src.ui_scale,
        Family => dst.font_family = src.font_family.clone(),
        TitleSize => dst.title_size = src.title_size,
        ArtistSize => dst.artist_size = src.artist_size,
        Dock => dst.dock_mode = src.dock_mode,
        Mini => dst.mini_style = src.mini_style,
        MiniScale => dst.mini_scale = src.mini_scale,
        X => dst.x = src.x,
        Y => dst.y = src.y,
        OffsetX => dst.island_offset_x = src.island_offset_x,
        OffsetY => dst.island_offset_y = src.island_offset_y,
        Snap => dst.edge_snap_enabled = src.edge_snap_enabled,
        Peek => dst.peek_on_track_change = src.peek_on_track_change,
        Distance => dst.edge_snap_distance = src.edge_snap_distance,
        DurationSec => dst.peek_duration_sec = src.peek_duration_sec,
        IslandWidth => dst.island_width = src.island_width,
        Fps => dst.fps_mode = src.fps_mode,
        App => dst.preferred_app = src.preferred_app.clone(),
        Fallback => dst.fallback_any_player = src.fallback_any_player,
        Spectrum => dst.spectrum_enabled = src.spectrum_enabled,
        Progress => dst.progress_enabled = src.progress_enabled,
        Through => dst.click_through = src.click_through,
        AlwaysOnTop => dst.always_on_top = src.always_on_top,
        HideOnFullscreen => dst.hide_on_fullscreen = src.hide_on_fullscreen,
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
            if u.popup == Some(k) {
                u.hsv = hsv(color(&ext_val).unwrap_or(0), u.hsv[0]);
            }
            u.pulses.insert(k, now + Duration::from_millis(200));
            if matches!(k, Dock | X | Y | IslandWidth | MiniScale) && u.page != 2 {
                u.hint = Some(now + Duration::from_millis(1200));
            }
            if let Some((ek, pop)) = u.editing {
                if ek == k {
                    replace_edit = Some((k, pop, ext_val));
                }
            }
        }
        if conflicts > 0 {
            u.notice = format!("外部配置已变更，已保留 {conflicts} 项未保存草稿。");
        }
    }
    if let Some((k, pop, value)) = replace_edit {
        if let Some(h) = p.edit(k, pop) {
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
    let s = GetDpiForWindow(main) as f32 / 96.;
    if s <= 0. {
        return Err(Error::from_win32());
    }
    let px = |v: f32| (v * s).round() as i32;
    let x = (((i64::from(screen.left) + i64::from(screen.right)) / 2) as i32)
        .saturating_sub(px(480.))
        .clamp(
            work.left,
            work.right.saturating_sub(px(784.)).max(work.left),
        );
    let y = (((i64::from(screen.top) + i64::from(screen.bottom)) / 2) as i32)
        .saturating_sub(px(124.))
        .clamp(work.top, work.bottom.saturating_sub(px(560.)).max(work.top));
    let hwnd = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_APPWINDOW,
        CLASS,
        w!("Cattleya 设置"),
        WS_POPUP,
        x,
        y,
        px(784.),
        px(560.),
        None,
        None,
        instance,
        None,
    )?;
    let result = (|| -> Result<()> {
        let mut edits = Vec::new();
        let fields = ROWS
            .iter()
            .filter(|r| matches!(r.kind, Color | Number | Text))
            .map(|r| Some(r.key))
            .chain(std::iter::once(None));
        for (i, key) in fields.enumerate() {
            let num = if matches!(key, Some(Width | Height)) {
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
            graphics: RefCell::new(Graphics::new(s)?),
            timer: Cell::new(0),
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
        WM_TIMER if w.0 == TIMER => p.request(),
        DRAW => {
            if let Err(e) = p.frame(false) {
                crate::log(format_args!("WARN settings frame: {e}"));
                // A lost software target can be rebuilt without invalidating edits.
                let recovery = (|| -> Result<()> {
                    *p.graphics.borrow_mut() = Graphics::new(p.scale.get())?;
                    p.anchor()?;
                    p.frame(false)
                })();
                if let Err(e) = recovery {
                    crate::log(format_args!("WARN settings recovery: {e}"));
                    p.restore();
                    crate::warn("close failed canvas", DestroyWindow(hwnd));
                }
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
                if p.ui
                    .try_borrow()
                    .is_ok_and(|u| u.u.value == 1. && !u.closing)
                    && y < 40.
                    && !area(724., 2., 36., 36.).at(x, y)
                {
                    return LRESULT(HTCAPTION as isize);
                }
            }
            return LRESULT(HTCLIENT as isize);
        }
        WM_NCLBUTTONDBLCLK => return LRESULT(0),
        WM_EXITSIZEMOVE => p.moved.set(true),
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEMOVE => p.pointer(msg, l),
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
                    let gfx = Graphics::new(s)?;
                    *p.graphics.borrow_mut() = gfx;
                    p.scale.set(s);
                    SetWindowPos(
                        hwnd,
                        None,
                        rect.left,
                        rect.top,
                        (784. * s).round() as i32,
                        (560. * s).round() as i32,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )?;
                    p.new_font()?;
                    p.anchor()?;
                    p.request();
                    Ok(())
                })();
                crate::warn("settings DPI", result);
            }
        }
        WM_CLOSE => p.close(),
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
