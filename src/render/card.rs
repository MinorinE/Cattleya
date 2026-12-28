use super::animation::{ActiveModule, Animation};
use super::layout::{
    card_rect, corner_inset, cover_radius, island_scale_ratio, island_width,
    lerp, mini_scale_ratio, smooth, CompactMusic, ControlButton, COVER_INSET,
    ISLAND_COVER, ISLAND_INSET, ISLAND_TEXT_GAP,
};
use super::surface::{lerp_rgb, rect, RectF, Surface};
use super::text::{rasterize_layout, Fonts, TextStyle};
use super::theme::ThemePalette;
use super::{mini, modules::{self, Body}, portrait, Cache, CardManifest, GlyphMask, ModuleView, TitleMask};
use super::notifications::NoticeFrame;
#[cfg(test)]
use super::layout::buttons;
use crate::config::{CardStyle, Config, DockMode};
use crate::smtc::{MediaSnapshot, Order};
use windows::core::Result;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_LINE_METRICS, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE,
    IDWriteFactory2,
};

#[derive(Clone, Copy)]
pub(super) struct DrawCtx<'a> {
    pub(super) c: &'a Config,
    pub(super) tokens: &'a ThemePalette,
    pub(super) fonts: &'a Fonts,
    pub(super) write: &'a IDWriteFactory2,
    pub(super) a: &'a Animation,
}

#[derive(Clone, Copy)]
pub(super) struct DrawPass {
    pub(super) dynamic: bool,
    pub(super) controls: bool,
    pub(super) mask: bool,
}

