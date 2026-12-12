use super::animation::{ActiveModule, Animation};
use super::layout::{
    buttons, card_rect, card_rect_at, content_rect, corner_inset, cover_radius, expanded_size,
    favorite_rect, geometry_at, island_scale_ratio, island_width, lerp, mini_scale_ratio,
    module_tabs, progress_track, scaled_size, smooth, ControlButton, Geometry, COVER_INSET,
    ISLAND_COVER, ISLAND_INSET, ISLAND_TEXT_GAP,
};
use super::surface::{lerp_rgb, rect, RectF, Surface};
use super::text::{rasterize_layout, Fonts};
use super::theme::ThemePalette;
use super::{mini, portrait, Cache, GlyphMask, TitleMask};
use crate::config::{CardStyle, Config, DockMode};
use crate::smtc::{MediaSnapshot, Order};
use windows::core::Result;
use windows::Win32::Foundation::{RECT, SIZE};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_LINE_METRICS, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE,
    IDWriteFactory2, IDWriteTextFormat,
};

pub(super) const CONTROL_ORDER: [ControlButton; 4] = [
    ControlButton::Order, ControlButton::Previous, ControlButton::PlayPause, ControlButton::Next,
];

// Keep the meter inside the curved end of the folded pill.
const METER_INSET: f32 = 17.0;

fn island_text_inset(has_media: bool) -> f32 {
    if has_media { METER_INSET + 7.0 + 8.0 } else { 12.0 }
}

unsafe fn island_line(
    cached: &mut Option<(String, f32, f32, GlyphMask)>,
    write: &IDWriteFactory2, format: &IDWriteTextFormat, text: &str, width: f32, em: f32,
) -> Result<()> {
    let height = 1.30 * em;
    if cached.as_ref().is_some_and(|(old, h, w, _)| old == text && *h == height && *w == width) {
        return Ok(());
    }
    let units: Vec<_> = text.encode_utf16().collect();
    let layout = write.CreateTextLayout(&units, format, width, height)?;
    if !units.is_empty() {
        layout.SetFontSize(em, DWRITE_TEXT_RANGE { startPosition: 0, length: units.len() as u32 })?;
    }
    let mask = rasterize_layout(write, &layout, width, height)?;
    *cached = Some((text.to_owned(), height, width, mask));
    Ok(())
}

pub(super) fn horizontal_progress_bounds(c: &Config, size: SIZE, s: f32) -> (f32, f32) {
    let (w, h) = (size.cx as f32, size.cy as f32);
    let left = 98.0 * s;
    let right = w - 12.0 * s;
    let rad = (c.corner_radius * s).min(w.min(h) * 0.5);
    let dy = 7.0 * s;
    let inset = corner_inset(rad, dy);
    let bar_right = right.min(w - inset - 4.0 * s);
    let bar_left = left.max(inset + 4.0 * s);
    (bar_left, bar_right)
}

pub(super) fn horizontal_controls_dynamic(c: &Config, size: SIZE, s: f32) -> bool {
    if !c.spectrum_enabled {
        return false;
    }
    let spectrum_right = (98.0 + 11.0 * 6.0 + 3.0) * s;
    buttons(size, s, c.corner_radius).any(|(_, (_, area))| area.left < spectrum_right + 1.0)
}

