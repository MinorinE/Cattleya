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

// Unit travel settles at ~278 ms / ~260 ms respectively. The two clocks
// overlap at the visual handoff, not at an exact floating-point endpoint.
pub(super) const OPEN_OMEGA: f32 = 36.0;
pub(super) const DEPTH_OMEGA: f32 = 38.5;
pub(crate) const FOLD_DEPTH: f32 = 0.35;

#[derive(Clone, Copy)]
pub(crate) struct Spring {
    pub(crate) value: f32,
    velocity: f32,
    target: f32,
    omega: f32,
    last: Instant,
}

impl Spring {
    pub(crate) fn fixed(value: f32, now: Instant) -> Self {
        Self { value, velocity: 0.0, target: value, omega: 1.0, last: now }
    }

    pub(super) fn settled(&self) -> bool {
        self.value == self.target && self.velocity == 0.0
    }

    pub(super) fn sample(&mut self, now: Instant) {
        let dt = now.saturating_duration_since(self.last).as_secs_f32();
        if dt == 0.0 { return; }
        self.last = now;
        if self.settled() { return; }

        // Critical damping: x(t) - target = (d + (v + w*d)t) exp(-w*t).
        // Integrate the OLD target up to the input event, including velocity.
        let d = self.value - self.target;
        let slope = self.velocity + self.omega * d;
        let decay = (-self.omega * dt).exp();
        self.value = self.target + (d + slope * dt) * decay;
        self.velocity = (self.velocity - self.omega * slope * dt) * decay;

        // Scroll positions are in pixels, not normalized. Allow for float
        // precision there, but never stop on a fast pass through the target.
        let tolerance = 0.0005_f32.max(4.0 * f32::EPSILON * self.target.abs());
        if (self.value - self.target).abs() <= tolerance && self.velocity.abs() <= self.omega * tolerance {
            self.value = self.target;
            self.velocity = 0.0;
        }
    }

    pub(super) fn aim(&mut self, target: f32, omega: f32) -> bool {
        self.target = target;
        self.omega = omega;
        !self.settled()
    }

