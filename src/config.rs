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

// Keep the settings order, INI spelling and display label together.
macro_rules! choices {
    ($name:ident, $count:literal, $($variant:ident => $value:literal, $label:literal;)+) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum $name { $($variant),* }

        impl $name {
            pub(crate) const ALL: [Self; $count] = [$(Self::$variant),*];
            pub(crate) const LABELS: [&'static str; $count] = [$($label),*];

            pub(crate) fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $value),* }
            }
        }
    };
}

choices! { MiniStyle, 4,
    Capsule => "capsule", "竖胶囊";
    Tab => "tab", "磁吸标签";
    HalfDisc => "half_disc", "半张唱片";
    Vinyl => "vinyl", "旋转唱片";
}

choices! { CoverTransition, 4,
    Lens => "lens", "镜头推近";
    Push => "push", "卡带推入";
    Swap => "swap", "唱片换盘";
    Shutter => "shutter", "快门开合";
}

choices! { SpectrumStyle, 4,
    Bars => "bars", "经典柱状 / Bars";
    Mirror => "mirror", "镜面声浪 / Mirror";
    Dots => "dots", "律动星点 / Dots";
    Curve => "curve", "柔光曲线 / Curve";
}

choices! { SurfaceStyle, 3,
    Flat => "flat", "纯色 / Flat";
    Glass => "glass", "通透玻璃 / Glass";
    Luminous => "luminous", "柔光渐变 / Luminous";
}

impl SurfaceStyle {
    pub(crate) fn background_alpha(self, opacity: u8) -> f32 {
        let alpha = f32::from(opacity) / 255.0;
        if self == Self::Glass { alpha * 0.88 } else { alpha }
    }
}

choices! { Theme, 11,
    Graphite => "graphite", "深邃石墨";
    Vinyl => "vinyl", "黑胶炭";
    Studio => "studio", "监听室";
    Paper => "paper", "宣纸白";
    Amber => "amber", "琥珀 Hi-Fi";
    Ambient => "ambient", "封面氛围";
    Mist => "mist", "水雾蓝";
    Sage => "sage", "鼠尾草";
    Dusk => "dusk", "暮色紫";
    Frost => "frost", "霜白";
    Taskbar => "taskbar", "跟随任务栏 / Taskbar";
}

impl Theme {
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

choices! { FontPreset, 5,
    Segoe => "segoe", "系统 Segoe";
    Inter => "inter", "Inter";
    Plex => "plex", "IBM Plex Sans";
    NotoSerif => "noto_serif", "Noto Serif SC";
    Consolas => "consolas", "Consolas";
}

impl FontPreset {
    pub(crate) fn family(self) -> &'static str {
        match self {
            Self::Segoe => SEGOE_PRESET_FAMILY,
            Self::Inter => "Inter",
            Self::Plex => "IBM Plex Sans",
            Self::NotoSerif => "Noto Serif SC",
            Self::Consolas => "Consolas",
        }
    }

    pub(crate) fn from_family(family: &str) -> Option<Self> {
        let name = family.trim();
        Self::ALL.into_iter().find(|preset| {
            preset.family().eq_ignore_ascii_case(name)
                || (*preset == Self::Segoe && name.eq_ignore_ascii_case("Segoe UI Variable Text"))
        })
    }
}

