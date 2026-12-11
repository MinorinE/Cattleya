use super::animation::Animation;
use super::layout::{
    buttons, canvas_size, card_rect, expanded_size, favorite_rect, geometry, island_width, lerp,
    mini_scale_ratio, scaled_size, smooth, ControlButton, Geometry,
};
use super::surface::{lerp_rgb, rect, RectF, Surface};
use super::text::{rasterize_layout, rasterize_text, Fonts};
use super::theme::ThemePalette;
use super::{mini, portrait, Cache, TitleMask};
use crate::config::{CardStyle, Config, DockMode};
use crate::smtc::{MediaSnapshot, Order};
use windows::core::Result;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::DirectWrite::{DWRITE_LINE_METRICS, DWRITE_TEXT_METRICS, IDWriteFactory2};

pub(super) const CONTROL_ORDER: [ControlButton; 4] = [
    ControlButton::Order, ControlButton::Previous, ControlButton::PlayPause, ControlButton::Next,
];

pub(super) fn horizontal_progress_bounds(c: &Config, size: SIZE, s: f32) -> (f32, f32) {
    let (w, h) = (size.cx as f32, size.cy as f32);
    let left = 98.0 * s;
    let right = w - 12.0 * s;
    let rad = (c.corner_radius * s).min(w.min(h) * 0.5);
    let dy = 7.0 * s;
    let inset = (rad - (rad * rad - (rad - dy).max(0.0).powi(2)).max(0.0).sqrt()).max(0.0);
    let bar_right = right.min(w - inset - 4.0 * s);
    let bar_left = left.max(inset + 4.0 * s);
    (bar_left, bar_right)
}

pub(super) fn horizontal_controls_dynamic(c: &Config, size: SIZE, s: f32) -> bool {
    if !c.spectrum_enabled {
        return false;
    }
    let spectrum_right = (98.0 + 11.0 * 6.0 + 3.0) * s;
    buttons(size, s).any(|(_, (_, area))| area.left < spectrum_right + 1.0)
}

