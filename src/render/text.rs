use super::{portrait, LabelMask, Cache};
use crate::config::{CardStyle, Config};
use crate::smtc::MediaSnapshot;
use super::surface::div255;
use std::{cell::OnceCell, ffi::c_void, rc::Rc};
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

struct BundledSpec {
    name: &'static str,
    wide_name: PCWSTR,
    faces: [&'static [u8]; 2],
}

const BUNDLED_FONTS: [BundledSpec; 2] = [
    BundledSpec {
        name: "Inter",
        wide_name: w!("Inter"),
        faces: [
            include_bytes!("../../assets/fonts/Inter-Regular.ttf"),
            include_bytes!("../../assets/fonts/Inter-SemiBold.ttf"),
        ],
    },
    BundledSpec {
        name: "IBM Plex Sans",
        wide_name: w!("IBM Plex Sans"),
        faces: [
            include_bytes!("../../assets/fonts/IBMPlexSans-Regular.ttf"),
            include_bytes!("../../assets/fonts/IBMPlexSans-SemiBold.ttf"),
        ],
    },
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

struct BundledFamily {
    // Release formats first (see Fonts), then the collection, then its loader.
    collection: IDWriteFontCollection1,
    _registration: RegisteredLoader,
}

pub(super) struct FontCatalog {
    system: IDWriteFontCollection,
    segoe: (&'static str, Option<IDWriteFontCollection2>),
    factory: Option<IDWriteFactory5>,
}

enum FontSource<'a> {
    System(&'a IDWriteFontCollection),
    Embedded(&'a IDWriteFactory5, &'static BundledSpec),
}

pub(super) struct ResolvedFont<'a> {
    pub(super) family: String,
    pub(super) is_fallback: bool,
    source: FontSource<'a>,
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
        let mut system = None;
        write.GetSystemFontCollection(&mut system, false)?;
        let system = system.ok_or(E_FAIL)?;
        let segoe = Self::default_segoe(write, &system)?;
        Ok(Self { system, segoe, factory: write.cast().ok() })
    }

    unsafe fn load_bundled(factory: &IDWriteFactory5, spec: &BundledSpec) -> Result<BundledFamily> {
        let loader = factory.CreateInMemoryFontFileLoader()?;
        factory.RegisterFontFileLoader(&loader)?;
        let registration = RegisteredLoader { factory: factory.clone(), loader };
        let builder = factory.CreateFontSetBuilder()?;
        // The bytes and our stateless COM renderer both live in the executable
        // for the entire process. A non-null owner makes DWrite borrow the
        // bytes. Its AddRef/Release are no-ops and it owns no factory or file.
        let owner = IUnknown::from_raw(std::ptr::addr_of!(TR_OBJ).cast_mut().cast());
        let property = |id, value| DWRITE_FONT_PROPERTY {
            propertyId: id,
            propertyValue: value,
            localeName: w!("en-us"),
        };
        for (bytes, (weight, style_name)) in spec.faces.into_iter().zip([
            (w!("400"), w!("Regular")),
            (w!("600"), w!("SemiBold")),
        ]) {
            let file = registration.loader.CreateInMemoryFontFileReference(
                factory, bytes.as_ptr().cast(), u32::try_from(bytes.len()).map_err(|_| E_INVALIDARG)?, &owner,
            )?;
            let face = factory.CreateFontFaceReference(&file, 0, DWRITE_FONT_SIMULATIONS_NONE)?;
            // Group the static faces by the preset name even when their legacy family names differ.
            builder.AddFontFaceReference(&face, &[
                property(DWRITE_FONT_PROPERTY_ID_WEIGHT_STRETCH_STYLE_FAMILY_NAME, spec.wide_name),
                property(DWRITE_FONT_PROPERTY_ID_TYPOGRAPHIC_FAMILY_NAME, spec.wide_name),
                property(DWRITE_FONT_PROPERTY_ID_WEIGHT_STRETCH_STYLE_FACE_NAME, style_name),
                property(DWRITE_FONT_PROPERTY_ID_WEIGHT, weight),
                property(DWRITE_FONT_PROPERTY_ID_STRETCH, w!("5")),
                property(DWRITE_FONT_PROPERTY_ID_STYLE, w!("0")),
            ])?;
        }
        let collection = factory.CreateFontCollectionFromFontSet(&builder.CreateFontSet()?)?;
        Ok(BundledFamily { collection, _registration: registration })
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

    pub(super) unsafe fn cjk_missing(&self, requested: &str) -> Result<bool> {
        let family = requested.trim();
        Ok(!family.is_empty() && !has_family(&self.system, family)?)
    }

    pub(super) unsafe fn resolve_font_family(&self, requested: &str) -> Result<ResolvedFont<'_>> {
        if let Some(factory) = &self.factory {
            if let Some(spec) = BUNDLED_FONTS.iter().find(|f| f.name.eq_ignore_ascii_case(requested)) {
                return Ok(ResolvedFont { family: requested.to_owned(), is_fallback: false,
                    source: FontSource::Embedded(factory, spec) });
            }
        }
        let is_segoe_preset = requested.eq_ignore_ascii_case(crate::config::SEGOE_PRESET_FAMILY);
        if !is_segoe_preset && has_family(&self.system, requested)? {
            return Ok(ResolvedFont { family: requested.to_owned(), is_fallback: false, source: FontSource::System(&self.system) });
        }
        let (family, collection) = &self.segoe;
        let collection = collection.as_ref().map_or(&self.system, |fonts| -> &IDWriteFontCollection { fonts });
        Ok(ResolvedFont { family: (*family).to_owned(), is_fallback: !is_segoe_preset, source: FontSource::System(collection) })
    }
}

const CJK_RANGES: [DWRITE_UNICODE_RANGE; 5] = [
    DWRITE_UNICODE_RANGE { first: 0x3000, last: 0x30ff },
    DWRITE_UNICODE_RANGE { first: 0x3400, last: 0x4dbf },
    DWRITE_UNICODE_RANGE { first: 0x4e00, last: 0x9fff },
    DWRITE_UNICODE_RANGE { first: 0xf900, last: 0xfaff },
    DWRITE_UNICODE_RANGE { first: 0xff00, last: 0xffef },
];

pub(super) struct TextStyle {
    format: IDWriteTextFormat,
    cjk: Option<(HSTRING, IDWriteFontCollection)>,
}

impl TextStyle {
    pub(super) unsafe fn layout(
        &self, write: &IDWriteFactory2, units: &[u16], w: f32, h: f32,
    ) -> Result<IDWriteTextLayout> {
        let layout = write.CreateTextLayout(units, &self.format, w, h)?;
        let Some((name, collection)) = &self.cjk else { return Ok(layout) };

        // Fallback alone never overrides a glyph present in the primary font.
        // All configured ranges are BMP; work in DirectWrite's UTF-16 offsets.
        let mut start = None;
        for (i, unit) in units.iter().copied().chain([0]).enumerate() {
            let code = u32::from(unit);
            if CJK_RANGES.iter().any(|r| r.first <= code && code <= r.last) {
                start.get_or_insert(i);
            } else if let Some(first) = start.take() {
                let range = DWRITE_TEXT_RANGE { startPosition: first as u32, length: (i - first) as u32 };
                layout.SetFontCollection(collection, range)?;
                layout.SetFontFamilyName(PCWSTR(name.as_ptr()), range)?;
            }
        }
        Ok(layout)
    }

