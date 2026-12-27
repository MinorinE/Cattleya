//! Draft values, interaction state, and the animations that change them.
use super::*;
use crate::smtc::MediaSnapshot;

// The sample is display-only. Never publish it to SMTC, transport, audio or the tray.
pub(crate) fn media_for_card(live: Option<&MediaSnapshot>, editing: bool) -> Option<&MediaSnapshot> {
    if !editing || live.is_some_and(|m| !m.title.trim().is_empty() || !m.artist.trim().is_empty()
        || !m.album.trim().is_empty() || !m.cover_bytes.is_empty() || m.timeline.is_some()) {
        return live;
    }
    static SAMPLE: std::sync::OnceLock<MediaSnapshot> = std::sync::OnceLock::new();
    Some(SAMPLE.get_or_init(|| MediaSnapshot {
        track_id: 0, ncm_id: None, liked: None, order: Default::default(), timeline: None, app: String::new(), status: "Paused",
        title: "示例曲目".into(), artist: "示例歌手".into(), album: String::new(),
        cover_bytes: [].as_slice().into(), cover_hash: 0,
    }))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Hit {
    Field(Key),
    Swatch(Key),
    ResetColor(Key),
    Segment(Key, usize),
    Nav(usize),
    Readout(Key),
    Status,
    Advanced,
    Button(usize),
    QuotaOpen,
    QuotaRefresh,
    Quota(QuotaAction),
    MailOpen,
    Mail(MailAction),
    Close,
    Preset(usize),
}
#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub(super) enum Motion {
    Hover(Hit),
    Press(Hit),
    Focus(Hit),
    Value(Key),
    Dim(Key),
    Pulse(Key),
    Scroll,
    ScrollBar,
    Advanced,
    NavFade(usize),
}

struct Tween {
    from: f32,
    to: f32,
    value: f32,
    start: Instant,
}

#[derive(Clone, Copy)]
pub(super) struct Fade {
    pub(super) start: Instant,
    pub(super) from: u8,
    pub(super) to: u8,
}

impl Fade {
    pub(super) fn alpha(self, now: Instant) -> u8 {
        let opening = self.to == 255;
        let duration = if opening { 0.140 } else { 0.110 };
        let t = (now.saturating_duration_since(self.start).as_secs_f32() / duration).min(1.);
        let value = mix(self.from as f32, self.to as f32, 1. - (1. - t) * (1. - t));
        if opening { value.floor() as u8 } else { value.ceil() as u8 }
    }
}

