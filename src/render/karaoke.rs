//! One transparent D2D tile per visible timed line. The card's static base
//! excludes this tile, so advancing a word never invalidates the background.
use super::{text::TextStyle, Caption, Image, RectF, Surface, ThemePalette};
use crate::lyrics::LyricLine;
use std::time::{Duration, Instant};
use windows::core::Result;
use windows::Win32::Graphics::{
    Direct2D::{Common::*, *}, DirectWrite::*, Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM, Imaging::*,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

struct Interval {
    start: i64,
    end: i64,
    left: f32,
    right: f32,
}

fn position(words: &[Interval], ms: i64) -> f32 {
    let i = words.partition_point(|w| w.end <= ms);
    match words.get(i) {
        Some(w) if ms >= w.start =>
            w.left + (w.right - w.left) * ((ms - w.start) as f32 / (w.end - w.start) as f32),
        _ if i == 0 => 0.0,
        _ => words[i - 1].right,
    }
}

// Invert the interpolation to sleep through holds, spaces and subpixel steps.
fn next_pixel(words: &[Interval], ms: i64, drawn: f32) -> Option<i64> {
    let target = drawn + 1.0;
    let i = words.partition_point(|w| w.end <= ms);
    let w = words[i..].iter().find(|w| w.right >= target)?;
    if w.left >= target { return Some(w.start); }
    let fraction = (target - w.left) / (w.right - w.left);
    Some(w.start + (fraction * (w.end - w.start) as f32).ceil() as i64)
}

struct Tile {
    key: (f32, f32, f32, bool),
    layout: IDWriteTextLayout,
    words: Vec<Interval>,
    bitmap: IWICBitmap,
    target: ID2D1RenderTarget,
    brush: ID2D1SolidColorBrush,
    image: Image,
    drawn: Option<(Instant, f32, u32, u32)>,
}

impl Tile {
    unsafe fn new(write: &IDWriteFactory2, style: &TextStyle, line: &LyricLine,
        key: (f32, f32, f32, bool)) -> Result<Self> {
        let (width, height, em, center) = key;
        let units: Vec<_> = line.text.encode_utf16().collect();
        let layout = style.layout(write, &units, width, height)?;
        layout.SetFontSize(em, DWRITE_TEXT_RANGE { startPosition: 0, length: units.len() as u32 })?;
        if center { layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?; }
        let hit = |offset, trailing: bool| -> Result<f32> {
            let mut x = 0.0;
            layout.HitTestTextPosition(offset, trailing, &mut x, &mut 0.0, &mut DWRITE_HIT_TEST_METRICS::default())?;
            Ok(x.clamp(0.0, width))
        };
        let mut words = Vec::with_capacity(line.words.len());
        let (mut byte, mut offset) = (0, 0u32);
        for w in line.words.iter() {
            offset += line.text[byte..w.byte_start].encode_utf16().count() as u32;
            let left = hit(offset, false)?;
            offset += line.text[w.byte_start..w.byte_end].encode_utf16().count() as u32;
            let right = hit(offset - 1, true)?;
            words.push(Interval { start: w.start_ms, end: w.end_ms, left, right });
            byte = w.byte_end;
        }
        let (w, h) = (width.ceil() as u32, height.ceil() as u32);
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let bitmap = wic.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
        let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let target = factory.CreateWicBitmapRenderTarget(&bitmap, &D2D1_RENDER_TARGET_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0, dpiY: 96.0, ..Default::default()
        })?;
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let brush = target.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)?;
        let image = Image { w, h, pixels: vec![0; (w * h) as usize] };
        Ok(Self { key, layout, words, bitmap, target, brush, image, drawn: None })
    }

    unsafe fn raster(&mut self, x: f32, colors: &ThemePalette) -> Result<()> {
        let (width, bottom, ..) = self.key;
        self.target.BeginDraw();
        self.target.Clear(None);
        for (left, right, rgb) in [(0.0, x, colors.ac), (x, width, colors.mut_fg)] {
            let channel = |shift: u32| ((rgb >> shift) & 255) as f32 / 255.0;
            self.brush.SetColor(&D2D1_COLOR_F { r: channel(16), g: channel(8), b: channel(0), a: 1.0 });
            self.target.PushAxisAlignedClip(&D2D_RECT_F { left, top: 0.0, right, bottom }, D2D1_ANTIALIAS_MODE_ALIASED);
            self.target.DrawTextLayout(D2D_POINT_2F::default(), &self.layout, &self.brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            self.target.PopAxisAlignedClip();
        }
        self.target.EndDraw(None, None)?;
        let pixels = &mut self.image.pixels;
        let bytes = std::slice::from_raw_parts_mut(pixels.as_mut_ptr().cast(), pixels.len() * 4);
        self.bitmap.CopyPixels(std::ptr::null(), self.image.w * 4, bytes)
    }
}

