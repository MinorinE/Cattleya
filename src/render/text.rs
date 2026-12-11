use super::{portrait, ArtistMask, Cache};
use crate::config::{CardStyle, Config};
use crate::smtc::MediaSnapshot;
use super::surface::div255;
use std::{cell::OnceCell, ffi::c_void};
use windows::core::{w, Error, IUnknown, IUnknown_Vtbl, Interface, Result, GUID, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::DirectWrite::*;

#[derive(Default)]
pub(crate) struct GlyphMask {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) w: u32,
    pub(super) h: u32,
    pub(super) alpha: Vec<u8>,
    shadow: OnceCell<Box<GlyphMask>>,
}

impl GlyphMask {
    pub(super) fn shadow(&self) -> &Self {
        self.shadow.get_or_init(|| Box::new(self.make_shadow()))
    }

    fn make_shadow(&self) -> Self {
        const PAD: i32 = 3;
        const WEIGHTS: [u32; 5] = [1, 4, 6, 4, 1];
        let w = self.w as i32 + 2 * PAD;
        let h = self.h as i32 + 2 * PAD;
        let sample = |x: i32, y: i32| {
            if x >= 0 && x < self.w as i32 && y >= 0 && y < self.h as i32 {
                self.alpha[y as usize * self.w as usize + x as usize]
            } else {
                0
            }
        };

        // Dilate the glyph by one pixel, then soften it with a separable radius-two kernel.
        let points = [(0, 0), (-1, 0), (1, 0), (0, -1), (0, 1)];
        let mut dilated = vec![0; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                dilated[(y * w + x) as usize] = points.into_iter()
                    .map(|(dx, dy)| sample(x - PAD + dx, y - PAD + dy))
                    .max().unwrap_or_default();
            }
        }
        let mut horizontal = vec![0u32; dilated.len()];
        for (src, dst) in dilated.chunks_exact(w as usize).zip(horizontal.chunks_exact_mut(w as usize)) {
            for (x, output) in dst.iter_mut().enumerate() {
                *output = WEIGHTS.into_iter().enumerate().map(|(i, weight)| {
                    (x + i).checked_sub(2).and_then(|i| src.get(i))
                        .map_or(0, |&a| u32::from(a) * weight)
                }).sum();
            }
        }
        let mut alpha = vec![0; dilated.len()];
        for y in 0..h {
            for x in 0..w {
                let sum: u32 = WEIGHTS.into_iter().enumerate().map(|(i, weight)| {
                    let row = y + i as i32 - 2;
                    if (0..h).contains(&row) { horizontal[(row * w + x) as usize] * weight } else { 0 }
                }).sum();
                alpha[(y * w + x) as usize] = ((sum + 128) / 256) as u8;
            }
        }
        Self { x: self.x - PAD, y: self.y - PAD, w: w as u32, h: h as u32, alpha, shadow: OnceCell::new() }
    }
}

// Minimal static COM IDWriteTextRenderer to collect DirectWrite grayscale glyph masks.
struct MaskCollector<'a> {
    write: &'a IDWriteFactory2,
    runs: Vec<(RECT, Vec<u8>)>,
    err: Option<Error>,
}

#[repr(C)]
struct StaticTextRenderer {
    vtbl: *const IDWriteTextRenderer_Vtbl,
}
unsafe impl Sync for StaticTextRenderer {}

