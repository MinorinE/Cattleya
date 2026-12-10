use super::surface::div255;
use std::ffi::c_void;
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

pub(crate) unsafe fn resolve_font_family(
    write: &IDWriteFactory2,
    requested: &str,
) -> Result<(String, bool)> {
    let mut collection = None;
    write.GetSystemFontCollection(&mut collection, false)?;
    if let Some(collection) = collection {
        let mut exists = BOOL::default();
        let mut index = 0;
        collection.FindFamilyName(&HSTRING::from(requested), &mut index, &mut exists)?;
        if exists.as_bool() {
            return Ok((requested.to_owned(), false));
        }
    }
    Ok(("Segoe UI".to_owned(), true))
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

pub(super) unsafe fn font(
    factory: &IDWriteFactory2,
    family: PCWSTR,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    icon: bool,
) -> Result<IDWriteTextFormat> {
    let fmt = factory.CreateTextFormat(
        family,
        None,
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
