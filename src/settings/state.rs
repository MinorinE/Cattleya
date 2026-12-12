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
        track_id: 0, liked: None, order: Default::default(), timeline: None, app: String::new(), status: "Paused",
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
            if let Slider(lo, hi, _) = row.kind {
                if !value.parse::<f32>().is_ok_and(|n| (lo..=hi).contains(&n)) {
                    return Some((row.key, format!("{}必须在 {lo} 到 {hi} 之间。", row.label)));
                }
            }
        }
        if !Self::fits(&self.draft, main_dpi) {
            Some((Width, "窗口尺寸在当前显示器 DPI 下超出位图预算。".into()))
        } else {
            None
        }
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
        if self.page == QUOTA_PAGE || !self.page_visible(self.page) {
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
            || i == QUOTA_PAGE && self.base.enable_quota)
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
    fn fade_uses_fixed_deadlines_and_can_reverse_without_a_jump() {
        let start = Instant::now();
        let open = Fade { start, from: 0, to: 255 };
        let mid = start + Duration::from_millis(70);
        assert_eq!(open.alpha(start), 0);
        assert_eq!(open.alpha(mid), 191);
        assert_eq!(open.alpha(start + Duration::from_millis(140)), 255);
        let close = Fade { start: mid, from: open.alpha(mid), to: 0 };
        assert_eq!(close.alpha(mid), open.alpha(mid));
        assert!(close.alpha(mid + Duration::from_millis(109)) > 0);
        assert_eq!(close.alpha(mid + Duration::from_millis(110)), 0);
    }

    #[test]
    fn changed_typed_draft_previews_without_changing_saved_and_cancel_restores_it() {
        let saved = Config::default();
        let mut u = Ui::new(saved.clone());
        assert!(u.preview_candidate(&saved, 96).is_none());

        u.set(Alpha, "256".into());
        assert!(u.preview_candidate(&saved, 96).is_none());
        u.set(Dock, "3".into());
        u.set(MiniScale, "1.10".into());
        let live = u.preview_candidate(&saved, 96);
        assert!(live.as_ref().is_some_and(|c| {
            c.dock_mode == DockMode::MiniRight && c.mini_scale == 1.10 && c.bg_alpha == saved.bg_alpha
        }));
        assert!(live.as_ref().is_some_and(|c| u.preview_candidate(c, 96).is_none()));
        assert!(u.base == saved);
        assert!(u.reset_to_saved() == saved);
        assert!(u.draft == saved && u.raw.is_empty());
    }

    #[test]
    fn preview_uses_the_live_snapshot_even_when_paused_or_without_art() {
        let Some(sample) = media_for_card(None, true) else { panic!("missing sample") };
        assert!(media_for_card(None, false).is_none());
        let mut real = MediaSnapshot {
            track_id: 0, liked: None, order: Default::default(), timeline: None, app: "player".into(), status: "Playing",
            title: "Live title".into(), artist: "Live artist".into(), album: String::new(),
            cover_bytes: [1u8, 2, 3].as_slice().into(), cover_hash: 7,
        };
        for status in ["Playing", "Paused"] {
            real.status = status;
            assert!(media_for_card(Some(&real), true).is_some_and(|m| std::ptr::eq(m, &real)));
        }
        real.cover_bytes = [].as_slice().into();
        assert!(media_for_card(Some(&real), true).is_some_and(|m| std::ptr::eq(m, &real) && m.cover_bytes.is_empty()));
        real.title.clear();
        real.artist.clear();
        assert!(media_for_card(Some(&real), true).is_some_and(|m| std::ptr::eq(m, sample)));
    }

    #[test]
    fn netease_settings_preview_independently_and_restore_on_cancel() {
        let saved = Config::default();
        let mut ui = Ui::new(saved.clone());
        ui.set(NeteaseLogProgress, "false".into());
        ui.set(NeteaseCdpPort, "1023".into());
        assert_eq!(ui.invalid(96).map(|(key, _)| key), Some(NeteaseCdpPort));
        let Some(log_off) = ui.preview_candidate(&saved, 96) else { panic!("missing log preview") };
        assert!(!log_off.netease_log_progress && log_off.netease_cdp_port == 0);
        ui.set(NeteaseCdpPort, "9223".into());
        assert!(ui.preview_candidate(&log_off, 96).is_some_and(|c| c.netease_cdp_port == 9223));
        assert!(ui.reset_to_saved() == saved && ui.draft == saved);
    }

    #[test]
    fn cjk_and_hotkey_preview_validate_and_cancel_independently() {
        let saved = Config::default();
        let mut ui = Ui::new(saved.clone());
        ui.set(CjkFamily, "Yu Gothic UI".into());
        ui.set(FavoriteHotkey, "Ctrl+".into());
        assert_eq!(ui.invalid(96).map(|(k, _)| k), Some(FavoriteHotkey));
        let Some(preview) = ui.preview_candidate(&saved, 96) else { panic!("missing preview") };
        assert_eq!(preview.cjk_font_family, "Yu Gothic UI");
        assert_eq!(preview.favorite_hotkey, saved.favorite_hotkey);
        ui.set(FavoriteHotkey, "Alt+Shift+F11".into());
        assert!(ui.invalid(96).is_none());
        assert!(ui.preview_candidate(&preview, 96).is_some_and(|c| c.favorite_hotkey == "Alt+Shift+F11"));
        ui.set(FontKey, "1".into());
        assert_eq!(ui.draft.cjk_font_family, "Yu Gothic UI");
        ui.set(FavoriteHotkey, String::new());
        assert!(ui.preview_candidate(&saved, 96).is_some_and(|c| c.favorite_hotkey.is_empty()));
        assert!(ui.reset_to_saved() == saved && ui.draft == saved);
    }

    #[test]
    fn autostart_is_not_applied_by_live_preview() {
        let saved = Config::default();
        let mut u = Ui::new(saved.clone());
        u.set(Autostart, "true".into());
        assert!(u.preview_candidate(&saved, 96).is_none());
        assert!(u.draft.autostart && !u.base.autostart);
    }

    #[test]
    fn preview_cannot_start_or_stop_lyrics_even_with_other_visual_edits() {
        for enabled in [false, true] {
            let saved = Config { enable_lyrics: enabled, ..Default::default() };
            let mut ui = Ui::new(saved.clone());
            ui.set(EnableLyrics, (!enabled).to_string());
            assert!(ui.preview_candidate(&saved, 96).is_none());
            ui.set(Alpha, "0".into());
            let Some(preview) = ui.preview_candidate(&saved, 96) else { panic!("missing preview") };
            assert_eq!(preview.enable_lyrics, enabled);
            assert_eq!(preview.bg_alpha, 0);
        }
    }

    #[test]
    fn toolbox_drafts_neither_opt_in_nor_trim_the_live_history() {
        let saved = Config::default();
        let mut u = Ui::new(saved.clone());
        u.set(EnableTodo, "true".into());
        u.set(EnableClipboard, "true".into());
        u.set(ClipboardLimit, "63".into());
        u.set(EnableQuota, "true".into());
        assert_eq!(u.dirty(), 4);
        u.set(EnableNotifications, "true".into());
        u.set(NotificationsShowBody, "true".into());
        u.set(NotificationsDbFallback, "true".into());
        assert_eq!(u.dirty(), 7);
        assert!(u.preview_candidate(&saved, 96).is_none());
        u.set(Alpha, "0".into());
        let Some(shown) = u.preview_candidate(&saved, 96) else { panic!("missing visual preview") };
        assert_eq!(shown.bg_alpha, 0);
        assert!(!shown.toolbox_enabled());
        assert!(!shown.notifications_show_body && !shown.notifications_db_fallback);
        assert_eq!(shown.clipboard_limit, 30);

        let active = u.draft.clone();
        u.mark_saved(active.clone());
        u.set(ClipboardLimit, "10".into());
        assert!(u.preview_candidate(&active, 96).is_none());
        u.set(ClipboardLimit, "101".into());
        assert_eq!(u.invalid(96).map(|(k, _)| k), Some(ClipboardLimit));
        u.set(EnableClipboard, "false".into());
        assert!(u.invalid(96).is_none());
        assert!(u.preview_candidate(&active, 96).is_none());
        assert!(u.reset_to_saved() == active);
    }

    #[test]
    fn successful_apply_becomes_the_next_cancel_baseline() {
        let mut u = Ui::new(Config::default());
        u.set(Alpha, "0".into());
        u.mark_saved(u.draft.clone());
        u.set(Alpha, "123".into());
        u.set(Dock, "4".into());
        let saved = u.reset_to_saved();
        assert_eq!(saved.bg_alpha, 0);
        assert_eq!(saved.dock_mode, Config::default().dock_mode);
        assert!(u.draft == saved);
        assert_eq!(u.dirty(), 0);
    }

    #[test]
    fn actual_drag_uses_the_painted_track_at_each_dpi() {
        let mut u = Ui::new(Config::default());
        let id = Hit::Field(CardScale);
        u.scroll = 7.25;
        for scale in [1., 1.25, 1.5] {
            let track = layout::slider_rects(u.boxes(CardScale).1).track.physical(scale);
            for (x, expected) in [(track.left, MIN_CARD_SCALE), (track.right, MAX_CARD_SCALE)] {
                assert_eq!(u.hit(x as i32, track.top as i32, scale), Some(id));
                u.drag(id, x as i32, scale);
                assert_eq!(u.draft.card_scale, expected);
            }
        }
    }

    #[test]
    fn invalid_edits_preserve_the_draft_and_follow_schema_order() {
        let mut u = Ui::new(Config::default());
        let radius = u.value(Radius);
        let alpha = u.value(Alpha);
        u.set(Alpha, "256".into());
        u.set(Radius, "-1".into());

        assert_eq!(u.value(Alpha), "256");
        assert_eq!(Alpha.value(&u.draft), alpha);
        assert_eq!(Radius.value(&u.draft), radius);
        assert_eq!(u.dirty(), 2);
        assert_eq!(u.invalid(96).map(|(k, _)| k), Some(Radius));

        u.set(Radius, radius);
        assert_eq!(u.invalid(96).map(|(k, _)| k), Some(Alpha));
        for value in ["0", "255"] {
            u.set(Alpha, value.into());
            assert_eq!(u.value(Alpha), value);
            assert!(u.invalid(96).is_none());
        }
        u.set(Alpha, alpha);
        assert_eq!(u.dirty(), 0);
    }

    #[test]
    fn glass_theme_previews_as_one_change_and_respects_manual_opacity() {
        let mut u = Ui::new(Config::default());
        u.set(Alpha, "256".into());
        u.set(ThemeKey, (Theme::Mist as usize).to_string());
        assert_eq!(u.value(Alpha), "210");
        assert_eq!(u.dirty(), 1);
        assert!(u.invalid(120).is_none());
        u.set(Alpha, "137".into());
        u.set(ThemeKey, (Theme::Frost as usize).to_string());
        assert_eq!(u.dirty(), 2);
        assert_eq!(u.value(Alpha), "137");
        u.reset_to_saved();
        assert_eq!(u.dirty(), 0);
        assert_eq!(u.value(Alpha), "240");
    }

    #[test]
    fn presets_clear_only_their_own_invalid_edits() {
        let mut u = Ui::new(Config::default());
        for color in [Bg, TitleColor, ArtistColor, Accent] {
            u.set(color, "#bad!".into());
        }
        u.set(Family, String::new());
        u.set(Width, "?".into());

        u.set(ThemeKey, "1".into());
        for color in [Bg, TitleColor, ArtistColor, Accent] {
            assert!(!u.raw.contains_key(&color));
        }
        assert!(u.raw.contains_key(&Family));
        u.set(FontKey, "1".into());
        assert!(!u.raw.contains_key(&Family));
        assert_eq!(u.raw.len(), 1);
        assert_eq!(u.value(Width), "?");
    }
}
