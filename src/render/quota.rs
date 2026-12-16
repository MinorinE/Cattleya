//! Quota is a read-only view of the already sanitized snapshot. No network,
//! polling, file access, or credential-bearing configuration on the paint path.
use super::card::DrawCtx;
use super::layout::content_rect;
#[cfg(test)]
use super::layout::card_rect_at;
use super::modules::{detail_alpha, draw_scrollbar, inside, ModuleHit, ModuleView};
use super::surface::{lerp_rgb, rect, RectF, Surface};
use super::text::{rasterize_layout, Fonts, GlyphMask};
use super::theme::readable;
use super::Cache;
#[cfg(test)]
use super::ThemePalette;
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
    start: f32,
    pitch: f32,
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
        let tall = deep && body.bottom - body.top >= 119.0 * s;
        let top = body.top + if tall { 8.0 * s } else { 3.0 * s };
        let bottom = top + if tall { 27.0 * s } else { 22.0 * s };
        let refresh = rect(right - 50.0 * s, top, right, bottom);
        let config = (deep || total == 0).then(|| {
            rect(refresh.left - 47.0 * s, top, refresh.left - 5.0 * s, bottom)
        });
        let title = rect(left, top, config.unwrap_or(refresh).left - 4.0 * s, bottom);
        let list_top = bottom + if tall { 8.0 * s } else { 2.0 * s };
        let list_bottom = (body.bottom - if tall { 12.0 * s } else if deep { 4.0 * s } else { 7.0 * s }).max(list_top);
        let list = rect(left, list_top, right, list_bottom);
        let height = list_bottom - list_top;
        let capacity = if deep { (height / (64.0 * s)).floor() as usize } else { 2 };
        let pitch = (height / capacity.max(1) as f32).min(if deep { 78.0 * s } else { 48.0 * s });
        let anchor = view.resolve(super::ActiveModule::Quota, total);
        let offset = anchor.unwrap_or(if deep { view.scroll } else { 0 });
        let first = if capacity > 0 { offset.min(total.saturating_sub(capacity)) } else { 0 };
        let n = capacity.min(total);
        let slack = (height - pitch * n as f32).max(0.0);
        let start = list.top + if deep { 0.0 } else { slack * 0.5 };
        Self { body, title, refresh, config, list, deep, interactive: morph >= 0.90,
            total, capacity, first, start, pitch }
    }

    pub(crate) fn max_scroll(&self) -> usize {
        if self.capacity > 0 { self.total.saturating_sub(self.capacity) } else { 0 }
    }

    pub(crate) fn in_list(&self, x: i32, y: i32) -> bool {
        self.interactive && inside(self.list, x, y)
    }

    pub(crate) fn hit_test(&self, x: i32, y: i32) -> Option<QuotaHit> {
        if !self.interactive || !inside(self.body, x, y) { return None; }
        if inside(self.refresh, x, y) { return Some(QuotaHit::Refresh); }
        self.config.filter(|&r| inside(r, x, y)).map(|_| QuotaHit::Configure)
    }

    fn rows(&self) -> impl Iterator<Item = (usize, RectF)> + '_ {
        (0..self.capacity.min(self.total)).map(|i| {
            let top = self.start + i as f32 * self.pitch;
            (self.first + i, rect(self.list.left, top, self.list.right, top + self.pitch))
        })
    }
}

// Cache exactly the visible labels. The parent's clear_text drops this vector
// on a font/DPI change and release_modules drops it when the feature is closed.
#[derive(Default)]
pub(super) struct QuotaMasks(Vec<Label>);

