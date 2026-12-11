use super::animation::Animation;
use super::card::{draw_horizontal_dynamic, horizontal_controls_dynamic, horizontal_progress_bounds};
use super::cover::CoverId;
use super::layout::{buttons, expanded_size, geometry, mini_scale_ratio, scaled_size};
use super::surface::{self, check_dib_budget, MAX_CARD_DIB_BYTES};
use super::text::{ensure_fonts_for, Fonts};
use super::theme::{extract_ambient, ThemeAnimator};
use super::{card_rect, mini, portrait, rect, Cache, Image, RectF, Renderer, Surface, ThemePalette};
use crate::config::{
    CardStyle, Config, DockMode, MiniStyle, Theme, MAX_HEIGHT, MAX_ISLAND_WIDTH, MAX_WIDTH,
    MIN_HEIGHT, MIN_ISLAND_WIDTH, MIN_WIDTH,
};
use crate::smtc::{MediaSnapshot, Order};
use std::time::Instant;
use windows::core::{Error, Result};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_OUTOFMEMORY, SIZE};
use windows::Win32::Graphics::DirectWrite::IDWriteFactory2;

// Compare the effective appearance, including the current animated palette, on both paths.
#[derive(Clone, Copy, PartialEq)]
struct AppearanceKey {
    width: i32,
    height: i32,
    island_width: i32,
    dock_mode: DockMode,
    card_style: CardStyle,
    mini_style: MiniStyle,
    mini_scale_ratio_bits: u32,
    corner_radius_bits: u32,
    palette: ThemePalette,
    bg_alpha: u8,
    title_size_bits: u32,
    artist_size_bits: u32,
    spectrum_enabled: bool,
    progress_enabled: bool,
}

