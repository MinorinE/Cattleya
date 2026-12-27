//! The inventory order is also the tab order within each page.
use super::*;
use crate::config::{MAX_CLIPBOARD_LIMIT, MIN_CLIPBOARD_LIMIT, MIN_WIDTH, MIN_HEIGHT};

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
// Only the UI representations differ: segments use indices, durations use ms.
macro_rules! display {
    ($v:expr, DurationSec, $codec:tt) => { ($v * 1000.).round().to_string() };
    ($v:expr, Radius, $codec:tt) => { $v.to_string() };
    ($v:expr, $key:ident, (scale, $lo:expr, $hi:expr)) => { format!("{:.2}", $v) };
    ($v:expr, $key:ident, choice) => { ($v as usize).to_string() };
    ($v:expr, $key:ident, $codec:tt) => { crate::config::ini_value!($v, $codec) };
}

fn color_input(v: &str, default: u32) -> std::result::Result<u32, String> {
    if v.is_empty() { return Ok(default); }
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
    u32::from_str_radix(&rgb, 16).map_err(|_| "请输入有效的十六进制颜色。".into())
}

// Unlike the INI reader, the settings form reports out-of-range edits instead
// of clamping them. Only compound changes and UI-specific formats need cases.
macro_rules! edit {
    ($c:ident, $v:ident, DurationSec, $field:ident, $ty:ty, $codec:tt, $bad:ident) => {{
        let lo = $crate::config::MIN_PEEK_DURATION_SEC * 1000.;
        let hi = $crate::config::MAX_PEEK_DURATION_SEC * 1000.;
        $c.$field = $v.parse::<f32>().ok().filter(|n| (lo..=hi).contains(n))
            .ok_or_else(|| format!("停留时长必须在 {lo} 到 {hi} 毫秒之间。"))? / 1000.
    }};
    ($c:ident, $v:ident, FavoriteHotkey, $field:ident, $ty:ty, value, $bad:ident) => {
        edit!($c, $v, FavoriteHotkey, $field, $ty, hotkey, $bad)
    };
    ($c:ident, $v:ident, $k:ident, $field:ident, $ty:ty, hotkey, $bad:ident) => {{
        if !$v.is_empty() && ($v.contains(['\r', '\n']) || crate::desktop::parse_hotkey($v).is_none()) {
            return Err("快捷键如 Ctrl+Alt+P，留空禁用。Use Ctrl+Alt+P or leave blank.".into());
        }
        $c.$field = $v.to_owned();
    }};
    ($c:ident, $v:ident, $k:ident, $field:ident, $ty:ty, rgb, $bad:ident) => {{
        let p = $c.theme.preset_colors();
        let default = match Key::$k { Bg => p.0, TitleColor => p.1, ArtistColor => p.2, _ => p.3 };
        $c.$field = color_input($v, default)?;
    }};
    ($c:ident, $v:ident, $k:ident, $field:ident, $ty:ty, family, $bad:ident) => {{
        if $v.is_empty() || $v.contains('\0') { return Err("请输入字体名称。".into()); }
        $c.set_font_family($v.to_owned());
    }};
    ($c:ident, $v:ident, $k:ident, $field:ident, $ty:ty, cjk, $bad:ident) => {{
        if $v.contains(['\0', '\n', '\r']) { return Err($bad()); }
        $c.$field = $v.to_owned();
    }};
    ($c:ident, $v:ident, $k:ident, $field:ident, $ty:ty, choice, $bad:ident) => {{
        let item = $v.parse::<usize>().ok().and_then(|i| <$ty>::ALL.get(i).copied()).ok_or_else($bad)?;
        edit!(@choice $c, $field, item)
    }};
    (@choice $c:ident, theme, $v:ident) => { $c.apply_theme_preset($v) };
    (@choice $c:ident, font, $v:ident) => { $c.apply_font_preset($v) };
    (@choice $c:ident, $field:ident, $v:ident) => { $c.$field = $v };
    ($c:ident, $v:ident, $k:ident, $field:ident, $ty:ty, app, $bad:ident) => {
        $c.$field = (!$v.is_empty()).then(|| $v.to_owned())
    };
    ($c:ident, $v:ident, $k:ident, $field:ident, $ty:ty, port, $bad:ident) => {
        $c.$field = crate::config::parse_netease_cdp_port($v)
            .ok_or_else(|| "网易云 CDP 端口须为 0（关闭）或 1024 至 65535。".to_owned())?
    };
    ($c:ident, $v:ident, $k:ident, $field:ident, $ty:ty, ($rule:ident, $lo:expr, $hi:expr), $bad:ident) => {
        $c.$field = $v.parse::<$ty>().ok().filter(|n| ($lo..=$hi).contains(n))
            .ok_or_else(|| format!("{}必须在 {} 到 {} 之间。", Key::$k.row().label, $lo, $hi))?
    };
    ($c:ident, $v:ident, $k:ident, $field:ident, $ty:ty, value, $bad:ident) => {{
        let next: $ty = $v.parse().map_err(|_| $bad())?;
        edit!(@coordinate $c, $field, next);
        $c.$field = next;
    }};
    (@coordinate $c:ident, x, $v:ident) => {
        if $c.x != $v { $c.display_anchor_dpi = None; }
    };
    (@coordinate $c:ident, y, $v:ident) => {
        if $c.y != $v { $c.display_anchor_dpi = None; }
    };
    (@coordinate $c:ident, $field:ident, $v:ident) => {};
}

