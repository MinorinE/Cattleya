//! DirectWrite formats and bounded, non-persistent clipboard previews.
use super::{ACTION_SIZE, CLOSE_W, HEADER_BTN_H};
use crate::render::{rasterize_text, rect, GlyphMask, RectF, Surface};
use std::cell::RefCell;

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::BOOL;
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory2, IDWriteFontCollection, IDWriteTextFormat,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_LINE_METRICS, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};

pub(super) const MAX_PREVIEW_CHARS: usize = 180;
pub(super) const MAX_NOTE_CHARS: usize = 120;

pub(super) struct ScaledFonts {
    pub(super) title: IDWriteTextFormat,
    pub(super) body_single: IDWriteTextFormat,
    pub(super) body_wrap: IDWriteTextFormat,
    pub(super) meta: IDWriteTextFormat,
    pub(super) button: IDWriteTextFormat,
    pub(super) range: IDWriteTextFormat,
    pub(super) footer: IDWriteTextFormat,
    pub(super) empty_title: IDWriteTextFormat,
    pub(super) empty_sub: IDWriteTextFormat,
    pub(super) close_icon: GlyphMask,
    pub(super) pin_icon: GlyphMask,
    pub(super) pinned_icon: GlyphMask,
    pub(super) delete_icon: GlyphMask,
}

pub(super) struct FontBank {
    pub(super) write: IDWriteFactory2,
    ui_family: PCWSTR,
    icon_family: Option<PCWSTR>,
    scale_bits: u32,
    pub(super) scaled: ScaledFonts,
}

unsafe fn has_family(collection: &IDWriteFontCollection, family: PCWSTR) -> bool {
    let mut index = 0;
    let mut exists = BOOL::default();
    collection.FindFamilyName(family, &mut index, &mut exists).is_ok() && exists.as_bool()
}