// INI order (including first-run comments). The optional tuple is the setting:
// key, label, page, widget and tab index. Internal window state has no widget.
macro_rules! config_fields {
    ($emit:ident) => { $emit! {
        "# 窗口位置、展开画布尺寸与圆角（逻辑像素，按系统 DPI 自动缩放）\n"
        x: i32 = 100, value => (X, "位置 X", 5, Number, 42);
        y: i32 = 100, value => (Y, "位置 Y", 5, Number, 43);
        "# DPI used when saving the last main-card position (blank for legacy positions)\n"
        display_anchor_dpi: Option<u32> = None, position;
        width: i32 = 336, (range, MIN_WIDTH, MAX_WIDTH) => (Width, "画布宽度", 3, Number, 32);
        height: i32 = 96, (range, MIN_HEIGHT, MAX_HEIGHT) => (Height, "画布高度", 3, Number, 33);
        card_scale: f32 = 1.0, (scale, MIN_CARD_SCALE, MAX_CARD_SCALE)
            => (CardScale, "主卡缩放", 0, Slider(MIN_CARD_SCALE, MAX_CARD_SCALE, 0.01), 4);
        island_scale: f32 = 1.0, (scale, MIN_ISLAND_SCALE, MAX_ISLAND_SCALE)
            => (IslandScale, "灵动岛缩放", 1, Slider(MIN_ISLAND_SCALE, MAX_ISLAND_SCALE, 0.01), 10);
        island_width: i32 = 176, (limit, MIN_ISLAND_WIDTH, MAX_ISLAND_WIDTH)
            => (IslandWidth, "灵动岛宽度", 1, Slider(MIN_ISLAND_WIDTH as f32, MAX_ISLAND_WIDTH as f32, 1.), 11);
        corner_radius: f32 = 18.0, (scale, MIN_CORNER_RADIUS, MAX_CORNER_RADIUS)
            => (Radius, "圆角", 0, Slider(MIN_CORNER_RADIUS, MAX_CORNER_RADIUS, 1.), 5);

        "\n# 外观配色（theme: graphite | vinyl | studio | paper | amber | ambient | mist | sage | dusk | frost | taskbar）\n"
        theme: Theme = Theme::Graphite, choice => (ThemeKey, "配色主题", 0, Segments, 0);
        "# 表面材质 / Surface（surface_style: flat | glass | luminous）\n"
        surface_style: SurfaceStyle = SurfaceStyle::Flat, choice => (Material, "材质 / Surface", 0, Segments, 54);
        bg_color: u32 = 0x18191B, rgb => (Bg, "背景色", 3, Color, 34);
        bg_alpha: u8 = Theme::Graphite.preset_alpha(), value => (Alpha, "背景不透明度", 0, Slider(0., 255., 1.), 6);
        title_color: u32 = 0xE6E6E3, rgb => (TitleColor, "歌名色", 3, Color, 35);
        artist_color: u32 = 0x7D7F83, rgb => (ArtistColor, "歌手色", 3, Color, 36);
        accent_color: u32 = 0xD8D8D4, rgb => (Accent, "强调色", 3, Color, 37);

        "\n# 字体与字号（font: segoe | inter | plex | noto_serif | consolas；Segoe 按系统版本选择）\n"
        font: FontPreset = FontPreset::Segoe, choice => (FontKey, "字体预设", 0, Segments, 3);
        font_family: String = SEGOE_PRESET_FAMILY.into(), family => (Family, "自定义字体名", 4, Text, 38);
        cjk_font_family: String = String::new(), cjk => (CjkFamily, "中日文字体", 4, Text, 39);
        title_size: f32 = 16.0, (range, MIN_TITLE_SIZE, MAX_TITLE_SIZE)
            => (TitleSize, "歌名字号", 4, Number, 40);
        artist_size: f32 = 12.0, (range, MIN_ARTIST_SIZE, MAX_ARTIST_SIZE)
            => (ArtistSize, "歌手字号", 4, Number, 41);

        "\n# 频谱与进度条开关\n"
        spectrum_enabled: bool = true, value => (Spectrum, "显示频谱", 2, Switch, 15);
        "# 频谱样式 / Spectrum（spectrum_style: bars | mirror | dots | curve）\n"
        spectrum_style: SpectrumStyle = SpectrumStyle::Bars, choice => (SpectrumLook, "频谱样式 / Spectrum", 2, Segments, 58);
        progress_enabled: bool = true, value => (Progress, "显示进度条", 2, Switch, 16);
        fps_mode: FpsMode = FpsMode::Adaptive, choice => (Fps, "帧率档位", 2, Segments, 21);

        "\n# 展开后的主卡样式（card_style: horizontal | portrait）\n"
        card_style: CardStyle = CardStyle::Horizontal, choice => (Style, "主卡样式", 0, Segments, 1);

        "# 贴边 Mini 形态（mini_style: capsule | tab | half_disc | vinyl）\n"
        mini_style: MiniStyle = MiniStyle::Capsule, choice => (Mini, "Mini 形态", 1, Segments, 8);
        mini_scale: f32 = 1.00, (scale, MIN_MINI_SCALE, MAX_MINI_SCALE)
            => (MiniScale, "Mini 缩放", 1, Slider(MIN_MINI_SCALE, MAX_MINI_SCALE, 0.01), 9);
        cover_transition: CoverTransition = CoverTransition::Lens, choice => (Transition, "封面转场", 0, Segments, 2);

        "\n# 停靠形态与切歌自动展开（dock_mode: floating | island | mini_left | mini_right | island_top | strip）\n"
        dock_mode: DockMode = DockMode::Floating, choice => (Dock, "停靠形态", 1, Segments, 7);
        strip_lyrics: bool = false, value => (StripLyrics, "极简条歌词 / Strip lyrics", 1, Switch, 56);
        strip_spectrum: bool = false, value => (StripSpectrum, "极简条频谱 / Strip spectrum", 1, Switch, 57);
        edge_snap_enabled: bool = true, value => (Snap, "边缘吸附", 1, Switch, 12);
        edge_snap_distance: i32 = 24, (range, MIN_EDGE_SNAP_DISTANCE, MAX_EDGE_SNAP_DISTANCE)
            => (Distance, "边缘吸附距离", 5, Number, 46);
        island_offset_x: i32 = 12, value => (OffsetX, "灵动岛偏移 X", 5, Number, 44);
        island_offset_y: i32 = 6, value => (OffsetY, "灵动岛偏移 Y", 5, Number, 45);
        peek_on_track_change: bool = true, value => (Peek, "切歌自动弹出", 2, Switch, 13);
        reset_to_music: bool = false, value => (ResetToMusic, "收起后回到音乐", 2, Switch, 55);
        peek_duration_sec: f32 = 1.7, (range, MIN_PEEK_DURATION_SEC, MAX_PEEK_DURATION_SEC)
            => (DurationSec, "停留时长", 2, Slider($crate::config::MIN_PEEK_DURATION_SEC * 1000.,
                $crate::config::MAX_PEEK_DURATION_SEC * 1000., 100.), 14);

        "\n# 播放源匹配与鼠标穿透（preferred_app 留空表示通吃任意播放器）\n"
        preferred_app: Option<String> = None, app => (App, "首选播放器", 6, Text, 47);
        favorite_hotkey: String = "Ctrl+Alt+L".into(), value => (FavoriteHotkey, "喜欢快捷键", 6, Text, 49);
        fallback_any_player: bool = true, value => (Fallback, "回退到其他播放器", 6, Switch, 48);

        "# 网易云播放进度缺失时只读本地日志；CDP 端口 0 为关闭，启用时填 1024 至 65535\n"
        netease_log_progress: bool = true, value => (NeteaseLogProgress, "网易云日志进度", 6, Switch, 50);
        netease_cdp_port: u16 = 0, port => (NeteaseCdpPort, "网易云 CDP 端口（高级/可选）", 6, Number, 51);
        click_through: bool = false, value => (Through, "鼠标穿透", 2, Switch, 20);
        always_on_top: bool = true, value => (AlwaysOnTop, "窗口置顶", 2, Switch, 18);
        autostart: bool = false, value => (Autostart, "开机自启", 2, Switch, 17);
        hide_on_fullscreen: bool = true, value => (HideOnFullscreen, "全屏时隐藏", 2, Switch, 19);

        "\n# 工具抽屉（剪贴板历史只保存在内存中，保留条数 10 至 100）\n"
        enable_todo: bool = false, value => (EnableTodo, "待办清单", 2, Switch, 22);
        "# 暂存架 / Shelf：仅在内存中保留最近 30 条文件路径或文本\n"
        enable_shelf: bool = true, value => (EnableShelf, "暂存架 / Shelf", 2, Switch, 63);
        enable_clipboard: bool = false, value => (EnableClipboard, "剪贴板历史", 2, Switch, 23);
        "# Win+V 仅在剪贴板历史启用时接管，关闭后恢复系统快捷键。\n"
        clipboard_win_v: bool = false, value => (ClipboardWinV, "Win+V 鼠标旁弹出", 2, Switch, 24);
        clipboard_limit: u32 = 30, (limit, MIN_CLIPBOARD_LIMIT, MAX_CLIPBOARD_LIMIT)
            => (ClipboardLimit, "剪贴板保留条数", 2, Slider(MIN_CLIPBOARD_LIMIT as f32, MAX_CLIPBOARD_LIMIT as f32, 1.), 25);

        "\n# Agent 额度：在设置页启用数据源，仅主动进入或手动刷新时查询\n"
        enable_quota: bool = false, value => (EnableQuota, "Agent 额度", 2, Switch, 26);

        "\n# 邮箱只保留五分钟内的验证码。另行开启邮件通知后仅读取识别到的邮件客户端新通知。\n"
        enable_mail: bool = false, value => (EnableMail, "邮箱验证码", 2, Switch, 64);
        mail_notifications: bool = false, value => (MailNotifications, "从 Windows 邮件通知提码", 2, Switch, 65);

        "\n# 任务栏闪烁和本机 --notify 提醒。仅保留 30 条内存历史；详情含窗口标题或推送正文。\n"
        enable_notifications: bool = false, value => (EnableNotifications, "闪烁与本机提醒", 2, Switch, 27);

        "# 读取当前账户新入库的 Windows 通知（实验，需同时打开提醒）；关闭详情不读取正文。\n"
        notifications_wpn_db: bool = false, value => (NotificationsWpnDb, "读取 Windows 通知库（实验）", 2, Switch, 28);
        notifications_show_body: bool = false, value => (NotificationsShowBody, "显示提醒详情", 2, Switch, 29);

        "\n# 同步歌词（优先用歌曲 ID 查询 AMLL 和网易云，回退至 LRCLIB）\n"
        enable_lyrics: bool = false, value => (EnableLyrics, "同步歌词", 2, Switch, 30);
        lyrics_in_island: bool = true, value => (LyricsInIsland, "灵动岛歌词", 2, Switch, 31);
        lyrics_translation: bool = true, value => (LyricsTranslation, "歌词译文", 2, Switch, 52);
        karaoke_lyrics: bool = false, value => (KaraokeLyrics, "逐字高亮歌词", 2, Switch, 53);

        "\n# 全局快捷键 / Global hotkeys (Ctrl/Alt/Shift/Win + A-Z/0-9/F1-F12/Space, e.g. Alt+Shift+C). 留空禁用 / Blank disables.\n"
        hotkey_toggle: String = String::new(), hotkey => (HotkeyToggle, "主卡键 / Toggle", 2, Text, 59);
        hotkey_play_pause: String = String::new(), hotkey => (HotkeyPlayPause, "播放键 / Play-Pause", 2, Text, 60);
        hotkey_todo: String = String::new(), hotkey => (HotkeyTodo, "待办键 / Todo", 2, Text, 61);
        hotkey_clipboard: String = String::new(), hotkey => (HotkeyClipboard, "剪贴板主卡快捷键", 2, Text, 62);

        "\n# 设置窗界面状态（坐标留空表示居中）\n"
        settings_w: i32 = 760, (limit, MIN_SETTINGS_WIDTH, 3840);
        settings_h: i32 = 500, (limit, MIN_SETTINGS_HEIGHT, 2160);
        settings_x: Option<i32> = None, position;
        settings_y: Option<i32> = None, position;
        settings_advanced: bool = false, value;
    } };
}
pub(crate) use config_fields;