#[derive(Default)]
pub(super) struct Karaoke {
    pub(super) time: Option<(Instant, i64)>,
    pub(super) next: Option<Instant>,
    pub(super) placement: Option<(RectF, RectF, f32)>,
    tile: Option<Tile>,
}

impl Karaoke {
    pub(super) unsafe fn place(&mut self, caption: &Option<Caption>, surf: &Surface<'_>,
        write: &IDWriteFactory2, style: &TextStyle, band: RectF, em: f32, center: bool, alpha: f32,
    ) -> Result<bool> {
        if self.time.is_none() { return Ok(false); }
        let Some(Caption::Line { line, .. }) = caption else { return Ok(false) };
        // Moving the band can change the last bits of a subtracted width.
        let dip = |v: f32| (v * 64.0).round() / 64.0;
        let key = (dip(band.right - band.left), dip(band.bottom - band.top), em, center);
        if !self.tile.as_ref().is_some_and(|tile| tile.key == key) {
            self.tile = Some(Tile::new(write, style, line, key)?);
        }
        self.placement = Some(surf.overlay(band, alpha));
        Ok(true)
    }

    pub(super) unsafe fn draw(&mut self, surf: &mut Surface<'_>, colors: &ThemePalette) -> Result<()> {
        let (Some((now, ms)), Some(tile), Some((area, clip, alpha))) =
            (self.time, self.tile.as_mut(), self.placement) else { return Ok(()) };
        let x = position(&tile.words, ms);
        let (at, drawn) = match tile.drawn {
            Some((at, old, ac, base)) if crate::frame::hold_pixel(now - at, x - old) => {
                if (ac, base) != (colors.ac, colors.mut_fg) { tile.raster(old, colors)?; }
                (at, old)
            }
            _ => {
                tile.raster(x, colors)?;
                (now, x)
            }
        };
        tile.drawn = Some((at, drawn, colors.ac, colors.mut_fg));
        let due = if (drawn - x).abs() >= 1.0 { Some(ms) } else { next_pixel(&tile.words, ms, drawn) };
        self.next = due.map(|t| (now + Duration::from_millis((t - ms).max(0) as u64))
            .max(at + crate::frame::KARAOKE_PERIOD));
        surf.set_clip(clip);
        surf.blit_cover(&tile.image, area, 0.0, alpha);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_syllables_and_gaps_sleep_until_the_next_whole_pixel() {
        let words = [
            Interval { start: 100, end: 1100, left: 0.0, right: 10.0 },
            Interval { start: 1500, end: 1600, left: 14.0, right: 34.0 },
        ];
        assert_eq!(position(&words, 600), 5.0);
        assert_eq!(next_pixel(&words, 600, 5.0), Some(700));
        assert_eq!(position(&words, 1400), 10.0);
        assert_eq!(next_pixel(&words, 1400, 10.0), Some(1500));
        assert_eq!(position(&words, 1550), 24.0);
        assert_eq!(next_pixel(&words, 1600, 34.0), None);
    }
}
