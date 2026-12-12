//! The inventory order is also the tab order within each page.
use super::*;
use crate::config::{MAX_CLIPBOARD_LIMIT, MIN_CLIPBOARD_LIMIT};

macro_rules! settings {
    ($(($key:ident, $label:literal, $page:literal, $kind:expr)),+ $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub(super) enum Key { $($key),+ }
        pub(super) const ROWS: &[Row] = &[$(Row { key: Key::$key, label: $label, page: $page, kind: $kind }),+];
    };
}
#[derive(Clone, Copy)]
pub(super) enum Kind {
    Number,
    Text,
    Slider(f32, f32, f32),
    Color,
    Switch,
    Segments,
}
#[derive(Clone, Copy)]
pub(super) struct Row {
    pub(super) key: Key,
    pub(super) label: &'static str,
    pub(super) page: usize,
    pub(super) kind: Kind,
}
settings![
    (ThemeKey, "配色主题", 0, Segments),
    (Style, "主卡样式", 0, Segments),
    (Transition, "封面转场", 0, Segments),
    (FontKey, "字体预设", 0, Segments),
    (CardScale, "主卡缩放", 0, Slider(MIN_CARD_SCALE, MAX_CARD_SCALE, 0.01)),
    (Radius, "圆角", 0, Slider(MIN_CORNER_RADIUS, MAX_CORNER_RADIUS, 1.)),
    (Alpha, "不透明度", 0, Slider(0., 255., 1.)),
    (Dock, "停靠形态", 1, Segments),
    (Mini, "Mini 形态", 1, Segments),
    (
        MiniScale,
        "Mini 缩放",
        1,
        Slider(MIN_MINI_SCALE, MAX_MINI_SCALE, 0.01)
    ),
    (IslandScale, "灵动岛缩放", 1, Slider(MIN_ISLAND_SCALE, MAX_ISLAND_SCALE, 0.01)),
    (IslandWidth, "灵动岛宽度", 1, Slider(176., 300., 1.)),
    (Snap, "边缘吸附", 1, Switch),
    (Peek, "切歌自动弹出", 2, Switch),
    (DurationSec, "停留时长", 2, Slider(600., 6000., 100.)),
    (Spectrum, "显示频谱", 2, Switch),
    (Progress, "显示进度条", 2, Switch),
    (Autostart, "开机自启", 2, Switch),
    (AlwaysOnTop, "窗口置顶", 2, Switch),
    (HideOnFullscreen, "全屏时隐藏", 2, Switch),
    (Through, "鼠标穿透", 2, Switch),
    (Fps, "帧率档位", 2, Segments),
    (EnableTodo, "待办清单", 2, Switch),
    (EnableClipboard, "剪贴板历史", 2, Switch),
    (ClipboardLimit, "剪贴板保留条数", 2, Slider(MIN_CLIPBOARD_LIMIT as f32, MAX_CLIPBOARD_LIMIT as f32, 1.)),
    (EnableQuota, "Agent 额度", 2, Switch),
    (EnableNotifications, "系统通知（实验）", 2, Switch),
    (NotificationsShowBody, "显示通知正文", 2, Switch),
    (NotificationsDbFallback, "无包兼容实验", 2, Switch),
    (EnableLyrics, "同步歌词", 2, Switch),
    (LyricsInIsland, "灵动岛歌词", 2, Switch),
    (LyricsTranslation, "歌词译文", 2, Switch),
    (Width, "画布宽度", 3, Number),
    (Height, "画布高度", 3, Number),
    (Bg, "背景色", 3, Color),
    (TitleColor, "歌名色", 3, Color),
    (ArtistColor, "歌手色", 3, Color),
    (Accent, "强调色", 3, Color),
    (Family, "自定义字体名", 4, Text),
    (CjkFamily, "中日文字体", 4, Text),
    (TitleSize, "歌名字号", 4, Number),
    (ArtistSize, "歌手字号", 4, Number),
    (X, "位置 X", 5, Number),
    (Y, "位置 Y", 5, Number),
    (OffsetX, "灵动岛偏移 X", 5, Number),
    (OffsetY, "灵动岛偏移 Y", 5, Number),
    (Distance, "边缘吸附距离", 5, Number),
    (App, "首选播放器", 6, Text),
    (Fallback, "回退到其他播放器", 6, Switch),
    (FavoriteHotkey, "喜欢快捷键", 6, Text),
    (NeteaseLogProgress, "网易云日志进度", 6, Switch),
    (NeteaseCdpPort, "网易云 CDP 端口（高级/可选）", 6, Number),
];
impl Key {
    pub(super) fn row(self) -> Row {
        ROWS[self as usize]
    }
    pub(super) fn value(self, c: &Config) -> String {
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
            CardScale => format!("{:.2}", c.card_scale),
            IslandScale => format!("{:.2}", c.island_scale),
            MiniScale => format!("{:.2}", c.mini_scale),
            Family => c.font_family.to_string(),
            CjkFamily => c.cjk_font_family.clone(),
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
            DurationSec => (c.peek_duration_sec * 1000.).round().to_string(),
            IslandWidth => c.island_width.to_string(),
            Fps => (c.fps_mode as usize).to_string(),
            App => c.preferred_app.clone().unwrap_or_default(),
            FavoriteHotkey => c.favorite_hotkey.clone(),
            NeteaseLogProgress => c.netease_log_progress.to_string(),
            NeteaseCdpPort => c.netease_cdp_port.to_string(),
            Fallback => c.fallback_any_player.to_string(),
            Spectrum => c.spectrum_enabled.to_string(),
            Progress => c.progress_enabled.to_string(),
            Through => c.click_through.to_string(),
            AlwaysOnTop => c.always_on_top.to_string(),
            Autostart => c.autostart.to_string(),
            HideOnFullscreen => c.hide_on_fullscreen.to_string(),
            EnableTodo => c.enable_todo.to_string(),
            EnableClipboard => c.enable_clipboard.to_string(),
            EnableQuota => c.enable_quota.to_string(),
            EnableNotifications => c.enable_notifications.to_string(),
            NotificationsShowBody => c.notifications_show_body.to_string(),
            NotificationsDbFallback => c.notifications_db_fallback.to_string(),
            EnableLyrics => c.enable_lyrics.to_string(),
            LyricsInIsland => c.lyrics_in_island.to_string(),
            LyricsTranslation => c.lyrics_translation.to_string(),
            ClipboardLimit => c.clipboard_limit.to_string(),
        }
    }
    pub(super) fn assign(self, c: &mut Config, v: &str) -> std::result::Result<(), String> {
        let v = v.trim();
        let bad = || format!("{}必须是有效整数。", self.row().label);
        match self {
            Width => {
                c.width = {
                    let n = v.parse().map_err(|_| bad())?;
                    if !(crate::config::MIN_WIDTH..=MAX_WIDTH).contains(&n) {
                        return Err(format!(
                            "画布宽度必须在 {} 到 {MAX_WIDTH} 之间。",
                            crate::config::MIN_WIDTH
                        ));
                    }
                    n
                }
            }
            Height => {
                c.height = {
                    let n = v.parse().map_err(|_| bad())?;
                    if !(crate::config::MIN_HEIGHT..=MAX_HEIGHT).contains(&n) {
                        return Err(format!(
                            "画布高度必须在 {} 到 {MAX_HEIGHT} 之间。",
                            crate::config::MIN_HEIGHT
                        ));
                    }
                    n
                }
            }
            Radius => {
                c.corner_radius = v
                    .parse::<f32>()
                    .ok()
                    .filter(|n| {
                        n.is_finite() && (MIN_CORNER_RADIUS..=MAX_CORNER_RADIUS).contains(n)
                    })
                    .ok_or_else(|| {
                        format!("圆角必须在 {MIN_CORNER_RADIUS} 到 {MAX_CORNER_RADIUS} 之间。")
                    })?;
            }
            Alpha => c.bg_alpha = v.parse().map_err(|_| bad())?,
            ThemeKey => {
                let theme = *Theme::ALL
                    .get(v.parse::<usize>().map_err(|_| bad())?)
                    .ok_or_else(bad)?;
                c.apply_theme_preset(theme);
            }
            key @ (Bg | TitleColor | ArtistColor | Accent) => {
                let (bg, title, artist, accent) = c.theme.preset_colors();
                let (dest, default) = match key {
                    Bg => (&mut c.bg_color, bg),
                    TitleColor => (&mut c.title_color, title),
                    ArtistColor => (&mut c.artist_color, artist),
                    _ => (&mut c.accent_color, accent),
                };
                *dest = if v.is_empty() {
                    default
                } else {
                    let hex = v.trim_start_matches('#');
                    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err("请输入有效的十六进制颜色。".into());
                    }
                    let rgb = match hex.len() {
                        3 => hex.chars().flat_map(|c| [c, c]).collect::<String>(),
                        6 => hex.to_owned(),
                        8 => hex[..6].to_owned(),
                        _ => return Err("颜色需要 3、6 或 8 位十六进制数。".into()),
                    };
                    u32::from_str_radix(&rgb, 16).map_err(|_| bad())?
                };
            }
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
                c.cover_transition = *CoverTransition::ALL
                    .get(v.parse::<usize>().map_err(|_| bad())?)
                    .ok_or_else(bad)?;
            }
            Style => {
                c.card_style = *CardStyle::ALL
                    .get(v.parse::<usize>().map_err(|_| bad())?)
                    .ok_or_else(bad)?
            }
            CardScale | IslandScale | MiniScale => {
                let (scale, min, max) = match self {
                    CardScale => (&mut c.card_scale, MIN_CARD_SCALE, MAX_CARD_SCALE),
                    IslandScale => (&mut c.island_scale, MIN_ISLAND_SCALE, MAX_ISLAND_SCALE),
                    _ => (&mut c.mini_scale, MIN_MINI_SCALE, MAX_MINI_SCALE),
                };
                *scale = v.parse::<f32>().ok().filter(|n| (min..=max).contains(n))
                    .ok_or_else(|| format!("{}必须在 {min:.2} 到 {max:.2} 之间。", self.row().label))?;
            }
            Family => {
                if v.is_empty() || v.contains('\0') {
                    return Err("请输入字体名称。".into());
                }
                c.set_font_family(v.to_owned());
            }
            CjkFamily => {
                if v.contains(['\0', '\n', '\r']) {
                    return Err(bad());
                }
                c.cjk_font_family = v.to_owned();
            }
            TitleSize => {
                c.title_size = v
                    .parse::<f32>()
                    .ok()
                    .filter(|n| n.is_finite() && (MIN_TITLE_SIZE..=MAX_TITLE_SIZE).contains(n))
                    .ok_or_else(|| {
                        format!("歌名字号必须在 {MIN_TITLE_SIZE} 到 {MAX_TITLE_SIZE} 之间。")
                    })?;
            }
            ArtistSize => {
                c.artist_size = v
                    .parse::<f32>()
                    .ok()
                    .filter(|n| n.is_finite() && (MIN_ARTIST_SIZE..=MAX_ARTIST_SIZE).contains(n))
                    .ok_or_else(|| {
                        format!("歌手字号必须在 {MIN_ARTIST_SIZE} 到 {MAX_ARTIST_SIZE} 之间。")
                    })?;
            }
            Dock => {
                c.dock_mode = *DockMode::ALL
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
                    .filter(|n| n.is_finite() && (600.0..=6000.0).contains(n))
                    .ok_or_else(|| "停留时长必须在 600 到 6000 毫秒之间。".to_owned())?
                    / 1000.;
            }
            IslandWidth => {
                c.island_width = v
                    .parse::<i32>()
                    .ok()
                    .filter(|n| (MIN_ISLAND_WIDTH..=MAX_ISLAND_WIDTH).contains(n))
                    .ok_or_else(|| {
                        format!("胶囊宽度必须在 {MIN_ISLAND_WIDTH} 到 {MAX_ISLAND_WIDTH} 之间。")
                    })?;
            }
            Fps => {
                c.fps_mode = *FpsMode::ALL
                    .get(v.parse::<usize>().map_err(|_| bad())?)
                    .ok_or_else(bad)?
            }
            App => c.preferred_app = (!v.is_empty()).then(|| v.to_owned()),
            FavoriteHotkey => {
                if !v.is_empty() && (v.contains(['\r', '\n']) || crate::desktop::parse_hotkey(v).is_none()) {
                    return Err("请输入有效的快捷键（如 Ctrl+Alt+L），留空禁用。".into());
                }
                c.favorite_hotkey = v.to_owned();
            }
            NeteaseLogProgress => c.netease_log_progress = v.parse().map_err(|_| bad())?,
            NeteaseCdpPort => {
                c.netease_cdp_port = crate::config::parse_netease_cdp_port(v)
                    .ok_or_else(|| "网易云 CDP 端口须为 0（关闭）或 1024 至 65535。".to_owned())?;
            }
            Fallback => c.fallback_any_player = v.parse().map_err(|_| bad())?,
            Spectrum => c.spectrum_enabled = v.parse().map_err(|_| bad())?,
            Progress => c.progress_enabled = v.parse().map_err(|_| bad())?,
            Through => c.click_through = v.parse().map_err(|_| bad())?,
            AlwaysOnTop => c.always_on_top = v.parse().map_err(|_| bad())?,
            Autostart => c.autostart = v.parse().map_err(|_| bad())?,
            HideOnFullscreen => c.hide_on_fullscreen = v.parse().map_err(|_| bad())?,
            EnableTodo => c.enable_todo = v.parse().map_err(|_| bad())?,
            EnableClipboard => c.enable_clipboard = v.parse().map_err(|_| bad())?,
            EnableQuota => c.enable_quota = v.parse().map_err(|_| bad())?,
            EnableNotifications => c.enable_notifications = v.parse().map_err(|_| bad())?,
            NotificationsShowBody => c.notifications_show_body = v.parse().map_err(|_| bad())?,
            NotificationsDbFallback => c.notifications_db_fallback = v.parse().map_err(|_| bad())?,
            EnableLyrics => c.enable_lyrics = v.parse().map_err(|_| bad())?,
            LyricsInIsland => c.lyrics_in_island = v.parse().map_err(|_| bad())?,
            LyricsTranslation => c.lyrics_translation = v.parse().map_err(|_| bad())?,
            ClipboardLimit => {
                c.clipboard_limit = v.parse::<u32>().ok()
                    .filter(|n| (MIN_CLIPBOARD_LIMIT..=MAX_CLIPBOARD_LIMIT).contains(n))
                    .ok_or_else(|| format!("剪贴板保留条数必须在 {MIN_CLIPBOARD_LIMIT} 到 {MAX_CLIPBOARD_LIMIT} 之间。"))?;
            }
        }
        Ok(())
    }
    pub(super) fn dim(self, c: &Config) -> bool {
        match self {
            Mini | MiniScale => !c.dock_mode.is_mini(),
            Snap => matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop),
            IslandWidth | IslandScale => !matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop),
            OffsetX | OffsetY => c.dock_mode != DockMode::Island,
            Distance => !c.edge_snap_enabled,
            DurationSec => !c.peek_on_track_change,
            LyricsInIsland | LyricsTranslation => !c.enable_lyrics,
            ClipboardLimit => !c.enable_clipboard,
            NotificationsShowBody | NotificationsDbFallback => !c.enable_notifications,
            Fallback => c.preferred_app.is_none(),
            Bg | TitleColor | ArtistColor | Accent => c.theme == Theme::Ambient,
            _ => false,
        }
    }
}

