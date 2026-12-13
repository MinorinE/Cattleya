//! Visible rows are laid out once in client pixels. Drawing, the native input
//! overlay and pointer handling all consume these same rectangles.
use super::animation::{ActiveModule, Animation};
use super::card::{draw_controls, draw_favorite, CONTROL_ORDER};
use super::layout::{card_rect_at, content_rect, smooth, ControlHit};
use super::surface::{lerp_rgb, rect, RectF, Surface};
use super::text::{rasterize_layout, Fonts, GlyphMask, TextStyle};
use super::{Cache, Caption, LabelMask, ThemePalette};
use crate::{clipboard::Clip, config::Config, smtc::MediaSnapshot, todo::TodoItem};
use windows::core::Result;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory2, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_RANGE,
};

mod manifest;
pub(crate) use manifest::{CardAction, CardManifest, CardPose, RowAnchor};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModuleHit {
    Quota(super::QuotaHit),
    Notifications(super::NotificationHit),
    TodoInput,
    TodoToggle(usize),
    TodoDelete(usize),
    TodoClearCompleted,
    ClipCopy(usize),
    ClipPin(usize),
    ClipDelete(usize),
    ClipClearUnpinned,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ModuleView<'a> {
    pub(crate) todos: &'a [TodoItem],
    pub(crate) clips: &'a [Clip],
    pub(crate) quota: Option<&'a crate::quota::QuotaSnapshot>,
    pub(crate) notifications: Option<&'a crate::notifications::Snapshot>,
    pub(crate) notification_badge: Option<&'a str>,
    pub(crate) activity: Option<(&'a crate::notifications::Entry, bool)>, // row, explicitly opened
    pub(crate) revision: u64,
    pub(crate) anchor: Option<RowAnchor>,
    pub(crate) card: Option<&'a CardManifest>,
    pub(crate) save_failed: bool,
    pub(crate) scroll: usize, // Offset in whole rows, not device pixels.
    pub(crate) hovered: Option<ModuleHit>,
    pub(crate) copied: Option<usize>,
}

pub(super) fn inside(r: RectF, x: i32, y: i32) -> bool {
    let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
    r.left <= x && x < r.right && r.top <= y && y < r.bottom
}

fn pixels(r: RectF) -> RECT {
    RECT {
        left: r.left.round() as i32, top: r.top.round() as i32,
        right: r.right.round() as i32, bottom: r.bottom.round() as i32,
    }
}

fn center(r: RectF) -> (f32, f32) {
    ((r.left + r.right) * 0.5, (r.top + r.bottom) * 0.5)
}

#[derive(Clone, Copy)]
struct Row {
    object: RowAnchor,
    index: usize,
    line: RectF,
    primary: RectF,
    pin: Option<RectF>,
    delete: Option<RectF>,
}

pub(crate) struct ModuleLayout {
    body: RectF,
    todo: bool,
    deep: bool,
    interactive: bool,
    s: f32,
    input: Option<RectF>,
    list: RectF,
    footer: RectF,
    can_clear: bool,
    total: usize,
    first: usize,
    capacity: usize,
    rows: Vec<Row>,
}

impl ModuleLayout {
    #[cfg(test)]
    pub(crate) fn new(
        c: &Config, s: f32, morph: f32, deep_t: f32, module: ActiveModule, view: ModuleView<'_>,
    ) -> Self {
        Self::for_card(c, card_rect_at(c, morph, deep_t, s), s, morph, deep_t, module, view)
    }

    fn for_card(
        c: &Config, card: RECT, s: f32, morph: f32, deep_t: f32, module: ActiveModule, view: ModuleView<'_>,
    ) -> Self {
        let module = module.resolve(c);
        let todo = module == ActiveModule::Todo;
        let deep = deep_t >= 0.5;
        let body = content_rect(c, card, s);
        // TodoList maintains a stable unfinished prefix, Clipboard a pinned one.
        let (total, can_clear) = match module {
            ActiveModule::Todo => {
                let open = view.todos.partition_point(|item| !item.done);
                (if deep { view.todos.len() } else { open }, open < view.todos.len())
            }
            ActiveModule::Clipboard => (view.clips.len(), view.clips.last().is_some_and(|e| !e.pinned)),
            ActiveModule::Music | ActiveModule::Quota | ActiveModule::Notifications => (0, false),
        };
        let can_clear = can_clear && !(todo && view.save_failed);
        let pad = (if deep { 14.0 } else { 10.0 }) * s;
        let (left, right) = ((body.left + pad).round(), (body.right - pad).round());
        let top = body.top + (if deep { 9.0 } else { 3.0 }) * s;
        let input = (deep && todo).then(|| rect(left, top, right, top + 34.0 * s));
        let list_top = input.map_or(top, |r| r.bottom + 6.0 * s);
        let bottom = body.bottom - (if deep { 10.0 } else { 5.0 }) * s;
        let (cx, _) = center(body);
        let half = (0.5 * (right - left)).min(61.0 * s);
        let footer = rect(cx - half, bottom - (if deep { 28.0 } else { 20.0 }) * s,
            cx + half, bottom);
        let list_bottom = footer.top - if deep { 5.0 * s } else { 0.0 };
        let available = (list_bottom - list_top).max(0.0);
        let capacity = if deep {
            (available / (35.0 * s)).floor() as usize
        } else {
            ((available / (27.0 * s)).floor() as usize).min(3)
        };
        let pitch = (available / capacity.max(1) as f32).min((if deep { 40.0 } else { 34.0 }) * s);
        let last = total.saturating_sub(capacity);
        let first = if let Some(index) = view.resolve(module, total) {
            index.min(last)
        } else if deep {
            view.scroll.min(last)
        } else if module == ActiveModule::Clipboard {
            // Prioritize recent entries in L2, filling spare slots with pins.
            view.clips.partition_point(|e| e.pinned).min(last)
        } else {
            0
        };
        let blank = available - pitch * capacity as f32;
        let y = list_top + blank * 0.5;
        let list = rect(left, y, right, y + pitch * capacity as f32);
        let width = (29.0 * s).min(pitch);
        let rows = (0..capacity.min(total - first)).filter_map(|n| {
            let top = list.top + n as f32 * pitch;
            let bottom = top + pitch;
            let slot = |x| rect(x, top, x + width, bottom);
            let delete = deep.then(|| slot(list.right - width));
            let pin = (deep && !todo).then(|| slot(list.right - 2.0 * width));
            let right = pin.or(delete).map_or(list.right, |r| r.left);
            let primary = if todo { slot(list.left) } else { rect(list.left, top, right, bottom) };
            let left = if todo { primary.right } else { list.left + 7.0 * s };
            let line = rect(left, top, right - 5.0 * s, bottom);
            let index = first + n;
            Some(Row { object: view.row(module, index)?, index, line, primary, pin, delete })
        }).collect();
        Self {
            body, todo, deep, interactive: morph >= 0.90 && matches!(module, ActiveModule::Todo | ActiveModule::Clipboard),
            s, input, list, footer, can_clear, total, first, capacity, rows,
        }
    }

    pub(crate) fn max_scroll(&self) -> usize {
        self.total.saturating_sub(self.capacity)
    }

    // Leave the rounded border and the plus sign on the main surface.
    pub(crate) fn input_rect(&self) -> Option<RECT> {
        let r = self.input?;
        let cy = center(r).1;
        Some(pixels(rect(r.left + 32.0 * self.s, cy - 10.0 * self.s,
            r.right - 10.0 * self.s, cy + 10.0 * self.s)))
    }

    pub(crate) fn input_colors(tokens: &ThemePalette) -> (u32, u32) {
        (lerp_rgb(tokens.card, tokens.fg, 0.075), tokens.fg)
    }

    fn rows(&self) -> impl Iterator<Item = Row> + '_ {
        self.rows.iter().copied()
    }

    pub(crate) fn hit_test(&self, x: i32, y: i32) -> Option<ModuleHit> {
        use ModuleHit::*;
        if !self.interactive || !inside(self.body, x, y) { return None; }
        if self.input.is_some_and(|r| inside(r, x, y)) { return Some(TodoInput); }
        if self.deep && self.can_clear && inside(self.footer, x, y) {
            return Some(if self.todo { TodoClearCompleted } else { ClipClearUnpinned });
        }
        if !inside(self.list, x, y) { return None; }
        for row in self.rows() {
            let i = row.index;
            if inside(row.primary, x, y) {
                return Some(if self.todo { TodoToggle(i) } else { ClipCopy(i) });
            }
            if row.pin.is_some_and(|r| inside(r, x, y)) { return Some(ClipPin(i)); }
            if row.delete.is_some_and(|r| inside(r, x, y)) {
                return Some(if self.todo { TodoDelete(i) } else { ClipDelete(i) });
            }
        }
        None
    }
}

