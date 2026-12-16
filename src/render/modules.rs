//! Visible rows are laid out once in client pixels. Drawing, the native input
//! overlay and pointer handling all consume these same rectangles.
use super::animation::{ActiveModule, Animation};
use super::card::{draw_controls, draw_favorite, CONTROL_ORDER};
#[cfg(test)]
use super::layout::card_rect_at;
use super::layout::{content_rect, deep_content_size, smooth, ControlHit};
use super::surface::{lerp_rgb, rect, RectF, Surface};
use super::text::{rasterize_layout, Fonts, GlyphMask, TextStyle};
use super::{Cache, Caption, LabelMask, ThemePalette};
use crate::{clipboard::{Clip, Payload}, config::Config, smtc::MediaSnapshot, todo::TodoItem};
use windows::core::Result;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory2, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_RANGE,
};

mod manifest;
pub(crate) use manifest::{CardAction, CardManifest, CardPose, RowAnchor, WheelRegion};
pub(super) use manifest::Body;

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
    ShelfCopy(usize),
    ShelfDelete(usize),
    ShelfClear,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ModuleView<'a> {
    pub(crate) todos: &'a [TodoItem],
    pub(crate) clips: &'a [Clip],
    pub(crate) shelf: &'a [crate::shelf::Row],
    pub(crate) drop_hover: bool,
    pub(crate) quota: Option<&'a crate::quota::QuotaSnapshot>,
    pub(crate) notifications: Option<&'a crate::notifications::Snapshot>,
    pub(crate) notification_badge: Option<&'a str>,
    pub(crate) peek: bool,
    pub(crate) activity: Option<(&'a crate::notifications::Entry, bool)>, // row, explicitly opened
    pub(crate) revision: u64,
    pub(crate) anchor: Option<RowAnchor>,
    pub(crate) save_failed: bool,
    pub(crate) todo_unavailable: bool,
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
    shelf: bool,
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
        let shelf = module == ActiveModule::Shelf;
        let deep = deep_t >= 0.5;
        let body = content_rect(c, card, s);
        // TodoList maintains a stable unfinished prefix, Clipboard a pinned one.
        let (total, can_clear) = match module {
            ActiveModule::Todo => {
                let open = view.todos.partition_point(|item| !item.done);
                (if deep { view.todos.len() } else { open }, open < view.todos.len())
            }
            ActiveModule::Shelf => (view.shelf.len(), !view.shelf.is_empty()),
            ActiveModule::Clipboard => (view.clips.len(), view.clips.last().is_some_and(|e| !e.pinned)),
            ActiveModule::Music | ActiveModule::Quota | ActiveModule::Notifications => (0, false),
        };
        let can_clear = can_clear && !(todo && view.save_failed);
        let pad = (if deep { 14.0 } else { 10.0 }) * s;
        let (left, right) = ((body.left + pad).round(), (body.right - pad).round());
        // A wide card can exhaust the bitmap budget before L3 grows vertically.
        // Compact the chrome, not the rows or their hit rectangles.
        let tall = deep && (!todo || body.bottom - body.top >= 127.0 * s);
        let top = body.top + (if tall { 9.0 } else { 3.0 }) * s;
        let input = (deep && todo).then(|| rect(left, top, right, top + (if tall { 34.0 } else { 24.0 }) * s));
        let list_top = input.map_or(top, |r| r.bottom + (if tall { 6.0 } else { 4.0 }) * s);
        let bottom = body.bottom - (if tall { 10.0 } else { 5.0 }) * s;
        let (cx, _) = center(body);
        let half = (0.5 * (right - left)).min(61.0 * s);
        let footer = if shelf {
            rect(right - 54.0 * s, top, right, top + (if deep { 26. } else { 20. }) * s)
        } else {
            rect(cx - half, bottom - (if tall { 28.0 } else { 20.0 }) * s, cx + half, bottom)
        };
        let (list_top, list_bottom) = if shelf { (footer.bottom + 2. * s, bottom) }
            else { (list_top, footer.top - (if tall { 5.0 } else if deep { 2.0 } else { 0.0 }) * s) };
        let available = (list_bottom - list_top).max(0.0);
        let capacity = if shelf {
            ((available / (32. * s)).floor() as usize).min(if deep { 16 } else { 3 })
        } else if deep {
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
            let delete = (deep || shelf).then(|| slot(list.right - width));
            let pin = (deep && module == ActiveModule::Clipboard).then(|| slot(list.right - 2.0 * width));
            let right = pin.or(delete).map_or(list.right, |r| r.left);
            let primary = if todo { slot(list.left) } else { rect(list.left, top, right, bottom) };
            let left = if todo { primary.right } else { list.left + 7.0 * s };
            let line = rect(left, top, right - 5.0 * s, bottom);
            let index = first + n;
            Some(Row { object: view.row(module, index)?, index, line, primary, pin, delete })
        }).collect();
        Self {
            body, todo, shelf, deep, interactive: morph >= 0.90 && matches!(module, ActiveModule::Todo | ActiveModule::Clipboard | ActiveModule::Shelf),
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

    pub(crate) fn hit_test(&self, x: i32, y: i32) -> Option<ModuleHit> {
        use ModuleHit::*;
        if !self.interactive || !inside(self.body, x, y) { return None; }
        if self.input.is_some_and(|r| inside(r, x, y)) { return Some(TodoInput); }
        if (self.deep || self.shelf) && self.can_clear && inside(self.footer, x, y) {
            return Some(if self.shelf { ShelfClear } else if self.todo { TodoClearCompleted } else { ClipClearUnpinned });
        }
        if !inside(self.list, x, y) { return None; }
        for &row in &self.rows {
            let i = row.index;
            if inside(row.primary, x, y) {
                return Some(if self.shelf { ShelfCopy(i) } else if self.todo { TodoToggle(i) } else { ClipCopy(i) });
            }
            if row.pin.is_some_and(|r| inside(r, x, y)) { return Some(ClipPin(i)); }
            if row.delete.is_some_and(|r| inside(r, x, y)) {
                return Some(if self.shelf { ShelfDelete(i) } else if self.todo { TodoDelete(i) } else { ClipDelete(i) });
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

pub(super) fn draw_delete(surf: &mut Surface<'_>, r: RectF, s: f32, fg: u32, hover: bool) {
    let (x, y) = center(r);
    if hover { surf.fill_circle(x, y, 11.0 * s, fg, 0.10); }
    let d = 3.9 * s;
    for dy in [-d, d] {
        stroke(surf, (x - d, y - dy), (x + d, y + dy), 1.4 * s, fg, if hover { 0.95 } else { 0.48 });
    }
}

pub(super) fn draw_scrollbar(
    surf: &mut Surface<'_>, list: RectF, first: usize, capacity: usize, total: usize, s: f32, ink: u32,
) {
    let h = list.bottom - list.top;
    let thumb = (h * capacity as f32 / total as f32).max(12.0 * s).min(h);
    let y = list.top + (h - thumb) * first as f32 / (total - capacity) as f32;
    surf.fill_rounded_rect(rect(list.right + 4.0 * s, y, list.right + 6.5 * s, y + thumb),
        1.25 * s, ink, 0.48);
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn draw_list(
    surf: &mut Surface<'_>, c: &Config, tokens: &ThemePalette, fonts: &Fonts, write: &IDWriteFactory2,
    s: f32, a: &Animation, view: ModuleView<'_>, g: &ModuleLayout, opacity: f32,
    icons: &mut super::cache::IconCache<std::path::PathBuf>,
) -> Result<()> {
    use crate::shelf::{domain, Item};
    use ModuleHit::*;
    let shadow = c.bg_alpha == 0;
    let background = c.surface_style.background_alpha(c.bg_alpha);
    let hot = |hit| view.hovered == Some(hit);
    let label = |surf: &mut Surface<'_>, text: &str, r: RectF, em: f32, centered, rgb, alpha| -> Result<f32> {
        let glyph = mask(write, &fonts.artist, text, r, em * s, centered)?;
        surf.draw_card_mask(&glyph, r.left, r.top, r, rgb, alpha, shadow);
        Ok((glyph.x as f32 + glyph.w as f32).min(r.right - r.left))
    };
    surf.set_clip(g.body);
    surf.set_opacity(opacity * detail_alpha(a.deep_t));
    if let (Some(r), Some(field)) = (g.input, g.input_rect()) {
        let (bg, fg) = ModuleLayout::input_colors(tokens);
        surf.fill_rounded_rect(r, 10.0 * s, bg, background);
        surf.stroke_rounded_rect_width(r, 10.0 * s, tokens.ac, if hot(TodoInput) { 0.52 } else { 0.12 }, s);
        let (x, y) = (r.left + 16.0 * s, center(r).1);
        for (dx, dy) in [(5.0 * s, 0.0), (0.0, 5.0 * s)] {
            stroke(surf, (x - dx, y - dy), (x + dx, y + dy), 1.5 * s, tokens.ac, 0.88);
        }
        let box_ = RectF::from(field);
        let prompt = if view.todo_unavailable { "重试读取待办" } else { "添加待办..." };
        label(surf, prompt, box_, 13.0, false, fg, 0.58)?;
    }
    let clear = if g.todo { TodoClearCompleted } else { ClipClearUnpinned };
    if g.shelf {
        let area = RectF { left: g.list.left, right: g.footer.left, ..g.footer };
        let heading = if g.deep { format!("暂存架 · {}   拖出时按 Ctrl 保留", g.total) }
            else if g.total > g.capacity { format!("暂存架 · {}   点击展开", g.total) }
            else { "暂存架 / Shelf".into() };
        label(surf, &heading, area, 11., false, tokens.mut_fg, 1.)?;
        if g.can_clear {
            surf.fill_rounded_rect(g.footer, 10. * s, tokens.ac, background * if hot(ShelfClear) { 0.2 } else { 0.1 });
            label(surf, "清空", g.footer, 12., true, tokens.ac, 1.)?;
        }
        if crate::shelf::take_icon_invalidation() { icons.clear(); }
        icons.prepare(g.rows.iter().filter_map(|row| match &view.shelf[row.index].item {
            Item::File(path) => Some(path), _ => None,
        }));
    } else if g.deep && g.todo && view.save_failed {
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
        let empty = if g.shelf { "拖入文件、链接或文本" } else if g.todo {
            if view.todo_unavailable { "读取失败 · 点待办重试" }
            else if g.can_clear { "待办已全部完成" } else { "暂无待办" }
        } else { "暂无剪贴板历史" };
        label(surf, empty, g.list, 13.0, true, tokens.mut_fg, 1.0)?;
    }
    for &row in &g.rows {
        let i = row.index;
        let (x, y) = center(row.primary);
        let text = row.line;
        if let Some(r) = row.delete {
            let hover = hot(if g.shelf { ShelfDelete(i) } else if g.todo { TodoDelete(i) } else { ClipDelete(i) });
            draw_delete(surf, r, s, tokens.fg, hover);
        }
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
            let copied = view.copied == Some(i);
            if copied || hot(if g.shelf { ShelfCopy(i) } else { ClipCopy(i) }) {
                surf.fill_rounded_rect(row.primary, 8.0 * s, tokens.ac, background * if copied { 0.14 } else { 0.075 });
            }
            let right = if copied {
                let feedback = RectF { left: text.right - 46.0 * s, ..text };
                label(surf, "已复制", feedback, 11.0, true, tokens.ac, 1.0)?;
                feedback.left - 3.0 * s
            } else { text.right };
            if g.shelf {
                let mark = rect(text.left, y - 10. * s, text.left + 20. * s, y + 10. * s);
                let (title, subtitle, symbol) = match &view.shelf[i].item {
                    Item::File(path) => {
                        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
                        let info = icons.value(path);
                        let (kind, mut symbol) = match info.map(|value| value.directory) {
                            Some(true) => ("文件夹", "目"),
                            Some(false) => ("文件", "文"),
                            None => ("路径", "文"),
                        };
                        if let Some(icon) = info.and_then(|value| value.image.as_ref()) {
                            surf.blit_cover(icon, mark, 0., 1.);
                            symbol = "";
                        }
                        (preview(&name), kind, symbol)
                    }
                    Item::Text(text) => match domain(text) {
                        Some(host) => (preview(text), host, "↗"),
                        None => (preview(text), "文本", "T"),
                    },
                };
                if !symbol.is_empty() { label(surf, symbol, mark, 14., true, tokens.ac, 1.)?; }
                let left = mark.right + 6. * s;
                let mid = y + 1.5 * s;
                label(surf, &title, rect(left, text.top, right, mid), 12., false, tokens.fg, 1.)?;
                label(surf, &preview(subtitle), rect(left, mid, right, text.bottom), 10., false, tokens.mut_fg, 1.)?;
                continue;
            }
            let item = &view.clips[i];
            let (title, left) = match &item.payload {
                Payload::Text(value) => (preview(value), text.left),
                Payload::Image(image) => {
                    let h = (text.bottom - text.top - 6.0 * s).min(32.0 * s);
                    let w = (1.5 * h).min((right - text.left).max(0.0));
                    let tile = rect(text.left, y - h * 0.5, text.left + w, y + h * 0.5);
                    surf.blit_cover(&image.thumbnail, tile, 4.0 * s, 1.0);
                    (format!("图片 {}×{}", image.width, image.height), tile.right + 7.0 * s)
                }
            };
            label(surf, &title, RectF { left, right, ..text }, 13.0, false, tokens.fg, 1.0)?;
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
    }
    surf.set_clip(g.body);
    if g.deep && g.max_scroll() > 0 {
        draw_scrollbar(surf, g.list, g.first, g.capacity, g.total, s, tokens.mut_fg);
    }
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
    text_size: (f32, f32),
    unit: f32,
}

impl MusicLayout {
    fn for_card(c: &Config, card: RECT, s: f32) -> Self {
        let body = content_rect(c, card, s);
        let (cx, cy) = center(body);
        let measure = |(w, h): (f32, f32)| {
            let available = h.min(490.0 * s);
            let extra = if c.enable_lyrics { (available - 300.0 * s).clamp(0.0, 68.0 * s) } else { 0.0 };
            let height = available - extra;
            // Transport masks stay at device scale. Reserve their row before
            // fitting the remaining 268 units to a bitmap-limited L3.
            let u = s.min((height - 32.0 * s).max(0.0) / 268.0).min(w / 212.0);
            let half = (w * 0.5 - 22.0 * u).min(230.0 * u);
            (height, extra, u, half)
        };
        let (height, extra, u, half) = measure((body.right - body.left, body.bottom - body.top));
        // Shape masks at the destination size; moving labels only change their clip.
        let (_, _, em, width) = measure(deep_content_size(c, s));
        let text_size = (2.0 * width, em);
        let chrome = 130.0 * u + 32.0 * s;
        let side = (height - chrome).max(0.0).min(2.0 * half);
        let top = cy - (side + chrome + extra) * 0.5 + 12.0 * u;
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
        Self { body, cover, title, artist, lyrics, time, track, buttons, favorite: slot(4), text_size, unit: u }
    }

    pub(super) fn hit_test(&self, x: i32, y: i32) -> Option<ControlHit> {
        if inside(self.favorite, x, y) { return Some(ControlHit::Favorite); }
        CONTROL_ORDER.into_iter().zip(self.buttons)
            .find_map(|(b, r)| inside(r, x, y).then_some(ControlHit::Playback(b)))
    }

    pub(super) fn progress_rect(&self) -> RECT {
        let pad = 5.0 * self.unit;
        pixels(RectF { top: self.track.top - pad, bottom: self.track.bottom + pad, ..self.track })
    }

    pub(super) fn draw_dynamic(&self, surf: &mut Surface<'_>, c: &Config, t: &ThemePalette, a: &Animation) {
        let s = self.unit;
        surf.reset_transform();
        surf.set_clip(self.body);
        if c.spectrum_enabled {
            let center_x = center(self.cover).0;
            let base = self.cover.bottom - 10.0 * s;
            super::spectrum::draw(surf, c.spectrum_style, a,
                rect(center_x - 34.5 * s, base - 22.0 * s, center_x + 34.5 * s, base), t.ac, 0.93);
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
        fonts: &Fonts, s: f32, a: &Animation, g: &MusicLayout, write: &IDWriteFactory2, include_dynamic: bool,
    ) -> Result<()> {
        let art = g.cover;
        let radius = c.corner_radius.clamp(4.0, 18.0) * g.unit;
        surf.reset_transform();
        surf.set_clip(g.body);
        if let Some(image) = self.cover.as_ref().or(self.placeholder.as_ref()) {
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
            let y = art.bottom - 45.0 * g.unit;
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
        let (width, u) = g.text_size;
        let labels = [
            (move_text(g.title), 27.0 * u, title, &fonts.title, 18.0, t.fg),
            (move_text(g.artist), 21.0 * u, artist, &fonts.artist, 13.0, t.mut_fg),
            (g.time, 20.0 * u, time.as_str(), &fonts.artist, 11.5, t.mut_fg),
        ];
        for (slot, (r, height, text, fmt, size, color)) in self.deep_labels.iter_mut().zip(labels) {
            let text = preview(text);
            if !slot.as_ref().is_some_and(|v| v.text == text && v.width == width && v.height == height) {
                let mask = mask(write, fmt, &text, rect(0.0, 0.0, width, height), size * u, true)?;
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
            let rows = [
                primary,
                (translation, &fonts.artist, 20.0, 12.5, t.mut_fg, 0.95),
                (next, &fonts.artist, 18.0, 11.5, t.mut_fg, 0.58),
            ];
            for (i, (slot, (line, fmt, pitch, em, rgb, alpha))) in self.lyric_masks.iter_mut().zip(rows).enumerate() {
                let Some(text) = line else { continue };
                let band = RectF { top, bottom: top + pitch * s, ..g.lyrics };
                let left = center(band).0 - width * 0.5;
                if i == 0 && self.karaoke.place(&self.caption, surf, write, fmt,
                    RectF { left, right: left + width, ..band }, em * s, true, s, self.caption_alpha)? {
                    top = band.bottom;
                    continue;
                }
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

    fn sample() -> Config {
        Config { enable_todo: true, enable_clipboard: true, width: MIN_WIDTH, ..Default::default() }
    }
    fn point(r: RectF) -> (i32, i32) { let (x, y) = center(r); (x.floor() as i32, y.floor() as i32) }
    fn at(layout: &ModuleLayout, r: RectF) -> Option<ModuleHit> { let (x, y) = point(r); layout.hit_test(x, y) }

    #[test]
    fn list_layouts_map_hits_scroll_and_empty_states() {
        use ModuleHit::*;
        let todos: Vec<_> = (0..58).map(|i| TodoItem { id: i as u64 + 1, text: i.to_string(), done: i >= 2 }).collect();
        let clips: Vec<_> = (0..58).map(|i| Clip {
            id: i as u64 + 1, payload: Payload::Text(i.to_string()), pinned: i == 0,
        }).collect();
        let c = sample();
        let quick = ModuleLayout::new(&c, 1.0, 1.0, 0.0, ActiveModule::Todo, ModuleView { todos: &todos, ..Default::default() });
        assert!(quick.input_rect().is_none() && quick.rows.len() == 2 && at(&quick, quick.footer).is_none());
        assert_eq!(at(&quick, quick.rows[0].primary), Some(TodoToggle(0)));
        for (module, todo) in [(ActiveModule::Todo, true), (ActiveModule::Clipboard, false)] {
            let view = ModuleView { todos: &todos, clips: &clips, scroll: usize::MAX, ..Default::default() };
            let g = ModuleLayout::new(&c, 1.25, 1.0, 1.0, module, view);
            assert_eq!(g.first + g.rows.len(), 58);
            assert_eq!(at(&g, g.footer), Some(if todo { TodoClearCompleted } else { ClipClearUnpinned }));
            if let Some(r) = g.input_rect() { assert_eq!(g.hit_test(r.left, r.top), Some(TodoInput)); }
            for &row in &g.rows {
                assert_eq!(at(&g, row.primary), Some(if todo { TodoToggle(row.index) } else { ClipCopy(row.index) }));
                assert_eq!(row.delete.and_then(|r| at(&g, r)), Some(if todo { TodoDelete(row.index) } else { ClipDelete(row.index) }));
                assert_eq!(row.pin.and_then(|r| at(&g, r)), (!todo).then_some(ClipPin(row.index)));
            }
            let empty = ModuleLayout::new(&c, 1.0, 0.0, 0.0, module, ModuleView::default());
            assert!(empty.rows.is_empty() && at(&empty, empty.body).is_none());
        }
        assert_eq!(preview("\r\n甲\t乙\u{2028}丙"), "甲 乙 丙");
        assert_eq!(preview(&"琴".repeat(999)).chars().count(), 257);
    }

    #[test]
    fn bitmap_limited_deep_todo_preserves_input_and_scrollable_row() {
        let c = Config { width: 960, height: 96, card_scale: 1.60, ..sample() };
        let s = super::super::effective_scale(&c, 240);
        let todos: Vec<_> = (1..=3).map(|id| TodoItem { id, done: false, text: id.to_string() }).collect();
        let view = ModuleView { todos: &todos, scroll: 1, ..Default::default() };
        let g = ModuleLayout::new(&c, s, 1.0, 1.0, ActiveModule::Todo, view);
        assert!(g.input_rect().is_some_and(|r| r.bottom as f32 <= g.list.top));
        assert_eq!(g.rows.len(), 1);
        assert_eq!(g.max_scroll(), 2);
        assert_eq!(at(&g, g.rows[0].primary), Some(ModuleHit::TodoToggle(1)));
    }

    #[test]
    fn bitmap_limited_deep_music_keeps_the_full_transport_row() {
        let c = Config { width: 1024, height: 96, card_scale: 1.60, ..sample() };
        let s = super::super::effective_scale(&c, 240);
        let music = CardManifest::sample(&c, ActiveModule::Music, s, 1.0, 1.0, ModuleView::default());
        let Body::DeepMusic(g) = &music.body else { panic!("deep player") };
        assert!(g.cover.top >= g.body.top && g.cover.bottom < g.title.top);
        assert!(g.time.bottom < g.track.top && g.track.bottom < g.favorite.top);
        assert!(g.favorite.bottom <= g.body.bottom);
        assert_eq!(music.progress, Some(g.progress_rect()));
        let (fx, fy) = point(g.favorite);
        assert_eq!(music.control(fx, fy), Some(ControlHit::Favorite));
        for (b, r) in CONTROL_ORDER.into_iter().zip(g.buttons) {
            assert!(r.bottom <= g.body.bottom);
            let (x, y) = point(r);
            assert_eq!(music.control(x, y), Some(ControlHit::Playback(b)));
        }
    }

    #[test]
    fn deep_music_layout_reserves_lyrics_and_dispatches_controls() {
        for d in [0.0, 0.35, 0.65, 1.0] { assert!(details_visible(d)); }
        for d in [0.41, 0.50, 0.59] { assert!(!details_visible(d)); }
        for dock_mode in [DockMode::Floating, DockMode::Island, DockMode::MiniLeft] {
            let mut c = Config { dock_mode, card_style: CardStyle::Portrait, enable_lyrics: true, ..sample() };
            let plan = |module| CardManifest::sample(&c, module, 1.25, 1.0, 1.0, ModuleView::default());
            let music = plan(ActiveModule::Music);
            let todo = plan(ActiveModule::Todo);
            let Body::DeepMusic(g) = &music.body else { panic!("deep player") };
            assert!(g.lyrics.bottom - g.lyrics.top >= 62.0 * 1.25 && g.cover.bottom < g.title.top);
            assert_eq!(music.progress, Some(g.progress_rect()));
            let (fx, fy) = point(g.favorite);
            assert_eq!(music.control(fx, fy), Some(ControlHit::Favorite));
            for (b, r) in CONTROL_ORDER.into_iter().zip(g.buttons) {
                let (x, y) = point(r);
                assert_eq!(music.control(x, y), Some(ControlHit::Playback(b)));
                assert!(todo.control(x, y).is_none());
            }
            c.enable_lyrics = false;
            let no_lyrics = MusicLayout::for_card(&c, card_rect_at(&c, 1.0, 1.0, 1.0), 1.0);
            assert_eq!(no_lyrics.lyrics.bottom, no_lyrics.lyrics.top);
        }
        assert_eq!(clock_text((63, 241)), "01:03 / 04:01");
    }
}
