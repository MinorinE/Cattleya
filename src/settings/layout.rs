//! Responsive logical layout primitives used by the settings window.
use super::{MIN_SETTINGS_HEIGHT, MIN_SETTINGS_WIDTH, SIZE};

// DIB and monitor caps may leave less than the minimum logical layout at
// native DPI. Use the same fitted scale for paint, hit testing and native EDIT.
pub(super) fn settings_scale(size: SIZE, dpi: u32) -> f32 {
    (dpi as f32 / 96.).min(size.cx as f32 / MIN_SETTINGS_WIDTH as f32)
        .min(size.cy as f32 / MIN_SETTINGS_HEIGHT as f32)
}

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
            let full = matches!(row.key, Key::NeteaseCdpPort | Key::EnableLyrics | Key::KaraokeLyrics | Key::EnableQuota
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
            // Older dock controls are still editable while dimmed, not the Strip switches.
            let soft_dim = row.page == Key::Dock.row().page && !matches!(k, Key::StripLyrics | Key::StripSpectrum);
            if !soft_dim && k.dim(&self.draft) {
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
    fn breakpoints_wrapping_and_hit_geometry_agree() {
        assert_eq!((grid(639.).columns, grid(640.).columns, grid(960.).columns), (1, 2, 3));
        let mut u = Ui::new(Config { settings_advanced: true, ..Default::default() });
        u.bounds = area(0., 0., 760., 500.);
        for page in 0..7 {
            for (row, label, field) in u.rows(page) {
                assert!(field.x >= label.x && field.x + field.w <= 760.);
                if matches!(row.kind, Segments) {
                    for part in segments(row.key, field) {
                        assert!(part.x + part.w <= field.x + field.w + 0.01);
                    }
                }
            }
        }
        u.page = Key::CardScale.row().page;
        let s = slider_rects(u.boxes(Key::CardScale).1);
        let b = s.readout.physical(1.5);
        assert_eq!(u.hit(b.left as i32, b.top as i32, 1.5), Some(Hit::Readout(Key::CardScale)));
        u.page = Key::Accent.row().page;
        u.open_color(Key::Accent);
        u.reveal(Key::Accent);
        let p = preset_rect(u.boxes(Key::Accent).1, 5).physical(1.25);
        assert_eq!(u.hit(p.left as i32, p.top as i32, 1.25), Some(Hit::Preset(5)));
    }

    #[test]
    fn fitted_settings_keep_quota_dock_and_footer_targets_distinct() {
        let mut u = Ui::new(Config {
            settings_advanced: true, enable_quota: true, ..Default::default()
        });
        for (dpi, w, h) in [(96, 760, 500), (480, 3840, 2160), (384, 1920, 1080)] {
            let size = crate::render::Dib::fit_size(SIZE { cx: w, cy: h }, MIN_SETTINGS_HEIGHT * dpi / 96);
            let scale = settings_scale(size, dpi as u32);
            u.bounds = area(0., 0., size.cx as f32 / scale, size.cy as f32 / scale);
            assert!(u.bounds.w >= 639.99 && u.bounds.h >= 419.99);
            if dpi == 96 { assert_eq!(scale, 1.); }
            for k in [Key::EnableQuota, Key::Dock] {
                u.change_page(k.row().page);
                u.reveal(k);
                let mut previous = Vec::<Box2>::new();
                for (hit, r) in u.targets() {
                    if !matches!(hit, Hit::Field(Key::EnableQuota) | Hit::QuotaOpen | Hit::QuotaRefresh
                        | Hit::Button(_) | Hit::Status | Hit::Segment(Key::Dock, _)) { continue; }
                    assert!(r.w > 0. && r.h > 0. && r.x >= 0. && r.x + r.w <= u.bounds.w);
                    let px = r.physical(scale);
                    assert_eq!(u.hit(((px.left + px.right) / 2.) as i32,
                        ((px.top + px.bottom) / 2.) as i32, scale), Some(hit));
                    assert!(previous.iter().all(|a| a.x + a.w <= r.x || r.x + r.w <= a.x
                        || a.y + a.h <= r.y || r.y + r.h <= a.y));
                    previous.push(r);
                }
                assert_eq!(previous.len(), 5 + if k == Key::Dock { k.segment_names().len() } else { 3 });
            }
        }
    }

    #[test]
    fn disabled_strip_switches_and_spectrum_choices_have_no_input_targets() {
        let mut u = Ui::new(Config::default());
        u.change_page(Key::Dock.row().page);
        let has = |u: &Ui, key| u.keyboard_targets().contains(&Hit::Field(key));
        assert!(!has(&u, Key::StripLyrics) && !has(&u, Key::StripSpectrum));
        u.draft.dock_mode = crate::config::DockMode::Strip;
        assert!(!has(&u, Key::StripLyrics) && has(&u, Key::StripSpectrum));
        u.draft.enable_lyrics = true;
        assert!(has(&u, Key::StripLyrics));
        u.change_page(Key::SpectrumLook.row().page);
        let choice = Hit::Segment(Key::SpectrumLook, 3);
        assert!(u.keyboard_targets().contains(&choice));
        u.draft.spectrum_enabled = false;
        assert!(!u.keyboard_targets().contains(&choice));
    }

    #[test]
    fn gated_controls_only_accept_input_when_enabled_or_saved() {
        let mut u = Ui::new(Config::default());
        u.change_page(Key::EnableQuota.row().page);
        u.set(Key::EnableQuota, "true".into());
        assert!(!u.keyboard_targets().contains(&Hit::QuotaRefresh));
        u.mark_saved(u.draft.clone());
        assert!(u.keyboard_targets().contains(&Hit::QuotaRefresh));
        assert!(!u.keyboard_targets().contains(&Hit::Field(Key::ClipboardLimit)));
        u.set(Key::EnableClipboard, "true".into());
        assert!(u.keyboard_targets().contains(&Hit::Field(Key::ClipboardLimit)));
    }
}
