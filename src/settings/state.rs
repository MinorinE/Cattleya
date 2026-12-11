//! Draft values, interaction state, and the animations that change them.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Hit {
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
pub(super) enum Motion {
    Hover(Hit),
    Press(Hit),
    Focus(Hit),
    Value(Key),
    Dim(Key),
    Pulse(Key),
    Stage,
    Collapse,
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
    pub(super) stage_h: f32,
    pub(super) scroll: f32,
    pub(super) scroll_goal: f32,
    pub(super) scroll_until: Option<Instant>,
    pub(super) stage_mode: usize,
    pub(super) resize_preview: Option<Image>,
    pub(super) draft: Config,
    pub(super) base: Config,
    pub(super) alternate_cover: bool,
    pub(super) raw: HashMap<Key, String>,
    pub(super) error: Option<(Key, String)>,
    pub(super) notice: String,
    pub(super) page: usize,
    pub(super) advanced: bool,
    pub(super) preview_collapsed: bool,
    pub(super) cancel_armed: Option<Instant>,
    pub(super) reset_armed: Option<Instant>,
    pub(super) saved_until: Option<Instant>,
    pub(super) saved_to_disk: bool,
    pub(super) focus: Option<Hit>,
    pub(super) hover: Option<Hit>,
    pub(super) pressed: Option<Hit>,
    pub(super) popup: Option<Key>,
    pub(super) popup_open: bool,
    pub(super) editing: Option<Key>,
    pub(super) springs: HashMap<Motion, Spring>,
    pub(super) fade: Option<Fade>,
    pub(super) pulses: HashMap<Key, Instant>,
    pub(super) moving: bool,
    pub(super) now: Instant,
}
impl Ui {
    pub(super) fn new(c: Config) -> Self {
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
            stage_mode: preview::stage_for(c.dock_mode),
            resize_preview: None,
            base: c.clone(),
            alternate_cover: false,
            draft: c,
            raw: HashMap::new(),
            error: None,
            notice: String::new(),
            page: 0,
            advanced,
            preview_collapsed,
            cancel_armed: None,
            reset_armed: None,
            saved_until: None,
            saved_to_disk: false,
            focus: None,
            hover: None,
            pressed: None,
            popup: None,
            popup_open: false,
            editing: None,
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
        if page >= self.page_count() {
            return;
        }
        if self.page != page {
            self.reset_armed = None;
            self.springs.remove(&Motion::Scroll);
            self.scroll = 0.;
            self.scroll_goal = 0.;
            self.page = page;
            if page == Dock.row().page {
                self.stage_mode = preview::stage_for(self.draft.dock_mode);
            }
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
            self.stage_mode = match k {
                Style => 0,
                Mini | MiniScale => 1,
                IslandWidth => 2,
                _ => preview::stage_for(self.draft.dock_mode),
            };
            if k == ThemeKey {
                for ck in [Bg, TitleColor, ArtistColor, Accent] {
                    self.raw.remove(&ck);
                }
            } else if k == FontKey {
                self.raw.remove(&Family);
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
    pub(super) fn dirty(&self) -> usize {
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
    pub(super) fn open_color(&mut self, key: Key) {
        self.popup = Some(key);
        self.popup_open = true;
    }
    pub(super) fn tokens(&self) -> [u32; 6] {
        let (bg, title, artist, accent) = self.draft.theme.preset_colors();
        [bg, title, artist, accent, WIN, WHITE]
    }
    pub(super) fn token_rect(&self, i: usize) -> Box2 {
        self.popup
            .map(|k| {
                let (_, r) = self.boxes(k);
                area(r.x + 22. * i as f32, r.y + r.h + 5., 14., 14.)
            })
            .unwrap_or_default()
    }
    pub(super) fn scroll_by(&mut self, delta: f32) {
        self.scroll_goal = (self.scroll_goal + delta).clamp(0., self.scroll_limit());
        self.scroll_until = Some(Instant::now() + Duration::from_millis(800));
    }
    pub(super) fn page_count(&self) -> usize {
        if self.advanced {
            PAGES.len()
        } else {
            3
        }
    }
    pub(super) fn drag(&mut self, id: Hit, x: f32, _y: f32) {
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
    fn dock_edits_resync_the_stage_without_overwriting_the_selected_dock() {
        let mut u = Ui::new(Config::default());
        u.change_page(Dock.row().page);
        for (i, stage) in [0, 2, 1, 1, 2].into_iter().enumerate() {
            u.stage_mode = (stage + 1) % 3; // manual preview override
            u.set(Dock, i.to_string());
            assert_eq!(u.stage_mode, stage);
            assert_eq!(u.draft.dock_mode, MODES[i]);
            assert_eq!(Mini.dim(&u.draft), stage != 1);
            assert_eq!(MiniScale.dim(&u.draft), stage != 1);
            assert_eq!(IslandWidth.dim(&u.draft), stage != 2);
            assert_eq!(Snap.dim(&u.draft), stage == 2);
        }
        assert!(u.targets().iter().any(|(hit, _)| *hit == Hit::Field(MiniScale)));
        for (key, value, stage) in [(Mini, "1", 1), (Style, "1", 0),
            (MiniScale, "1.10", 1), (IslandWidth, "240", 2)] {
            u.set(key, value.to_owned());
            assert_eq!(u.stage_mode, stage);
            assert_eq!(u.draft.dock_mode, DockMode::IslandTop);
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
