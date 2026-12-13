use std::{
    fs, io::{self, Write}, path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use windows::{core::HSTRING, Win32::Storage::FileSystem::MoveFileW};

const LEGACY_DEFAULT_COLORS: (u32, u32, u32, u32) = (0x141416, 0xFFFFFF, 0x8A8A93, 0xF2F2F4);
const LEGACY_DEFAULT_FONT_FAMILY: &str = "Microsoft YaHei UI";
pub(crate) const SEGOE_PRESET_FAMILY: &str = "Segoe UI Variable";

pub(crate) const MIN_WIDTH: i32 = 176;
pub(crate) const MAX_WIDTH: i32 = 1600;
pub(crate) const MIN_HEIGHT: i32 = 96;
pub(crate) const MAX_HEIGHT: i32 = 800;
pub(crate) const MIN_SETTINGS_WIDTH: i32 = 640;
pub(crate) const MIN_SETTINGS_HEIGHT: i32 = 420;
pub(crate) const MIN_CARD_SCALE: f32 = 0.75;
pub(crate) const MAX_CARD_SCALE: f32 = 1.60;
pub(crate) const MIN_ISLAND_SCALE: f32 = 0.75;
pub(crate) const MAX_ISLAND_SCALE: f32 = 1.25;
pub(crate) const MIN_MINI_SCALE: f32 = 0.75;
pub(crate) const MAX_MINI_SCALE: f32 = 1.60;
pub(crate) const MIN_ISLAND_WIDTH: i32 = 176;
pub(crate) const MAX_ISLAND_WIDTH: i32 = 300;
pub(crate) const MIN_CORNER_RADIUS: f32 = 0.0;
pub(crate) const MAX_CORNER_RADIUS: f32 = 28.0;
pub(crate) const MIN_TITLE_SIZE: f32 = 10.0;
pub(crate) const MAX_TITLE_SIZE: f32 = 32.0;
pub(crate) const MIN_ARTIST_SIZE: f32 = 8.0;
pub(crate) const MAX_ARTIST_SIZE: f32 = 24.0;
pub(crate) const MIN_EDGE_SNAP_DISTANCE: i32 = 0;
pub(crate) const MAX_EDGE_SNAP_DISTANCE: i32 = 96;
pub(crate) const MIN_PEEK_DURATION_SEC: f32 = 0.0;
pub(crate) const MAX_PEEK_DURATION_SEC: f32 = 15.0;
pub(crate) const MIN_CLIPBOARD_LIMIT: u32 = 10;
pub(crate) const MAX_CLIPBOARD_LIMIT: u32 = 100;

const TEMPLATE: &str = "\
# 窗口位置、展开画布尺寸与圆角（逻辑像素，按系统 DPI 自动缩放）
x=100
y=100
width=336
height=96
card_scale=1.0
island_scale=1.0
island_width=176
corner_radius=18

# 外观配色（theme: graphite | vinyl | studio | paper | amber | ambient | mist | sage | dusk | frost）
theme=graphite
bg_color=#18191B
bg_alpha=240
title_color=#E6E6E3
artist_color=#7D7F83
accent_color=#D8D8D4

# 字体与字号（font: segoe | inter | plex | noto_serif | consolas；Segoe 按系统版本选择）
font=segoe
font_family=Segoe UI Variable
cjk_font_family=
title_size=16
artist_size=12

# 频谱与进度条开关
spectrum_enabled=true
progress_enabled=true
fps_mode=adaptive

# 展开后的主卡样式（card_style: horizontal | portrait）
card_style=horizontal
# 贴边 Mini 形态（mini_style: capsule | tab | half_disc | vinyl）
mini_style=capsule
mini_scale=1.00
cover_transition=lens

# 停靠形态与切歌自动展开（dock_mode: floating | island | mini_left | mini_right | island_top | strip）
dock_mode=floating
edge_snap_enabled=true
edge_snap_distance=24
island_offset_x=12
island_offset_y=6
peek_on_track_change=true
peek_duration_sec=1.7

# 播放源匹配与鼠标穿透（preferred_app 留空表示通吃任意播放器）
preferred_app=
favorite_hotkey=Ctrl+Alt+L
fallback_any_player=true
# 网易云播放进度缺失时只读本地日志；CDP 端口 0 为关闭，启用时填 1024 至 65535
netease_log_progress=true
netease_cdp_port=0
click_through=false
always_on_top=true
autostart=false
hide_on_fullscreen=true

# 工具抽屉（剪贴板历史只保存在内存中，保留条数 10 至 100）
enable_todo=false
enable_clipboard=false
clipboard_limit=30

# Agent 额度：在 quota.ini 配置平台，仅切入额度页或手动刷新时查询
enable_quota=false

# 任务栏闪烁和本机 --notify 提醒。仅保留 30 条内存历史；详情含窗口标题或推送正文。
enable_notifications=false
# 读取当前账户新入库的 Windows 通知（实验，需同时打开提醒）；关闭详情不读取正文。
notifications_wpn_db=false
notifications_show_body=false

# 同步歌词（开启后向 LRCLIB 查询歌名、歌手和时长）
enable_lyrics=false
lyrics_in_island=true
lyrics_translation=true

# 设置窗界面状态（坐标留空表示居中）
settings_w=760
settings_h=500
settings_x=
settings_y=
settings_advanced=false
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DockMode { Floating, Island, MiniLeft, MiniRight, IslandTop, Strip }

impl DockMode {
    pub(crate) const ALL: [Self; 6] = [
        Self::Floating, Self::Island, Self::MiniLeft, Self::MiniRight, Self::IslandTop, Self::Strip,
    ];

    pub(crate) fn is_free(self) -> bool {
        self == Self::Floating
    }

    pub(crate) fn is_mini(self) -> bool {
        matches!(self, Self::MiniLeft | Self::MiniRight)
    }

    pub(crate) fn can_drag_folded(self) -> bool {
        self.is_mini() || self == Self::Strip
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Floating => "floating",
            Self::Island => "island",
            Self::MiniLeft => "mini_left",
            Self::MiniRight => "mini_right",
            Self::IslandTop => "island_top",
            Self::Strip => "strip",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CardStyle { Horizontal, Portrait }

impl CardStyle {
    pub(crate) const ALL: [Self; 2] = [Self::Horizontal, Self::Portrait];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Horizontal => "horizontal",
            Self::Portrait => "portrait",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MiniStyle {
    #[default]
    Capsule,
    Tab,
    HalfDisc,
    Vinyl,
}

impl MiniStyle {
    pub(crate) const ALL: [Self; 4] = [Self::Capsule, Self::Tab, Self::HalfDisc, Self::Vinyl];
    pub(crate) const LABELS: [&'static str; 4] = ["竖胶囊", "磁吸标签", "半张唱片", "旋转唱片"];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Capsule => "capsule",
            Self::Tab => "tab",
            Self::HalfDisc => "half_disc",
            Self::Vinyl => "vinyl",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoverTransition { Lens, Push, Swap, Shutter }

impl CoverTransition {
    pub(crate) const ALL: [Self; 4] = [Self::Lens, Self::Push, Self::Swap, Self::Shutter];
    pub(crate) const LABELS: [&'static str; 4] = ["镜头推近", "卡带推入", "唱片换盘", "快门开合"];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Lens => "lens",
            Self::Push => "push",
            Self::Swap => "swap",
            Self::Shutter => "shutter",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Theme {
    Graphite,
    Vinyl,
    Studio,
    Paper,
    Amber,
    Ambient,
    Mist,
    Sage,
    Dusk,
    Frost,
}

impl Theme {
    pub(crate) const ALL: [Self; 10] = [
        Self::Graphite,
        Self::Vinyl,
        Self::Studio,
        Self::Paper,
        Self::Amber,
        Self::Ambient,
        Self::Mist,
        Self::Sage,
        Self::Dusk,
        Self::Frost,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Graphite => "graphite",
            Self::Vinyl => "vinyl",
            Self::Studio => "studio",
            Self::Paper => "paper",
            Self::Amber => "amber",
            Self::Ambient => "ambient",
            Self::Mist => "mist",
            Self::Sage => "sage",
            Self::Dusk => "dusk",
            Self::Frost => "frost",
        }
    }

    pub(crate) const LABELS: [&'static str; 10] = [
        "深邃石墨",
        "黑胶炭",
        "监听室",
        "宣纸白",
        "琥珀 Hi-Fi",
        "封面氛围",
        "水雾蓝",
        "鼠尾草",
        "暮色紫",
        "霜白",
    ];

    pub(crate) const fn preset_alpha(self) -> u8 {
        match self {
            Self::Mist => 210,
            Self::Sage => 218,
            Self::Dusk => 212,
            Self::Frost => 226,
            _ => 240,
        }
    }

    pub(crate) const fn preset_colors(self) -> (u32, u32, u32, u32) {
        let palette = crate::render::ThemePalette::preset(self);
        (palette.card, palette.fg, palette.mut_fg, palette.ac)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FontPreset {
    Segoe,
    Inter,
    Plex,
    NotoSerif,
    Consolas,
}

impl FontPreset {
    pub(crate) const ALL: [Self; 5] = [
        Self::Segoe,
        Self::Inter,
        Self::Plex,
        Self::NotoSerif,
        Self::Consolas,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Segoe => "segoe",
            Self::Inter => "inter",
            Self::Plex => "plex",
            Self::NotoSerif => "noto_serif",
            Self::Consolas => "consolas",
        }
    }

    pub(crate) fn family(self) -> &'static str {
        match self {
            Self::Segoe => SEGOE_PRESET_FAMILY,
            Self::Inter => "Inter",
            Self::Plex => "IBM Plex Sans",
            Self::NotoSerif => "Noto Serif SC",
            Self::Consolas => "Consolas",
        }
    }

    pub(crate) const LABELS: [&'static str; 5] = [
        "系统 Segoe",
        "Inter",
        "IBM Plex Sans",
        "Noto Serif SC",
        "Consolas",
    ];

    pub(crate) fn from_family(family: &str) -> Option<Self> {
        let name = family.trim();
        Self::ALL.into_iter().find(|preset| {
            preset.family().eq_ignore_ascii_case(name)
                || (*preset == Self::Segoe && name.eq_ignore_ascii_case("Segoe UI Variable Text"))
        })
    }
}

#[derive(Clone, PartialEq)]
pub(crate) struct Config {
    pub fps_mode: FpsMode,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub card_scale: f32,
    pub island_scale: f32,
    pub island_width: i32,
    pub corner_radius: f32,
    pub theme: Theme,
    pub bg_color: u32,
    pub bg_alpha: u8,
    pub title_color: u32,
    pub artist_color: u32,
    pub accent_color: u32,
    pub font: FontPreset,
    pub font_family: String,
    pub cjk_font_family: String,
    pub title_size: f32,
    pub artist_size: f32,
    pub spectrum_enabled: bool,
    pub progress_enabled: bool,
    pub dock_mode: DockMode,
    pub cover_transition: CoverTransition,
    pub card_style: CardStyle,
    pub mini_style: MiniStyle,
    pub mini_scale: f32,
    pub edge_snap_enabled: bool,
    pub edge_snap_distance: i32,
    pub island_offset_x: i32,
    pub island_offset_y: i32,
    pub peek_on_track_change: bool,
    pub peek_duration_sec: f32,
    pub preferred_app: Option<String>,
    pub favorite_hotkey: String,
    pub netease_log_progress: bool,
    pub netease_cdp_port: u16,
    pub fallback_any_player: bool,
    pub click_through: bool,
    pub always_on_top: bool,
    pub autostart: bool,
    pub hide_on_fullscreen: bool,
    pub enable_todo: bool,
    pub enable_clipboard: bool,
    pub clipboard_limit: u32,
    pub enable_quota: bool,
    pub enable_notifications: bool,
    pub notifications_wpn_db: bool,
    pub notifications_show_body: bool,
    pub enable_lyrics: bool,
    pub lyrics_in_island: bool,
    pub lyrics_translation: bool,
    pub settings_w: i32,
    pub settings_h: i32,
    pub settings_x: Option<i32>,
    pub settings_y: Option<i32>,
    pub settings_advanced: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            fps_mode: FpsMode::Adaptive,
            x: 100,
            y: 100,
            width: 336,
            height: 96,
            card_scale: 1.0,
            island_scale: 1.0,
            island_width: 176,
            corner_radius: 18.0,
            theme: Theme::Graphite,
            bg_color: 0x18191B,
            bg_alpha: Theme::Graphite.preset_alpha(),
            title_color: 0xE6E6E3,
            artist_color: 0x7D7F83,
            accent_color: 0xD8D8D4,
            font: FontPreset::Segoe,
            font_family: SEGOE_PRESET_FAMILY.into(),
            cjk_font_family: String::new(),
            title_size: 16.0,
            artist_size: 12.0,
            spectrum_enabled: true,
            progress_enabled: true,
            dock_mode: DockMode::Floating,
            cover_transition: CoverTransition::Lens,
            card_style: CardStyle::Horizontal,
            mini_style: MiniStyle::default(),
            mini_scale: 1.0,
            edge_snap_enabled: true,
            edge_snap_distance: 24,
            island_offset_x: 12,
            island_offset_y: 6,
            peek_on_track_change: true,
            peek_duration_sec: 1.7,
            preferred_app: None,
            favorite_hotkey: "Ctrl+Alt+L".into(),
            netease_log_progress: true,
            netease_cdp_port: 0,
            fallback_any_player: true,
            click_through: false,
            always_on_top: true,
            autostart: false,
            hide_on_fullscreen: true,
            enable_todo: false,
            enable_clipboard: false,
            clipboard_limit: 30,
            enable_quota: false,
            enable_notifications: false,
            notifications_wpn_db: false,
            notifications_show_body: false,
            enable_lyrics: false,
            lyrics_in_island: true,
            lyrics_translation: true,
            settings_w: 760,
            settings_h: 500,
            settings_x: None,
            settings_y: None,
            settings_advanced: false,
        }
    }
}

pub(crate) fn app_data_dir() -> io::Result<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("Cattleya"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "APPDATA is not an absolute path"))
}

fn config_text() -> io::Result<(PathBuf, String)> {
    let path = app_data_dir()?.join("config.ini");
    let text = load_or_migrate(&path, &std::env::current_exe()?.with_file_name("config.ini"))?;
    Ok((path, text))
}

fn load_or_migrate(path: &Path, legacy: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => return Ok(text),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let text = match fs::read_to_string(legacy) {
        Ok(text) => text, // Preserve comments, unknown keys, BOM and line endings; leave the original intact.
        Err(err) if err.kind() == io::ErrorKind::NotFound => TEMPLATE.to_owned(),
        Err(err) => return Err(err),
    };
    match write_atomic(path, &text, false) {
        Ok(()) => Ok(text),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => fs::read_to_string(path),
        Err(err) => Err(err),
    }
}

// Publish only complete files. Unlike an ordinary save, the first migration must never replace a winner.
pub(crate) fn write_atomic(path: &Path, text: &str, replace: bool) -> io::Result<()> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let (temp, mut file) = loop {
        let n = SERIAL.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_extension(format!("{}.{}.tmp", std::process::id(), n));
        match fs::OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => break (temp, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };
    let written = file.write_all(text.as_bytes()).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| {
        if replace {
            fs::rename(&temp, path)
        } else {
            let from = HSTRING::from(temp.as_os_str());
            let to = HSTRING::from(path.as_os_str());
            unsafe { MoveFileW(&from, &to) }
                .map_err(|err| io::Error::from_raw_os_error(err.code().0 & 0xffff))
        }
    });
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

pub(crate) fn parse_netease_cdp_port(value: &str) -> Option<u16> {
    value.parse::<u16>().ok().filter(|&port| port == 0 || port >= 1024)
}

pub(crate) fn color(value: &str) -> Option<u32> {
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    u32::from_str_radix(hex, 16).ok()
}

impl Config {
    pub(crate) fn toolbox_enabled(&self) -> bool {
        self.enable_todo || self.enable_clipboard || self.enable_quota || self.enable_notifications
    }

    pub(crate) fn copy_modules_from(&mut self, other: &Self) {
        self.enable_todo = other.enable_todo;
        self.enable_clipboard = other.enable_clipboard;
        self.clipboard_limit = other.clipboard_limit;
        self.enable_quota = other.enable_quota;
        self.enable_notifications = other.enable_notifications;
        self.notifications_wpn_db = other.notifications_wpn_db;
        self.notifications_show_body = other.notifications_show_body;
        self.enable_lyrics = other.enable_lyrics;
        self.lyrics_in_island = other.lyrics_in_island;
        self.lyrics_translation = other.lyrics_translation;
    }

    pub(crate) fn apply_theme_preset(&mut self, theme: Theme) {
        // Follow preset opacity unless the user moved the independent slider.
        if self.bg_alpha == self.theme.preset_alpha() {
            self.bg_alpha = theme.preset_alpha();
        }
        self.theme = theme;
        let (bg, title, artist, accent) = theme.preset_colors();
        self.bg_color = bg;
        self.title_color = title;
        self.artist_color = artist;
        self.accent_color = accent;
    }

    pub(crate) fn has_custom_colors(&self) -> bool {
        (self.bg_color, self.title_color, self.artist_color, self.accent_color)
            != self.theme.preset_colors()
    }

    pub(crate) fn apply_font_preset(&mut self, preset: FontPreset) {
        self.font = preset;
        self.font_family = preset.family().to_owned();
    }

    pub(crate) fn set_font_family(&mut self, family: String) {
        if let Some(preset) = FontPreset::from_family(&family) {
            self.apply_font_preset(preset);
        } else {
            self.font_family = family;
        }
    }

    pub(crate) fn effective_font_family(&self) -> &str {
        let family = self.font_family.trim();
        if family.is_empty()
            || family.eq_ignore_ascii_case(LEGACY_DEFAULT_FONT_FAMILY)
            || FontPreset::from_family(family).is_some()
        {
            self.font.family()
        } else {
            family
        }
    }

    pub fn save(&self) -> io::Result<()> {
        let (path, original) = config_text()?;
        write_atomic(&path, &self.serialize(&original), true)
    }

    fn serialize(&self, original: &str) -> String {
        let values = [
            ("x", self.x.to_string()),
            ("y", self.y.to_string()),
            ("width", self.width.to_string()),
            ("height", self.height.to_string()),
            ("card_scale", self.card_scale.to_string()),
            ("island_scale", self.island_scale.to_string()),
            ("island_width", self.island_width.to_string()),
            ("corner_radius", self.corner_radius.to_string()),
            ("theme", self.theme.as_str().to_owned()),
            ("bg_color", format!("#{:06X}", self.bg_color)),
            ("bg_alpha", self.bg_alpha.to_string()),
            ("title_color", format!("#{:06X}", self.title_color)),
            ("artist_color", format!("#{:06X}", self.artist_color)),
            ("accent_color", format!("#{:06X}", self.accent_color)),
            ("font", self.font.as_str().to_owned()),
            ("font_family", self.font_family.to_string()),
            ("cjk_font_family", self.cjk_font_family.clone()),
            ("title_size", self.title_size.to_string()),
            ("artist_size", self.artist_size.to_string()),
            ("spectrum_enabled", self.spectrum_enabled.to_string()),
            ("progress_enabled", self.progress_enabled.to_string()),
            ("dock_mode", self.dock_mode.as_str().to_owned()),
            ("cover_transition", self.cover_transition.as_str().to_owned()),
            ("card_style", self.card_style.as_str().to_owned()),
            ("mini_style", self.mini_style.as_str().to_owned()),
            ("mini_scale", self.mini_scale.to_string()),
            ("edge_snap_enabled", self.edge_snap_enabled.to_string()),
            ("edge_snap_distance", self.edge_snap_distance.to_string()),
            ("island_offset_x", self.island_offset_x.to_string()),
            ("island_offset_y", self.island_offset_y.to_string()),
            ("peek_on_track_change", self.peek_on_track_change.to_string()),
            ("peek_duration_sec", self.peek_duration_sec.to_string()),
            ("preferred_app", self.preferred_app.clone().unwrap_or_default()),
            ("favorite_hotkey", self.favorite_hotkey.clone()),
            ("netease_log_progress", self.netease_log_progress.to_string()),
            ("netease_cdp_port", self.netease_cdp_port.to_string()),
            ("fallback_any_player", self.fallback_any_player.to_string()),
            ("click_through", self.click_through.to_string()),
            ("always_on_top", self.always_on_top.to_string()),
            ("autostart", self.autostart.to_string()),
            ("hide_on_fullscreen", self.hide_on_fullscreen.to_string()),
            ("enable_todo", self.enable_todo.to_string()),
            ("enable_clipboard", self.enable_clipboard.to_string()),
            ("clipboard_limit", self.clipboard_limit.clamp(MIN_CLIPBOARD_LIMIT, MAX_CLIPBOARD_LIMIT).to_string()),
            ("enable_quota", self.enable_quota.to_string()),
            ("enable_notifications", self.enable_notifications.to_string()),
            ("notifications_wpn_db", self.notifications_wpn_db.to_string()),
            ("notifications_show_body", self.notifications_show_body.to_string()),
            ("enable_lyrics", self.enable_lyrics.to_string()),
            ("lyrics_in_island", self.lyrics_in_island.to_string()),
            ("lyrics_translation", self.lyrics_translation.to_string()),
            ("fps_mode", self.fps_mode.as_str().to_owned()),
            ("settings_w", self.settings_w.clamp(MIN_SETTINGS_WIDTH, 3840).to_string()),
            ("settings_h", self.settings_h.clamp(MIN_SETTINGS_HEIGHT, 2160).to_string()),
            ("settings_x", self.settings_x.map_or_else(String::new, |x| x.to_string())),
            ("settings_y", self.settings_y.map_or_else(String::new, |y| y.to_string())),
            ("settings_advanced", self.settings_advanced.to_string()),
        ];
        replace_keys(original, &values.each_ref().map(|(key, value)| (*key, value.as_str())))
    }

    pub(crate) fn read_saved() -> io::Result<Self> {
        let (_, text) = config_text()?;
        Ok(Self::parse(&text, crate::log).0)
    }

    pub fn load() -> Self {
        let (_, text) = match config_text() {
            Ok(text) => text,
            Err(err) => {
                crate::log(format_args!("WARN config.ini: {err}; using defaults"));
                return Self::default();
            }
        };
        let (config, legacy_portrait) = Self::parse(&text, crate::log);
        if legacy_portrait {
            update_keys(&[("dock_mode", config.dock_mode.as_str()), ("card_style", config.card_style.as_str())]);
        }
        config
    }

    fn parse(text: &str, mut warn: impl FnMut(std::fmt::Arguments<'_>)) -> (Self, bool) {
        let mut config = Self::default();
        let defaults = Self::default();
        let mut legacy_portrait = false;
        let mut has_card_style = false;
        let mut has_card_scale = false;
        let mut loaded_bg = None;
        let mut loaded_alpha = None;
        let mut loaded_title = None;
        let mut loaded_artist = None;
        let mut loaded_accent = None;
        let mut font_valid = false;
        let mut has_font_family = false;
        for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') { continue; }
            let Some((key, value)) = line.split_once('=') else {
                warn(format_args!("WARN config.ini line {}: expected key=value", index + 1));
                continue;
            };
            let value = value.trim();
            let mut invalid = || warn(format_args!("WARN config.ini line {}: invalid {}; using default", index + 1, key));
            let mut read_color = || {
                let parsed = color(value);
                if parsed.is_none() { invalid(); }
                parsed
            };
            macro_rules! field {
                ($name:ident, $parsed:expr) => {
                    config.$name = $parsed.unwrap_or_else(|| {
                        invalid();
                        defaults.$name.clone()
                    })
                }
            }
            match key.trim() {
                "fps_mode" => field!(fps_mode, FpsMode::ALL.into_iter().find(|mode| mode.as_str() == value)),
                "x" => field!(x, value.parse::<i32>().ok()),
                "y" => field!(y, value.parse::<i32>().ok()),
                "width" => field!(width, value.parse::<i32>().ok().filter(|n| (MIN_WIDTH..=MAX_WIDTH).contains(n))),
                "height" => field!(height, value.parse::<i32>().ok().filter(|n| (MIN_HEIGHT..=MAX_HEIGHT).contains(n))),
                "scale" | "ui_scale" | "card_scale" => {
                    let explicit = key.trim() == "card_scale";
                    if explicit || !has_card_scale {
                        field!(card_scale, value.parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(MIN_CARD_SCALE, MAX_CARD_SCALE)));
                    }
                    has_card_scale |= explicit;
                }
                "island_scale" => field!(island_scale, value.parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(MIN_ISLAND_SCALE, MAX_ISLAND_SCALE))),
                "island_width" => field!(island_width, value.parse::<i32>().ok().map(|v| v.clamp(MIN_ISLAND_WIDTH, MAX_ISLAND_WIDTH))),
                "corner_radius" => field!(corner_radius, value.parse::<f32>().ok().filter(|n| n.is_finite()).map(|n| n.clamp(MIN_CORNER_RADIUS, MAX_CORNER_RADIUS))),
                "theme" => field!(theme, Theme::ALL.into_iter().find(|t| t.as_str() == value)),
                "bg_color" => loaded_bg = read_color(),
                "bg_alpha" => {
                    loaded_alpha = value.parse::<u8>().ok();
                    if loaded_alpha.is_none() { invalid(); }
                }
                "title_color" => loaded_title = read_color(),
                "artist_color" => loaded_artist = read_color(),
                "accent_color" => loaded_accent = read_color(),
                "font" => {
                    if let Some(preset) = FontPreset::ALL.into_iter().find(|p| p.as_str() == value) {
                        config.font = preset;
                        font_valid = true;
                    } else {
                        invalid();
                        config.font = defaults.font;
                        font_valid = false;
                    }
                }
                "font_family" => {
                    if !value.is_empty() && !value.contains('\0') {
                        config.font_family = value.to_owned();
                        has_font_family = true;
                    } else {
                        invalid();
                        config.font_family = defaults.font_family.clone();
                        has_font_family = false;
                    }
                }
                "cjk_font_family" => field!(cjk_font_family, (!value.contains('\0')).then(|| value.to_owned())),
                "title_size" => field!(title_size, value.parse::<f32>().ok().filter(|n| n.is_finite() && (MIN_TITLE_SIZE..=MAX_TITLE_SIZE).contains(n))),
                "artist_size" => field!(artist_size, value.parse::<f32>().ok().filter(|n| n.is_finite() && (MIN_ARTIST_SIZE..=MAX_ARTIST_SIZE).contains(n))),
                "spectrum_enabled" => field!(spectrum_enabled, value.parse::<bool>().ok()),
                "progress_enabled" => field!(progress_enabled, value.parse::<bool>().ok()),
                "dock_mode" => {
                    legacy_portrait = value == "portrait";
                    let mode = if legacy_portrait { "floating" } else { value };
                    field!(dock_mode, DockMode::ALL.into_iter().find(|m| m.as_str() == mode));
                }
                "mini_scale" => field!(mini_scale, value.parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(MIN_MINI_SCALE, MAX_MINI_SCALE))),
                "mini_style" => field!(mini_style, MiniStyle::ALL.into_iter().find(|style| style.as_str() == value)),
                "cover_transition" => field!(cover_transition, CoverTransition::ALL.into_iter().find(|t| t.as_str() == value)),
                "card_style" => {
                    has_card_style = true;
                    field!(card_style, CardStyle::ALL.into_iter().find(|style| style.as_str() == value));
                }
                "edge_snap_enabled" => field!(edge_snap_enabled, value.parse::<bool>().ok()),
                "edge_snap_distance" => field!(edge_snap_distance, value.parse::<i32>().ok().filter(|n| (MIN_EDGE_SNAP_DISTANCE..=MAX_EDGE_SNAP_DISTANCE).contains(n))),
                "island_offset_x" => field!(island_offset_x, value.parse::<i32>().ok()),
                "island_offset_y" => field!(island_offset_y, value.parse::<i32>().ok()),
                "peek_on_track_change" => field!(peek_on_track_change, value.parse::<bool>().ok()),
                "peek_duration_sec" => field!(peek_duration_sec, value.parse::<f32>().ok().filter(|n| n.is_finite() && (MIN_PEEK_DURATION_SEC..=MAX_PEEK_DURATION_SEC).contains(n))),
                "preferred_app" => config.preferred_app = (!value.is_empty()).then(|| value.to_owned()),
                "favorite_hotkey" => config.favorite_hotkey = value.to_owned(),
                "netease_log_progress" => field!(netease_log_progress, value.parse::<bool>().ok()),
                "netease_cdp_port" => field!(netease_cdp_port, parse_netease_cdp_port(value)),
                "fallback_any_player" => field!(fallback_any_player, value.parse::<bool>().ok()),
                "click_through" => field!(click_through, value.parse::<bool>().ok()),
                "always_on_top" => field!(always_on_top, value.parse::<bool>().ok()),
                "autostart" => field!(autostart, value.parse::<bool>().ok()),
                "hide_on_fullscreen" => field!(hide_on_fullscreen, value.parse::<bool>().ok()),
                "enable_todo" => field!(enable_todo, value.parse::<bool>().ok()),
                "enable_clipboard" => field!(enable_clipboard, value.parse::<bool>().ok()),
                "clipboard_limit" => field!(clipboard_limit, value.parse::<u32>().ok()
                    .map(|n| n.clamp(MIN_CLIPBOARD_LIMIT, MAX_CLIPBOARD_LIMIT))),
                "enable_quota" => field!(enable_quota, value.parse::<bool>().ok()),
                "enable_notifications" => field!(enable_notifications, value.parse::<bool>().ok()),
                "notifications_db_fallback" => {} // Obsolete option, removed on the next save.
                "notifications_wpn_db" => field!(notifications_wpn_db, value.parse::<bool>().ok()),
                "notifications_show_body" => field!(notifications_show_body, value.parse::<bool>().ok()),
                "enable_lyrics" => field!(enable_lyrics, value.parse::<bool>().ok()),
                "lyrics_in_island" => field!(lyrics_in_island, value.parse::<bool>().ok()),
                "lyrics_translation" => field!(lyrics_translation, value.parse::<bool>().ok()),
                "settings_w" => field!(settings_w, value.parse::<i32>().ok().map(|v| v.clamp(MIN_SETTINGS_WIDTH, 3840))),
                "settings_h" => field!(settings_h, value.parse::<i32>().ok().map(|v| v.clamp(MIN_SETTINGS_HEIGHT, 2160))),
                "settings_x" => field!(settings_x, if value.is_empty() { Some(None) } else { value.parse::<i32>().ok().map(Some) }),
                "settings_y" => field!(settings_y, if value.is_empty() { Some(None) } else { value.parse::<i32>().ok().map(Some) }),
                "settings_advanced" => field!(settings_advanced, value.parse::<bool>().ok()),
                "settings_preview_collapsed" => {}, // Removed; accept older config files.
                _ => warn(format_args!("WARN config.ini line {}: unknown key {key}", index + 1)),
            }
        }
        let matches_palette = |palette: (u32, u32, u32, u32)| {
            (loaded_bg.is_none() || loaded_bg == Some(palette.0))
                && (loaded_title.is_none() || loaded_title == Some(palette.1))
                && (loaded_artist.is_none() || loaded_artist == Some(palette.2))
                && (loaded_accent.is_none() || loaded_accent == Some(palette.3))
        };
        let is_preset_or_legacy = matches_palette(LEGACY_DEFAULT_COLORS)
            || Theme::ALL.into_iter().any(|t| matches_palette(t.preset_colors()));
        if is_preset_or_legacy {
            config.apply_theme_preset(config.theme);
        } else {
            let preset = config.theme.preset_colors();
            config.bg_color = loaded_bg.unwrap_or(preset.0);
            config.title_color = loaded_title.unwrap_or(preset.1);
            config.artist_color = loaded_artist.unwrap_or(preset.2);
            config.accent_color = loaded_accent.unwrap_or(preset.3);
        }
        config.bg_alpha = loaded_alpha.unwrap_or_else(|| config.theme.preset_alpha());
        let custom_family = has_font_family
            && font_valid
            && !config.font_family.eq_ignore_ascii_case(LEGACY_DEFAULT_FONT_FAMILY)
            && FontPreset::from_family(&config.font_family).is_none();
        if !custom_family {
            config.font_family = config.font.family().to_owned();
        }
        if legacy_portrait && !has_card_style {
            config.card_style = CardStyle::Portrait;
        }
        (config, legacy_portrait)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FpsMode { Adaptive, Native, Fps60, Fps30 }

impl FpsMode {
    pub const ALL: [Self; 4] = [Self::Adaptive, Self::Native, Self::Fps60, Self::Fps30];
    pub fn as_str(self) -> &'static str {
        match self { Self::Adaptive => "adaptive", Self::Native => "native", Self::Fps60 => "60", Self::Fps30 => "30" }
    }
}

pub(crate) fn write_keys(pairs: &[(&str, &str)]) -> io::Result<()> {
    let (path, original) = config_text()?;
    write_atomic(&path, &replace_keys(&original, pairs), true)
}

fn replace_keys(original: &str, pairs: &[(&str, &str)]) -> String {
    let mut updated = String::new();
    let mut seen = vec![false; pairs.len()];
    for line in original.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        if let Some((key, _)) = body.split_once('=') {
            let name = key.trim_start_matches('\u{feff}').trim();
            if name == "notifications_db_fallback" {
                if key.starts_with('\u{feff}') { updated.push('\u{feff}'); }
                continue;
            }
            if let Some(i) = pairs.iter().position(|(k, _)| *k == name) {
                updated.push_str(key);
                updated.push('=');
                updated.push_str(pairs[i].1);
                updated.push_str(&line[body.len()..]);
                seen[i] = true;
                continue;
            }
        }
        updated.push_str(line);
    }
    let newline = if original.contains("\r\n") { "\r\n" } else { "\n" };
    for ((key, value), found) in pairs.iter().zip(seen) {
        if found { continue; }
        if !updated.is_empty() && !updated.ends_with('\n') { updated.push_str(newline); }
        updated.push_str(&format!("{key}={value}{newline}"));
    }
    updated
}

