//! Read-only view of the in-memory notification snapshot. The existing ListKey
//! caches steady pixels; don't keep another copy of notification text or masks.
use super::card::DrawCtx;
use super::layout::{card_rect_at, content_rect};
use super::modules::{detail_alpha, details_visible, draw_delete, draw_scrollbar, inside, mask, ModuleHit, ModuleView};
use super::surface::{lerp_rgb, rect, RectF, Surface};
use super::theme::readable;
use super::Cache;
#[cfg(test)]
use super::ThemePalette;
use crate::config::Config;
use crate::notifications::Entry;
use windows::core::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotificationHit {
    Activate(u64), // Stable local ID, never the label or payload.
    ClearOne(u64),
    ClearAll,
}

fn single_line(text: &str, limit: usize) -> String {
    text.trim().chars().take(limit).map(|ch| {
        if ch.is_control() || matches!(ch, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            ' '
        } else { ch }
    }).collect()
}

// Keep the count visible even if a long app name is clipped in a narrow island.
// Never include window captions or local message bodies in the folded view.
pub(crate) fn island_badge(entry: &Entry) -> String {
    let app = single_line(&entry.app, 64);
    let name = if app.trim().is_empty() { "应用" } else { app.as_str() };
    format!("{} 条 · {name}", entry.count.max(1))
}

fn preview(entry: &Entry, show_body: bool) -> String {
    if !show_body { return "详情已隐藏".into(); }
    match entry.body.as_deref() {
        Some(text) if !text.trim().is_empty() => single_line(text, 200),
        _ => "无更多详情".into(),
    }
}

fn app_mark(app: &str) -> (char, u32) {
    const COLORS: [u32; 6] = [0x528af5, 0x1baa92, 0x9775df, 0xdf7966, 0xcc6195, 0xd69235];
    let hash = app.bytes().fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize));
    let initial = app.chars().find(|c| c.is_alphanumeric()).unwrap_or('应').to_ascii_uppercase();
    (initial, COLORS[hash % COLORS.len()])
}

struct Row {
    id: u64,
    activatable: bool,
    tile: RectF,
    mark: RectF,
    name: RectF,
    time: RectF,
    body: RectF,
    clear: Option<RectF>,
}

pub(super) struct NotificationLayout {
    rows: Vec<Row>,
    total: usize,
    body: RectF,
    heading: RectF,
    clear_all: Option<RectF>,
    list: RectF,
    deep: bool,
    interactive: bool,
    actions_visible: bool,
    pub(super) first: usize,
    capacity: usize,
}

impl NotificationLayout {
    #[cfg(test)]
    fn new(c: &Config, s: f32, morph: f32, deep_t: f32, view: ModuleView<'_>) -> Self {
        Self::for_card(c, card_rect_at(c, morph, deep_t, s), s, morph, deep_t, view)
    }

