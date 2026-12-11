mod animation;
mod layout;
mod mini;
mod portrait;
mod surface;
mod text;
mod theme;

use crate::config::{
    CardStyle, Config, CoverTransition, DockMode, MiniStyle, Theme, MAX_HEIGHT, MAX_ISLAND_WIDTH, MAX_WIDTH, MIN_HEIGHT,
    MIN_ISLAND_WIDTH, MIN_WIDTH,
};
use crate::smtc::{MediaSnapshot, Order};
use std::time::Instant;
use windows::core::{w, Error, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::{DirectWrite::*, Imaging::*};
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::SHCreateMemStream;

use self::animation::Animation;
use self::layout::{buttons, favorite_rect, canvas_size, expanded_size, geometry, island_width, lerp, mini_scale_ratio, scaled_size, smooth};
use self::surface::{check_dib_budget, lerp_rgb, MAX_CARD_DIB_BYTES};
use self::text::{font, FontCatalog, Fonts};
use self::theme::{extract_ambient, ThemeAnimator};

pub(crate) use self::animation::{shape_ease, Pace, Spring};
pub(crate) use self::mini::{audible, FRAME_PERIOD as MINI_PERIOD, PROGRESS_PERIOD};
pub(crate) use self::layout::{
    card_rect, card_size_within_budget, contains, effective_scale, hit_test, in_resize_grip,
    mini_base_width, physical_size, ControlButton, ControlHit, PILL_HEIGHT, TASKBAR_HEIGHT,
};
pub(crate) use self::surface::{rect, Dib, Image, RectF, Surface};
pub(crate) use self::text::{rasterize_layout, rasterize_text, GlyphMask};
pub(crate) use self::theme::ThemePalette;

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

#[derive(Clone, Copy, PartialEq, Eq)]
struct CoverId {
    hash: u64,
    len: usize,
}

impl CoverId {
    fn of(media: &MediaSnapshot) -> Self {
        Self {
            hash: media.cover_hash,
            len: media.cover_bytes.len(),
        }
    }
}

#[derive(PartialEq)]
struct StaticKey<S> {
    dib_w: i32,
    dib_h: i32,
    width: i32,
    height: i32,
    island_width: i32,
    scale_bits: u32,
    dock_mode: DockMode,
    card_style: CardStyle,
    mini_style: MiniStyle,
    mini_scale_ratio_bits: u32,
    corner_radius_bits: u32,
    palette: ThemePalette,
    bg_alpha: u8,
    font_family: S,
    title_size_bits: u32,
    artist_size_bits: u32,
    spectrum_enabled: bool,
    progress_enabled: bool,
    playing: bool,
    title: S,
    artist: S,
    app: S,
    has_cover: bool,
    cover_hash: u64,
    cover_len: usize,
    order_mode: Option<Order>,
    order_enabled: bool,
}

impl StaticKey<String> {
    fn as_borrowed(&self) -> StaticKey<&'_ str> {
        StaticKey {
            dib_w: self.dib_w,
            dib_h: self.dib_h,
            width: self.width,
            height: self.height,
            island_width: self.island_width,
            scale_bits: self.scale_bits,
            dock_mode: self.dock_mode,
            card_style: self.card_style,
            mini_style: self.mini_style,
            mini_scale_ratio_bits: self.mini_scale_ratio_bits,
            corner_radius_bits: self.corner_radius_bits,
            palette: self.palette,
            bg_alpha: self.bg_alpha,
            font_family: self.font_family.as_str(),
            title_size_bits: self.title_size_bits,
            artist_size_bits: self.artist_size_bits,
            spectrum_enabled: self.spectrum_enabled,
            progress_enabled: self.progress_enabled,
            playing: self.playing,
            title: self.title.as_str(),
            artist: self.artist.as_str(),
            app: self.app.as_str(),
            has_cover: self.has_cover,
            cover_hash: self.cover_hash,
            cover_len: self.cover_len,
            order_mode: self.order_mode,
            order_enabled: self.order_enabled,
        }
    }
}

