//! Dark-album settings palette and small state helpers shared by controls.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Palette {
    pub(super) bg: u32,
    pub(super) panel: u32,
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
    bg: 0x111112,
    panel: 0x161618,
    line: 0x232325,
    track: 0x333335,
    label: 0x777777,
    dim: 0x666666,
    fg: 0xEEEEEE,
    hi: 0xFFFFFF,
    knob: 0xE8E4DC,
    focus: 0xE8E4DC,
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
pub(super) unsafe fn button(
    g: &mut Canvas,
    surf: &mut Surface<'_>,
    u: &mut Ui,
    id: Hit,
    r: Box2,
    title: &str,
    primary: bool,
) {
    let (h, p, f) = effects(u, id);
    g.zoom(
        surf,
        1. - 0.03 * p,
        r.x + r.w / 2. + g.dx,
        r.y + r.h / 2. + g.dy,
    );
    let secondary = id == Hit::Button(1);
    let close = id == Hit::Close;
    g.fill(
        surf,
        r,
        8.,
        WHITE,
        if primary {
            0.92 + 0.08 * h
        } else {
            (if secondary { 0.05 } else { 0. }) + 0.06 * h + 0.10 * p
        },
    );
    if !primary && (!close || f > 0.) {
        g.stroke(
            surf,
            r,
            8.,
            WHITE,
            if close { 0.55 * f } else { 0.1 + 0.45 * f },
        );
    }
    g.text(
        surf,
        r,
        title,
        if close { 5 } else { 0 },
        CENTER,
        if primary { WIN } else { WHITE },
        if primary || secondary {
            1.
        } else {
            0.62 + 0.38 * h
        },
    );
    g.zoom(surf, 1., 0., 0.);
}
unsafe fn field_box(g: &mut Canvas, surf: &mut Surface<'_>, u: &mut Ui, k: Key, id: Hit, r: Box2) {
    let (h, p, f) = effects(u, id);
    let invalid = u.error.as_ref().is_some_and(|e| e.0 == k);
    g.fill(surf, r, 6., WHITE, 0.05 + 0.03 * h + 0.02 * f + 0.04 * p);
    g.stroke(
        surf,
        r,
        6.,
        WHITE,
        if invalid { 0.55 } else { 0.10 + 0.45 * f },
    );
    if u.editing != Some(k) {
        g.text(
            surf,
            area(r.x + 10., r.y, r.w - 20., r.h),
            &u.value(k),
            0,
            LEFT,
            WHITE,
            1.,
        );
    }
}
pub(super) fn toggle(g: &Canvas, surf: &mut Surface<'_>, r: Box2, t: f32, focus: f32) {
    g.fill(surf, r, 7., PALETTE.track, 1.);
    g.fill(surf, r, 7., PALETTE.knob, t);
    let dot = area(r.x + 3. + 14. * t, r.y + 3., 8., 8.);
    g.fill(surf, dot, 4., WHITE, 1.);
    g.fill(surf, dot, 4., WIN, t);
    g.stroke(surf, r.inset(-2.), 9., WHITE, focus * 0.55);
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
            0.62 * (1. - 0.45 * dim)
        },
    );
    g.alpha *= 1. - 0.55 * dim;
    match row.kind {
        Text | Number => field_box(g, surf, u, k, Hit::Field(k), r),
        Color => {
            let sw = area(r.x, r.y + 4., 22., 22.);
            let (h, _, f) = effects(u, Hit::Swatch(k));
            g.fill(surf, sw, 6., color(&v).unwrap_or(0), 1.);
            g.stroke(surf, sw, 6., WHITE, 0.14 + 0.2 * h + 0.2 * f);
            let edit = u.edit_rect(k);
            field_box(g, surf, u, k, Hit::Field(k), edit);
            g.text(
                surf,
                area(r.x + 136., r.y, 30., 30.),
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
            let track = (r.w - 90.).max(1.);
            let cy = r.y + r.h / 2.;
            let at = |n: f32| r.x + track * ((n - min) / (max - min)).clamp(0., 1.);
            let default = k.value(&u.defaults).parse::<f32>().unwrap_or(min);
            g.fill(surf, area(r.x, cy, track, 1.), 0., PALETTE.track, 1.);
            g.fill(surf, area(at(default), cy - 2., 1., 5.), 0., 0x444444, 1.);
            let radius = 4.5 + h.max(p);
            let cx = at(val);
            g.fill(
                surf,
                area(cx - radius, cy - radius, 2. * radius, 2. * radius),
                radius,
                PALETTE.knob,
                1.,
            );
            g.stroke(
                surf,
                area(cx - 8.5, cy - 8.5, 17., 17.),
                8.5,
                PALETTE.focus,
                (0.25 * p).max(f * 0.4),
            );
            let read = match k {
                DurationSec => format!("{val} ms"),
                Alpha if val == 0. => "0 · 无框".into(),
                Alpha => format!("{}% ({val})", (val * 100. / 255.).round()),
                UiScale | MiniScale => format!("{}%", (val * 100.).round()),
                _ => v,
            };
            if k == Alpha && val == 0. {
                g.text(
                    surf,
                    area(label.x, r.y + r.h + 6., r.x + r.w - label.x, 18.),
                    "外框与高光已隐藏，文字带轻阴影，仍可悬停和点击。",
                    1,
                    LEFT,
                    PALETTE.label,
                    1.,
                );
            }
            if u.editing != Some(k) {
                g.text(
                    surf,
                    u.edit_rect(k),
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
            let to = flag(v == "true");
            let t = u.tween(Motion::Value(k), to, 160., 0.);
            let (_, _, f) = effects(u, Hit::Field(k));
            toggle(
                g,
                surf,
                area(r.x + r.w - 28., r.y + (r.h - 14.) / 2., 28., 14.),
                t,
                f,
            );
        }
        Segments => {
            let idx = v.parse::<usize>().unwrap_or(0);
            let boxes = layout::segments(k, r);
            let t = u
                .tween(Motion::Value(k), idx as f32, 180., 0.)
                .clamp(0., (boxes.len() - 1) as f32);
            for (i, (&seg, &name)) in boxes.iter().zip(k.segment_names()).enumerate() {
                let (h, _, f) = effects(u, Hit::Segment(k, i));
                if k == ThemeKey {
                    let (bg, _, _, accent) = Theme::ALL[i].preset_colors();
                    let cx = seg.x + seg.w / 2.;
                    let dot = area(cx - 9., seg.y, 18., 18.);
                    g.fill(surf, dot, 9., bg, 1.);
                    if Theme::ALL[i] == Theme::Ambient {
                        let hues = [0xc98588, 0xcbac78, 0x8eb69b, 0x73a3b7, 0x958abf, 0xc48ba9];
                        for y in 0..18 {
                            for x in 0..18 {
                                let dx = x as f32 - 8.5;
                                let dy = y as f32 - 8.5;
                                if dx * dx + dy * dy <= 81. {
                                    let angle = dy.atan2(dx).rem_euclid(std::f32::consts::TAU) * 6.
                                        / std::f32::consts::TAU;
                                    g.fill(
                                        surf,
                                        area(dot.x + x as f32, dot.y + y as f32, 1., 1.),
                                        0.,
                                        hues[angle as usize % 6],
                                        1.,
                                    );
                                }
                            }
                        }
                    } else {
                        for line in 0..18 {
                            let dy = line as f32 + 0.5 - 9.;
                            let dx = (81. - dy * dy).sqrt();
                            let start = (-dy + 1.).clamp(-dx, dx);
                            g.fill(
                                surf,
                                area(cx + start, seg.y + line as f32, dx - start, 1.),
                                0.,
                                accent,
                                1.,
                            );
                        }
                    }
                    g.stroke(
                        surf,
                        dot.inset(-3.),
                        12.,
                        WHITE,
                        if i == idx { 0.86 } else { h * 0.4 },
                    );
                    g.text(
                        surf,
                        area(seg.x, seg.y + 18., seg.w, 16.),
                        name,
                        1,
                        CENTER,
                        WHITE,
                        if i == idx { 1. } else { 0.55 },
                    );
                } else {
                    let font = if k == FontKey { 7 + i } else { 0 };
                    g.text(
                        surf,
                        seg,
                        name,
                        font,
                        CENTER,
                        WHITE,
                        if i == idx { 1. } else { 0.55 + h * 0.4 },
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
                g.stroke(surf, seg, 3., WHITE, f * 0.5);
            }
            if k != ThemeKey {
                let lo = t.floor() as usize;
                let hi = (lo + 1).min(boxes.len() - 1);
                let b = boxes[lo].lerp(boxes[hi], t.fract());
                g.fill(
                    surf,
                    area(b.x, b.y + b.h - 1., b.w, 1.),
                    0.,
                    PALETTE.knob,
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

pub(super) fn contrast(a: u32, b: u32) -> f32 {
    fn luminance(c: u32) -> f32 {
        let linear = |shift: u32| {
            let v = ((c >> shift) & 255) as f32 / 255.;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0)
    }
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

impl Ui {
    pub(super) fn targets(&self) -> Vec<(Hit, Box2)> {
        let mut out = Vec::new();
        for id in (0..self.page_count()).map(Hit::Nav).chain([
            Hit::Advanced,
            Hit::Close,
            Hit::PreviewCollapse,
        ]) {
            out.push((id, self.chrome(id)));
        }
        if !self.preview_collapsed {
            for i in 0..3 {
                out.push((Hit::Stage(i), self.chrome(Hit::Stage(i))));
            }
        }
        for (row, _, r) in self.rows(self.page) {
            let k = row.key;
            // Dock-page dimming shows relevance, not a disabled editing target.
            if row.page != Dock.row().page && k.dim(&self.draft) {
                continue;
            }
            match row.kind {
                Color => {
                    out.push((Hit::Swatch(k), area(r.x, r.y, 22., 30.)));
                    out.push((Hit::Field(k), self.edit_rect(k)));
                    out.push((Hit::ResetColor(k), area(r.x + 136., r.y, 30., 30.)));
                }
                Segments => out.extend(
                    layout::segments(k, r)
                        .into_iter()
                        .enumerate()
                        .map(|(i, b)| (Hit::Segment(k, i), b)),
                ),
                Slider(..) => {
                    out.push((Hit::Field(k), area(r.x, r.y, r.w - 90., 30.)));
                    out.push((Hit::Readout(k), self.edit_rect(k)));
                }
                _ => out.push((Hit::Field(k), r)),
            }
        }
        for id in [
            Hit::Button(0),
            Hit::Status,
            Hit::Button(3),
            Hit::Button(1),
            Hit::Button(2),
        ] {
            out.push((id, self.chrome(id)));
        }
        if self.popup_open {
            for i in 0..6 {
                out.push((Hit::Preset(i), self.token_rect(i)));
            }
        }
        out
    }
    pub(super) fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.targets()
            .into_iter()
            .rev()
            .find(|(id, r)| {
                r.at(x, y)
                    && (!matches!(
                        id,
                        Hit::Segment(..)
                            | Hit::Readout(_)
                            | Hit::Field(_)
                            | Hit::Swatch(_)
                            | Hit::ResetColor(_)
                            | Hit::Preset(_)
                    ) || self.viewport().at(x, y))
            })
            .map(|(id, _)| id)
    }
}