unsafe fn make_format(
    write: &IDWriteFactory2,
    family: PCWSTR,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    align: DWRITE_TEXT_ALIGNMENT,
    wrap: DWRITE_WORD_WRAPPING,
    ellipsis: bool,
) -> Result<IDWriteTextFormat> {
    let fmt = write.CreateTextFormat(
        family,
        None,
        weight,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        size.max(1.0),
        w!("zh-CN"),
    )?;
    fmt.SetWordWrapping(wrap)?;
    fmt.SetTextAlignment(align)?;
    fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
    if ellipsis {
        let sign = write.CreateEllipsisTrimmingSign(&fmt)?;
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

impl ScaledFonts {
    unsafe fn new(
        write: &IDWriteFactory2,
        ui_family: PCWSTR,
        icon_family: Option<PCWSTR>,
        s: f32,
    ) -> Result<Self> {
        let label = |size, weight, alignment| make_format(write, ui_family, size * s,
            weight, alignment, DWRITE_WORD_WRAPPING_NO_WRAP, true);
        let title = label(14.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?;
        let body_single = label(12.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?;
        let body_wrap = make_format(write, ui_family, 12.5 * s, DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_WRAP, false)?;
        let meta = label(11.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?;
        let button = label(12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?;
        let range = label(11.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING)?;
        let footer = label(11.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?;
        let empty_title = label(14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?;
        let empty_sub = label(12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER)?;

        let (glyph_family, close_glyph, pin_glyph, pinned_glyph, delete_glyph) =
            if let Some(family) = icon_family {
                (family, "\u{E711}", "\u{E718}", "\u{E840}", "\u{E74D}")
            } else {
                (ui_family, "×", "○", "●", "×")
            };
        let icon = |size| make_format(write, glyph_family, size * s, DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP, false);
        let close_fmt = icon(12.)?;
        let action_fmt = icon(12.5)?;
        let close_icon = rasterize_text(write, close_glyph, &close_fmt, CLOSE_W * s, HEADER_BTN_H * s)?;
        let pin_icon = rasterize_text(write, pin_glyph, &action_fmt, ACTION_SIZE * s, ACTION_SIZE * s)?;
        let pinned_icon = rasterize_text(write, pinned_glyph, &action_fmt, ACTION_SIZE * s, ACTION_SIZE * s)?;
        let delete_icon = rasterize_text(write, delete_glyph, &action_fmt, ACTION_SIZE * s, ACTION_SIZE * s)?;

        Ok(Self {
            title,
            body_single,
            body_wrap,
            meta,
            button,
            range,
            footer,
            empty_title,
            empty_sub,
            close_icon,
            pin_icon,
            pinned_icon,
            delete_icon,
        })
    }
}

impl FontBank {
    unsafe fn new(scale: f32) -> Result<Self> {
        let write = DWriteCreateFactory::<IDWriteFactory2>(DWRITE_FACTORY_TYPE_SHARED)?;
        let mut collection = None;
        write.GetSystemFontCollection(&mut collection, false)?;
        let ui_family = if collection.as_ref().is_some_and(|c| has_family(c, w!("Microsoft YaHei UI"))) {
            w!("Microsoft YaHei UI")
        } else {
            w!("Segoe UI")
        };
        let icon_family = collection.as_ref().and_then(|c| {
            if has_family(c, w!("Segoe Fluent Icons")) {
                Some(w!("Segoe Fluent Icons"))
            } else if has_family(c, w!("Segoe MDL2 Assets")) {
                Some(w!("Segoe MDL2 Assets"))
            } else {
                None
            }
        });
        let scaled = ScaledFonts::new(&write, ui_family, icon_family, scale)?;
        Ok(Self {
            write,
            ui_family,
            icon_family,
            scale_bits: scale.to_bits(),
            scaled,
        })
    }

    unsafe fn ensure_scale(&mut self, scale: f32) -> Result<()> {
        let bits = scale.to_bits();
        if self.scale_bits != bits {
            self.scaled = ScaledFonts::new(&self.write, self.ui_family, self.icon_family, scale)?;
            self.scale_bits = bits;
        }
        Ok(())
    }
}

thread_local! {
    static FONTS: RefCell<Option<FontBank>> = const { RefCell::new(None) };
}

fn sanitize_char(ch: char) -> char {
    if ch.is_control() || matches!(ch, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
        ' '
    } else {
        ch
    }
}

pub(super) fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let mut chars = raw.trim().chars();
    let mut out: String = chars.by_ref().take(max_chars).map(sanitize_char).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// Bound and sanitize raw clipboard text for a 2-line preview without retaining
/// or mutating the underlying clipboard entry.
pub(super) fn prepare_preview(raw: &str) -> (String, bool) {
    // Limit both whitespace scanning and shaping work, even for very large clips.
    let end = raw.char_indices().nth(4096).map_or(raw.len(), |(at, _)| at);
    let mut lines = raw[..end].split(['\r', '\n']).map(str::trim).filter(|line| !line.is_empty());
    let mut preview = String::new();
    let mut remaining = MAX_PREVIEW_CHARS;
    for line in lines.by_ref().take(2) {
        if remaining == 0 { return (preview, true); }
        if !preview.is_empty() { preview.push('\n'); }
        for ch in line.chars() {
            if remaining == 0 { return (preview, true); }
            preview.push(sanitize_char(ch));
            remaining -= 1;
        }
    }
    (preview, lines.next().is_some() || end < raw.len())
}

pub(super) unsafe fn draw_text(
    surf: &mut Surface<'_>,
    write: &IDWriteFactory2,
    fmt: &IDWriteTextFormat,
    text: &str,
    area: RectF,
    rgb: u32,
    alpha: f32,
) -> Result<()> {
    let w = area.right - area.left;
    let h = area.bottom - area.top;
    if text.is_empty() || w <= 0.0 || h <= 0.0 || alpha <= 0.0 {
        return Ok(());
    }
    let mask = rasterize_text(write, text, fmt, w, h)?;
    surf.draw_mask(&mask, area.left, area.top, area, rgb, alpha);
    Ok(())
}

pub(super) unsafe fn draw_two_line_preview(
    surf: &mut Surface<'_>,
    fonts: &FontBank,
    raw: &str,
    area: RectF,
    s: f32,
    rgb: u32,
    alpha: f32,
) -> Result<()> {
    let w = area.right - area.left;
    let h = area.bottom - area.top;
    if w <= 1.0 || h <= 1.0 {
        return Ok(());
    }
    let (preview, truncated) = prepare_preview(raw);
    if preview.is_empty() {
        return Ok(());
    }

    let units: Vec<u16> = preview.encode_utf16().collect();
    let layout = fonts.write.CreateTextLayout(&units, &fonts.scaled.body_wrap, w, h * 4.0)?;
    let mut line_count = 0u32;
    let _ = layout.GetLineMetrics(None, &mut line_count);
    if line_count == 0 {
        return Ok(());
    }
    let mut metrics = vec![DWRITE_LINE_METRICS::default(); line_count as usize];
    layout.GetLineMetrics(Some(&mut metrics), &mut line_count)?;
    let line_count = (line_count as usize).min(metrics.len());
    if line_count == 0 {
        return Ok(());
    }

    if line_count == 1 && !truncated {
        return draw_text(surf, &fonts.write, &fonts.scaled.body_single, &preview, area, rgb, alpha);
    }

    let first_total = (metrics[0].length as usize).min(units.len());
    let first_visible = first_total.saturating_sub(metrics[0].newlineLength as usize);
    let line1_owned = String::from_utf16_lossy(&units[..first_visible]);
    let line1 = line1_owned.trim_end();

    let mut line2 = if first_total < units.len() {
        String::from_utf16_lossy(&units[first_total..])
            .replace('\n', " ")
            .trim()
            .to_owned()
    } else {
        String::new()
    };

    if truncated && line_count <= 2 {
        if line2.is_empty() {
            let mut single = line1.to_owned();
            single.push('…');
            return draw_text(surf, &fonts.write, &fonts.scaled.body_single, &single, area, rgb, alpha);
        }
        line2.push('…');
    } else if line_count > 2
        && !line2.ends_with('…')
        && metrics.get(1).is_some_and(|m| m.newlineLength > 0)
    {
        line2.push('…');
    }

    if line2.is_empty() {
        return draw_text(surf, &fonts.write, &fonts.scaled.body_single, line1, area, rgb, alpha);
    }

    let mid = (area.top + area.bottom) * 0.5;
    let row_h = (h * 0.5).min(21.0 * s);
    let top_rect = rect(area.left, mid - row_h, area.right, mid);
    let bot_rect = rect(area.left, mid, area.right, mid + row_h);
    draw_text(surf, &fonts.write, &fonts.scaled.body_single, line1, top_rect, rgb, alpha)?;
    draw_text(surf, &fonts.write, &fonts.scaled.body_single, &line2, bot_rect, rgb, alpha)
}

pub(super) unsafe fn with_fonts(scale: f32, draw: impl FnOnce(&FontBank) -> Result<()>) -> Result<()> {
    FONTS.with(|slot| {
        let mut guard = slot.borrow_mut();
        let bank = match guard.as_mut() {
            Some(bank) => { bank.ensure_scale(scale)?; bank }
            None => guard.insert(FontBank::new(scale)?),
        };
        draw(bank)
    })
}