macro_rules! ini_value {
    ($v:expr, choice) => { $v.as_str().to_owned() };
    ($v:expr, rgb) => { format!("#{:06X}", $v) };
    ($v:expr, app) => { $v.clone().unwrap_or_default() };
    ($v:expr, position) => { $v.map_or_else(String::new, |n| n.to_string()) };
    ($v:expr, $codec:tt) => { $v.to_string() };
}

pub(crate) use ini_value;

macro_rules! read_ini {
    ($v:expr, $t:ty, choice) => { <$t>::ALL.into_iter().find(|item| item.as_str() == $v) };
    ($v:expr, $t:ty, rgb) => { color($v) };
    ($v:expr, $t:ty, app) => { Some((!$v.is_empty()).then(|| $v.to_owned())) };
    ($v:expr, $t:ty, family) => { (!$v.is_empty() && !$v.contains('\0')).then(|| $v.to_owned()) };
    ($v:expr, $t:ty, cjk) => { (!$v.contains('\0')).then(|| $v.to_owned()) };
    ($v:expr, $t:ty, position) => { if $v.is_empty() { Some(None) } else { $v.parse().ok().map(Some) } };
    ($v:expr, $t:ty, hotkey) => {
        ($v.is_empty() || crate::desktop::parse_hotkey($v).is_some()).then(|| $v.to_owned())
    };
    ($v:expr, $t:ty, port) => { parse_netease_cdp_port($v) };
    ($v:expr, $t:ty, (range, $lo:expr, $hi:expr)) => {
        $v.parse::<$t>().ok().filter(|n| ($lo..=$hi).contains(n))
    };
    ($v:expr, $t:ty, (scale, $lo:expr, $hi:expr)) => {
        $v.parse::<$t>().ok().filter(|n| n.is_finite()).map(|n| n.clamp($lo, $hi))
    };
    ($v:expr, $t:ty, (limit, $lo:expr, $hi:expr)) => {
        $v.parse::<$t>().ok().map(|n| n.clamp($lo, $hi))
    };
    ($v:expr, $t:ty, value) => { $v.parse::<$t>().ok() };
}

