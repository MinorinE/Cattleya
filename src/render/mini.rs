use super::animation::{Animation, Pace};
use super::CoverId;
use super::layout::{lerp, smooth};
use super::surface::{blend_over, lerp_rgb, rect, RectF, Surface};
use super::theme::ThemePalette;
use crate::config::{Config, DockMode, MiniStyle, SpectrumStyle, SurfaceStyle};
use crate::smtc::MediaSnapshot;
use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::time::{Duration, Instant};

pub(super) fn size(style: MiniStyle) -> (f32, f32) {
    match style {
        MiniStyle::Capsule => (32.0, 100.0),
        MiniStyle::Tab => (40.0, 64.0),
        MiniStyle::HalfDisc => (30.0, 60.0),
        MiniStyle::Vinyl => (60.0, 64.0),
    }
}

pub(crate) const FRAME_PERIOD: Duration = Duration::from_nanos(33_333_334);
pub(crate) const PROGRESS_PERIOD: Duration = Duration::from_millis(250);

pub(super) fn strip_content(c: &Config) -> (bool, bool) {
    (c.strip_has_lyrics(), c.strip_has_spectrum())
}

pub(super) fn strip_sample(
    c: &Config, media: Option<&MediaSnapshot>, now: Instant, signal: bool,
) -> (f32, Pace) {
    let playing = media.is_some_and(|m| m.status == "Playing");
    let p = media.and_then(|m| m.timeline?.progress_at(now, playing)).unwrap_or(0.0);
    // Every Strip variant paints progress. Karaoke has its own deadline,
    // which need not coincide with the next visible progress step.
    let pace = if playing && c.strip_has_spectrum() && signal {
        Pace::Steady
    } else if media.is_some_and(MediaSnapshot::advancing) && p < 1.0 {
        Pace::Progress
    } else {
        Pace::Idle
    };
    (p, pace)
}

// The card plate supplies the one-pixel outline. Keep subpixel precision at
// the moving cap instead of rounding a slow track to whole-pixel jumps.
pub(super) fn draw_strip(
    surf: &mut Surface<'_>, bounds: RectF, tokens: &ThemePalette, c: &Config, a: &Animation, s: f32, alpha: f32,
) -> Option<RectF> {
    let (lyrics, spectrum) = strip_content(c);
    let h = bounds.bottom - bounds.top;
    if lyrics || spectrum {
        // The fill is part of the capsule, not an extra miniature track.
        let w = bounds.right - bounds.left;
        let cx = bounds.left + w * 0.5;
        let cy = bounds.top + h * 0.5;
        let r = h * 0.5;
        let edge = bounds.left + w * a.progress;
        if edge > bounds.left {
            surf.shade(RectF { right: edge, ..bounds }, tokens.ac, |x, y| {
                let d = super::surface::rrect_sdf(x, y, cx, cy, w * 0.5 - r, 0., r);
                (0.5 - d).min(edge + 0.5 - x).clamp(0., 1.) * 0.18 * alpha
            });
        }
        let mut left = bounds.left + r;
        if spectrum {
            let (meter, style) = if lyrics {
                // Four groups of three bands, just like the island's small icon.
                let mark = rect(left, cy - 8.5 * s, left + 24. * s, cy + 8.5 * s);
                left = mark.right + 8. * s;
                (mark, SpectrumStyle::Mirror)
            } else {
                (rect(cx - 38. * s, cy - 6. * s, cx + 38. * s, cy + 6. * s), c.spectrum_style)
            };
            super::spectrum::draw(surf, style, a, meter, tokens.ac, 0.94 * alpha);
        }
        return lyrics.then(|| rect(left, bounds.top + 2. * s, bounds.right - r, bounds.bottom - 2. * s));
    }
    let track = bounds.inset(h * 0.25);
    let radius = (track.bottom - track.top) * 0.5;
    surf.fill_rounded_rect(track, radius, tokens.ac, 0.18 * alpha);
    let width = (track.right - track.left) * a.progress;
    if width > 0.0 {
        let cy = (track.top + track.bottom) * 0.5;
        let r = radius.min(width * 0.5);
        let played = rect(track.left, cy - r, track.left + width, cy + r);
        surf.fill_rounded_rect(played, r, tokens.ac, 0.94 * alpha);
    }
    None
}

#[derive(Clone, Copy)]
struct Tween {
    from: f32,
    to: f32,
    start: Instant,
}

impl Tween {
    fn fixed(value: f32, now: Instant) -> Self {
        Self { from: value, to: value, start: now }
    }

    fn update(&mut self, target: f32, now: Instant, seconds: f32, ease: fn(f32) -> f32) -> (f32, bool) {
        let elapsed = now.duration_since(self.start).as_secs_f32();
        let value = lerp(self.from, self.to, ease(elapsed / seconds));
        let changed = self.to != target;
        if changed {
            *self = Self { from: value, to: target, start: now };
        }
        (value, self.from != self.to && (changed || elapsed < seconds))
    }
}

