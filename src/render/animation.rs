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
    Shelf,
}

impl ActiveModule {
    pub(crate) const ORDER: [Self; 6] = [
        Self::Music, Self::Todo, Self::Clipboard, Self::Quota, Self::Notifications, Self::Shelf,
    ];

    pub(crate) fn enabled(self, c: &Config) -> bool {
        match self {
            Self::Music => true,
            Self::Todo => c.enable_todo,
            Self::Clipboard => c.enable_clipboard,
            Self::Quota => c.enable_quota,
            Self::Notifications => c.enable_notifications,
            Self::Shelf => c.enable_shelf,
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
    fn icon_tap_compresses_rebounds_and_expires() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut tap = IconTap::default();
        tap.press(start);
        tap.release(at(5));
        assert!(tap.update(at(52)) && tap.scale(true) < 1.0);
        assert!(tap.update(at(124)) && tap.scale(true) > 1.0);
        assert!(!tap.update(at(220)) && tap.scale(true) == 1.0);
    }

    #[test]
    fn spring_preserves_velocity_is_frame_rate_invariant_and_settles() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut dense = Spring::fixed(0.0, start);
        dense.update(1.0, OPEN_OMEGA, start);
        let mut sparse = dense;
        for ms in 1..=110 { dense.sample(at(ms)); }
        sparse.sample(at(110));
        assert!((dense.value - sparse.value).abs() < 1e-5 && (dense.velocity - sparse.velocity).abs() < 1e-4);
        let mut d = Spring::fixed(0.0, start);
        assert!(d.update(1.0, DEPTH_OMEGA, start));
        let mut incoming = d;
        incoming.sample(at(43));
        assert!(d.update(0.0, DEPTH_OMEGA, at(43)) && (d.value, d.velocity) == (incoming.value, incoming.velocity));
        assert!(!d.update(0.0, DEPTH_OMEGA, at(600)) && (d.value, d.velocity) == (0.0, 0.0));
    }

    #[test]
    fn peak_falls_behind_a_receding_band_and_strip_silence_resets_both() {
        let mut a = Animation::new();
        let start = a.last_sample;
        let at = |ms| start + Duration::from_millis(ms);
        a.update_bands(Some([1.; 12]), false, at(100));
        let high = a.peaks[0];
        a.update_bands(Some([0.; 12]), false, at(133));
        assert!(a.bands[0].value < a.peaks[0] && a.peaks[0] < high);
        assert!(!a.update_bands(None, false, at(134)));
        assert!(a.bands.iter().all(|b| b.value == 2.) && a.peaks == [2.; 12]);
    }

    #[test]
    fn handoff_layers_are_monotonic_across_morph() {
        let mut prev = Handoff::at(0.0);
        for step in 1..=100 {
            let frame = Handoff::at(step as f32 / 100.0);
            assert!(frame.info >= prev.info && frame.controls >= prev.controls && frame.mini <= prev.mini);
            prev = frame;
        }
        assert_eq!(prev, Handoff { info: 1.0, controls: 1.0, mini: 0.0 });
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
    pub(super) peaks: [f32; 12],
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
            peaks: [2.0; 12],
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
        tween |= self.update_bands(steady.then(crate::audio::levels), c.spectrum_enabled, now);
        (tween, steady)
    }

    pub(super) fn update_bands(&mut self, levels: Option<[f32; 12]>, settle: bool, now: Instant) -> bool {
        let dt = now.duration_since(self.last_sample).as_secs_f32();
        let mut tween = false;
        let frames = (dt * 30.0).clamp(0.05, 3.0);
        if dt >= 0.002 { self.last_sample = now; }
        if let Some(levels) = levels {
            if dt >= 0.002 {
                let rise = 1.0 - (1.0_f32 - 0.30).powf(frames);
                let fall = 1.0 - (1.0_f32 - 0.10).powf(frames);
                for ((band, peak), level) in self.bands.iter_mut().zip(&mut self.peaks).zip(levels) {
                    let delta = 2.0 + 20.0 * level.clamp(0.0, 1.0) - band.value;
                    let rate = if delta > 0.0 { rise } else { fall };
                    *band = Spring::fixed(band.value + delta * rate, now);
                    // Dots fall more slowly than the level, on the same sample clock.
                    *peak = band.value.max(*peak - 0.36 * frames);
                }
            }
        } else {
            self.peaks.fill(2.0);
            for band in &mut self.bands {
                if settle { tween |= band.update(2.0, 26.0, now); }
                else { *band = Spring::fixed(2.0, now); }
            }
        }
        tween
    }
}