unsafe extern "system" fn tr_qi(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    if !iid.is_null()
        && (*iid == IUnknown::IID || *iid == IDWritePixelSnapping::IID || *iid == IDWriteTextRenderer::IID)
    {
        *out = this;
        S_OK
    } else {
        *out = std::ptr::null_mut();
        E_NOINTERFACE
    }
}
unsafe extern "system" fn tr_addref(_: *mut c_void) -> u32 {
    1
}
unsafe extern "system" fn tr_release(_: *mut c_void) -> u32 {
    1
}
unsafe extern "system" fn tr_is_snap(_: *mut c_void, _: *const c_void, disabled: *mut BOOL) -> HRESULT {
    if !disabled.is_null() {
        *disabled = BOOL(0);
    }
    S_OK
}
unsafe extern "system" fn tr_transform(_: *mut c_void, _: *const c_void, mat: *mut DWRITE_MATRIX) -> HRESULT {
    if !mat.is_null() {
        *mat = DWRITE_MATRIX {
            m11: 1.0,
            m12: 0.0,
            m21: 0.0,
            m22: 1.0,
            dx: 0.0,
            dy: 0.0,
        };
    }
    S_OK
}
unsafe extern "system" fn tr_ppd(_: *mut c_void, _: *const c_void, ppd: *mut f32) -> HRESULT {
    if !ppd.is_null() {
        *ppd = 1.0;
    }
    S_OK
}
unsafe extern "system" fn tr_draw_glyph_run(
    _: *mut c_void,
    ctx: *const c_void,
    bx: f32,
    by: f32,
    measuring: DWRITE_MEASURING_MODE,
    run: *const DWRITE_GLYPH_RUN,
    _: *const DWRITE_GLYPH_RUN_DESCRIPTION,
    _: *mut c_void,
) -> HRESULT {
    if ctx.is_null() || run.is_null() || (*run).glyphCount == 0 {
        return S_OK;
    }
    let collector = &mut *(ctx as *mut MaskCollector<'_>);
    let result = (|| -> Result<()> {
        let analysis = collector.write.CreateGlyphRunAnalysis(
            run,
            None,
            DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
            measuring,
            DWRITE_GRID_FIT_MODE_DEFAULT,
            DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE,
            bx,
            by,
        )?;
        let bounds = analysis.GetAlphaTextureBounds(DWRITE_TEXTURE_ALIASED_1x1)?;
        let w = bounds.right - bounds.left;
        let h = bounds.bottom - bounds.top;
        if w > 0 && h > 0 {
            let len = (w as usize).checked_mul(h as usize).ok_or(E_OUTOFMEMORY)?;
            let mut buf = vec![0u8; len];
            analysis.CreateAlphaTexture(DWRITE_TEXTURE_ALIASED_1x1, &bounds, &mut buf)?;
            collector.runs.push((bounds, buf));
        }
        Ok(())
    })();
    if let Err(err) = result {
        let code = err.code();
        if collector.err.is_none() {
            collector.err = Some(err);
        }
        return code;
    }
    S_OK
}
unsafe extern "system" fn tr_draw_underline(
    _: *mut c_void,
    _: *const c_void,
    _: f32,
    _: f32,
    _: *const DWRITE_UNDERLINE,
    _: *mut c_void,
) -> HRESULT {
    S_OK
}
unsafe extern "system" fn tr_draw_strikethrough(
    _: *mut c_void,
    _: *const c_void,
    _: f32,
    _: f32,
    _: *const DWRITE_STRIKETHROUGH,
    _: *mut c_void,
) -> HRESULT {
    S_OK
}
unsafe extern "system" fn tr_draw_inline(
    this: *mut c_void,
    ctx: *const c_void,
    ox: f32,
    oy: f32,
    inline_obj: *mut c_void,
    sideways: BOOL,
    rtl: BOOL,
    effect: *mut c_void,
) -> HRESULT {
    if inline_obj.is_null() {
        return S_OK;
    }
    let vtbl = *(inline_obj as *const *const IDWriteInlineObject_Vtbl);
    ((*vtbl).Draw)(inline_obj, ctx, this, ox, oy, sideways, rtl, effect)
}

static TR_VTBL: IDWriteTextRenderer_Vtbl = IDWriteTextRenderer_Vtbl {
    base__: IDWritePixelSnapping_Vtbl {
        base__: IUnknown_Vtbl {
            QueryInterface: tr_qi,
            AddRef: tr_addref,
            Release: tr_release,
        },
        IsPixelSnappingDisabled: tr_is_snap,
        GetCurrentTransform: tr_transform,
        GetPixelsPerDip: tr_ppd,
    },
    DrawGlyphRun: tr_draw_glyph_run,
    DrawUnderline: tr_draw_underline,
    DrawStrikethrough: tr_draw_strikethrough,
    DrawInlineObject: tr_draw_inline,
};
static TR_OBJ: StaticTextRenderer = StaticTextRenderer { vtbl: &TR_VTBL };

pub(crate) unsafe fn rasterize_layout(
    write: &IDWriteFactory2,
    layout: &IDWriteTextLayout,
    max_w: f32,
    max_h: f32,
) -> Result<GlyphMask> {
    let cw = max_w.ceil() as i32;
    let ch = max_h.ceil() as i32;
    if cw <= 0 || ch <= 0 {
        return Ok(GlyphMask::default());
    }
    let mut collector = MaskCollector {
        write,
        runs: Vec::new(),
        err: None,
    };
    let hr = (Interface::vtable(layout).Draw)(
        layout.as_raw(),
        (&mut collector as *mut MaskCollector<'_>).cast(),
        (&TR_OBJ as *const StaticTextRenderer as *mut StaticTextRenderer).cast(),
        0.0,
        0.0,
    );
    if let Some(err) = collector.err {
        return Err(err);
    }
    hr.ok()?;

    let (mut min_l, mut min_t, mut max_r, mut max_b) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for (b, _) in &collector.runs {
        let l = b.left.max(0);
        let t = b.top.max(0);
        let r = b.right.min(cw);
        let bt = b.bottom.min(ch);
        if l < r && t < bt {
            min_l = min_l.min(l);
            min_t = min_t.min(t);
            max_r = max_r.max(r);
            max_b = max_b.max(bt);
        }
    }
    if min_l >= max_r || min_t >= max_b {
        return Ok(GlyphMask::default());
    }
    let w = (max_r - min_l) as usize;
    let h = (max_b - min_t) as usize;
    let mut alpha = vec![0u8; w * h];
    for (b, buf) in &collector.runs {
        let bw = (b.right - b.left) as usize;
        let l = b.left.max(min_l);
        let t = b.top.max(min_t);
        let r = b.right.min(max_r);
        let bt = b.bottom.min(max_b);
        if l >= r || t >= bt {
            continue;
        }
        for y in t..bt {
            let sy = (y - b.top) as usize;
            let dy = (y - min_t) as usize;
            let srow = &buf[sy * bw..];
            let drow = &mut alpha[dy * w..];
            for x in l..r {
                let s = srow[(x - b.left) as usize];
                if s != 0 {
                    let slot = &mut drow[(x - min_l) as usize];
                    let d = *slot;
                    *slot = if d == 0 {
                        s
                    } else {
                        (d as u32 + s as u32 - div255(d as u32 * s as u32)).min(255) as u8
                    };
                }
            }
        }
    }
    Ok(GlyphMask {
        x: min_l,
        y: min_t,
        w: w as u32,
        h: h as u32,
        alpha,
        shadow: OnceCell::new(),
    })
}

pub(crate) unsafe fn rasterize_text(
    write: &IDWriteFactory2,
    text: &str,
    fmt: &IDWriteTextFormat,
    w: f32,
    h: f32,
) -> Result<GlyphMask> {
    if text.is_empty() || w <= 0.0 || h <= 0.0 {
        return Ok(GlyphMask::default());
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let layout = write.CreateTextLayout(&units, fmt, w, h)?;
    rasterize_layout(write, &layout, w, h)
}

const BUNDLED_FONTS: [(PCWSTR, [&[u8]; 2]); 2] = [
    (w!("Inter"), [
        include_bytes!("../../assets/fonts/Inter-Regular.ttf"),
        include_bytes!("../../assets/fonts/Inter-SemiBold.ttf"),
    ]),
    (w!("IBM Plex Sans"), [
        include_bytes!("../../assets/fonts/IBMPlexSans-Regular.ttf"),
        include_bytes!("../../assets/fonts/IBMPlexSans-SemiBold.ttf"),
    ]),
];

struct RegisteredLoader {
    factory: IDWriteFactory5,
    loader: IDWriteInMemoryFontFileLoader,
}

impl Drop for RegisteredLoader {
    fn drop(&mut self) {
        unsafe { let _ = self.factory.UnregisterFontFileLoader(&self.loader); }
    }
}

pub(super) struct FontCatalog {
    embedded: IDWriteFontCollection1,
    system: IDWriteFontCollection,
    segoe: (&'static str, Option<IDWriteFontCollection2>),
    _registration: RegisteredLoader,
}

pub(super) struct ResolvedFont<'a> {
    pub(super) family: String,
    pub(super) is_fallback: bool,
    pub(super) collection: &'a IDWriteFontCollection,
}

unsafe fn has_family(collection: &IDWriteFontCollection, family: &str) -> Result<bool> {
    let mut found = BOOL::default();
    let mut index = 0;
    let family = HSTRING::from(family);
    collection.FindFamilyName(PCWSTR(family.as_ptr()), &mut index, &mut found)?;
    Ok(found.as_bool())
}

impl FontCatalog {
    pub(super) unsafe fn new(write: &IDWriteFactory2) -> Result<Self> {
        let factory = write.cast::<IDWriteFactory5>()?;
        let loader = factory.CreateInMemoryFontFileLoader()?;
        factory.RegisterFontFileLoader(&loader)?;
        let registration = RegisteredLoader { factory, loader };
        let builder = registration.factory.CreateFontSetBuilder()?;
        for (family, faces) in BUNDLED_FONTS {
            let property = |id, value| DWRITE_FONT_PROPERTY {
                propertyId: id,
                propertyValue: value,
                localeName: w!("en-us"),
            };
            for (bytes, (weight, style_name)) in faces.into_iter().zip([
                (w!("400"), w!("Regular")),
                (w!("600"), w!("SemiBold")),
            ]) {
                let file = registration.loader.CreateInMemoryFontFileReference(
                    write, bytes.as_ptr().cast(), bytes.len() as u32, None::<&IUnknown>,
                )?;
                let face = registration.factory.CreateFontFaceReference(&file, 0, DWRITE_FONT_SIMULATIONS_NONE)?;
                // Group the static faces by the preset name even when their legacy family names differ.
                builder.AddFontFaceReference(&face, &[
                    property(DWRITE_FONT_PROPERTY_ID_WEIGHT_STRETCH_STYLE_FAMILY_NAME, family),
                    property(DWRITE_FONT_PROPERTY_ID_TYPOGRAPHIC_FAMILY_NAME, family),
                    property(DWRITE_FONT_PROPERTY_ID_WEIGHT_STRETCH_STYLE_FACE_NAME, style_name),
                    property(DWRITE_FONT_PROPERTY_ID_WEIGHT, weight),
                    property(DWRITE_FONT_PROPERTY_ID_STRETCH, w!("5")),
                    property(DWRITE_FONT_PROPERTY_ID_STYLE, w!("0")),
                ])?;
            }
        }
        let embedded = registration.factory.CreateFontCollectionFromFontSet(&builder.CreateFontSet()?)?;
        let mut system = None;
        write.GetSystemFontCollection(&mut system, false)?;
        let system = system.ok_or(E_FAIL)?;
        let segoe = Self::default_segoe(write, &system)?;
        Ok(Self { embedded, system, segoe, _registration: registration })
    }

    unsafe fn default_segoe(
        write: &IDWriteFactory2,
        system: &IDWriteFontCollection,
    ) -> Result<(&'static str, Option<IDWriteFontCollection2>)> {
        use crate::config::SEGOE_PRESET_FAMILY;
        if has_family(system, SEGOE_PRESET_FAMILY)? {
            return Ok((SEGOE_PRESET_FAMILY, None));
        }
        // The weight/stretch/style collection can expose the variable family as Text instead.
        if let Ok(factory) = write.cast::<IDWriteFactory6>() {
            let typographic = factory.GetSystemFontCollection(false, DWRITE_FONT_FAMILY_MODEL_TYPOGRAPHIC)?;
            if has_family(&typographic, SEGOE_PRESET_FAMILY)? {
                return Ok((SEGOE_PRESET_FAMILY, Some(typographic)));
            }
        }
        if has_family(system, "Segoe UI Variable Text")? {
            return Ok(("Segoe UI Variable Text", None));
        }
        Ok(("Segoe UI", None))
    }

    pub(super) unsafe fn resolve_font_family(&self, requested: &str) -> Result<ResolvedFont<'_>> {
        if has_family(&self.embedded, requested)? {
            return Ok(ResolvedFont { family: requested.to_owned(), is_fallback: false, collection: &self.embedded });
        }
        let is_segoe_preset = requested.eq_ignore_ascii_case(crate::config::SEGOE_PRESET_FAMILY);
        if !is_segoe_preset && has_family(&self.system, requested)? {
            return Ok(ResolvedFont { family: requested.to_owned(), is_fallback: false, collection: &self.system });
        }
        let (family, collection) = &self.segoe;
        let collection = collection.as_ref().map_or(&self.system, |fonts| -> &IDWriteFontCollection { fonts });
        Ok(ResolvedFont { family: (*family).to_owned(), is_fallback: !is_segoe_preset, collection })
    }
}

pub(super) struct Fonts {
    pub(super) scale_bits: u32,
    pub(super) requested: String,
    pub(super) family: String,
    pub(super) sizes: (u32, u32),
    pub(super) title: IDWriteTextFormat,
    pub(super) artist: IDWriteTextFormat,
    pub(super) favorite_mask: GlyphMask,
    pub(super) order_masks: [GlyphMask; 3],
    pub(super) prev_mask: GlyphMask,
    pub(super) next_mask: GlyphMask,
    pub(super) play_mask: GlyphMask,
    pub(super) pause_mask: GlyphMask,
    pub(super) note_mask: GlyphMask,
}

unsafe fn font(
    factory: &IDWriteFactory2,
    family: PCWSTR,
    collection: Option<&IDWriteFontCollection>,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    icon: bool,
) -> Result<IDWriteTextFormat> {
    let fmt = factory.CreateTextFormat(
        family,
        collection,
        weight,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        size,
        w!(""),
    )?;
    fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
    fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
    if icon {
        fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
    } else {
        let sign = factory.CreateEllipsisTrimmingSign(&fmt)?;
        fmt.SetTrimming(
            &DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                ..Default::default()
            },
            &sign,
        )?;
    }
    Ok(fmt)
}

impl Cache {
    pub(super) unsafe fn ensure_artist_for(
        &mut self, write: &IDWriteFactory2, media: Option<&MediaSnapshot>, format: &IDWriteTextFormat,
        width: f32, height: f32,
    ) -> Result<()> {
        let artist = media.map_or("等待媒体播放", |m| {
            if m.artist.is_empty() { &m.app } else { &m.artist }
        });
        if !self.artist.as_ref().is_some_and(|a| a.text == artist && a.width == width && a.height == height) {
            let mask = rasterize_text(write, artist, format, width, height)?;
            self.artist = Some(ArtistMask { text: artist.to_owned(), width, height, mask });
        }
        Ok(())
    }
}

pub(super) unsafe fn ensure_fonts_for(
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{FontPreset, SEGOE_PRESET_FAMILY};

    #[test]
    fn embedded_fonts_resolve_and_rasterize_in_both_weights() -> Result<()> {
        unsafe {
            let write = DWriteCreateFactory::<IDWriteFactory2>(DWRITE_FACTORY_TYPE_ISOLATED)?;
            let catalog = FontCatalog::new(&write)?;
            for preset in [FontPreset::Inter, FontPreset::Plex] {
                let resolved = catalog.resolve_font_family(preset.family())?;
                assert!(!resolved.is_fallback);
                assert!(std::ptr::eq(resolved.collection, &*catalog.embedded));
                let name = HSTRING::from(resolved.family.as_str());
                let name = PCWSTR(name.as_ptr());
                let mut index = 0;
                let mut found = BOOL::default();
                resolved.collection.FindFamilyName(name, &mut index, &mut found)?;
                assert!(found.as_bool());
                let family = resolved.collection.GetFontFamily(index)?;
                for weight in [DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD] {
                    let matched = family.GetFirstMatchingFont(weight, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL)?;
                    assert_eq!(matched.GetWeight(), weight, "{}", resolved.family);
                    let format = font(&write, name, Some(resolved.collection), 16.0, weight, false)?;
                    let mask = rasterize_text(&write, "Cattleya", &format, 100.0, 24.0)?;
                    assert!(mask.alpha.iter().any(|&a| a > 0));
                }
            }
            let system = catalog.resolve_font_family(SEGOE_PRESET_FAMILY)?;
            assert!(!system.is_fallback);
            assert!(has_family(system.collection, &system.family)?);
            let missing = catalog.resolve_font_family("Cattleya Test Font That Does Not Exist")?;
            assert!(missing.is_fallback);
            assert_eq!(missing.family, system.family);
        }
        Ok(())
    }
}
