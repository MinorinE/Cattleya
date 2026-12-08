use std::{fs, io::{self, Write}};

const TEMPLATE: &str = "\
# 窗口位置、尺寸与圆角（逻辑像素）
x=100
y=100
width=320
height=84
corner_radius=14

# 颜色与透明度
bg_color=#1E1E24
bg_alpha=215
title_color=#FFFFFF
artist_color=#B8B8C2
accent_color=#E83C3C

# 字体与字号
font_family=Microsoft YaHei UI
title_size=15
artist_size=12

# 首选播放器留空表示自动选择
preferred_app=
fallback_any_player=true
click_through=false
";

#[derive(Clone)]
pub(crate) struct Config {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub corner_radius: f32,
    pub bg_color: u32,
    pub bg_alpha: u8,
    pub title_color: u32,
    pub artist_color: u32,
    pub accent_color: u32,
    pub font_family: String,
    pub title_size: f32,
    pub artist_size: f32,
    pub preferred_app: Option<String>,
    pub fallback_any_player: bool,
    pub click_through: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            x: 100,
            y: 100,
            width: 320,
            height: 84,
            corner_radius: 14.0,
            bg_color: 0x1E1E24,
            bg_alpha: 215,
            title_color: 0xFFFFFF,
            artist_color: 0xB8B8C2,
            accent_color: 0xE83C3C,
            font_family: "Microsoft YaHei UI".into(),
            title_size: 15.0,
            artist_size: 12.0,
            preferred_app: None,
            fallback_any_player: true,
            click_through: false,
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

fn color(value: &str) -> Option<u32> {
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    u32::from_str_radix(hex, 16).ok()
}

impl Config {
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
                "x" => field!(x, value.parse::<i32>().ok()),
                "y" => field!(y, value.parse::<i32>().ok()),
                "width" => field!(width, value.parse::<i32>().ok().filter(|n| *n > 0)),
                "height" => field!(height, value.parse::<i32>().ok().filter(|n| *n > 0)),
                "corner_radius" => field!(corner_radius, value.parse::<f32>().ok().filter(|n| n.is_finite() && *n >= 0.0)),
                "bg_color" => field!(bg_color, color(value)),
                "bg_alpha" => field!(bg_alpha, value.parse::<u8>().ok()),
                "title_color" => field!(title_color, color(value)),
                "artist_color" => field!(artist_color, color(value)),
                "accent_color" => field!(accent_color, color(value)),
                "font_family" => field!(font_family, (!value.is_empty() && !value.contains('\0')).then(|| value.to_owned())),
                "title_size" => field!(title_size, value.parse::<f32>().ok().filter(|n| n.is_finite() && *n > 0.0)),
                "artist_size" => field!(artist_size, value.parse::<f32>().ok().filter(|n| n.is_finite() && *n > 0.0)),
                "preferred_app" => field!(preferred_app, Some((!value.is_empty()).then(|| value.to_owned()))),
                "fallback_any_player" => field!(fallback_any_player, value.parse::<bool>().ok()),
                "click_through" => field!(click_through, value.parse::<bool>().ok()),
                _ => crate::log(format_args!("WARN config.ini line {}: unknown key {key}", index + 1)),
            }
        }
        config
    }
}

pub(crate) fn update_keys(pairs: &[(&str, &str)]) {
    let save = || -> io::Result<()> {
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
    };
    if let Err(err) = save() { crate::log(format_args!("WARN saving config.ini: {err}")); }
}
