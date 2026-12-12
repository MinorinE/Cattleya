mod animation;
mod cache;
mod card;
mod cover;
mod layout;
mod mini;
mod portrait;
mod surface;
mod text;
mod theme;

use crate::config::{CardStyle, Config, DockMode};
use crate::smtc::MediaSnapshot;
use std::time::Instant;
use windows::core::{w, Error, Result, PCWSTR};
use windows::Win32::Foundation::{BOOL, E_FAIL, HWND, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::DirectWrite::{DWriteCreateFactory, IDWriteFactory2, DWRITE_FACTORY_TYPE_SHARED};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

use self::animation::Animation;
use self::cache::StaticBase;
use self::cover::{CoverFade, CoverId};
use self::surface::MAX_CARD_DIB_BYTES;
use self::text::{ensure_fonts_for, FontCatalog, Fonts};
use self::theme::ThemeAnimator;

pub(crate) use self::animation::{shape_ease, Pace, Spring};
pub(crate) use self::mini::{audible, FRAME_PERIOD as MINI_PERIOD, PROGRESS_PERIOD};
pub(crate) use self::layout::{
    card_rect, card_size_within_budget, contains, effective_scale, hit_test, in_resize_grip, island_effective_scale,
    mini_base_width, over_toolbox, physical_size, progress_rect, ControlButton, ControlHit, PILL_HEIGHT, TASKBAR_HEIGHT,
};
pub(crate) use self::surface::{rect, Dib, Image, RectF, Surface};
pub(crate) use self::text::{rasterize_text, GlyphMask};
pub(crate) use self::theme::{contrast_ratio, ThemePalette};

struct Apartment(bool);
impl Apartment {
    unsafe fn enter() -> Result<Self> {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if hr == RPC_E_CHANGED_MODE {
            return Ok(Self(false));
        }
        hr.ok()?;
        Ok(Self(true))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

struct TitleMask {
    portrait: bool,
    text: String,
    room: f32,
    height: f32,
    mask: GlyphMask,
    width: f32,
    dot_offset: f32,
}

struct ArtistMask {
    text: String,
    width: f32,
    height: f32,
    mask: GlyphMask,
}

#[derive(Default)]
struct Cache {
    island_title: Option<(String, f32, f32, GlyphMask)>,
    island_artist: Option<(String, f32, f32, GlyphMask)>,
    title: Option<TitleMask>,
    artist: Option<ArtistMask>,
    cover_id: Option<CoverId>,
    attempted_cover: Option<CoverId>,
    cover: Option<Image>,
    fade: Option<CoverFade>,
    previous_click: Option<Instant>,
    ambient: Option<ThemePalette>,
    static_base: Option<StaticBase>,
}

impl Cache {
    fn clear_text(&mut self) {
        self.title = None;
        self.island_title = None;
        self.island_artist = None;
        self.artist = None;
    }

    fn clear_static_base(&mut self) {
        self.static_base = None;
    }
}

pub(crate) struct Renderer {
    suspended: bool,
    animation: Animation,
    mini: mini::Motion,
    mini_stamp: Option<mini::Stamp>,
    handoff: animation::Handoff,
    morph: Spring,
    theme: ThemeAnimator,
    cache: Cache,
    dib: Option<Dib>,
    fonts: Option<Fonts>,
    icon_family: PCWSTR,
    catalog: FontCatalog,
    write: IDWriteFactory2,
    _apartment: Apartment,
}

impl Renderer {
    pub unsafe fn new(initial: f32) -> Result<Self> {
        let apartment = Apartment::enter()?;
        let write = DWriteCreateFactory::<IDWriteFactory2>(DWRITE_FACTORY_TYPE_SHARED)?;
        let catalog = FontCatalog::new(&write)?;
        let mut collection = None;
        write.GetSystemFontCollection(&mut collection, false)?;
        let mut exists = BOOL::default();
        if let Some(collection) = collection {
            let mut index = 0;
            collection.FindFamilyName(w!("Segoe Fluent Icons"), &mut index, &mut exists)?;
        }
        let icon_family = if exists.as_bool() {
            w!("Segoe Fluent Icons")
        } else {
            w!("Segoe MDL2 Assets")
        };
        Ok(Self {
            suspended: false,
            animation: Animation::new(),
            mini: mini::Motion::new(Instant::now()),
            mini_stamp: None,
            handoff: animation::Handoff::fixed(initial == 1.0, Instant::now()),
            morph: Spring::fixed(initial, Instant::now()),
            theme: ThemeAnimator::new(),
            cache: Cache::default(),
            dib: None,
            fonts: None,
            icon_family,
            catalog,
            write,
            _apartment: apartment,
        })
    }

    pub fn open_at(&self) -> Instant { self.handoff.finish() }

    pub fn morph(&self) -> f32 {
        self.morph.value
    }

    pub(crate) fn reset_morph(&mut self, expanded: bool) {
        self.handoff = animation::Handoff::fixed(expanded, Instant::now());
        self.morph = Spring::fixed(if expanded { 1.0 } else { 0.0 }, Instant::now());
        self.cache.clear_static_base();
    }

    pub(crate) fn writer(&self) -> &IDWriteFactory2 {
        &self.write
    }

    pub(crate) unsafe fn resolve_font_family(&self, requested: &str) -> Result<(String, bool)> {
        let resolved = self.catalog.resolve_font_family(requested)?;
        Ok((resolved.family, resolved.is_fallback))
    }

    pub(crate) fn symbols(&self) -> PCWSTR {
        self.icon_family
    }

    pub(crate) fn suspend(&mut self) {
        self.suspended = true;
        self.mini.stop(Instant::now());
        self.mini_stamp = None;
        self.cache.fade = None;
        self.cache.previous_click = None;
        self.animation.reset_text();
        self.clear_static_cache();
    }

    pub(crate) fn record_navigation(&mut self, previous: bool) {
        self.cache.previous_click = previous.then(Instant::now);
    }

    pub fn clear_static_cache(&mut self) {
        self.cache.clear_static_base();
    }

    #[allow(clippy::too_many_arguments)]
    pub unsafe fn paint(
        &mut self,
        hwnd: HWND,
        c: &Config,
        dpi: u32,
        media: Option<&MediaSnapshot>,
        expanded: bool,
        hovered: Option<ControlButton>,
        pressed: Option<ControlButton>,
    ) -> Result<Pace> {
        let now = Instant::now();
        let old_morph = self.morph.value;
        self.cache.update_cover(media, c.cover_transition, !self.suspended, now);
        self.suspended = false;
        let cover_moving = self.cache.advance_cover(now);
        let target = self.cache.target_theme(c);
        let theme_moving = self.theme.update(target, now);
        let tokens = self.theme.tokens();
        self.animation.layers = None;
        let moving = if c.dock_mode.is_mini() {
            let (layers, active) = self.handoff.update(expanded, now);
            self.animation.layers = Some(layers);
            self.morph.value = layers.shape;
            active
        } else if c.dock_mode.is_free() {
            self.morph = Spring::fixed(1.0, now);
            false
        } else {
            self.morph.update(
                if expanded { 1.0 } else { 0.0 },
                if expanded { 24.0 } else { 18.0 },
                now,
            )
        };
        let folded = c.dock_mode.is_mini() && self.morph.value == 0.0 && !moving;
        let pace = if c.dock_mode == DockMode::Strip && self.morph.value == 0.0 && !moving {
            self.animation.reset_text();
            self.mini.stop(now);
            let (progress, pace) = mini::strip_sample(media, now);
            self.animation.progress = progress;
            if theme_moving { Pace::High } else { pace }
        } else if folded {
            self.animation.reset_text();
            let pace = self.mini.update(c, media, now);
            if theme_moving || cover_moving { Pace::Mini } else { pace }
        } else {
            self.mini.stop(now);
            let (tween, steady) = self.animation.update(c, media, self.morph.value, hovered, pressed);
            if let Some(progress) = crate::interaction::seek_preview(media) {
                self.animation.progress = progress;
            }
            if moving || tween || theme_moving || cover_moving {
                Pace::High
            } else if steady {
                Pace::Steady
            } else {
                Pace::Idle
            }
        };
        self.animation.mini = c.dock_mode.is_mini().then(|| self.mini.frame());
        let steady_media = media.filter(|_| {
            pace == Pace::Steady
                && self.animation.playing
                && hovered.is_none()
                && pressed.is_none()
                && self.morph.value == 1.0
                && self.animation.dot.value == 1.0
                && self.animation.glyph.value == 1.0
                && self.animation.order_mix.value == 1.0
                && self.animation.hover.iter().all(|sp| sp.value == 0.0)
                && self.animation.press.iter().all(|sp| sp.value == 0.0)
                && (c.card_style != CardStyle::Portrait
                    || self.animation.cover_shade.value
                        == if c.spectrum_enabled { 1.0 } else { 0.0 })
        });
        if steady_media.is_none() {
            self.clear_static_cache();
        }

        let scale = layout::effective_scale(c, dpi);
        let size = physical_size(c, scale);
        let stamp = (folded && !cover_moving && !theme_moving).then(|| {
            mini::Stamp::new(c, scale, tokens, self.cache.cover_id, self.mini.frame())
        });
        let mut damage = self.mini_stamp.take().zip(stamp.as_ref())
            .and_then(|(old, next)| next.damage(&old, c));
        if self.dib.as_ref().map(|d| d.size) != Some(size) {
            let next = Dib::new_with_budget(size, MAX_CARD_DIB_BYTES)?;
            self.clear_static_cache();
            self.dib = Some(next);
            damage = None;
        }
        if damage.is_some_and(|areas| areas.iter().all(Option::is_none)) {
            self.mini_stamp = stamp;
            return Ok(pace);
        }
        ensure_fonts_for(
            &self.write,
            &self.catalog,
            self.icon_family,
            &mut self.fonts,
            &mut self.cache,
            c,
            scale,
        )?;
        let (Some(dib), Some(fonts)) = (&mut self.dib, &self.fonts) else {
            return Err(Error::from(E_FAIL));
        };
        if let Some(areas) = damage {
            for area in areas.into_iter().flatten() {
                let mut surf = Surface::new(dib);
                surf.restrict_to(area);
                self.cache.draw(&mut surf, c, &tokens, media, fonts, scale, &self.animation,
                    self.morph.value, &self.write, None)?;
            }
        } else {
            let mut surf = Surface::new(dib);
            if let Some(media) = steady_media {
                self.cache.draw_steady(
                    &mut surf,
                    c,
                    &tokens,
                    media,
                    fonts,
                    size,
                    scale,
                    &self.animation,
                    &self.write,
                )?;
            } else {
                self.cache.draw(
                    &mut surf,
                    c,
                    &tokens,
                    media,
                    fonts,
                    scale,
                    &self.animation,
                    self.morph.value,
                    &self.write,
                    None,
                )?;
            }
        }
        let origin = if c.dock_mode.can_drag_folded() && self.morph.value != old_morph
            && !crate::interaction::is_dragging() {
            Some(crate::interaction::dock_frame_origin(hwnd, c, dpi, self.morph.value)?)
        } else { None };
        // Move and publish the matching pixels in one layered-window update.
        dib.present_at(hwnd, 255, origin.as_ref())?;
        self.mini_stamp = stamp;
        Ok(pace)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabling_the_toolbox_restores_the_exact_pixels_after_cache_reuse() -> Result<()> {
        unsafe {
            let mut renderer = Renderer::new(1.0)?;
            for card_style in CardStyle::ALL {
                for (dock_mode, morph) in [(DockMode::Floating, 1.0), (DockMode::IslandTop, 0.0)] {
                    let mut c = Config { card_style, dock_mode, bg_alpha: 0, ..Config::default() };
                    let scale = effective_scale(&c, 120);
                    let mut dib = Dib::new(physical_size(&c, scale))?;
                    ensure_fonts_for(&renderer.write, &renderer.catalog, renderer.icon_family,
                        &mut renderer.fonts, &mut renderer.cache, &c, scale)?;
                    let fonts = renderer.fonts.as_ref().ok_or(E_FAIL)?;
                    let tokens = ThemePalette::preset(c.theme);
                    let mut draw = |config: &Config| -> Result<Vec<u32>> {
                        let mut surface = Surface::new(&mut dib);
                        renderer.cache.draw(&mut surface, config, &tokens, None, fonts, scale,
                            &renderer.animation, morph, &renderer.write, None)?;
                        Ok(surface.pixels().to_vec())
                    };
                    let baseline = draw(&c)?;
                    c.enable_todo = true;
                    let with_tools = draw(&c)?;
                    assert!(with_tools != baseline);
                    c.enable_todo = false;
                    c.enable_clipboard = true;
                    assert!(draw(&c)? == with_tools);
                    c.enable_clipboard = false;
                    assert!(draw(&c)? == baseline);
                }
            }
        }
        Ok(())
    }
}