impl AppearanceKey {
    fn new(c: &Config, palette: ThemePalette) -> Self {
        Self {
            width: c.width.clamp(MIN_WIDTH, MAX_WIDTH),
            height: c.height.clamp(MIN_HEIGHT, MAX_HEIGHT),
            island_width: c.island_width.clamp(MIN_ISLAND_WIDTH, MAX_ISLAND_WIDTH),
            dock_mode: c.dock_mode,
            card_style: c.card_style,
            mini_style: c.mini_style,
            mini_scale_ratio_bits: mini_scale_ratio(c).to_bits(),
            corner_radius_bits: c.corner_radius.to_bits(),
            palette,
            bg_alpha: c.bg_alpha,
            title_size_bits: c.title_size.to_bits(),
            artist_size_bits: c.artist_size.to_bits(),
            spectrum_enabled: c.spectrum_enabled,
            progress_enabled: c.progress_enabled,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct StaticKey {
    appearance: AppearanceKey,
    dib_size: (i32, i32),
    scale_bits: u32,
    playing: bool,
    has_cover: bool,
    cover: Option<CoverId>,
    order_mode: Option<Order>,
    order_enabled: bool,
}

pub(super) struct StaticBase {
    key: StaticKey,
    text: [String; 4], // resolved font, title, artist, app
    pixels: Vec<u32>,
    controls_dynamic: bool,
    masked: bool,
}

impl StaticBase {
    fn matches(&self, key: StaticKey, text: [&str; 4]) -> bool {
        self.key == key && self.text.each_ref().map(String::as_str) == text
    }
}

fn rect_clears_card_corners(
    r: RectF,
    bounds: RectF,
    radius: f32,
    bottom_only: bool,
    (k, tx, ty): (f32, f32, f32),
) -> bool {
    let rw = bounds.right - bounds.left;
    let rh = bounds.bottom - bounds.top;
    let rad = radius.clamp(0.0, rw.min(rh) * 0.5);
    if rad <= 0.0 {
        return true;
    }
    let clip_l = bounds.left.floor() as i32;
    let clip_t = bounds.top.floor() as i32;
    let clip_r = bounds.right.ceil() as i32;
    let clip_b = bounds.bottom.ceil() as i32;
    let x0 = ((r.left * k + tx).floor() as i32).max(clip_l);
    let y0 = ((r.top * k + ty).floor() as i32).max(clip_t);
    let x1 = ((r.right * k + tx).ceil() as i32).min(clip_r);
    let y1 = ((r.bottom * k + ty).ceil() as i32).min(clip_b);
    if x0 >= x1 || y0 >= y1 {
        return true;
    }
    let span = rad.ceil() as i32 + 1;
    let b = bounds.bottom as i32;
    let check_y0 = if bottom_only { y0.max(b - span) } else { y0 };
    if check_y0 >= y1 {
        return true;
    }
    let cx = (bounds.left + bounds.right) * 0.5;
    let cy = (bounds.top + bounds.bottom) * 0.5;
    let bx = rw * 0.5 - rad;
    let by = rh * 0.5 - rad;
    let xs = [x0 as f32 + 0.5, (x1 - 1) as f32 + 0.5];
    let ys = [check_y0 as f32 + 0.5, (y1 - 1) as f32 + 0.5];
    ys.into_iter().all(|fy| {
        xs.into_iter()
            .all(|fx| surface::rrect_sdf(fx, fy, cx, cy, bx, by, rad) <= -0.501)
    })
}

#[allow(clippy::too_many_arguments)]
fn dynamic_clears_corners(
    c: &Config,
    size: SIZE,
    s: f32,
    bounds: RectF,
    radius: f32,
    island_top: bool,
    transform: (f32, f32, f32),
    controls_dynamic: bool,
) -> bool {
    match c.card_style {
        CardStyle::Portrait => {
            let area = |l: f32, t: f32, r: f32, b: f32| rect(l * s, t * s, r * s, b * s);
            let spectrum_ok = !c.spectrum_enabled
                || rect_clears_card_corners(
                    area(62.0, 150.0, 131.0, 172.0),
                    bounds,
                    radius,
                    island_top,
                    transform,
                );
            let bar_ok = !c.progress_enabled
                || rect_clears_card_corners(
                    area(12.0, 242.0, 180.0, 244.0),
                    bounds,
                    radius,
                    island_top,
                    transform,
                );
            spectrum_ok && bar_ok
        }
        CardStyle::Horizontal => {
            let h = size.cy as f32;
            let left = 98.0 * s;
            let spectrum_ok = !c.spectrum_enabled
                || rect_clears_card_corners(
                    rect(left, h - 34.0 * s, left + 69.0 * s, h - 12.0 * s),
                    bounds,
                    radius,
                    island_top,
                    transform,
                );
            let (bar_left, bar_right) = horizontal_progress_bounds(c, size, s);
            let bar_ok = !c.progress_enabled
                || bar_right <= bar_left
                || rect_clears_card_corners(
                    rect(bar_left, h - 8.0 * s, bar_right, h - 6.0 * s),
                    bounds,
                    radius,
                    island_top,
                    transform,
                );
            let controls_ok = !controls_dynamic
                || (c.bg_alpha > 0 && buttons(size, s).all(|(_, (_, area))| {
                    rect_clears_card_corners(area, bounds, radius, island_top, transform)
                }));
            spectrum_ok && bar_ok && controls_ok
        }
    }
}

impl Cache {
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn draw_steady(
        &mut self,
        surf: &mut Surface<'_>,
        c: &Config,
        tokens: &ThemePalette,
        media: &MediaSnapshot,
        fonts: &Fonts,
        dib_size: SIZE,
        s: f32,
        a: &Animation,
        write: &IDWriteFactory2,
    ) -> Result<()> {
        let key = StaticKey {
            appearance: AppearanceKey::new(c, *tokens),
            dib_size: (dib_size.cx, dib_size.cy),
            scale_bits: s.to_bits(),
            playing: a.playing,
            has_cover: self.cover.is_some(),
            cover: self.cover_id,
            order_mode: a.order,
            order_enabled: media.order.next().is_some(),
        };
        let text = [fonts.family.as_str(), media.title.as_str(), media.artist.as_str(), media.app.as_str()];

        let g = geometry(c, 1.0);
        let island_top = c.dock_mode == DockMode::IslandTop;
        let radius = g.r_bottom * s;
        let card = card_rect(c, 1.0, s);
        let bounds = rect(
            card.left as f32,
            card.top as f32,
            card.right as f32,
            card.bottom as f32,
        );
        let transform = (g.k, g.ox * s, g.oy * s);
        let expanded = scaled_size(expanded_size(c), s);

        let hit = self
            .static_base
            .as_ref()
            .filter(|base| base.matches(key, text))
            .and_then(|base| {
                surf.copy_from(&base.pixels)
                    .then_some((base.controls_dynamic, base.masked))
            });

        let (controls_dynamic, masked) = if let Some(flags) = hit {
            flags
        } else {
            let controls_dynamic = c.card_style == CardStyle::Horizontal
                && horizontal_controls_dynamic(c, expanded, s);
            let masked = dynamic_clears_corners(
                c,
                expanded,
                s,
                bounds,
                radius,
                island_top,
                transform,
                controls_dynamic,
            );
            self.draw_inner(
                surf,
                c,
                tokens,
                Some(media),
                fonts,
                s,
                a,
                1.0,
                write,
                None,
                false,
                !controls_dynamic,
                masked,
            )?;
            let src = surf.pixels();
            let mut pixels = self
                .static_base
                .take()
                .map(|b| b.pixels)
                .unwrap_or_default();
            let cloned = if pixels.len() == src.len() {
                pixels.copy_from_slice(src);
                true
            } else {
                pixels.clear();
                if pixels.capacity() >= src.len() || pixels.try_reserve_exact(src.len()).is_ok() {
                    pixels.extend_from_slice(src);
                    true
                } else {
                    crate::log(format_args!("WARN steady static base allocation skipped"));
                    false
                }
            };
            if cloned {
                self.static_base = Some(StaticBase {
                    key,
                    text: text.map(str::to_owned),
                    pixels,
                    controls_dynamic,
                    masked,
                });
            }
            (controls_dynamic, masked)
        };

        surf.set_opacity(1.0);
        surf.set_clip(bounds);
        surf.set_transform(transform.0, transform.1, transform.2);
        match c.card_style {
            CardStyle::Horizontal => {
                draw_horizontal_dynamic(
                    surf,
                    c,
                    tokens,
                    Some(media),
                    fonts,
                    expanded,
                    s,
                    a,
                    transform,
                    controls_dynamic,
                );
            }
            CardStyle::Portrait => {
                portrait::draw_dynamic(surf, c, tokens, s, a);
            }
        }
        surf.reset_transform();
        surf.set_opacity(1.0);
        if !masked {
            surf.mask_card_corners(bounds, radius, island_top);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
struct PreviewSteadyKey {
    appearance: AppearanceKey,
    render_scale_bits: u32,
    morph_bits: u32,
    cover: Option<CoverId>,
}

pub(super) struct PreviewState {
    theme: ThemeAnimator,
    live_palette: Option<(CoverId, Option<ThemePalette>)>,
    cache: Cache,
    fonts: Option<Fonts>,
    layer: Image,
    steady_key: Option<(PreviewSteadyKey, [String; 3])>,
}

impl PreviewState {
    fn matches(&self, key: PreviewSteadyKey, text: [&str; 3], w: u32, h: u32, count: usize) -> bool {
        self.steady_key.as_ref().is_some_and(|(cached, names)|
            *cached == key && names.each_ref().map(String::as_str) == text)
            && self.layer.w == w && self.layer.h == h && self.layer.pixels.len() == count
    }

    fn new() -> Self {
        Self {
            theme: ThemeAnimator::new(),
            live_palette: None,
            cache: Cache::default(),
            fonts: None,
            layer: Image {
                w: 0,
                h: 0,
                pixels: Vec::new(),
            },
            steady_key: None,
        }
    }
}

impl Renderer {
    pub(crate) fn reset_preview_theme(&mut self) {
        if let Some(preview) = self.preview.as_mut() {
            preview.theme.reset();
            preview.steady_key = None;
        }
    }

    pub(crate) fn release_preview(&mut self) {
        self.preview = None;
    }

    pub(crate) unsafe fn finish_theme_preview(&mut self, c: &Config, media: Option<&MediaSnapshot>) {
        self.cache.update_cover(media, c.cover_transition, false, Instant::now());
        let target = self.cache.target_theme(c);
        if let Some(preview) = self.preview.as_mut() {
            if preview.theme.targets(target) {
                self.theme = preview.theme;
            }
            preview.theme.reset();
            preview.steady_key = None;
        }
        self.cache.clear_static_base();
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn draw_cached_preview(
        &mut self,
        surf: &mut Surface<'_>,
        c: &Config,
        render_scale: f32,
        m: f32,
        dst: RectF,
        sample: &MediaSnapshot,
        live: Option<&MediaSnapshot>,
    ) -> Result<bool> {
        if !render_scale.is_finite() || render_scale <= 0.0 {
            return Ok(false);
        }
        let preview = self.preview.get_or_insert_with(PreviewState::new);
        ensure_fonts_for(
            &self.write,
            &self.catalog,
            self.icon_family,
            &mut preview.fonts,
            &mut preview.cache,
            c,
            render_scale,
        )?;
        let now = Instant::now();
        preview.cache.update_cover(Some(sample), c.cover_transition, true, now);
        let cover_moving = preview.cache.advance_cover(now);
        let target = if c.theme == Theme::Ambient {
            if let Some(live) = live.filter(|m| !m.cover_bytes.is_empty()) {
                let id = CoverId::of(live);
                if !preview.live_palette.is_some_and(|(cached, _)| cached == id) {
                    let palette = if preview.cache.cover_id == Some(id) {
                        preview.cache.ambient
                    } else {
                        Cache::decode(&live.cover_bytes).ok().as_ref().map(extract_ambient)
                    };
                    preview.live_palette = Some((id, palette));
                }
            } else {
                preview.live_palette = None;
            }
            preview.live_palette.and_then(|(_, palette)| palette)
                .unwrap_or(ThemePalette::preset(Theme::Graphite))
        } else {
            preview.cache.target_theme(c)
        };
        let theme_moving = preview.theme.update(target, now);
        let tokens = preview.theme.tokens();
        let card = card_rect(c, m, render_scale);
        let lw = (card.right - card.left).max(0);
        let lh = (card.bottom - card.top).max(0);
        if lw == 0 || lh == 0 {
            return Ok(theme_moving || cover_moving);
        }
        let Some(count) = check_dib_budget(SIZE { cx: lw, cy: lh }, MAX_CARD_DIB_BYTES) else {
            return Err(Error::new(E_INVALIDARG, "Preview layer exceeds budget"));
        };
        let fonts = preview.fonts.as_ref().ok_or(E_FAIL)?;
        let has_cover = preview.cache.cover.is_some()
            && !sample.cover_bytes.is_empty()
            && preview.cache.cover_id == Some(CoverId::of(sample));
        let key = PreviewSteadyKey {
            appearance: AppearanceKey::new(c, tokens),
            render_scale_bits: render_scale.to_bits(),
            morph_bits: m.to_bits(),
            cover: has_cover.then(|| CoverId::of(sample)),
        };
        let text = [fonts.family.as_str(), sample.title.as_str(), sample.artist.as_str()];
        let hit = !cover_moving && !theme_moving && preview.matches(key, text, lw as u32, lh as u32, count);
        if !hit {
            preview.steady_key = None;
            let mut a = Animation::new();
            a.playing = true;
            a.mini = c.dock_mode.is_mini().then(|| mini::Frame::sample(c));
            a.dot.value = 1.0;
            a.progress = 0.42;
            a.bar.value = if c.progress_enabled { 1.0 } else { 0.0 };
            a.cover_shade.value = if c.spectrum_enabled { 1.0 } else { 0.0 };
            for (band, height) in a
                .bands
                .iter_mut()
                .zip([6., 10., 14., 8., 18., 12., 5., 9., 15., 7., 11., 4.])
            {
                band.value = height;
            }
            let layer = &mut preview.layer;
            layer.w = lw as u32;
            layer.h = lh as u32;
            if layer.pixels.len() != count {
                layer.pixels.clear();
                if layer.pixels.capacity() < count {
                    layer
                        .pixels
                        .try_reserve_exact(count)
                        .map_err(|_| Error::from(E_OUTOFMEMORY))?;
                }
                layer.pixels.resize(count, 0);
            } else {
                layer.pixels.fill(0);
            }
            preview.cache.draw(
                &mut Surface::from_image(layer),
                c,
                &tokens,
                Some(sample),
                fonts,
                render_scale,
                &a,
                m,
                &self.write,
                Some((-card.left as f32, -card.top as f32)),
            )?;
            if !cover_moving && !theme_moving {
                preview.steady_key = Some((key, text.map(str::to_owned)));
            }
        }
        let source = rect(0.0, 0.0, preview.layer.w as f32, preview.layer.h as f32);
        surf.blit_image_rect(&preview.layer, source, dst, 1.0);
        Ok(theme_moving || cover_moving)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_appearance_tracks_all_fourteen_effective_inputs() {
        let c = Config::default();
        let palette = ThemePalette::preset(c.theme);
        let key = AppearanceKey::new(&c, palette);
        assert!(key == AppearanceKey::new(&c, palette));
        let edits: [fn(&mut Config); 13] = [
            |c| c.width += 1, |c| c.height += 1, |c| c.island_width += 1,
            |c| c.dock_mode = DockMode::MiniRight, |c| c.card_style = CardStyle::Portrait,
            |c| c.mini_style = MiniStyle::Vinyl, |c| c.mini_scale += 0.1,
            |c| c.corner_radius += 1.0, |c| c.bg_alpha ^= 1, |c| c.title_size += 1.0,
            |c| c.artist_size += 1.0, |c| c.spectrum_enabled = !c.spectrum_enabled,
            |c| c.progress_enabled = !c.progress_enabled,
        ];
        for (i, edit) in edits.into_iter().enumerate() {
            let mut changed = c.clone();
            edit(&mut changed);
            assert!(key != AppearanceKey::new(&changed, palette), "appearance input {i}");
        }
        assert!(key != AppearanceKey::new(&c, ThemePalette { fg: palette.fg ^ 1, ..palette }));
        let mut clamped = c;
        clamped.width = MAX_WIDTH;
        clamped.height = MIN_HEIGHT;
        clamped.island_width = MIN_ISLAND_WIDTH;
        let at_limits = AppearanceKey::new(&clamped, palette);
        clamped.width += 1;
        clamped.height -= 1;
        clamped.island_width -= 1;
        assert!(at_limits == AppearanceKey::new(&clamped, palette));
    }

    #[test]
    fn live_and_preview_invalidate_on_their_own_inputs() {
        let c = Config::default();
        let appearance = AppearanceKey::new(&c, ThemePalette::preset(c.theme));
        let live = StaticKey {
            appearance, dib_size: (2, 3), scale_bits: 1.0f32.to_bits(), playing: true,
            has_cover: false, cover: None, order_mode: None, order_enabled: false,
        };
        let text = ["font", "title", "artist", "app"];
        let base = StaticBase { key: live, text: text.map(str::to_owned), pixels: vec![], controls_dynamic: false, masked: false };
        assert!(base.matches(live, text));
        for changed in [
            StaticKey { dib_size: (3, 2), ..live }, StaticKey { scale_bits: 1.5f32.to_bits(), ..live },
            StaticKey { playing: false, ..live }, StaticKey { has_cover: true, ..live },
            StaticKey { order_mode: Some(Order::Shuffle), ..live }, StaticKey { order_enabled: true, ..live },
        ] { assert!(!base.matches(changed, text)); }
        for i in 0..text.len() {
            let mut changed = text;
            changed[i] = "changed";
            assert!(!base.matches(live, changed));
        }

        let key = PreviewSteadyKey { appearance, render_scale_bits: 1.0f32.to_bits(), morph_bits: 0, cover: None };
        let text = ["font", "title", "artist"];
        let mut preview = PreviewState::new();
        preview.steady_key = Some((key, text.map(str::to_owned)));
        preview.layer = Image { w: 2, h: 3, pixels: vec![0; 6] };
        assert!(preview.matches(key, text, 2, 3, 6));
        assert!(!preview.matches(PreviewSteadyKey { morph_bits: 1.0f32.to_bits(), ..key }, text, 2, 3, 6));
        assert!(!preview.matches(PreviewSteadyKey { render_scale_bits: 1.5f32.to_bits(), ..key }, text, 2, 3, 6));
        assert!(!preview.matches(key, text, 3, 2, 6));
        assert!(!preview.matches(key, text, 2, 3, 5));
        for i in 0..text.len() {
            let mut changed = text;
            changed[i] = "changed";
            assert!(!preview.matches(key, changed, 2, 3, 6));
        }
    }
}