macro_rules! configuration {
    ($( $($intro:literal)? $name:ident: $ty:ty = $default:expr, $codec:tt $(=> $ui:tt)?; )*) => {
        #[derive(Clone, PartialEq)]
        pub(crate) struct Config { $(pub $name: $ty,)* }

        impl Default for Config {
            fn default() -> Self { Self { $($name: $default,)* } }
        }

        impl Config {
            fn serialize(&self, original: &str) -> String {
                let values = [ $((stringify!($name), ini_value!(self.$name, $codec)),)* ];
                replace_keys(original, &values.each_ref().map(|(key, value)| (*key, value.as_str())))
            }

            fn template() -> String {
                let c = Self::default();
                let mut text = String::new();
                $(
                    $(text.push_str($intro);)?
                    text.push_str(concat!(stringify!($name), "="));
                    text.push_str(&initial!(c.$name, $name, $default, $codec));
                    text.push('\n');
                )*
                text
            }

            fn set_ini(&mut self, key: &str, value: &str) -> Option<bool> {
                match key {
                    $(stringify!($name) => {
                        let parsed: Option<$ty> = read_ini!(value, $ty, $codec);
                        let valid = parsed.is_some();
                        self.$name = parsed.unwrap_or_else(|| $default);
                        Some(valid)
                    },)*
                    _ => None,
                }
            }
        }
    };
}

// Keep the original decimal precision of scale defaults in a newly created file.
macro_rules! initial {
    ($v:expr, corner_radius, $default:expr, $codec:tt) => { $v.to_string() };
    ($v:expr, $name:ident, $default:expr, (scale, $lo:expr, $hi:expr)) => { stringify!($default) };
    ($v:expr, $name:ident, $default:expr, $codec:tt) => { ini_value!($v, $codec) };
}
config_fields!(configuration);

