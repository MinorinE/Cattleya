//! Read-only view of the in-memory mail verification code snapshot.
//! The existing ListKey caches steady pixels; never keep another copy of codes or labels here.
use super::card::DrawCtx;
#[cfg(test)]
use super::layout::card_rect_at;
use super::layout::content_rect;
use super::modules::{detail_alpha, details_visible, draw_scrollbar, inside, mask, ModuleHit, ModuleView};
use super::surface::{lerp_rgb, rect, RectF, Surface};
use super::theme::readable;
use super::Cache;
#[cfg(test)]
use super::ThemePalette;
use crate::config::Config;
use crate::mail::Row as MailRow;
use windows::core::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MailHit {
    Refresh,
    Configure,
    Copy(u64),
    Open(Option<u64>),
}

fn single_line(text: &str, limit: usize) -> String {
    text.trim().chars().take(limit).map(|ch| {
        if ch.is_control() || matches!(ch, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            ' '
        } else { ch }
    }).collect()
}

fn row_meta(row: &MailRow) -> String {
    let service = single_line(&row.service, 48);
    let account = single_line(&row.account, 48);
    match (service.trim().is_empty(), account.trim().is_empty()) {
        (false, false) => format!("{service} · {account}"),
        (false, true) => service,
        (true, false) => account,
        (true, true) => "邮箱验证码".to_owned(),
    }
}

struct Row {
    id: u64,
    tile: RectF,
    copy: RectF,
    open: Option<RectF>,
    code: RectF,
    time: RectF,
    meta: RectF,
}

pub(super) struct MailLayout {
    rows: Vec<Row>,
    total: usize,
    body: RectF,
    heading: RectF,
    config: RectF,
    refresh: RectF,
    compact_header: bool,
    list: RectF,
    empty_open: Option<RectF>,
    more_hint: Option<RectF>,
    deep: bool,
    interactive: bool,
    actions_visible: bool,
    pub(super) first: usize,
    capacity: usize,
}

impl MailLayout {
    #[cfg(test)]
    fn new(c: &Config, s: f32, morph: f32, deep_t: f32, view: ModuleView<'_>) -> Self {
        Self::for_card(c, card_rect_at(c, morph, deep_t, s), s, morph, deep_t, view)
    }

