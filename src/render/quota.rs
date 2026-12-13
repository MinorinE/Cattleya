//! Quota is a read-only view of the already sanitized snapshot. No network,
//! clocks, file access, or credential-bearing configuration on the paint path.
use super::animation::Animation;
use super::layout::content_rect;
#[cfg(test)]
use super::layout::card_rect_at;
use super::modules::{detail_alpha, ModuleHit, ModuleView};
use super::surface::{lerp_rgb, rect, RectF, Surface};
use super::text::{rasterize_layout, Fonts, GlyphMask};
use super::{Cache, ThemePalette};
use crate::config::Config;
use crate::quota::QuotaRow;
use windows::core::Result;
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory2, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_RANGE,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QuotaHit {
    Refresh,
    Configure,
}

fn contains(r: RectF, x: i32, y: i32) -> bool {
    let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

pub(crate) struct QuotaLayout {
    body: RectF,
    title: RectF,
    refresh: RectF,
    config: Option<RectF>,
    list: RectF,
    deep: bool,
    interactive: bool,
    total: usize,
    capacity: usize,
    pub(super) first: usize,
    rows: Vec<(usize, RectF)>,
}

impl QuotaLayout {
    #[cfg(test)]
    pub(crate) fn new(c: &Config, s: f32, morph: f32, deep_t: f32, view: ModuleView<'_>) -> Self {
        Self::for_card(c, card_rect_at(c, morph, deep_t, s), s, morph, deep_t, view)
    }

    pub(super) fn for_card(c: &Config, card: windows::Win32::Foundation::RECT,
        s: f32, morph: f32, deep_t: f32, view: ModuleView<'_>) -> Self {
        let body = content_rect(c, card, s);
        let total = view.quota.map_or(0, |q| q.rows.len());
        let deep = deep_t >= 0.5;
        let pad = if deep { 14.0 * s } else { 11.0 * s };
        let left = (body.left + pad).round();
        let right = (body.right - pad).round();
        let top = body.top + if deep { 8.0 * s } else { 3.0 * s };
        let bottom = top + if deep { 27.0 * s } else { 22.0 * s };
        let refresh = rect(right - 50.0 * s, top, right, bottom);
        let config = (deep || total == 0).then(|| {
            rect(refresh.left - 47.0 * s, top, refresh.left - 5.0 * s, bottom)
        });
        let title = rect(left, top, config.unwrap_or(refresh).left - 4.0 * s, bottom);
        let list_top = bottom + if deep { 8.0 * s } else { 2.0 * s };
        let list_bottom = (body.bottom - if deep { 12.0 * s } else { 7.0 * s }).max(list_top);
        let list = rect(left, list_top, right, list_bottom);
        let height = list_bottom - list_top;
        let capacity = if deep { (height / (64.0 * s)).floor() as usize } else { 2 };
        let pitch = (height / capacity.max(1) as f32).min(if deep { 78.0 * s } else { 48.0 * s });
        let anchor = view.resolve(super::ActiveModule::Quota, total);
        let offset = anchor.unwrap_or(if deep { view.scroll } else { 0 });
        let first = if capacity > 0 { offset.min(total.saturating_sub(capacity)) } else { 0 };
        let n = capacity.min(total - first);
        let slack = (height - pitch * n as f32).max(0.0);
        let y = list.top + if deep { 0.0 } else { slack * 0.5 };
        let rows = (0..n).map(|i| {
            let top = y + i as f32 * pitch;
            (first + i, rect(list.left, top, list.right, top + pitch))
        }).collect();
        Self { body, title, refresh, config, list, deep, interactive: morph >= 0.90,
            total, capacity, first, rows }
    }

    pub(crate) fn max_scroll(&self) -> usize {
        if self.capacity > 0 { self.total.saturating_sub(self.capacity) } else { 0 }
    }

    pub(crate) fn in_list(&self, x: i32, y: i32) -> bool {
        self.interactive && contains(self.list, x, y)
    }

    pub(crate) fn hit_test(&self, x: i32, y: i32) -> Option<QuotaHit> {
        if !self.interactive || !contains(self.body, x, y) { return None; }
        if contains(self.refresh, x, y) { return Some(QuotaHit::Refresh); }
        if self.config.is_some_and(|r| contains(r, x, y)) { return Some(QuotaHit::Configure); }
        None
    }

    fn rows(&self) -> impl Iterator<Item = (usize, RectF)> + '_ {
        self.rows.iter().copied()
    }
}