pub(super) fn advanced_custom_count(c: &Config, defaults: &Config) -> usize {
    ROWS.iter()
        .filter(|r| r.page >= 3 && r.key.value(c) != r.key.value(defaults))
        .count()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inventory_and_lookup_agree() {
        assert_eq!(ROWS.len(), 52);
        assert_eq!(ROWS.iter().filter(|r| r.page < 3).count(), 32);
        for r in ROWS {
            assert_eq!(r.key.row().key, r.key);
        }
    }
    #[test]
    fn notification_permissions_are_separate_applied_switches() {
        let mut draft = Config::default();
        let mut saved = draft.clone();
        assert!(NotificationsShowBody.dim(&draft) && NotificationsDbFallback.dim(&draft));
        for key in [EnableNotifications, NotificationsShowBody, NotificationsDbFallback] {
            assert!(!key.dim(&draft));
            assert!(key.assign(&mut draft, "yes").is_err());
            assert_eq!(key.value(&draft), "false");
            assert!(key.assign(&mut draft, "true").is_ok());
            copy_field(&mut saved, &draft, key);
            assert_eq!(key.value(&saved), "true");
        }
        assert!(EnableNotifications.assign(&mut saved, "false").is_ok());
        assert!(NotificationsShowBody.dim(&saved) && NotificationsDbFallback.dim(&saved));
        assert!(!saved.toolbox_enabled());
    }

    #[test]
    fn lyric_switches_preserve_preferences_when_disabled() {
        let mut draft = Config::default();
        let mut saved = draft.clone();
        assert!(LyricsInIsland.dim(&draft) && LyricsTranslation.dim(&draft));
        assert!(EnableLyrics.assign(&mut draft, "true").is_ok());
        for key in [LyricsInIsland, LyricsTranslation] {
            assert!(!key.dim(&draft));
            assert!(key.assign(&mut draft, "false").is_ok());
            assert!(key.assign(&mut draft, "invalid").is_err());
            copy_field(&mut saved, &draft, key);
            assert_eq!(key.value(&saved), "false");
        }
        copy_field(&mut saved, &draft, EnableLyrics);
        assert_eq!(EnableLyrics.value(&saved), "true");
        assert!(!saved.toolbox_enabled());
        assert!(EnableLyrics.assign(&mut saved, "false").is_ok());
        assert!(LyricsInIsland.dim(&saved) && LyricsTranslation.dim(&saved));
        assert!(!saved.lyrics_in_island && !saved.lyrics_translation);
    }

    #[test]
    fn netease_controls_validate_and_copy_independently() {
        let mut draft = Config::default();
        let mut saved = draft.clone();
        assert!(NeteaseLogProgress.assign(&mut draft, "false").is_ok());
        assert!(NeteaseLogProgress.assign(&mut draft, "no").is_err());
        copy_field(&mut saved, &draft, NeteaseLogProgress);
        assert_eq!(NeteaseLogProgress.value(&saved), "false");
        for valid in ["1024", "9223", "65535", "0"] {
            assert!(NeteaseCdpPort.assign(&mut draft, valid).is_ok());
            for invalid in ["", "1", "1023", "65536", "-1", "1234.5"] {
                assert!(NeteaseCdpPort.assign(&mut draft, invalid).is_err());
                assert_eq!(NeteaseCdpPort.value(&draft), valid);
            }
            copy_field(&mut saved, &draft, NeteaseCdpPort);
            assert_eq!(NeteaseCdpPort.value(&saved), valid);
            assert!(!saved.netease_log_progress);
        }
    }

    #[test]
    fn optional_font_and_hotkey_validate_copy_and_clear() {
        let mut c = Config::default();
        let mut saved = c.clone();
        for (key, value, invalid) in [
            (CjkFamily, "Noto Serif SC", "Noto\0Serif"),
            (FavoriteHotkey, "Ctrl+Shift+F9", "Ctrl++L"),
        ] {
            assert!(key.assign(&mut c, value).is_ok());
            assert!(key.assign(&mut c, invalid).is_err());
            copy_field(&mut saved, &c, key);
            assert_eq!(key.value(&saved), value);
            assert!(key.assign(&mut c, "   ").is_ok());
            assert!(key.value(&c).is_empty());
        }
        assert_eq!(c.effective_font_family(), Config::default().effective_font_family());
    }

    #[test]
    fn toolbox_controls_validate_and_copy_independently() {
        let mut c = Config::default();
        let mut saved = c.clone();
        assert!(ClipboardLimit.dim(&c));
        assert!(EnableTodo.assign(&mut c, "true").is_ok());
        assert!(ClipboardLimit.dim(&c));
        assert!(EnableClipboard.assign(&mut c, "true").is_ok());
        assert!(!ClipboardLimit.dim(&c));
        for limit in ["10", "73", "100"] {
            assert!(ClipboardLimit.assign(&mut c, limit).is_ok());
            assert_eq!(ClipboardLimit.value(&c), limit);
        }
        for invalid in ["9", "101", "-1", "10.1", ""] {
            assert!(ClipboardLimit.assign(&mut c, invalid).is_err());
            assert_eq!(c.clipboard_limit, 100);
        }
        assert!(EnableQuota.assign(&mut c, "yes").is_err());
        assert!(!c.enable_quota);
        assert!(EnableQuota.assign(&mut c, "true").is_ok());
        for key in [EnableTodo, EnableClipboard, ClipboardLimit, EnableQuota] {
            copy_field(&mut saved, &c, key);
            assert_eq!(key.value(&saved), key.value(&c));
        }
        assert!(saved.enable_todo && saved.enable_clipboard && saved.enable_quota);
        assert_eq!(saved.clipboard_limit, 100);
    }

    #[test]
    fn strip_and_theme_segments_round_trip_without_resetting_custom_opacity() {
        let mut c = Config::default();
        for mode in DockMode::ALL {
            let value = (mode as usize).to_string();
            assert!(Dock.assign(&mut c, &value).is_ok());
            assert_eq!(Dock.value(&c), value);
        }
        assert_eq!(c.dock_mode, DockMode::Strip);
        for theme in Theme::ALL {
            let value = (theme as usize).to_string();
            assert!(ThemeKey.assign(&mut c, &value).is_ok());
            assert_eq!(ThemeKey.value(&c), value);
            assert_eq!(c.bg_alpha, theme.preset_alpha());
        }
        assert!(Alpha.assign(&mut c, "0").is_ok());
        assert!(ThemeKey.assign(&mut c, "0").is_ok());
        assert_eq!(c.bg_alpha, 0);
    }

    #[test]
    fn advanced_count_and_validation() {
        let defaults = Config::default();
        let mut c = defaults.clone();
        c.width += 1;
        c.x += 1;
        c.progress_enabled = !c.progress_enabled;
        assert_eq!(advanced_custom_count(&c, &defaults), 2);
        assert!(Width.assign(&mut c, "2").is_err());
        assert!(DurationSec.assign(&mut c, "6001").is_err());
        assert!(DurationSec.assign(&mut c, "1700").is_ok());
        assert_eq!(DurationSec.value(&c), "1700");
    }
}