pub(super) struct Motion {
    angle: f32,
    last_spin: Option<Instant>,
    ramp_start: Option<Instant>,
    arm: Tween,
    ring: Tween,
    style: Option<MiniStyle>,
    last_progress: Option<Instant>,
    last_visual: Option<Instant>,
    playing: bool,
    pub(super) frame: Frame,
}

#[derive(Clone, Copy)]
pub(super) struct Frame {
    angle: f32,
    arm: f32,
    ring_alpha: f32,
    progress: Option<f32>,
    dots: [u8; 3],
}

impl Motion {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            angle: 0.0,
            last_spin: None,
            ramp_start: None,
            arm: Tween::fixed(30.0, now),
            ring: Tween::fixed(0.4, now),
            style: None,
            last_progress: None,
            last_visual: None,
            playing: false,
            frame: Frame { angle: 0.0, arm: 30.0, ring_alpha: 0.4, progress: None, dots: [0; 3] },
        }
    }

    pub(super) fn stop(&mut self, now: Instant) {
        // Resume from the same angle the handoff used, including between 30 Hz samples.
        self.last_spin = None;
        self.angle = self.frame.angle;
        self.style = None;
        self.ramp_start = Some(now);
    }

    pub(super) fn ring_moved(&self, progress: f32, scale: f32) -> bool {
        let pixel = |p: f32| (p * TAU * 12.0 * scale).round() as i32;
        self.frame.progress.is_none_or(|old| pixel(progress) != pixel(old))
    }

    fn spin(&mut self, spinning: bool, now: Instant) {
        if let Some(last) = self.last_spin {
            let elapsed = if let Some(start) = self.ramp_start {
                // Integral of the velocity ramp from zero to one over 200 ms.
                let travel = |t: Instant| {
                    let x = t.saturating_duration_since(start).as_secs_f32();
                    if x < 0.2 { 2.5 * x * x } else { x - 0.1 }
                };
                travel(now) - travel(last)
            } else { now.duration_since(last).as_secs_f32() };
            self.angle = (self.angle + elapsed * (TAU / 10.0)) % TAU;
        }
        if self.last_spin.is_none() && spinning && self.ramp_start.is_some() { self.ramp_start = Some(now); }
        if self.ramp_start.is_some_and(|t| now.duration_since(t).as_millis() >= 200) { self.ramp_start = None; }
        self.last_spin = spinning.then_some(now);
    }

    pub(super) fn update(&mut self, c: &Config, media: Option<&MediaSnapshot>, has_cover: bool, now: Instant) -> Pace {
        let playing = media.is_some_and(|m| m.status == "Playing");
        let spinning = playing && has_cover && matches!(c.mini_style, MiniStyle::HalfDisc | MiniStyle::Vinyl);
        self.spin(spinning, now);
        let entered = self.style.replace(c.mini_style) != Some(c.mini_style);
        let arm = if playing { 14.0 } else { 30.0 };
        let ring = if playing { 1.0 } else { 0.4 };
        if entered {
            self.arm = Tween::fixed(arm, now);
            self.ring = Tween::fixed(ring, now);
            self.last_progress = None;
        }
        let playback_changed = self.playing != playing;
        self.playing = playing;
        let sample = entered || playback_changed
            || self.last_visual.is_none_or(|t| now.duration_since(t) >= FRAME_PERIOD);
        if sample {
            self.last_visual = Some(now);
            self.frame.angle = self.angle;
        }
        match c.mini_style {
            MiniStyle::Capsule => {
                let progress = if c.progress_enabled {
                    media.and_then(|m| m.timeline?.progress_at(now, playing))
                } else {
                    None
                };
                let dimming = self.ring.to != ring;
                if dimming || progress.is_none() || !playing || self.frame.progress.is_none()
                    || self.last_progress.is_none_or(|t| now.duration_since(t) >= PROGRESS_PERIOD)
                {
                    self.frame.progress = progress;
                    self.last_progress = Some(now);
                }
                let (ring_alpha, moving) = self.ring.update(ring, now, 0.3, smooth);
                if !playing || !c.spectrum_enabled {
                    self.frame.dots = [0; 3];
                } else if sample {
                    self.frame.dots = dots(crate::audio::levels());
                }
                if sample || !moving { self.frame.ring_alpha = ring_alpha; }
                let meter_active = playing && c.spectrum_enabled
                    && (self.frame.dots != [0; 3] || crate::audio::has_signal());
                if meter_active || (progress.is_some() && moving) {
                    Pace::Mini
                } else if media.is_some_and(MediaSnapshot::advancing) && progress.is_some_and(|p| p < 1.0) {
                    Pace::Progress
                } else {
                    Pace::Idle
                }
            }
            MiniStyle::Vinyl => {
                let (angle, moving) = self.arm.update(arm, now, 0.4, super::animation::shape_ease);
                if sample || !moving { self.frame.arm = angle; }
                if spinning || moving { Pace::Mini } else { Pace::Idle }
            }
            MiniStyle::HalfDisc if spinning => Pace::Mini,
            _ => Pace::Idle,
        }
    }
}