// Cache exactly the visible labels. The parent's clear_text drops this vector
// on a font/DPI change and release_modules drops it when the feature is closed.
#[derive(Default)]
pub(super) struct QuotaMasks(Vec<Label>);

impl super::Renderer {
    pub(crate) fn invalidate_quota(&mut self) {
        self.cache.quota_masks = QuotaMasks::default();
        if self.presented.as_ref().is_some_and(|card| card.quota().is_some()) {
            self.presented = None;
        }
        self.cache.list_key = None;
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Style { Heading, Name, Value, Meta, Button, Hint }

struct Label {
    text: String,
    style: Style,
    size: (f32, f32, f32),
    mask: GlyphMask,
}

impl QuotaMasks {
    #[allow(clippy::too_many_arguments)]
    unsafe fn glyph(
        &mut self, index: usize, write: &IDWriteFactory2, fonts: &Fonts,
        text: &str, area: RectF, em: f32, style: Style,
    ) -> Result<&GlyphMask> {
        let size = (area.right - area.left, area.bottom - area.top, em);
        if !self.0.get(index).is_some_and(|v| v.text == text && v.size == size && v.style == style) {
            let format = match style {
                Style::Heading | Style::Value => &fonts.title,
                _ => &fonts.artist,
            };
            let units: Vec<_> = text.encode_utf16().collect();
            let layout = format.layout(write, &units, size.0, size.1)?;
            layout.SetFontSize(em, DWRITE_TEXT_RANGE { startPosition: 0, length: units.len() as u32 })?;
            match style {
                Style::Value => layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?,
                Style::Button | Style::Hint => layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?,
                _ => {}
            }
            let mask = rasterize_layout(write, &layout, size.0, size.1)?;
            let entry = Label { text: text.to_owned(), style, size, mask };
            if let Some(slot) = self.0.get_mut(index) { *slot = entry; } else { self.0.push(entry); }
        }
        Ok(&self.0[index].mask)
    }
}

fn number(n: f64) -> String {
    if n == 0.0 { return "0".to_owned(); }
    if n.abs() >= 1e9 || n.abs() < 0.0001 { return format!("{n:.2e}"); }
    let value = if n.abs() < 1.0 { format!("{n:.4}") } else { format!("{n:.2}") };
    value.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn amount(row: &QuotaRow, deep: bool) -> (String, Option<f32>) {
    let remaining = row.remaining.filter(|n| n.is_finite());
    let total = row.total.filter(|n| n.is_finite() && *n > 0.0);
    let fraction = remaining.zip(total).map(|(n, total)| (n / total).clamp(0.0, 1.0) as f32);
    let mut value = if let Some(n) = remaining {
        let mut value = number(n);
        if let Some(t) = total.filter(|_| deep) { value.push_str(&format!(" / {}", number(t))); }
        value
    } else if let Some(n) = row.used.filter(|n| n.is_finite()) {
        format!("已用 {}", number(n))
    } else {
        let value = if deep && row.error.is_some() { "—" } else { row.error.unwrap_or("待刷新") };
        return (value.to_owned(), None);
    };
    if !row.unit.is_empty() { value.push(' '); value.push_str(&row.unit); }
    (value, fraction)
}

impl Cache {
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn draw_quota(
        &mut self, surf: &mut Surface<'_>, c: &Config, t: &ThemePalette,
        fonts: &Fonts, write: &IDWriteFactory2, s: f32, a: &Animation,
        view: ModuleView<'_>, opacity: f32,
    ) -> Result<()> {
        use QuotaHit::*;
        let q = view.quota;
        let g = view.card.and_then(super::CardManifest::quota).ok_or(windows::Win32::Foundation::E_FAIL)?;
        let loading = q.is_some_and(|q| q.loading);
        let error = q.and_then(|q| q.error);
        let mut index = 0;
        let mut text = |surf: &mut Surface<'_>, value: &str, r: RectF, em: f32,
                        style: Style, ink: u32, alpha: f32| -> Result<()> {
            if value.is_empty() || r.right <= r.left || r.bottom <= r.top { return Ok(()); }
            let glyph = self.quota_masks.glyph(index, write, fonts, value, r, em * s, style)?;
            index += 1;
            surf.draw_card_mask(glyph, r.left, r.top, r, ink, alpha, c.bg_alpha == 0);
            Ok(())
        };
        surf.set_clip(g.body);
        surf.set_opacity(opacity * detail_alpha(a.deep_t));
        let warning = lerp_rgb(t.fg, 0xf49445, 0.72);
        let dot = if loading { t.ac } else if error.is_some()
            || q.is_some_and(|q| q.rows.iter().any(|row| row.error.is_some())) {
            warning
        } else if g.total == 0 { t.mut_fg } else { t.ac };
        let title = if g.deep && g.title.right - g.title.left >= 80.0 * s { "Agent 额度" } else { "额度" };
        text(surf, title, g.title, if g.deep { 14.0 } else { 12.0 }, Style::Heading, t.fg, 1.0)?;
        for (button, hit) in [(g.config, Configure), (Some(g.refresh), Refresh)] {
            let Some(r) = button else { continue };
            let hot = view.hovered == Some(ModuleHit::Quota(hit));
            let radius = (r.bottom - r.top) * 0.5;
            surf.fill_rounded_rect(r, radius, t.ac, if hot { 0.20 } else { 0.095 });
            let (label, area) = if hit == Configure {
                ("配置", r)
            } else {
                surf.fill_circle(r.left + 9.0 * s, (r.top + r.bottom) * 0.5, 2.6 * s, dot, 1.0);
                (if loading { "刷新中" } else { "刷新" }, RectF { left: r.left + 10.0 * s, ..r })
            };
            text(surf, label, area, 11.0, Style::Button, t.ac, 1.0)?;
        }

        surf.set_clip(g.list);
        let rows: &[QuotaRow] = q.map_or(&[][..], |v| v.rows.as_slice());
        if rows.is_empty() {
            let msg = if loading { "正在刷新…" } else if g.deep {
                error.unwrap_or("点击「配置」启用渠道")
            } else {
                error.unwrap_or("展开卡片后点「配置」")
            };
            text(surf, msg, g.list, 12.0, Style::Hint, t.mut_fg, 1.0)?;
        }
        for (i, r) in g.rows() {
            let row = &rows[i];
            let right = r.right - if g.deep { 12.0 * s } else { 3.0 * s };
            let left = r.left + if g.deep { 12.0 * s } else { 3.0 * s };
            let y = if g.deep { r.top + 17.0 * s } else { (r.top + r.bottom) * 0.5 - 3.0 * s };
            if g.deep {
                let tile = RectF { bottom: r.bottom - 5.0 * s, ..r };
                surf.fill_rounded_rect(tile, 12.0 * s, t.fg, 0.052);
                let mut note = if row.updated.is_empty() { String::new() } else { format!("更新 {}", row.updated) };
                if let Some(err) = row.error.or(error) {
                    if !note.is_empty() { note.push_str(" · "); }
                    note.push_str(err);
                    if err.contains("密钥") { note.push_str(" · 请点「配置」"); }
                } else if let Some(reset) = &row.reset {
                    if !note.is_empty() { note.push_str(" · "); }
                    note.push_str("重置 ");
                    note.push_str(reset);
                }
                let meta = rect(left, y + 9.0 * s, right, y + 27.0 * s);
                text(surf, &note, meta, 11.0, Style::Meta, t.mut_fg, 1.0)?;
            }
            let mid = left + (right - left) * if g.deep { 0.385 } else { 0.46 };
            let name = rect(left, y - 10.0 * s, mid - 3.0 * s, y + 10.0 * s);
            let value = RectF { left: mid, right, ..name };
            let (mut amount, fraction) = amount(row, g.deep);
            if !g.deep {
                if let Some(err) = row.error.or(error) { amount = err.to_owned(); }
            }
            let ink = if row.error.is_some() || error.is_some() { t.mut_fg } else { t.fg };
            let em = if g.deep { 13.0 } else { 12.0 };
            text(surf, &row.name, name, em, Style::Name, t.fg, 1.0)?;
            text(surf, &amount, value, em, Style::Value, ink, 1.0)?;
            if let Some(f) = fraction {
                let bottom = r.bottom - if g.deep { 14.0 * s } else { 3.0 * s };
                let h = if g.deep { 4.0 * s } else { 2.5 * s };
                let bar = rect(left, bottom - h, right, bottom);
                surf.fill_rounded_rect(bar, h * 0.5, t.fg, 0.10);
                let fill = RectF { right: left + (right - left) * f, ..bar };
                surf.fill_rounded_rect(fill, h * 0.5, t.ac, 0.95);
            }
        }
        self.quota_masks.0.truncate(index);
        surf.set_clip(g.body);
        if g.max_scroll() > 0 {
            let h = g.list.bottom - g.list.top;
            let thumb = (h * g.capacity as f32 / g.total as f32).max(12.0 * s).min(h);
            let y = g.list.top + (h - thumb) * g.first as f32 / g.max_scroll() as f32;
            surf.fill_rounded_rect(rect(g.list.right + 4.0 * s, y, g.list.right + 6.5 * s, y + thumb),
                1.25 * s, t.mut_fg, 0.48);
        }
        surf.set_opacity(opacity);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CardStyle, DockMode, MIN_HEIGHT, MIN_WIDTH};
    use crate::quota::QuotaSnapshot;

    fn sample() -> Config {
        Config {
            enable_quota: true, dock_mode: DockMode::Island, width: MIN_WIDTH, height: MIN_HEIGHT,
            ..Config::default()
        }
    }

    fn center(r: RectF) -> (i32, i32) {
        (((r.left + r.right) / 2.0) as i32, ((r.top + r.bottom) / 2.0) as i32)
    }

    #[test]
    fn quick_view_ignores_old_scroll_and_shows_only_first_two_platforms() {
        let q = QuotaSnapshot { rows: vec![QuotaRow::default(); 6], ..Default::default() };
        let view = ModuleView { quota: Some(&q), scroll: usize::MAX, ..Default::default() };
        let g = QuotaLayout::new(&sample(), 1.25, 1.0, 0.0, view);
        assert_eq!(g.rows().map(|(i, _)| i).collect::<Vec<_>>(), [0, 1]);
        assert_eq!(g.max_scroll(), 4);
        let (x, y) = center(g.refresh);
        assert_eq!(g.hit_test(x, y), Some(QuotaHit::Refresh));
        let (x, y) = center(g.list);
        assert!(g.in_list(x, y));
        assert_eq!(g.hit_test(x, y), None);
    }

    #[test]
    fn deep_list_clamps_last_page_and_never_scrolls_the_toolbar() {
        let q = QuotaSnapshot { rows: vec![QuotaRow::default(); 20], ..Default::default() };
        let view = ModuleView { quota: Some(&q), scroll: usize::MAX, ..Default::default() };
        for style in [CardStyle::Horizontal, CardStyle::Portrait] {
            let c = Config { card_style: style, ..sample() };
            for s in [0.75, 1.0, 1.25, 2.0] {
                let g = QuotaLayout::new(&c, s, 1.0, 1.0, view);
                assert!(g.max_scroll() > 0);
                assert_eq!(g.rows().next().map(|(i, _)| i), Some(g.max_scroll()));
                assert_eq!(g.rows().last().map(|(i, _)| i), Some(19));
                for (_, r) in g.rows() {
                    assert!(r.top >= g.list.top && r.bottom <= g.list.bottom + 0.01);
                    let (x, y) = center(r);
                    assert!(g.in_list(x, y));
                    assert_eq!(g.hit_test(x, y), None);
                }
                let Some(button) = g.config else { panic!("missing config button") };
                assert!(button.right < g.refresh.left);
                let (x, y) = center(button);
                assert!(!g.in_list(x, y));
                assert_eq!(g.hit_test(x, y), Some(QuotaHit::Configure));
            }
        }
    }

    #[test]
    fn empty_page_has_configuration_action_but_no_hidden_or_folded_hits() {
        for deep in [0.0, 1.0] {
            for morph in [0.75, 1.0] {
                let g = QuotaLayout::new(&sample(), 1.0, morph, deep, ModuleView::default());
                assert_eq!(g.max_scroll(), 0);
                assert_eq!(g.rows().count(), 0);
                let Some(button) = g.config else { panic!("missing config shortcut") };
                let (x, y) = center(button);
                assert_eq!(g.hit_test(x, y), (morph >= 0.90).then_some(QuotaHit::Configure));
            }
        }
    }

    #[test]
    fn currency_is_not_a_percentage_and_progress_requires_a_known_total() {
        let mut row = QuotaRow { remaining: Some(12.5), unit: "USD".into(), ..Default::default() };
        assert_eq!(amount(&row, true), ("12.5 USD".into(), None));
        row.total = Some(0.0);
        assert_eq!(amount(&row, false).1, None);
        row.total = Some(50.0);
        assert_eq!(amount(&row, true), ("12.5 / 50 USD".into(), Some(0.25)));
        row.remaining = Some(100.0);
        assert_eq!(amount(&row, false).1, Some(1.0));
        row.remaining = Some(-1.0);
        assert_eq!(amount(&row, false).1, Some(0.0));
        row.remaining = None;
        row.error = Some("缺少密钥");
        assert_eq!(amount(&row, false), ("缺少密钥".into(), None));
    }

    #[test]
    fn loading_changes_pixels_and_release_drops_visible_masks() -> Result<()> {
        use crate::render::{ensure_fonts_for, physical_size, Renderer};
        use windows::Win32::Foundation::E_FAIL;

        let c = sample();
        let mut r = unsafe { Renderer::new(1.0)? };
        let mut q = QuotaSnapshot::default();
        unsafe {
            r.ensure_canvas(physical_size(&c, 1.0))?;
            ensure_fonts_for(&r.write, &r.catalog, r.icon_family, &mut r.fonts, &mut r.cache, &c, 1.0)?;
        }
        let draw = |r: &mut Renderer, q: &QuotaSnapshot| -> Result<Vec<u32>> {
            let mut surf = unsafe { Surface::new(r.dib.as_mut().ok_or(E_FAIL)?) };
            surf.clear();
            let view = ModuleView { quota: Some(q), ..Default::default() };
            let card = crate::render::CardManifest::prepare(&c, crate::render::CardPose {
                hwnd: Default::default(), dpi: 96, module: crate::render::ActiveModule::Quota,
                revision: 0, quota_epoch: q.epoch, morph: 1.0, depth: 0.0, scale: 1.0, size: (1, 1),
            }, view);
            let view = ModuleView { card: Some(&card), ..view };
            unsafe {
                r.cache.draw_quota(&mut surf, &c, &ThemePalette::preset(c.theme),
                    r.fonts.as_ref().ok_or(E_FAIL)?, &r.write, 1.0, &r.animation, view, 1.0)?;
            }
            Ok(surf.pixels().to_vec())
        };
        let empty = draw(&mut r, &q)?;
        assert!(empty.iter().any(|&p| p != 0));
        q.loading = true;
        assert!(empty != draw(&mut r, &q)?);
        assert!(!r.cache.quota_masks.0.is_empty());
        r.invalidate_quota();
        assert_eq!(r.cache.quota_masks.0.capacity(), 0);
        assert!(r.dib.is_some());
        assert!(empty != draw(&mut r, &q)?);
        r.release_modules();
        assert_eq!(r.cache.quota_masks.0.capacity(), 0);
        assert!(r.dib.is_none());
        Ok(())
    }
}