#[derive(Clone, Copy)]
struct IslandSpan {
    right_edge: f32,
    cover_right: f32,
    cy: f32,
}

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
    write: &IDWriteFactory2, format: &TextStyle, text: &str, width: f32, em: f32,
) -> Result<()> {
    let height = 1.30 * em;
    if cached.as_ref().is_some_and(|(old, h, w, _)| old == text && *h == height && *w == width) {
        return Ok(());
    }
    let units: Vec<_> = text.encode_utf16().collect();
    let layout = format.layout(write, &units, width, height)?;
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

pub(super) fn horizontal_controls_dynamic(c: &Config, music: &CompactMusic, s: f32) -> bool {
    if !c.spectrum_enabled {
        return false;
    }
    let spectrum_right = (98.0 + 11.0 * 6.0 + 3.0) * s;
    music.buttons().any(|(_, (_, area))| area.left < spectrum_right + 1.0)
}

impl Cache {
    unsafe fn draw_module_tabs(
        &mut self, surf: &mut Surface<'_>, c: &Config, tokens: &ThemePalette, fonts: &Fonts,
        write: &IDWriteFactory2, plan: &CardManifest,
    ) -> Result<()> {
        let s = plan.pose.scale;
        // Masks are fixed at the current font/DPI, not re-laid out as the card grows.
        let (w, h) = (48.0 * s, 20.0 * s);
        let compact = plan.tabs.iter().any(|(_, r)| r.right - r.left < 35.0 * s);
        let tight = plan.tabs.iter().any(|(_, r)| r.right - r.left < 22.5 * s);
        let em = if tight { 9.5 * s } else { 11.0 * s };
        let em_bits = em.to_bits();
        let draw = |(module, area): (ActiveModule, RectF)| -> Result<()> {
            let (index, label) = match module {
                ActiveModule::Music => (0, "音乐"),
                ActiveModule::Todo => (1, "待办"),
                ActiveModule::Clipboard if compact => (7, "剪贴"),
                ActiveModule::Shelf if compact => (8, "暂存"),
                ActiveModule::Clipboard => (2, "剪贴板"),
                ActiveModule::Quota => (3, "额度"),
                ActiveModule::Notifications => (4, "通知"),
                ActiveModule::Shelf => (5, "暂存架"),
                ActiveModule::Mail => (6, "邮箱"),
            };
            let slot = &mut self.module_labels[index];
            if !slot.as_ref().is_some_and(|(bits, _)| *bits == em_bits) {
                let units: Vec<_> = label.encode_utf16().collect();
                let layout = fonts.title.layout(write, &units, w, h)?;
                layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                layout.SetFontSize(em, DWRITE_TEXT_RANGE { startPosition: 0, length: units.len() as u32 })?;
                *slot = Some((em_bits, rasterize_layout(write, &layout, w, h)?));
            }
            let Some((_, mask)) = slot.as_ref() else { return Ok(()) };
            let selected = module == plan.pose.module;
            if selected {
                surf.fill_rounded_rect(area, (area.bottom - area.top) * 0.5, tokens.ac, 0.14);
            }
            let x = (area.left + area.right - w) * 0.5;
            let y = (area.top + area.bottom - h) * 0.5;
            let color = if selected { tokens.fg } else { tokens.mut_fg };
            surf.draw_card_mask(mask, x, y, area, color, if selected { 1.0 } else { 0.84 }, c.bg_alpha == 0);
            Ok(())
        };
        plan.tabs.iter().copied().try_for_each(draw)
    }

    pub(super) unsafe fn draw(
        &mut self,
        surf: &mut Surface<'_>,
        ctx: DrawCtx<'_>,
        media: Option<&MediaSnapshot>,
        view: ModuleView<'_>,
        plan: &CardManifest,
    ) -> Result<()> {
        self.draw_inner(surf, ctx, media, view, plan, DrawPass { dynamic: true, controls: true, mask: true })
    }

    pub(super) unsafe fn draw_inner(
        &mut self,
        surf: &mut Surface<'_>,
        ctx: DrawCtx<'_>,
        media: Option<&MediaSnapshot>,
        view: ModuleView<'_>,
        plan: &CardManifest,
        pass: DrawPass,
    ) -> Result<()> {
        let DrawCtx { c, tokens, fonts, write, a } = ctx;
        let DrawPass { dynamic: include_dynamic, controls: include_controls, mask: apply_mask } = pass;
        self.karaoke.placement = None;
        surf.clear();
        surf.set_opacity(1.0);
        surf.reset_transform();
        let (s, m) = (plan.pose.scale, plan.pose.morph);
        let g = &plan.geometry;
        let island = matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop);
        let island_top = c.dock_mode == DockMode::IslandTop;
        let strip = c.dock_mode == DockMode::Strip;
        let card = plan.bounds;
        let plate = RectF::from(card);
        surf.set_clip(plate);
        let radius = g.r_bottom * s;
        let folded_alpha = a.layers.map_or_else(|| 1.0 - smooth(m / 0.30), |l| l.mini);
        let ac = folded_alpha * (1.0 - a.volume_visibility);
        let ae = a.layers.map_or_else(|| smooth((m - 0.60) / 0.40), |l| l.info);
        let portrait = c.card_style == CardStyle::Portrait;
        let island_s = s * island_scale_ratio(c, s);
        let mut timed_island = None;
        let allow_badge = if view.mail.is_some() { c.enable_mail } else { c.enable_notifications };
        if island && ac > 0.001 {
            let lyric = match &self.caption {
                Some(super::Caption::Line { line, .. }) if c.enable_lyrics && c.lyrics_in_island => Some(line.text.as_ref()),
                _ => None,
            };
            let badge = view.notification_badge.filter(|_| allow_badge);
            let line = badge.or(lyric);
            let title = line.unwrap_or_else(|| media.map_or("Cattleya", |m| m.title.as_str()));
            let artist = media.filter(|_| line.is_none()).map(|m| m.artist.as_str())
                .filter(|name| !name.trim().is_empty());
            let left = ISLAND_INSET + ISLAND_COVER + ISLAND_TEXT_GAP;
            let room = island_width(c) - left - island_text_inset(media.is_some());
            let width = (room * island_s).max(1.0);
            let title_size = if portrait { portrait::TITLE_SIZE } else { c.title_size };
            let max_em = if line.is_some() { 14.0 } else if artist.is_some() { 13.0 } else { 16.0 };
            let em = title_size.clamp(12.0, max_em);
            if lyric.is_some() && self.karaoke.time.is_some() && badge.is_none() {
                timed_island = Some((width, em * island_s, title));
            } else {
                island_line(&mut self.island_title, write, &fonts.title, title, width, em * island_s)?;
            }
            if let Some(name) = artist {
                island_line(&mut self.island_artist, write, &fonts.artist, name, width, 10.0 * island_s)?;
            } else {
                self.island_artist = None;
            }
        }

        let mini_scale = s * mini_scale_ratio(c);
        let mini_plate = (c.dock_mode.is_mini() && m < 1.0).then(|| mini::Shape::new(c, plate, mini_scale));
        if let Some(shape) = &mini_plate {
            shape.plate(surf, c, tokens, radius, m, ac);
        } else {
            surf.draw_card_plate(plate, (g.r_top * s, radius), c.bg_alpha, tokens, c.surface_style);
        }

        if view.drop_hover && mini_plate.is_none() {
            let rim = plate.inset(s);
            let radius = (radius - s).max(0.);
            if island_top {
                let split = ((plate.top + plate.bottom) * 0.5).round();
                surf.set_clip(RectF { bottom: split, ..plate });
                surf.stroke_rounded_rect_width(rim, 0., tokens.ac, 0.95, 2. * s);
                surf.set_clip(RectF { top: split, ..plate });
            }
            surf.stroke_rounded_rect_width(rim, radius, tokens.ac, 0.95, 2. * s);
            surf.set_clip(plate);
        }
        // Keep the glass shadow inside the lower rim: no extra hit area or
        // pixels outside the single plate when the card shrinks at an edge.
        if c.bg_alpha != 0 && ae > 0.001 {
            let span = 6.0 * s;
            let alpha = 0.07 * ae * c.surface_style.background_alpha(c.bg_alpha);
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

        let folded = if m == 0.0 { card } else { card_rect(c, 0.0, s) };
        let folded_bounds = RectF::from(folded);
        let mini_cover = mini_plate.as_ref().map(|_| mini::Shape::new(c, folded_bounds, mini_scale));
        if strip && ac > 0.001 {
            if let Some(band) = mini::draw_strip(surf, folded_bounds, tokens, c, a, s, ac) {
                let em = 13.0 * s;
                let alpha = ac * self.caption_alpha;
                if !self.karaoke.place(&self.caption, surf, write, &fonts.title, band, em, false, s, alpha)? {
                    let fallback;
                    let title: &str = match (&self.caption, media) {
                        (Some(super::Caption::Line { line, .. }), _) => line.text.as_ref(),
                        (_, Some(t)) if t.artist.is_empty() => &t.title,
                        (_, Some(t)) if t.title.is_empty() => &t.artist,
                        (_, Some(t)) => {
                            fallback = format!("{} - {}", t.title, t.artist);
                            &fallback
                        }
                        _ => "Cattleya",
                    };
                    island_line(&mut self.island_title, write, &fonts.title, title, band.right - band.left, em)?;
                    if let Some((_, height, _, mask)) = &self.island_title {
                        let y = ((band.top + band.bottom - *height) * 0.5).round();
                        surf.draw_card_mask(mask, band.left, y, band, tokens.fg, alpha, c.bg_alpha == 0);
                    }
                }
            }
        }
        if strip && m == 0.0 { return Ok(()); }
        // The folded dock always shows media. Fade its cover away with the other
        // folded details when the destination is a non-music module.
        let music = matches!(plan.body, Body::Music(_) | Body::DeepMusic(_));
        let deep_music = matches!(plan.body, Body::DeepMusic(_));
        let detail = modules::detail_alpha(a.deep_t);
        if (music || (!strip && ac > 0.001)) && self.cover.is_none() && self.placeholder.is_none() {
            self.placeholder = super::app_image(256).ok();
        }
        if !deep_music && (music || (!strip && ac > 0.001)) {
            let cover_alpha = if strip { ae } else if music { 1.0 - folded_alpha * a.volume_visibility } else { ac };
            surf.set_opacity(detail * cover_alpha);
            let anchor = self.draw_cover_slot(surf, ctx, plan, mini_cover.as_ref(), folded_bounds, island_s);
            surf.reset_transform();
            surf.set_opacity(1.0);
            if ac > 0.001 {
                if let Some((shape, frame)) = mini_cover.as_ref().zip(a.mini) {
                    shape.details(surf, c, tokens, frame, ac);
                } else if island {
                    if let Some((width, em, title)) = timed_island {
                        let left = anchor.0 + ISLAND_TEXT_GAP * island_s;
                        let y = (anchor.1 - 0.65 * em).round();
                        surf.set_clip(rect(left, y, plate.right - island_text_inset(media.is_some()) * island_s, plate.bottom));
                        if self.karaoke.place(&self.caption, surf, write, &fonts.title,
                            rect(left, y, left + width, y + 1.30 * em), em, false, island_s, ac * a.text_alpha * self.caption_alpha)? {
                            self.island_title = None;
                        } else {
                            island_line(&mut self.island_title, write, &fonts.title, title, width, em)?;
                        }
                        surf.set_clip(plate);
                    }
                    if allow_badge && view.notification_badge.is_some() {
                        let x = anchor.0 + 3.0 * island_s;
                        let h = 7.0 * island_s;
                        surf.fill_rounded_rect(rect(x, anchor.1 - h, x + 2.5 * island_s, anchor.1 + h),
                            1.25 * island_s, tokens.ac, ac);
                    }
                    self.draw_folded_island(surf, ctx, media.is_some(), island_s, ac,
                        IslandSpan { right_edge: plate.right, cover_right: anchor.0, cy: anchor.1 });
                }
            }
        }
        if ae > 0.001 {
            surf.set_opacity(ae);
            if view.activity.is_none() {
                self.draw_module_tabs(surf, c, tokens, fonts, write, plan)?;
            }
            match &plan.body {
                Body::Quota(layout) => self.draw_quota(surf, ctx, s, view, layout, ae)?,
                Body::Notifications(layout) => self.draw_notifications(surf, ctx,
                    NoticeFrame { s, morph: m, opacity: ae }, view, layout)?,
                Body::Mail(layout) => self.draw_mail(surf, ctx, s, view, layout, ae)?,
                Body::List(layout) => modules::draw_list(surf, ctx, s, view, layout, ae, &mut self.shelf_icons)?,
                Body::DeepMusic(layout) => {
                    surf.set_opacity(ae * detail);
                    self.draw_deep_music(surf, ctx, media, s, layout, include_dynamic)?;
                }
                Body::Music(layout) => {
                    surf.set_opacity(ae * detail);
                    let (k, ox, oy) = layout.transform;
                    surf.set_clip(plan.geometry.content);
                    surf.set_transform(k, ox, oy);
                    match c.card_style {
                        CardStyle::Horizontal => self.draw_horizontal(surf, ctx, media, s, layout,
                            DrawPass { dynamic: include_dynamic, controls: include_controls, mask: apply_mask })?,
                        CardStyle::Portrait => self.draw_portrait(surf, ctx, media, s, layout, include_dynamic)?,
                    }
                }
            }
        }
        surf.reset_transform();
        surf.set_opacity(1.0);
        surf.set_clip(plate);
        if mini_plate.is_none() && apply_mask && (ae > 0.001 || self.fade.is_some()) {
            surf.mask_card_corners(plate, radius, island_top);
        }
        Ok(())
    }

    fn draw_cover_slot(
        &self, surf: &mut Surface<'_>, ctx: DrawCtx<'_>, plan: &CardManifest,
        mini_cover: Option<&mini::Shape>, folded: RectF, island_s: f32,
    ) -> (f32, f32) {
        let DrawCtx { c, tokens, fonts, a, .. } = ctx;
        let (s, m, slot) = (plan.pose.scale, plan.pose.morph, &plan.slot);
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
            .filter(|_| self.cover.is_some())
            .map_or(0.0, |(shape, frame)| shape.cover_angle(frame, m));
        if let Some(cover) = self.cover.as_deref().or(self.placeholder.as_ref()) {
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

    fn draw_folded_island(
        &self, surf: &mut Surface<'_>, ctx: DrawCtx<'_>, has_media: bool,
        s: f32, ac: f32, span: IslandSpan,
    ) {
        let DrawCtx { c, tokens, a, .. } = ctx;
        let IslandSpan { right_edge, cover_right, cy } = span;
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
                ac * a.text_alpha * if self.caption.is_some() { self.caption_alpha } else { 1.0 },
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
                super::spectrum::draw(surf, c.spectrum_style, a,
                    rect(cx - 7.0 * s, cy - 7.0 * s, cx + 7.0 * s, cy + 7.0 * s), tokens.ac, 0.62 * ac * dot);
                surf.fill_circle(cx, cy, 2.0 * s, tokens.mut_fg, 0.45 * (1.0 - dot) * ac);
            } else {
                surf.fill_circle(cx, cy, 4.0 * s, tokens.ac, 0.14 * dot * ac);
                let rgb = lerp_rgb(tokens.mut_fg, tokens.ac, dot);
                surf.fill_circle(cx, cy, 2.0 * s, rgb, lerp(0.45, 0.95, dot) * ac);
            }
        }
    }

    unsafe fn draw_horizontal(
        &mut self,
        surf: &mut Surface<'_>,
        ctx: DrawCtx<'_>,
        media: Option<&MediaSnapshot>,
        s: f32,
        music: &CompactMusic,
        pass: DrawPass,
    ) -> Result<()> {
        let DrawCtx { c, tokens, fonts, write, a } = ctx;
        let DrawPass { dynamic: include_dynamic, controls: include_controls, .. } = pass;
        let (w, h) = (music.size.cx as f32, music.size.cy as f32);
        let left = 98.0 * s;
        let right = w - 12.0 * s;
        let artist_bottom = h - 47.0 * s;
        let artist_h = (c.artist_size * 1.5).ceil() * s;
        let artist_top = artist_bottom - artist_h;
        let title_h = (c.title_size * 1.4).ceil() * s;
        let title_top = artist_top - title_h;
        let favorite = music.favorite;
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
            let layout = fonts.title.layout(write, &text, room, title_h)?;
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
            self.draw_artist(surf, c, tokens, media, fonts, write,
                rect(left, artist_top, title_right, artist_bottom), c.artist_size * s, a.text_alpha)?;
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
        if let Some(area) = favorite {
            draw_favorite(surf, ctx, media, music.transform, area);
        }
        if include_dynamic {
            draw_horizontal_dynamic(surf, ctx, media, s, music, false);
        }
        if include_controls {
            draw_controls(surf, ctx, media, s, music.transform, music.buttons());
        }
        Ok(())
    }
}

pub(super) fn draw_horizontal_dynamic(
    surf: &mut Surface<'_>,
    ctx: DrawCtx<'_>,
    media: Option<&MediaSnapshot>,
    s: f32,
    music: &CompactMusic,
    include_controls: bool,
) {
    let DrawCtx { c, tokens, a, .. } = ctx;
    let h = music.size.cy as f32;
    let left = 98.0 * s;
    if c.spectrum_enabled {
        let controls = music.buttons().next().map_or(music.size.cx as f32, |(_, (_, r))| r.left);
        let pitch = ((controls - left - 9.0 * s) / 11.5).min(6.0 * s);
        let cy = h - 29.0 * s;
        // Keep the meter on the controls' centerline; never draw under a button.
        if pitch >= 3.0 * s {
            super::spectrum::draw(surf, c.spectrum_style, a,
                rect(left, cy - 11.0 * s, left + pitch * 11.5, cy + 11.0 * s), tokens.ac, 0.50);
        }
    }
    let track = music.track;
    if track.right > track.left && a.bar.value > 0.0 {
        surf.fill_rounded_rect(track, s, tokens.ac, 0.14 * a.bar.value);
        if a.progress > 0.0 {
            let right = lerp(track.left, track.right, a.progress);
            surf.fill_rounded_rect(RectF { right, ..track }, s, tokens.ac, 0.82 * a.bar.value);
        }
    }
    if include_controls {
        draw_controls(surf, ctx, media, s, music.transform, music.buttons());
    }
}

// Only a confirmed player state fills the glyph, never a tap or a hotkey.
pub(super) fn draw_favorite(
    surf: &mut Surface<'_>, ctx: DrawCtx<'_>, media: Option<&MediaSnapshot>,
    (k, ox, oy): (f32, f32, f32), area: RectF,
) {
    let DrawCtx { c, tokens, fonts, a, .. } = ctx;
    let enabled = media.is_some() && (c.netease_cdp_port != 0 || !c.favorite_hotkey.trim().is_empty());
    let scale = a.favorite_tap.scale(enabled);
    let pressure = if enabled { a.favorite_tap.pressure() } else { 0.0 };
    let cx = (area.left + area.right) * 0.5;
    let cy = (area.top + area.bottom) * 0.5;
    surf.set_transform(k * scale, ox + k * cx * (1.0 - scale), oy + k * cy * (1.0 - scale));
    if pressure > 0.0 {
        surf.fill_circle(cx, cy, (area.right - area.left) * 0.46, tokens.ac, 0.10 * pressure);
    }
    let alpha = if media.is_some() { 0.62 + 0.34 * pressure } else { 0.22 };
    let (mask, color, opacity) = if media.and_then(|m| m.liked) == Some(true) {
        (&fonts.liked_mask, 0xED405B, 0.94 + 0.06 * pressure)
    } else {
        (&fonts.favorite_mask, tokens.ac, alpha)
    };
    surf.draw_card_mask(mask, area.left, area.top, area, color, opacity, c.bg_alpha == 0);
    surf.set_transform(k, ox, oy);
}

pub(super) fn draw_controls(
    surf: &mut Surface<'_>,
    ctx: DrawCtx<'_>,
    media: Option<&MediaSnapshot>,
    s: f32,
    (k, ox, oy): (f32, f32, f32),
    buttons: impl Iterator<Item = (usize, (ControlButton, RectF))>,
) {
    let DrawCtx { c, tokens, fonts, a, .. } = ctx;
    let shadow = c.bg_alpha == 0;
    if let Some(layers) = a.layers { surf.set_opacity(layers.controls * modules::detail_alpha(a.deep_t)); }
    let order_enabled = media.is_some_and(|m| m.order.next().is_some());
    for (i, (button, area)) in buttons {
        let hv = a.hover[i].value;
        let down = a.press[i].value;
        let scale = if button == ControlButton::Order {
            a.order_tap.scale(order_enabled)
        } else {
            1.0 - 0.06 * down
        };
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
                for (mode, weight) in [(a.previous_order, 1.0 - mix), (a.order, mix)] {
                    if weight <= 0.0 { continue; }
                    let index = match mode { Some(Order::Track) => 1, Some(Order::Shuffle) => 2, _ => 0 };
                    let (color, alpha) = if !order_enabled {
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