pub(super) struct Ui {
    tweens: HashMap<Motion, Tween>,
    pub(super) defaults: Config,
    pub(super) bounds: Box2,
    pub(super) scroll: f32,
    pub(super) scroll_goal: f32,
    pub(super) scroll_until: Option<Instant>,
    pub(super) draft: Config,
    pub(super) base: Config,
    pub(super) raw: HashMap<Key, String>,
    pub(super) error: Option<(Key, String)>,
    pub(super) notice: String,
    pub(super) page: usize,
    pub(super) reset_armed: Option<Instant>,
    pub(super) saved_until: Option<Instant>,
    pub(super) focus: Option<Hit>,
    pub(super) hover: Option<Hit>,
    pub(super) pressed: Option<Hit>,
    pub(super) popup: Option<Key>,
    pub(super) popup_open: bool,
    pub(super) editing: Option<Key>,
    pub(super) quota: quota_page::Form,
    pub(super) mail: mail_page::Form,
    pub(super) springs: HashMap<Motion, Spring>,
    pub(super) fade: Option<Fade>,
    pub(super) pulses: HashMap<Key, Instant>,
    pub(super) moving: bool,
    pub(super) now: Instant,
}
impl Ui {
    pub(super) fn new(c: Config) -> Self {
        let now = Instant::now();
        Self {
            tweens: HashMap::new(),
            defaults: Config::default(),
            bounds: area(0., 0., c.settings_w as f32, c.settings_h as f32),
            scroll: 0.,
            scroll_goal: 0.,
            scroll_until: None,
            base: c.clone(),
            draft: c,
            raw: HashMap::new(),
            error: None,
            notice: String::new(),
            page: 0,
            reset_armed: None,
            saved_until: None,
            focus: None,
            hover: None,
            pressed: None,
            popup: None,
            popup_open: false,
            editing: None,
            quota: Default::default(),
            mail: Default::default(),
            springs: HashMap::new(),
            fade: None,
            pulses: HashMap::new(),
            moving: false,
            now,
        }
    }
    pub(super) fn tween(&mut self, id: Motion, to: f32, duration: f32, delay: f32) -> f32 {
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
    pub(super) fn anim(&mut self, id: Motion, to: f32, omega: f32, initial: f32) -> f32 {
        let sp = self
            .springs
            .entry(id)
            .or_insert_with(|| Spring::fixed(initial, self.now));
        self.moving |= sp.update(to, omega, self.now);
        sp.value
    }
    pub(super) fn change_page(&mut self, page: usize) {
        if !self.page_visible(page) {
            return;
        }
        if self.page != page {
            if self.page == QUOTA_PAGE {
                self.quota = Default::default();
            } else if self.page == MAIL_PAGE {
                self.mail = Default::default();
            }
            self.focus = Some(Hit::Nav(page));
            self.reset_armed = None;
            self.springs.remove(&Motion::Scroll);
            self.scroll = 0.;
            self.scroll_goal = 0.;
            self.page = page;
        }
        self.popup_open = false;
    }
    pub(super) fn value(&self, k: Key) -> String {
        self.raw
            .get(&k)
            .cloned()
            .unwrap_or_else(|| k.value(&self.draft))
    }
    pub(super) fn fade_to(&mut self, to: u8) {
        let start = Instant::now();
        let from = self.fade.map_or(255, |f| f.alpha(start));
        self.fade = Some(Fade { start, from, to });
    }
    pub(super) fn set(&mut self, k: Key, v: String) {
        if k.assign(&mut self.draft, &v).is_ok() {
            self.raw.remove(&k);
            if k == ThemeKey {
                for ck in [Bg, TitleColor, ArtistColor, Accent, Alpha] {
                    self.raw.remove(&ck);
                }
            } else if k == FontKey {
                self.raw.remove(&Family);
            } else if k == EnableClipboard && !self.draft.enable_clipboard {
                // An invalid, now disabled readout must not block opting out.
                self.raw.remove(&ClipboardLimit);
            }
        } else {
            self.raw.insert(k, v);
        }
        self.saved_until = None;
        self.reset_armed = None;
        self.notice.clear();
        self.error = None;
    }
    pub(super) fn invalid(&self, main_dpi: u32) -> Option<(Key, String)> {
        let mut checked = self.draft.clone();
        for row in ROWS {
            let value = self.value(row.key);
            if let Err(err) = row.key.assign(&mut checked, &value) {
                return Some((row.key, err));
            }
        }
        (!Self::fits(&self.draft, main_dpi))
            .then(|| (Width, "窗口尺寸在当前显示器 DPI 下超出位图预算。".into()))
    }
    fn fits(c: &Config, dpi: u32) -> bool {
        let mut horizontal = c.clone();
        horizontal.card_style = CardStyle::Horizontal;
        card_size_within_budget(c, dpi) && card_size_within_budget(&horizontal, dpi)
    }
    // An invalid EDIT string lives in raw, not in the typed draft. It cannot
    // disturb the main card or prevent other valid fields from previewing.
    pub(super) fn preview_candidate(&self, displayed: &Config, dpi: u32) -> Option<Config> {
        let mut candidate = self.draft.clone();
        candidate.autostart = displayed.autostart; // System settings take effect only on Apply/Save.
        candidate.copy_modules_from(displayed);
        (candidate != *displayed && Self::fits(&candidate, dpi)).then_some(candidate)
    }
    pub(super) fn quota_actions_enabled(&self) -> bool {
        self.base.enable_quota && self.draft.enable_quota
    }
    pub(super) fn mail_actions_enabled(&self) -> bool {
        self.base.enable_mail && self.draft.enable_mail
    }

    pub(super) fn mark_saved(&mut self, draft: Config) {
        self.base = draft;
        self.raw.clear();
        self.notice.clear();
        self.error = None;
        self.saved_until = Some(Instant::now() + Duration::from_millis(1600));
    }
    pub(super) fn reset_to_saved(&mut self) -> Config {
        self.draft = self.base.clone();
        self.raw.clear();
        self.notice.clear();
        self.error = None;
        self.popup_open = false;
        self.popup = None;
        self.pressed = None;
        if self.page == QUOTA_PAGE || self.page == MAIL_PAGE || !self.page_visible(self.page) {
            self.change_page(0);
            self.focus = None;
        }
        self.base.clone()
    }
    pub(super) fn dirty(&self) -> usize {
        let theme_changed = self.value(ThemeKey) != ThemeKey.value(&self.base);
        let theme_preset_only = theme_changed
            && !self.draft.has_custom_colors()
            && [Bg, TitleColor, ArtistColor, Accent]
                .into_iter()
                .all(|k| !self.raw.contains_key(&k));
        let preset_alpha = theme_changed && !self.raw.contains_key(&Alpha)
            && self.base.bg_alpha == self.base.theme.preset_alpha()
            && self.draft.bg_alpha == self.draft.theme.preset_alpha();
        let font_changed = self.value(FontKey) != FontKey.value(&self.base);
        let font_preset_only = font_changed
            && !self.raw.contains_key(&Family)
            && self.value(Family) == self.draft.font.family();
        ROWS.iter()
            .filter(|r| {
                if theme_preset_only && matches!(r.key, Bg | TitleColor | ArtistColor | Accent) {
                    return false;
                }
                if (font_preset_only && r.key == Family) || (preset_alpha && r.key == Alpha) {
                    return false;
                }
                self.value(r.key) != r.key.value(&self.base)
            })
            .count()
            + usize::from(self.draft.settings_advanced != self.base.settings_advanced)
    }
    pub(super) fn open_color(&mut self, key: Key) {
        self.popup = Some(key);
        self.popup_open = true;
        self.reveal(key);
        self.springs.remove(&Motion::Scroll);
    }
    pub(super) fn tokens(&self) -> [u32; 6] {
        let (bg, title, artist, accent) = self.draft.theme.preset_colors();
        [bg, title, artist, accent, WIN, WHITE]
    }
    pub(super) fn scroll_by(&mut self, delta: f32) {
        self.scroll_goal = (self.scroll_goal + delta).clamp(0., self.scroll_limit());
        self.scroll_until = Some(Instant::now() + Duration::from_millis(800));
    }
    pub(super) fn page_visible(&self, i: usize) -> bool {
        i < 3 || i < PAGES.len() && (self.draft.settings_advanced
            || i == QUOTA_PAGE && self.base.enable_quota
            || i == MAIL_PAGE && self.base.enable_mail)
    }
    pub(super) fn drag(&mut self, id: Hit, x: i32, scale: f32) {
        if let Hit::Field(k) = id {
            if let Slider(min, max, step) = k.row().kind {
                let r = layout::slider_rects(self.boxes(k).1);
                let fraction = r.fraction_at_pixel(x, scale);
                let value = min + ((max - min) * fraction / step).round() * step;
                self.set(k, ((value * 100.).round() / 100.).to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_isolates_system_and_module_switches_and_cancels_cleanly() {
        let saved = Config { enable_shelf: false, ..Default::default() };
        let mut u = Ui::new(saved.clone());
        u.set(EnableShelf, "true".into());
        u.set(Autostart, "true".into());
        u.set(EnableLyrics, "true".into());
        u.set(EnableTodo, "true".into());
        u.set(EnableClipboard, "true".into());
        u.set(ClipboardWinV, "true".into());
        u.set(ClipboardLimit, "63".into());
        assert!(u.preview_candidate(&saved, 96).is_none());
        u.set(KaraokeLyrics, "true".into());
        assert!(u.preview_candidate(&saved, 96).is_some_and(|c| c.karaoke_lyrics && !c.enable_lyrics));
        u.set(Alpha, "0".into());
        let Some(shown) = u.preview_candidate(&saved, 96) else { panic!("missing preview") };
        assert_eq!(shown.bg_alpha, 0);
        assert!(!shown.autostart && !shown.enable_lyrics && !shown.toolbox_enabled());
        u.mark_saved(u.draft.clone());
        u.set(ClipboardLimit, "101".into());
        assert_eq!(u.invalid(96).map(|(k, _)| k), Some(ClipboardLimit));
        u.set(EnableClipboard, "false".into());
        assert!(u.invalid(96).is_none());
        let restored = u.reset_to_saved();
        assert!(restored.enable_todo && restored.clipboard_win_v && u.dirty() == 0);
    }

    #[test]
    fn valid_ini_peek_durations_do_not_block_unrelated_saves() {
        for seconds in [0., 0.1, 1.7, 10., 15.] {
            for enabled in [false, true] {
                let c = Config { peek_duration_sec: seconds, peek_on_track_change: enabled, ..Config::default() };
                let mut u = Ui::new(c);
                u.set(Alpha, "128".into());
                assert!(u.invalid(96).is_none());
                assert_eq!(u.draft.peek_duration_sec, seconds);
            }
        }
    }

    #[test]
    fn presets_clear_own_invalid_edits_and_preserve_manual_opacity() {
        let mut u = Ui::new(Config::default());
        u.set(Alpha, "256".into());
        u.set(Radius, "-1".into());
        assert_eq!(u.invalid(96).map(|(k, _)| k), Some(Radius));
        u.set(Radius, u.defaults.corner_radius.to_string());
        u.set(ThemeKey, (Theme::Mist as usize).to_string());
        assert_eq!(u.value(Alpha), "210");
        assert_eq!(u.dirty(), 1);
        u.set(Alpha, "137".into());
        u.set(ThemeKey, (Theme::Frost as usize).to_string());
        assert_eq!((u.dirty(), u.value(Alpha).as_str()), (2, "137"));
        u.set(Family, String::new());
        u.set(Width, "?".into());
        u.set(FontKey, "1".into());
        assert!(!u.raw.contains_key(&Family) && u.raw.contains_key(&Width));
    }

    #[test]
    fn fade_media_sample_and_slider_drag_work_across_dpi() {
        let start = Instant::now();
        let open = Fade { start, from: 0, to: 255 };
        assert_eq!((open.alpha(start), open.alpha(start + Duration::from_millis(140))), (0, 255));
        assert!(media_for_card(None, false).is_none() && media_for_card(None, true).is_some());
        let mut u = Ui::new(Config::default());
        let id = Hit::Field(CardScale);
        for scale in [1., 1.25, 1.5] {
            let track = layout::slider_rects(u.boxes(CardScale).1).track.physical(scale);
            u.drag(id, track.left as i32, scale);
            assert_eq!(u.draft.card_scale, MIN_CARD_SCALE);
            u.drag(id, track.right as i32, scale);
            assert_eq!(u.draft.card_scale, MAX_CARD_SCALE);
        }
    }
}