fn preview(text: &str) -> String {
    // Bound shaping cost even for multi-page clipboard entries. Never change
    // the underlying Unicode string used for persistence or copy.
    let mut chars = text.trim_start().chars();
    let mut line: String = chars.by_ref().take(256)
        .map(|ch| if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') { ' ' } else { ch })
        .collect();
    if chars.next().is_some() { line.push('…'); }
    line
}

pub(super) unsafe fn mask(
    write: &IDWriteFactory2, format: &TextStyle, text: &str, r: RectF, em: f32, centered: bool,
) -> Result<GlyphMask> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0.0 || h <= 0.0 || text.is_empty() { return Ok(GlyphMask::default()); }
    let units: Vec<_> = text.encode_utf16().collect();
    let layout = format.layout(write, &units, w, h)?;
    layout.SetFontSize(em, DWRITE_TEXT_RANGE { startPosition: 0, length: units.len() as u32 })?;
    if centered { layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?; }
    rasterize_layout(write, &layout, w, h)
}

// Anti-aliased round-capped strokes for the small check, pin and delete symbols.
pub(super) fn stroke(surf: &mut Surface<'_>, a: (f32, f32), b: (f32, f32), width: f32, color: u32, alpha: f32) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let radius = width * 0.5;
    let pad = radius + 0.5;
    let bounds = rect(a.0.min(b.0) - pad, a.1.min(b.1) - pad,
        a.0.max(b.0) + pad, a.1.max(b.1) + pad);
    surf.shade(bounds, color, |x, y| {
        let u = (((x - a.0) * dx + (y - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        let distance = (x - a.0 - u * dx).hypot(y - a.1 - u * dy);
        alpha * (pad - distance).clamp(0.0, 1.0)
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn draw_list(
    surf: &mut Surface<'_>, c: &Config, tokens: &ThemePalette, fonts: &Fonts, write: &IDWriteFactory2,
    s: f32, a: &Animation, view: ModuleView<'_>, opacity: f32,
) -> Result<()> {
    use ModuleHit::*;
    let card = view.card.ok_or(windows::Win32::Foundation::E_FAIL)?;
    let g = card.list().ok_or(windows::Win32::Foundation::E_FAIL)?;
    let shadow = c.bg_alpha == 0;
    let hot = |hit| view.hovered == Some(hit);
    let label = |surf: &mut Surface<'_>, text: &str, r: RectF, em: f32, centered, rgb, alpha| -> Result<f32> {
        let glyph = mask(write, &fonts.artist, text, r, em * s, centered)?;
        surf.draw_card_mask(&glyph, r.left, r.top, r, rgb, alpha, shadow);
        Ok((glyph.x as f32 + glyph.w as f32).min(r.right - r.left))
    };
    surf.set_clip(g.body);
    surf.set_opacity(opacity * detail_alpha(a.deep_t));
    if let (Some(r), Some((field, _))) = (g.input, card.editor()) {
        let (bg, fg) = ModuleLayout::input_colors(tokens);
        surf.fill_rounded_rect(r, 10.0 * s, bg, 1.0);
        surf.stroke_rounded_rect_width(r, 10.0 * s, tokens.ac, if hot(TodoInput) { 0.52 } else { 0.12 }, s);
        let (x, y) = (r.left + 16.0 * s, center(r).1);
        for (dx, dy) in [(5.0 * s, 0.0), (0.0, 5.0 * s)] {
            stroke(surf, (x - dx, y - dy), (x + dx, y + dy), 1.5 * s, tokens.ac, 0.88);
        }
        let box_ = rect(field.left as f32, field.top as f32, field.right as f32, field.bottom as f32);
        label(surf, "添加待办...", box_, 13.0, false, fg, 0.58)?;
    }
    let clear = if g.todo { TodoClearCompleted } else { ClipClearUnpinned };
    if g.deep && g.todo && view.save_failed {
        let area = RectF { left: g.list.left, right: g.list.right, ..g.footer };
        label(surf, "保存失败 · Enter 重试", area, 12.0, true, tokens.fg, 1.0)?;
    } else if g.deep {
        let title = if g.todo { "清除已完成" } else { "清空非置顶" };
        let alpha = if !g.can_clear { 0.40 } else if hot(clear) { 1.0 } else { 0.76 };
        surf.fill_rounded_rect(g.footer, 14.0 * s, tokens.ac, 0.10 * alpha);
        label(surf, title, g.footer, 12.0, true, tokens.ac, alpha)?;
    } else {
        let more = g.total.saturating_sub(g.capacity);
        let hint = if more > 0 { format!("另有 {more} 条 · 点击展开") } else { "点击展开".into() };
        let area = RectF { left: g.list.left, right: g.list.right, ..g.footer };
        label(surf, &hint, area, 11.0, true, tokens.mut_fg, 1.0)?;
    }
    surf.set_clip(g.list);
    if g.total == 0 {
        let empty = if g.todo {
            if g.can_clear { "待办已全部完成" } else { "暂无待办" }
        } else { "暂无剪贴板历史" };
        label(surf, empty, g.list, 13.0, true, tokens.mut_fg, 1.0)?;
    }
    for row in g.rows() {
        let i = row.index;
        let (x, y) = center(row.primary);
        let text = row.line;
        if g.todo {
            let item = &view.todos[i];
            if hot(TodoToggle(i)) { surf.fill_circle(x, y, 11.0 * s, tokens.ac, 0.10); }
            let r = 6.8 * s;
            if item.done {
                surf.fill_circle(x, y, r, tokens.ac, 0.85);
                let joint = (x - s, y + 2.4 * s);
                stroke(surf, (x - 3.6 * s, y), joint, 1.5 * s, tokens.card, 1.0);
                stroke(surf, joint, (x + 3.7 * s, y - 2.7 * s), 1.5 * s, tokens.card, 1.0);
            } else {
                surf.stroke_rounded_rect_width(rect(x - r, y - r, x + r, y + r), r, tokens.ac, 0.80, 1.4 * s);
            }
            let rgb = if item.done { tokens.mut_fg } else { tokens.fg };
            let len = label(surf, &preview(&item.text), text, 13.0, false, rgb, 1.0)?;
            if item.done && len > 0.0 {
                stroke(surf, (text.left, y), (text.left + len, y), s, rgb, 0.80);
            }
        } else {
            let item = &view.clips[i];
            let copied = view.copied == Some(i);
            if copied || hot(ClipCopy(i)) {
                surf.fill_rounded_rect(row.primary, 8.0 * s, tokens.ac, if copied { 0.14 } else { 0.075 });
            }
            let right = if copied {
                let feedback = RectF { left: text.right - 46.0 * s, ..text };
                label(surf, "已复制", feedback, 11.0, true, tokens.ac, 1.0)?;
                feedback.left - 3.0 * s
            } else { text.right };
            label(surf, &preview(&item.text), RectF { right, ..text }, 13.0, false, tokens.fg, 1.0)?;
            if let Some(r) = row.pin {
                let (x, y) = center(r);
                let ink = if item.pinned { tokens.ac } else { tokens.mut_fg };
                let alpha = if item.pinned || hot(ClipPin(i)) { 1.0 } else { 0.72 };
                if item.pinned || hot(ClipPin(i)) { surf.fill_circle(x, y, 11.0 * s, ink, 0.12); }
                let head = rect(x - 3.2 * s, y - 6.0 * s, x + 3.2 * s, y + s);
                if item.pinned { surf.fill_rounded_rect(head, s, ink, alpha); }
                surf.stroke_rounded_rect_width(head, s, ink, alpha, 1.2 * s);
                stroke(surf, (x - 5.0 * s, y + s), (x + 5.0 * s, y + s), 1.5 * s, ink, alpha);
                stroke(surf, (x, y + s), (x, y + 6.0 * s), 1.4 * s, ink, alpha);
            }
        }
        if let Some(r) = row.delete {
            let (x, y) = center(r);
            let hover = hot(if g.todo { TodoDelete(i) } else { ClipDelete(i) });
            if hover { surf.fill_circle(x, y, 11.0 * s, tokens.fg, 0.10); }
            let d = 3.9 * s;
            for dy in [-d, d] {
                stroke(surf, (x - d, y - dy), (x + d, y + dy), 1.4 * s, tokens.fg,
                    if hover { 0.95 } else { 0.48 });
            }
        }
    }
    if g.max_scroll() > 0 {
        let h = g.list.bottom - g.list.top;
        let thumb = (h * g.capacity as f32 / g.total as f32).max(12.0 * s).min(h);
        let y = g.list.top + (h - thumb) * g.first as f32 / g.max_scroll() as f32;
        surf.set_clip(g.body);
        surf.fill_rounded_rect(rect(g.list.right + 4.0 * s, y, g.list.right + 6.5 * s, y + thumb),
            1.25 * s, tokens.mut_fg, 0.48);
    }
    surf.set_clip(g.body);
    surf.set_opacity(opacity);
    Ok(())
}

// Fade through the layout change without cross-fading active hit targets.
pub(super) fn detail_alpha(deep_t: f32) -> f32 {
    smooth((deep_t - 0.5).abs() / 0.21)
}

// Geometry helpers still expose both layouts for measurement. User actions
// must not reach either set of controls during the dim crossover.
pub(crate) fn details_visible(deep_t: f32) -> bool {
    detail_alpha(deep_t) >= 0.5
}

// Music uses the existing playback state machine and button masks. The deep
// card only changes their placement; seek endpoints are shared with the bar.
pub(super) struct MusicLayout {
    body: RectF,
    cover: RectF,
    title: RectF,
    artist: RectF,
    lyrics: RectF,
    time: RectF,
    track: RectF,
    buttons: [RectF; 4],
    favorite: RectF,
    s: f32,
}

impl MusicLayout {
    pub(super) fn new(c: &Config, morph: f32, deep_t: f32, s: f32) -> Self {
        let body = content_rect(c, card_rect_at(c, morph, deep_t, s), s);
        let (cx, cy) = center(body);
        // Compress only while entering L3, and keep all controls together on
        // especially tall portraits or wide custom cards.
        let available = (body.bottom - body.top).min(490.0 * s);
        let extra = if c.enable_lyrics { (available - 300.0 * s).clamp(0.0, 68.0 * s) } else { 0.0 };
        let height = available - extra;
        let u = s.min(height / 300.0).min((body.right - body.left) / 212.0);
        let half = ((body.right - body.left) * 0.5 - 22.0 * u).min(230.0 * u);
        let side = (height - 162.0 * u).min(2.0 * half);
        let top = cy - (side + 162.0 * u + extra) * 0.5 + 12.0 * u;
        let y = top + side;
        let cover = rect(cx - side * 0.5, top, cx + side * 0.5, y);
        let band = |a: f32, b: f32| rect(cx - half, y + a * u, cx + half, y + b * u);
        let title = band(8.0, 35.0);
        let artist = band(35.0, 56.0);
        // The clock, seek bar and buttons never jump when a line arrives.
        let lyrics = rect(cx - half, artist.bottom, cx + half, artist.bottom + extra);
        let lower = |a: f32, b: f32| rect(cx - half, y + extra + a * u, cx + half, y + extra + b * u);
        let time = lower(58.0, 78.0);
        let track = lower(84.0, 87.0);
        let pitch = (40.0 * s).min((body.right - body.left) / 5.0);
        let slot = |i: usize| {
            let x = cx + (i as f32 - 2.0) * pitch;
            let top = y + extra + 99.0 * u;
            rect(x - 16.0 * s, top, x + 16.0 * s, top + 32.0 * s)
        };
        let buttons = std::array::from_fn(slot);
        Self { body, cover, title, artist, lyrics, time, track, buttons, favorite: slot(4), s }
    }

    pub(super) fn hit_test(&self, x: i32, y: i32) -> Option<ControlHit> {
        if inside(self.favorite, x, y) { return Some(ControlHit::Favorite); }
        CONTROL_ORDER.into_iter().zip(self.buttons)
            .find_map(|(b, r)| inside(r, x, y).then_some(ControlHit::Playback(b)))
    }

    pub(super) fn progress_rect(&self) -> RECT {
        let pad = 5.0 * self.s;
        pixels(RectF { top: self.track.top - pad, bottom: self.track.bottom + pad, ..self.track })
    }

    pub(super) fn draw_dynamic(&self, surf: &mut Surface<'_>, c: &Config, t: &ThemePalette, a: &Animation) {
        let s = self.s;
        surf.reset_transform();
        surf.set_clip(self.body);
        if c.spectrum_enabled {
            let center_x = center(self.cover).0;
            let base = self.cover.bottom - 10.0 * s;
            for (i, band) in a.bands.iter().enumerate() {
                let x = center_x + (i as f32 - 5.5) * 6.0 * s;
                let bar = rect(x - 1.5 * s, base - band.value * s, x + 1.5 * s, base);
                surf.fill_rounded_rect(bar, 1.5 * s, t.ac, 0.93);
            }
        }
        if c.progress_enabled && a.bar.value > 0.0 {
            let bar = self.track;
            let x = bar.left + (bar.right - bar.left) * a.progress.clamp(0.0, 1.0);
            surf.fill_rounded_rect(bar, 1.5 * s, t.ac, 0.16 * a.bar.value);
            surf.fill_rounded_rect(RectF { right: x, ..bar }, 1.5 * s, t.ac, 0.88 * a.bar.value);
            surf.fill_circle(x, center(bar).1, 3.5 * s, t.ac, a.bar.value);
        }
    }
}

// Include this pair in the steady music key: the text only changes on a
// second boundary (or a seek), not at the spectrum frame rate.
pub(super) fn clock_seconds(media: Option<&MediaSnapshot>, progress: f32) -> Option<(i64, i64)> {
    let line = media?.timeline?;
    let ms = line.end_ms.saturating_sub(line.start_ms);
    if ms <= 0 { return None; }
    let elapsed = (ms as f64 * f64::from(progress.clamp(0.0, 1.0))).round() as i64;
    Some((elapsed / 1000, ms / 1000))
}

fn clock_text((elapsed, total): (i64, i64)) -> String {
    format!("{:02}:{:02} / {:02}:{:02}", elapsed / 60, elapsed % 60, total / 60, total % 60)
}

impl Cache {
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn draw_deep_music(
        &mut self, surf: &mut Surface<'_>, c: &Config, t: &ThemePalette, media: Option<&MediaSnapshot>,
        fonts: &Fonts, s: f32, a: &Animation, morph: f32, write: &IDWriteFactory2, include_dynamic: bool,
    ) -> Result<()> {
        let g = MusicLayout::new(c, morph, a.deep_t, s);
        let art = g.cover;
        let radius = c.corner_radius.clamp(4.0, 18.0) * s;
        surf.reset_transform();
        surf.set_clip(g.body);
        if let Some(image) = &self.cover {
            if let Some(fade) = &self.fade {
                fade.draw(surf, image, art, radius, 0.0);
            } else {
                surf.blit_cover(image, art, radius, 1.0);
            }
        } else {
            surf.fill_rounded_rect(art, radius, t.ac, 0.07);
            let (x, y) = center(art);
            surf.draw_mask(&fonts.note_mask, x - 36.0 * s, y - 36.0 * s, art, t.mut_fg, 0.75);
        }
        if c.spectrum_enabled {
            let y = art.bottom - 45.0 * s;
            surf.fill_linear_gradient(RectF { top: y - radius, ..art }, radius,
                (art.left, y), (art.left, art.bottom), &[(t.card, 0.0), (t.card, 0.70)], 1.0);
        }
        surf.stroke_rounded_rect_width(art, radius, t.ln.rgb, t.ln.alpha, s);
        let title = media.map_or("Cattleya", |m| m.title.as_str());
        let artist = media.map_or("等待媒体播放", |m| if m.artist.is_empty() { m.app.as_str() } else { m.artist.as_str() });
        let time = clock_seconds(media, a.progress).map_or_else(|| "--:-- / --:--".to_owned(), clock_text);
        let space = g.lyrics.bottom - g.lyrics.top;
        let lines = self.caption.as_ref().filter(|_| space >= 24.0 * s);
        let shift = if lines.is_some() { 0.0 } else { space * 0.5 };
        let move_text = |r: RectF| RectF { top: r.top + shift, bottom: r.bottom + shift, ..r };
        // Shape at the destination size just once. During the spring the
        // mask follows the live band center and clips to its current bounds.
        let full = MusicLayout::new(c, 1.0, 1.0, s);
        let labels = [
            (move_text(g.title), full.title, title, &fonts.title, 18.0, t.fg),
            (move_text(g.artist), full.artist, artist, &fonts.artist, 13.0, t.mut_fg),
            (g.time, full.time, time.as_str(), &fonts.artist, 11.5, t.mut_fg),
        ];
        for (slot, (r, band, text, fmt, size, color)) in self.deep_labels.iter_mut().zip(labels) {
            let (width, height) = (band.right - band.left, band.bottom - band.top);
            let text = preview(text);
            if !slot.as_ref().is_some_and(|v| v.text == text && v.width == width && v.height == height) {
                let mask = mask(write, fmt, &text, band, size * s, true)?;
                *slot = Some(LabelMask { text, width, height, mask });
            }
            if let Some(label) = slot {
                let (x, y) = center(r);
                surf.draw_card_mask(&label.mask, x - width * 0.5, y - height * 0.5,
                    r, color, a.text_alpha, c.bg_alpha == 0);
            }
        }
        if let Some(caption) = lines {
            let (primary, translation, next) = match caption {
                Caption::Line { line, next } => (
                    (Some(line.text.as_ref()), &fonts.title, 24.0, 14.5, t.fg, 1.0),
                    line.translation.as_deref().filter(|_| c.lyrics_translation && space >= 44.0 * s),
                    next.as_deref(),
                ),
                Caption::Notice(text) => ((Some(*text), &fonts.artist, 24.0, 12.5, t.mut_fg, 0.9), None, None),
            };
            let height = if translation.is_some() { 44.0 * s } else { 24.0 * s };
            let next = next.filter(|_| space >= height + 18.0 * s);
            let height = height + if next.is_some() { 18.0 * s } else { 0.0 };
            let mut top = g.lyrics.top + (space - height) * 0.5;
            let width = full.lyrics.right - full.lyrics.left;
            let rows = [
                primary,
                (translation, &fonts.artist, 20.0, 12.5, t.mut_fg, 0.95),
                (next, &fonts.artist, 18.0, 11.5, t.mut_fg, 0.58),
            ];
            for (slot, (line, fmt, pitch, em, rgb, alpha)) in self.lyric_masks.iter_mut().zip(rows) {
                let Some(text) = line else { continue };
                let band = RectF { top, bottom: top + pitch * s, ..g.lyrics };
                // The cache is cleared on every line/font change. Only a
                // geometry change can require re-shaping during the fade.
                if !slot.as_ref().is_some_and(|(w, scale, _)| *w == width && *scale == s) {
                    let glyph = mask(write, fmt, &preview(text), RectF { right: band.left + width, ..band },
                        em * s, true)?;
                    *slot = Some((width, s, glyph));
                }
                if let Some((_, _, glyph)) = slot {
                    surf.draw_card_mask(glyph, center(band).0 - width * 0.5, band.top, band, rgb,
                        self.caption_alpha * alpha, c.bg_alpha == 0);
                }
                top = band.bottom;
            }
        }
        draw_favorite(surf, c, t, media, fonts, a, (1.0, 0.0, 0.0), g.favorite);
        if include_dynamic { g.draw_dynamic(surf, c, t, a); }
        draw_controls(surf, t, media, fonts, s, a, (1.0, 0.0, 0.0),
            CONTROL_ORDER.into_iter().zip(g.buttons).enumerate(), c.bg_alpha == 0);
        surf.reset_transform();
        Ok(())
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CardStyle, DockMode, MIN_WIDTH};
    use super::super::layout::{hit_test, progress_rect};

    fn sample() -> Config {
        Config { enable_todo: true, enable_clipboard: true, width: MIN_WIDTH, ..Default::default() }
    }

    fn point(r: RectF) -> (i32, i32) {
        let (x, y) = center(r);
        (x.floor() as i32, y.floor() as i32)
    }

    fn at(layout: &ModuleLayout, r: RectF) -> Option<ModuleHit> {
        let (x, y) = point(r);
        layout.hit_test(x, y)
    }

    #[test]
    fn quick_rows_use_real_indices_and_leave_the_footer_for_expansion() {
        let todos: Vec<_> = (0..5).map(|i| TodoItem { id: i as u64 + 1, text: i.to_string(), done: i >= 2 }).collect();
        let clips: Vec<_> = (0..4).map(|i| Clip { id: i as u64 + 1, text: i.to_string(), pinned: i == 0 }).collect();
        let view = ModuleView { todos: &todos, clips: &clips, scroll: 31, ..Default::default() };
        for dock_mode in DockMode::ALL {
            let c = Config { dock_mode, ..sample() };
            for s in [0.75, 1.0, 1.25, 2.4] {
                for deep_t in [0.0, 0.49] {
                    let todo = ModuleLayout::new(&c, s, 1.0, deep_t, ActiveModule::Todo, view);
                    assert!(todo.input_rect().is_none());
                    assert_eq!(todo.max_scroll(), 0);
                    assert_eq!(todo.rows().count(), 2);
                    assert!(at(&todo, todo.footer).is_none());
                    for (index, row) in todo.rows().enumerate() {
                        assert_eq!(at(&todo, row.primary), Some(ModuleHit::TodoToggle(index)));
                        assert!(row.delete.is_none());
                        assert!(at(&todo, row.line).is_none());
                    }
                    let clip = ModuleLayout::new(&c, s, 1.0, deep_t, ActiveModule::Clipboard, view);
                    assert!((2..=3).contains(&clip.rows().count()));
                    for (index, row) in clip.rows().enumerate() {
                        assert_eq!(at(&clip, row.line), Some(ModuleHit::ClipCopy(index + 1)));
                        assert!(row.pin.is_none() && row.delete.is_none());
                    }
                }
            }
        }
    }

    #[test]
    fn deep_input_rows_and_footer_share_clipped_client_coordinates() {
        use ModuleHit::*;
        let todos: Vec<_> = (0..58).map(|i| TodoItem { id: i as u64 + 1, text: i.to_string(), done: i >= 30 }).collect();
        let clips: Vec<_> = (0..58).map(|i| Clip { id: i as u64 + 1, text: i.to_string(), pinned: i == 0 }).collect();
        for card_style in CardStyle::ALL {
            for dock_mode in DockMode::ALL {
                let c = Config { card_style, dock_mode, ..sample() };
                for s in [0.75, 1.25, 2.0] {
                    for deep_t in [0.50, 0.78, 1.0] {
                        for module in [ActiveModule::Todo, ActiveModule::Clipboard] {
                            let todo = module == ActiveModule::Todo;
                            for scroll in [0, 1, usize::MAX] {
                                let view = ModuleView { todos: &todos, clips: &clips, scroll, ..Default::default() };
                                let g = ModuleLayout::new(&c, s, 1.0, deep_t, module, view);
                                assert_eq!(g.first, scroll.min(g.max_scroll()));
                                assert_eq!(g.first + g.rows().count(), if scroll == usize::MAX { 58 } else { scroll + g.capacity });
                                assert_eq!(at(&g, g.footer), Some(if todo { TodoClearCompleted } else { ClipClearUnpinned }));
                                assert_eq!(g.input_rect().is_some(), todo);
                                if let Some(r) = g.input_rect() {
                                    assert!(r.bottom as f32 <= g.list.top);
                                    assert_eq!(g.hit_test(r.left, r.top), Some(TodoInput));
                                    assert_eq!(g.hit_test(r.right - 1, r.bottom - 1), Some(TodoInput));
                                }
                                for row in g.rows() {
                                    let i = row.index;
                                    assert!(row.line.top >= g.list.top && row.line.bottom <= g.list.bottom + 0.001);
                                    assert!(row.line.bottom < g.footer.top);
                                    assert_eq!(at(&g, row.primary), Some(if todo { TodoToggle(i) } else { ClipCopy(i) }));
                                    assert_eq!(row.delete.and_then(|r| at(&g, r)), Some(if todo { TodoDelete(i) } else { ClipDelete(i) }));
                                    assert_eq!(row.pin.and_then(|r| at(&g, r)), (!todo).then_some(ClipPin(i)));
                                }
                                assert!(g.hit_test(g.list.left as i32 + 2, g.list.bottom.ceil() as i32).is_none());
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn empty_and_folded_lists_have_no_phantom_actions() {
        for module in [ActiveModule::Todo, ActiveModule::Clipboard] {
            let view = ModuleView { scroll: usize::MAX, ..Default::default() };
            let g = ModuleLayout::new(&sample(), 1.0, 1.0, 1.0, module, view);
            assert_eq!(g.max_scroll(), 0);
            assert_eq!(g.rows().count(), 0);
            assert!(at(&g, g.list).is_none());
            assert!(at(&g, g.footer).is_none());
            let folded = ModuleLayout::new(&sample(), 1.0, 0.0, 0.0, module, view);
            assert!(at(&folded, folded.body).is_none());
        }
        assert_eq!(preview("\r\n甲\t乙\u{2028}丙"), "甲 乙 丙");
        assert_eq!(preview(&"琴".repeat(999)).chars().count(), 257);
    }

    #[test]
    fn lyrics_reserve_space_between_metadata_and_seek_controls() {
        for dock_mode in DockMode::ALL {
            for card_style in CardStyle::ALL {
                for s in [0.75, 1.0, 1.25, 2.0] {
                    let mut c = Config { dock_mode, card_style, width: MIN_WIDTH, ..Default::default() };
                    for enabled in [true, false] {
                        c.enable_lyrics = enabled;
                        let g = MusicLayout::new(&c, 1.0, 1.0, s);
                        let space = g.lyrics.bottom - g.lyrics.top;
                        assert!(if enabled { space >= 62.0 * s } else { space == 0.0 });
                        assert!(g.artist.bottom <= g.lyrics.top && g.lyrics.bottom <= g.time.top);
                        assert!(g.cover.bottom < g.title.top && g.time.bottom < g.track.top);
                        assert!(g.favorite.top > g.track.bottom && g.favorite.bottom <= g.body.bottom);
                        assert!(g.cover.top >= g.body.top);
                    }
                }
            }
        }
    }

    #[test]
    fn the_detail_swap_never_dispatches_invisible_controls() {
        for d in [0.0, 0.35, 0.65, 1.0] { assert!(details_visible(d)); }
        for d in [0.41, 0.49, 0.50, 0.51, 0.59] { assert!(!details_visible(d)); }
    }

    #[test]
    fn deep_music_uses_its_own_track_and_four_button_slots() {
        for dock_mode in DockMode::ALL {
            for card_style in CardStyle::ALL {
                let c = Config { dock_mode, card_style, ..sample() };
                for s in [0.75, 1.25, 1.6] {
                    for d in [0.5, 0.85, 1.0] {
                        let g = MusicLayout::new(&c, 1.0, d, s);
                        let p = g.progress_rect();
                        let dpi = (96.0 * s).round() as u32;
                        let scale = super::super::effective_scale(&c, dpi);
                        let painted = MusicLayout::new(&c, 1.0, d, scale);
                        assert_eq!(progress_rect(&c, dpi, 1.0, d, ActiveModule::Music), Some(painted.progress_rect()));
                        let (x, y) = point(painted.favorite);
                        assert!(painted.buttons[3].right <= painted.favorite.left);
                        assert_eq!(hit_test(&c, dpi, 1.0, d, ActiveModule::Music, x, y), Some(ControlHit::Favorite));
                        for (b, r) in CONTROL_ORDER.into_iter().zip(painted.buttons) {
                            let (x, y) = point(r);
                            assert_eq!(hit_test(&c, dpi, 1.0, d, ActiveModule::Music, x, y), Some(ControlHit::Playback(b)));
                            for module in [ActiveModule::Todo, ActiveModule::Clipboard] {
                                assert!(progress_rect(&c, dpi, 1.0, d, module).is_none());
                                assert!(hit_test(&c, dpi, 1.0, d, module, x, y).is_none());
                            }
                        }
                        assert_eq!(p.left, g.track.left.round() as i32);
                        assert_eq!(p.right, g.track.right.round() as i32);
                        for (b, r) in CONTROL_ORDER.into_iter().zip(g.buttons) {
                            let (x, y) = point(r);
                            assert!(inside(g.body, x, y) && y > p.bottom);
                            assert_eq!(g.hit_test(x, y), Some(ControlHit::Playback(b)));
                        }
                    }
                }
            }
        }
        assert_eq!(clock_text((63, 241)), "01:03 / 04:01");
    }
}