    pub(super) fn for_card(
        c: &Config,
        card: windows::Win32::Foundation::RECT,
        s: f32,
        morph: f32,
        deep_t: f32,
        view: ModuleView<'_>,
    ) -> Self {
        let body = content_rect(c, card, s);
        let entries = view.mail.map_or(&[][..], |snapshot| snapshot.rows.as_slice());
        let total = entries.len();
        let deep = deep_t >= 0.5;
        let pad = (if deep { 14.0 } else { 10.0 }) * s;
        let left = (body.left + pad).round();
        let right = (body.right - pad).round();
        let width = (right - left).max(0.0);
        let tall = deep && body.bottom - body.top >= 112.0 * s;
        let top = body.top + if tall { 8.0 * s } else { 2.0 * s };
        let header_bottom = top + if tall { 26.0 * s } else { 20.0 * s };
        let compact_header = width < 200.0 * s;
        let refresh_w = if compact_header { 44.0 * s } else { 54.0 * s };
        let config_w = if compact_header { 36.0 * s } else { 42.0 * s };
        let gap = if compact_header { 4.0 * s } else { 5.0 * s };
        let refresh = rect((right - refresh_w).max(left), top, right, header_bottom);
        let config_right = (refresh.left - gap).max(left);
        let config = rect((config_right - config_w).max(left), top, config_right, header_bottom);
        let heading = rect(left, top, (config.left - gap).max(left), header_bottom);
        let list_top = header_bottom + if tall { 8.0 * s } else { 3.0 * s };
        let list_bottom = (body.bottom - if tall { 10.0 * s } else { 4.0 * s }).max(list_top);
        let list = rect(left, list_top, right, list_bottom);
        let height = list.bottom - list.top;
        let empty_open = (total == 0 && view.mail.is_some_and(|m| m.can_open)).then(|| {
            let btn_h = (if deep { 26.0 } else { 22.0 } * s).min(height);
            let btn_w = (if width >= 140.0 * s { 86.0 } else { 72.0 } * s).min(width);
            let cx = (list.left + list.right) * 0.5;
            let cy = (list.top + list.bottom) * 0.5;
            let btn_top = (cy + 2.0 * s).min(list.bottom - btn_h).max(list.top);
            rect(cx - btn_w * 0.5, btn_top, cx + btn_w * 0.5, (btn_top + btn_h).min(list.bottom))
        });
        let capacity = if deep {
            (height / (54.0 * s)).floor() as usize
        } else if height >= 60.0 * s {
            2
        } else {
            1
        };
        let pitch = (height / capacity.max(1) as f32).min(if deep { 66.0 * s } else { 48.0 * s });
        let first = if deep && capacity > 0 {
            view.resolve(super::ActiveModule::Mail, total).unwrap_or(view.scroll)
                .min(total.saturating_sub(capacity))
        } else { 0 };
        let n = capacity.min(total.saturating_sub(first));
        let slack = (height - pitch * n as f32).max(0.0);
        let more_hint = (!deep && total > n && slack >= 18.0 * s).then(|| {
            rect(list.left, list.bottom - 16.0 * s, list.right, list.bottom)
        });
        let hint_reserve = if more_hint.is_some() { 18.0 * s } else { 0.0 };
        let start = list.top + if deep { 0.0 } else { (slack - hint_reserve).max(0.0) * 0.5 };
        let rows = entries.get(first..first + n).unwrap_or(&[]).iter().enumerate().map(|(i, entry)| {
            let row_top = start + i as f32 * pitch;
            let row_gap = if deep { 5.0 * s } else { 2.0 * s };
            let row_bottom = (row_top + pitch - row_gap).max(row_top);
            let tile = rect(list.left, row_top, list.right, row_bottom);
            let row_h = row_bottom - row_top;
            let cy = (row_top + row_bottom) * 0.5;
            let open = entry.can_open.then(|| {
                let open_w = (if width >= 240.0 * s { 60.0 } else { 38.0 } * s)
                    .min((width * 0.36).max(0.0));
                let open_h = (row_h - if deep { 14.0 } else { 6.0 } * s)
                    .clamp(18.0 * s, 26.0 * s).min(row_h);
                let open_r = list.right - if deep { 8.0 * s } else { 2.0 * s };
                rect((open_r - open_w).max(list.left), cy - open_h * 0.5, open_r, cy + open_h * 0.5)
            });
            let copy_right = open.map_or(list.right, |r| (r.left - 4.0 * s).max(list.left));
            let copy = rect(list.left, row_top, copy_right, row_bottom);
            let inset = if deep { 10.0 * s } else { 5.0 * s };
            let inner_l = (copy.left + inset).min(copy.right);
            let inner_r = (copy.right - inset).max(inner_l);
            let inner_w = inner_r - inner_l;
            let top_h = (cy - row_top).min(24.0 * s);
            let bot_h = (row_bottom - cy).min(20.0 * s);
            let time_w = (if inner_w < 130.0 * s { 34.0 } else { 40.0 } * s).min(inner_w * 0.42);
            let time = rect((inner_r - time_w).max(inner_l), cy - top_h, inner_r, cy);
            let code = rect(inner_l, cy - top_h, (time.left - 3.0 * s).max(inner_l), cy);
            let meta = rect(inner_l, cy, inner_r, cy + bot_h);
            Row { id: entry.id, tile, copy, open, code, time, meta }
        }).collect();
        Self {
            rows, total, body, heading, config, refresh, compact_header, list, empty_open,
            more_hint, deep, first, capacity,
            actions_visible: details_visible(deep_t),
            interactive: c.enable_mail && morph >= 0.90,
        }
    }

    pub(super) fn max_scroll(&self) -> usize {
        if self.deep && self.capacity > 0 { self.total.saturating_sub(self.capacity) } else { 0 }
    }

    pub(super) fn in_list(&self, x: i32, y: i32) -> bool {
        self.interactive && self.deep && inside(self.list, x, y)
    }