    pub(super) fn for_card(c: &Config, card: windows::Win32::Foundation::RECT, s: f32,
        morph: f32, deep_t: f32, view: ModuleView<'_>) -> Self {
        let body = content_rect(c, card, s);
        let entries = view.notifications.map_or(&[][..], |snapshot| snapshot.rows.as_slice());
        let deep = deep_t >= 0.5;
        let pad = (if deep { 14.0 } else { 10.0 }) * s;
        let left = (body.left + pad).round();
        let right = (body.right - pad).round();
        let tall = deep && body.bottom - body.top >= 106.0 * s;
        let top = body.top + if tall { 8.0 * s } else { 2.0 * s };
        let bottom = top + if tall { 26.0 * s } else { 18.0 * s };
        let clear_all = (deep && !entries.is_empty()).then(|| rect(right - 54.0 * s, top, right, bottom));
        let heading = rect(left, top, clear_all.map_or(right, |r| r.left - 5.0 * s), bottom);
        let y = bottom + if tall { 8.0 * s } else { 2.0 * s };
        let end = body.bottom - if tall { 10.0 * s } else { 5.0 * s };
        let list = rect(left, y, right, end.max(y));
        let height = list.bottom - list.top;
        let capacity = if deep { (height / (54.0 * s)).floor() as usize } else { 2 };
        let pitch = (height / capacity.max(1) as f32).min(if deep { 64.0 * s } else { 48.0 * s });
        let total = entries.len();
        let first = if deep && capacity > 0 {
            view.resolve(super::ActiveModule::Notifications, total).unwrap_or(view.scroll)
                .min(total.saturating_sub(capacity))
        } else { 0 };
        let n = capacity.min(total - first);
        let slack = height - pitch * n as f32;
        let start = list.top + if deep { 0.0 } else { slack.max(0.0) * 0.5 };
        let inset = if deep { 10.0 * s } else { 3.0 * s };
        let rows = entries[first..first + n].iter().enumerate().map(|(i, entry)| {
            let top = start + i as f32 * pitch;
            let bottom = top + pitch - if deep { 5.0 * s } else { 0.0 };
            let tile = rect(list.left, top, list.right, bottom);
            let y = (top + bottom) * 0.5;
            let clear = deep.then(|| rect(list.right - 32.0 * s, y - 14.0 * s,
                list.right - 4.0 * s, y + 14.0 * s));
            let x = list.left + inset;
            let d = (bottom - top - 3. * s).clamp(0., if deep { 26. * s } else { 20. * s });
            let mark = rect(x, y - d * 0.5, x + d, y + d * 0.5);
            let left = mark.right + 6. * s;
            let right = clear.map_or(list.right - inset, |r| r.left - 2.0 * s);
            let line = ((bottom - top) * 0.5).min(20.0 * s);
            let time = rect(right - 38.0 * s, y - line, right, y);
            let name = rect(left, y - line, time.left - 2.0 * s, y);
            let body = rect(left, y, right, y + line);
            Row { id: entry.id, activatable: entry.target.is_some(), tile, mark, name, time, body, clear }
        }).collect();
        Self {
            rows, total, body, heading, clear_all, list, deep, first, capacity,
            actions_visible: details_visible(deep_t),
            interactive: c.enable_notifications && morph >= 0.90,
        }
    }

    pub(super) fn max_scroll(&self) -> usize {
        if self.deep && self.capacity > 0 { self.total.saturating_sub(self.capacity) } else { 0 }
    }

    pub(super) fn in_list(&self, x: i32, y: i32) -> bool {
        self.interactive && self.deep && inside(self.list, x, y)
    }

    pub(crate) fn hit_test(&self, x: i32, y: i32) -> Option<NotificationHit> {
        if !self.interactive || !self.actions_visible || !inside(self.body, x, y) { return None; }
        if self.clear_all.is_some_and(|r| inside(r, x, y)) {
            return Some(NotificationHit::ClearAll);
        }
        if !inside(self.list, x, y) { return None; }
        let row = self.rows.iter().find(|r| inside(r.tile, x, y))?;
        if row.clear.is_some_and(|r| inside(r, x, y)) {
            return Some(NotificationHit::ClearOne(row.id));
        }
        row.activatable.then_some(NotificationHit::Activate(row.id))
    }
}

fn activity_button(card: windows::Win32::Foundation::RECT, s: f32) -> RectF {
    let right = card.right as f32 - 13.0 * s;
    let top = card.top as f32 + 9.0 * s;
    rect(right - 54.0 * s, top, right, top + 26.0 * s)
}

pub(crate) fn notice_back_hit(c: &Config, dpi: u32, morph: f32, x: i32, y: i32) -> bool {
    let s = super::effective_scale(c, dpi);
    morph >= 0.90 && inside(activity_button(card_rect_at(c, morph, 0.0, s), s), x, y)
}

#[derive(Clone, Copy)]
pub(super) struct NoticeFrame {
    pub(super) s: f32,
    pub(super) morph: f32,
    pub(super) opacity: f32,
}