pub(crate) fn update_keys(pairs: &[(&str, &str)]) {
    if let Err(err) = write_keys(pairs) { crate::log(format_args!("WARN saving config.ini: {err}")); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lyrics_are_opt_in_and_display_preferences_round_trip_independently() {
        for original in ["", TEMPLATE, "# legacy\r\nprogress_enabled=true"] {
            let (mut c, _) = Config::parse(original, |w| panic!("{w}"));
            assert!(!c.enable_lyrics && c.lyrics_in_island && c.lyrics_translation);
            for (enabled, island, translation) in [(true, false, true), (true, true, false), (false, false, false)] {
                c.enable_lyrics = enabled;
                c.lyrics_in_island = island;
                c.lyrics_translation = translation;
                let text = c.serialize(original);
                let (saved, _) = Config::parse(&text, |w| panic!("{w}"));
                assert_eq!((saved.enable_lyrics, saved.lyrics_in_island, saved.lyrics_translation),
                    (enabled, island, translation));
                assert_eq!(saved.serialize(&text), text);
            }
        }
    }

    #[test]
    fn invalid_lyrics_flags_warn_and_never_opt_in() {
        let mut warnings = Vec::new();
        let ini = "enable_lyrics=true\nenable_lyrics=1\nlyrics_in_island=no\nlyrics_translation=";
        let (c, _) = Config::parse(ini, |w| warnings.push(w.to_string()));
        assert!(!c.enable_lyrics && c.lyrics_in_island && c.lyrics_translation);
        assert_eq!(warnings, [
            "WARN config.ini line 2: invalid enable_lyrics; using default",
            "WARN config.ini line 3: invalid lyrics_in_island; using default",
            "WARN config.ini line 4: invalid lyrics_translation; using default",
        ]);
    }

    #[test]
    fn netease_settings_default_and_round_trip_with_legacy_ini() {
        for original in ["", TEMPLATE, "# legacy\r\npreferred_app=cloudmusic.exe"] {
            let (mut c, _) = Config::parse(original, |w| panic!("{w}"));
            assert!(c.netease_log_progress);
            assert_eq!(c.netease_cdp_port, 0);
            for (log_progress, port) in [(false, 1024), (true, 9223), (true, 65535), (false, 0)] {
                c.netease_log_progress = log_progress;
                c.netease_cdp_port = port;
                let text = c.serialize(original);
                let (saved, _) = Config::parse(&text, |w| panic!("{w}"));
                assert_eq!(saved.netease_log_progress, log_progress);
                assert_eq!(saved.netease_cdp_port, port);
                assert_eq!(saved.serialize(&text), text);
            }
        }
    }

    #[test]
    fn invalid_netease_port_disables_cdp_even_after_a_valid_assignment() {
        for invalid in ["", "1", "1023", "65536", "-1", "9.5", "localhost:9223"] {
            let mut warnings = Vec::new();
            let ini = format!("netease_cdp_port=9223\nnetease_cdp_port={invalid}\nnetease_log_progress=no");
            let (c, _) = Config::parse(&ini, |w| warnings.push(w.to_string()));
            assert_eq!(c.netease_cdp_port, 0);
            assert!(c.netease_log_progress);
            assert_eq!(warnings, [
                "WARN config.ini line 2: invalid netease_cdp_port; using default",
                "WARN config.ini line 3: invalid netease_log_progress; using default",
            ]);
        }
    }

    #[test]
    fn cjk_font_and_hotkey_defaults_preserve_legacy_ini_behavior() {
        for original in ["", TEMPLATE, "font=inter\nfont_family=Inter"] {
            let (c, _) = Config::parse(original, |w| panic!("{w}"));
            assert!(c.cjk_font_family.is_empty());
            assert_eq!(c.favorite_hotkey, "Ctrl+Alt+L");
        }
        let mut warnings = Vec::new();
        let (c, _) = Config::parse("cjk_font_family=Noto\0Sans", |w| warnings.push(w.to_string()));
        assert!(c.cjk_font_family.is_empty());
        assert_eq!(warnings, ["WARN config.ini line 1: invalid cjk_font_family; using default"]);
    }

    #[test]
    fn cjk_font_and_hotkey_round_trip_independently_including_empty_overrides() {
        for (family, hotkey) in [("Microsoft YaHei UI", "Ctrl + Shift + F9"), ("Yu Gothic UI", ""), ("", "")] {
            let ini = format!("font=plex\ncjk_font_family= {family} \nfavorite_hotkey= {hotkey} ");
            let (c, _) = Config::parse(&ini, |w| panic!("{w}"));
            assert_eq!(c.cjk_font_family, family);
            assert_eq!(c.favorite_hotkey, hotkey);
            for original in ["# legacy\r\nfont=segoe", TEMPLATE] {
                let text = c.serialize(original);
                let (saved, _) = Config::parse(&text, |w| panic!("{w}"));
                assert_eq!(saved.effective_font_family(), "IBM Plex Sans");
                assert_eq!(saved.cjk_font_family, family);
                assert_eq!(saved.favorite_hotkey, hotkey);
                assert_eq!(saved.serialize(&text), text);
            }
        }
    }

    #[test]
    fn toolbox_defaults_and_limits() {
        for text in ["", TEMPLATE, "enable_todo=on\nenable_clipboard=1\nclipboard_limit=no"] {
            let (c, _) = Config::parse(text, |_| {});
            assert!(!c.enable_todo && !c.enable_clipboard);
            assert_eq!(c.clipboard_limit, 30);
        }
        for (limit, expected) in [(0, 10), (10, 10), (39, 39), (100, 100), (101, 100)] {
            let (c, _) = Config::parse(&format!("clipboard_limit={limit}"), |w| panic!("{w}"));
            assert_eq!(c.clipboard_limit, expected);
        }
    }

    #[test]
    fn quota_requires_explicit_opt_in_and_round_trips_without_credentials() {
        for input in ["", TEMPLATE, "enable_quota=1", "enable_todo=false"] {
            let (mut c, _) = Config::parse(input, |_| {});
            assert!(!c.enable_quota && !c.toolbox_enabled());
            c.enable_quota = true;
            let text = c.serialize(input);
            assert!(!text.contains("api_key"));
            let (saved, _) = Config::parse(&text, |w| panic!("{w}"));
            assert!(saved.enable_quota && saved.toolbox_enabled());
            assert_eq!(saved.serialize(&text), text);
        }
    }

    #[test]
    fn notifications_are_opt_in_and_keep_their_privacy_settings_across_restarts() {
        let legacy = "notifications_db_fallback=true\nother=1\n";
        assert!(!Config::parse(legacy, |_| {}).0.notifications_wpn_db);
        let rewritten = replace_keys(legacy, &[]);
        assert_eq!(rewritten, "other=1\n");
        for input in ["", TEMPLATE, "enable_notifications=1\nnotifications_show_body=yes"] {
            let (mut c, _) = Config::parse(input, |_| {});
            assert!(!c.enable_notifications && !c.notifications_show_body && !c.notifications_wpn_db);
            c.notifications_wpn_db = true;
            c.notifications_show_body = true;
            assert!(!c.toolbox_enabled());
            c.enable_notifications = true;
            let text = c.serialize(input);
            let (saved, _) = Config::parse(&text, |w| panic!("{w}"));
            assert!(saved.toolbox_enabled() && saved.enable_notifications && saved.notifications_show_body);
            assert!(saved.notifications_wpn_db);
            assert_eq!(saved.serialize(&text), text);
        }
    }

    #[test]
    fn toolbox_keys_round_trip_in_old_and_new_ini_files() {
        for (enable_todo, enable_clipboard) in [(true, false), (false, true), (true, true)] {
            let c = Config { enable_todo, enable_clipboard, clipboard_limit: 53, ..Config::default() };
            for original in ["# old\r\nx=10", TEMPLATE] {
                let text = c.serialize(original);
                let (saved, _) = Config::parse(&text, |w| panic!("{w}"));
                assert_eq!((saved.enable_todo, saved.enable_clipboard, saved.clipboard_limit),
                    (enable_todo, enable_clipboard, 53));
                assert_eq!(saved.serialize(&text), text);
            }
        }
    }

    #[test]
    fn card_aliases_never_override_explicit_scales() {
        for (text, card, island) in [
            ("scale=1.33", 1.33, 1.0),
            ("ui_scale=1.18", 1.18, 1.0),
            ("scale=1.5\ncard_scale=0.8\nisland_scale=1.2\nui_scale=1.1", 0.8, 1.2),
            ("island_scale=9\ncard_scale=0", MIN_CARD_SCALE, MAX_ISLAND_SCALE),
            ("card_scale=NaN\nisland_scale=inf", 1.0, 1.0),
        ] {
            let (c, _) = Config::parse(text, |_| {});
            assert_eq!((c.card_scale, c.island_scale, c.mini_scale), (card, island, 1.0));
        }
        let (c, _) = Config::parse("corner_radius=48\nautostart=true", |_| {});
        assert_eq!(c.corner_radius, MAX_CORNER_RADIUS);
        assert!(c.autostart);
        assert!(!Config::default().autostart);
    }

    #[test]
    fn appdata_migration_does_not_replace_either_copy() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("cattleya-migration-{}-{}",
            std::process::id(), std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).map_err(io::Error::other)?.as_nanos()));
        fs::create_dir(&root)?;
        let target = root.join("Roaming").join("Cattleya").join("config.ini");
        let legacy = root.join("config.ini");
        let source = "\u{feff}; 旧设置\r\nui_scale=1.23\r\nunknown=x";
        fs::write(&legacy, source)?;
        assert_eq!(load_or_migrate(&target, &legacy)?, source);
        assert_eq!(fs::read_to_string(&target)?, source);

        fs::write(&target, "card_scale=0.95")?;
        // Simulate another instance publishing the new INI after the initial read.
        assert_eq!(write_atomic(&target, source, false).err().map(|e| e.kind()),
            Some(io::ErrorKind::AlreadyExists));
        assert_eq!(load_or_migrate(&target, &legacy)?, "card_scale=0.95");
        assert_eq!(fs::read_to_string(&legacy)?, source);

        fs::remove_file(&legacy)?;
        fs::remove_file(&target)?;
        assert_eq!(load_or_migrate(&target, &legacy)?, TEMPLATE);
        fs::remove_dir_all(root)
    }

    #[test]
    fn ini_preserves_line_numbers_and_last_assignment() {
        let mut warnings = Vec::new();
        let (c, migrate) = Config::parse("\u{feff}x=37\r\n; comment\r\nx=-42\r\nbogus\r\nunknown=x\r\nwidth=480\r\nwidth=no\r\npreferred_app=foo\r\npreferred_app=  ", |w| warnings.push(w.to_string()));
        assert_eq!((c.x, c.width, c.preferred_app), (-42, Config::default().width, None));
        assert!(!migrate);
        assert_eq!(warnings, [
            "WARN config.ini line 4: expected key=value",
            "WARN config.ini line 5: unknown key unknown",
            "WARN config.ini line 7: invalid width; using default",
        ]);
    }

    #[test]
    fn strip_and_existing_modes_keep_independent_style_choices() {
        for mode in DockMode::ALL {
            let ini = format!("dock_mode={}\ncard_style=portrait\nmini_style=vinyl", mode.as_str());
            let (c, migrate) = Config::parse(&ini, |w| panic!("{w}"));
            assert!(!migrate);
            assert_eq!(c.dock_mode, mode);
            assert_eq!(c.card_style, CardStyle::Portrait);
            assert_eq!(c.mini_style, MiniStyle::Vinyl);
        }
        assert_eq!(DockMode::Strip.as_str(), "strip");
        assert!(!DockMode::Strip.is_free() && !DockMode::Strip.is_mini());
    }

    #[test]
    fn old_and_glass_themes_parse_with_or_without_explicit_opacity() {
        for (key, theme, alpha) in [
            ("graphite", Theme::Graphite, 240), ("vinyl", Theme::Vinyl, 240),
            ("studio", Theme::Studio, 240), ("paper", Theme::Paper, 240),
            ("amber", Theme::Amber, 240), ("ambient", Theme::Ambient, 240),
            ("mist", Theme::Mist, 210), ("sage", Theme::Sage, 218),
            ("dusk", Theme::Dusk, 212), ("frost", Theme::Frost, 226),
        ] {
            let (c, _) = Config::parse(&format!("theme={key}"), |w| panic!("{w}"));
            assert_eq!((c.theme, c.bg_alpha), (theme, alpha));
            assert_eq!(theme.as_str(), key);
            assert!(!c.has_custom_colors());
            let ini = format!("bg_alpha=0\ntheme={key}\nbg_color=#010203");
            let (c, _) = Config::parse(&ini, |w| panic!("{w}"));
            assert_eq!((c.bg_alpha, c.bg_color), (0, 0x010203));
        }
    }

    #[test]
    fn palette_distinguishes_old_presets_from_custom_overrides() {
        let preset = Theme::Paper.preset_colors();
        for (colors, expected) in [
            ("", preset),
            ("artist_color=#8A8A93", preset),
            ("bg_color=#18191B", preset),
            ("bg_color=#141416\ntitle_color=#FFFFFF\nartist_color=#8A8A93\naccent_color=#F2F2F4", preset),
            ("bg_color=#010203", (0x010203, preset.1, preset.2, preset.3)),
            ("bg_color=#010203\ntitle_color=#020304\nartist_color=#030405\naccent_color=#040506", (0x010203, 0x020304, 0x030405, 0x040506)),
        ] {
            let (c, _) = Config::parse(&format!("theme=paper\n{colors}"), |_| {});
            assert_eq!((c.bg_color, c.title_color, c.artist_color, c.accent_color), expected);
        }
        let mut warnings = Vec::new();
        let (c, _) = Config::parse("theme=paper\nbg_color=#010203\nbg_color=invalid", |w| warnings.push(w.to_string()));
        assert_eq!(warnings, ["WARN config.ini line 3: invalid bg_color; using default"]);
        assert_eq!(c.bg_color, preset.0);
    }

    #[test]
    fn portrait_migration_respects_explicit_card_style_and_last_dock_mode() {
        for (text, dock, style, migrate) in [
            ("dock_mode=portrait", DockMode::Floating, CardStyle::Portrait, true),
            ("card_style=horizontal\ndock_mode=portrait", DockMode::Floating, CardStyle::Horizontal, true),
            ("dock_mode=portrait\ndock_mode=mini_left", DockMode::MiniLeft, CardStyle::Horizontal, false),
        ] {
            let (c, rewrite) = Config::parse(text, |_| {});
            assert_eq!((c.dock_mode, c.card_style, rewrite), (dock, style, migrate));
        }
    }

    #[test]
    fn font_family_requires_a_valid_preset_to_keep_custom_text() {
        for (text, family) in [
            ("font=plex\nfont_family=Microsoft YaHei UI", "IBM Plex Sans"),
            ("font=inter\nfont_family=Consolas", "Inter"),
            ("font=inter\nfont_family=思源宋体", "思源宋体"),
            ("font=bogus\nfont_family=Custom", SEGOE_PRESET_FAMILY),
        ] {
            let (c, _) = Config::parse(text, |_| {});
            assert_eq!(c.effective_font_family(), family);
        }
    }
}