pub(super) fn copy_field(dst: &mut Config, src: &Config, key: Key) {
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
        CardScale => dst.card_scale = src.card_scale,
        IslandScale => dst.island_scale = src.island_scale,
        Family => dst.font_family = src.font_family.clone(),
        CjkFamily => dst.cjk_font_family.clone_from(&src.cjk_font_family),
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
        FavoriteHotkey => dst.favorite_hotkey.clone_from(&src.favorite_hotkey),
        NeteaseLogProgress => dst.netease_log_progress = src.netease_log_progress,
        NeteaseCdpPort => dst.netease_cdp_port = src.netease_cdp_port,
        Fallback => dst.fallback_any_player = src.fallback_any_player,
        Spectrum => dst.spectrum_enabled = src.spectrum_enabled,
        Progress => dst.progress_enabled = src.progress_enabled,
        Through => dst.click_through = src.click_through,
        AlwaysOnTop => dst.always_on_top = src.always_on_top,
        Autostart => dst.autostart = src.autostart,
        HideOnFullscreen => dst.hide_on_fullscreen = src.hide_on_fullscreen,
        EnableTodo => dst.enable_todo = src.enable_todo,
        EnableClipboard => dst.enable_clipboard = src.enable_clipboard,
        EnableQuota => dst.enable_quota = src.enable_quota,
        EnableNotifications => dst.enable_notifications = src.enable_notifications,
        NotificationsShowBody => dst.notifications_show_body = src.notifications_show_body,
        NotificationsDbFallback => dst.notifications_db_fallback = src.notifications_db_fallback,
        EnableLyrics => dst.enable_lyrics = src.enable_lyrics,
        LyricsInIsland => dst.lyrics_in_island = src.lyrics_in_island,
        LyricsTranslation => dst.lyrics_translation = src.lyrics_translation,
        ClipboardLimit => dst.clipboard_limit = src.clipboard_limit,
    }
}