impl<'a> StaticKey<&'a str> {
    fn into_owned(self) -> StaticKey<String> {
        StaticKey {
            dib_w: self.dib_w,
            dib_h: self.dib_h,
            width: self.width,
            height: self.height,
            island_width: self.island_width,
            scale_bits: self.scale_bits,
            dock_mode: self.dock_mode,
            card_style: self.card_style,
            mini_style: self.mini_style,
            mini_scale_ratio_bits: self.mini_scale_ratio_bits,
            corner_radius_bits: self.corner_radius_bits,
            palette: self.palette,
            bg_alpha: self.bg_alpha,
            font_family: self.font_family.to_owned(),
            title_size_bits: self.title_size_bits,
            artist_size_bits: self.artist_size_bits,
            spectrum_enabled: self.spectrum_enabled,
            progress_enabled: self.progress_enabled,
            playing: self.playing,
            title: self.title.to_owned(),
            artist: self.artist.to_owned(),
            app: self.app.to_owned(),
            has_cover: self.has_cover,
            cover_hash: self.cover_hash,
            cover_len: self.cover_len,
            order_mode: self.order_mode,
            order_enabled: self.order_enabled,
        }
    }
}

struct StaticBase {
    key: StaticKey<String>,
    pixels: Vec<u32>,
    controls_dynamic: bool,
    masked: bool,
}