impl super::Renderer {
    pub(crate) fn invalidate_quota(&mut self) {
        self.cache.quota_masks = QuotaMasks::default();
        if self.presented.as_ref().is_some_and(|card| card.pose.module == super::ActiveModule::Quota) {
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

fn countdown(end: u64, now: u64) -> String {
    let minutes = end.saturating_sub(now).div_ceil(60);
    match minutes {
        0 => "待刷新".to_owned(),
        1..=59 => format!("{minutes}m"),
        60..=1439 => format!("{}h {}m", minutes / 60, minutes % 60),
        _ => format!("{}d {}h", minutes / 1440, minutes / 60 % 24),
    }
}

const AMBER: u32 = 0xffb74d;
const SOFT_RED: u32 = 0xf57982;

fn brand_color(id: u64, fallback: u32) -> u32 {
    use crate::quota::{AGY, CLAUDE, CODEX, DEEPSEEK};
    match usize::try_from(id).ok() {
        Some(CODEX) => 0x10b58b,
        Some(CLAUDE) => 0xe18058,
        Some(AGY) => 0xab88ff,
        Some(DEEPSEEK) => 0x4d78ff,
        _ => fallback,
    }
}

fn remaining_color(percent: f64, brand: u32) -> u32 {
    if percent > 50. { brand } else if percent >= 20. { AMBER } else { SOFT_RED }
}

fn row_status(row: &QuotaRow, error: Option<&str>) -> String {
    match error {
        Some(msg) if row.cached => format!("{msg} · 缓存 {}", row.updated),
        Some(msg) => msg.to_owned(),
        None if row.cached => format!("缓存 {}", row.updated),
        None if row.updated.is_empty() => "待刷新".to_owned(),
        None => format!("更新 {}", row.updated),
    }
}

impl Cache {
    pub(super) unsafe fn draw_quota(
        &mut self, surf: &mut Surface<'_>, ctx: DrawCtx<'_>, s: f32,
        view: ModuleView<'_>, g: &QuotaLayout, opacity: f32,
    ) -> Result<()> {
        let DrawCtx { c, tokens: t, fonts, write, a } = ctx;
        use QuotaHit::*;
        let q = view.quota;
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
        let background = c.surface_style.background_alpha(c.bg_alpha);
        let warning = readable(AMBER, t.card, 4.5);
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
            surf.fill_rounded_rect(r, radius, t.ac, background * if hot { 0.20 } else { 0.095 });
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
        let now = crate::quota::unix_now();
        for (i, r) in g.rows() {
            let row = &rows[i];
            let inset = if g.deep { 12.0 * s } else { 3.0 * s };
            let right = r.right - inset;
            let left = r.left + inset;
            let cy = (r.top + r.bottom) * 0.5;
            let y = if g.deep { r.top + 15.0 * s } else { cy - 3.0 * s };
            let tile_bg = if g.deep {
                let tile = RectF { bottom: r.bottom - 5.0 * s, ..r };
                surf.fill_rounded_rect(tile, 12.0 * s, t.fg, 0.052 * background);
                lerp_rgb(t.card, t.fg, 0.052 * background)
            } else { t.card };
            let brand = readable(brand_color(row.id, t.ac), tile_bg, 4.5);
            surf.fill_circle(left + 3. * s, y, 2.8 * s, brand, 1.);
            let mid = left + (right - left) * if g.deep { 0.41 } else { 0.40 };
            let name = rect(left + 10. * s, y - 10.0 * s, mid, y + 10.0 * s);
            let mut value = RectF { left: mid, right, ..name };
            let err = row.error.or(error);
            let em = if g.deep { 13.0 } else { 11.5 };
            text(surf, &row.name, name, em, Style::Name, t.fg, 1.)?;
            let badge = err.is_some() || row.cached;
            let has_balance = !row.balance.is_empty();
            if badge || g.deep || (row.windows.is_empty() && !has_balance) {
                let status = row_status(row, err);
                let area = if g.deep && row.windows.is_empty() {
                    rect(left, y + 11.*s, right, y + 29.*s)
                } else { value };
                if badge {
                    let label = if !g.deep && row.cached { "缓存" } else { &status };
                    let reserve = if g.deep { 0. } else if has_balance { 48. * s }
                        else { row.windows.len() as f32 * 32. * s };
                    let width = ((label.chars().count() as f32 * 10. + 12.) * s)
                        .min((area.right - area.left - reserve).max(32. * s));
                    let cy = (area.top + area.bottom) * 0.5;
                    let pill = rect((area.right - width).max(area.left), cy - 8.*s, area.right, cy + 8.*s);
                    let tint = if err.is_some() { AMBER } else { brand };
                    surf.fill_rounded_rect(pill, 8.*s, tint, 0.13 * background);
                    let fg = readable(tint, lerp_rgb(tile_bg, tint, 0.13 * background), 4.5);
                    text(surf, label, pill, 10., Style::Button, fg, 1.)?;
                    if !g.deep { value.right = pill.left - 3.*s; }
                } else {
                    let ink = readable(t.mut_fg, tile_bg, 4.5);
                    text(surf, &status, area, 10.5, Style::Value, ink, 1.)?;
                }
            }
            if row.windows.is_empty() {
                text(surf, &row.balance, value, em, Style::Value, brand, 1.)?;
                continue;
            }
            let count = row.windows.len() as f32;
            let value_width = ((value.right - value.left) / count).clamp(0., 38. * s);
            let gap = 10. * s;
            let width = (right - left + gap) / count - gap;
            let bottom = r.bottom - inset;
            let bar_height = if g.deep { 3.5 * s } else { 2. * s };
            for (j, w) in row.windows.iter().enumerate() {
                let color = readable(remaining_color(w.remaining, brand), tile_bg, 4.5);
                let x = left + (width + gap) * j as f32;
                if g.deep {
                    let mut label = format!("{} {:.0}%", w.label, w.remaining);
                    if let Some(end) = w.reset_at {
                        let reset = countdown(end, now);
                        if w.label.len() > 5 && width < 138. * s {
                            label.push(' ');
                            label.push_str(reset.split_once(' ').map_or(reset.as_str(), |(major, _)| major));
                        } else {
                            label.push_str(" · ");
                            label.push_str(&reset);
                        }
                    }
                    text(surf, &label, rect(x, bottom - 24.*s, x + width, bottom - 5.*s),
                        10.5, Style::Meta, color, 1.)?;
                } else {
                    let right = value.right - (count - 1. - j as f32) * value_width;
                    let area = RectF { left: right - value_width, right, ..value };
                    let size = if value_width < 36. * s { 10. } else { em };
                    text(surf, &format!("{:.0}%", w.remaining), area, size, Style::Value, color, 1.)?;
                }
                let bar = rect(x, bottom - bar_height, x + width, bottom);
                surf.fill_rounded_rect(bar, bar_height * 0.5, t.fg, 0.10);
                let fill = RectF { right: x + width * w.remaining.clamp(0., 100.) as f32 / 100., ..bar };
                if fill.right > x { surf.fill_rounded_rect(fill, bar_height * 0.5, color, 1.); }
            }
        }
        self.quota_masks.0.truncate(index);
        surf.set_clip(g.body);
        if g.deep && g.max_scroll() > 0 {
            draw_scrollbar(surf, g.list, g.first, g.capacity, g.total, s, t.mut_fg);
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

    #[test]
    fn remaining_thresholds_are_inclusive_and_brand_colors_distinct() {
        let mut colors = std::collections::BTreeSet::new();
        for id in 0..4 {
            let brand = brand_color(id, 0);
            assert!(colors.insert(brand));
            for (percent, color) in [(19.99, SOFT_RED), (20., AMBER), (50., AMBER), (50.01, brand)] {
                assert_eq!(remaining_color(percent, brand), color);
                for bg in [0x18191b, 0xf4f1e9] {
                    assert!(super::super::contrast_ratio(readable(color, bg, 4.5), bg) >= 4.5);
                }
            }
        }
    }

    #[test]
    fn a_blocked_window_is_not_a_cached_response() {
        let mut row = QuotaRow { updated: "12:04".into(), ..Default::default() };
        assert_eq!(row_status(&row, Some("暂不可用")), "暂不可用");
        row.cached = true;
        assert_eq!(row_status(&row, Some("限流中")), "限流中 · 缓存 12:04");
    }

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
    fn bitmap_limited_deep_quota_keeps_a_scrollable_row() {
        let c = Config { dock_mode: DockMode::Floating, width: 960, height: 96, card_scale: 1.60, ..sample() };
        let s = super::super::effective_scale(&c, 240);
        let q = QuotaSnapshot { rows: vec![QuotaRow::default(); 3], ..Default::default() };
        let view = ModuleView { quota: Some(&q), scroll: 1, ..Default::default() };
        let g = QuotaLayout::new(&c, s, 1.0, 1.0, view);
        assert!(g.refresh.bottom <= g.list.top);
        assert_eq!(g.max_scroll(), 2);
        assert_eq!(g.rows().map(|(i, _)| i).collect::<Vec<_>>(), [1]);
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
    fn countdown_never_invents_credit_after_the_window_expires() {
        assert_eq!(countdown(9100, 1000), "2h 15m");
        assert_eq!(countdown(999, 1000), "待刷新");
        assert_eq!(countdown(1001, 1000), "1m");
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
            let card = QuotaLayout::new(&c, 1.0, 1.0, 0.0, view);
            let tokens = ThemePalette::preset(c.theme);
            let ctx = DrawCtx { c: &c, tokens: &tokens, fonts: r.fonts.as_ref().ok_or(E_FAIL)?, write: &r.write, a: &r.animation };
            unsafe {
                r.cache.draw_quota(&mut surf, ctx, 1.0, view, &card, 1.0)?;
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