impl Cache {
    pub(super) unsafe fn draw_notifications(
        &mut self, surf: &mut Surface<'_>, ctx: DrawCtx<'_>,
        frame: NoticeFrame, view: ModuleView<'_>, g: &NotificationLayout,
    ) -> Result<()> {
        let DrawCtx { c, tokens: t, fonts, write, a } = ctx;
        let NoticeFrame { s, morph, opacity } = frame;
        use NotificationHit::*;
        let mail_activity = view.activity.is_some() && view.mail.is_some();
        if mail_activity {
            if !c.enable_mail { return Ok(()); }
        } else if !c.enable_notifications {
            return Ok(());
        }
        let background = c.surface_style.background_alpha(c.bg_alpha);
        let hot = |hit| view.hovered == Some(ModuleHit::Notifications(hit));
        let text = |surf: &mut Surface<'_>, value: &str, r: RectF, em: f32,
                    centered: bool, ink: u32, alpha: f32| -> Result<()> {
            let font = if em >= 12.5 { &fonts.title } else { &fonts.artist };
            let glyph = mask(write, font, value, r, em * s, centered)?;
            surf.draw_card_mask(&glyph, r.left, r.top, r, ink, alpha, c.bg_alpha == 0);
            Ok(())
        };
        if let Some((row, opened)) = view.activity {
            if let Some(snapshot) = view.mail {
                let card = card_rect_at(c, morph, 0.0, s);
                let left = card.left as f32 + 17.0 * s;
                let right = card.right as f32 - 13.0 * s;
                let top = card.top as f32 + 8.0 * s;
                let bottom = card.bottom as f32 - 8.0 * s;
                let avail_h = (bottom - top).max(0.0);
                let edge = rect(left - 10.0 * s, top + 3.0 * s, left - 7.0 * s, (bottom - 3.0 * s).max(top + 3.0 * s));
                surf.fill_rounded_rect(edge, 1.5 * s, t.ac, 1.0);
                let mail_row = snapshot.rows.iter().find(|r| r.id == row.id);
                let header_h = (18.0 * s).min(avail_h * 0.24);
                let hint_h = (18.0 * s).min(avail_h * 0.24);
                let gap = (4.0 * s).min((avail_h - header_h - hint_h).max(0.0) * 0.12);
                let box_h = (avail_h - header_h - hint_h - 2.0 * gap)
                    .clamp(24.0 * s, 44.0 * s)
                    .min((avail_h - header_h - hint_h).max(0.0));
                let total_h = header_h + gap + box_h + gap + hint_h;
                let start_y = top + (avail_h - total_h) * 0.5;
                let time_w = (40.0 * s).min((right - left).max(0.0) * 0.35);
                let time_r = rect((right - time_w).max(left), start_y, right, start_y + header_h);
                let head_r = rect(left, start_y, (time_r.left - 4.0 * s).max(left), start_y + header_h);
                let header_text = {
                    let app = single_line(&row.app, 64);
                    if !app.trim().is_empty() {
                        app
                    } else {
                        mail_row
                            .map(|m| single_line(&m.service, 48))
                            .filter(|v| !v.trim().is_empty())
                            .map_or_else(|| "邮箱 · 收到验证码".to_owned(), |svc| format!("{svc} · 收到验证码"))
                    }
                };
                text(surf, &header_text, head_r, 11.0, false, t.fg, 0.86)?;
                text(surf, &row.time, time_r, 10.0, true, t.mut_fg, 0.85)?;
                let box_top = start_y + header_h + gap;
                let box_r = rect(left, box_top, right, box_top + box_h);
                let box_fill = 0.12 * background;
                surf.fill_rounded_rect(box_r, 8.0 * s, t.ac, box_fill);
                surf.stroke_rounded_rect_width(box_r, 8.0 * s, t.ac, 0.26 * background, s);
                let box_bg = lerp_rgb(t.card, t.ac, box_fill);
                if let Some(m) = mail_row {
                    let code = single_line(&m.code, 32);
                    let em = if right - left < 160.0 * s { 16.5 } else { 19.0 };
                    text(surf, &code, box_r, em, true, readable(t.ac, box_bg, 4.5), 1.0)?;
                } else {
                    text(surf, "验证码已过期", box_r, 12.0, true, readable(t.mut_fg, box_bg, 4.5), 1.0)?;
                }
                if let Some(m) = mail_row {
                    let hint_top = box_r.bottom + gap;
                    let hint_r = rect(left, hint_top, right, hint_top + hint_h);
                    if snapshot.copied == Some(m.id) {
                        text(surf, "已复制", hint_r, 11.0, true, readable(t.ac, t.card, 4.5), 1.0)?;
                    } else {
                        let account = single_line(&m.account, 48);
                        let hint = if !account.trim().is_empty() && right - left >= 170.0 * s {
                            format!("点击复制 · {account}")
                        } else {
                            "点击复制".to_owned()
                        };
                        text(surf, &hint, hint_r, 11.0, true, t.fg, 0.82)?;
                    }
                }
                return Ok(());
            }
            use windows::Win32::Graphics::DirectWrite::{DWRITE_TEXT_RANGE, DWRITE_WORD_WRAPPING_WRAP};
            let card = card_rect_at(c, morph, 0.0, s);
            let action = activity_button(card, s);
            let left = card.left as f32 + 17.0 * s;
            let edge = rect(left - 10. * s, action.top + 4. * s, left - 7. * s, card.bottom as f32 - 13. * s);
            surf.fill_rounded_rect(edge, 1.5 * s, t.ac, 1.);
            let header = rect(left, action.top, action.left - 4.0 * s, action.bottom);
            let title = rect(left, action.bottom + 3.0 * s, action.right, action.bottom + 26.0 * s);
            let body = rect(left, title.bottom + 2.0 * s, action.right, card.bottom as f32 - 10.0 * s);
            text(surf, &format!("通知 · {}", row.time), header, 11.0, false, t.fg, 0.68)?;
            surf.fill_rounded_rect(action, 13.0 * s, t.ac, 0.15 * background);
            text(surf, if opened { "返回" } else { "查看" }, action, 12.0, true, t.ac, 1.)?;
            text(surf, &island_badge(row), title, 14.0, false, t.fg, 1.)?;
            if !opened {
                let hint = if row.target.is_some() { "点击打开来源应用" } else { "点击查看这条通知" };
                return text(surf, hint, body, 12.0, false, t.fg, 0.82);
            }
            let (w, h) = (body.right - body.left, body.bottom - body.top);
            if w > 0.0 && h > 0.0 {
                let units: Vec<_> = preview(row, c.notifications_show_body).encode_utf16().collect();
                let layout = fonts.artist.layout(write, &units, w, h)?;
                layout.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
                layout.SetFontSize(12.0 * s, DWRITE_TEXT_RANGE { startPosition: 0, length: units.len() as u32 })?;
                let glyph = super::text::rasterize_layout(write, &layout, w, h)?;
                surf.draw_card_mask(&glyph, body.left, body.top, body, t.fg, 0.84, c.bg_alpha == 0);
            }
            return Ok(());
        }
        surf.set_clip(g.body);
        surf.set_opacity(opacity * detail_alpha(a.deep_t));
        let status = view.notifications.map_or("正在启动", |n| n.status);
        let db = view.notifications.map_or("", |n| n.db_status);
        let heading = if !db.is_empty() { format!("通知 · {db} · {status}") }
            else if status.is_empty() { "通知".to_owned() } else { format!("通知 · {status}") };
        text(surf, &heading, g.heading, if g.deep { 13.0 } else { 11.0 }, false, t.fg, 0.78)?;
        if let Some(r) = g.clear_all {
            surf.fill_rounded_rect(r, 13.0 * s, t.ac, background * if hot(ClearAll) { 0.20 } else { 0.095 });
            text(surf, "清空", r, 12.0, true, t.ac, 1.)?;
        }

        surf.set_clip(g.list);
        if g.total == 0 {
            text(surf, "暂无新通知", g.list, 12.0, true, t.fg, 0.78)?;
        }
        let entries = view.notifications.map_or(&[][..], |n| n.rows.as_slice());
        let visible = &entries[g.first..g.first + g.rows.len()];
        self.notification_icons.prepare(visible.iter().filter_map(|e| e.target.as_ref()));
        for (row, entry) in g.rows.iter().zip(visible) {
            let hover = row.activatable && hot(Activate(row.id));
            if hover {
                surf.fill_rounded_rect(row.tile, 11.0 * s, t.ac, 0.12 * background);
            } else if g.deep { surf.fill_rounded_rect(row.tile, 11.0 * s, t.fg, 0.052 * background); }
            let mark = row.mark;
            let radius = (mark.right - mark.left) * 0.5;
            if let Some(icon) = entry.target.as_ref().and_then(|key| self.notification_icons.value(key)) {
                surf.blit_cover(icon, mark, radius * 0.4, 1.0);
            } else {
                let (initial, color) = app_mark(&entry.app);
                let fill = lerp_rgb(t.card, color, 0.32);
                surf.fill_circle(mark.left + radius, mark.top + radius, radius, fill, 1.);
                text(surf, &initial.to_string(), mark, if g.deep { 13. } else { 11. }, true,
                    readable(t.fg, fill, 4.5), 1.)?;
            }
            let name = island_badge(entry);
            text(surf, &name, row.name, if g.deep { 13.5 } else { 12.5 }, false, t.fg, 1.)?;
            text(surf, &entry.time, row.time, 10., true, t.fg, 0.68)?;
            let mut area = row.body;
            if hover {
                area.right -= 15. * s;
                let arrow = RectF { left: area.right, ..row.body };
                text(surf, "↗", arrow, 12., true, t.ac, 1.)?;
            }
            let body = preview(entry, c.notifications_show_body);
            text(surf, &body, area, if g.deep { 12.0 } else { 11.0 }, false, t.fg, 0.84)?;
            if let Some(r) = row.clear {
                draw_delete(surf, r, s, t.fg, hot(ClearOne(row.id)));
            }
        }
        surf.set_clip(g.body);
        if g.max_scroll() > 0 {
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
    use crate::notifications::Snapshot;

    fn config() -> Config {
        Config {
            enable_notifications: true, dock_mode: DockMode::Island, width: MIN_WIDTH, height: MIN_HEIGHT,
            ..Config::default()
        }
    }

    fn sample(n: u64) -> Snapshot {
        let rows = (1..=n).rev().map(|id| Entry {
            id: id + 100, app: "Calendar".into(), time: "09:42".into(),
            body: Some("Lunch\nat noon".into()), count: 2, target: None,
        }).collect();
        Snapshot { rows, ..Snapshot::default() }
    }

    fn center(r: RectF) -> (i32, i32) {
        (((r.left + r.right) * 0.5) as i32, ((r.top + r.bottom) * 0.5) as i32)
    }

    #[test]
    fn folded_badge_never_discloses_text_and_previews_require_opt_in() {
        let mut snapshot = sample(1);
        let row = &mut snapshot.rows[0];
        assert_eq!(island_badge(row), "2 条 · Calendar");
        assert_eq!(preview(row, false), "详情已隐藏");
        assert_eq!(preview(row, true), "Lunch at noon");
        row.body = None;
        assert_eq!(preview(row, true), "无更多详情");
        row.app = "\n".into();
        assert_eq!(island_badge(row), "2 条 · 应用");
    }

    #[test]
    fn compact_view_shows_two_newest_without_scroll_or_destructive_targets() {
        let n = sample(30);
        let view = ModuleView { notifications: Some(&n), scroll: usize::MAX, ..Default::default() };
        let g = NotificationLayout::new(&config(), 1.25, 1.0, 0.0, view);
        assert_eq!(g.rows.iter().map(|row| row.id).collect::<Vec<_>>(), [130, 129]);
        assert_eq!(g.max_scroll(), 0);
        assert!(g.clear_all.is_none());
        for row in g.rows.iter() {
            assert!(row.clear.is_none() && row.name.right > row.name.left);
            let (x, y) = center(row.tile);
            assert!(!g.in_list(x, y));
            assert_eq!(g.hit_test(x, y), None);
        }
    }

    #[test]
    fn badge_and_hover_arrow_stay_in_activation_target_across_dpi() {
        assert_eq!(app_mark(" calendar").0, 'C');
        assert_eq!(app_mark("日历").0, '日');
        let mut n = sample(1);
        n.rows[0].target = Some(crate::notifications::Target::Flash(Default::default()));
        let view = ModuleView { notifications: Some(&n), ..Default::default() };
        for scale in [0.75, 1., 1.25, 2.] {
            for depth in [0., 1.] {
                let g = NotificationLayout::new(&config(), scale, 1., depth, view);
                let row = &g.rows[0];
                assert!(row.mark.right < row.name.left && row.name.right < row.time.left);
                let arrow = RectF { left: row.body.right - 15. * scale, ..row.body };
                for (x, y) in [center(row.mark), center(arrow)] {
                    assert_eq!(g.hit_test(x, y), Some(NotificationHit::Activate(row.id)));
                }
            }
        }
    }

    #[test]
    fn only_flash_rows_activate_and_delete_takes_precedence() {
        let mut n = sample(2);
        n.rows[0].target = Some(crate::notifications::Target::Flash(Default::default()));
        for depth in [0.0, 1.0] {
            let view = ModuleView { notifications: Some(&n), ..Default::default() };
            let g = NotificationLayout::new(&config(), 1.0, 1.0, depth, view);
            for row in g.rows.iter() {
                let (x, y) = center(row.tile);
                let expected = (row.id == n.rows[0].id).then_some(NotificationHit::Activate(row.id));
                assert_eq!(g.hit_test(x, y), expected);
                if let Some(button) = row.clear {
                    let (x, y) = center(button);
                    assert_eq!(g.hit_test(x, y), Some(NotificationHit::ClearOne(row.id)));
                }
            }
        }
    }

    #[test]
    fn clamped_last_page_hits_only_visible_ids_and_keeps_toolbar_outside_scroll() {
        let n = sample(30);
        let view = ModuleView { notifications: Some(&n), scroll: usize::MAX, ..Default::default() };
        for card_style in [CardStyle::Horizontal, CardStyle::Portrait] {
            let c = Config { card_style, ..config() };
            for s in [0.75, 1.0, 1.25, 2.0] {
                let g = NotificationLayout::new(&c, s, 1.0, 1.0, view);
                assert!(g.max_scroll() > 0);
                assert_eq!(g.first, g.max_scroll());
                assert_eq!(g.rows.iter().last().map(|r| r.id), Some(101));
                let Some(all) = g.clear_all else { panic!("missing clear-all button") };
                let (x, y) = center(all);
                assert!(!g.in_list(x, y));
                assert_eq!(g.hit_test(x, y), Some(NotificationHit::ClearAll));
                for row in g.rows.iter() {
                    let Some(button) = row.clear else { panic!("missing row button") };
                    assert!(row.name.right > row.name.left && row.time.right < button.left);
                    assert!(row.tile.top >= g.list.top && row.tile.bottom <= g.list.bottom);
                    let (x, y) = center(button);
                    assert!(g.in_list(x, y));
                    assert_eq!(g.hit_test(x, y), Some(NotificationHit::ClearOne(row.id)));
                    let (x, y) = center(row.body);
                    assert_eq!(g.hit_test(x, y), None);
                }
            }
        }
    }

    #[test]
    fn bitmap_limited_deep_notifications_keep_a_scrollable_row() {
        let c = Config { dock_mode: DockMode::Floating, width: 1024, height: 96, card_scale: 1.60, ..config() };
        let s = super::super::effective_scale(&c, 240);
        let n = sample(3);
        let view = ModuleView { notifications: Some(&n), scroll: 1, ..Default::default() };
        let g = NotificationLayout::new(&c, s, 1.0, 1.0, view);
        assert_eq!(g.rows.len(), 1);
        assert_eq!(g.max_scroll(), 2);
        assert_eq!(g.first, 1);
        assert!(g.clear_all.is_some_and(|r| r.bottom <= g.list.top));
    }

    #[test]
    fn no_hidden_hits_while_folding_during_crossfade_or_after_clear() {
        let n = sample(1);
        let view = ModuleView { notifications: Some(&n), ..Default::default() };
        let c = config();
        for (morph, depth) in [(0.8, 1.0), (1.0, 0.5)] {
            let g = NotificationLayout::new(&c, 1.0, morph, depth, view);
            let Some(all) = g.clear_all else { panic!("missing toolbar") };
            let (x, y) = center(all);
            assert_eq!(g.hit_test(x, y), None);
            for button in g.rows.iter().filter_map(|r| r.clear) {
                let (x, y) = center(button);
                assert_eq!(g.hit_test(x, y), None);
            }
        }
        let g = NotificationLayout::new(&c, 1.0, 1.0, 1.0, ModuleView::default());
        let (x, y) = center(g.list);
        assert!(g.in_list(x, y));
        assert!(g.clear_all.is_none() && g.rows.is_empty());
        assert_eq!(g.max_scroll(), 0);
        assert_eq!(g.hit_test(x, y), None);
    }

    #[test]
    fn activity_return_target_tracks_dpi_and_never_appears_while_folded() {
        for mode in [DockMode::Island, DockMode::IslandTop] {
            for style in [CardStyle::Horizontal, CardStyle::Portrait] {
                let c = Config { dock_mode: mode, card_style: style, ..config() };
                for dpi in [96, 120, 144, 192] {
                    let s = crate::render::effective_scale(&c, dpi);
                    let (x, y) = center(activity_button(card_rect_at(&c, 1.0, 0.0, s), s));
                    assert!(crate::render::contains(&c, 1.0, 0.0, s, x, y));
                    assert!(notice_back_hit(&c, dpi, 1.0, x, y));
                    assert!(!notice_back_hit(&c, dpi, 0.89, x, y));
                    assert!(!notice_back_hit(&c, dpi, 1.0, x, y + (30.0 * s) as i32));
                }
            }
        }
    }

    #[test]
    fn static_pixels_hide_body_changes_until_opted_in_and_disappear_on_disable() -> Result<()> {
        use crate::render::{ensure_fonts_for, physical_size, Renderer};
        use windows::Win32::Foundation::E_FAIL;

        let mut c = config();
        let mut r = unsafe { Renderer::new(1.0)? };
        unsafe {
            r.ensure_canvas(physical_size(&c, 1.0))?;
            ensure_fonts_for(&r.write, &r.catalog, r.icon_family, &mut r.fonts, &mut r.cache, &c, 1.0)?;
        }
        r.animation.deep_t = 1.0;
        let draw_view = |r: &mut Renderer, c: &Config, view: ModuleView<'_>| -> Result<Vec<u32>> {
            let mut surf = unsafe { Surface::new(r.dib.as_mut().ok_or(E_FAIL)?) };
            surf.clear();
            let layout = NotificationLayout::new(c, 1.0, 1.0, r.animation.deep_t, view);
            let tokens = ThemePalette::preset(c.theme);
            let ctx = DrawCtx { c, tokens: &tokens, fonts: r.fonts.as_ref().ok_or(E_FAIL)?, write: &r.write, a: &r.animation };
            unsafe {
                r.cache.draw_notifications(&mut surf, ctx, NoticeFrame { s: 1.0, morph: 1.0, opacity: 1.0 }, view, &layout)?;
            }
            Ok(surf.pixels().to_vec())
        };
        let draw = |r: &mut Renderer, c: &Config, n: &Snapshot| {
            draw_view(r, c, ModuleView { notifications: Some(n), ..Default::default() })
        };
        let mut n = sample(1);
        let hidden = draw(&mut r, &c, &n)?;
        assert!(hidden.iter().any(|&p| p != 0));
        n.rows[0].target = Some(crate::notifications::Target::App("Unknown.App".into()));
        assert!(hidden == draw(&mut r, &c, &n)?);
        n.rows[0].target = None;
        n.rows[0].body = Some("Alternate preview".into());
        assert!(hidden == draw(&mut r, &c, &n)?);
        c.notifications_show_body = true;
        assert!(hidden != draw(&mut r, &c, &n)?);
        c.enable_notifications = false;
        assert!(draw(&mut r, &c, &n)?.iter().all(|&p| p == 0));
        let draw_activity = |r: &mut Renderer, c: &Config, row: &Entry, opened: bool| {
            draw_view(r, c, ModuleView { activity: Some((row, opened)), ..Default::default() })
        };
        c.enable_notifications = true;
        r.animation.deep_t = 0.0;
        let row = &mut n.rows[0];
        let hover = draw_activity(&mut r, &c, row, false)?;
        let opened = draw_activity(&mut r, &c, row, true)?;
        assert!(hover != opened);
        row.body = Some("private text that must not appear on hover".into());
        assert!(hover == draw_activity(&mut r, &c, row, false)?);
        assert!(opened != draw_activity(&mut r, &c, row, true)?);
        c.notifications_show_body = false;
        let redacted = draw_activity(&mut r, &c, row, true)?;
        row.body = None;
        assert!(redacted == draw_activity(&mut r, &c, row, true)?);
        Ok(())
    }

    #[test]
    fn mail_activity_respects_mail_flag_and_protects_codes_while_folded() -> Result<()> {
        use crate::mail::{Row as MailRow, Snapshot as MailSnapshot};
        use crate::render::{ensure_fonts_for, physical_size, ActiveModule, CardManifest, Renderer};
        use windows::Win32::Foundation::E_FAIL;

        let c = Config {
            enable_notifications: false,
            enable_mail: true,
            dock_mode: DockMode::Island,
            width: MIN_WIDTH,
            height: MIN_HEIGHT,
            ..Config::default()
        };
        let mut r = unsafe { Renderer::new(0.0)? };
        unsafe {
            r.ensure_canvas(physical_size(&c, 1.0))?;
            ensure_fonts_for(&r.write, &r.catalog, r.icon_family, &mut r.fonts, &mut r.cache, &c, 1.0)?;
        }
        let entry = Entry {
            id: 42,
            app: "GitHub · 收到验证码".into(),
            time: "10:15".into(),
            body: None,
            count: 1,
            target: None,
        };
        let mut mail = MailSnapshot {
            rows: vec![MailRow {
                id: 42,
                service: "GitHub".into(),
                account: "me@example.com".into(),
                code: "654321".into(),
                time: "10:15".into(),
                can_open: true,
            }],
            revision: 3,
            status: "",
            busy: false,
            can_open: true,
            copied: None,
        };
        let tokens = ThemePalette::preset(c.theme);
        let draw_folded = |r: &mut Renderer, cfg: &Config, snap: &MailSnapshot| -> Result<Vec<u32>> {
            let mut surf = unsafe { Surface::new(r.dib.as_mut().ok_or(E_FAIL)?) };
            let view = ModuleView {
                mail: Some(snap),
                notification_badge: Some("GitHub · 收到验证码"),
                activity: Some((&entry, false)),
                ..Default::default()
            };
            let plan = CardManifest::sample(cfg, ActiveModule::Music, 1.0, 0.0, 0.0, view);
            let ctx = DrawCtx { c: cfg, tokens: &tokens, fonts: r.fonts.as_ref().ok_or(E_FAIL)?, write: &r.write, a: &r.animation };
            unsafe { r.cache.draw(&mut surf, ctx, None, view, &plan)?; }
            Ok(surf.pixels().to_vec())
        };
        let folded_a = draw_folded(&mut r, &c, &mail)?;
        assert!(r.cache.island_title.as_ref().is_some_and(|v| v.0 == "GitHub · 收到验证码"));
        mail.rows[0].code = "998877".into();
        let folded_b = draw_folded(&mut r, &c, &mail)?;
        assert!(folded_a == folded_b);

        let draw_expanded = |r: &mut Renderer, cfg: &Config, row: &Entry, snap: &MailSnapshot| -> Result<Vec<u32>> {
            let mut surf = unsafe { Surface::new(r.dib.as_mut().ok_or(E_FAIL)?) };
            surf.clear();
            let view = ModuleView { mail: Some(snap), activity: Some((row, false)), ..Default::default() };
            let layout = NotificationLayout::new(cfg, 1.0, 1.0, 0.0, view);
            let ctx = DrawCtx { c: cfg, tokens: &tokens, fonts: r.fonts.as_ref().ok_or(E_FAIL)?, write: &r.write, a: &r.animation };
            unsafe { r.cache.draw_notifications(&mut surf, ctx, NoticeFrame { s: 1.0, morph: 1.0, opacity: 1.0 }, view, &layout)?; }
            Ok(surf.pixels().to_vec())
        };
        mail.rows[0].code = "654321".into();
        let code_a = draw_expanded(&mut r, &c, &entry, &mail)?;
        assert!(code_a.iter().any(|&p| p != 0));
        mail.rows[0].code = "112233".into();
        let code_b = draw_expanded(&mut r, &c, &entry, &mail)?;
        assert!(code_a != code_b);
        mail.copied = Some(42);
        assert!(code_b != draw_expanded(&mut r, &c, &entry, &mail)?);

        let disabled = Config { enable_notifications: true, enable_mail: false, ..c.clone() };
        assert!(draw_expanded(&mut r, &disabled, &entry, &mail)?.iter().all(|&p| p == 0));

        let missing = Entry { id: 999, ..entry.clone() };
        mail.rows[0].code = "112233".into();
        let expired_a = draw_expanded(&mut r, &c, &missing, &mail)?;
        mail.rows[0].code = "777888".into();
        assert!(expired_a == draw_expanded(&mut r, &c, &missing, &mail)?);
        Ok(())
    }
}