    pub(crate) fn hit_test(&self, x: i32, y: i32) -> Option<MailHit> {
        if !self.interactive || !self.actions_visible || !inside(self.body, x, y) { return None; }
        if inside(self.refresh, x, y) { return Some(MailHit::Refresh); }
        if inside(self.config, x, y) { return Some(MailHit::Configure); }
        if !inside(self.list, x, y) { return None; }
        if self.empty_open.is_some_and(|r| inside(r, x, y)) {
            return Some(MailHit::Open(None));
        }
        for row in &self.rows {
            if row.open.is_some_and(|r| inside(r, x, y)) {
                return Some(MailHit::Open(Some(row.id)));
            }
            if inside(row.copy, x, y) {
                return Some(MailHit::Copy(row.id));
            }
        }
        None
    }
}

impl Cache {
    pub(super) unsafe fn draw_mail(
        &mut self,
        surf: &mut Surface<'_>,
        ctx: DrawCtx<'_>,
        s: f32,
        view: ModuleView<'_>,
        g: &MailLayout,
        opacity: f32,
    ) -> Result<()> {
        let DrawCtx { c, tokens: t, fonts, write, a } = ctx;
        use MailHit::*;
        if !c.enable_mail || opacity <= 0.001 { return Ok(()); }
        let background = c.surface_style.background_alpha(c.bg_alpha);
        let hot = |hit| view.hovered == Some(ModuleHit::Mail(hit));
        let text = |surf: &mut Surface<'_>, value: &str, r: RectF, em: f32,
                    centered: bool, ink: u32, alpha: f32| -> Result<()> {
            let font = if em >= 12.5 { &fonts.title } else { &fonts.artist };
            let glyph = mask(write, font, value, r, em * s, centered)?;
            surf.draw_card_mask(&glyph, r.left, r.top, r, ink, alpha, c.bg_alpha == 0);
            Ok(())
        };

        surf.set_clip(g.body);
        surf.set_opacity(opacity * detail_alpha(a.deep_t));
        let busy = view.mail.is_some_and(|m| m.busy);
        let status = single_line(view.mail.map_or("", |m| m.status), 40);
        let heading_w = g.heading.right - g.heading.left;
        let heading = if heading_w >= 95.0 * s && !status.is_empty() {
            format!("邮箱 · {status}")
        } else if g.deep && heading_w >= 95.0 * s {
            "邮箱 · 近 5 分钟".to_owned()
        } else {
            "邮箱".to_owned()
        };
        text(surf, &heading, g.heading, if g.deep { 13.0 } else { 11.5 }, false, t.fg, 0.86)?;

        let refresh_label = if busy {
            if g.compact_header { "查收…" } else { "查收中" }
        } else { "查收" };
        for (r, hit, label) in [
            (g.config, Configure, "设置"),
            (g.refresh, Refresh, refresh_label),
        ] {
            let radius = (r.bottom - r.top) * 0.5;
            let fill = background * if hot(hit) { 0.20 } else { 0.095 };
            surf.fill_rounded_rect(r, radius, t.ac, fill);
            let fg = readable(t.ac, lerp_rgb(t.card, t.ac, fill), 4.5);
            text(surf, label, r, 11.0, true, fg, 1.0)?;
        }

        surf.set_clip(g.list);
        if g.total == 0 {
            let msg = if busy {
                "正在查收验证码…"
            } else if !status.is_empty() {
                status.as_str()
            } else {
                "近 5 分钟暂无验证码"
            };
            let msg_rect = g.empty_open.map_or(g.list, |btn| {
                RectF { bottom: (btn.top - 4.0 * s).max(g.list.top), ..g.list }
            });
            if msg_rect.bottom - msg_rect.top >= 12.0 * s {
                text(surf, msg, msg_rect, 12.0, true, t.mut_fg, 1.0)?;
            }
            if let Some(btn) = g.empty_open {
                let fill = background * if hot(Open(None)) { 0.22 } else { 0.11 };
                surf.fill_rounded_rect(btn, (btn.bottom - btn.top) * 0.5, t.ac, fill);
                let fg = readable(t.ac, lerp_rgb(t.card, t.ac, fill), 4.5);
                text(surf, "打开邮箱", btn, 11.0, true, fg, 1.0)?;
            }
        } else {
            let entries = view.mail.map_or(&[][..], |m| m.rows.as_slice());
            let copied_id = view.mail.and_then(|m| m.copied);
            let visible = entries.get(g.first..g.first + g.rows.len()).unwrap_or(&[]);
            for (row, entry) in g.rows.iter().zip(visible) {
                let copied = copied_id == Some(entry.id);
                let hover_copy = hot(Copy(entry.id));
                let tile_bg = if g.deep {
                    surf.fill_rounded_rect(row.tile, 11.0 * s, t.fg, 0.052 * background);
                    lerp_rgb(t.card, t.fg, 0.052 * background)
                } else { t.card };
                let copy_fill = if copied {
                    0.14 * background
                } else if hover_copy {
                    0.09 * background
                } else { 0.0 };
                if copy_fill > 0.0 {
                    surf.fill_rounded_rect(row.copy, 9.0 * s, t.ac, copy_fill);
                }
                let copy_bg = if copy_fill > 0.0 { lerp_rgb(tile_bg, t.ac, copy_fill) } else { tile_bg };
                let code_text = single_line(&entry.code, 32);
                let code_w = row.code.right - row.code.left;
                let code_color = readable(t.ac, copy_bg, 4.5);
                let code_area = if copied && code_w >= 110.0 * s {
                    let status_w = 42.0 * s;
                    let status_r = RectF { left: (row.code.right - status_w).max(row.code.left), ..row.code };
                    text(surf, "已复制", status_r, 10.5, true, code_color, 1.0)?;
                    text(surf, &entry.time, row.time, 10.0, true, t.mut_fg, 0.85)?;
                    RectF { right: (status_r.left - 4.0 * s).max(row.code.left), ..row.code }
                } else if copied {
                    text(surf, "已复制", row.time, 10.0, true, code_color, 1.0)?;
                    row.code
                } else {
                    text(surf, &entry.time, row.time, 10.0, true, t.mut_fg, 0.85)?;
                    row.code
                };
                text(surf, &code_text, code_area, if g.deep { 15.0 } else { 13.5 }, false, code_color, 1.0)?;
                let meta = row_meta(entry);
                text(surf, &meta, row.meta, if g.deep { 11.5 } else { 10.5 }, false, t.mut_fg, 0.92)?;
                if let Some(btn) = row.open {
                    let fill = background * if hot(Open(Some(entry.id))) { 0.22 } else { 0.11 };
                    surf.fill_rounded_rect(btn, (btn.bottom - btn.top) * 0.5, t.ac, fill);
                    let open_bg = lerp_rgb(tile_bg, t.ac, fill);
                    let fg = readable(t.ac, open_bg, 4.5);
                    let label = if btn.right - btn.left >= 52.0 * s { "打开邮箱" } else { "打开" };
                    text(surf, label, btn, 10.5, true, fg, 1.0)?;
                }
            }
            if let Some(hint_r) = g.more_hint {
                let more = g.total.saturating_sub(g.rows.len());
                text(surf, &format!("另有 {more} 条 · 点击展开"), hint_r, 10.5, true, t.mut_fg, 1.0)?;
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
    use crate::config::{CardStyle, DockMode, Theme, MIN_HEIGHT, MIN_WIDTH};
    use crate::mail::Snapshot;
    use crate::render::modules::{CardAction, CardPose, RowAnchor};
    use crate::render::ActiveModule;

    fn config() -> Config {
        Config {
            enable_mail: true, dock_mode: DockMode::Island, width: MIN_WIDTH, height: MIN_HEIGHT,
            ..Config::default()
        }
    }

    fn sample(n: u64, can_open: bool) -> Snapshot {
        let rows = (1..=n).rev().map(|id| MailRow {
            id: id + 10,
            service: "GitHub".into(),
            account: "dev@example.com".into(),
            code: format!("{:06}", 123000 + id),
            time: "09:42".into(),
            can_open,
        }).collect();
        Snapshot { rows, revision: 7, status: "", busy: false, can_open, copied: None }
    }

    fn center(r: RectF) -> (i32, i32) {
        (((r.left + r.right) * 0.5) as i32, ((r.top + r.bottom) * 0.5) as i32)
    }

    #[test]
    fn copy_and_open_targets_stay_disjoint_across_styles_and_dpi() {
        for style in [CardStyle::Horizontal, CardStyle::Portrait] {
            for width in [MIN_WIDTH, 336] {
                let c = Config { card_style: style, width, ..config() };
                for can_open in [true, false] {
                    let m = sample(2, can_open);
                    let view = ModuleView { mail: Some(&m), ..Default::default() };
                    for dpi in [96, 120, 144, 192] {
                        let s = super::super::effective_scale(&c, dpi);
                        for depth in [0.0, 1.0] {
                            let g = MailLayout::new(&c, s, 1.0, depth, view);
                            assert!(!g.rows.is_empty());
                            let (rx, ry) = center(g.refresh);
                            assert_eq!(g.hit_test(rx, ry), Some(MailHit::Refresh));
                            assert!(!g.in_list(rx, ry));
                            let (cx, cy) = center(g.config);
                            assert_eq!(g.hit_test(cx, cy), Some(MailHit::Configure));
                            assert!(!g.in_list(cx, cy));
                            for row in &g.rows {
                                let (x, y) = center(row.copy);
                                assert_eq!(g.hit_test(x, y), Some(MailHit::Copy(row.id)));
                                if let Some(open) = row.open {
                                    assert!(can_open);
                                    assert!(row.copy.right < open.left);
                                    let (ox, oy) = center(open);
                                    assert_eq!(g.hit_test(ox, oy), Some(MailHit::Open(Some(row.id))));
                                } else {
                                    assert!(!can_open);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn empty_state_exposes_default_inbox_only_when_openable() {
        let c = config();
        for deep in [0.0, 1.0] {
            let mut m = Snapshot { can_open: true, revision: 2, ..Default::default() };
            let view = ModuleView { mail: Some(&m), ..Default::default() };
            let g = MailLayout::new(&c, 1.0, 1.0, deep, view);
            let Some(btn) = g.empty_open else { panic!("missing empty open button") };
            let (x, y) = center(btn);
            assert_eq!(g.hit_test(x, y), Some(MailHit::Open(None)));
            m.can_open = false;
            let g = MailLayout::new(&c, 1.0, 1.0, deep, ModuleView { mail: Some(&m), ..Default::default() });
            assert!(g.empty_open.is_none());
            assert_eq!(g.hit_test(x, y), None);
            assert_eq!(g.hit_test(center(g.refresh).0, center(g.refresh).1), Some(MailHit::Refresh));
            assert_eq!(g.hit_test(center(g.config).0, center(g.config).1), Some(MailHit::Configure));
        }
    }

    #[test]
    fn deep_scroll_clamps_resolves_anchor_and_survives_bitmap_limit() {
        let m = sample(20, true);
        let c = config();
        let tail = ModuleView { mail: Some(&m), scroll: usize::MAX, ..Default::default() };
        let g = MailLayout::new(&c, 1.25, 1.0, 1.0, tail);
        assert!(g.max_scroll() > 0);
        assert_eq!(g.first, g.max_scroll());
        assert_eq!(g.rows.last().map(|r| r.id), Some(11));

        let anchor = RowAnchor { id: 15, index: 15 };
        let anchored = ModuleView { mail: Some(&m), anchor: Some(anchor), ..Default::default() };
        let g = MailLayout::new(&c, 1.0, 1.0, 1.0, anchored);
        assert!(g.rows.iter().any(|r| r.id == 15));

        let limited = Config { dock_mode: DockMode::Floating, width: 1024, height: 96, card_scale: 1.60, ..c };
        let s = super::super::effective_scale(&limited, 240);
        let short_m = sample(3, true);
        let g = MailLayout::new(&limited, s, 1.0, 1.0, ModuleView { mail: Some(&short_m), scroll: 1, ..Default::default() });
        assert_eq!(g.rows.len(), 1);
        assert_eq!(g.max_scroll(), 2);
        assert_eq!(g.first, 1);
    }

    #[test]
    fn live_validation_and_hidden_hit_guards() {
        let mut m = sample(2, true);
        m.rows[1].can_open = false;
        let pose = CardPose {
            hwnd: windows::Win32::Foundation::HWND::default(),
            dpi: 96,
            module: ActiveModule::Mail,
            peek: false,
            revision: 3,
            epoch: m.revision,
            morph: 1.0,
            depth: 1.0,
            scale: 1.0,
            size: (336, 300),
        };
        let action = |hit| CardAction { pose, hit: ModuleHit::Mail(hit), object: None };
        let view = ModuleView { mail: Some(&m), revision: 3, ..Default::default() };
        assert!(action(MailHit::Refresh).live(view));
        assert!(action(MailHit::Configure).live(view));
        assert!(action(MailHit::Copy(12)).live(view));
        assert!(!action(MailHit::Copy(999)).live(view));
        assert!(action(MailHit::Open(Some(12))).live(view));
        assert!(!action(MailHit::Open(Some(11))).live(view));
        assert!(action(MailHit::Open(None)).live(view));
        assert!(!action(MailHit::Copy(12)).live(ModuleView { revision: 4, ..view }));
        let mut stale = m.clone();
        stale.revision = 8;
        assert!(!action(MailHit::Refresh).live(ModuleView { mail: Some(&stale), ..view }));
        assert!(!action(MailHit::Open(None)).live(ModuleView { mail: None, revision: 3, ..Default::default() }));

        let c = config();
        for (enabled, morph, depth) in [(true, 0.85, 1.0), (true, 1.0, 0.5), (false, 1.0, 1.0)] {
            let cfg = Config { enable_mail: enabled, ..c.clone() };
            let g = MailLayout::new(&cfg, 1.0, morph, depth, view);
            let (rx, ry) = center(g.refresh);
            assert_eq!(g.hit_test(rx, ry), None);
            if let Some(row) = g.rows.first() {
                let (x, y) = center(row.copy);
                assert_eq!(g.hit_test(x, y), None);
            }
        }
    }

    #[test]
    fn mail_renders_across_themes_updates_state_and_disables_cleanly() -> Result<()> {
        use crate::render::{ensure_fonts_for, physical_size, Renderer};
        use windows::Win32::Foundation::E_FAIL;

        let mut r = unsafe { Renderer::new(1.0)? };
        let mut m = sample(2, true);
        for theme in [Theme::Graphite, Theme::Paper, Theme::Frost, Theme::Amber] {
            let mut c = Config { theme, width: 336, ..config() };
            unsafe {
                r.ensure_canvas(physical_size(&c, 1.0))?;
                ensure_fonts_for(&r.write, &r.catalog, r.icon_family, &mut r.fonts, &mut r.cache, &c, 1.0)?;
            }
            r.animation.deep_t = 1.0;
            let draw = |r: &mut Renderer, c: &Config, snap: &Snapshot| -> Result<Vec<u32>> {
                let mut surf = unsafe { Surface::new(r.dib.as_mut().ok_or(E_FAIL)?) };
                surf.clear();
                let view = ModuleView { mail: Some(snap), ..Default::default() };
                let layout = MailLayout::new(c, 1.0, 1.0, r.animation.deep_t, view);
                let tokens = ThemePalette::preset(c.theme);
                let ctx = DrawCtx { c, tokens: &tokens, fonts: r.fonts.as_ref().ok_or(E_FAIL)?, write: &r.write, a: &r.animation };
                unsafe { r.cache.draw_mail(&mut surf, ctx, 1.0, view, &layout, 1.0)?; }
                Ok(surf.pixels().to_vec())
            };
            m.copied = None;
            m.busy = false;
            let base = draw(&mut r, &c, &m)?;
            assert!(base.iter().any(|&p| p != 0));
            m.copied = Some(12);
            assert!(base != draw(&mut r, &c, &m)?);
            m.copied = None;
            m.busy = true;
            assert!(base != draw(&mut r, &c, &m)?);
            c.enable_mail = false;
            assert!(draw(&mut r, &c, &m)?.iter().all(|&p| p == 0));
        }
        Ok(())
    }
}