macro_rules! settings {
    ($( $($intro:literal)? $name:ident: $ty:ty = $default:expr, $codec:tt $(=> ($key:ident, $label:literal, $page:literal, $kind:expr, $order:literal))?; )*) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub(super) enum Key { $($($key = $order,)?)* }

        pub(super) const ROWS: &[Row] = &{
            let fields = [ $($(Row { key: Key::$key, label: $label, page: $page, kind: $kind },)?)* ];
            let mut rows = fields;
            let mut i = 0;
            while i < fields.len() {
                rows[fields[i].key as usize] = fields[i];
                i += 1;
            }
            rows
        };

        pub(super) fn copy_field(dst: &mut Config, src: &Config, key: Key) {
            match key { $($(Key::$key => dst.$name.clone_from(&src.$name),)?)* }
        }

        impl Key {
            pub(super) fn value(self, c: &Config) -> String {
                match self { $($(Self::$key => display!(c.$name, $key, $codec),)?)* }
            }

            pub(super) fn assign(self, c: &mut Config, v: &str) -> std::result::Result<(), String> {
                let v = v.trim();
                let bad = || format!("{}必须是有效整数。", self.row().label);
                match self { $($(Self::$key => edit!(c, v, $key, $name, $ty, $codec, bad),)?)* }
                Ok(())
            }
        }
    };
}
crate::config::config_fields!(settings);