fn dots(levels: [f32; 12]) -> [u8; 3] {
    std::array::from_fn(|i| {
        let peak = levels[i * 4..i * 4 + 4].iter().copied().fold(0.0, f32::max);
        (peak.clamp(0.0, 1.0) * 4.0).round() as u8
    })
}

pub(crate) fn audible(levels: &[f32; 12]) -> bool {
    levels.iter().any(|&level| level >= 0.125)
}

#[derive(PartialEq)]
struct Appearance {
    style: MiniStyle,
    dock: DockMode,
    bounds: windows::Win32::Foundation::RECT,
    scale: f32,
    palette: ThemePalette,
    bg_alpha: u8,
    surface_style: SurfaceStyle,
    spectrum: bool,
    spectrum_style: SpectrumStyle,
    progress: bool,
    cover: Option<CoverId>,
}

pub(super) struct Stamp {
    appearance: Appearance,
    frame: Frame,
}

impl Stamp {
    pub(super) fn new(c: &Config, s: f32, tokens: ThemePalette, cover: Option<CoverId>, frame: Frame) -> Self {
        let appearance = Appearance {
            style: c.mini_style, dock: c.dock_mode, bounds: super::layout::card_rect(c, 0.0, s),
            scale: s * super::layout::mini_scale_ratio(c), palette: tokens, bg_alpha: c.bg_alpha, spectrum: c.spectrum_enabled,
            spectrum_style: c.spectrum_style,
            progress: c.progress_enabled, cover, surface_style: c.surface_style,
        };
        Self { appearance, frame }
    }

    // None requests a full repaint. An empty pair means the displayed pixels are unchanged.
    pub(super) fn damage(&self, old: &Self, c: &Config) -> Option<[Option<RectF>; 2]> {
        if self.appearance != old.appearance { return None; }
        let shape = Shape::new(c, self.appearance.bounds.into(), self.appearance.scale);
        let frame = self.frame;
        let previous = old.frame;
        let spun = self.appearance.cover.is_some() && frame.angle != previous.angle;
        let cover = || shape.cover().0.inset(-1.0);
        Some(match c.mini_style {
            MiniStyle::Capsule => [
                (frame.progress != previous.progress
                    || (frame.progress.is_some() && frame.ring_alpha != previous.ring_alpha))
                    .then(|| shape.damage_rect(0.0, 0.0, 32.0, 28.0)),
                (frame.dots != previous.dots).then(|| shape.damage_rect(8.0, 66.0, 24.0, 89.0)),
            ],
            MiniStyle::Tab => [None, None],
            MiniStyle::HalfDisc => [spun.then(cover), None],
            MiniStyle::Vinyl => [spun.then(cover), (frame.arm != previous.arm)
                .then(|| shape.damage_rect(16.0, 4.0, 32.0, 32.0))],
        })
    }
}

// Define all coordinates in right-docked space, including the clipped side of a tile.
pub(super) struct Shape {
    bounds: RectF,
    s: f32,
    left_dock: bool,
    style: MiniStyle,
}

impl Shape {
    pub(super) fn new(c: &Config, bounds: RectF, s: f32) -> Self {
        Self { bounds, s, left_dock: c.dock_mode == DockMode::MiniLeft, style: c.mini_style }
    }

    fn x(&self, x: f32) -> f32 {
        if self.left_dock { self.bounds.right - x * self.s } else { self.bounds.left + x * self.s }
    }

    fn y(&self, y: f32) -> f32 { self.bounds.top + y * self.s }

    fn outer_x(&self, x: f32) -> f32 {
        if self.left_dock { self.bounds.right - x } else { x - self.bounds.left }
    }

    fn direction(&self) -> f32 { if self.left_dock { -1.0 } else { 1.0 } }

    fn tile(&self, x: f32, y: f32, d: f32) -> RectF {
        let (a, b) = (self.x(x), self.x(x + d));
        rect(a.min(b), self.y(y), a.max(b), self.y(y + d))
    }

