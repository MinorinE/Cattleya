//! Responsive logical layout primitives used by the settings window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Grid {
    pub(super) columns: usize,
    pub(super) gap: f32,
    pub(super) cell_width: f32,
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
    Grid {
        columns,
        gap,
        cell_width: (content_width - gap * (columns - 1) as f32) / columns as f32,
    }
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

pub(super) fn wrap_segments(widths: &[f32], available: f32, gap: f32) -> Vec<Vec<usize>> {
    let mut lines = Vec::new();
    let mut line = Vec::new();
    let mut used = 0.0;
    for (index, item_width) in widths.iter().copied().enumerate() {
        let next = if line.is_empty() {
            item_width
        } else {
            used + gap + item_width
        };
        if !line.is_empty() && next > available {
            lines.push(std::mem::take(&mut line));
            used = item_width;
            line.push(index);
        } else {
            line.push(index);
            used = next;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn segments_wrap_instead_of_overflowing() {
        let lines = wrap_segments(&[90., 80., 75., 70.], 180., 14.);
        assert_eq!(lines, vec![vec![0], vec![1, 2], vec![3]]);
        for line in lines {
            assert!(line.iter().map(|i| [90., 80., 75., 70.][*i]).sum::<f32>() <= 180.);
        }
    }
}

use super::{
    area, Box2, Hit, Key, Kind::*, Row, Ui, FOOTER_HEIGHT, ROWS, SIDEBAR_WIDTH, TITLE_HEIGHT,
};

pub(super) fn segments(key: Key, field: Box2) -> Vec<Box2> {
    let widths: Vec<_> = key
        .segment_names()
        .iter()
        .map(|s| {
            s.chars()
                .map(|ch| if ch.is_ascii() { 7. } else { 13. })
                .sum::<f32>()
                .max(30.)
                .min(field.w)
        })
        .collect();
    let mut boxes = Vec::with_capacity(widths.len());
    for (line, indices) in wrap_segments(&widths, field.w, 14.).iter().enumerate() {
        let mut x = field.x;
        for &i in indices {
            boxes.push(area(x, field.y + line as f32 * 38., widths[i], 30.));
            x += widths[i] + 14.;
        }
    }
    boxes
}
impl Ui {
    pub(super) fn well(&self) -> Box2 {
        area(
            SIDEBAR_WIDTH + 13.,
            TITLE_HEIGHT + 8.,
            self.bounds.w - SIDEBAR_WIDTH - 25.,
            self.stage_h,
        )
    }
    pub(super) fn viewport(&self) -> Box2 {
        let well = self.well();
        let y = well.y + well.h + 12.;
        area(
            SIDEBAR_WIDTH + 1.,
            y,
            self.bounds.w - SIDEBAR_WIDTH - 1.,
            self.bounds.h - FOOTER_HEIGHT - y,
        )
    }
    pub(super) fn rows(&self, page: usize) -> Vec<(Row, Box2, Box2)> {
        let view = self.viewport();
        let pad = (view.w * 0.04).clamp(24., 40.);
        let g = grid(view.w);
        let inner = view.w - 2. * pad;
        let cell = (inner - g.gap * (g.columns - 1) as f32) / g.columns as f32;
        let mut y = view.y + 34. - self.scroll;
        let mut column = 0;
        let mut tallest = 0_f32;
        let mut rows = Vec::new();
        for &row in ROWS.iter().filter(|row| row.page == page) {
            let full = !matches!(row.kind, Switch | Number);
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
                Segments => {
                    segments(row.key, area(0., 0., inner, 30.))
                        .iter()
                        .map(|r| r.w + 14.)
                        .sum::<f32>()
                        - 14.
                }
                Switch => 32.,
            };
            let metrics = row_layout(width, min);
            let x = view.x + pad + column as f32 * (cell + g.gap);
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
            tallest = tallest.max((field.y + field.h - y + 4.).max(metrics.height));
            if self.popup_open && self.popup == Some(row.key) {
                tallest += 24.;
            }
            if row.key == super::Alpha && self.draft.bg_alpha == 0 {
                tallest += 24.;
            }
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
        let (_, r) = self.boxes(k);
        match k.row().kind {
            Color => area(r.x + 32., r.y, 96., 30.),
            Slider(..) => area(r.x + r.w - 84., r.y, 84., 30.),
            _ => r,
        }
    }
    pub(super) fn scroll_limit(&self) -> f32 {
        let v = self.viewport();
        self.rows(self.page)
            .iter()
            .map(|(_, _, f)| f.y + f.h + self.scroll + 12. - v.y - v.h)
            .fold(0., f32::max)
    }
    pub(super) fn reveal(&mut self, k: Key) {
        let (l, f) = self.boxes(k);
        let v = self.viewport();
        let delta = if l.y < v.y {
            l.y - v.y
        } else {
            (f.y + f.h - v.y - v.h).max(0.)
        };
        self.scroll = (self.scroll + delta).clamp(0., self.scroll_limit());
        self.scroll_goal = self.scroll;
    }
    pub(super) fn chrome(&self, hit: Hit) -> Box2 {
        let w = self.bounds.w;
        let y = self.bounds.h - FOOTER_HEIGHT + 12.;
        let well = self.well();
        match hit {
            Hit::Close => area(w - 40., 8., 28., 28.),
            Hit::Advanced => area(w - 168., 8., 120., 28.),
            Hit::Nav(i) => area(
                12.,
                56. + 36. * i as f32 + if i >= 3 { 16. } else { 0. },
                152.,
                32.,
            ),
            Hit::Stage(i) => area(well.x + 12. + 52. * i as f32, well.y + 3., 50., 28.),
            Hit::PreviewCollapse => area(well.x + well.w - 76., well.y + 3., 68., 28.),
            Hit::Button(0) => area(16., y, 166., 32.),
            Hit::Button(1) => area(w - 174., y, 52., 32.),
            Hit::Button(2) => area(w - 102., y, 78., 32.),
            Hit::Button(3) => area(w - 246., y, 52., 32.),
            Hit::Status => area(192., y, w - 454., 32.),
            _ => Box2::default(),
        }
    }
}

#[cfg(test)]
mod page_layout_tests {
    use super::*;
    #[test]
    fn every_control_stays_in_its_page_at_each_breakpoint() {
        for width in [780., 816., 817., 860., 1136., 1137., 1600.] {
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