fn horizontal_progress_bounds(c: &Config, size: SIZE, s: f32) -> (f32, f32) {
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

fn horizontal_controls_dynamic(c: &Config, size: SIZE, s: f32) -> bool {
    if !c.spectrum_enabled {
        return false;
    }
    let spectrum_right = (98.0 + 11.0 * 6.0 + 3.0) * s;
    buttons(size, s).any(|(_, (_, area))| area.left < spectrum_right + 1.0)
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

struct CoverFade {
    old: Image,
    style: CoverTransition,
    direction: f32,
    start: Instant,
    progress: f32,
}

impl CoverFade {
    fn advance(&mut self, now: Instant) -> bool {
        let x = now.saturating_duration_since(self.start).as_secs_f32() / 0.300;
        if x >= 1.0 { return false; }
        // Invert the Bezier x coordinate before evaluating its y coordinate.
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..16 {
            let u = (lo + hi) * 0.5;
            let v = 1.0 - u;
            if 0.6 * v * u + u * u * u < x { lo = u; } else { hi = u; }
        }
        let u = if x == 0.0 { 0.0 } else { (lo + hi) * 0.5 };
        let v = 1.0 - u;
        self.progress = 2.4 * v * v * u + 3.0 * v * u * u + u * u * u;
        true
    }

    fn draw(&self, surf: &mut Surface<'_>, new: &Image, tile: RectF, radius: f32, rotation: f32) {
        let p = self.progress;
        let q = 1.0 - p;
        let d = self.direction;
        let mut layer = |img: &Image, scale, angle, shift, alpha, reveal| {
            surf.blit_cover_layer(img, tile, radius, scale, angle + rotation, shift, alpha, reveal);
        };
        match self.style {
            CoverTransition::Lens => {
                layer(&self.old, 1.0 - 0.06*p, 0.0, 0.0, q, 1.0);
                layer(new, 1.0 + 0.14*q, 0.0, 0.0, p, 1.0);
            }
            CoverTransition::Push => {
                layer(&self.old, 1.0, 0.0, -0.6*p*d, 1.0 - 0.8*p, 1.0);
                layer(new, 1.0, 0.0, q*d, 1.0, 1.0);
            }
            CoverTransition::Swap => {
                let angle = std::f32::consts::FRAC_PI_4 * d;
                layer(&self.old, 1.0 - 0.28*p, -angle*p, 0.0, q, 1.0);
                layer(new, 1.0 - 0.28*q, angle*q, 0.0, p, 1.0);
            }
            CoverTransition::Shutter => {
                layer(&self.old, 1.0, 0.0, 0.0, 1.0 - 0.5*p, 1.0);
                layer(new, 1.0, 0.0, 0.0, 1.0, p);
            }
        }
    }
}

struct Cache {
    island_title: Option<(String, f32, f32, GlyphMask)>,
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
    fn new() -> Self {
        Self {
            island_title: None,
            title: None,
            artist: None,
            cover_id: None,
            attempted_cover: None,
            cover: None,
            fade: None,
            previous_click: None,
            ambient: None,
            static_base: None,
        }
    }

    fn clear_text(&mut self) {
        self.title = None;
        self.island_title = None;
        self.artist = None;
    }

    fn clear_static_base(&mut self) {
        self.static_base = None;
    }

    unsafe fn decode(bytes: &[u8]) -> Result<Image> {
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = SHCreateMemStream(Some(bytes)).ok_or_else(|| Error::from(E_OUTOFMEMORY))?;
        let decoder =
            wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?;
        let (mut fw, mut fh) = (0u32, 0u32);
        frame.GetSize(&mut fw, &mut fh)?;
        if fw == 0 || fh == 0 {
            return Err(Error::new(E_INVALIDARG, "Empty cover dimensions"));
        }
        let converter = wic.CreateFormatConverter()?;
        if fw > 256 || fh > 256 {
            let longest = u64::from(fw.max(fh));
            let scaled = |n: u32| ((u64::from(n) * 256 + longest / 2) / longest).max(1) as u32;
            let scaler = wic.CreateBitmapScaler()?;
            scaler.Initialize(
                &frame,
                scaled(fw),
                scaled(fh),
                WICBitmapInterpolationModeHighQualityCubic,
            )?;
            converter.Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
        } else {
            converter.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
        }
        let (mut w, mut h) = (0u32, 0u32);
        converter.GetSize(&mut w, &mut h)?;
        let count = (w as usize)
            .checked_mul(h as usize)
            .filter(|n| n.checked_mul(4).is_some())
            .ok_or(E_OUTOFMEMORY)?;
        let mut pixels = vec![0u32; count];
        let bytes_out = std::slice::from_raw_parts_mut(pixels.as_mut_ptr().cast::<u8>(), count * 4);
        converter.CopyPixels(std::ptr::null(), w * 4, bytes_out)?;
        Ok(Image { w, h, pixels })
    }

    unsafe fn update_cover(&mut self, media: Option<&MediaSnapshot>, style: CoverTransition, animate: bool, now: Instant) {
        let Some(m) = media.filter(|m| !m.cover_bytes.is_empty()) else {
            self.cover = None;
            self.cover_id = None;
            self.attempted_cover = None;
            self.ambient = None;
            self.fade = None;
            if media.is_none() { self.previous_click = None; }
            return;
        };
        // Metadata and thumbnail notifications can arrive in different snapshots.
        let id = Some(CoverId::of(m));
        if self.attempted_cover == id { return; }
        self.attempted_cover = id;
        if self.cover_id == id { return; }
        match Self::decode(&m.cover_bytes) {
            Ok(decoded) => {
                let previous = self.previous_click.take().is_some_and(|click|
                    now.saturating_duration_since(click).as_millis() < 2500);
                self.ambient = Some(extract_ambient(&decoded));
                self.fade = self.cover.replace(decoded).filter(|_| animate).map(|old| CoverFade {
                    old, style, direction: if previous { -1.0 } else { 1.0 },
                    start: Instant::now(), progress: 0.0,
                });
                self.cover_id = id;
            }
            Err(err) => crate::log(format_args!("WARN cover decode: {err}")),
        }
    }

    fn advance_cover(&mut self, now: Instant) -> bool {
        if self.fade.as_mut().is_some_and(|fade| fade.advance(now)) { return true; }
        self.fade = None;
        false
    }

    fn target_theme(&self, c: &Config) -> ThemePalette {
        if c.theme == Theme::Ambient {
            return self.ambient.unwrap_or(ThemePalette::preset(Theme::Graphite));
        }
        let preset = ThemePalette::preset(c.theme);
        ThemePalette { card: c.bg_color, fg: c.title_color, mut_fg: c.artist_color, ac: c.accent_color, ..preset }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw(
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
    unsafe fn draw_steady(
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
        let has_cover = self.cover.is_some();
        let key = StaticKey {
            dib_w: dib_size.cx,
            dib_h: dib_size.cy,
            width: c.width.clamp(MIN_WIDTH, MAX_WIDTH),
            height: c.height.clamp(MIN_HEIGHT, MAX_HEIGHT),
            island_width: c.island_width.clamp(MIN_ISLAND_WIDTH, MAX_ISLAND_WIDTH),
            scale_bits: s.to_bits(),
            dock_mode: c.dock_mode,
            card_style: c.card_style,
            mini_style: c.mini_style,
            mini_scale_ratio_bits: mini_scale_ratio(c).to_bits(),
            corner_radius_bits: c.corner_radius.to_bits(),
            palette: *tokens,
            bg_alpha: c.bg_alpha,
            font_family: fonts.family.as_str(),
            title_size_bits: c.title_size.to_bits(),
            artist_size_bits: c.artist_size.to_bits(),
            spectrum_enabled: c.spectrum_enabled,
            progress_enabled: c.progress_enabled,
            playing: a.playing,
            title: media.title.as_str(),
            artist: media.artist.as_str(),
            app: media.app.as_str(),
            has_cover,
            cover_hash: self.cover_id.map_or(0, |id| id.hash),
            cover_len: self.cover_id.map_or(0, |id| id.len),
            order_mode: a.order,
            order_enabled: media.order.next().is_some(),
        };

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
            .filter(|base| base.key.as_borrowed() == key)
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
                    key: key.into_owned(),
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

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_inner(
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
        let (lw, lh) = canvas_size(c);
        let expanded_cover = match c.card_style {
            CardStyle::Horizontal => 72.0,
            CardStyle::Portrait => portrait::COVER_SIZE,
        };
        let expanded_radius = match c.card_style {
            CardStyle::Horizontal => (slot.r_bottom - 12.0 * slot.k).min(12.0 * slot.k).max(2.0),
            CardStyle::Portrait => portrait::COVER_RADIUS * slot.k,
        };
        let folded = card_rect(c, 0.0, s);
        let folded_bounds = rect(folded.left as f32, folded.top as f32, folded.right as f32, folded.bottom as f32);
        let mini_cover = mini_plate.as_ref().map(|_| mini::Shape::new(c, folded_bounds, mini_scale));
        let mini_details = mini_plate.as_ref().map(|_| mini::Shape::new(c,
            rect(folded_bounds.left + ox, folded_bounds.top + oy, folded_bounds.right + ox, folded_bounds.bottom + oy), mini_scale));
        let (x0, y0, d0, r0) = if let Some(shape) = &mini_cover {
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
        let rotation = mini_cover.as_ref().zip(a.mini)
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

        surf.set_transform(1.0, ox, oy);
        if ac > 0.001 {
            if let Some((shape, frame)) = mini_details.as_ref().zip(a.mini) {
                shape.details(surf, c, tokens, frame, ac);
            }
        }
        if ac > 0.001 && island {
            let dx = pad + side - (x0 + d0) * s;
            let folded_left = x0 - 4.0;
            let cy = top + side * 0.5;
            if island {
                if let Some((_, _, _, mask)) = &self.island_title {
                    let tx = (folded_left + 44.0) * s + dx;
                    let ty = cy - title_h * 0.5;
                    let right = tx + title_w;
                    let right = if portrait { right.min(plate.right - 8.0 * s) } else { right };
                    surf.draw_card_mask(
                        mask,
                        tx,
                        ty,
                        rect(tx, ty, right, ty + title_h),
                        tokens.fg,
                        ac * a.text_alpha,
                        transparent,
                    );
                }
            }
            if media.is_some() {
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
        let artist = media.map_or("等待媒体播放", |m| {
            if m.artist.is_empty() {
                &m.app
            } else {
                &m.artist
            }
        });
        let artist_w = (right - left).max(0.0);
        if artist_w > 0.0 && artist_h > 0.0 {
            if !self.artist.as_ref().is_some_and(|a| {
                a.text == artist && a.width == artist_w && a.height == artist_h
            }) {
                let mask = rasterize_text(write, artist, &fonts.artist, artist_w, artist_h)?;
                self.artist = Some(ArtistMask {
                    text: artist.to_owned(),
                    width: artist_w,
                    height: artist_h,
                    mask,
                });
            }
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
fn draw_horizontal_dynamic(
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
fn draw_controls(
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

#[derive(PartialEq)]
struct PreviewSteadyKey<S> {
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
    font_family: S,
    title_size_bits: u32,
    artist_size_bits: u32,
    spectrum_enabled: bool,
    progress_enabled: bool,
    render_scale_bits: u32,
    morph_bits: u32,
    has_cover: bool,
    cover_hash: u64,
    cover_len: usize,
    title: S,
    artist: S,
    layer_w: u32,
    layer_h: u32,
}

impl PreviewSteadyKey<String> {
    fn as_borrowed(&self) -> PreviewSteadyKey<&'_ str> {
        PreviewSteadyKey {
            width: self.width,
            height: self.height,
            island_width: self.island_width,
            dock_mode: self.dock_mode,
            card_style: self.card_style,
            mini_style: self.mini_style,
            mini_scale_ratio_bits: self.mini_scale_ratio_bits,
            corner_radius_bits: self.corner_radius_bits,
            palette: self.palette,
            bg_alpha: self.bg_alpha,
            font_family: self.font_family.as_str(),
            title_size_bits: self.title_size_bits,
            artist_size_bits: self.artist_size_bits,
            spectrum_enabled: self.spectrum_enabled,
            progress_enabled: self.progress_enabled,
            render_scale_bits: self.render_scale_bits,
            morph_bits: self.morph_bits,
            has_cover: self.has_cover,
            cover_hash: self.cover_hash,
            cover_len: self.cover_len,
            title: self.title.as_str(),
            artist: self.artist.as_str(),
            layer_w: self.layer_w,
            layer_h: self.layer_h,
        }
    }
}

impl PreviewSteadyKey<&'_ str> {
    fn into_owned(self) -> PreviewSteadyKey<String> {
        PreviewSteadyKey {
            width: self.width,
            height: self.height,
            island_width: self.island_width,
            dock_mode: self.dock_mode,
            card_style: self.card_style,
            mini_style: self.mini_style,
            mini_scale_ratio_bits: self.mini_scale_ratio_bits,
            corner_radius_bits: self.corner_radius_bits,
            palette: self.palette,
            bg_alpha: self.bg_alpha,
            font_family: self.font_family.to_owned(),
            title_size_bits: self.title_size_bits,
            artist_size_bits: self.artist_size_bits,
            spectrum_enabled: self.spectrum_enabled,
            progress_enabled: self.progress_enabled,
            render_scale_bits: self.render_scale_bits,
            morph_bits: self.morph_bits,
            has_cover: self.has_cover,
            cover_hash: self.cover_hash,
            cover_len: self.cover_len,
            title: self.title.to_owned(),
            artist: self.artist.to_owned(),
            layer_w: self.layer_w,
            layer_h: self.layer_h,
        }
    }
}

struct PreviewState {
    theme: ThemeAnimator,
    live_palette: Option<(CoverId, Option<ThemePalette>)>,
    cache: Cache,
    fonts: Option<Fonts>,
    layer: Image,
    steady_key: Option<PreviewSteadyKey<String>>,
}

impl PreviewState {
    fn new() -> Self {
        Self {
            theme: ThemeAnimator::new(),
            live_palette: None,
            cache: Cache::new(),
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

unsafe fn ensure_fonts_for(
    write: &IDWriteFactory2,
    catalog: &FontCatalog,
    icon_family: PCWSTR,
    slot: &mut Option<Fonts>,
    cache: &mut Cache,
    c: &Config,
    scale: f32,
) -> Result<()> {
    let scale_bits = scale.to_bits();
    let (title_size, artist_size) = match c.card_style {
        CardStyle::Horizontal => (c.title_size, c.artist_size),
        CardStyle::Portrait => (portrait::TITLE_SIZE, portrait::ARTIST_SIZE),
    };
    let sizes = (title_size.to_bits(), artist_size.to_bits());
    let requested = c.effective_font_family();
    if slot
        .as_ref()
        .map(|f| (f.scale_bits, f.requested.as_str(), f.sizes))
        != Some((scale_bits, requested, sizes))
    {
        cache.clear_text();
        cache.clear_static_base();
        let resolved = catalog.resolve_font_family(requested)?;
        let name = HSTRING::from(resolved.family.as_str());
        let family = PCWSTR(name.as_ptr());
        let title = font(
            write,
            family,
            Some(resolved.collection),
            title_size * scale,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            false,
        )?;
        let artist = font(
            write,
            family,
            Some(resolved.collection),
            artist_size * scale,
            DWRITE_FONT_WEIGHT_NORMAL,
            false,
        )?;
        let main_fmt = font(
            write,
            icon_family,
            None,
            20.0 * scale,
            DWRITE_FONT_WEIGHT_NORMAL,
            true,
        )?;
        let note_fmt = font(
            write,
            icon_family,
            None,
            24.0 * scale,
            DWRITE_FONT_WEIGHT_NORMAL,
            true,
        )?;
        let icon_fmt = font(
            write,
            icon_family,
            None,
            16.0 * scale,
            DWRITE_FONT_WEIGHT_NORMAL,
            true,
        )?;
        let btn = 32.0 * scale;
        let icon = |symbol: &str| rasterize_text(write, symbol, &icon_fmt, btn, btn);
        let favorite_mask = icon("\u{EB51}")?;
        let order_masks = [icon("\u{E8EE}")?, icon("\u{E8ED}")?, icon("\u{E8B1}")?];
        let prev_mask = rasterize_text(write, "\u{E892}", &icon_fmt, btn, btn)?;
        let next_mask = rasterize_text(write, "\u{E893}", &icon_fmt, btn, btn)?;
        let play_mask = rasterize_text(write, "\u{E768}", &main_fmt, btn, btn)?;
        let pause_mask = rasterize_text(write, "\u{E769}", &main_fmt, btn, btn)?;
        let note_mask = rasterize_text(write, "\u{E8D6}", &note_fmt, 72.0 * scale, 72.0 * scale)?;
        *slot = Some(Fonts {
            scale_bits,
            requested: requested.to_owned(),
            family: resolved.family,
            sizes,
            title,
            artist,
            favorite_mask,
            order_masks,
            prev_mask,
            next_mask,
            play_mask,
            pause_mask,
            note_mask,
        });
    }
    Ok(())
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
    preview: Option<PreviewState>,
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
            cache: Cache::new(),
            dib: None,
            fonts: None,
            preview: None,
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

    pub(crate) unsafe fn snapshot_rect(&self, src: RECT) -> Result<Image> {
        let dib = self.dib.as_ref().ok_or(E_FAIL)?;
        let x0 = src.left.clamp(0, dib.size.cx);
        let y0 = src.top.clamp(0, dib.size.cy);
        let x1 = src.right.clamp(x0, dib.size.cx);
        let y1 = src.bottom.clamp(y0, dib.size.cy);
        let w = (x1 - x0) as usize;
        let h = (y1 - y0) as usize;
        if w == 0 || h == 0 {
            return Err(Error::new(E_INVALIDARG, "Empty snapshot rect"));
        }
        let count = w.checked_mul(h).ok_or(E_OUTOFMEMORY)?;
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(count)
            .map_err(|_| Error::from(E_OUTOFMEMORY))?;
        let stride = dib.size.cx as usize;
        let all = std::slice::from_raw_parts(dib.pixels, stride * dib.size.cy as usize);
        for y in y0 as usize..y1 as usize {
            let row = &all[y * stride + x0 as usize..y * stride + x1 as usize];
            pixels.extend_from_slice(row);
        }
        Ok(Image {
            w: w as u32,
            h: h as u32,
            pixels,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn preview(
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
            width: c.width.clamp(MIN_WIDTH, MAX_WIDTH),
            height: c.height.clamp(MIN_HEIGHT, MAX_HEIGHT),
            island_width: c.island_width.clamp(MIN_ISLAND_WIDTH, MAX_ISLAND_WIDTH),
            dock_mode: c.dock_mode,
            card_style: c.card_style,
            mini_style: c.mini_style,
            mini_scale_ratio_bits: mini_scale_ratio(c).to_bits(),
            corner_radius_bits: c.corner_radius.to_bits(),
            palette: tokens,
            bg_alpha: c.bg_alpha,
            font_family: fonts.family.as_str(),
            title_size_bits: c.title_size.to_bits(),
            artist_size_bits: c.artist_size.to_bits(),
            spectrum_enabled: c.spectrum_enabled,
            progress_enabled: c.progress_enabled,
            render_scale_bits: render_scale.to_bits(),
            morph_bits: m.to_bits(),
            has_cover,
            cover_hash: if has_cover { sample.cover_hash } else { 0 },
            cover_len: if has_cover { sample.cover_bytes.len() } else { 0 },
            title: sample.title.as_str(),
            artist: sample.artist.as_str(),
            layer_w: lw as u32,
            layer_h: lh as u32,
        };
        let hit = !cover_moving && !theme_moving && preview
            .steady_key
            .as_ref()
            .is_some_and(|cached| cached.as_borrowed() == key)
            && preview.layer.w == lw as u32
            && preview.layer.h == lh as u32
            && preview.layer.pixels.len() == count;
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
                preview.steady_key = Some(key.into_owned());
            }
        }
        let source = rect(0.0, 0.0, preview.layer.w as f32, preview.layer.h as f32);
        surf.blit_image_rect(&preview.layer, source, dst, 1.0);
        Ok(theme_moving || cover_moving)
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
        let pace = if folded {
            self.animation.reset_text();
            let pace = self.mini.update(c, media, now);
            if theme_moving || cover_moving { Pace::Mini } else { pace }
        } else {
            self.mini.stop(now);
            let (tween, steady) = self.animation.update(c, media, self.morph.value, hovered, pressed);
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
        dib.present_alpha(hwnd, 255)?;
        self.mini_stamp = stamp;
        Ok(pace)
    }
}
