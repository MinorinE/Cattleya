//! Dark-album settings palette and small state helpers shared by controls.

pub(super) use crate::render::contrast_ratio as contrast;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Palette {
    pub(super) bg: u32,
    pub(super) panel: u32,
    pub(super) card: u32,
    pub(super) line: u32,
    pub(super) track: u32,
    pub(super) label: u32,
    pub(super) dim: u32,
    pub(super) fg: u32,
    pub(super) hi: u32,
    pub(super) knob: u32,
    pub(super) focus: u32,
    pub(super) warn: u32,
    pub(super) err: u32,
    pub(super) ok: u32,
}

pub(super) const PALETTE: Palette = Palette {
    bg: 0x121419,
    panel: 0x191C22,
    card: 0x20232A,
    line: 0x343841,
    track: 0x6B7482,
    label: 0xB3BAC6,
    dim: 0x9099A8,
    fg: 0xF1F3F7,
    hi: 0xFFFFFF,
    knob: 0xF5F7FC,
    focus: 0xB7D6F6,
    warn: 0xC9A46A,
    err: 0xD27A6E,
    ok: 0x8FB596,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StatusKind {
    Error,
    FontFallback,
    PlayerFallback,
    Saved,
    Dirty,
    Empty,
}

pub(super) fn status_priority(
    error: bool,
    font_fallback: bool,
    player_fallback: bool,
    saved: bool,
    dirty: bool,
) -> StatusKind {
    if error {
        StatusKind::Error
    } else if font_fallback {
        StatusKind::FontFallback
    } else if player_fallback {
        StatusKind::PlayerFallback
    } else if saved {
        StatusKind::Saved
    } else if dirty {
        StatusKind::Dirty
    } else {
        StatusKind::Empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_contrast_on_dark_surfaces() {
        assert!(contrast(PALETTE.label, PALETTE.card) >= 4.5);
        assert!(contrast(PALETTE.dim, PALETTE.panel) >= 4.5);
        assert!(contrast(PALETTE.track, PALETTE.card) >= 3.);
        assert!(contrast(PALETTE.knob, PALETTE.track) >= 3.);
    }

    #[test]
    fn rendered_theme_disk_and_ring_have_partial_alpha() -> Result<()> {
        for scale in [1., 1.25, 1.5] {
            let mut dib = unsafe { Dib::new(SIZE { cx: 48, cy: 48 })? };
            let mut surf = unsafe { Surface::new(&mut dib) };
            surf.clear();
            let center = (16., 16.);
            theme_swatch(&mut surf, center, scale, 1., Theme::Graphite, 1.);
            let (mut disk_aa, mut ring_aa) = (false, false);
            for (i, pixel) in unsafe { dib.as_slice_mut() }.iter().copied().enumerate() {
                let alpha = pixel >> 24;
                if alpha == 0 || alpha == 255 {
                    continue;
                }
                let dx = (i % 48) as f32 + 0.5 - center.0 * scale;
                let dy = (i / 48) as f32 + 0.5 - center.1 * scale;
                let r = (dx * dx + dy * dy).sqrt();
                disk_aa |= (r - 9. * scale).abs() < 0.5;
                ring_aa |= (r - 12. * scale).abs() < 0.5;
                for shift in [0, 8, 16] {
                    assert!(((pixel >> shift) & 255) <= alpha);
                }
            }
            assert!(disk_aa && ring_aa, "missing edge alpha at {scale}x");
        }
        Ok(())
    }

    #[test]
    fn swatch_edges_are_one_physical_pixel_at_all_settings_scales() {
        for scale in [1., 1.25, 1.5] {
            let radius = 9. * scale;
            assert_eq!(sdf_coverage((radius - 0.5) - radius), 1.);
            assert_eq!(sdf_coverage((radius + 0.25) - radius), 0.15625);
            assert_eq!(sdf_coverage((radius + 0.5) - radius), 0.);
            assert_eq!(split_color(0, 0xffffff, scale, 0., scale), 0x808080);
            assert_eq!(split_color(0, 0xffffff, scale - 1., 0., scale), 0);
            assert_eq!(split_color(0, 0xffffff, scale + 1., 0., scale), 0xffffff);
        }
        assert_eq!(ambient_color(5., 3.), 0xc98588);
        assert_eq!(ambient_color(5., 0.), 0xc78899);
    }

    #[test]
    fn status_uses_the_six_design_priorities() {
        assert_eq!(
            status_priority(true, true, true, true, true),
            StatusKind::Error
        );
        assert_eq!(
            status_priority(false, true, true, true, true),
            StatusKind::FontFallback
        );
        assert_eq!(
            status_priority(false, false, true, true, true),
            StatusKind::PlayerFallback
        );
        assert_eq!(
            status_priority(false, false, false, true, true),
            StatusKind::Saved
        );
        assert_eq!(
            status_priority(false, false, false, false, true),
            StatusKind::Dirty
        );
        assert_eq!(
            status_priority(false, false, false, false, false),
            StatusKind::Empty
        );
    }
}

use super::*;
pub(super) fn effects(u: &mut Ui, id: Hit) -> (f32, f32, f32) {
    let hover = u.hover == Some(id);
    let press = u.pressed == Some(id);
    let focus = u.focus == Some(id);
    (
        u.anim(
            Motion::Hover(id),
            flag(hover),
            if hover { 50. } else { 40. },
            0.,
        ),
        u.anim(
            Motion::Press(id),
            flag(press),
            if press {
                if matches!(id,Hit::Field(k) if matches!(k.row().kind,Slider(..))) {
                    60.
                } else {
                    70.
                }
            } else {
                40.
            },
            0.,
        ),
        u.anim(
            Motion::Focus(id),
            flag(focus),
            if focus { 40. } else { 34. },
            0.,
        ),
    )
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ButtonTone {
    Primary,
    Secondary,
    Ghost,
    Warn,
    Danger,
}

pub(super) unsafe fn button_styled(
    g: &mut Canvas,
    surf: &mut Surface<'_>,
    u: &mut Ui,
    id: Hit,
    r: Box2,
    title: &str,
    tone: ButtonTone,
) {
    let visual = effects(u, id);
    paint_button(g, surf, r, title, tone, id == Hit::Close, visual);
}

pub(super) unsafe fn paint_button(
    g: &mut Canvas,
    surf: &mut Surface<'_>,
    r: Box2,
    title: &str,
    tone: ButtonTone,
    close: bool,
    (h, p, f): (f32, f32, f32),
) {
    match tone {
        ButtonTone::Primary => {
            g.fill(surf, r, 8., PALETTE.focus, 0.92 + 0.08 * h - 0.08 * p);
            g.stroke(surf, r.inset(-2.), 10., PALETTE.focus, 0.8 * f);
            g.text(surf, r, title, 4, CENTER, WIN, 1.);
        }
        ButtonTone::Secondary => {
            g.fill(surf, r, 8., PALETTE.card, 0.95);
            g.fill(surf, r, 8., WHITE, 0.06 + 0.06 * h + 0.08 * p);
            g.stroke(surf, r, 8., WHITE, 0.18 + 0.12 * h + 0.45 * f);
            g.text(surf, r, title, 0, CENTER, WHITE, 0.96);
        }
        ButtonTone::Ghost => {
            g.fill(
                surf,
                r,
                8.,
                WHITE,
                (if close { 0. } else { 0.02 }) + 0.06 * h + 0.09 * p,
            );
            if !close || f > 0. {
                g.stroke(
                    surf,
                    r,
                    8.,
                    WHITE,
                    if close { 0.55 * f } else { 0.11 + 0.12 * h + 0.45 * f },
                );
            }
            g.text(
                surf,
                r,
                title,
                if close { 5 } else { 0 },
                CENTER,
                if close { WHITE } else { PALETTE.label },
                if close { 0.7 + 0.3 * h } else { 0.84 + 0.16 * h },
            );
        }
        ButtonTone::Warn => {
            g.fill(surf, r, 8., PALETTE.warn, 0.16 + 0.08 * h + 0.08 * p);
            g.stroke(surf, r, 8., PALETTE.warn, 0.55 + 0.25 * h + 0.2 * f);
            g.text(surf, r, title, 4, CENTER, PALETTE.warn, 1.);
        }
        ButtonTone::Danger => {
            g.fill(surf, r, 8., PALETTE.err, 0.16 + 0.08 * h + 0.08 * p);
            g.stroke(surf, r, 8., PALETTE.err, 0.55 + 0.25 * h + 0.2 * f);
            g.text(surf, r, title, 4, CENTER, PALETTE.err, 1.);
        }
    }
}

pub(super) unsafe fn button(
    g: &mut Canvas,
    surf: &mut Surface<'_>,
    u: &mut Ui,
    id: Hit,
    r: Box2,
    title: &str,
    primary: bool,
) {
    let tone = if primary {
        ButtonTone::Primary
    } else if id == Hit::Button(1) {
        ButtonTone::Secondary
    } else {
        ButtonTone::Ghost
    };
    button_styled(g, surf, u, id, r, title, tone);
}
unsafe fn field_box(g: &mut Canvas, surf: &mut Surface<'_>, u: &mut Ui, k: Key, id: Hit, r: Box2) {
    let (h, p, f) = effects(u, id);
    let invalid = u.error.as_ref().is_some_and(|e| e.0 == k);
    g.fill(surf, r, 6., WHITE, 0.05 + 0.03 * h + 0.02 * f + 0.04 * p);
    g.stroke(
        surf,
        r,
        6.,
        if invalid { PALETTE.err } else { PALETTE.focus },
        if invalid { 0.9 } else { 0.14 + 0.14 * h + 0.52 * f },
    );
    if u.editing != Some(k) {
        g.text(
            surf,
            layout::edit_text(r),
            &u.value(k),
            0,
            LEFT,
            WHITE,
            1.,
        );
    }
}
pub(super) fn toggle(
    g: &Canvas,
    surf: &mut Surface<'_>,
    r: Box2,
    t: f32,
    (hover, press, focus): (f32, f32, f32),
) {
    g.fill(surf, r, 7., PALETTE.track, 1.);
    g.fill(surf, r, 7., PALETTE.focus, t);
    g.fill(surf, r, 7., WHITE, 0.18 * hover + 0.12 * press);
    let dot = area(r.x + 3. + 14. * t, r.y + 3., 8., 8.);
    g.fill(surf, dot, 4., WHITE, 1.);
    g.fill(surf, dot, 4., WIN, t);
    g.stroke(surf, r.inset(-2.), 9., PALETTE.focus, focus * 0.75);
}
// Signed distance is measured in physical pixels, negative inside the shape.
fn sdf_coverage(distance: f32) -> f32 {
    let t = (0.5 - distance).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

fn split_color(bg: u32, accent: u32, dx: f32, dy: f32, scale: f32) -> u32 {
    let t = sdf_coverage((scale - dx - dy) * std::f32::consts::FRAC_1_SQRT_2);
    let channel = |shift: u32| {
        let a = ((bg >> shift) & 255) as f32;
        let b = ((accent >> shift) & 255) as f32;
        (a + (b - a) * t).round() as u32
    };
    (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

fn ambient_color(dx: f32, dy: f32) -> u32 {
    const HUES: [u32; 6] = [0xc98588, 0xcbac78, 0x8eb69b, 0x73a3b7, 0x958abf, 0xc48ba9];
    // Signed perpendicular distances to the six radial dividers.
    let a = dy;
    let b = 0.5 * dy - 0.866_025_4 * dx;
    let c = -0.5 * dy - 0.866_025_4 * dx;
    let lines = [a, b, c, -a, -b, -c, a];
    let mut rgb = [0.; 3];
    let mut total = 0.;
    for (i, hue) in HUES.into_iter().enumerate() {
        let weight = sdf_coverage((-lines[i]).max(lines[i + 1]));
        total += weight;
        for (channel, shift) in rgb.iter_mut().zip([16, 8, 0]) {
            *channel += ((hue >> shift) & 255u32) as f32 * weight;
        }
    }
    rgb.into_iter().fold(0, |packed, v| (packed << 8) | (v / total).round() as u32)
}

fn theme_swatch(surf: &mut Surface<'_>, center: (f32, f32), scale: f32, opacity: f32, theme: Theme, ring: f32) {
    let (cx, cy) = (center.0 * scale, center.1 * scale);
    let radius = 9. * scale;
    let outer = 12. * scale;
    let (bg, accent) = if theme == Theme::Taskbar {
        let t = crate::render::taskbar_palette();
        (t.card, t.ac)
    } else {
        let (bg, _, _, accent) = theme.preset_colors();
        (bg, accent)
    };
    let extent = if ring > 0. { outer } else { radius } + 0.5;
    for y in (cy - extent).floor() as i32..(cy + extent).ceil() as i32 {
        for x in (cx - extent).floor() as i32..(cx + extent).ceil() as i32 {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let r = (dx * dx + dy * dy).sqrt();
            let disk = sdf_coverage(r - radius);
            let (rgb, alpha) = if disk > 0. {
                let color = if theme == Theme::Ambient {
                    ambient_color(dx, dy)
                } else {
                    split_color(bg, accent, dx, dy, scale)
                };
                (color, disk)
            } else {
                // Preserve the original one-physical-pixel selection stroke.
                (WHITE, ring * sdf_coverage((r - outer + 0.5).abs() - 0.5))
            };
            if alpha > 0. {
                let (x, y) = (x as f32, y as f32);
                let pixel = crate::render::rect(x, y, x + 1., y + 1.);
                surf.fill_rounded_rect(pixel, 0., rgb, opacity * alpha);
            }
        }
    }
}

pub(super) unsafe fn row_draw(
    g: &mut Canvas,
    surf: &mut Surface<'_>,
    u: &mut Ui,
    row: Row,
    label: Box2,
    r: Box2,
) {
    let k = row.key;
    let v = k.value(&u.draft);
    let dim = flag(k.dim(&u.draft));
    let dim = u.anim(Motion::Dim(k), dim, 30., dim);
    let parent = g.alpha;
    g.text(
        surf,
        label,
        row.label,
        0,
        LEFT,
        if u.error.as_ref().is_some_and(|e| e.0 == k) {
            PALETTE.err
        } else {
            PALETTE.fg
        },
        if u.error.as_ref().is_some_and(|e| e.0 == k) {
            1.
        } else {
            0.8 * (1. - 0.45 * dim)
        },
    );
    if let Some(note) = k.field_note(&u.draft) {
        g.text(surf, layout::field_note(label, r), note, 1, LEFT, PALETTE.label, 1.);
    }
    g.alpha *= 1. - 0.55 * dim;
    match row.kind {
        Text | Number => field_box(g, surf, u, k, Hit::Field(k), r),
        Color => {
            let c = layout::color_rects(r);
            let sw = c.swatch;
            let (h, _, f) = effects(u, Hit::Swatch(k));
            g.fill(surf, sw, 6., color(&v).unwrap_or(0), 1.);
            g.stroke(surf, sw, 6., WHITE, 0.14 + 0.2 * h + 0.2 * f);
            field_box(g, surf, u, k, Hit::Field(k), c.edit);
            let (rh, _, rf) = effects(u, Hit::ResetColor(k));
            g.stroke(surf, c.reset, 4., WHITE, 0.15 * rh + 0.4 * rf);
            g.text(
                surf,
                c.reset,
                "↺",
                0,
                CENTER,
                PALETTE.label,
                1.,
            );
        }
        Slider(min, max, _) => {
            let (h, p, f) = effects(u, Hit::Field(k));
            let val = v.parse::<f32>().unwrap_or(min);
            let slider = layout::slider_rects(r);
            let fraction = |n: f32| (n - min) / (max - min);
            let default = k.value(&u.defaults).parse::<f32>().unwrap_or(min);
            let radius = 4.5 + h.max(p);
            let knob = slider.knob(fraction(val), radius);
            let mut filled = slider.track;
            filled.w = knob.x + radius - filled.x;
            g.fill(surf, slider.track, 0., PALETTE.track, 1.);
            g.fill(surf, filled, 0., PALETTE.focus, 1.);
            g.fill(surf, slider.tick(fraction(default)), 0., PALETTE.label, 1.);
            g.stroke(surf, knob.inset(-1.), radius + 1., WIN, 0.85);
            g.fill(surf, knob, radius, PALETTE.knob, 1.);
            g.stroke(
                surf,
                slider.knob(fraction(val), 8.5),
                8.5,
                PALETTE.focus,
                (0.3 * h + 0.25 * p).max(f * 0.75),
            );
            let read = match k {
                DurationSec => format!("{val} ms"),
                ClipboardLimit => format!("{val} 条"),
                Alpha if val == 0. => "0 · 透明".into(),
                Alpha => format!("{}% ({val})", (val * 100. / 255.).round()),
                CardScale | IslandScale | MiniScale => format!("{}%", (val * 100.).round()),
                _ => v,
            };
            let (hover, press, focus) = effects(u, Hit::Readout(k));
            g.fill(surf, slider.readout, 5., WHITE, 0.06 * hover + 0.04 * press);
            g.stroke(surf, slider.readout, 5., PALETTE.focus, 0.65 * focus);
            if u.editing != Some(k) {
                g.text(
                    surf,
                    slider.readout,
                    &read,
                    6,
                    DWRITE_TEXT_ALIGNMENT_TRAILING,
                    if k == Alpha && val == 0. {
                        PALETTE.warn
                    } else {
                        PALETTE.fg
                    },
                    1.,
                );
            }
        }
        Switch => {
            if k == EnableQuota {
                let [(open, a), (refresh, b)] = layout::quota_actions(r);
                let enabled = u.quota_actions_enabled();
                let loading = enabled && crate::QUOTA.with(|slot|
                    slot.borrow().as_ref().is_some_and(|q| q.snapshot().loading));
                if !enabled { g.alpha *= 0.4; }
                button(g, surf, u, open, a, "打开额度配置", false);
                button(g, surf, u, refresh, b, if loading { "刷新中" } else { "立即刷新" }, false);
                g.alpha = parent;
            } else if k == EnableMail {
                let open_rect = layout::mail_action(r);
                let enabled = u.mail_actions_enabled();
                if !enabled { g.alpha *= 0.4; }
                button(g, surf, u, Hit::MailOpen, open_rect, "打开邮箱配置", false);
                g.alpha = parent;
            }
            let to = flag(v == "true");
            let t = u.tween(Motion::Value(k), to, 160., 0.);
            toggle(g, surf, layout::switch_rect(r), t, effects(u, Hit::Field(k)));
        }
        Segments => {
            let idx = v.parse::<usize>().unwrap_or(0);
            let boxes = layout::segments(k, r);
            let t = u
                .tween(Motion::Value(k), idx as f32, 180., 0.)
                .clamp(0., (boxes.len() - 1) as f32);
            for (i, (&seg, &name)) in boxes.iter().zip(k.segment_names()).enumerate() {
                let (h, p, f) = effects(u, Hit::Segment(k, i));
                if k == ThemeKey {
                    let center = (seg.x + seg.w * 0.5, seg.y + 9.);
                    let ring = if i == idx { 1. } else { 0.45 * h + 0.25 * p };
                    theme_swatch(surf, center, g.s, g.alpha, Theme::ALL[i], ring);
                    g.text(
                        surf,
                        area(seg.x, seg.y + 18., seg.w, 16.),
                        name,
                        1,
                        CENTER,
                        WHITE,
                        if i == idx { 1. } else { 0.65 + 0.3 * h },
                    );
                } else {
                    g.fill(surf, seg, 5., PALETTE.focus, 0.08 * h + 0.06 * p);
                    let font = if k == FontKey { 7 + i } else { 0 };
                    g.text(
                        surf,
                        seg,
                        name,
                        font,
                        CENTER,
                        WHITE,
                        if i == idx { 1. } else { 0.65 + h * 0.3 },
                    );
                    if k == FontKey && g.font_fallbacks[i] {
                        g.text(
                            surf,
                            area(seg.x + seg.w - 1., seg.y, 10., 16.),
                            "*",
                            1,
                            LEFT,
                            PALETTE.warn,
                            1.,
                        );
                    }
                }
                g.stroke(surf, seg, 5., PALETTE.focus, f * 0.65);
            }
            if k != ThemeKey {
                let lo = t.floor() as usize;
                let hi = (lo + 1).min(boxes.len() - 1);
                let b = boxes[lo].lerp(boxes[hi], t.fract());
                g.fill(
                    surf,
                    area(b.x, b.y + b.h - 2., b.w, 2.),
                    1.,
                    PALETTE.focus,
                    1.,
                );
            }
        }
    }
    let until = u.pulses.get(&k).copied();
    let active = until.is_some_and(|end| end > u.now);
    let pulse = u.anim(
        Motion::Pulse(k),
        flag(active),
        if active { 40. } else { 14. },
        0.,
    );
    if pulse > 0. {
        g.stroke(surf, r.inset(-2.), 8., WHITE, 0.30 * pulse);
    }
    g.alpha = parent;
}