// No placeholder records: reveal neutral row shapes as the shared plate grows.
fn draw_skeleton(surf: &mut Surface<'_>, body: RectF, tokens: &ThemePalette, module: ActiveModule, s: f32) {
    let todo = module == ActiveModule::Todo;
    let pitch = (if todo { 36.0 } else { 46.0 }) * s;
    let left = body.left + 18.0 * s;
    let line = left + (if todo { 24.0 } else { 34.0 }) * s;
    let width = body.right - 18.0 * s - line;
    if width <= 0.0 { return; }
    for (i, fraction) in [0.72, 0.51, 0.84, 0.64, 0.43, 0.76, 0.55, 0.70].into_iter().enumerate() {
        let cy = body.top + 8.0 * s + (i as f32 + 0.5) * pitch;
        let reveal = smooth((body.bottom - cy - 7.0 * s) / (pitch * 0.5));
        if reveal == 0.0 { break; }
        if todo {
            let ring = rect(left, cy - 6.0 * s, left + 12.0 * s, cy + 6.0 * s);
            surf.stroke_rounded_rect_width(ring, 6.0 * s, tokens.ac, 0.38 * reveal, s);
        } else {
            let tile = rect(left, cy - 13.0 * s, left + 23.0 * s, cy + 13.0 * s);
            surf.fill_rounded_rect(tile, 5.0 * s, tokens.ac, 0.12 * reveal);
            let meta = rect(line, cy + 4.0 * s, line + width * 0.30, cy + 8.0 * s);
            surf.fill_rounded_rect(meta, 2.0 * s, tokens.mut_fg, 0.14 * reveal);
        }
        let y = if todo { cy } else { cy - 5.0 * s };
        let bar = rect(line, y - 3.0 * s, line + width * fraction, y + 3.0 * s);
        surf.fill_rounded_rect(bar, 3.0 * s, tokens.fg, 0.13 * reveal);
    }
}