    pub(crate) fn update(&mut self, target: f32, omega: f32, now: Instant) -> bool {
        self.sample(now);
        self.aim(target, omega)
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
pub(super) struct Handoff {
    pub info: f32,
    pub controls: f32,
    pub mini: f32,
}

impl Handoff {
    // No second timeline: the same physical shape always paints the same
    // layers, even on a reversal. Controls recede before the title on close.
    pub(super) fn at(shape: f32) -> Self {
        Self {
            info: smooth((shape - 0.64) / 0.32),
            controls: smooth((shape - 0.72) / 0.25),
            mini: 1.0 - smooth((shape - 0.15) / 0.58),
        }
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
        let mut d = Spring::fixed(0.0, start);
        assert!(!d.update(0.0, DEPTH_OMEGA, start));
        for target in [1.0, 0.0] {
            let now = start + Duration::from_secs(if target == 1.0 { 10 } else { 20 });
            assert!(d.update(target, DEPTH_OMEGA, now));
            for ms in 1..=260 {
                let before = d.value;
                assert_eq!(d.update(target, DEPTH_OMEGA, now + Duration::from_millis(ms)), ms < 260);
                assert!((0.0..=1.0).contains(&d.value));
                assert!(if target == 1.0 { d.value > before } else { d.value < before });
            }
            assert_eq!((d.value, d.velocity), (target, 0.0));
            assert!(!d.update(target, DEPTH_OMEGA, now + Duration::from_secs(1)));
        }
    }

    #[test]
    fn depth_preserves_velocity_on_repeated_interrupts() {
        let start = Instant::now();
        let mut d = Spring::fixed(0.0, start);
        let at = |ms| start + Duration::from_millis(ms);
        assert!(d.update(1.0, DEPTH_OMEGA, start));
        for (ms, next) in [(43, 0.0), (61, 1.0), (72, 0.0), (101, 1.0), (109, 0.0)] {
            let mut incoming = d;
            incoming.sample(at(ms));
            assert!(incoming.velocity.abs() > 0.1);
            assert!(d.update(next, DEPTH_OMEGA, at(ms)));
            assert_eq!((d.value, d.velocity), (incoming.value, incoming.velocity));
            d.sample(at(ms + 1));
            assert!((d.value - incoming.value) * incoming.velocity > 0.0);
        }
        assert!(!d.update(0.0, DEPTH_OMEGA, at(600)));
        assert_eq!((d.value, d.velocity), (0.0, 0.0));
    }

    #[test]
    fn opening_layers_follow_the_geometry() {
        let mut previous = Handoff::at(0.0);
        for step in 1..=100 {
            let frame = Handoff::at(step as f32 / 100.0);
            assert!(frame.info >= previous.info && frame.controls >= previous.controls);
            assert!(frame.mini <= previous.mini && frame.controls <= frame.info);
            previous = frame;
        }
        assert_eq!(Handoff::at(0.60).info, 0.0);
        assert!(Handoff::at(0.68).info > 0.0 && Handoff::at(0.68).mini > 0.0);
        assert_eq!(Handoff::at(0.70).controls, 0.0);
        assert!(Handoff::at(0.90).controls > 0.5);
        assert_eq!(previous, Handoff { info: 1.0, controls: 1.0, mini: 0.0 });
    }

    #[test]
    fn closing_moves_on_the_first_frame_and_sheds_controls_early() {
        let start = Instant::now();
        let mut m = Spring::fixed(1.0, start);
        assert!(m.update(0.0, OPEN_OMEGA, start));
        m.sample(start + Duration::from_millis(6));
        assert!(m.value < 1.0);
        m.sample(start + Duration::from_millis(30));
        let frame = Handoff::at(m.value);
        assert!(frame.info > 0.0 && frame.controls == 0.0);
        m.sample(start + Duration::from_millis(45));
        assert_eq!(Handoff::at(m.value).info, 0.0);
        assert!(!m.update(0.0, OPEN_OMEGA, start + Duration::from_millis(278)));
        assert_eq!(Handoff::at(m.value), Handoff { info: 0.0, controls: 0.0, mini: 1.0 });
    }

    #[test]
    fn interrupted_opening_preserves_visible_content() {
        let now = Instant::now();
        for ms in [12, 66, 90, 120, 210, 340] {
            let mut m = Spring::fixed(0.0, now);
            m.update(1.0, OPEN_OMEGA, now);
            let time = now + Duration::from_millis(ms);
            m.sample(time);
            let frame = Handoff::at(m.value);
            assert!(m.update(0.0, OPEN_OMEGA, time));
            assert_eq!(Handoff::at(m.value), frame);
            m.sample(time + Duration::from_millis(30));
            assert!(m.velocity < 0.0);
            assert!(!m.update(0.0, OPEN_OMEGA, time + Duration::from_millis(370)));
        }
    }

    #[test]
    fn rapid_reversals_preserve_all_layers_and_stay_bounded() {
        let now = Instant::now();
        let mut m = Spring::fixed(1.0, now);
        for i in 0..150 {
            let t = now + Duration::from_millis(i * 7);
            m.sample(t);
            let previous = (Handoff::at(m.value), m.velocity);
            assert!(m.update((i % 2) as f32, OPEN_OMEGA, t));
            assert_eq!((Handoff::at(m.value), m.velocity), previous);
            assert!((0.0..=1.0).contains(&m.value));
        }
        assert!(!m.update(1.0, OPEN_OMEGA, now + Duration::from_secs(2)));
        assert_eq!((m.value, m.velocity), (1.0, 0.0));
    }

    #[test]
    fn sparse_and_dense_frames_agree_and_sleep_finishes_the_old_leg() {
        let start = Instant::now();
        let mut dense = Spring::fixed(0.0, start);
        dense.update(1.0, OPEN_OMEGA, start);
        let mut sparse = dense;
        for ms in 1..=110 { dense.sample(start + Duration::from_millis(ms)); }
        sparse.sample(start + Duration::from_millis(110));
        assert!((dense.value - sparse.value).abs() < 0.00001);
        assert!((dense.velocity - sparse.velocity).abs() < 0.0001);
        let wake = start + Duration::from_secs(86_400);
        assert!(sparse.update(0.0, OPEN_OMEGA, wake));
        assert_eq!((sparse.value, sparse.velocity), (1.0, 0.0));
        assert!(!sparse.update(0.0, OPEN_OMEGA, wake + Duration::from_secs(1)));
        assert_eq!((sparse.value, sparse.velocity), (0.0, 0.0));
    }

    #[test]
    fn a_fast_crossing_cannot_be_mistaken_for_rest() {
        let start = Instant::now();
        let mut s = Spring::fixed(0.0, start);
        s.update(1.0, 40.0, start);
        s.sample(start + Duration::from_millis(30));
        let crossing = s.value;
        assert!(s.update(crossing, 40.0, start + Duration::from_millis(30)));
        assert!(s.update(crossing, 40.0, start + Duration::from_millis(31)));
        assert!(s.value > crossing);
        assert!(!s.update(crossing, 40.0, start + Duration::from_millis(400)));
        assert_eq!(s.value, crossing);
    }

    #[test]
    fn unit_motion_reaches_95_percent_and_stops_in_both_directions() {
        let start = Instant::now();
        for (omega, first_95, settled) in [(OPEN_OMEGA, 132, 278), (DEPTH_OMEGA, 124, 260)] {
            for from in [1.0, 0.0] {
                let mut sp = Spring::fixed(from, start);
                let target = 1.0 - from;
                for ms in 0..=settled {
                    let more = sp.update(target, omega, start + Duration::from_millis(ms));
                    assert_eq!((target - sp.value).abs() <= 0.05, ms >= first_95);
                    assert_eq!(more, ms < settled);
                }
                assert_eq!((sp.value, sp.velocity), (target, 0.0));
            }
        }
    }
}

pub(super) struct Animation {
    pub(super) layers: Option<Handoff>,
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
        now: Instant,
    ) -> (bool, bool) {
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