    fn damage_rect(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> RectF {
        let (a, b) = (self.x(x0), self.x(x1));
        rect(a.min(b) - 1.0, self.y(y0) - 1.0, a.max(b) + 1.0, self.y(y1) + 1.0)
    }

    pub(super) fn cover(&self) -> (RectF, f32) {
        let (x, y, d, r) = match self.style {
            MiniStyle::Capsule => (6.0, 4.0, 20.0, 10.0),
            MiniStyle::Tab => (3.0, 3.0, 58.0, 7.0),
            MiniStyle::HalfDisc => (3.0, 3.0, 54.0, 27.0),
            MiniStyle::Vinyl => (3.0, 5.0, 54.0, 27.0),
        };
        (self.tile(x, y, d), r * self.s)
    }

    pub(super) fn cover_angle(&self, frame: Frame, morph: f32) -> f32 {
        if morph < 1.0 && matches!(self.style, MiniStyle::HalfDisc | MiniStyle::Vinyl) {
            let angle = (frame.angle + PI).rem_euclid(TAU) - PI;
            angle * self.direction() * (1.0 - morph)
        } else {
            0.0
        }
    }

    pub(super) fn radii(&self, expanded_radius: f32, morph: f32) -> (f32, f32) {
        let folded = match self.style {
            MiniStyle::Capsule => 16.0,
            MiniStyle::Tab => 10.0,
            MiniStyle::HalfDisc => 30.0,
            MiniStyle::Vinyl => 12.0,
        } * self.s;
        let max = (self.bounds.right - self.bounds.left).min((self.bounds.bottom - self.bounds.top) * 0.5);
        (lerp(folded, expanded_radius, morph).min(max), lerp(0.0, expanded_radius, morph).min(max))
    }

    fn distance(&self, x: f32, y: f32, radii: (f32, f32)) -> f32 {
        let u = self.outer_x(x);
        let width = self.bounds.right - self.bounds.left;
        let half = (self.bounds.bottom - self.bounds.top) * 0.5;
        let v = (y - self.bounds.top - half).abs() - half;
        let side = |edge: f32, r: f32| {
            let dx = r - edge;
            let dy = v + r;
            if dx > 0.0 && dy > 0.0 { dx.hypot(dy) - r } else { v.max(-edge) }
        };
        side(u, radii.0).max(side(width - u, radii.1))
    }

    pub(super) fn contains(&self, x: f32, y: f32, radius: f32, morph: f32) -> bool {
        self.distance(x, y, self.radii(radius, morph)) <= 0.0
    }

    pub(super) fn plate(
        &self, surf: &mut Surface<'_>, c: &Config, tokens: &ThemePalette, radius: f32, m: f32, ac: f32,
    ) {
        let b = self.bounds;
        let radii = self.radii(radius, m);
        let corner = radii.0.max(radii.1);
        let alpha = c.surface_style.background_alpha(c.bg_alpha);
        let color = if c.bg_alpha == 0 { 0 } else { tokens.card };
        let glass = c.surface_style == SurfaceStyle::Glass;
        let glow = c.surface_style == SurfaceStyle::Luminous && alpha > 0.0;
        let span = b.right - b.left + b.bottom - b.top;
        let tab = self.style == MiniStyle::Tab && ac > 0.001;
        let line = if glass { lerp(0.085, tokens.ln.alpha, m) } else { tokens.ln.alpha };
        let accent = lerp_rgb(tokens.ln.rgb, tokens.ac, ac);
        let blend = |dst: &mut u32, rgb: u32, a: f32| {
            blend_over(dst, (rgb >> 16) & 255, (rgb >> 8) & 255, rgb & 255, (a * 255.0 + 0.5) as u32);
        };

        surf.paint_rows(|left, y, row| {
            let depth = (y - b.top).min(b.bottom - y);
            let highlight = (1.0 - (y - b.top) / ((b.bottom - b.top) * 0.40)).max(0.0) * 0.045;
            let pixel = |x: f32, d: f32| {
                let cov = (0.5 - d).clamp(0.0, 1.0);
                let mut dst = 0;
                blend(&mut dst, color, cov * alpha.max(1.0 / 255.0));
                if glow {
                    let t = (x - b.left + y - b.top) / span;
                    blend(&mut dst, tokens.ac, cov * alpha * (1.0 - t) * 0.085);
                }
                if glass {
                    if y < b.top + 1.0 { blend(&mut dst, 0xffffff, cov * lerp(0.16, 0.33, m)); }
                    // Restore the second glass line only as we approach the full card.
                    blend(&mut dst, tokens.fg, (1.0 - (d + 1.5).abs()).max(0.0) * 0.085 * m);
                }
                blend(&mut dst, 0xffffff, highlight * if glass { cov } else { m * cov });
                let edge = cov - (-0.5 - d).clamp(0.0, 1.0);
                if tab && self.outer_x(x) < radii.0 {
                    blend(&mut dst, accent, edge * lerp(line, 0.80, ac));
                } else {
                    blend(&mut dst, tokens.ln.rgb, edge * line);
                }
                dst
            };

            // At integer plate bounds only corners and the two rim pixels need the SDF.
            let inset = if depth < corner { (corner.ceil() as i32).max(2) } else { 2 };
            let start = (b.left as i32 + inset - left).clamp(0, row.len() as i32) as usize;
            let end = (b.right as i32 - inset - left).clamp(start as i32, row.len() as i32) as usize;
            let at = |i: usize| (left as f32 + i as f32) + 0.5;
            let edges = |i: usize, pixels: &mut [u32]| {
                for (j, dst) in pixels.iter_mut().enumerate() {
                    let x = at(i + j);
                    *dst = pixel(x, self.distance(x, y, radii));
                }
            };
            edges(0, &mut row[..start]);
            if glow {
                for (i, dst) in row[start..end].iter_mut().enumerate() {
                    *dst = pixel(at(start + i), -depth);
                }
            } else {
                row[start..end].fill(pixel(at(start), -depth));
            }
            edges(end, &mut row[end..]);
        });
    }

    pub(super) fn details(&self, surf: &mut Surface<'_>, c: &Config, tokens: &ThemePalette, frame: Frame, alpha: f32) {
        match self.style {
            MiniStyle::Capsule => {
                if c.progress_enabled { self.progress(surf, tokens, frame, alpha); }
                if c.spectrum_enabled { self.meter(surf, tokens.ac, frame.dots, alpha); }
            }
            MiniStyle::HalfDisc => self.hole(surf, tokens, 30.0, 30.0, alpha),
            MiniStyle::Vinyl => {
                let (tile, radius) = self.cover();
                surf.stroke_rounded_rect(tile, radius, tokens.fg, 0.10 * alpha);
                self.hole(surf, tokens, 30.0, 32.0, alpha);
                self.arm(surf, tokens.ac, frame.arm, alpha);
            }
            MiniStyle::Tab => {}
        }
    }

    fn meter(&self, surf: &mut Surface<'_>, color: u32, dots: [u8; 3], alpha: f32) {
        for (col, count) in dots.into_iter().enumerate() {
            let x = self.x(10.0 + 6.0 * col as f32);
            for row in 0..4 {
                let y = self.y(86.5 - 6.0 * f32::from(row));
                let brightness = if row >= count { 0.12 } else if row == 3 { 0.95 } else { 0.6 };
                surf.fill_circle(x, y, 1.5 * self.s, color, brightness * alpha);
            }
        }
    }

    fn hole(&self, surf: &mut Surface<'_>, tokens: &ThemePalette, x: f32, y: f32, alpha: f32) {
        let tile = self.tile(x - 3.0, y - 3.0, 6.0);
        surf.fill_rounded_rect(tile, 3.0 * self.s, tokens.card, alpha);
        surf.stroke_rounded_rect(tile, 3.0 * self.s, tokens.ln.rgb, tokens.ln.alpha * alpha);
    }

    fn arm(&self, surf: &mut Surface<'_>, color: u32, angle: f32, alpha: f32) {
        let (sin, cos) = angle.to_radians().sin_cos();
        let (cx, cy) = (self.x(30.0), self.y(5.0));
        let (dx, dy) = (-sin * self.direction(), cos);
        let length = 26.0 * self.s;
        let width = 0.5 * self.s;
        let (ex, ey) = (cx + dx * length, cy + dy * length);
        let bounds = rect(cx.min(ex) - width, cy - width, cx.max(ex) + width, ey + width);
        surf.shade(bounds, color, |x, y| {
            let (x, y) = (x - cx, y - cy);
            let u = x * dx + y * dy;
            let v = (x * dy - y * dx).abs();
            (0.5 + u.min(length - u).min(width - v)).clamp(0.0, 1.0) * 0.75 * alpha
        });
    }

    fn progress(&self, surf: &mut Surface<'_>, tokens: &ThemePalette, frame: Frame, alpha: f32) {
        let (cx, cy) = (self.x(16.0), self.y(14.0));
        let r = 12.0 * self.s;
        let extent = r + 1.25;
        let bounds = rect(cx - extent, cy - extent, cx + extent, cy + extent);
        let ring = |x: f32, y: f32| (1.25 - ((x - cx).hypot(y - cy) - r).abs()).clamp(0.0, 1.0);
        surf.shade(bounds, tokens.ln.rgb, |x, y| ring(x, y) * tokens.ln.alpha * alpha);
        let Some(progress) = frame.progress.filter(|p| *p > 0.0) else { return; };
        let end = progress * TAU;
        let (sin, cos) = end.sin_cos();
        let direction = self.direction();
        surf.shade(bounds, tokens.ac, |x, y| {
            let dx = (x - cx) * direction;
            let dy = y - cy;
            let angle = (dy.atan2(dx) + FRAC_PI_2).rem_euclid(TAU);
            let cov = if angle <= end {
                ring(x, y)
            } else {
                let cap = dx.hypot(dy + r).min((dx - r * sin).hypot(dy + r * cos));
                (1.25 - cap).clamp(0.0, 1.0)
            };
            cov * frame.ring_alpha * alpha
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::layout::{card_rect, contains, physical_size};

    #[test]
    fn material_or_opacity_changes_invalidate_the_whole_folded_plate() {
        let frame = Motion::new(Instant::now()).frame;
        let stamp = |c: &Config| Stamp::new(c, 1.25, ThemePalette::preset(c.theme), None, frame);
        for mini_style in MiniStyle::ALL {
            let mut c = Config { mini_style, dock_mode: DockMode::MiniLeft, ..Config::default() };
            let old = stamp(&c);
            assert!(stamp(&c).damage(&old, &c).is_some());
            c.surface_style = crate::config::SurfaceStyle::Glass;
            assert!(stamp(&c).damage(&old, &c).is_none());
            let material = stamp(&c);
            c.spectrum_style = crate::config::SpectrumStyle::Dots;
            assert!(stamp(&c).damage(&material, &c).is_none());
            let glass = stamp(&c);
            c.bg_alpha = 0;
            assert!(stamp(&c).damage(&glass, &c).is_none());
        }
    }

    #[test]
    fn enhanced_strip_fill_and_meter_are_inside_the_capsule() -> windows::core::Result<()> {
        let mut a = Animation::new();
        a.progress = 0.5;
        let mut c = Config { dock_mode: DockMode::Strip, strip_spectrum: true, enable_lyrics: true, ..Default::default() };
        let mut dib = unsafe { crate::render::Dib::new(windows::Win32::Foundation::SIZE { cx: 264, cy: 26 })? };
        let mut surf = unsafe { Surface::new(&mut dib) };
        let tokens = ThemePalette::preset(c.theme);
        for style in crate::config::SpectrumStyle::ALL {
            c.spectrum_style = style;
            surf.clear();
            assert!(draw_strip(&mut surf, rect(0., 0., 136., 18.), &tokens, &c, &a, 1., 1.).is_none());
            let pixels = surf.pixels();
            assert_eq!(pixels[0], 0);
            assert!(pixels[264 * 9 + 17] != 0);
            assert_eq!(pixels[264 * 9 + 119], 0);
            assert!(pixels.as_chunks::<264>().0.iter().all(|row| row[107..].iter().all(|&p| p == 0)));
            assert!(pixels.as_chunks::<264>().0.iter().any(|row| row[68..106].iter().any(|&p| p != 0)));
        }
        c.strip_lyrics = true;
        surf.clear();
        let band = draw_strip(&mut surf, rect(0., 0., 264., 26.), &tokens, &c, &a, 1., 1.);
        assert_eq!(band.map(|b| (b.left, b.right)), Some((45., 251.)));
        assert!(surf.pixels().as_chunks::<264>().0.iter().any(|row| row[13..37].iter().any(|&p| p >> 24 > 50)));
        Ok(())
    }

    #[test]
    fn strip_follows_timeline_and_sleeps_when_not_advancing() {
        let now = Instant::now();
        let mut media = MediaSnapshot {
            track_id: 1, ncm_id: None, liked: None,
            timeline: Some(crate::smtc::TimelineSnapshot {
                frozen: false,
                track_id: 1, start_ms: 500, position_ms: 1000, end_ms: 2500, captured_at: now,
            }),
            status: "Playing", order: Default::default(), cover_hash: 0, cover_bytes: Default::default(),
            title: String::new(), artist: String::new(), album: String::new(), app: String::new(),
        };
        let sample = |m: &MediaSnapshot, ms, progress, pace| {
            let (p, rate) = strip_sample(&Config::default(), Some(m), now + Duration::from_millis(ms), true);
            assert_eq!(p, progress);
            assert!(rate == pace);
        };
        sample(&media, 0, 0.25, Pace::Progress);
        sample(&media, 500, 0.50, Pace::Progress);
        sample(&media, 2000, 1.0, Pace::Idle);
        let mut c = Config { dock_mode: DockMode::Strip, strip_spectrum: true, ..Default::default() };
        assert!(strip_sample(&c, Some(&media), now, true).1 == Pace::Steady);
        c.strip_lyrics = true;
        c.enable_lyrics = true;
        // With no new timeline event, progress still advances even when the
        // meter is silent and there is no lyric deadline.
        for spectrum in [true, false] {
            c.strip_spectrum = spectrum;
            for (ms, p, pace) in [(0, 0.25, Pace::Progress), (500, 0.5, Pace::Progress), (2000, 1., Pace::Idle)] {
                let (progress, rate) = strip_sample(&c, Some(&media), now + Duration::from_millis(ms), false);
                assert_eq!(progress, p);
                assert!(rate == pace);
            }
        }
        media.status = "Paused";
        assert!(strip_sample(&c, Some(&media), now, true).1 == Pace::Idle);
        media.status = "Playing";
        if let Some(t) = &mut media.timeline { t.frozen = true; }
        sample(&media, 500, 0.25, Pace::Idle);
        media.status = "Paused";
        sample(&media, 500, 0.25, Pace::Idle);
        media.status = "Playing";
        media.timeline = None;
        sample(&media, 500, 0.0, Pace::Idle);
    }

    #[test]
    fn folded_dimensions_and_hit_regions_are_mirrored_at_fractional_scales() {
        for (style, (width, height)) in MiniStyle::ALL.into_iter().zip([
            (32.0_f32, 100.0_f32), (40.0, 64.0), (30.0, 60.0), (60.0, 64.0),
        ]) {
            for scale in [0.75, 1.0, 1.25, 1.5, 2.4] {
                let mut right = Config { mini_style: style, dock_mode: DockMode::MiniRight, ..Config::default() };
                right.height = 96;
                let left = Config { dock_mode: DockMode::MiniLeft, ..right.clone() };
                let r = card_rect(&right, 0.0, scale);
                let l = card_rect(&left, 0.0, scale);
                let bounds = rect(0., 0., width * scale, height * scale);
                let (a, _) = Shape::new(&right, bounds, scale).cover();
                let (b, _) = Shape::new(&left, bounds, scale).cover();
                let gap = if style == MiniStyle::Capsule { 6. } else { 3. };
                assert!((a.left - gap * scale).abs() < 0.001);
                assert!((bounds.right - b.right - a.left).abs() < 0.001);
                assert!((b.left + a.right - bounds.right).abs() < 0.001);
                assert!(a.top > 0. && a.bottom < bounds.bottom);
                let canvas = physical_size(&right, scale);
                assert_eq!(r.right, canvas.cx);
                assert_eq!(l.left, 0);
                assert_eq!(r.right - r.left, (width * scale).round() as i32);
                assert_eq!(r.bottom - r.top, (height * scale).round() as i32);
                assert!(r.top >= 0 && r.bottom <= canvas.cy);
                assert!(contains(&right, 0.0, scale, r.right - 1, r.top));
                assert!(!contains(&right, 0.0, scale, r.left, r.top));
                for y in r.top - 1..=r.bottom {
                    for x in l.left - 1..=l.right {
                        assert_eq!(contains(&left, 0.0, scale, x, y),
                            contains(&right, 0.0, scale, canvas.cx - 1 - x, y));
                    }
                }
            }
        }
    }

    #[test]
    fn mini_scanlines_match_full_sdf_layers() -> windows::core::Result<()> {
        let mut dib = unsafe { crate::render::Dib::new(windows::Win32::Foundation::SIZE { cx: 112, cy: 140 })? };
        let mut surf = unsafe { Surface::new(&mut dib) };
        let mut c = Config { mini_style: MiniStyle::HalfDisc, ..Config::default() };
        let tokens = ThemePalette::preset(c.theme);
        for (dock, style, opacity, m) in [
            (DockMode::MiniLeft, SurfaceStyle::Flat, 0, 0.0),
            (DockMode::MiniRight, SurfaceStyle::Luminous, 177, 0.47),
            (DockMode::MiniLeft, SurfaceStyle::Flat, 255, 0.93),
        ] {
            c.dock_mode = dock;
            c.surface_style = style;
            c.bg_alpha = opacity;
            let b = if m == 0.0 { rect(3., 7., 41., 82.) } else { rect(3., 7., 105., 132.) };
            let shape = Shape::new(&c, b, 1.25);
            surf.clear();
            surf.set_clip(b);
            shape.plate(&mut surf, &c, &tokens, 16., m, 0.);
            let fast = surf.pixels().to_vec();

            surf.clear();
            let radii = shape.radii(16., m);
            // Independent reference: original two-sided SDF evaluated at every pixel.
            let distance = |x, y: f32| {
                let u = shape.outer_x(x);
                let v = (y - b.top - (b.bottom - b.top) * 0.5).abs() - (b.bottom - b.top) * 0.5;
                let side = |edge: f32, r: f32| {
                    let (dx, dy) = (r - edge, v + r);
                    dx.max(0.).hypot(dy.max(0.)) + dx.max(dy).min(0.) - r
                };
                side(u, radii.0).max(side(b.right - b.left - u, radii.1))
            };
            let cov = |x, y| (0.5 - distance(x, y)).clamp(0., 1.);
            let alpha = style.background_alpha(opacity);
            let color = if opacity == 0 { 0 } else { tokens.card };
            surf.shade(b, color, |x, y| cov(x, y) * alpha.max(1.0 / 255.0));
            if style == SurfaceStyle::Luminous {
                let span = b.right - b.left + b.bottom - b.top;
                surf.shade(b, tokens.ac, |x, y| cov(x, y) * alpha * (1. - (x - b.left + y - b.top) / span) * 0.085);
            }
            surf.card_highlight(b, style, |x, y| m * cov(x, y));
            surf.shade(b, tokens.ln.rgb, |x, y| (cov(x, y) - (-0.5 - distance(x, y)).clamp(0., 1.)) * tokens.ln.alpha);
            assert!(fast == surf.pixels(), "plate mismatch at m={m}");
        }
        Ok(())
    }

    #[test]
    fn folded_glass_has_one_rim_and_respects_damage() -> windows::core::Result<()> {
        let c = Config { dock_mode: DockMode::MiniRight, mini_style: MiniStyle::Tab,
            surface_style: SurfaceStyle::Glass, bg_alpha: 0, ..Config::default() };
        let b = rect(0., 0., 40., 64.);
        let shape = Shape::new(&c, b, 1.);
        let mut dib = unsafe { crate::render::Dib::new(windows::Win32::Foundation::SIZE { cx: 40, cy: 64 })? };
        let mut surf = unsafe { Surface::new(&mut dib) };
        surf.clear();
        surf.restrict_to(rect(0., 32., 4., 33.));
        surf.set_clip(b);
        shape.plate(&mut surf, &c, &ThemePalette::preset(c.theme), 16., 0., 1.);
        let row = &surf.pixels()[32 * 40..33 * 40];
        assert!(row[0] >> 24 > 1);
        assert_eq!(&row[1..4], &[0x0100_0000; 3]);
        assert_eq!(row[4], 0);
        Ok(())
    }

    #[test]
    fn disc_mini_idles_without_cover_then_resumes_when_cover_arrives() {
        let now = Instant::now();
        let mut media = MediaSnapshot {
            track_id: 1, ncm_id: None, liked: None, timeline: None, status: "Playing",
            order: Default::default(), cover_hash: 0, cover_bytes: Default::default(),
            title: String::new(), artist: String::new(), album: String::new(), app: String::new(),
        };
        for mini_style in [MiniStyle::HalfDisc, MiniStyle::Vinyl] {
            let c = Config { dock_mode: DockMode::MiniRight, mini_style, ..Default::default() };
            let mut motion = Motion::new(now);
            media.status = "Playing";
            assert!(motion.update(&c, Some(&media), false, now) == Pace::Idle);
            let later = now + Duration::from_secs(1);
            assert!(motion.update(&c, Some(&media), true, later) == Pace::Mini);
            assert!(motion.update(&c, Some(&media), false, later) == Pace::Idle);
            media.status = "Paused";
            let expected = if mini_style == MiniStyle::Vinyl { Pace::Mini } else { Pace::Idle };
            assert!(motion.update(&c, Some(&media), false, later) == expected);
        }
    }

    #[test]
    fn disc_cover_returns_upright_along_the_shortest_path() {
        for style in [MiniStyle::HalfDisc, MiniStyle::Vinyl] {
            for (dock_mode, direction) in [(DockMode::MiniRight, 1.0), (DockMode::MiniLeft, -1.0)] {
                let c = Config { dock_mode, mini_style: style, ..Default::default() };
                let shape = Shape::new(&c, rect(0.0, 0.0, 60.0, 64.0), 1.0);
                let mut frame = Motion::new(Instant::now()).frame;
                for (angle, short) in [(PI * 0.5, PI * 0.5), (PI * 1.5, -PI * 0.5)] {
                    frame.angle = angle;
                    for morph in [0.0, 0.5, 0.9] {
                        let expected = short * direction * (1.0 - morph);
                        assert!((shape.cover_angle(frame, morph) - expected).abs() < 1e-6);
                    }
                    assert_eq!(shape.cover_angle(frame, 1.0).to_bits(), 0.0_f32.to_bits());
                }
            }
        }
    }

    #[test]
    fn folded_mini_uses_its_own_scale() {
        for card_scale in [0.75, 1.0, 1.60] {
            let c = Config { dock_mode: DockMode::MiniRight, mini_scale: 1.5, card_scale, ..Default::default() };
            let s = super::super::layout::effective_scale(&c, 120);
            let folded = card_rect(&c, 0.0, s);
            let expanded = card_rect(&c, 1.0, s);
            assert_eq!(folded.right - folded.left, 60);
            assert_eq!(folded.bottom - folded.top, 188);
            assert_eq!(expanded.right - expanded.left, (c.width as f32 * s).round() as i32);
        }
    }

    #[test]
    fn resumed_disc_accelerates_for_two_hundred_ms() {
        let now = Instant::now();
        let mut motion = Motion::new(now);
        motion.stop(now);
        motion.spin(true, now);
        for (ms, travel) in [(100, 0.025), (200, 0.1), (300, 0.2)] {
            motion.spin(true, now + Duration::from_millis(ms));
            assert!((motion.angle - TAU * travel / 10.0).abs() < 1e-6);
        }
    }

    #[test]
    fn open_margin_is_mirrored_throughout_the_shape_track() {
        for dock_mode in [DockMode::MiniLeft, DockMode::MiniRight] {
            let c = Config { dock_mode, ..Default::default() };
            for scale in [0.75, 1.0, 1.5] {
                for progress in [0.0, 0.5, 1.0] {
                    let r = card_rect(&c, progress, scale);
                    let margin = if dock_mode == DockMode::MiniLeft { r.left } else { physical_size(&c, scale).cx - r.right };
                    assert!((margin as f32 - 24.0 * scale * progress).abs() <= 1.0);
                }
            }
        }
    }

    #[test]
    fn rotation_accumulates_only_during_playback() {
        let start = Instant::now();
        let mut motion = Motion::new(start);
        motion.spin(true, start);
        motion.spin(false, start + Duration::from_secs(2));
        let paused = motion.angle;
        assert!((paused - TAU * 0.2).abs() < 1e-6);
        motion.spin(true, start + Duration::from_secs(8));
        assert_eq!(motion.angle, paused);
        motion.spin(true, start + Duration::from_secs(12));
        assert!((motion.angle - TAU * 0.6).abs() < 1e-6);
    }

    #[test]
    fn meter_wake_matches_the_first_visible_dot() {
        let mut levels = [0.0; 12];
        levels[5] = 0.124;
        assert!(!audible(&levels));
        assert_eq!(dots(levels), [0, 0, 0]);
        levels[5] = 0.125;
        levels[11] = 1.0;
        assert!(audible(&levels));
        assert_eq!(dots(levels), [0, 1, 4]);
    }
}
