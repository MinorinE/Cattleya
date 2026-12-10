use std::{fs, io::{self, Write}};

const TEMPLATE: &str = "\
# 窗口位置、展开画布尺寸与圆角（逻辑像素，按系统 DPI 自动缩放）
x=100
y=100
width=336
height=96
ui_scale=1.0
island_width=176
corner_radius=18

# 外观配色（暗黑画册风默认预设：全卡无彩色，封面为唯一色彩源）
bg_color=#141416
bg_alpha=240
title_color=#FFFFFF
artist_color=#8A8A93
accent_color=#F2F2F4

# 字体与字号
font_family=Microsoft YaHei UI
title_size=16
artist_size=12

# 频谱与进度条开关
spectrum_enabled=true
progress_enabled=true
fps_mode=adaptive

# 展开后的主卡样式（card_style: horizontal | portrait）
card_style=horizontal

# 停靠形态与切歌自动展开（dock_mode: floating | island | mini_left | mini_right | island_top）
dock_mode=floating
edge_snap_enabled=true
edge_snap_distance=24
island_offset_x=12
island_offset_y=6
peek_on_track_change=true
peek_duration_sec=3.5

# 播放源匹配与鼠标穿透（preferred_app 留空表示通吃任意播放器）
preferred_app=
fallback_any_player=true
click_through=false
always_on_top=true
hide_on_fullscreen=true
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DockMode { Floating, Island, MiniLeft, MiniRight, IslandTop }

impl DockMode {
    pub(crate) fn is_free(self) -> bool {
        self == Self::Floating
    }

    pub(crate) fn as_str(self)->&'static str {
        match self {Self::Floating=>"floating",Self::Island=>"island",Self::MiniLeft=>"mini_left",Self::MiniRight=>"mini_right",Self::IslandTop=>"island_top"}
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

#[derive(Clone)]
pub(crate) struct Config {
    pub fps_mode: FpsMode,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub ui_scale: f32,
    pub island_width: i32,
    pub corner_radius: f32,
    pub bg_color: u32,
    pub bg_alpha: u8,
    pub title_color: u32,
    pub artist_color: u32,
    pub accent_color: u32,
    pub font_family: String,
    pub title_size: f32,
    pub artist_size: f32,
    pub spectrum_enabled: bool,
    pub progress_enabled: bool,
    pub dock_mode: DockMode,
    pub card_style: CardStyle,
    pub edge_snap_enabled: bool,
    pub edge_snap_distance: i32,
    pub island_offset_x: i32,
    pub island_offset_y: i32,
    pub peek_on_track_change: bool,
    pub peek_duration_sec: f32,
    pub preferred_app: Option<String>,
    pub fallback_any_player: bool,
    pub click_through: bool,
    pub always_on_top: bool,
    pub hide_on_fullscreen: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            fps_mode: FpsMode::Adaptive,
            x: 100,
            y: 100,
            width: 336,
            height: 96,
            ui_scale: 1.0,
            island_width: 176,
            corner_radius: 18.0,
            bg_color: 0x141416,
            bg_alpha: 240,
            title_color: 0xFFFFFF,
            artist_color: 0x8A8A93,
            accent_color: 0xF2F2F4,
            font_family: "Microsoft YaHei UI".into(),
            title_size: 16.0,
            artist_size: 12.0,
            spectrum_enabled: true,
            progress_enabled: true,
            dock_mode: DockMode::Floating,
            card_style: CardStyle::Horizontal,
            edge_snap_enabled: true,
            edge_snap_distance: 24,
            island_offset_x: 12,
            island_offset_y: 6,
            peek_on_track_change: true,
            peek_duration_sec: 3.5,
            preferred_app: None,
            fallback_any_player: true,
            click_through: false,
            always_on_top: true,
            hide_on_fullscreen: true,
        }
    }
}

fn config_text() -> io::Result<String> {
    let path = std::env::current_exe()?.with_file_name("config.ini");
    match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut file) => {
            file.write_all(TEMPLATE.as_bytes())?;
            Ok(TEMPLATE.into())
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => fs::read_to_string(path),
        Err(err) => Err(err),
    }
}