impl Cache {
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_module_tabs(
        &mut self, surf: &mut Surface<'_>, c: &Config, tokens: &ThemePalette, fonts: &Fonts,
        write: &IDWriteFactory2, card: RECT, s: f32, active: ActiveModule,
    ) -> Result<()> {
        // Masks are fixed at the current font/DPI, not re-laid out as the card grows.
        let (w, h) = (48.0 * s, 20.0 * s);
        for (module, area) in module_tabs(c, card, s) {
            let (index, label) = match module {
                ActiveModule::Music => (0, "音乐"),
                ActiveModule::Todo => (1, "待办"),
                ActiveModule::Clipboard => (2, "剪贴板"),
            };
            let slot = &mut self.module_labels[index];
            let mask = if let Some(mask) = slot {
                mask
            } else {
                let units: Vec<_> = label.encode_utf16().collect();
                let layout = write.CreateTextLayout(&units, &fonts.title, w, h)?;
                layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                layout.SetFontSize(11.0 * s, DWRITE_TEXT_RANGE { startPosition: 0, length: units.len() as u32 })?;
                slot.insert(rasterize_layout(write, &layout, w, h)?)
            };
            let selected = module == active;
            if selected {
                surf.fill_rounded_rect(area, (area.bottom - area.top) * 0.5, tokens.ac, 0.14);
            }
            let x = (area.left + area.right - w) * 0.5;
            let y = (area.top + area.bottom - h) * 0.5;
            let color = if selected { tokens.fg } else { tokens.mut_fg };
            surf.draw_card_mask(mask, x, y, area, color, if selected { 1.0 } else { 0.84 }, c.bg_alpha == 0);
        }
        Ok(())
    }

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
    ) -> Result<()> {
        self.draw_inner(surf, c, tokens, media, fonts, s, a, m, write, true, true, true)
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
        include_dynamic: bool,
        include_controls: bool,
        apply_mask: bool,
    ) -> Result<()> {
        surf.clear();
        surf.set_opacity(1.0);
        surf.reset_transform();
        let g = geometry_at(c, m, a.deep_t, s);
        let island = matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop);
        let island_top = c.dock_mode == DockMode::IslandTop;
        let strip = c.dock_mode == DockMode::Strip;
        let card = card_rect_at(c, m, a.deep_t, s);
        let plate = rect(
            card.left as f32,
            card.top as f32,
            card.right as f32,
            card.bottom as f32,
        );
        surf.set_clip(plate);
        if strip && m == 0.0 {
            let r = (plate.bottom - plate.top) * 0.5;
            surf.draw_card_plate(plate, (r, r), c.bg_alpha, tokens, 1.0);
            mini::draw_strip(surf, plate, tokens, a.progress, 1.0);
            surf.reset_transform();
            return Ok(());
        }
        let radius = g.r_bottom * s;
        let ac = a.layers.map_or_else(|| 1.0 - smooth(m / 0.30), |l| l.mini);
        let ae = a.layers.map_or_else(|| smooth((m - 0.60) / 0.40), |l| l.info);
        let portrait = c.card_style == CardStyle::Portrait;
        let island_s = s * island_scale_ratio(c, s);
        if island && ac > 0.001 {
            let title = media.map_or("Cattleya", |m| m.title.as_str());
            let artist = media.map(|m| m.artist.as_str()).filter(|name| !name.trim().is_empty());
            let left = ISLAND_INSET + ISLAND_COVER + ISLAND_TEXT_GAP;
            let room = island_width(c) - left - island_text_inset(media.is_some());
            let width = (room * island_s).max(1.0);
            let title_size = if portrait { portrait::TITLE_SIZE } else { c.title_size };
            let em = title_size.clamp(12.0, if artist.is_some() { 13.0 } else { 16.0 });
            island_line(&mut self.island_title, write, &fonts.title, title, width, em * island_s)?;
            if let Some(name) = artist {
                island_line(&mut self.island_artist, write, &fonts.artist, name, width, 10.0 * island_s)?;
            } else {
                self.island_artist = None;
            }
        }

        let transparent = c.bg_alpha == 0;
        let mini_scale = s * mini_scale_ratio(c);
        let mini_plate = (c.dock_mode.is_mini() && m < 1.0).then(|| mini::Shape::new(c, plate, mini_scale));
        if let Some(shape) = &mini_plate {
            shape.plate(surf, c, tokens, radius, m);
        } else {
            surf.draw_card_plate(plate, (g.r_top * s, radius), c.bg_alpha, tokens, 1.0);
        }

        // Keep the glass shadow inside the lower rim: no extra hit area or
        // pixels outside the single plate when the card shrinks at an edge.
        if c.bg_alpha != 0 && ae > 0.001 {
            let span = 6.0 * s;
            let alpha = 0.07 * ae * f32::from(c.bg_alpha) / 255.0;
            let band = rect(plate.left, plate.bottom - span, plate.right, plate.bottom);
            surf.shade(band, 0, |x, y| {
                let depth = plate.bottom - y;
                let inside = if let Some(shape) = &mini_plate {
                    shape.contains(x, y, radius, m)
                } else {
                    let inset = corner_inset(radius, depth);
                    x >= plate.left + inset && x < plate.right - inset
                };
                if inside { alpha * (1.0 - depth / span).max(0.0).powi(2) } else { 0.0 }
            });
        }

        let slot = geometry_at(c, if c.dock_mode.is_mini() { 1.0 } else { m.max(0.60) }, a.deep_t, s);
        let folded = card_rect(c, 0.0, s);
        let folded_bounds = rect(folded.left as f32, folded.top as f32, folded.right as f32, folded.bottom as f32);
        let mini_cover = mini_plate.as_ref().map(|_| mini::Shape::new(c, folded_bounds, mini_scale));
        if strip && ac > 0.001 {
            mini::draw_strip(surf, folded_bounds, tokens, a.progress, ac);
        }
        // The folded dock always shows media. Fade its cover away with the other
        // folded details when the destination is a non-music module.
        let music = a.module == ActiveModule::Music;
        if music || (!strip && ac > 0.001) {
            surf.set_opacity(if strip { ae } else if music { 1.0 } else { ac });
            let anchor = self.draw_cover_slot(surf, c, tokens, fonts, s, a, m, &slot,
                mini_cover.as_ref(), folded_bounds, island_s);
            surf.reset_transform();
            surf.set_opacity(1.0);
            if ac > 0.001 {
                if let Some((shape, frame)) = mini_cover.as_ref().zip(a.mini) {
                    shape.details(surf, c, tokens, frame, ac);
                } else if island {
                    self.draw_folded_island(surf, c, tokens, media.is_some(), island_s, a, ac, plate.right, anchor);
                }
            }
        }
        if ae > 0.001 {
            surf.set_opacity(ae);
            self.draw_module_tabs(surf, c, tokens, fonts, write, card, s, a.module)?;
            if !music {
                draw_skeleton(surf, content_rect(c, card, s), tokens, a.module, s);
            }
        }
        let result = if music && ae > 0.001 {
            let content = if c.dock_mode.is_mini() { &slot } else { &g };
            let transform = (content.k, content.ox * s, content.oy * s);
            surf.set_clip(content_rect(c, card, s));
            surf.set_transform(transform.0, transform.1, transform.2);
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
        surf.set_clip(plate);
        if let Some(shape) = &mini_plate {
            if !transparent {
                shape.outline(surf, tokens, radius, m);
            }
        } else if apply_mask && (ae > 0.001 || self.fade.is_some()) {
            surf.mask_card_corners(plate, radius, island_top);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_cover_slot(
        &self, surf: &mut Surface<'_>, c: &Config, tokens: &ThemePalette, fonts: &Fonts,
        s: f32, a: &Animation, m: f32, slot: &Geometry,
        mini_cover: Option<&mini::Shape>, folded: RectF, island_s: f32,
    ) -> (f32, f32) {
        let portrait = c.card_style == CardStyle::Portrait;
        let island = matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop);
        let cover = if portrait { portrait::COVER_SIZE } else { 72.0 };
        let expanded_s = slot.k * s;
        let end = ((slot.ox + COVER_INSET * slot.k) * s, (slot.oy + COVER_INSET * slot.k) * s,
            cover * expanded_s, cover_radius(c, cover) * expanded_s);
        let (x0, y0, d0, r0) = if let Some(shape) = mini_cover {
            let (tile, r) = shape.cover();
            (tile.left, tile.top, tile.right - tile.left, r)
        } else if island {
            let d = ISLAND_COVER * island_s;
            (folded.left + ISLAND_INSET * island_s, (folded.top + folded.bottom - d) * 0.5, d, d * 0.5)
        } else {
            end
        };
        let q = if c.dock_mode.is_mini() { m } else { (m / 0.60).clamp(0.0, 1.0) };
        let pad = lerp(x0, end.0, q);
        let top = lerp(y0, end.1, q);
        let side = lerp(d0, end.2, q);
        let r = lerp(r0, end.3, q).min(side * 0.5);
        let tile = rect(pad, top, pad + side, top + side);
        let stroke_width = if !portrait { 1.0 } else if island { lerp(island_s, expanded_s, q) } else { expanded_s };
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
            surf.set_transform(z, pad, top);
            surf.draw_mask(
                &fonts.note_mask,
                shift,
                shift,
                rect(0.0, 0.0, span, span),
                tokens.mut_fg,
                0.55,
            );
        }
        (pad + side, top + side * 0.5)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_folded_island(
        &self, surf: &mut Surface<'_>, c: &Config, tokens: &ThemePalette, has_media: bool,
        s: f32, a: &Animation, ac: f32, right_edge: f32, (cover_right, cy): (f32, f32),
    ) {
        let tx = cover_right + ISLAND_TEXT_GAP * s;
        let text_end = right_edge - island_text_inset(has_media) * s;
        if let Some((_, title_h, title_w, mask)) = &self.island_title {
            let artist_h = self.island_artist.as_ref().map_or(0.0, |(_, h, _, _)| *h);
            let ty = (cy - (*title_h + artist_h) * 0.5).round();
            let right = (tx + *title_w).min(text_end);
            surf.draw_card_mask(
                mask,
                tx,
                ty,
                rect(tx, ty, right, ty + *title_h),
                tokens.fg,
                ac * a.text_alpha,
                c.bg_alpha == 0,
            );
            if let Some((_, h, _, mask)) = &self.island_artist {
                let y = (ty + *title_h).round();
                surf.draw_card_mask(mask, tx, y, rect(tx, y, right, y + *h),
                    tokens.mut_fg, ac * a.text_alpha, c.bg_alpha == 0);
            }
        }
        if has_media {
            let cx = right_edge - METER_INSET * s;
            let ac = ac * smooth((cx - tx - 7.0 * s) / (8.0 * s));
            let dot = a.dot.value;
            if c.spectrum_enabled {
                for (j, bands) in a.bands.chunks_exact(3).enumerate() {
                    let height = 2.0 + (bands.iter().map(|b| b.value).fold(2.0, f32::max) - 2.0) * 0.6;
                    let x = cx + (4.0 * j as f32 - 7.0) * s;
                    surf.fill_rounded_rect(
                        rect(x, cy - height * s * 0.5, x + 2.0 * s, cy + height * s * 0.5),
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
        let artist_bottom = h - 47.0 * s;
        let artist_h = (c.artist_size * 1.5).ceil() * s;
        let artist_top = artist_bottom - artist_h;
        let title_h = (c.title_size * 1.4).ceil() * s;
        let title_top = artist_top - title_h;
        let favorite = favorite_rect(size, s, c.corner_radius);
        let title_right = favorite.map_or(right, |area| area.left - 4.0 * s);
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
        let artist_w = (title_right - left).max(0.0);
        if artist_w > 0.0 && artist_h > 0.0 {
            self.ensure_artist_for(write, media, &fonts.artist, artist_w, artist_h)?;
            if let Some(a_mask) = &self.artist {
                surf.draw_card_mask(
                    &a_mask.mask,
                    left,
                    artist_top,
                    rect(left, artist_top, title_right, artist_bottom),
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
            draw_controls(surf, tokens, media, fonts, s, a, transform, buttons(size, s, c.corner_radius), c.bg_alpha == 0);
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
        let controls = buttons(size, s, c.corner_radius).next().map_or(size.cx as f32, |(_, (_, r))| r.left);
        let pitch = ((controls - left - 9.0 * s) / 11.5).min(6.0 * s);
        let cy = h - 29.0 * s;
        // Keep the meter on the controls' centerline; never draw under a button.
        if pitch >= 3.0 * s {
            for (i, band) in a.bands.iter().enumerate() {
                let x = left + i as f32 * pitch;
                let half = band.value * s * 0.5;
                surf.fill_rounded_rect(
                    rect(x, cy - half, x + pitch * 0.5, cy + half),
                    pitch * 0.25,
                    tokens.ac,
                    0.50,
                );
            }
        }
    }
    let track = progress_track(c, size, s);
    if track.right > track.left && a.bar.value > 0.0 {
        surf.fill_rounded_rect(track, s, tokens.ac, 0.14 * a.bar.value);
        if a.progress > 0.0 {
            let right = lerp(track.left, track.right, a.progress.clamp(0.0, 1.0));
            surf.fill_rounded_rect(RectF { right, ..track }, s, tokens.ac, 0.82 * a.bar.value);
        }
    }
    if include_controls {
        draw_controls(surf, tokens, media, fonts, s, a, transform, buttons(size, s, c.corner_radius), c.bg_alpha == 0);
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
        let icon_scale = scale * ((area.right - area.left) / (32.0 * s)).min(1.0);
        surf.set_transform(k * icon_scale, ox + k * cx * (1.0 - icon_scale),
            oy + k * cy * (1.0 - icon_scale));
        let icon = rect(cx - 16.0 * s, cy - 16.0 * s, cx + 16.0 * s, cy + 16.0 * s);
        surf.draw_card_mask(
            mask,
            icon.left,
            icon.top,
            icon,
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
        let indexed = |width| buttons(SIZE { cx: width, cy: 96 }, 1.0, 18.0).map(|(i, (button, _))| (i, button));
        assert!(indexed(400).eq([(0, Order), (1, Previous), (2, PlayPause), (3, Next)]));
        assert!(indexed(280).eq([(1, Previous), (2, PlayPause), (3, Next)]));
    }
}
