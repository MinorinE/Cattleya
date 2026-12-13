use super::card::CONTROL_ORDER;
use super::layout::{lerp, smooth, ControlButton};
use crate::config::{CardStyle, Config, DockMode};
use crate::smtc::{MediaSnapshot, Order};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ActiveModule {
    #[default]
    Music,
    Todo,
    Clipboard,
    Quota,
    Notifications,
}

impl ActiveModule {
    pub(crate) const ORDER: [Self; 5] = [
        Self::Music, Self::Todo, Self::Clipboard, Self::Quota, Self::Notifications,
    ];

    pub(crate) fn enabled(self, c: &Config) -> bool {
        match self {
            Self::Music => true,
            Self::Todo => c.enable_todo,
            Self::Clipboard => c.enable_clipboard,
            Self::Quota => c.enable_quota,
            Self::Notifications => c.enable_notifications,
        }
    }

    pub(crate) fn resolve(self, c: &Config) -> Self {
        if self.enabled(c) { self } else { Self::Music }
    }
}

// L2 <-> L3 has its own clock. Reversing retraces the very same easing curve;
// the remaining time is proportional to the part of the curve left to travel.
pub(super) struct Depth {
    pub(super) deep_t: f32,
    phase: Duration,
    last: Instant,
    opening: bool,
}

impl Depth {
    const DURATION: Duration = Duration::from_millis(260);

    pub(super) fn new(now: Instant) -> Self {
        Self { deep_t: 0.0, phase: Duration::ZERO, last: now, opening: false }
    }

