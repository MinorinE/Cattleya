//! One transparent D2D tile per visible highlighted or scrolling line. The static base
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

// A whole line is one interval on the same pixel clock as a sung word.
fn glide(start: i64, end: Option<i64>, distance: f32) -> Interval {
    let start = start + 500;
    let duration = end.map_or_else(|| (distance * 1000.0 / 45.0).ceil() as i64,
        |end| (end - start).max((distance * 1000.0 / 90.0).ceil() as i64));
    Interval { start, end: start + duration, left: 0.0, right: distance }
}

#[derive(Clone, Copy)]
struct Cursor {
    highlight: f32,
    scroll: f32,
}

impl Cursor {
    fn follow(highlight: f32, width: f32, max_scroll: f32) -> Self {
        Self { highlight, scroll: (highlight - width * 0.60).clamp(0.0, max_scroll) }
    }

    fn delta(self, old: Self) -> f32 {
        (self.highlight - old.highlight).abs().max((self.scroll - old.scroll).abs())
    }
}

fn fade_edges(image: &mut Image, scroll: f32, max_scroll: f32, fade: f32) {
    let (left, right) = (scroll > 0.5, scroll < max_scroll - 0.5);
    if !left && !right { return; }
    let width = image.w as usize;
    for x in 0..(fade.ceil() as usize).min(width / 2) {
        let k = (x as f32 * 256.0 / fade).round() as u16;
        let dim = |p: u32| u32::from_le_bytes(p.to_le_bytes().map(|v| ((u16::from(v) * k + 128) >> 8) as u8));
        for row in image.pixels.chunks_exact_mut(width) {
            if left { row[x] = dim(row[x]); }
            if right { row[width - 1 - x] = dim(row[width - 1 - x]); }
        }
    }
}

type Key = (f32, f32, f32, bool, f32);

struct Tile {
    max_scroll: f32,
    timed: bool,
    layout: IDWriteTextLayout,
    words: Vec<Interval>,
    bitmap: IWICBitmap,
    target: ID2D1RenderTarget,
    brush: ID2D1SolidColorBrush,
    image: Image,
    drawn: Option<(Instant, Cursor, u32, u32)>,
}

impl Tile {
    unsafe fn new(write: &IDWriteFactory2, style: &TextStyle, line: &LyricLine,
        key: Key, highlight: bool) -> Result<Option<Self>> {
        let (width, height, em, center, _) = key;
        let units: Vec<_> = line.text.encode_utf16().collect();
        // TextStyle already disables wrapping. Remove its ellipsis before shaping.
        let layout = style.layout(write, &units, 1_000_000.0, height)?;
        layout.SetTrimming(&DWRITE_TRIMMING::default(), None)?;
        layout.SetFontSize(em, DWRITE_TEXT_RANGE { startPosition: 0, length: units.len() as u32 })?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut metrics)?;
        let text_w = metrics.widthIncludingTrailingWhitespace;
        let max_scroll = (text_w - width).max(0.0);
        let timed = highlight && !line.words.is_empty();
        if max_scroll == 0.0 {
            if !timed { return Ok(None); }
            layout.SetMaxWidth(width)?;
            if center { layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?; }
        } else {
            layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        }
        let hit = |offset, trailing: bool| -> Result<f32> {
            let mut x = 0.0;
            layout.HitTestTextPosition(offset, trailing, &mut x, &mut 0.0, &mut DWRITE_HIT_TEST_METRICS::default())?;
            Ok(x.clamp(0.0, width.max(text_w)))
        };
        let mut words = if timed { Vec::with_capacity(line.words.len()) }
            else { vec![glide(line.at_ms, line.end_ms, max_scroll)] };
        let (mut byte, mut offset) = (0, 0u32);
        for w in if timed { line.words.as_ref() } else { &[] } {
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
        Ok(Some(Self { max_scroll, timed, layout, words, bitmap, target, brush, image, drawn: None }))
    }

