use super::layout::ControlButton;
use crate::config::{CardStyle, Config, DockMode};
use crate::smtc::{MediaSnapshot, Order};
use std::time::Instant;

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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pace {
    Idle,
    Steady,
    High,
    Mini,
    Progress,
}

pub(super) struct Animation {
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
    pub(super) hover: [Spring; 4],
    pub(super) press: [Spring; 4],
    pub(super) bands: [Spring; 12],
}

impl Animation {
    pub(super) fn reset_text(&mut self) {
        self.text = None;
        self.text_start = None;
        self.text_alpha = 1.0;
    }

    pub(super) fn new() -> Self {
        let now = Instant::now();
        let fixed = |v| Spring::fixed(v, now);
        Self {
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
        let steady = playing && (c.spectrum_enabled || (c.progress_enabled && progress.is_some()));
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
        for (i, button) in [
            ControlButton::Order,
            ControlButton::Previous,
            ControlButton::PlayPause,
            ControlButton::Next,
        ]
        .into_iter()
        .enumerate()
        {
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
        let levels = (sample && playing && c.spectrum_enabled).then(crate::audio::levels);
        for (i, band) in self.bands.iter_mut().enumerate() {
            if playing && c.spectrum_enabled {
                if let Some(levels) = &levels {
                    let delta = 2.0 + 20.0 * levels[i].clamp(0.0, 1.0) - band.value;
                    let rate = 1.0 - (1.0_f32 - if delta > 0.0 { 0.30 } else { 0.10 }).powf(frames);
                    *band = Spring::fixed(band.value + delta * rate, now);
                }
            } else if c.spectrum_enabled {
                tween |= band.update(2.0, 26.0, now);
            } else {
                *band = Spring::fixed(2.0, now);
            }
        }
        (tween, steady)
    }
}