    pub(super) fn update(&mut self, target: bool, now: Instant) -> bool {
        let elapsed = now.duration_since(self.last);
        self.last = now;
        self.phase = if self.opening {
            (self.phase + elapsed).min(Self::DURATION)
        } else {
            self.phase.saturating_sub(elapsed)
        };
        self.deep_t = super::layout::smooth(self.phase.as_secs_f32() / Self::DURATION.as_secs_f32());
        self.opening = target;
        self.phase != if target { Self::DURATION } else { Duration::ZERO }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Spring {
    from: f32,
    to: f32,
    pub(crate) value: f32,
    omega: f32,
    start: Instant,
}

impl Spring {
    pub(crate) fn fixed(value: f32, now: Instant) -> Self {
        Self {
            from: value,
            to: value,
            value,
            omega: 1.0,
            start: now,
        }
    }

    pub(crate) fn update(&mut self, target: f32, omega: f32, now: Instant) -> bool {
        let phase = self.omega * now.duration_since(self.start).as_secs_f32();
        self.value = if phase >= 8.0 {
            self.to
        } else {
            self.to + (self.from - self.to) * (-phase).exp() * (1.0 + phase)
        };
        if target != self.to {
            self.from = self.value;
            self.to = target;
            self.start = now;
            self.omega = omega;
        }
        self.from != self.to && now.duration_since(self.start).as_secs_f32() * self.omega < 8.0
    }
}

// A local click impulse, never a favorite or playback-mode state. A quick
// mouse-up still reaches full compression; a missed mouse-up cannot keep
// the frame clock running (the favorite button does not capture the mouse).
#[derive(Default)]
pub(super) struct IconTap {
    start: Option<Instant>,
    hold: Duration,
    from: f32,
    value: f32,
}

impl IconTap {
    const DOWN: Duration = Duration::from_millis(52);

    pub(super) fn press(&mut self, now: Instant) {
        self.update(now);
        self.from = self.value;
        self.start = Some(now);
        self.hold = Duration::from_millis(140);
    }

    pub(super) fn release(&mut self, now: Instant) {
        if let Some(start) = self.start {
            self.hold = self.hold.min(now.duration_since(start).max(Self::DOWN));
        }
    }

    pub(super) fn scale(&self, enabled: bool) -> f32 {
        1.0 - self.value * if enabled { 0.18 } else { 0.10 }
    }

    pub(super) fn pressure(&self) -> f32 { self.value.max(0.0) }

    fn update(&mut self, now: Instant) -> bool {
        let Some(start) = self.start else { return false; };
        let elapsed = now.duration_since(start);
        let rebound = elapsed.saturating_sub(self.hold);
        if rebound >= Duration::from_millis(168) {
            *self = Self::default();
            return false;
        }
        let ms = rebound.as_secs_f32() * 1000.0;
        self.value = if elapsed < Self::DOWN {
            lerp(self.from, 1.0, smooth(elapsed.as_secs_f32() / Self::DOWN.as_secs_f32()))
        } else if ms < 72.0 {
            lerp(1.0, -0.36, smooth(ms / 72.0))
        } else {
            -0.36 * (1.0 - smooth((ms - 72.0) / 96.0))
        };
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pace {
    Idle,
    Steady,
    High,
    Mini,
    Progress,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Layers {
    pub shape: f32,
    pub info: f32,
    pub controls: f32,
    pub mini: f32,
}

impl Layers {
    fn fixed(open: bool) -> Self {
        let v = if open { 1.0 } else { 0.0 };
        Self { shape: v, info: v, controls: v, mini: 1.0 - v }
    }
}

fn cubic(t: f32, a: f32, b: f32) -> f32 {
    let s = 1.0 - t;
    3.0 * s * t * (s * a + t * b) + t * t * t
}

fn parameter(x: f32, a: f32, b: f32) -> f32 {
    if x <= 0.0 || x >= 1.0 { return x.clamp(0.0, 1.0); }
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..20 {
        let t = (lo + hi) * 0.5;
        if cubic(t, a, b) < x { lo = t; } else { hi = t; }
    }
    (lo + hi) * 0.5
}

pub(crate) fn shape_ease(x: f32) -> f32 { cubic(parameter(x, 0.3, 0.4), 1.0, 1.0) }
fn ease_in(x: f32) -> f32 { cubic(parameter(x, 0.0, 0.58), 0.0, 1.0) }

pub(super) struct Handoff {
    from: Layers,
    open: bool,
    start: Instant,
    duration: f32,
    shape_delay: f32,
    info_delay: f32,
    end: f32,
}

impl Handoff {
    pub fn fixed(open: bool, now: Instant) -> Self {
        Self { from: Layers::fixed(open), open, start: now, duration: 0.0, shape_delay: 0.0, info_delay: 0.0, end: 0.0 }
    }

    pub fn finish(&self) -> Instant { self.start + std::time::Duration::from_secs_f32(self.end / 1000.0) }

    fn sample(&self, ms: f32) -> Layers {
        if ms >= self.end { return Layers::fixed(self.open); }
        let stage = |delay: f32, duration: f32| ((ms - delay) / duration).clamp(0.0, 1.0);
        let f = self.from;
        let to = Layers::fixed(self.open);
        let mix = super::layout::lerp;
        let shape = mix(f.shape, to.shape, shape_ease(stage(self.shape_delay, self.duration)));
        let (info, controls, mini) = if self.open {
            (mix(f.info, 1.0, ease_in(stage(self.info_delay, 120.0))),
             mix(f.controls, 1.0, ease_in(stage(self.info_delay + 50.0, 140.0))),
             f.mini * (1.0 - stage(0.0, 120.0)))
        } else {
            let fade = 1.0 - stage(0.0, 90.0);
            (f.info * fade, f.controls * fade, mix(f.mini, 1.0, ease_in(stage(self.end - 120.0, 120.0))))
        };
        Layers { shape, info, controls, mini }
    }

    pub fn update(&mut self, open: bool, now: Instant) -> (Layers, bool) {
        let ms = now.duration_since(self.start).as_secs_f64() * 1000.0;
        let ms = ms as f32;
        let frame = self.sample(ms);
        if open == self.open { return (frame, ms < self.end); }
        let reversed = ms < self.end;
        self.from = frame;
        self.start = now;
        self.open = open;
        let distance = (Layers::fixed(open).shape - frame.shape).abs();
        self.duration = (280.0 * distance).max(120.0);
        self.shape_delay = if !open && (frame.info > 0.0 || frame.controls > 0.0) { 90.0 } else { 0.0 };
        self.info_delay = if open && reversed {
            // Invert E_shape at the fraction still needed to reach 68% geometry.
            let needed = ((0.68 - frame.shape) / distance.max(f32::EPSILON)).clamp(0.0, 1.0);
            self.duration * cubic(parameter(needed, 1.0, 1.0), 0.3, 0.4)
        } else { 190.0 };
        self.end = self.shape_delay + self.duration;
        if open { self.end = self.end.max(self.info_delay + 190.0); }
        if frame == Layers::fixed(open) { self.end = 0.0; }
        (frame, self.end > 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_tap_compresses_and_rebounds_even_for_fast_clicks() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut tap = IconTap::default();
        assert!(!tap.update(start));
        tap.press(start);
        assert_eq!(tap.scale(true), 1.0);
        tap.release(at(5));
        assert!(tap.update(at(52)));
        assert_eq!(tap.pressure(), 1.0);
        assert!(tap.scale(true) < tap.scale(false) && tap.scale(false) < 1.0);
        assert!(tap.update(at(124)));
        assert!(tap.scale(true) > tap.scale(false) && tap.scale(false) > 1.0);
        assert_eq!(tap.pressure(), 0.0);
        assert!(!tap.update(at(220)));
        assert_eq!(tap.scale(true), 1.0);
        assert_eq!(tap.scale(false), 1.0);
        assert!(!tap.update(at(1000)));
    }

    #[test]
    fn repeated_icon_taps_are_continuous_and_missing_mouse_up_expires() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut tap = IconTap::default();
        tap.press(start);
        tap.release(at(86));
        for ms in [120, 140, 308] {
            assert!(tap.update(at(ms)));
            let before = tap.scale(true);
            tap.press(at(ms));
            assert!(tap.update(at(ms)));
            assert_eq!(tap.scale(true), before);
        }
        assert!(tap.update(at(448)));
        assert_eq!(tap.pressure(), 1.0);
        assert!(tap.update(at(615)));
        assert!(!tap.update(at(616)));
        assert_eq!(tap.scale(true), 1.0);
    }

    #[test]
    fn depth_has_exact_deadlines_and_no_idle_wakeups() {
        let start = Instant::now();
        let mut d = Depth::new(start);
        assert!(!d.update(false, start));
        for target in [true, false] {
            let now = start + Duration::from_secs(if target { 10 } else { 20 });
            assert!(d.update(target, now));
            for ms in 1..=260 {
                let before = d.deep_t;
                assert_eq!(d.update(target, now + Duration::from_millis(ms)), ms < 260);
                assert!((0.0..=1.0).contains(&d.deep_t));
                assert!(if target { d.deep_t > before } else { d.deep_t < before });
            }
            assert_eq!(d.deep_t, if target { 1.0 } else { 0.0 });
            assert!(!d.update(target, now + Duration::from_secs(1)));
        }
    }

    #[test]
    fn depth_retraces_the_current_frame_on_repeated_interrupts() {
        let start = Instant::now();
        let mut d = Depth::new(start);
        let at = |ms| start + Duration::from_millis(ms);
        assert!(d.update(true, start));
        assert!(d.update(true, at(74)));
        let earlier = d.deep_t;
        assert!(d.update(true, at(130)));
        let middle = d.deep_t;
        assert!(d.update(false, at(130)));
        assert_eq!(d.deep_t, middle);
        assert!(d.update(true, at(186)));
        assert_eq!(d.deep_t, earlier);
        assert!(d.update(false, at(242)));
        assert_eq!(d.deep_t, middle);
        assert!(!d.update(false, at(372)));
        assert_eq!(d.deep_t, 0.0);
    }

    #[test]
    fn opening_layers_use_independent_deadlines() {
        let now = Instant::now();
        let mut h = Handoff::fixed(false, now);
        h.update(true, now);
        assert_eq!(h.sample(60.0).mini, 0.5);
        assert_eq!(h.sample(120.0).mini, 0.0);
        assert_eq!(h.sample(190.0).info, 0.0);
        assert!(h.sample(240.0).info > 0.5);
        assert_eq!(h.sample(240.0).controls, 0.0);
        assert_eq!(h.sample(280.0).shape, 1.0);
        assert_eq!(h.sample(310.0).info, 1.0);
        assert!(h.sample(379.0).controls < 1.0);
        assert_eq!(h.update(true, now + Duration::from_millis(380)), (Layers::fixed(true), false));
    }

    #[test]
    fn closing_waits_for_content_and_finishes_at_370() {
        let now = Instant::now();
        let mut h = Handoff::fixed(true, now);
        h.update(false, now);
        assert_eq!(h.sample(45.0), Layers { shape: 1.0, info: 0.5, controls: 0.5, mini: 0.0 });
        assert_eq!(h.sample(90.0).shape, 1.0);
        assert_eq!(h.sample(90.0).controls, 0.0);
        assert_eq!(h.sample(250.0).mini, 0.0);
        assert!(h.sample(310.0).mini > 0.5);
        assert_eq!(h.update(false, now + Duration::from_millis(370)), (Layers::fixed(false), false));
    }

    #[test]
    fn interrupted_opening_only_waits_for_visible_content() {
        let now = Instant::now();
        for ms in [12, 180, 210, 260, 340] {
            let mut h = Handoff::fixed(false, now);
            h.update(true, now);
            let frame = h.sample(ms as f32);
            assert_eq!(h.update(false, now + Duration::from_millis(ms)).0, frame);
            if ms < 190 { assert!(h.sample(1.0).shape < frame.shape); }
            else {
                assert_eq!(h.sample(45.0).info, frame.info * 0.5);
                assert_eq!(h.sample(90.0).shape, frame.shape);
            }
            assert_eq!(h.duration, (280.0 * frame.shape).max(120.0));
        }
    }

    #[test]
    fn rapid_reversals_preserve_all_layers_and_restart_at_threshold() {
        let now = Instant::now();
        let mut h = Handoff::fixed(true, now);
        h.update(false, now);
        for (ms, open) in [(220, true), (240, false), (253, true), (289, false), (311, true)] {
            let t = now + Duration::from_millis(ms);
            let previous = h.update(!open, t).0;
            assert_eq!(h.update(open, t).0, previous);
            assert_eq!(h.sample(0.0), previous);
            if open && previous.shape < 0.68 {
                assert!((h.sample(h.info_delay).shape - 0.68).abs() < 0.0001);
            }
        }
        assert_eq!(h.update(true, now + Duration::from_secs(1)), (Layers::fixed(true), false));
    }
}

pub(super) struct Animation {
    pub(super) layers: Option<Layers>,
    pub(super) deep_t: f32,
    pub(super) module: ActiveModule,
    last_sample: Instant,
    text: Option<(String, String)>,
    text_start: Option<Instant>,
    pub(super) text_alpha: f32,
    pub(super) playing: bool,
    pub(super) mini: Option<super::mini::Frame>,
    pub(super) dot: Spring,
    pub(super) glyph: Spring,
    pub(super) bar: Spring,
    pub(super) cover_shade: Spring,
    pub(super) progress: f32,
    pub(super) order: Option<Order>,
    pub(super) previous_order: Option<Order>,
    pub(super) order_mix: Spring,
    pub(super) favorite_tap: IconTap,
    pub(super) order_tap: IconTap,
    pub(super) hover: [Spring; 4],
    pub(super) press: [Spring; 4],
    pub(super) bands: [Spring; 12],
}

impl Animation {
    pub(super) fn advance_taps(&mut self, now: Instant) -> bool {
        // Sample both, even when a second icon is clicked during the rebound.
        self.favorite_tap.update(now) | self.order_tap.update(now)
    }

    pub(super) fn reset_text(&mut self) {
        self.text = None;
        self.text_start = None;
        self.text_alpha = 1.0;
    }

    pub(super) fn new() -> Self {
        let now = Instant::now();
        let fixed = |v| Spring::fixed(v, now);
        Self {
            layers: None,
            deep_t: 0.0,
            module: ActiveModule::Music,
            last_sample: now,
            text: None,
            text_start: None,
            text_alpha: 1.0,
            playing: false,
            mini: None,
            dot: fixed(0.0),
            glyph: fixed(1.0),
            bar: fixed(0.0),
            cover_shade: fixed(0.0),
            progress: 0.0,
            order: None,
            previous_order: None,
            order_mix: fixed(1.0),
            favorite_tap: IconTap::default(),
            order_tap: IconTap::default(),
            hover: [fixed(0.0); 4],
            press: [fixed(0.0); 4],
            bands: [fixed(2.0); 12],
        }
    }

    pub(super) fn update(
        &mut self,
        c: &Config,
        media: Option<&MediaSnapshot>,
        morph: f32,
        hover: Option<ControlButton>,
        press: Option<ControlButton>,
    ) -> (bool, bool) {
        let now = Instant::now();
        let playing = media.is_some_and(|m| m.status == "Playing");
        let progress = media.and_then(|m| m.timeline?.progress_at(now, playing));
        if let Some(value) = progress {
            self.progress = value;
        }
        let island = matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop);
        let visible = super::layout::smooth((morph - 0.60) / 0.40) > 0.001
            || (island && 1.0 - super::layout::smooth(morph / 0.30) > 0.001);
        let visible = self.layers.map_or(visible, |layers| layers.info > 0.0);
        if let Some(m) = media {
            if !self.text.as_ref().is_some_and(|(title, artist)| title == &m.title && artist == &m.artist) {
                self.text_start = (visible && self.text.is_some()).then_some(now);
                self.text = Some((m.title.clone(), m.artist.clone()));
            }
        } else {
            self.text = None;
        }
        if !visible || self.text.is_none() {
            self.text_start = None;
        }
        let t = self.text_start.map_or(1.0, |start| (now.duration_since(start).as_secs_f32() / 0.160).min(1.0));
        self.text_alpha = 1.0 - (1.0 - t).powi(3);
        if t >= 1.0 {
            self.text_start = None;
        }
        if playing != self.playing && media.is_some() {
            self.glyph = Spring::fixed(0.0, now);
        }
        self.playing = playing;
        let flag = |v: bool| if v { 1.0 } else { 0.0 };
        let steady = playing && c.spectrum_enabled && crate::audio::has_signal();
        let mut tween = self.text_start.is_some();
        tween |= self.dot.update(flag(playing), 22.0, now);
        tween |= self.glyph.update(1.0, 36.0, now);
        tween |= self.bar.update(flag(progress.is_some() && c.progress_enabled), 30.0, now);
        if c.card_style == CardStyle::Portrait {
            tween |= self.cover_shade.update(flag(c.spectrum_enabled), 30.0, now);
        }
        let order = media.and_then(|m| m.order.mode);
        if order != self.order {
            self.previous_order = self.order;
            self.order = order;
            let animate = self.previous_order.is_some() && order.is_some();
            self.order_mix = Spring::fixed(if animate { 0.0 } else { 1.0 }, now);
        }
        tween |= self.order_mix.update(1.0, 36.0, now);
        tween |= self.advance_taps(now);
        for (i, button) in CONTROL_ORDER.into_iter().enumerate() {
            let enabled = media.is_some_and(|m| button != ControlButton::Order || m.order.next().is_some());
            let hot = enabled && hover == Some(button);
            let down = hot && press == Some(button);
            tween |= self.hover[i].update(flag(hot), if hot { 50.0 } else { 40.0 }, now);
            tween |= self.press[i].update(flag(down), if down { 70.0 } else { 40.0 }, now);
        }
        let dt = now.duration_since(self.last_sample).as_secs_f32();
        let sample = dt >= 0.002;
        let frames = (dt * 30.0).clamp(0.05, 3.0);
        if sample {
            self.last_sample = now;
        }
        if steady {
            if sample {
                let rise = 1.0 - (1.0_f32 - 0.30).powf(frames);
                let fall = 1.0 - (1.0_f32 - 0.10).powf(frames);
                for (band, level) in self.bands.iter_mut().zip(crate::audio::levels()) {
                    let delta = 2.0 + 20.0 * level.clamp(0.0, 1.0) - band.value;
                    let rate = if delta > 0.0 { rise } else { fall };
                    *band = Spring::fixed(band.value + delta * rate, now);
                }
            }
        } else if c.spectrum_enabled {
            for band in &mut self.bands {
                tween |= band.update(2.0, 26.0, now);
            }
        } else {
            for band in &mut self.bands {
                *band = Spring::fixed(2.0, now);
            }
        }
        (tween, steady)
    }
}
