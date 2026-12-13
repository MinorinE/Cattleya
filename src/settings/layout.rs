//! Responsive logical layout primitives used by the settings window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Grid {
    pub(super) columns: usize,
    pub(super) gap: f32,
}

pub(super) fn grid(content_width: f32) -> Grid {
    let columns = if content_width < 640. {
        1
    } else if content_width < 960. {
        2
    } else {
        3
    };
    let gap = if columns == 1 { 0. } else { 32. };
    Grid { columns, gap }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RowLayout {
    pub(super) stacked: bool,
    pub(super) label_width: f32,
    pub(super) control_width: f32,
    pub(super) height: f32,
}

pub(super) fn row_layout(width: f32, minimum_control_width: f32) -> RowLayout {
    let label_width = (width * 0.22).clamp(112., 168.);
    let control_width = (width - label_width).max(0.);
    let stacked = control_width < minimum_control_width;
    RowLayout {
        stacked,
        label_width,
        control_width: if stacked { width } else { control_width },
        height: if stacked { 58. } else { 40. },
    }
}

use super::{
    area, Box2, Hit, Key, Kind::*, Row, Ui, FOOTER_HEIGHT, ROWS, SIDEBAR_WIDTH, TITLE_HEIGHT,
    PAGES, QUOTA_PAGE,
};

const SEGMENT_GAP: f32 = 14.;

fn segment_width(name: &str) -> f32 {
    name.chars()
        .map(|c| if c.is_ascii() { 7. } else { 13. })
        .sum::<f32>()
        .max(30.)
}

pub(super) fn segments(key: Key, field: Box2) -> Vec<Box2> {
    let names = key.segment_names();
    let mut parts = Vec::with_capacity(names.len());
    let (mut x, mut y) = (field.x, field.y);
    let height = if key == Key::ThemeKey { 34. } else { 30. };
    for name in names {
        let w = segment_width(name).min(field.w);
        if x > field.x && x + w > field.x + field.w {
            x = field.x;
            y += height + 8.;
        }
        parts.push(area(x, y, w, height));
        x += w + SEGMENT_GAP;
    }
    parts
}

// The track endpoints are the thumb centers. Its full hit band includes both
// ends of the thumb even at min/max, but never includes the numeric readout.
pub(super) struct SliderRects {
    band: Box2,
    pub(super) track: Box2,
    pub(super) readout: Box2,
}

pub(super) fn slider_rects(r: Box2) -> SliderRects {
    let readout = area(r.x + r.w - 84., r.y, 84., r.h);
    let band = area(r.x, r.y, readout.x - 6. - r.x, r.h);
    let track = area(band.x + 6., r.y + r.h / 2., band.w - 12., 1.);
    SliderRects { band, track, readout }
}

impl SliderRects {
    fn x(&self, fraction: f32) -> f32 {
        self.track.x + self.track.w * fraction.clamp(0., 1.)
    }

    pub(super) fn tick(&self, fraction: f32) -> Box2 {
        area(self.x(fraction), self.track.y - 2., 1., 5.)
    }

    pub(super) fn knob(&self, fraction: f32, radius: f32) -> Box2 {
        let x = self.x(fraction);
        area(x - radius, self.track.y - radius, 2. * radius, 2. * radius)
    }

    pub(super) fn fraction_at_pixel(&self, x: i32, scale: f32) -> f32 {
        let track = self.track.physical(scale);
        ((x as f32 - track.left) / (track.right - track.left)).clamp(0., 1.)
    }
}

pub(super) struct ColorRects {
    pub(super) swatch: Box2,
    pub(super) edit: Box2,
    pub(super) reset: Box2,
}

pub(super) fn color_rects(r: Box2) -> ColorRects {
    ColorRects {
        swatch: area(r.x, r.y + (r.h - 22.) / 2., 22., 22.),
        edit: area(r.x + 32., r.y, 96., r.h),
        reset: area(r.x + 136., r.y, 30., r.h),
    }
}

pub(super) fn switch_rect(r: Box2) -> Box2 {
    area(r.x + r.w - 28., r.y + (r.h - 14.) / 2., 28., 14.)
}

pub(super) fn quota_actions(r: Box2) -> [(Hit, Box2); 2] {
    [
        (Hit::QuotaOpen, area(r.x, r.y, 110., r.h)),
        (Hit::QuotaRefresh, area(r.x + 118., r.y, 82., r.h)),
    ]
}

pub(super) fn preset_rect(r: Box2, i: usize) -> Box2 {
    area(r.x + 22. * i as f32, r.y + r.h + 5., 14., 14.)
}

pub(super) fn edit_text(r: Box2) -> Box2 {
    area(r.x + 10., r.y + (r.h - 20.) / 2., r.w - 20., 20.)
}

pub(super) fn field_note(label: Box2, r: Box2) -> Box2 {
    area(label.x, r.y + r.h + 6., r.x + r.w - label.x, 18.)
}

impl Ui {
    pub(super) fn viewport(&self) -> Box2 {
        let x = SIDEBAR_WIDTH + 1.;
        area(x, TITLE_HEIGHT, self.bounds.w - x, self.bounds.h - FOOTER_HEIGHT - TITLE_HEIGHT)
    }

    pub(super) fn page_heading(&self) -> Box2 {
        let view = self.viewport();
        let pad = (view.w * 0.04).clamp(24., 40.);
        area(view.x + pad, view.y + 12. - self.scroll, view.w - 2. * pad, 28.)
    }

    pub(super) fn row_bottom(&self, k: Key, r: Box2) -> f32 {
        if self.popup_open && self.popup == Some(k) {
            let p = preset_rect(r, 0);
            p.y + p.h
        } else if k.field_note(&self.draft).is_some() {
            let note = field_note(r, r);
            note.y + note.h
        } else {
            r.y + r.h
        }
    }

    pub(super) fn rows(&self, page: usize) -> Vec<(Row, Box2, Box2)> {
        let view = self.viewport();
        let heading = self.page_heading();
        let g = grid(view.w);
        let inner = heading.w;
        let cell = (inner - g.gap * (g.columns - 1) as f32) / g.columns as f32;
        let mut y = heading.y + heading.h + 10.;
        let mut column = 0;
        let mut tallest = 0_f32;
        let mut rows = Vec::new();
        for &row in ROWS.iter().filter(|row| row.page == page) {
            let full = matches!(row.key, Key::NeteaseCdpPort | Key::EnableLyrics | Key::EnableQuota
                | Key::EnableNotifications | Key::NotificationsWpnDb | Key::NotificationsShowBody)
                || !matches!(row.kind, Switch | Number);
            if full && column > 0 {
                y += tallest + 4.;
                column = 0;
                tallest = 0.;
            }
            let width = if full { inner } else { cell };
            let min = match row.kind {
                Slider(..) => 248.,
                Color => 180.,
                Text => 120.,
                Number => 88.,
                Segments => row.key.segment_names().iter()
                    .map(|name| segment_width(name) + SEGMENT_GAP).sum::<f32>() - SEGMENT_GAP,
                Switch if row.key == Key::EnableQuota => 244.,
                Switch => 32.,
            };
            let mut metrics = row_layout(width, min);
            if matches!(row.key, Key::NeteaseCdpPort | Key::NotificationsWpnDb) {
                metrics.label_width = 208.;
                metrics.stacked = width < metrics.label_width + min;
                metrics.control_width = if metrics.stacked { width } else { width - metrics.label_width };
                metrics.height = if metrics.stacked { 58. } else { 40. };
            }
            let x = heading.x + column as f32 * (cell + g.gap);
            let label = area(
                x,
                y,
                if metrics.stacked {
                    width
                } else {
                    metrics.label_width
                },
                if metrics.stacked { 18. } else { 40. },
            );
            let mut field = area(
                if metrics.stacked {
                    x
                } else {
                    x + metrics.label_width
                },
                y + if metrics.stacked { 24. } else { 5. },
                metrics.control_width,
                30.,
            );
            if matches!(row.kind, Number) {
                field.w = field.w.min(88.);
            }
            if matches!(row.kind, Text) {
                field.w = field.w.min(360.);
            }
            if matches!(row.kind, Segments) {
                if let Some(last) = segments(row.key, field).last() {
                    field.h = last.y + last.h - field.y;
                }
            }
            tallest = tallest.max((self.row_bottom(row.key, field) - y + 4.).max(metrics.height));
            rows.push((row, label, field));
            column += 1;
            if full || column == g.columns {
                y += tallest + 4.;
                column = 0;
                tallest = 0.;
            }
        }
        rows
    }
    pub(super) fn boxes(&self, k: Key) -> (Box2, Box2) {
        self.rows(k.row().page)
            .into_iter()
            .find(|(row, _, _)| row.key == k)
            .map(|(_, l, f)| (l, f))
            .unwrap_or_default()
    }
    pub(super) fn edit_rect(&self, k: Key) -> Box2 {
        let field = self.boxes(k).1;
        match k.row().kind {
            Color => color_rects(field).edit,
            Slider(..) => slider_rects(field).readout,
            _ => field,
        }
    }

    pub(super) fn scroll_limit(&self) -> f32 {
        let v = self.viewport();
        if self.page == QUOTA_PAGE {
            return (self.quota_layout().bottom + self.scroll + 14. - v.y - v.h).max(0.);
        }
        self.rows(self.page)
            .into_iter()
            .map(|(row, _, field)| self.row_bottom(row.key, field) + self.scroll + 12. - v.y - v.h)
            .fold(0., f32::max)
    }

    pub(super) fn reveal(&mut self, k: Key) {
        let (label, field) = self.boxes(k);
        let v = self.viewport();
        let delta = if label.y < v.y {
            label.y - v.y
        } else {
            (self.row_bottom(k, field) - v.y - v.h).max(0.)
        };
        self.scroll = (self.scroll + delta).clamp(0., self.scroll_limit());
        self.scroll_goal = self.scroll;
    }

    pub(super) fn chrome(&self, hit: Hit) -> Box2 {
        let w = self.bounds.w;
        let y = self.bounds.h - FOOTER_HEIGHT + 12.;
        match hit {
            Hit::Close => area(w - 40., 8., 28., 28.),
            Hit::Advanced => area(w - 168., 8., 120., 28.),
            Hit::Nav(QUOTA_PAGE) if !self.draft.settings_advanced => area(12., 206., 152., 32.),
            Hit::Nav(i) => area(
                12.,
                56. + 36. * i as f32 + if i >= 3 { 16. } else { 0. },
                152.,
                32.,
            ),
            Hit::Button(0) => area(16., y, 166., 32.),
            Hit::Button(1) => area(w - 174., y, 52., 32.),
            Hit::Button(2) => area(w - 102., y, 78., 32.),
            Hit::Button(3) => area(w - 246., y, 52., 32.),
            Hit::Status => area(192., y, w - 454., 32.),
            _ => Box2::default(),
        }
    }

    // Flat tab order, regenerated from the current page; clipping is a pointer
    // concern and deliberately does not remove off-screen keyboard targets.
    pub(super) fn targets(&self) -> Vec<(Hit, Box2)> {
        let mut out = Vec::new();
        let mut popup_field = None;
        for id in (0..PAGES.len()).filter(|&i| self.page_visible(i)).map(Hit::Nav)
            .chain([Hit::Advanced, Hit::Close])
        {
            out.push((id, self.chrome(id)));
        }
        if self.page == QUOTA_PAGE {
            out.extend(self.quota_layout().targets);
            return out;
        }
        for (row, _, r) in self.rows(self.page) {
            let k = row.key;
            if self.popup_open && self.popup == Some(k) {
                popup_field = Some(r);
            }
            // Dock controls remain editable when their current form is dimmed.
            if row.page != Key::Dock.row().page && k.dim(&self.draft) {
                continue;
            }
            match row.kind {
                Color => {
                    let c = color_rects(r);
                    out.extend([
                        (Hit::Swatch(k), c.swatch),
                        (Hit::Field(k), c.edit),
                        (Hit::ResetColor(k), c.reset),
                    ]);
                }
                Segments => out.extend(
                    segments(k, r).into_iter().enumerate().map(|(i, b)| (Hit::Segment(k, i), b)),
                ),
                Slider(..) => {
                    let s = slider_rects(r);
                    out.extend([(Hit::Field(k), s.band), (Hit::Readout(k), s.readout)]);
                }
                Switch => {
                    out.push((Hit::Field(k), switch_rect(r)));
                    if k == Key::EnableQuota && self.quota_actions_enabled() {
                        out.extend(quota_actions(r));
                    }
                }
                Text | Number => out.push((Hit::Field(k), r)),
            }
        }
        for id in [Hit::Button(0), Hit::Status, Hit::Button(3), Hit::Button(1), Hit::Button(2)] {
            out.push((id, self.chrome(id)));
        }
        if let Some(r) = popup_field {
            out.extend((0..self.tokens().len()).map(|i| (Hit::Preset(i), preset_rect(r, i))));
        }
        out
    }

    pub(super) fn hit(&self, x: i32, y: i32, scale: f32) -> Option<Hit> {
        let (x, y) = (x as f32, y as f32);
        let inside = |r: Box2| {
            let b = r.physical(scale);
            x >= b.left && x < b.right && y >= b.top && y < b.bottom
        };
        let in_view = inside(self.viewport());
        self.targets().into_iter().rev()
            .find(|(id, r)| {
                let content = matches!(
                    id, Hit::Segment(..) | Hit::Readout(_) | Hit::Field(_) |
                        Hit::Swatch(_) | Hit::ResetColor(_) | Hit::Preset(_) | Hit::QuotaOpen | Hit::QuotaRefresh
                );
                let in_body = matches!(id, Hit::Quota(a) if !a.footer());
                (!(content || in_body) || in_view) && inside(*r)
            })
            .map(|(id, _)| id)
    }

    pub(super) fn keyboard_targets(&self) -> Vec<Hit> {
        self.targets().into_iter()
            .map(|(id, _)| id)
            .filter(|id| !self.popup_open || matches!(id, Hit::Preset(_)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn cjk_and_hotkey_edits_share_pointer_keyboard_and_note_geometry() {
        let mut u = Ui::new(Config { settings_advanced: true, ..Default::default() });
        for key in [Key::CjkFamily, Key::FavoriteHotkey, Key::NeteaseCdpPort] {
            u.change_page(key.row().page);
            u.reveal(key);
            let id = Hit::Field(key);
            assert!(u.keyboard_targets().contains(&id));
            let edit = u.edit_rect(key);
            let note = field_note(u.boxes(key).0, edit);
            assert!(u.row_bottom(key, edit) >= note.y + note.h);
            for scale in [1., 1.25, 1.5] {
                let p = edit_text(edit).physical(scale);
                assert_eq!(u.hit(p.left as i32, p.top as i32, scale), Some(id));
            }
        }
    }

    #[test]
    fn quota_actions_require_applied_opt_in_and_share_pointer_and_keyboard_bounds() {
        for width in [640., 860., 1200.] {
            let mut u = Ui::new(Config::default());
            let k = Key::EnableQuota;
            u.bounds.w = width;
            u.change_page(k.row().page);
            u.set(k, "true".into());
            u.reveal(k);
            assert!(!u.keyboard_targets().contains(&Hit::QuotaRefresh));
            assert!(!u.keyboard_targets().contains(&Hit::QuotaOpen));
            u.mark_saved(u.draft.clone());
            let r = u.boxes(k).1;
            for (hit, button) in quota_actions(r) {
                assert!(button.x + button.w < switch_rect(r).x);
                assert!(u.keyboard_targets().contains(&hit));
                let p = button.physical(1.5);
                assert_eq!(u.hit((p.left + 2.) as i32, (p.top + 2.) as i32, 1.5), Some(hit));
            }
            u.set(k, "false".into());
            assert!(!u.keyboard_targets().contains(&Hit::QuotaRefresh));
        }
    }

    #[test]
    fn clipboard_readout_and_track_only_accept_input_when_enabled() {
        let mut u = Ui::new(crate::config::Config::default());
        let k = Key::ClipboardLimit;
        u.page = k.row().page;
        u.reveal(k);
        let r = u.edit_rect(k).physical(1.5);
        let point = ((r.left + r.right) as i32 / 2, (r.top + r.bottom) as i32 / 2);
        assert!(!u.keyboard_targets().contains(&Hit::Field(k)));
        assert!(!u.keyboard_targets().contains(&Hit::Readout(k)));
        assert_ne!(u.hit(point.0, point.1, 1.5), Some(Hit::Readout(k)));
        u.set(Key::EnableClipboard, "true".into());
        assert!(u.keyboard_targets().contains(&Hit::Field(k)));
        assert_eq!(u.hit(point.0, point.1, 1.5), Some(Hit::Readout(k)));
        let track = slider_rects(u.boxes(k).1).track.physical(1.5);
        u.drag(Hit::Field(k), track.right as i32, 1.5);
        assert_eq!(u.draft.clipboard_limit, 100);
        u.drag(Hit::Field(k), track.left as i32, 1.5);
        assert_eq!(u.draft.clipboard_limit, 10);
    }

    #[test]
    fn grid_breakpoints_match_specification() {
        assert_eq!(grid(639.).columns, 1);
        assert_eq!(grid(640.).columns, 2);
        assert_eq!(grid(959.).columns, 2);
        assert_eq!(grid(960.).columns, 3);
    }

    #[test]
    fn narrow_controls_stack_and_never_exceed_row_width() {
        for width in [112., 160., 240., 603., 683., 1200.] {
            let layout = row_layout(width, 160.);
            assert!(layout.control_width <= width);
            assert!(layout.stacked || layout.control_width >= 160.);
            assert_eq!(layout.height, if layout.stacked { 58. } else { 40. });
        }
    }

    #[test]
    fn painted_regions_and_pointer_targets_share_rounded_pixel_edges() {
        let mut u = Ui::new(Config::default());
        u.bounds = area(0., 0., 760., 500.);
        for scale in [1., 1.25, 1.5] {
            let check = |u: &Ui, id: Hit, r: Box2| {
                let b = r.physical(scale);
                for (x, y) in [(b.left, b.top), (b.right - 1., b.bottom - 1.)] {
                    assert_eq!(u.hit(x as i32, y as i32, scale), Some(id));
                }
            };

            u.page = Key::CardScale.row().page;
            u.scroll = 11.4;
            let (_, r) = u.boxes(Key::CardScale);
            let s = slider_rects(r);
            let track = s.track.physical(scale);
            for (x, expected) in [(track.left, 0.), (track.right, 1.)] {
                assert_eq!(s.fraction_at_pixel(x as i32, scale), expected);
                check(&u, Hit::Field(Key::CardScale), s.knob(expected, 5.5));
            }
            check(&u, Hit::Readout(Key::CardScale), s.readout);
            let seg = segments(Key::ThemeKey, u.boxes(Key::ThemeKey).1);
            check(&u, Hit::Segment(Key::ThemeKey, 1), seg[1]);

            u.page = Key::Snap.row().page;
            check(&u, Hit::Field(Key::Snap), switch_rect(u.boxes(Key::Snap).1));
            u.page = Key::Bg.row().page;
            let (_, r) = u.boxes(Key::Bg);
            let color = color_rects(r);
            check(&u, Hit::Swatch(Key::Bg), color.swatch);
            check(&u, Hit::Field(Key::Bg), u.edit_rect(Key::Bg));
            check(&u, Hit::ResetColor(Key::Bg), color.reset);
            u.open_color(Key::Bg);
            check(&u, Hit::Preset(5), preset_rect(u.boxes(Key::Bg).1, 5));
            u.popup_open = false;
            for i in 0..4 {
                let id = Hit::Button(i);
                check(&u, id, u.chrome(id));
            }
        }
    }

    #[test]
    fn scrolled_out_content_stays_in_tab_order_and_reveal_includes_its_popup() {
        let mut u = Ui::new(Config::default());
        u.bounds = area(0., 0., 640., 420.);
        u.page = Key::Accent.row().page;
        u.open_color(Key::Accent);
        let id = Hit::Preset(5);
        assert!(u.keyboard_targets().contains(&id));
        let probe = |u: &Ui, scale: f32| {
            let r = preset_rect(u.boxes(Key::Accent).1, 5).physical(scale);
            u.hit(r.left as i32, r.top as i32, scale)
        };
        for scale in [1., 1.25, 1.5] {
            u.scroll = 0.;
            // Partially clipped: the EDIT is visible, its popup swatches are not.
            let (_, r) = u.boxes(Key::Accent);
            let view = u.viewport();
            u.bounds.h += r.y + r.h - (view.y + view.h);
            assert_ne!(probe(&u, scale), Some(id));
            u.reveal(Key::Accent);
            assert_eq!(probe(&u, scale), Some(id));
        }
    }

    #[test]
    fn narrow_segments_wrap_without_changing_their_identifiers() {
        let field = area(0., 0., 135., 30.);
        let seg = segments(Key::FontKey, field);
        assert_eq!(seg.len(), Key::FontKey.segment_names().len());
        assert!(seg.last().is_some_and(|r| r.y > field.y));
        for (name, r) in Key::FontKey.segment_names().iter().zip(seg) {
            assert_eq!(r.w, segment_width(name));
            assert!(r.x >= field.x && r.x + r.w <= field.x + field.w);
        }
    }

    #[test]
    fn all_themes_and_docks_have_matching_wrapped_pointer_and_keyboard_targets() {
        use crate::config::{DockMode, Theme};
        let mut u = Ui::new(Config::default());
        u.bounds = area(0., 0., 640., 420.);
        for (key, count) in [(Key::ThemeKey, Theme::ALL.len()), (Key::Dock, DockMode::ALL.len())] {
            u.change_page(key.row().page);
            let parts = segments(key, u.boxes(key).1);
            assert_eq!(parts.len(), count);
            let keys = u.keyboard_targets();
            for (i, r) in parts.into_iter().enumerate() {
                let hit = Hit::Segment(key, i);
                assert!(keys.contains(&hit));
                for scale in [1., 1.25, 1.5] {
                    let p = r.physical(scale);
                    assert_eq!(u.hit(p.left as i32, p.top as i32, scale), Some(hit));
                }
            }
        }
    }

    #[test]
    fn every_control_stays_in_its_page_at_each_breakpoint() {
        for width in [560., 640., 760., 780., 816., 817., 860., 1136., 1137., 1600.] {
            let mut u = Ui::new(crate::config::Config::default());
            u.bounds.w = width;
            for page in 0..7 {
                for (row, label, field) in u.rows(page) {
                    assert!(field.x >= label.x && field.x + field.w <= width);
                    if matches!(row.kind, Segments) {
                        for part in segments(row.key, field) {
                            assert!(part.x + part.w <= field.x + field.w + 0.01);
                            assert!(part.y + part.h <= field.y + field.h + 0.01);
                        }
                    }
                }
            }
        }
    }
}