pub(crate) fn color(value: &str) -> Option<u32> {
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    u32::from_str_radix(hex, 16).ok()
}

impl Config {
    pub fn save(&self) -> io::Result<()> {
        // The settings draft can predate a tray toggle while its window is open.
        let (always_on_top, hide_on_fullscreen) = if crate::settings::holds_main() {
            crate::CONFIG.with(|slot| {
                let live = slot.borrow();
                (live.always_on_top, live.hide_on_fullscreen)
            })
        } else {
            (self.always_on_top, self.hide_on_fullscreen)
        };
        let values = [
            ("x", self.x.to_string()),
            ("y", self.y.to_string()),
            ("width", self.width.to_string()),
            ("height", self.height.to_string()),
            ("ui_scale", format!("{:.2}", self.ui_scale)),
            ("island_width", self.island_width.to_string()),
            ("corner_radius", self.corner_radius.to_string()),
            ("bg_color", format!("#{:06X}", self.bg_color)),
            ("bg_alpha", self.bg_alpha.to_string()),
            ("title_color", format!("#{:06X}", self.title_color)),
            ("artist_color", format!("#{:06X}", self.artist_color)),
            ("accent_color", format!("#{:06X}", self.accent_color)),
            ("font_family", self.font_family.to_string()),
            ("title_size", self.title_size.to_string()),
            ("artist_size", self.artist_size.to_string()),
            ("spectrum_enabled", self.spectrum_enabled.to_string()),
            ("progress_enabled", self.progress_enabled.to_string()),
            ("dock_mode", self.dock_mode.as_str().to_owned()),
            ("card_style", self.card_style.as_str().to_owned()),
            ("edge_snap_enabled", self.edge_snap_enabled.to_string()),
            ("edge_snap_distance", self.edge_snap_distance.to_string()),
            ("island_offset_x", self.island_offset_x.to_string()),
            ("island_offset_y", self.island_offset_y.to_string()),
            ("peek_on_track_change", self.peek_on_track_change.to_string()),
            ("peek_duration_sec", self.peek_duration_sec.to_string()),
            ("preferred_app", self.preferred_app.clone().unwrap_or_default()),
            ("fallback_any_player", self.fallback_any_player.to_string()),
            ("click_through", self.click_through.to_string()),
            ("always_on_top", always_on_top.to_string()),
            ("hide_on_fullscreen", hide_on_fullscreen.to_string()),
            ("fps_mode", self.fps_mode.as_str().to_owned()),
        ];
        write_keys(&values.each_ref().map(|(key, value)| (*key, value.as_str())))
    }

