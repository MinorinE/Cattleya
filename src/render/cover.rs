use super::surface::{Image, RectF, Surface};
use super::theme::{extract_ambient, ThemePalette};
use super::Cache;
use crate::config::{Config, CoverTransition, Theme};
use crate::smtc::MediaSnapshot;
use std::sync::Arc;
use std::time::Instant;
use windows::core::{Error, Result};
use windows::Win32::Foundation::{E_INVALIDARG, E_OUTOFMEMORY};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct CoverId {
    hash: u64,
    len: usize,
}

impl CoverId {
    pub(super) fn of(media: &MediaSnapshot) -> Self {
        Self {
            hash: media.cover_hash,
            len: media.thumbnail.len,
        }
    }
}

pub(super) struct CoverFade {
    old: Arc<Image>,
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

    pub(super) fn draw(&self, surf: &mut Surface<'_>, new: &Image, tile: RectF, radius: f32, rotation: f32) {
        let p = self.progress;
        let q = 1.0 - p;
        let d = self.direction;
        let mut layer = |img: &Image, scale, angle, shift, alpha, reveal| {
            let angle = angle + rotation;
            if angle == 0.0 && scale == 1.0 && shift == 0.0 && reveal == 1.0 {
                surf.blit_cover(img, tile, radius, alpha);
            } else {
                surf.blit_cover_layer(img, tile, radius, scale, angle, shift, alpha, reveal);
            }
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

const ICON_PNG: &[u8] = include_bytes!("../../assets/cattleya-icon.png");

pub(crate) unsafe fn app_image(size: u32) -> Result<Image> {
    // Class registration runs before Renderer::new establishes its apartment.
    Image::from_embedded_png(ICON_PNG, size)
}

impl Image {
    pub(crate) unsafe fn from_embedded_png(bytes: &'static [u8], limit: u32) -> Result<Self> {
        let _apartment = super::Apartment::enter()?;
        Cache::decode(bytes, limit)
    }
}

impl Cache {
    unsafe fn decode(bytes: &[u8], limit: u32) -> Result<Image> {
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        // WIC reads this borrowed slice only until CopyPixels returns. Drop
        // the stream and all dependent COM objects before releasing the bytes.
        let stream = wic.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let decoder =
            wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?;
        let (mut fw, mut fh) = (0u32, 0u32);
        frame.GetSize(&mut fw, &mut fh)?;
        if fw == 0 || fh == 0 {
            return Err(Error::new(E_INVALIDARG, "Empty cover dimensions"));
        }
        let converter = wic.CreateFormatConverter()?;
        if fw > limit || fh > limit {
            let longest = u64::from(fw.max(fh));
            let scaled = |n: u32| ((u64::from(n) * u64::from(limit) + longest / 2) / longest).max(1) as u32;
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

    pub(super) unsafe fn update_cover(&mut self, media: Option<&MediaSnapshot>, style: CoverTransition, animate: bool, now: Instant) {
        let Some(m) = media.filter(|m| m.thumbnail.len != 0) else {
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
        let decoded = m.thumbnail.image(|bytes| {
            if self.cover_id == id { return self.cover.clone(); }
            if self.attempted_cover == id { return None; }
            match Self::decode(bytes, 256) {
                Ok(image) => Some(Arc::new(image)),
                Err(err) => {
                    crate::log(format_args!("WARN cover decode: {err}"));
                    None
                }
            }
        });
        if self.attempted_cover == id { return; }
        self.attempted_cover = id;
        if self.cover_id == id { return; }
        if let Some(decoded) = decoded {
            let previous = self.previous_click.take().is_some_and(|click|
                now.saturating_duration_since(click).as_millis() < 2500);
            self.placeholder = None;
            self.ambient = Some(extract_ambient(&decoded));
            self.fade = self.cover.replace(decoded).filter(|_| animate).map(|old| CoverFade {
                old, style, direction: if previous { -1.0 } else { 1.0 },
                start: Instant::now(), progress: 0.0,
            });
            self.cover_id = id;
        }
    }

    pub(super) fn advance_cover(&mut self, now: Instant) -> bool {
        if self.fade.as_mut().is_some_and(|fade| fade.advance(now)) { return true; }
        self.fade = None;
        false
    }

    pub(super) fn target_theme(&self, c: &Config) -> ThemePalette {
        if c.theme == Theme::Taskbar {
            return super::taskbar_palette();
        }
        if c.theme == Theme::Ambient {
            return self.ambient.unwrap_or(ThemePalette::preset(Theme::Graphite));
        }
        let preset = ThemePalette::preset(c.theme);
        ThemePalette { card: c.bg_color, fg: c.title_color, mut_fg: c.artist_color, ac: c.accent_color, ..preset }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::Apartment;

    fn snapshot(hash: u64, bytes: &[u8]) -> MediaSnapshot {
        MediaSnapshot {
            track_id: 0, ncm_id: None, liked: None, order: Default::default(), timeline: None, app: String::new(), status: "",
            title: String::new(), artist: String::new(), album: String::new(),
            cover_hash: hash, thumbnail: Arc::new(crate::smtc::Thumbnail::new(bytes.to_vec())),
        }
    }

    #[test]
    fn embedded_icon_decodes_and_group_resource_loads() -> Result<()> {
        unsafe {
            let _apartment = Apartment::enter()?;
            for size in [32, 256] {
                let img = app_image(size)?;
                assert_eq!((img.w, img.h), (size, size));
                assert!(img.pixels.contains(&0));
                assert!(img.pixels.iter().any(|&p| p >> 24 == 255));
            }
            let module = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?;
            crate::desktop::resource_icon(module.into())?;
        }
        Ok(())
    }

    #[test]
    fn bad_cover_is_not_retried_and_last_good_pixels_survive() -> Result<()> {
        // A one-pixel, uncompressed 24-bit BMP. No filesystem or media session needed.
        let mut bmp = [0u8; 58];
        bmp[..2].copy_from_slice(b"BM");
        for (offset, value) in [(2, 58u8), (10, 54), (14, 40), (18, 1), (22, 1), (26, 1), (28, 24)] {
            bmp[offset] = value;
        }
        bmp[54..57].copy_from_slice(&[0x33, 0x22, 0x11]);
        let good = snapshot(1, &bmp);
        let bad = snapshot(2, &[0; 58]);
        let repeat = snapshot(2, &bmp); // same identity as bad: would succeed if retried
        let next = snapshot(3, &bmp);
        let _apartment = unsafe { Apartment::enter()? };
        let mut cache = Cache { placeholder: Some(unsafe { app_image(256)? }), ..Default::default() };
        let update = |m: &MediaSnapshot, cache: &mut Cache| unsafe {
            cache.update_cover(Some(m), CoverTransition::Lens, true, Instant::now());
        };
        update(&good, &mut cache);
        assert!(cache.cover.as_ref().is_some_and(|img| img.pixels.as_slice() == [0xff112233]));
        let ambient = cache.ambient;
        for m in [&bad, &repeat] {
            update(m, &mut cache);
            assert!(cache.cover_id == Some(CoverId::of(&good)));
            assert!(cache.attempted_cover == Some(CoverId::of(&bad)));
            assert!(cache.cover.as_ref().is_some_and(|img| img.pixels.as_slice() == [0xff112233]));
            assert_eq!(cache.ambient, ambient);
            assert!(cache.fade.is_none());
        }
        update(&next, &mut cache);
        assert!(cache.cover_id == Some(CoverId::of(&next)) && cache.fade.is_some());
        assert!(cache.placeholder.is_none());
        unsafe { cache.update_cover(None, CoverTransition::Lens, true, Instant::now()); }
        assert!(cache.cover.is_none() && cache.fade.is_none());
        assert!(cache.placeholder.is_none()); // the next visible draw recreates it
        Ok(())
    }
}