impl Cache {
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn draw(
        &mut self,
        surf: &mut Surface<'_>,
        c: &Config,
        tokens: &ThemePalette,
        media: Option<&MediaSnapshot>,
        fonts: &Fonts,
        s: f32,
        a: &Animation,
        m: f32,
        write: &IDWriteFactory2,
        origin: Option<(f32, f32)>,
    ) -> Result<()> {
        self.draw_inner(surf, c, tokens, media, fonts, s, a, m, write, origin, true, true, true)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn draw_inner(
        &mut self,
        surf: &mut Surface<'_>,
        c: &Config,
        tokens: &ThemePalette,
        media: Option<&MediaSnapshot>,
        fonts: &Fonts,
        s: f32,
        a: &Animation,
        m: f32,
        write: &IDWriteFactory2,
        origin: Option<(f32, f32)>,
        include_dynamic: bool,
        include_controls: bool,
        apply_mask: bool,
    ) -> Result<()> {
        let (ox, oy) = origin.unwrap_or_default();
        if origin.is_none() {
            surf.clear();
        }
        surf.set_opacity(1.0);
        surf.set_transform(1.0, ox, oy);
        let g = geometry(c, m);
        let island = matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop);
        let island_top = c.dock_mode == DockMode::IslandTop;
        let radius = g.r_bottom * s;
        let card = card_rect(c, m, s);
        let plate = rect(
            card.left as f32,
            card.top as f32,
            card.right as f32,
            card.bottom as f32,
        );
        let bounds = rect(plate.left + ox, plate.top + oy, plate.right + ox, plate.bottom + oy);
        surf.set_clip(bounds);
        let ac = a.layers.map_or_else(|| 1.0 - smooth(m / 0.30), |l| l.mini);
        let ae = a.layers.map_or_else(|| smooth((m - 0.60) / 0.40), |l| l.info);
        let portrait = c.card_style == CardStyle::Portrait;
        let title_h = ((if portrait { portrait::TITLE_SIZE } else { c.title_size }) * 1.4).ceil() * s;
        let title = media.map_or("Cattleya", |m| m.title.as_str());
        let pill_w = island_width(c);
        let title_w = (pill_w - 80.0).max(60.0) * s;
        if island
            && ac > 0.001
            && !self
                .island_title
                .as_ref()
                .is_some_and(|(old, old_h, old_w, _)| old == title && *old_h == title_h && *old_w == title_w)
        {
            let mask = rasterize_text(write, title, &fonts.title, title_w, title_h)?;
            self.island_title = Some((title.to_owned(), title_h, title_w, mask));
        }

        let transparent = c.bg_alpha == 0;
        let mini_scale = s * mini_scale_ratio(c);
        let mini_plate = (c.dock_mode.is_mini() && m < 1.0).then(|| mini::Shape::new(c, bounds, mini_scale));
        if let Some(shape) = &mini_plate {
            shape.plate(surf, c, tokens, radius, m);
        } else {
            let stroke_width = if portrait { s } else { 1.0 };
            surf.draw_card_plate(plate, (g.r_top * s, radius), c.bg_alpha, tokens, stroke_width);
        }

        let slot = geometry(c, if c.dock_mode.is_mini() { 1.0 } else { m.max(0.60) });
        let folded = card_rect(c, 0.0, s);
        let folded_bounds = rect(folded.left as f32, folded.top as f32, folded.right as f32, folded.bottom as f32);
        let mini_cover = mini_plate.as_ref().map(|_| mini::Shape::new(c, folded_bounds, mini_scale));
        let mini_details = mini_plate.as_ref().map(|_| mini::Shape::new(c,
            rect(folded_bounds.left + ox, folded_bounds.top + oy, folded_bounds.right + ox, folded_bounds.bottom + oy), mini_scale));
        let island_anchor = self.draw_cover_slot(surf, c, tokens, fonts, s, a, m, (ox, oy), &slot, mini_cover.as_ref(), pill_w);

        surf.set_transform(1.0, ox, oy);
        if ac > 0.001 {
            if let Some((shape, frame)) = mini_details.as_ref().zip(a.mini) {
                shape.details(surf, c, tokens, frame, ac);
            } else if island {
                self.draw_folded_island(surf, c, tokens, media.is_some(), s, a, ac, plate, pill_w, island_anchor);
            }
        }
        let result = if ae > 0.001 {
            let content = if c.dock_mode.is_mini() { &slot } else { &g };
            let transform = (content.k, ox + content.ox * s, oy + content.oy * s);
            surf.set_transform(transform.0, transform.1, transform.2);
            surf.set_opacity(ae);
            match c.card_style {
                CardStyle::Horizontal => self.draw_horizontal(
                    surf,
                    c,
                    tokens,
                    media,
                    fonts,
                    scaled_size(expanded_size(c), s),
                    s,
                    a,
                    write,
                    transform,
                    include_dynamic,
                    include_controls,
                ),
                CardStyle::Portrait => self.draw_portrait(
                    surf,
                    c,
                    tokens,
                    media,
                    fonts,
                    s,
                    a,
                    write,
                    transform,
                    include_dynamic,
                ),
            }
        } else {
            Ok(())
        };
        surf.reset_transform();
        surf.set_opacity(1.0);
        if let Some(shape) = &mini_plate {
            if !transparent {
                shape.outline(surf, tokens, radius, m);
            }
        } else if apply_mask && (ae > 0.001 || self.fade.is_some()) {
            surf.mask_card_corners(bounds, radius, island_top);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_cover_slot(
        &self, surf: &mut Surface<'_>, c: &Config, tokens: &ThemePalette, fonts: &Fonts,
        s: f32, a: &Animation, m: f32, (ox, oy): (f32, f32), slot: &Geometry,
        mini_cover: Option<&mini::Shape>, pill_w: f32,
    ) -> (f32, f32, f32) {
        let portrait = c.card_style == CardStyle::Portrait;
        let island_top = c.dock_mode == DockMode::IslandTop;
        let (lw, lh) = canvas_size(c);
        let expanded_cover = match c.card_style {
            CardStyle::Horizontal => 72.0,
            CardStyle::Portrait => portrait::COVER_SIZE,
        };
        let expanded_radius = match c.card_style {
            CardStyle::Horizontal => (slot.r_bottom - 12.0 * slot.k).min(12.0 * slot.k).max(2.0),
            CardStyle::Portrait => portrait::COVER_RADIUS * slot.k,
        };
        let (x0, y0, d0, r0) = if let Some(shape) = mini_cover {
            let (tile, r) = shape.cover();
            (tile.left / s, tile.top / s, (tile.right - tile.left) / s, r / s)
        } else {
            match c.dock_mode {
                DockMode::Island => (4.0, lh - 32.0, 28.0, 14.0),
                DockMode::IslandTop => ((lw - pill_w) * 0.5 + 4.0, 4.0, 28.0, 14.0),
                _ => (8.0, (lh - 40.0) * 0.5, 40.0, 10.0),
            }
        };
        let q = if c.dock_mode.is_mini() { m } else { (m / 0.60).clamp(0.0, 1.0) };
        let cover_px = |v: f32| {
            let px = v * s;
            if island_top || portrait || mini_cover.is_some() { px } else { px.round() }
        };
        let pad = cover_px(lerp(x0, slot.ox + 12.0 * slot.k, q));
        let top = cover_px(lerp(y0, slot.oy + 12.0 * slot.k, q));
        let side = cover_px(lerp(d0, expanded_cover * slot.k, q));
        let r = (lerp(r0, expanded_radius, q) * s).min(side * 0.5);
        let tile = rect(pad, top, pad + side, top + side);
        let stroke_width = if portrait { s * slot.k } else { 1.0 };
        let cover_line_alpha = (tokens.ln.alpha * 0.85).clamp(0.05, 0.12);
        let rotation = mini_cover.zip(a.mini)
            .map_or(0.0, |(shape, frame)| shape.cover_angle(frame, m));
        if let Some(cover) = &self.cover {
            if let Some(fade) = &self.fade {
                fade.draw(surf, cover, tile, r, rotation);
            } else if rotation != 0.0 {
                surf.blit_cover_layer(cover, tile, r, 1.0, rotation, 0.0, 1.0, 1.0);
            } else {
                surf.blit_cover(cover, tile, r, 1.0);
            }
            let cover_stroke = if mini_cover.is_some() { q } else { 1.0 };
            surf.stroke_rounded_rect_width(tile, r, tokens.ln.rgb, cover_line_alpha * cover_stroke, stroke_width);
        } else {
            surf.fill_rounded_rect(tile, r, tokens.fg, 0.05);
            if portrait && mini_cover.is_none() {
                surf.stroke_rounded_rect_width(tile, r, tokens.ln.rgb, cover_line_alpha, stroke_width);
            }
            let z = (side / (72.0 * s)).min(1.0);
            let span = side / z;
            let shift = (span - 72.0 * s) * 0.5;
            surf.set_transform(z, ox + pad, oy + top);
            surf.draw_mask(
                &fonts.note_mask,
                shift,
                shift,
                rect(0.0, 0.0, span, span),
                tokens.mut_fg,
                0.55,
            );
        }
        (x0 - 4.0, pad + side - (x0 + d0) * s, top + side * 0.5)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_folded_island(
        &self, surf: &mut Surface<'_>, c: &Config, tokens: &ThemePalette, has_media: bool,
        s: f32, a: &Animation, ac: f32, plate: RectF, pill_w: f32,
        (folded_left, dx, cy): (f32, f32, f32),
    ) {
        let portrait = c.card_style == CardStyle::Portrait;
        if let Some((_, title_h, title_w, mask)) = &self.island_title {
            let tx = (folded_left + 44.0) * s + dx;
            let ty = cy - *title_h * 0.5;
            let right = tx + *title_w;
            let right = if portrait { right.min(plate.right - 8.0 * s) } else { right };
            surf.draw_card_mask(
                mask,
                tx,
                ty,
                rect(tx, ty, right, ty + *title_h),
                tokens.fg,
                ac * a.text_alpha,
                c.bg_alpha == 0,
            );
        }
        if has_media {
            let cx = (folded_left + pill_w - 18.0) * s + dx;
            // The folded indicators can reach the plate edge as the portrait cover grows.
            let ac = if portrait {
                ac * smooth((plate.right - cx - 8.0 * s) / (8.0 * s))
            } else {
                ac
            };
            let dot = a.dot.value;
            if c.spectrum_enabled {
                for (j, bands) in a.bands.chunks_exact(3).enumerate() {
                    let height = 2.0 + (bands.iter().map(|b| b.value).fold(2.0, f32::max) - 2.0) * 0.6;
                    let x = (cx + (4.0 * j as f32 - 7.0) * s).round();
                    surf.fill_rounded_rect(
                        rect(x, (cy - height * s * 0.5).round(), x + (2.0 * s).round(), (cy + height * s * 0.5).round()),
                        s,
                        tokens.ac,
                        0.62 * ac * dot,
                    );
                }
                surf.fill_circle(cx, cy, 2.0 * s, tokens.mut_fg, 0.45 * (1.0 - dot) * ac);
            } else {
                surf.fill_circle(cx, cy, 4.0 * s, tokens.ac, 0.14 * dot * ac);
                let rgb = lerp_rgb(tokens.mut_fg, tokens.ac, dot);
                surf.fill_circle(cx, cy, 2.0 * s, rgb, lerp(0.45, 0.95, dot) * ac);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_horizontal(
        &mut self,
        surf: &mut Surface<'_>,
        c: &Config,
        tokens: &ThemePalette,
        media: Option<&MediaSnapshot>,
        fonts: &Fonts,
        size: SIZE,
        s: f32,
        a: &Animation,
        write: &IDWriteFactory2,
        transform: (f32, f32, f32),
        include_dynamic: bool,
        include_controls: bool,
    ) -> Result<()> {
        let (w, h) = (size.cx as f32, size.cy as f32);
        let left = 98.0 * s;
        let right = w - 12.0 * s;
        let artist_bottom = h - 46.0 * s;
        let artist_h = (c.artist_size * 1.5).ceil() * s;
        let artist_top = artist_bottom - artist_h;
        let title_h = (c.title_size * 1.4).ceil() * s;
        let title_top = artist_top - s - title_h;
        let favorite = favorite_rect(size, s);
        let title_right = favorite.map_or(right, |area| area.left - 2.0 * s);
        let room = title_right - left - if media.is_some() { 14.0 * s } else { 0.0 };
        let title = media.map_or("Cattleya", |m| m.title.as_str());

        if room <= 0.0 {
            self.title = None;
        } else if !self
            .title
            .as_ref()
            .is_some_and(|t| !t.portrait && t.text == title && t.room == room && t.height == title_h)
        {
            let text: Vec<_> = title.encode_utf16().collect();
            let layout = write.CreateTextLayout(&text, &fonts.title, room, title_h)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            let mut lines = [DWRITE_LINE_METRICS::default()];
            let mut count = 0;
            let dot_offset = if layout.GetLineMetrics(Some(&mut lines), &mut count).is_ok() && count == 1 {
                metrics.top + lines[0].baseline - 0.37 * c.title_size * s
            } else {
                title_h * 0.5
            };
            let mask = rasterize_layout(write, &layout, room, title_h)?;
            self.title = Some(TitleMask {
                portrait: false,
                text: title.to_owned(),
                room,
                height: title_h,
                mask,
                width: metrics.widthIncludingTrailingWhitespace.min(room),
                dot_offset,
            });
        }
        let artist_w = (right - left).max(0.0);
        if artist_w > 0.0 && artist_h > 0.0 {
            self.ensure_artist_for(write, media, &fonts.artist, artist_w, artist_h)?;
            if let Some(a_mask) = &self.artist {
                surf.draw_card_mask(
                    &a_mask.mask,
                    left,
                    artist_top,
                    rect(left, artist_top, right, artist_bottom),
                    tokens.mut_fg,
                    a.text_alpha,
                    c.bg_alpha == 0,
                );
            }
        }
        if let Some(title) = &self.title {
            surf.draw_card_mask(
                &title.mask,
                left,
                title_top,
                rect(left, title_top, left + room, title_top + title_h),
                tokens.fg,
                a.text_alpha,
                c.bg_alpha == 0,
            );
            if media.is_some() {
                let px = left + title.width + 10.0 * s;
                let py = title_top + title.dot_offset;
                let k = a.dot.value;
                surf.fill_circle(px, py, 4.0 * s, tokens.ac, 0.14 * k);
                let rgb = lerp_rgb(tokens.mut_fg, tokens.ac, k);
                surf.fill_circle(px, py, 2.0 * s, rgb, lerp(0.45, 0.95, k));
            }
        }
        // SMTC exposes neither the favorite state nor a command to change it.
        if let Some(area) = favorite {
            surf.draw_card_mask(
                &fonts.favorite_mask,
                area.left,
                area.top,
                area,
                tokens.ac,
                if media.is_some() { 0.62 } else { 0.22 },
                c.bg_alpha == 0,
            );
        }
        if include_dynamic {
            draw_horizontal_dynamic(surf, c, tokens, media, fonts, size, s, a, transform, false);
        }
        if include_controls {
            draw_controls(surf, tokens, media, fonts, s, a, transform, buttons(size, s), c.bg_alpha == 0);
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_horizontal_dynamic(
    surf: &mut Surface<'_>,
    c: &Config,
    tokens: &ThemePalette,
    media: Option<&MediaSnapshot>,
    fonts: &Fonts,
    size: SIZE,
    s: f32,
    a: &Animation,
    transform: (f32, f32, f32),
    include_controls: bool,
) {
    let h = size.cy as f32;
    let left = 98.0 * s;
    if c.spectrum_enabled {
        for (i, band) in a.bands.iter().enumerate() {
            let x = left + i as f32 * 6.0 * s;
            surf.fill_rounded_rect(
                rect(x, h - (12.0 + band.value) * s, x + 3.0 * s, h - 12.0 * s),
                1.5 * s,
                tokens.ac,
                0.50,
            );
        }
    }
    let (bar_left, bar_right) = horizontal_progress_bounds(c, size, s);
    if bar_right > bar_left && a.bar.value > 0.0 {
        surf.fill_rounded_rect(
            rect(bar_left, h - 8.0 * s, bar_right, h - 6.0 * s),
            s,
            tokens.ac,
            0.10 * a.bar.value,
        );
        let played = (bar_right - bar_left) * a.progress;
        if played.round() > 0.0 {
            surf.fill_rounded_rect(
                rect(bar_left, h - 8.0 * s, (bar_left + played.max(2.0 * s)).min(bar_right), h - 6.0 * s),
                s,
                tokens.ac,
                0.82 * a.bar.value,
            );
        }
    }
    if include_controls {
        draw_controls(surf, tokens, media, fonts, s, a, transform, buttons(size, s), c.bg_alpha == 0);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_controls(
    surf: &mut Surface<'_>,
    tokens: &ThemePalette,
    media: Option<&MediaSnapshot>,
    fonts: &Fonts,
    s: f32,
    a: &Animation,
    (k, ox, oy): (f32, f32, f32),
    buttons: impl Iterator<Item = (usize, (ControlButton, RectF))>,
    shadow: bool,
) {
    if let Some(layers) = a.layers { surf.set_opacity(layers.controls); }
    for (i, (button, area)) in buttons {
        let hv = a.hover[i].value;
        let down = a.press[i].value;
        let scale = 1.0 - 0.06 * down;
        let cx = (area.left + area.right) * 0.5;
        let cy = (area.top + area.bottom) * 0.5;
        surf.set_transform(
            k * scale,
            ox + k * cx * (1.0 - scale),
            oy + k * cy * (1.0 - scale),
        );
        if media.is_some() {
            surf.fill_rounded_rect(area, 8.0 * s, tokens.fg, 0.06 * hv + 0.04 * down);
        }
        let (mask, alpha) = match button {
            ControlButton::Order => {
                let mix = a.order_mix.value.clamp(0.0, 1.0);
                let enabled = media.is_some_and(|m| m.order.next().is_some());
                for (mode, weight) in [(a.previous_order, 1.0 - mix), (a.order, mix)] {
                    if weight <= 0.0 { continue; }
                    let index = match mode { Some(Order::Track) => 1, Some(Order::Shuffle) => 2, _ => 0 };
                    let (color, alpha) = if !enabled {
                        (tokens.ac, 0.22)
                    } else if mode == Some(Order::Sequential) {
                        (lerp_rgb(tokens.mut_fg, tokens.ac, hv), 0.45 + 0.55 * hv)
                    } else {
                        (tokens.ac, 0.62 + 0.38 * hv)
                    };
                    let z = scale * (0.92 + 0.08 * weight);
                    surf.set_transform(k * z, ox + k * cx * (1.0 - z),
                        oy + k * cy * (1.0 - z));
                    surf.draw_card_mask(&fonts.order_masks[index], area.left, area.top, area, color, alpha * weight, shadow);
                }
                continue;
            }
            ControlButton::Previous => (&fonts.prev_mask, 0.62 * (1.0 + 0.6 * hv)),
            ControlButton::Next => (&fonts.next_mask, 0.62 * (1.0 + 0.6 * hv)),
            ControlButton::PlayPause => (
                if a.playing {
                    &fonts.pause_mask
                } else {
                    &fonts.play_mask
                },
                a.glyph.value,
            ),
        };
        surf.draw_card_mask(
            mask,
            area.left,
            area.top,
            area,
            tokens.ac,
            if media.is_none() { 0.22 } else { alpha },
            shadow,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{buttons, ControlButton::*, SIZE};

    #[test]
    fn hiding_order_keeps_playback_animation_indices() {
        let indexed = |width| buttons(SIZE { cx: width, cy: 96 }, 1.0).map(|(i, (button, _))| (i, button));
        assert!(indexed(400).eq([(0, Order), (1, Previous), (2, PlayPause), (3, Next)]));
        assert!(indexed(280).eq([(1, Previous), (2, PlayPause), (3, Next)]));
    }
}
