use super::animation::Animation;
use super::layout::{lerp, ControlButton, ControlHit};
use super::surface::{lerp_rgb, rect, RectF, Surface};
use super::text::{rasterize_text, Fonts};
use super::theme::ThemePalette;
use super::{draw_controls, ArtistMask, Cache, TitleMask};
use crate::config::Config;
use crate::smtc::MediaSnapshot;
use windows::core::Result;
use windows::Win32::Graphics::DirectWrite::IDWriteFactory2;

pub(super) const WIDTH: f32 = 192.0;
pub(super) const HEIGHT: f32 = 296.0;
pub(super) const RADIUS: f32 = 18.0;
pub(super) const COVER_SIZE: f32 = 168.0;
pub(super) const COVER_RADIUS: f32 = 6.0;
pub(super) const TITLE_SIZE: f32 = 16.0;
pub(super) const ARTIST_SIZE: f32 = 12.0;

fn favorite(s: f32) -> RectF {
    rect(148.0 * s, 188.0 * s, 180.0 * s, 220.0 * s)
}

fn buttons(s: f32) -> impl Iterator<Item = (usize, (ControlButton, RectF))> {
    [
        ControlButton::Order,
        ControlButton::Previous,
        ControlButton::PlayPause,
        ControlButton::Next,
    ]
    .into_iter()
    .enumerate()
    .map(move |(i, button)| {
        let x = 26.0 + 36.0 * i as f32;
        (i, (button, rect(x * s, 252.0 * s, (x + 32.0) * s, 284.0 * s)))
    })
}

pub(super) fn hit_test(x: f32, y: f32) -> Option<ControlHit> {
    let contains = |r: RectF| {
        x >= r.left - 2.0 && x < r.right + 2.0 && y >= r.top - 2.0 && y < r.bottom + 2.0
    };
    if contains(favorite(1.0)) {
        return Some(ControlHit::Favorite);
    }
    buttons(1.0).find_map(|(_, (button, area))| {
        contains(area).then_some(ControlHit::Playback(button))
    })
}

fn draw_spectrum(surf: &mut Surface<'_>, c: &Config, tokens: &ThemePalette, s: f32, a: &Animation) {
    if !c.spectrum_enabled {
        return;
    }
    let area = |l, t, r, b| rect(l * s, t * s, r * s, b * s);
    for (i, band) in a.bands.iter().enumerate() {
        let x = 62.0 + i as f32 * 6.0;
        surf.fill_rounded_rect(
            area(x, 172.0 - band.value, x + 3.0, 172.0),
            1.5 * s,
            tokens.ac,
            0.50,
        );
    }
}

fn draw_progress(surf: &mut Surface<'_>, tokens: &ThemePalette, s: f32, a: &Animation) {
    if a.bar.value <= 0.0 {
        return;
    }
    let area = |l, t, r, b| rect(l * s, t * s, r * s, b * s);
    surf.fill_rounded_rect(area(12.0, 242.0, 180.0, 244.0), s, tokens.ac, 0.10 * a.bar.value);
    surf.fill_rounded_rect(
        area(12.0, 242.0, 12.0 + 168.0 * a.progress, 244.0),
        s,
        tokens.ac,
        0.82 * a.bar.value,
    );
}

pub(super) fn draw_dynamic(
    surf: &mut Surface<'_>,
    c: &Config,
    tokens: &ThemePalette,
    s: f32,
    a: &Animation,
) {
    draw_spectrum(surf, c, tokens, s, a);
    draw_progress(surf, tokens, s, a);
}

impl Cache {
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn draw_portrait(
        &mut self,
        surf: &mut Surface<'_>,
        c: &Config,
        tokens: &ThemePalette,
        media: Option<&MediaSnapshot>,
        fonts: &Fonts,
        s: f32,
        a: &Animation,
        write: &IDWriteFactory2,
        transform: (f32, f32, f32),
        cover_zoom: f32,
        include_dynamic: bool,
    ) -> Result<()> {
        let area = |l, t, r, b| rect(l * s, t * s, r * s, b * s);
        let inset = COVER_SIZE * (1.0 - cover_zoom) * 0.5;
        let edge = 12.0 + COVER_SIZE - inset;
        let tile = area(12.0 + inset, 12.0 + inset, edge, edge);
        let radius = COVER_RADIUS * s * cover_zoom;
        let shade_top = tile.bottom - 40.0 * s * cover_zoom;
        // Start the clip above the transparent stop so only its bottom corners affect the gradient.
        surf.fill_linear_gradient(
            rect(tile.left, shade_top - radius, tile.right, tile.bottom),
            radius,
            (tile.left, shade_top),
            (tile.left, tile.bottom),
            &[(tokens.card, 0.0), (tokens.card, 0.35)],
            a.cover_shade.value,
        );

        if include_dynamic {
            draw_spectrum(surf, c, tokens, s, a);
        }

        let title = media.map_or("Floatune", |m| m.title.as_str());
        let title_box = area(12.0, 192.0, 130.0, 215.0);
        let (room, title_h) = (118.0 * s, 23.0 * s);
        if !self.title.as_ref().is_some_and(|t| {
            t.portrait && t.text == title && t.room == room && t.height == title_h
        }) {
            let mask = rasterize_text(write, title, &fonts.title, room, title_h)?;
            let right = mask.alpha.chunks_exact((mask.w as usize).max(1))
                .filter_map(|row| row.iter().rposition(|&alpha| alpha != 0))
                .max()
                .map_or(0.0, |x| (mask.x as f32 + x as f32 + 1.0).min(room));
            self.title = Some(TitleMask {
                portrait: true,
                text: title.to_owned(),
                room,
                height: title_h,
                width: right,
                dot_offset: title_h * 0.5,
                mask,
            });
        }
        if let Some(title) = &self.title {
            surf.draw_mask(&title.mask, title_box.left, title_box.top, title_box, tokens.fg, 1.0);
            if media.is_some() {
                let x = title_box.left + title.width + 8.0 * s;
                let y = title_box.top + title.dot_offset;
                let dot = a.dot.value;
                surf.fill_circle(x, y, 4.0 * s, tokens.ac, 0.14 * dot);
                surf.fill_circle(
                    x, y, 2.0 * s,
                    lerp_rgb(tokens.mut_fg, tokens.ac, dot),
                    lerp(0.45, 0.95, dot),
                );
            }
        }

        let heart = favorite(s);
        surf.draw_mask(
            &fonts.favorite_mask, heart.left, heart.top, heart, tokens.ac,
            if media.is_some() { 0.62 } else { 0.22 },
        );

        let artist = media.map_or("等待媒体播放", |m| {
            if m.artist.is_empty() { &m.app } else { &m.artist }
        });
        let (artist_w, artist_h) = (168.0 * s, 18.0 * s);
        if !self.artist.as_ref().is_some_and(|a| {
            a.text == artist && a.width == artist_w && a.height == artist_h
        }) {
            self.artist = Some(ArtistMask {
                text: artist.to_owned(),
                width: artist_w,
                height: artist_h,
                mask: rasterize_text(write, artist, &fonts.artist, artist_w, artist_h)?,
            });
        }
        if let Some(artist) = &self.artist {
            let clip = area(12.0, 216.0, 180.0, 234.0);
            surf.draw_mask(&artist.mask, clip.left, clip.top, clip, tokens.mut_fg, 1.0);
        }

        if include_dynamic {
            draw_progress(surf, tokens, s, a);
        }
        draw_controls(surf, tokens, media, fonts, s, a, transform, buttons(s));
        Ok(())
    }
}