    pub fn load() -> Self {
        let mut config = Self::default();
        let defaults = Self::default();
        let text = match config_text() {
            Ok(text) => text,
            Err(err) => {
                crate::log(format_args!("WARN config.ini: {err}; using defaults"));
                return config;
            }
        };
        let mut legacy_portrait = false;
        let mut has_card_style = false;
        for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') { continue; }
            let Some((key, value)) = line.split_once('=') else {
                crate::log(format_args!("WARN config.ini line {}: expected key=value", index + 1));
                continue;
            };
            let value = value.trim();
            macro_rules! field {
                ($name:ident, $parsed:expr) => {
                    config.$name = $parsed.unwrap_or_else(|| {
                        crate::log(format_args!("WARN config.ini line {}: invalid {}; using default", index + 1, key));
                        defaults.$name.clone()
                    })
                }
            }
            match key.trim() {
                "fps_mode" => field!(fps_mode, FpsMode::ALL.into_iter().find(|mode| mode.as_str() == value)),
                "x" => field!(x, value.parse::<i32>().ok()),
                "y" => field!(y, value.parse::<i32>().ok()),
                "width" => field!(width, value.parse::<i32>().ok().filter(|n| *n > 0)),
                "height" => field!(height, value.parse::<i32>().ok().filter(|n| *n > 0)),
                "ui_scale" => field!(ui_scale, value.parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(0.75, 1.60))),
                "island_width" => field!(island_width, value.parse::<i32>().ok().map(|v| v.clamp(176, 300))),
                "corner_radius" => field!(corner_radius, value.parse::<f32>().ok().filter(|n| n.is_finite() && *n >= 0.0)),
                "bg_color" => field!(bg_color, color(value)),
                "bg_alpha" => field!(bg_alpha, value.parse::<u8>().ok()),
                "title_color" => field!(title_color, color(value)),
                "artist_color" => field!(artist_color, color(value)),
                "accent_color" => field!(accent_color, color(value)),
                "font_family" => field!(font_family, (!value.is_empty() && !value.contains('\0')).then(|| value.to_owned())),
                "title_size" => field!(title_size, value.parse::<f32>().ok().filter(|n| n.is_finite() && *n > 0.0)),
                "artist_size" => field!(artist_size, value.parse::<f32>().ok().filter(|n| n.is_finite() && *n > 0.0)),
                "spectrum_enabled" => field!(spectrum_enabled, value.parse::<bool>().ok()),
                "progress_enabled" => field!(progress_enabled, value.parse::<bool>().ok()),
                "dock_mode" => {
                    legacy_portrait = value == "portrait";
                    field!(dock_mode, match value { "floating" | "portrait" => Some(DockMode::Floating), "island" => Some(DockMode::Island), "mini_left" => Some(DockMode::MiniLeft), "mini_right" => Some(DockMode::MiniRight), "island_top" => Some(DockMode::IslandTop), _ => None });
                }
                "card_style" => {
                    has_card_style = true;
                    field!(card_style, CardStyle::ALL.into_iter().find(|style| style.as_str() == value));
                }
                "edge_snap_enabled" => field!(edge_snap_enabled, value.parse::<bool>().ok()),
                "edge_snap_distance" => field!(edge_snap_distance, value.parse::<i32>().ok().filter(|n| *n >= 0)),
                "island_offset_x" => field!(island_offset_x, value.parse::<i32>().ok()),
                "island_offset_y" => field!(island_offset_y, value.parse::<i32>().ok()),
                "peek_on_track_change" => field!(peek_on_track_change, value.parse::<bool>().ok()),
                "peek_duration_sec" => field!(peek_duration_sec, value.parse::<f32>().ok().filter(|n| n.is_finite() && *n >= 0.0)),
                "preferred_app" => field!(preferred_app, Some((!value.is_empty()).then(|| value.to_owned()))),
                "fallback_any_player" => field!(fallback_any_player, value.parse::<bool>().ok()),
                "click_through" => field!(click_through, value.parse::<bool>().ok()),
                "always_on_top" => field!(always_on_top, value.parse::<bool>().ok()),
                "hide_on_fullscreen" => field!(hide_on_fullscreen, value.parse::<bool>().ok()),
                _ => crate::log(format_args!("WARN config.ini line {}: unknown key {key}", index + 1)),
            }
        }
        if legacy_portrait {
            if !has_card_style {
                config.card_style = CardStyle::Portrait;
            }
            update_keys(&[("dock_mode", config.dock_mode.as_str()), ("card_style", config.card_style.as_str())]);
        }
        config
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

fn write_keys(pairs: &[(&str, &str)]) -> io::Result<()> {
        let path = std::env::current_exe()?.with_file_name("config.ini");
        let original = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => TEMPLATE.to_owned(),
            Err(err) => return Err(err),
        };
        let mut updated = String::new();
        let mut seen = vec![false; pairs.len()];
        for line in original.split_inclusive('\n') {
            let body = line.trim_end_matches(['\r', '\n']);
            if let Some((key, _)) = body.split_once('=') {
                if let Some(i) = pairs.iter().position(|(k, _)| *k == key.trim_start_matches('\u{feff}').trim()) {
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
        fs::write(path, updated)
}

pub(crate) fn update_keys(pairs: &[(&str, &str)]) {
    if let Err(err) = write_keys(pairs) { crate::log(format_args!("WARN saving config.ini: {err}")); }
}