pub(crate) fn app_data_dir() -> io::Result<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("Cattleya"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "APPDATA is not an absolute path"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfigSource {
    Existing,
    Migrated,
    CreatedDefault,
    FallbackDefault,
}

fn config_text() -> io::Result<(PathBuf, String, ConfigSource)> {
    let path = app_data_dir()?.join("config.ini");
    let (text, source) = load_or_migrate(&path, &std::env::current_exe()?.with_file_name("config.ini"))?;
    Ok((path, text, source))
}

fn load_or_migrate(path: &Path, legacy: &Path) -> io::Result<(String, ConfigSource)> {
    load_or_migrate_with(path, legacy, |target, text| write_atomic(target, text, false))
}

fn load_or_migrate_with(
    path: &Path,
    legacy: &Path,
    publish: impl FnOnce(&Path, &str) -> io::Result<()>,
) -> io::Result<(String, ConfigSource)> {
    match fs::read_to_string(path) {
        Ok(text) => return Ok((text, ConfigSource::Existing)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let (text, created_source) = match fs::read_to_string(legacy) {
        Ok(text) => (text, ConfigSource::Migrated), // Preserve comments, unknown keys, BOM and line endings; leave the original intact.
        Err(err) if err.kind() == io::ErrorKind::NotFound => (Config::template(), ConfigSource::CreatedDefault),
        Err(err) => return Err(err),
    };
    match publish(path, &text) {
        Ok(()) => Ok((text, created_source)),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            Ok((fs::read_to_string(path)?, ConfigSource::Existing))
        }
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
    pub(crate) fn strip_has_lyrics(&self) -> bool {
        self.dock_mode == DockMode::Strip && self.enable_lyrics && self.strip_lyrics
    }

    pub(crate) fn strip_has_spectrum(&self) -> bool {
        self.dock_mode == DockMode::Strip && self.spectrum_enabled && self.strip_spectrum
    }
    pub(crate) fn toolbox_enabled(&self) -> bool {
        self.enable_todo || self.enable_clipboard || self.enable_shelf || self.enable_quota || self.enable_notifications || self.enable_mail
    }

    pub(crate) fn copy_modules_from(&mut self, other: &Self) {
        self.enable_todo = other.enable_todo;
        self.enable_clipboard = other.enable_clipboard;
        self.clipboard_win_v = other.clipboard_win_v;
        self.enable_shelf = other.enable_shelf;
        self.clipboard_limit = other.clipboard_limit;
        self.enable_quota = other.enable_quota;
        self.enable_mail = other.enable_mail;
        self.mail_notifications = other.mail_notifications;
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
        let (path, original, _) = config_text()?;
        write_atomic(&path, &self.serialize(&original), true)
    }

    pub(crate) fn read_saved() -> io::Result<Self> {
        let (_, text, _) = config_text()?;
        Ok(Self::parse(&text, crate::log).0)
    }

    pub(crate) fn load() -> (Self, ConfigSource) {
        Self::load_from(config_text().map(|(_, text, source)| (text, source)), |config| {
            update_keys(&[
                ("dock_mode", config.dock_mode.as_str()),
                ("card_style", config.card_style.as_str()),
            ]);
        })
    }

    fn load_from(
        result: io::Result<(String, ConfigSource)>,
        on_legacy_portrait: impl FnOnce(&Self),
    ) -> (Self, ConfigSource) {
        match result {
            Ok((text, source)) => {
                let (config, legacy_portrait) = Self::parse(&text, crate::log);
                if legacy_portrait {
                    on_legacy_portrait(&config);
                }
                (config, source)
            }
            Err(err) => {
                crate::log(format_args!("WARN config.ini: {err}; using defaults"));
                (Self::default(), ConfigSource::FallbackDefault)
            }
        }
    }

    // An explicit reload must never turn a missing or broken file into a
    // request to disable history and discard the user's in-memory entries.
    pub(crate) fn reload() -> io::Result<Self> {
        Self::reload_from_path(&app_data_dir()?.join("config.ini"))
    }

    fn reload_from_path(path: &Path) -> io::Result<Self> {
        let text = fs::read_to_string(path)?;
        Self::validated_reload(&text)
    }

    fn validated_reload(text: &str) -> io::Result<Self> {
        if !text.trim_start_matches('\u{feff}').lines().map(str::trim)
            .any(|s| !s.is_empty() && !s.starts_with(['#', ';'])) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "配置文件为空"));
        }
        let mut error = None;
        let (config, _) = Self::parse(text, |warning| {
            error.get_or_insert_with(|| io::Error::new(io::ErrorKind::InvalidData, warning.to_string()));
        });
        error.map_or(Ok(config), Err)
    }

    fn parse(text: &str, mut warn: impl FnMut(std::fmt::Arguments<'_>)) -> (Self, bool) {
        // A legacy INI with no Shelf key keeps its old modules and canvas.
        // New installs use template(), which writes the explicit default.
        let mut config = Self { enable_shelf: false, ..Self::default() };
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
            let key = match key.trim() {
                "scale" | "ui_scale" if has_card_scale => continue,
                "scale" | "ui_scale" => "card_scale",
                "card_scale" => { has_card_scale = true; "card_scale" }
                "notifications_db_fallback" | "settings_preview_collapsed" => continue,
                key => key,
            };
            let value = if key == "dock_mode" {
                legacy_portrait = value == "portrait";
                if legacy_portrait { "floating" } else { value }
            } else { value };
            let Some(valid) = config.set_ini(key, value) else {
                warn(format_args!("WARN config.ini line {}: unknown key {key}", index + 1));
                continue;
            };
            if !valid {
                warn(format_args!("WARN config.ini line {}: invalid {key}; using default", index + 1));
            }
            // Palette, font and legacy portrait precedence spans multiple fields.
            match key {
                "bg_color" => loaded_bg = valid.then_some(config.bg_color),
                "bg_alpha" => loaded_alpha = valid.then_some(config.bg_alpha),
                "title_color" => loaded_title = valid.then_some(config.title_color),
                "artist_color" => loaded_artist = valid.then_some(config.artist_color),
                "accent_color" => loaded_accent = valid.then_some(config.accent_color),
                "font" => font_valid = valid,
                "font_family" => has_font_family = valid,
                "card_style" => has_card_style = true,
                _ => {}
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
    let (path, original, _) = config_text()?;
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
    fn display_anchor_dpi_is_optional_and_round_trips_without_changing_coordinates() {
        let (legacy, _) = Config::parse("x=-100\ny=120", |w| panic!("{w}"));
        assert_eq!(legacy.display_anchor_dpi, None);
        let with_anchor = Config { display_anchor_dpi: Some(192), ..legacy };
        let (restored, _) = Config::parse(&with_anchor.serialize(""), |w| panic!("{w}"));
        assert_eq!((restored.x, restored.y, restored.display_anchor_dpi), (-100, 120, Some(192)));
    }

    #[test]
    fn ini_round_trips_defaults_modules_themes_and_modes() {
        for original in ["", Config::template().as_str(), "# legacy\r\nx=10"] {
            let (mut c, _) = Config::parse(original, |w| panic!("{w}"));
            assert_eq!(c.enable_shelf, original.contains("enable_shelf=true"));
            assert_eq!(c.toolbox_enabled(), c.enable_shelf);
            assert!(!c.enable_lyrics && c.netease_log_progress && c.netease_cdp_port == 0);
            c.enable_shelf = false;
            assert!(!c.toolbox_enabled());
            c.enable_todo = true;
            assert!(!c.clipboard_win_v);
            c.enable_clipboard = true;
            c.clipboard_win_v = true;
            c.clipboard_limit = 53;
            assert!(!c.enable_mail && !c.mail_notifications);
            c.enable_mail = true;
            c.mail_notifications = true;
            c.enable_quota = true;
            c.enable_notifications = true;
            c.notifications_wpn_db = true;
            c.notifications_show_body = true;
            c.enable_lyrics = true;
            c.lyrics_in_island = false;
            c.karaoke_lyrics = true;
            c.netease_cdp_port = 9223;
            c.cjk_font_family = "Yu Gothic UI".into();
            c.favorite_hotkey = "Ctrl+Shift+F9".into();
            c.dock_mode = DockMode::Strip;
            c.card_style = CardStyle::Portrait;
            c.mini_style = MiniStyle::Vinyl;
            let text = c.serialize(original);
            assert!(!text.contains("api_key"));
            let (saved, migrate) = Config::parse(&text, |w| panic!("{w}"));
            assert!(!migrate && saved == c);
            assert_eq!(saved.serialize(&text), text);
        }
        assert_eq!(Config::parse("theme=graphite", |_| {}).0.surface_style, SurfaceStyle::Flat);
        for surface_style in SurfaceStyle::ALL {
            let mut c = Config { surface_style, bg_alpha: 81, ..Config::default() };
            c.apply_theme_preset(Theme::Taskbar);
            let saved = Config::parse(&c.serialize(""), |w| panic!("{w}")).0;
            assert_eq!((saved.surface_style, saved.theme, saved.bg_alpha), (surface_style, Theme::Taskbar, 81));
        }
        for theme in Theme::ALL {
            let (c, _) = Config::parse(&format!("theme={}", theme.as_str()), |w| panic!("{w}"));
            assert_eq!((c.theme, c.bg_alpha), (theme, theme.preset_alpha()));
            assert!(!c.has_custom_colors());
        }
    }

    #[test]
    fn legacy_configs_keep_the_pre_shelf_canvas_at_high_dpi() {
        let legacy = "width=1280\r\nheight=400\r\ncard_scale=1\r\n";
        let old = Config::parse(legacy, |w| panic!("{w}")).0;
        assert!(!old.enable_shelf && crate::render::card_size_within_budget(&old, 192));
        let explicit = Config::parse(&format!("{legacy}enable_shelf=true"), |w| panic!("{w}")).0;
        assert!(explicit.enable_shelf && !crate::render::card_size_within_budget(&explicit, 192));
        let off = Config::parse(&format!("{legacy}enable_shelf=false"), |w| panic!("{w}")).0;
        assert_eq!(off.enable_shelf, old.enable_shelf);
        assert!(Config::parse(&Config::template(), |w| panic!("{w}")).0.enable_shelf);
    }

    #[test]
    fn explicit_reload_rejects_a_broken_clipboard_draft_before_applying() {
        for text in ["", "\u{feff}\r\n# empty\n; comment", "enable_clipboard=true\nclipboard_win_v=maybe",
            "enable_clipboard=false\nclipboard_limit=invalid", "clipboard_win_v=true\nnot a field"] {
            assert!(Config::validated_reload(text).is_err());
        }
        let saved = Config::validated_reload("enable_clipboard=true\nclipboard_win_v=true").unwrap();
        assert!(saved.enable_clipboard && saved.clipboard_win_v);
        assert!(!Config::validated_reload("enable_clipboard=true").unwrap().clipboard_win_v);
    }

    #[test]
    fn global_hotkeys_default_off_and_round_trip_independently() {
        let legacy = "favorite_hotkey=Ctrl+Alt+L\r\n";
        let old = Config::parse(legacy, |w| panic!("{w}")).0;
        assert!(old.hotkey_toggle.is_empty() && old.hotkey_play_pause.is_empty()
            && old.hotkey_todo.is_empty() && old.hotkey_clipboard.is_empty());
        let c = Config { hotkey_toggle: "Alt+Shift+C".into(), hotkey_play_pause: "Ctrl+Alt+P".into(),
            hotkey_todo: "Win+Alt+T".into(), hotkey_clipboard: "ctrl + f12".into(), ..old };
        let ini = c.serialize(legacy);
        assert!(ini.starts_with(legacy));
        assert!(Config::parse(&ini, |w| panic!("{w}")).0 == c);
        let edited = Config::parse(&(ini + "hotkey_toggle=Alt++C\nhotkey_todo=\n"), |_| {}).0;
        assert!(edited.hotkey_toggle.is_empty() && edited.hotkey_todo.is_empty());
        assert_eq!(edited.hotkey_clipboard, c.hotkey_clipboard);
    }

    #[test]
    fn spectrum_and_strip_round_trip() {
        let old = Config::parse("dock_mode=strip", |w| panic!("{w}")).0;
        assert_eq!((old.spectrum_style, old.strip_lyrics, old.strip_spectrum), (SpectrumStyle::Bars, false, false));
        for spectrum_style in SpectrumStyle::ALL {
            for strip_lyrics in [false, true] {
                for strip_spectrum in [false, true] {
                    let c = Config { spectrum_style, strip_lyrics, strip_spectrum, ..old.clone() };
                    let ini = c.serialize("");
                    assert!(ini.contains(&format!("spectrum_style={}", spectrum_style.as_str())));
                    assert!(Config::parse(&ini, |w| panic!("{w}")).0 == c);
                }
            }
        }
    }

    #[test]
    fn all_ini_keys_include_internal_window_state_and_preserve_user_lines() {
        let template = Config::template();
        let keys = |text: &str| text.lines().filter(|l| !l.starts_with('#'))
            .filter_map(|l| l.split_once('=').map(|p| p.0.to_owned()))
            .collect::<std::collections::BTreeSet<_>>();
        let defaults = Config::default();
        assert!(Config::parse(&template, |w| panic!("{w}")).0 == defaults);
        assert_eq!(keys(&template).len(), 72);
        assert!(!defaults.reset_to_music);
        assert_eq!(keys(&template), keys(&defaults.serialize("")));
        let saved = Config { reset_to_music: true, settings_w: 1200, settings_h: 910, settings_advanced: true,
            settings_x: Some(-120), settings_y: Some(43), ..defaults };
        let original = "\u{feff}# keep\r\nfuture=preserved\r\n";
        let text = saved.serialize(original);
        assert!(text.starts_with(original));
        assert!(Config::parse(&text, |_| {}).0 == saved);
    }

    #[test]
    fn invalid_values_warn_and_revert_to_defaults() {
        let mut warnings = Vec::new();
        let ini = "\u{feff}x=37\r\n; comment\r\nx=-42\r\nbogus\r\nunknown=x\r\nwidth=480\r\nwidth=no\r\nnetease_cdp_port=9223\r\nnetease_cdp_port=1023\r\nenable_lyrics=true\r\nenable_lyrics=1\r\ncjk_font_family=Noto\0Sans\r\npreferred_app=  ";
        let (c, _) = Config::parse(ini, |w| warnings.push(w.to_string()));
        assert_eq!((c.x, c.width, c.netease_cdp_port, c.enable_lyrics, c.preferred_app), (-42, Config::default().width, 0, false, None));
        assert_eq!(warnings.len(), 6);
        let (c, _) = Config::parse("clipboard_limit=0\nisland_scale=9\ncard_scale=NaN\ncorner_radius=48", |_| {});
        assert_eq!((c.clipboard_limit, c.island_scale, c.card_scale, c.corner_radius), (MIN_CLIPBOARD_LIMIT, MAX_ISLAND_SCALE, 1.0, MAX_CORNER_RADIUS));
    }

    #[test]
    fn legacy_aliases_palettes_fonts_and_portrait_migration() {
        let (c, _) = Config::parse("scale=1.5\ncard_scale=0.8\nui_scale=1.1", |_| {});
        assert_eq!(c.card_scale, 0.8);
        assert_eq!(replace_keys("notifications_db_fallback=true\nother=1\n", &[]), "other=1\n");
        let preset = Theme::Paper.preset_colors();
        let (c, _) = Config::parse("theme=paper\nbg_color=#141416\ntitle_color=#FFFFFF\nartist_color=#8A8A93\naccent_color=#F2F2F4", |_| {});
        assert_eq!((c.bg_color, c.title_color, c.artist_color, c.accent_color), preset);
        let (c, _) = Config::parse("theme=paper\nbg_color=#010203", |_| {});
        assert_eq!(c.bg_color, 0x010203);
        assert_eq!(Config::parse("font=inter\nfont_family=思源宋体", |_| {}).0.effective_font_family(), "思源宋体");
        assert_eq!(Config::parse("font=bogus\nfont_family=Custom", |_| {}).0.effective_font_family(), SEGOE_PRESET_FAMILY);
        for (text, dock, style, migrate) in [
            ("dock_mode=portrait", DockMode::Floating, CardStyle::Portrait, true),
            ("card_style=horizontal\ndock_mode=portrait", DockMode::Floating, CardStyle::Horizontal, true),
            ("dock_mode=portrait\ndock_mode=mini_left", DockMode::MiniLeft, CardStyle::Horizontal, false),
        ] {
            let (c, rewrite) = Config::parse(text, |_| {});
            assert_eq!((c.dock_mode, c.card_style, rewrite), (dock, style, migrate));
        }
    }

    fn temp_root(label: &str) -> io::Result<PathBuf> {
        let root = std::env::temp_dir().join(format!("cattleya-{label}-{}-{}",
            std::process::id(), std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).map_err(io::Error::other)?.as_nanos()));
        fs::create_dir(&root)?;
        Ok(root)
    }

    #[test]
    fn appdata_migration_does_not_replace_either_copy() -> io::Result<()> {
        let root = temp_root("migration")?;
        let target = root.join("Roaming").join("Cattleya").join("config.ini");
        let legacy = root.join("config.ini");
        let source = "\u{feff}; 旧设置\r\nui_scale=1.23\r\nunknown=x";
        fs::write(&legacy, source)?;
        assert_eq!(load_or_migrate(&target, &legacy)?, (source.to_owned(), ConfigSource::Migrated));
        assert_eq!(fs::read_to_string(&target)?, source);
        assert_eq!(fs::read_to_string(&legacy)?, source);
        fs::write(&target, "card_scale=0.95")?;
        assert_eq!(write_atomic(&target, source, false).err().map(|e| e.kind()), Some(io::ErrorKind::AlreadyExists));
        assert_eq!(load_or_migrate(&target, &legacy)?, ("card_scale=0.95".to_owned(), ConfigSource::Existing));
        fs::remove_file(&legacy)?;
        fs::remove_file(&target)?;
        assert_eq!(load_or_migrate(&target, &legacy)?, (Config::template(), ConfigSource::CreatedDefault));
        assert_eq!(load_or_migrate(&target, &legacy)?, (Config::template(), ConfigSource::Existing));
        fs::remove_dir_all(root)
    }

    #[test]
    fn config_source_reports_existing_invalid_without_creating_welcome() -> io::Result<()> {
        let root = temp_root("existing-invalid")?;
        let target = root.join("config.ini");
        let legacy = root.join("legacy.ini");
        fs::write(&target, "width=invalid\n")?;
        let (config, source) = Config::load_from(load_or_migrate(&target, &legacy), |_| panic!("unexpected portrait rewrite"));
        assert_eq!(source, ConfigSource::Existing);
        assert_eq!(config.width, Config::default().width);
        fs::remove_dir_all(root)
    }

    #[test]
    fn competitor_winning_already_exists_always_reports_existing() -> io::Result<()> {
        let root = temp_root("race")?;
        let legacy = root.join("legacy.ini");

        // 1. Competitor writes the exact default template before our publish runs.
        let target_template = root.join("t1").join("config.ini");
        let (text, source) = load_or_migrate_with(&target_template, &legacy, |path, attempted| {
            write_atomic(path, &Config::template(), false)?;
            write_atomic(path, attempted, false)
        })?;
        assert_eq!(source, ConfigSource::Existing);
        assert_eq!(text, Config::template());
        assert_eq!(fs::read_to_string(&target_template)?, Config::template());

        // 2. Competitor writes a custom config when neither target nor legacy existed.
        let target_custom = root.join("t2").join("config.ini");
        let winner = "card_scale=0.88";
        let (text, source) = load_or_migrate_with(&target_custom, &legacy, |path, attempted| {
            write_atomic(path, winner, false)?;
            write_atomic(path, attempted, false)
        })?;
        assert_eq!(source, ConfigSource::Existing);
        assert_eq!(text, winner);
        assert_eq!(fs::read_to_string(&target_custom)?, winner);

        // 3. Competitor writes a custom config while a legacy file exists.
        fs::write(&legacy, "card_scale=1.20")?;
        let target_legacy = root.join("t3").join("config.ini");
        let winner_legacy = "card_scale=0.77";
        let (text, source) = load_or_migrate_with(&target_legacy, &legacy, |path, attempted| {
            write_atomic(path, winner_legacy, false)?;
            write_atomic(path, attempted, false)
        })?;
        assert_eq!(source, ConfigSource::Existing);
        assert_eq!(text, winner_legacy);
        assert_eq!(fs::read_to_string(&target_legacy)?, winner_legacy);
        assert_eq!(fs::read_to_string(&legacy)?, "card_scale=1.20");

        fs::remove_dir_all(root)
    }

    #[test]
    fn load_failures_fall_back_to_defaults_without_welcome_source() -> io::Result<()> {
        let root = temp_root("fallback")?;
        let legacy_missing = root.join("missing-legacy.ini");

        // 1. Publish fails with PermissionDenied.
        let target_denied = root.join("denied").join("config.ini");
        let denied = load_or_migrate_with(&target_denied, &legacy_missing, |_, _| {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
        });
        let (config, source) = Config::load_from(denied, |_| panic!("unexpected portrait rewrite"));
        assert_eq!(source, ConfigSource::FallbackDefault);
        assert!(config == Config::default());

        // 2. Target path is unreadable (a directory).
        let target_dir = root.join("target-dir");
        fs::create_dir(&target_dir)?;
        let (config, source) = Config::load_from(load_or_migrate(&target_dir, &legacy_missing), |_| {});
        assert_eq!(source, ConfigSource::FallbackDefault);
        assert!(config == Config::default());

        // 3. Legacy path is unreadable (a directory).
        let target_missing = root.join("unwritten").join("config.ini");
        let legacy_dir = root.join("legacy-dir");
        fs::create_dir(&legacy_dir)?;
        let (config, source) = Config::load_from(load_or_migrate(&target_missing, &legacy_dir), |_| {});
        assert_eq!(source, ConfigSource::FallbackDefault);
        assert!(config == Config::default());
        assert!(!target_missing.exists());

        // 4. AlreadyExists followed by unreadable target (directory created before publish).
        let target_race_dir = root.join("race-dir");
        let race_err = load_or_migrate_with(&target_race_dir, &legacy_missing, |path, _| {
            fs::create_dir(path)?;
            Err(io::Error::new(io::ErrorKind::AlreadyExists, "exists"))
        });
        let (config, source) = Config::load_from(race_err, |_| {});
        assert_eq!(source, ConfigSource::FallbackDefault);
        assert!(config == Config::default());

        fs::remove_dir_all(root)
    }

    #[test]
    fn explicit_reload_from_path_never_initializes_or_migrates() -> io::Result<()> {
        let root = temp_root("reload-contract")?;
        let target = root.join("Roaming").join("Cattleya").join("config.ini");
        let legacy = root.join("config.ini");
        fs::write(&legacy, "card_scale=1.20")?;

        assert_eq!(Config::reload_from_path(&target).err().map(|e| e.kind()), Some(io::ErrorKind::NotFound));
        assert!(!target.exists());
        assert!(!target.parent().unwrap().exists());

        fs::create_dir_all(target.parent().unwrap())?;
        fs::write(&target, "")?;
        assert_eq!(Config::reload_from_path(&target).err().map(|e| e.kind()), Some(io::ErrorKind::InvalidData));
        fs::write(&target, "width=nope\n")?;
        assert_eq!(Config::reload_from_path(&target).err().map(|e| e.kind()), Some(io::ErrorKind::InvalidData));
        fs::write(&target, "width=480\n")?;
        assert_eq!(Config::reload_from_path(&target)?.width, 480);

        fs::remove_dir_all(root)
    }
}