    unsafe fn raster(&mut self, cursor: Cursor, key: Key, ac: u32, base: u32) -> Result<()> {
        let (width, bottom, _, _, scale) = key;
        let x = (cursor.highlight - cursor.scroll).clamp(0.0, width);
        self.target.BeginDraw();
        self.target.Clear(None);
        for (left, right, rgb) in [(0.0, x, ac), (x, width, base)] {
            if left >= right { continue; }
            let channel = |shift: u32| ((rgb >> shift) & 255) as f32 / 255.0;
            self.brush.SetColor(&D2D1_COLOR_F { r: channel(16), g: channel(8), b: channel(0), a: 1.0 });
            self.target.PushAxisAlignedClip(&D2D_RECT_F { left, top: 0.0, right, bottom }, D2D1_ANTIALIAS_MODE_ALIASED);
            self.target.DrawTextLayout(D2D_POINT_2F { x: -cursor.scroll, y: 0.0 }, &self.layout, &self.brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            self.target.PopAxisAlignedClip();
        }
        self.target.EndDraw(None, None)?;
        let pixels = &mut self.image.pixels;
        let bytes = std::slice::from_raw_parts_mut(pixels.as_mut_ptr().cast(), pixels.len() * 4);
        self.bitmap.CopyPixels(std::ptr::null(), self.image.w * 4, bytes)?;
        if self.max_scroll > 0.0 {
            fade_edges(&mut self.image, cursor.scroll, self.max_scroll, 12.0 * scale);
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Karaoke {
    pub(super) time: Option<(Instant, i64)>,
    pub(super) next: Option<Instant>,
    pub(super) placement: Option<(RectF, RectF, f32)>,
    pub(super) highlight: bool,
    key: Option<Key>,
    tile: Option<Tile>,
}

impl Karaoke {
    pub(super) unsafe fn place(&mut self, caption: &Option<Caption>, surf: &Surface<'_>,
        write: &IDWriteFactory2, style: &TextStyle, band: RectF, em: f32, center: bool, scale: f32, alpha: f32,
    ) -> Result<bool> {
        if self.time.is_none() { return Ok(false); }
        let Some(Caption::Line { line, .. }) = caption else { return Ok(false) };
        // Moving the band can change the last bits of a subtracted width.
        let dip = |v: f32| (v * 64.0).round() / 64.0;
        let key = (dip(band.right - band.left), dip(band.bottom - band.top), em, center, scale);
        // Cache a negative measurement too: static lines need no WIC bitmap or deadline.
        if self.key != Some(key) {
            self.tile = Tile::new(write, style, line, key, self.highlight)?;
            self.key = Some(key);
        }
        if self.tile.is_none() { return Ok(false); }
        self.placement = Some(surf.overlay(band, alpha));
        Ok(true)
    }

    pub(super) unsafe fn draw(&mut self, surf: &mut Surface<'_>, colors: &ThemePalette) -> Result<()> {
        let (Some((now, ms)), Some(key), Some(tile), Some((area, clip, alpha))) =
            (self.time, self.key, self.tile.as_mut(), self.placement) else { return Ok(()) };
        let x = position(&tile.words, ms);
        let cursor = if tile.timed { Cursor::follow(x, key.0, tile.max_scroll) }
            else { Cursor { highlight: 0.0, scroll: x } };
        let base = if !tile.timed && key.3 { colors.fg } else { colors.mut_fg };
        let (at, drawn) = match tile.drawn {
            Some((at, old, ac, bg)) if crate::frame::hold_pixel(now - at, cursor.delta(old)) => {
                if (ac, bg) != (colors.ac, base) { tile.raster(old, key, colors.ac, base)?; }
                (at, old)
            }
            _ => {
                tile.raster(cursor, key, colors.ac, base)?;
                (now, cursor)
            }
        };
        tile.drawn = Some((at, drawn, colors.ac, base));
        let progress = if tile.timed { drawn.highlight } else { drawn.scroll };
        let due = if drawn.delta(cursor) >= 1.0 { Some(ms) } else { next_pixel(&tile.words, ms, progress) };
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
    fn short_lines_stay_still_and_follow_stops_at_the_right_edge() {
        assert_eq!(Cursor::follow(240.0, 250.0, 0.0).scroll, 0.0);
        for (x, scroll, clip) in [(149.0, 0.0, 149.0), (150.0, 0.0, 150.0),
            (180.0, 30.0, 150.0), (350.0, 200.0, 150.0), (450.0, 200.0, 250.0)] {
            let cursor = Cursor::follow(x, 250.0, 200.0);
            assert_eq!(cursor.scroll, scroll);
            assert_eq!(cursor.highlight - cursor.scroll, clip);
        }
    }

    #[test]
    fn glide_holds_then_runs_once_at_the_line_rate_or_speed_limit() {
        let line = [glide(1000, Some(4500), 180.0)];
        assert_eq!(position(&line, 1499), 0.0);
        assert_eq!(position(&line, 1500), 0.0);
        assert_eq!(next_pixel(&line, 1000, 0.0), Some(1517));
        assert_eq!(position(&line, 3000), 90.0);
        assert_eq!(position(&line, 9000), 180.0);
        assert_eq!(next_pixel(&line, 4500, 180.0), None);
        assert_eq!(position(&[glide(0, Some(800), 180.0)], 1500), 90.0);
        assert_eq!(position(&[glide(0, None, 180.0)], 1500), 45.0);
    }

    #[test]
    fn only_hidden_edges_dim_all_four_premultiplied_channels() {
        let p = 0xc0804020;
        let faded = |scroll, max| {
            let mut image = Image { w: 30, h: 1, pixels: vec![p; 30] };
            fade_edges(&mut image, scroll, max, 12.0);
            image.pixels
        };
        assert_eq!(faded(0.0, 0.0), vec![p; 30]);
        let a = faded(0.5, 20.0);
        assert_eq!((a[0], a[23], a[29]), (p, 0x60402010, 0));
        let b = faded(10.0, 20.0);
        assert_eq!((b[0], b[12], b[29]), (0, p, 0));
        let c = faded(19.5, 20.0);
        assert_eq!((c[0], c[6], c[29]), (0, 0x60402010, p));
    }

    #[test]
    fn both_coordinates_share_the_frame_and_pixel_thresholds() {
        use crate::frame::{hold_pixel, KARAOKE_PERIOD};
        let old = Cursor { highlight: 0.0, scroll: 0.0 };
        for (highlight, scroll, held) in [(0.9, 0.9, true), (1.0, 0.0, false), (0.0, 1.0, false)] {
            let delta = Cursor { highlight, scroll }.delta(old);
            assert!(hold_pixel(Duration::from_millis(33), delta));
            assert_eq!(hold_pixel(KARAOKE_PERIOD, delta), held);
        }
    }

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