    pub(super) unsafe fn rasterize(
        &self, write: &IDWriteFactory2, text: &str, w: f32, h: f32,
    ) -> Result<GlyphMask> {
        if text.is_empty() || w <= 0.0 || h <= 0.0 {
            return Ok(GlyphMask::default());
        }
        let units: Vec<_> = text.encode_utf16().collect();
        rasterize_layout(write, &self.layout(write, &units, w, h)?, w, h)
    }
}

pub(super) struct Fonts {
    pub(super) scale_bits: u32,
    pub(super) requested: String,
    pub(super) family: String,
    pub(super) sizes: (u32, u32),
    pub(super) cjk_font_family: Rc<str>,
    pub(super) title: TextStyle,
    pub(super) artist: TextStyle,
    pub(super) favorite_mask: GlyphMask,
    pub(super) liked_mask: GlyphMask,
    pub(super) order_masks: [GlyphMask; 3],
    pub(super) prev_mask: GlyphMask,
    pub(super) next_mask: GlyphMask,
    pub(super) play_mask: GlyphMask,
    pub(super) pause_mask: GlyphMask,
    pub(super) note_mask: GlyphMask,
    // Keep last so text formats drop before the bundled font collection and loader unregister.
    bundled: Option<Rc<BundledFamily>>,
}

pub(super) unsafe fn font(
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
    pub(super) unsafe fn draw_artist(
        &mut self, surf: &mut super::Surface<'_>, c: &Config, colors: &super::ThemePalette,
        media: Option<&MediaSnapshot>, fonts: &Fonts, write: &IDWriteFactory2,
        band: super::RectF, em: f32, alpha: f32,
    ) -> Result<()> {
        let format = &fonts.artist;
        let (width, height) = (band.right - band.left, band.bottom - band.top);
        if self.karaoke.place(&self.caption, surf, write, format, band, em, false,
            f32::from_bits(fonts.scale_bits), alpha * self.caption_alpha)? {
            return Ok(());
        }
        let (artist, alpha) = match &self.caption {
            Some(super::Caption::Line { line, .. }) => (line.text.as_ref(), alpha * self.caption_alpha),
            _ => (media.map_or("等待媒体播放", |m| {
                if m.artist.is_empty() { &m.app } else { &m.artist }
            }), alpha),
        };
        if !self.artist.as_ref().is_some_and(|a| a.text == artist && a.width == width && a.height == height) {
            let mask = format.rasterize(write, artist, width, height)?;
            self.artist = Some(LabelMask { text: artist.to_owned(), width, height, mask });
        }
        if let Some(label) = &self.artist {
            surf.draw_card_mask(&label.mask, band.left, band.top, band, colors.mut_fg, alpha, c.bg_alpha == 0);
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
    let cjk = c.cjk_font_family.trim();
    if slot
        .as_ref()
        .map(|f| (f.scale_bits, f.requested.as_str(), f.cjk_font_family.as_ref(), f.sizes))
        != Some((scale_bits, requested, cjk, sizes))
    {
        cache.clear_text();
        cache.clear_static_base();
        let resolved = catalog.resolve_font_family(requested)?;
        // Settings can query a name without registering a loader. Only a live
        // text format needs the family. Reuse it across scale and CJK changes.
        let mut bundled = None;
        let collection: &IDWriteFontCollection = match resolved.source {
            FontSource::System(system) => system,
            FontSource::Embedded(factory, spec) => {
                let active = slot.as_ref().filter(|f| f.requested.eq_ignore_ascii_case(requested))
                    .and_then(|f| f.bundled.clone());
                let family = match active {
                    Some(loaded) => loaded,
                    None => Rc::new(FontCatalog::load_bundled(factory, spec)?),
                };
                &bundled.insert(family).collection
            }
        };
        let name = HSTRING::from(resolved.family.as_str());
        let family = PCWSTR(name.as_ptr());
        let title = font(
            write,
            family,
            Some(collection),
            title_size * scale,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            false,
        )?;
        let artist = font(
            write,
            family,
            Some(collection),
            artist_size * scale,
            DWRITE_FONT_WEIGHT_NORMAL,
            false,
        )?;
        let mut title = TextStyle { format: title, cjk: None };
        let mut artist = TextStyle { format: artist, cjk: None };
        if catalog.cjk_missing(cjk)? {
            crate::log(format_args!("WARN CJK font '{cjk}' not installed; using system fallback"));
        } else if !cjk.is_empty() {
            let name = HSTRING::from(cjk);
            let builder = write.CreateFontFallbackBuilder()?;
            builder.AddMapping(
                &CJK_RANGES, &[name.as_ptr()], &catalog.system, PCWSTR::null(), PCWSTR::null(), 1.0,
            )?;
            builder.AddMappings(&write.GetSystemFontFallback()?)?;
            let fallback = builder.CreateFontFallback()?;
            for style in [&mut title, &mut artist] {
                style.format.cast::<IDWriteTextFormat1>()?.SetFontFallback(&fallback)?;
                style.cjk = Some((name.clone(), catalog.system.clone()));
            }
        }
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
            cjk_font_family: Rc::from(cjk),
            family: resolved.family,
            sizes,
            title,
            artist,
            favorite_mask,
            liked_mask: icon("\u{EB52}")?,
            order_masks,
            prev_mask,
            next_mask,
            play_mask,
            pause_mask,
            note_mask,
            bundled,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{FontPreset, SEGOE_PRESET_FAMILY};

    #[test]
    fn cjk_face_overrides_only_the_requested_utf16_ranges() -> Result<()> {
        unsafe {
            let write = DWriteCreateFactory::<IDWriteFactory2>(DWRITE_FACTORY_TYPE_ISOLATED)?;
            let catalog = FontCatalog::new(&write)?;
            let mut c = Config::default();
            c.apply_font_preset(FontPreset::Inter);
            // Segoe UI is present even on CI hosts without a CJK language pack.
            // Inspect the assigned runs, not arbitrary platform-dependent pixels.
            c.cjk_font_family = "Segoe UI".into();
            let mut slot = None;
            ensure_fonts_for(&write, &catalog, w!("Segoe UI"), &mut slot, &mut Cache::default(), &c, 1.0)?;
            let fonts = slot.as_ref().ok_or(E_FAIL)?;
            let units: Vec<_> = "A9\u{1f600}\u{3000}\u{30ff}\u{3400}\u{4dbf}\u{4e00}\u{9fff}\u{f900}\u{faff}\u{ff00}\u{ffef}B\u{3042}"
                .encode_utf16().collect();
            for style in [&fonts.title, &fonts.artist] {
                let _fallback = style.format.cast::<IDWriteTextFormat1>()?.GetFontFallback()?;
                let layout = style.layout(&write, &units, 400.0, 36.0)?;
                for i in 0..units.len() {
                    let mut buf = [0u16; 32];
                    layout.GetFontFamilyName(i as u32, &mut buf, None)?;
                    let expected = if (4..14).contains(&i) || i == 15 { "Segoe UI" } else { "Inter" };
                    let n = buf.iter().take_while(|&&u| u != 0).count();
                    assert_eq!(String::from_utf16_lossy(&buf[..n]), expected, "offset {i}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn cjk_switch_refreshes_fonts_and_distinguishes_missing_from_system_default() -> Result<()> {
        unsafe {
            let write = DWriteCreateFactory::<IDWriteFactory2>(DWRITE_FACTORY_TYPE_ISOLATED)?;
            let catalog = FontCatalog::new(&write)?;
            let mut c = Config::default();
            let mut slot = None;
            let mut cache = Cache::default();
            for (name, missing, custom) in [
                ("", false, false), ("Segoe UI", false, true),
                ("Cattleya Absent CJK Family", true, false), ("  ", false, false),
            ] {
                c.cjk_font_family = name.to_owned();
                assert_eq!(catalog.cjk_missing(name)?, missing);
                ensure_fonts_for(&write, &catalog, w!("Segoe UI"), &mut slot, &mut cache, &c, 1.0)?;
                let fonts = slot.as_ref().ok_or(E_FAIL)?;
                assert_eq!(fonts.cjk_font_family.as_ref(), name.trim());
                assert_eq!(fonts.title.cjk.is_some(), custom);
                assert_eq!(fonts.artist.cjk.is_some(), custom);
            }
            assert!(slot.as_ref().is_some_and(|f| f.bundled.is_none()));
        }
        Ok(())
    }

    #[test]
    fn embedded_fonts_resolve_and_rasterize_in_both_weights() -> Result<()> {
        unsafe {
            let write = DWriteCreateFactory::<IDWriteFactory2>(DWRITE_FACTORY_TYPE_ISOLATED)?;
            let catalog = FontCatalog::new(&write)?;
            for (index, preset) in [FontPreset::Inter, FontPreset::Plex].into_iter().enumerate() {
                let resolved = catalog.resolve_font_family(preset.family())?;
                assert!(!resolved.is_fallback);
                let FontSource::Embedded(factory, spec) = resolved.source else { return Err(E_FAIL.into()) };
                let loaded = FontCatalog::load_bundled(factory, spec)?;
                let collection = &loaded.collection;
                assert_eq!(loaded._registration.loader.GetFileCount(), 2);
                assert!(!has_family(collection, BUNDLED_FONTS[1 - index].name)?);
                let name = HSTRING::from(resolved.family.as_str());
                let name = PCWSTR(name.as_ptr());
                let mut family_index = 0;
                let mut found = BOOL::default();
                collection.FindFamilyName(name, &mut family_index, &mut found)?;
                assert!(found.as_bool());
                let family = collection.GetFontFamily(family_index)?;
                for weight in [DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD] {
                    let matched = family.GetFirstMatchingFont(weight, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL)?;
                    assert_eq!(matched.GetWeight(), weight, "{}", resolved.family);
                    let format = font(&write, name, Some(collection), 16.0, weight, false)?;
                    let mask = rasterize_text(&write, "Cattleya", &format, 100.0, 24.0)?;
                    assert!(mask.alpha.iter().any(|&a| a > 0));
                }
            }
            let system = catalog.resolve_font_family(SEGOE_PRESET_FAMILY)?;
            assert!(!system.is_fallback);
            let FontSource::System(collection) = system.source else { return Err(E_FAIL.into()) };
            assert!(has_family(collection, &system.family)?);
            let missing = catalog.resolve_font_family("Cattleya Test Font That Does Not Exist")?;
            assert!(missing.is_fallback);
            assert_eq!(missing.family, system.family);
        }
        Ok(())
    }

    #[test]
    fn only_the_active_embedded_family_is_retained() -> Result<()> {
        unsafe {
            let write = DWriteCreateFactory::<IDWriteFactory2>(DWRITE_FACTORY_TYPE_ISOLATED)?;
            let catalog = FontCatalog::new(&write)?;
            let mut slot = None;
            let mut cache = Cache::default();
            let mut c = Config::default();
            let mut select = |name: &str, scale| -> Result<_> {
                c.set_font_family(name.into());
                ensure_fonts_for(&write, &catalog, w!("Segoe UI"), &mut slot, &mut cache, &c, scale)?;
                let fonts = slot.as_ref().ok_or(E_FAIL)?;
                let mask = fonts.title.rasterize(&write, "Cattleya", 160., 40.)?;
                assert!(mask.alpha.iter().any(|&a| a > 0));
                Ok(fonts.bundled.as_ref().map(Rc::downgrade))
            };
            for system in [SEGOE_PRESET_FAMILY, "Consolas", "Cattleya Missing Family"] {
                assert!(select(system, 1.)?.is_none());
            }
            let inter = select("iNtEr", 1.)?.ok_or(E_FAIL)?;
            assert!(inter.ptr_eq(&select("Inter", 1.5)?.ok_or(E_FAIL)?));
            let plex = select("IBM Plex Sans", 1.5)?.ok_or(E_FAIL)?;
            assert!(inter.upgrade().is_none());
            assert!(select(SEGOE_PRESET_FAMILY, 1.5)?.is_none());
            assert!(plex.upgrade().is_none());
            assert!(select("Inter", 1.)?.is_some());
        }
        Ok(())
    }
}