impl Key {
    pub(super) fn row(self) -> Row {
        ROWS[self as usize]
    }
    pub(super) fn dim(self, c: &Config) -> bool {
        match self {
            SpectrumLook => !c.spectrum_enabled,
            StripSpectrum => c.dock_mode != DockMode::Strip || !c.spectrum_enabled,
            StripLyrics => c.dock_mode != DockMode::Strip || !c.enable_lyrics,
            Mini | MiniScale => !c.dock_mode.is_mini(),
            Snap => matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop),
            IslandWidth | IslandScale => !matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop),
            OffsetX | OffsetY => c.dock_mode != DockMode::Island,
            Distance => !c.edge_snap_enabled,
            DurationSec => !c.peek_on_track_change,
            LyricsInIsland | LyricsTranslation | KaraokeLyrics => !c.enable_lyrics,
            ClipboardWinV | ClipboardLimit => !c.enable_clipboard,
            NotificationsWpnDb | NotificationsShowBody => !c.enable_notifications,
            MailNotifications => !c.enable_mail,
            Fallback => c.preferred_app.is_none(),
            Bg | TitleColor | ArtistColor | Accent => matches!(c.theme, Theme::Ambient | Theme::Taskbar),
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
    fn inventory_dim_rules_and_field_copy_agree() {
        assert_eq!(ROWS.len(), 66);
        for r in ROWS { assert_eq!(r.key.row().key, r.key); }
        let mut draft = Config::default();
        let mut saved = draft.clone();
        assert!(NotificationsShowBody.dim(&draft) && LyricsInIsland.dim(&draft) && ClipboardLimit.dim(&draft));
        assert!(MailNotifications.dim(&draft));
        for (k, v) in [(ResetToMusic, "true"), (EnableNotifications, "true"),
            (NotificationsWpnDb, "true"), (EnableLyrics, "true"),
            (EnableMail, "true"), (MailNotifications, "true"),
            (EnableShelf, "false"), (EnableClipboard, "true"), (ClipboardWinV, "true"), (ClipboardLimit, "73"), (NeteaseCdpPort, "9223"),
            (CjkFamily, "Noto Serif SC"), (FavoriteHotkey, "Ctrl+Shift+F9")] {
            assert!(k.assign(&mut draft, v).is_ok());
            copy_field(&mut saved, &draft, k);
            assert_eq!(k.value(&saved), v);
        }
        assert!(!NotificationsShowBody.dim(&draft) && !LyricsInIsland.dim(&draft) && !ClipboardLimit.dim(&draft));
        assert!(!MailNotifications.dim(&draft));
        // Mail notification code extraction is independent of ordinary notifications.
        draft.enable_notifications = false;
        assert!(!MailNotifications.dim(&draft));
        draft.enable_mail = false;
        draft.enable_notifications = true;
        assert!(MailNotifications.dim(&draft));
        assert_eq!(advanced_custom_count(&saved, &Config::default()), 3);
    }

    #[test]
    fn global_hotkey_fields_validate_copy_and_clear() {
        let mut draft = Config::default();
        let mut saved = draft.clone();
        for key in [HotkeyToggle, HotkeyPlayPause, HotkeyTodo, HotkeyClipboard] {
            assert!(key.assign(&mut draft, " Shift + SPACE ").is_ok());
            assert!(key.assign(&mut draft, "Ctrl+Ctrl+X").is_err());
            assert!(key.assign(&mut draft, "Alt+\nX").is_err());
            copy_field(&mut saved, &draft, key);
            assert_eq!(key.value(&saved), "Shift + SPACE");
            assert!(key.assign(&mut draft, "").is_ok());
            assert!(key.value(&draft).is_empty());
        }
    }

    #[test]
    fn strip_and_spectrum_dependencies() {
        let mut c = Config { enable_lyrics: true, ..Config::default() };
        assert!(StripLyrics.dim(&c) && StripSpectrum.dim(&c) && !SpectrumLook.dim(&c));
        c.dock_mode = DockMode::Strip;
        assert!(!StripLyrics.dim(&c) && !StripSpectrum.dim(&c));
        c.spectrum_enabled = false;
        assert!(StripSpectrum.dim(&c) && SpectrumLook.dim(&c) && !StripLyrics.dim(&c));
        c.enable_lyrics = false;
        assert!(StripLyrics.dim(&c));
    }

    #[test]
    fn validation_rejects_bad_inputs_and_preserves_custom_opacity() {
        let mut c = Config::default();
        for (k, bad) in [(Width, "2"), (DurationSec, "15001"), (ClipboardLimit, "101"),
            (NeteaseCdpPort, "1023"), (CjkFamily, "a\0b"), (FavoriteHotkey, "Ctrl++L"), (EnableQuota, "yes")] {
            assert!(k.assign(&mut c, bad).is_err());
        }
        assert!(Alpha.assign(&mut c, "0").is_ok());
        assert!(ThemeKey.assign(&mut c, "1").is_ok());
        assert_eq!(c.bg_alpha, 0);
    }
}
