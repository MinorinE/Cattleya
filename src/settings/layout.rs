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
    area, Box2, Hit, Key, Kind::*, Motion, Row, Ui, FOOTER_HEIGHT, MAIL_PAGE, PAGES, QUOTA_PAGE,
    ROWS, SIDEBAR_WIDTH, TITLE_HEIGHT,
};

const SEGMENT_GAP: f32 = 14.;
const CARD_PAD_TOP: f32 = 7.;
const GROUP_HEADER_H: f32 = 18.;
const ROW_GAP: f32 = 4.;
const CARD_PAD_BOTTOM: f32 = 8.;
const GROUP_GAP: f32 = 10.;

const PAGE_GROUPS: [&[&str]; 7] = [
    &["主题与样式", "透明度与细节"],                                  // 0: 外观
    &["停靠形态", "Mini 贴边", "灵动岛", "吸附与极简条"],               // 1: 停靠
    &["常用与显示", "功能模块", "通知提醒", "同步歌词", "全局快捷键"],   // 2: 交互
    &["画布尺寸", "自定义配色"],                                       // 3: 画布
    &["字体", "字号"],                                                 // 4: 文字
    &["窗口坐标", "灵动岛偏移与吸附"],                                 // 5: 位置
    &["播放器匹配", "网易云音乐进度"],                                 // 6: 播放源
];

fn row_group_index(key: Key) -> usize {
    use Key::*;
    match key {
        // Page 0: 外观
        ThemeKey | Style | Transition | FontKey => 0,
        CardScale | Radius | Alpha | Material => 1,
        // Page 1: 停靠
        Dock => 0,
        Mini | MiniScale => 1,
        IslandScale | IslandWidth => 2,
        Snap | StripLyrics | StripSpectrum => 3,
        // Page 2: 交互
        Peek | DurationSec | Spectrum | Progress | Autostart | AlwaysOnTop
        | HideOnFullscreen | Through | Fps | ResetToMusic | SpectrumLook => 0,
        EnableTodo | EnableClipboard | ClipboardWinV | ClipboardLimit
        | EnableQuota | EnableShelf | EnableMail | MailNotifications => 1,
        EnableNotifications | NotificationsWpnDb | NotificationsShowBody => 2,
        EnableLyrics | LyricsInIsland | LyricsTranslation | KaraokeLyrics => 3,
        HotkeyToggle | HotkeyPlayPause | HotkeyTodo | HotkeyClipboard => 4,
        // Page 3: 画布
        Width | Height => 0,
        Bg | TitleColor | ArtistColor | Accent => 1,
        // Page 4: 文字
        Family | CjkFamily => 0,
        TitleSize | ArtistSize => 1,
        // Page 5: 位置
        X | Y => 0,
        OffsetX | OffsetY | Distance => 1,
        // Page 6: 播放源
        App | Fallback | FavoriteHotkey => 0,
        NeteaseLogProgress | NeteaseCdpPort => 1,
    }
}

#[derive(Clone)]
pub(super) struct RowBox {
    pub(super) row: Row,
    pub(super) label: Box2,
    pub(super) field: Box2,
    pub(super) switch_hit: Option<Box2>,
    pub(super) bottom: f32,
    pub(super) divider_y: Option<f32>,
}

#[derive(Clone)]
pub(super) struct GroupLayout {
    pub(super) title: &'static str,
    pub(super) card: Box2,
    pub(super) header: Box2,
    pub(super) header_rule_y: f32,
    pub(super) rows: Vec<RowBox>,
}

#[derive(Clone)]
pub(super) struct PageLayout {
    pub(super) heading: Box2,
    pub(super) groups: Vec<GroupLayout>,
    pub(super) bottom: f32,
}

impl PageLayout {
    pub(super) fn translate_y(&mut self, dy: f32) {
        if dy == 0. {
            return;
        }
        self.heading.y += dy;
        self.bottom += dy;
        for group in &mut self.groups {
            group.card.y += dy;
            group.header.y += dy;
            group.header_rule_y += dy;
            for row in &mut group.rows {
                row.label.y += dy;
                row.field.y += dy;
                if let Some(hit) = &mut row.switch_hit {
                    hit.y += dy;
                }
                row.bottom += dy;
                if let Some(divider_y) = &mut row.divider_y {
                    *divider_y += dy;
                }
            }
        }
    }
}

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

pub(super) fn switch_hit_rect(row_band: Box2, pill: Box2, exclude_right: Option<f32>) -> Box2 {
    let min_left = exclude_right.map_or(row_band.x, |edge| (edge + 8.).min(pill.x));
    let x = min_left.max(row_band.x);
    let right = (row_band.x + row_band.w).max(pill.x + pill.w);
    area(x, row_band.y, (right - x).max(pill.w), row_band.h.max(pill.h))
}

pub(super) fn quota_actions(r: Box2) -> [(Hit, Box2); 2] {
    [
        (Hit::QuotaOpen, area(r.x, r.y, 110., r.h)),
        (Hit::QuotaRefresh, area(r.x + 118., r.y, 82., r.h)),
    ]
}

pub(super) fn mail_action(r: Box2) -> Box2 {
    area(r.x, r.y, 110., r.h)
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
        area(view.x + pad, view.y + 10. - self.scroll, view.w - 2. * pad, 26.)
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

    pub(super) fn page_layout(&self, page: usize) -> PageLayout {
        let view = self.viewport();
        let heading = self.page_heading();
        let Some(&group_titles) = PAGE_GROUPS.get(page) else {
            return PageLayout {
                heading,
                groups: Vec::new(),
                bottom: heading.y + heading.h,
            };
        };
        let g = grid(view.w);
        let inner = heading.w;
        let cell = (inner - g.gap * (g.columns - 1) as f32) / g.columns as f32;
        let mut cursor_y = heading.y + heading.h + 8.;
        let mut page_bottom = heading.y + heading.h;
        let mut groups = Vec::with_capacity(group_titles.len());
        for (group_idx, &title) in group_titles.iter().enumerate() {
            let items = ROWS
                .iter()
                .copied()
                .filter(|r| r.page == page && row_group_index(r.key) == group_idx);
            let card_top = cursor_y;
            let header = area(heading.x, card_top + CARD_PAD_TOP, heading.w, GROUP_HEADER_H);
            let header_rule_y = header.y + header.h + 4.;
            let rows_top = header_rule_y + 4.;
            let mut y = rows_top;
            let mut column = 0usize;
            let mut tallest = 0_f32;
            let mut band_index = 0usize;
            let mut group_rows = Vec::new();
            for row in items {
                let full = matches!(
                    row.key,
                    Key::ClipboardWinV
                        | Key::NeteaseCdpPort
                        | Key::EnableLyrics
                        | Key::KaraokeLyrics
                        | Key::EnableQuota
                        | Key::EnableMail
                        | Key::MailNotifications
                        | Key::EnableNotifications
                        | Key::NotificationsWpnDb
                        | Key::NotificationsShowBody
                ) || !matches!(row.kind, Switch | Number);
                if full && column > 0 {
                    y += tallest + ROW_GAP;
                    column = 0;
                    tallest = 0.;
                    band_index += 1;
                }
                let width = if full { inner } else { cell };
                let min = match row.kind {
                    Slider(..) => 248.,
                    Color => 180.,
                    Text => 120.,
                    Number => 88.,
                    Segments => {
                        row.key
                            .segment_names()
                            .iter()
                            .map(|name| segment_width(name) + SEGMENT_GAP)
                            .sum::<f32>()
                            - SEGMENT_GAP
                    }
                    Switch if row.key == Key::EnableQuota => 244.,
                    Switch if row.key == Key::EnableMail => 150.,
                    Switch => 32.,
                };
                let mut metrics = row_layout(width, min);
                if matches!(
                    row.key,
                    Key::NeteaseCdpPort | Key::NotificationsWpnDb | Key::MailNotifications
                ) {
                    metrics.label_width = 208.;
                    metrics.stacked = width < metrics.label_width + min;
                    metrics.control_width = if metrics.stacked {
                        width
                    } else {
                        width - metrics.label_width
                    };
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
                let divider_y = (band_index > 0 && column == 0).then_some(y - ROW_GAP * 0.5);
                let bottom = self.row_bottom(row.key, field).max(label.y + label.h);
                let switch_hit = matches!(row.kind, Switch).then(|| {
                    let pill = switch_rect(field);
                    let exclude_right = match row.key {
                        Key::EnableQuota => {
                            let b = quota_actions(field)[1].1;
                            Some(b.x + b.w)
                        }
                        Key::EnableMail => {
                            let b = mail_action(field);
                            Some(b.x + b.w)
                        }
                        _ => None,
                    };
                    let row_band = if exclude_right.is_some() {
                        area(field.x, field.y - 4., field.w, field.h + 8.)
                    } else if metrics.stacked {
                        area(label.x, label.y, field.w, field.y + field.h - label.y)
                    } else {
                        area(label.x, label.y, (field.x + field.w) - label.x, label.h)
                    };
                    switch_hit_rect(row_band, pill, exclude_right)
                });
                tallest = tallest.max((bottom - y).max(metrics.height));
                group_rows.push(RowBox {
                    row,
                    label,
                    field,
                    switch_hit,
                    bottom,
                    divider_y,
                });
                column += 1;
                if full || column == g.columns {
                    y += tallest + ROW_GAP;
                    column = 0;
                    tallest = 0.;
                    band_index += 1;
                }
            }
            if group_rows.is_empty() {
                continue;
            }
            let rows_bottom = group_rows.iter().map(|r| r.bottom).fold(rows_top, f32::max);
            let card_bottom = rows_bottom + CARD_PAD_BOTTOM;
            let card = area(
                heading.x - 12.,
                card_top,
                heading.w + 24.,
                card_bottom - card_top,
            );
            groups.push(GroupLayout {
                title,
                card,
                header,
                header_rule_y,
                rows: group_rows,
            });
            page_bottom = card_bottom;
            cursor_y = card_bottom + GROUP_GAP;
        }
        PageLayout {
            heading,
            groups,
            bottom: page_bottom,
        }
    }

    pub(super) fn rows(&self, page: usize) -> impl Iterator<Item = (Row, Box2, Box2)> {
        self.page_layout(page)
            .groups
            .into_iter()
            .flat_map(|g| g.rows.into_iter().map(|r| (r.row, r.label, r.field)))
    }
    pub(super) fn boxes(&self, k: Key) -> (Box2, Box2) {
        self.rows(k.row().page)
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

    fn scroll_limit_for(&self, content_bottom: f32) -> f32 {
        let v = self.viewport();
        (content_bottom + self.scroll + 14. - v.y - v.h).max(0.)
    }

    pub(super) fn scroll_limit(&self) -> f32 {
        let bottom = if self.page == QUOTA_PAGE {
            self.quota_layout().bottom
        } else if self.page == MAIL_PAGE {
            self.mail_layout().bottom
        } else {
            self.page_layout(self.page).bottom
        };
        self.scroll_limit_for(bottom)
    }

    pub(super) fn advance_scroll(&mut self) -> (f32, Option<PageLayout>) {
        let prev_scroll = self.scroll;
        let mut page_layout = (self.page < QUOTA_PAGE).then(|| self.page_layout(self.page));
        let limit = match &page_layout {
            Some(layout) => self.scroll_limit_for(layout.bottom),
            None => self.scroll_limit(),
        };
        self.scroll_goal = self.scroll_goal.clamp(0., limit);
        self.scroll = self
            .anim(Motion::Scroll, self.scroll_goal, 55., self.scroll)
            .clamp(0., limit);
        if let Some(layout) = &mut page_layout {
            layout.translate_y(prev_scroll - self.scroll);
        }
        (limit, page_layout)
    }

    pub(super) fn reveal_span(&mut self, top: f32, bottom: f32, pad: f32) -> f32 {
        let v = self.viewport();
        let previous = self.scroll;
        let max_pad = ((v.h - (bottom - top)).max(0.) * 0.5).min(pad);
        let delta = if top < v.y + max_pad {
            top - (v.y + max_pad)
        } else if bottom > v.y + v.h - max_pad {
            bottom - (v.y + v.h - max_pad)
        } else {
            0.
        };
        self.scroll = (previous + delta).clamp(0., self.scroll_limit());
        self.scroll_goal = self.scroll;
        self.springs.remove(&Motion::Scroll);
        previous - self.scroll
    }

    pub(super) fn reveal(&mut self, k: Key) {
        let layout = self.page_layout(k.row().page);
        let v = self.viewport();
        for group in layout.groups {
            if let Some((idx, row_box)) = group.rows.iter().enumerate().find(|(_, r)| r.row.key == k)
            {
                let mut top = row_box.label.y;
                let mut bottom = row_box.bottom;
                if idx == 0 && bottom - group.card.y + 16. <= v.h {
                    top = group.card.y;
                }
                if idx + 1 == group.rows.len()
                    && (group.card.y + group.card.h) - top + 16. <= v.h
                {
                    bottom = group.card.y + group.card.h;
                }
                self.reveal_span(top, bottom, 8.);
                return;
            }
        }
    }

    pub(super) fn chrome(&self, hit: Hit) -> Box2 {
        let w = self.bounds.w;
        let y = self.bounds.h - FOOTER_HEIGHT + 12.;
        match hit {
            Hit::Close => area(w - 40., 8., 28., 28.),
            Hit::Advanced => area(w - 168., 8., 120., 28.),
            Hit::Nav(QUOTA_PAGE) if !self.draft.settings_advanced => area(12., 206., 152., 32.),
            Hit::Nav(MAIL_PAGE) if !self.draft.settings_advanced => area(
                12.,
                if self.base.enable_quota { 242. } else { 206. },
                152.,
                32.,
            ),
            Hit::Nav(i) if i >= 3 => {
                let start_y = 56. + 36. * 3. + 16.;
                let footer_y = self.bounds.h - FOOTER_HEIGHT;
                let avail = (footer_y - 8. - start_y).max(160.);
                let adv_count = (PAGES.len() - 3) as f32;
                let step = (avail / adv_count).min(36.);
                let h = (step - 4.).clamp(24., 32.);
                area(12., start_y + step * (i - 3) as f32, 152., h)
            }
            Hit::Nav(i) => area(12., 56. + 36. * i as f32, 152., 32.),
            Hit::Button(0) => area(16., y, 166., 32.),
            Hit::Button(1) => area(w - 174., y, 64., 32.),
            Hit::Button(2) => area(w - 102., y, 82., 32.),
            Hit::Button(3) => area(w - 246., y, 64., 32.),
            Hit::Status => area(192., y, (w - 448.).max(0.), 32.),
            _ => Box2::default(),
        }
    }

    // Flat tab order, regenerated from the current page; clipping is a pointer
    // concern and deliberately does not remove off-screen keyboard targets.
    pub(super) fn targets(&self) -> Vec<(Hit, Box2)> {
        let mut out = Vec::new();
        let mut popup_field = None;
        for id in (0..PAGES.len())
            .filter(|&i| self.page_visible(i))
            .map(Hit::Nav)
            .chain([Hit::Advanced, Hit::Close])
        {
            out.push((id, self.chrome(id)));
        }
        if self.page == QUOTA_PAGE {
            out.extend(self.quota_layout().targets);
            return out;
        }
        if self.page == MAIL_PAGE {
            out.extend(self.mail_layout().targets);
            return out;
        }
        for group in self.page_layout(self.page).groups {
            for row_box in group.rows {
                let row = row_box.row;
                let r = row_box.field;
                let k = row.key;
                if self.popup_open && self.popup == Some(k) {
                    popup_field = Some(r);
                }
                // Older dock controls are still editable while dimmed, not the Strip switches.
                let soft_dim = row.page == Key::Dock.row().page
                    && !matches!(k, Key::StripLyrics | Key::StripSpectrum);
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
                        segments(k, r)
                            .into_iter()
                            .enumerate()
                            .map(|(i, b)| (Hit::Segment(k, i), b)),
                    ),
                    Slider(..) => {
                        let s = slider_rects(r);
                        out.extend([(Hit::Field(k), s.band), (Hit::Readout(k), s.readout)]);
                    }
                    Switch => {
                        out.push((
                            Hit::Field(k),
                            row_box.switch_hit.unwrap_or_else(|| switch_rect(r)),
                        ));
                        if k == Key::EnableQuota && self.quota_actions_enabled() {
                            out.extend(quota_actions(r));
                        } else if k == Key::EnableMail && self.mail_actions_enabled() {
                            out.push((Hit::MailOpen, mail_action(r)));
                        }
                    }
                    Text | Number => out.push((Hit::Field(k), r)),
                }
            }
        }
        for id in [
            Hit::Button(0),
            Hit::Status,
            Hit::Button(3),
            Hit::Button(1),
            Hit::Button(2),
        ] {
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
                        Hit::Swatch(_) | Hit::ResetColor(_) | Hit::Preset(_) | Hit::QuotaOpen | Hit::QuotaRefresh | Hit::MailOpen
                );
                let in_body = matches!(id, Hit::Quota(a) if !a.footer())
                    || matches!(id, Hit::Mail(a) if !a.footer());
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
    use crate::settings::{MailAction, QuotaAction};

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
        assert!(!u.keyboard_targets().contains(&Hit::Field(Key::ClipboardWinV)));
        u.set(Key::EnableClipboard, "true".into());
        assert!(u.keyboard_targets().contains(&Hit::Field(Key::ClipboardWinV)));
        assert!(u.keyboard_targets().contains(&Hit::Field(Key::ClipboardLimit)));
        assert!(!u.keyboard_targets().contains(&Hit::MailOpen));
        assert!(!u.keyboard_targets().contains(&Hit::Field(Key::MailNotifications)));
        u.set(Key::EnableMail, "true".into());
        assert!(!u.keyboard_targets().contains(&Hit::MailOpen));
        assert!(u.keyboard_targets().contains(&Hit::Field(Key::MailNotifications)));
        u.mark_saved(u.draft.clone());
        assert!(u.keyboard_targets().contains(&Hit::MailOpen));
    }

    #[test]
    fn grouped_layout_preserves_schema_coverage_order_and_card_separation() {
        let mut u = Ui::new(Config { settings_advanced: true, ..Default::default() });
        u.bounds = area(0., 0., 817., 500.);
        let mut seen = Vec::new();
        for page in 0..7 {
            let layout = u.page_layout(page);
            assert!(!layout.groups.is_empty(), "page {page} should have groups");
            let mut prev_card_bottom = layout.heading.y + layout.heading.h;
            let mut page_keys = Vec::new();
            for group in &layout.groups {
                assert!(
                    group.card.y > prev_card_bottom,
                    "page {page} group '{}' overlaps previous card",
                    group.title
                );
                assert!(
                    group.header_rule_y > group.header.y + group.header.h,
                    "page {page} group '{}' header rule overlaps title",
                    group.title
                );
                let mut prev_order = None;
                for rb in &group.rows {
                    assert_eq!(rb.row.page, page);
                    let order = rb.row.key as usize;
                    if let Some(prev) = prev_order {
                        assert!(
                            order > prev,
                            "page {page} group '{}' broke ROWS order ({prev} -> {order})",
                            group.title
                        );
                    }
                    prev_order = Some(order);
                    assert!(rb.label.y >= group.header_rule_y);
                    assert!(rb.label.x >= group.card.x);
                    assert!(rb.field.x + rb.field.w <= group.card.x + group.card.w + 0.01);
                    assert!(rb.bottom <= group.card.y + group.card.h + 0.01);
                    seen.push(rb.row.key);
                    page_keys.push(order);
                }
                prev_card_bottom = group.card.y + group.card.h;
            }
            if page != 2 {
                assert!(
                    page_keys.windows(2).all(|w| w[0] < w[1]),
                    "page {page} broke page-wide ROWS order"
                );
            }
        }
        assert_eq!(seen.len(), ROWS.len());
        let unique: std::collections::HashSet<_> = seen.into_iter().collect();
        assert_eq!(unique.len(), ROWS.len());
    }

    #[test]
    fn dynamic_height_grows_card_and_scroll_for_color_popup_and_field_notes() {
        let mut u = Ui::new(Config { settings_advanced: true, ..Default::default() });
        u.bounds = area(0., 0., 760., 420.);
        u.change_page(Key::Accent.row().page);
        let before = u.page_layout(u.page);
        let before_bottom = before.bottom + u.scroll;
        let before_scroll = u.scroll_limit();
        let before_card_h = before.groups.last().unwrap().card.h;
        u.open_color(Key::Accent);
        let after = u.page_layout(u.page);
        let last_card = after.groups.last().unwrap().card;
        assert!(last_card.h > before_card_h);
        assert!(after.bottom + u.scroll > before_bottom);
        assert!(u.scroll_limit() > before_scroll);
        u.reveal(Key::Accent);
        let accent_field = u.boxes(Key::Accent).1;
        let card = u.page_layout(u.page).groups.last().unwrap().card;
        for i in 0..u.tokens().len() {
            let p = preset_rect(accent_field, i);
            assert!(p.y + p.h <= card.y + card.h + 0.01);
        }
        for scale in [1., 1.25, 1.5, 2.] {
            let p = preset_rect(accent_field, 5).physical(scale);
            let x = ((p.left + p.right) / 2.) as i32;
            let y = ((p.top + p.bottom) / 2.) as i32;
            assert_eq!(u.hit(x, y, scale), Some(Hit::Preset(5)));
        }

        u.popup_open = false;
        u.change_page(Key::Alpha.row().page);
        let base_layout = u.page_layout(u.page);
        let base_h = base_layout.groups[1].card.h;
        let base_mat_y = u.boxes(Key::Material).1.y;
        u.set(Key::Alpha, "0".into());
        let note_layout = u.page_layout(u.page);
        assert!(note_layout.groups[1].card.h > base_h);
        assert!(u.boxes(Key::Material).1.y > base_mat_y);
        assert!(u.row_bottom(Key::Alpha, u.boxes(Key::Alpha).1) <= u.boxes(Key::Material).0.y);
    }

    #[test]
    fn breakpoints_min_width_and_scroll_bottom_reach_last_row_on_every_page() {
        let mut u = Ui::new(Config {
            settings_advanced: true,
            enable_lyrics: true,
            enable_clipboard: true,
            enable_notifications: true,
            enable_quota: true,
            enable_mail: true,
            dock_mode: crate::config::DockMode::Strip,
            ..Default::default()
        });
        u.base = u.draft.clone();
        for width in [640., 760., 817., 960., 1140.] {
            u.bounds = area(0., 0., width, 420.);
            let view = u.viewport();
            for page in 0..7 {
                u.change_page(page);
                let layout = u.page_layout(page);
                for group in &layout.groups {
                    assert!(group.card.x >= view.x && group.card.x + group.card.w <= view.x + view.w + 0.01);
                    for rb in &group.rows {
                        assert!(rb.field.x + rb.field.w <= view.x + view.w + 0.01);
                    }
                }
                let limit = u.scroll_limit();
                u.scroll = limit;
                u.scroll_goal = limit;
                let scrolled = u.page_layout(page);
                let last_card = scrolled.groups.last().unwrap().card;
                assert!(
                    last_card.y + last_card.h <= view.y + view.h + 0.01,
                    "page {page} width {width} cannot scroll last card into view"
                );
                let last_row = scrolled.groups.last().unwrap().rows.last().unwrap();
                let last_key = last_row.row.key;
                u.reveal(last_key);
                let (target_id, target_rect) = u
                    .targets()
                    .into_iter()
                    .find(|(id, _)| match id {
                        Hit::Field(k) | Hit::Segment(k, 0) | Hit::Swatch(k) => *k == last_key,
                        _ => false,
                    })
                    .expect("last row target present");
                for scale in [1., 1.25, 1.5, 2.] {
                    let b = target_rect.physical(scale);
                    let x = ((b.left + b.right) / 2.) as i32;
                    let y = ((b.top + b.bottom) / 2.) as i32;
                    assert_eq!(u.hit(x, y, scale), Some(target_id));
                }
            }
        }
    }

    #[test]
    fn switch_hit_area_expands_within_column_and_never_overlaps_auxiliary_buttons() {
        let mut u = Ui::new(Config { settings_advanced: true, ..Default::default() });
        u.change_page(Key::Spectrum.row().page);
        for width in [817., 1140.] {
            u.bounds = area(0., 0., width, 500.);
            u.reveal(Key::Spectrum);
            let (spec_label, spec_field) = u.boxes(Key::Spectrum);
            let spec_pill = switch_rect(spec_field);
            for scale in [1., 1.25, 1.5, 2.] {
                let lb = spec_label.physical(scale);
                assert_eq!(
                    u.hit((lb.left + 8.) as i32, ((lb.top + lb.bottom) / 2.) as i32, scale),
                    Some(Hit::Field(Key::Spectrum))
                );
                let pb = spec_pill.physical(scale);
                assert_eq!(
                    u.hit(((pb.left + pb.right) / 2.) as i32, ((pb.top + pb.bottom) / 2.) as i32, scale),
                    Some(Hit::Field(Key::Spectrum))
                );
                let outside_x = ((spec_field.x + spec_field.w + 8.) * scale) as i32;
                assert_ne!(
                    u.hit(outside_x, ((pb.top + pb.bottom) / 2.) as i32, scale),
                    Some(Hit::Field(Key::Spectrum))
                );
            }
        }

        u.bounds = area(0., 0., 817., 500.);
        for enabled in [false, true] {
            u.draft.enable_quota = enabled;
            u.base.enable_quota = enabled;
            u.draft.enable_mail = enabled;
            u.base.enable_mail = enabled;

            u.reveal(Key::EnableQuota);
            let q_field = u.boxes(Key::EnableQuota).1;
            let [(_, q_open), (_, q_refresh)] = quota_actions(q_field);
            for aux in [q_open, q_refresh] {
                let b = aux.physical(1.25);
                let hit = u.hit(((b.left + b.right) / 2.) as i32, ((b.top + b.bottom) / 2.) as i32, 1.25);
                assert_ne!(hit, Some(Hit::Field(Key::EnableQuota)));
            }
            let q_pill = switch_rect(q_field);
            let q_mid = area(q_refresh.x + q_refresh.w + 10., q_pill.y, 12., q_pill.h).physical(1.25);
            assert_eq!(
                u.hit(((q_mid.left + q_mid.right) / 2.) as i32, ((q_mid.top + q_mid.bottom) / 2.) as i32, 1.25),
                Some(Hit::Field(Key::EnableQuota))
            );

            u.reveal(Key::EnableMail);
            let m_field = u.boxes(Key::EnableMail).1;
            let m_open = mail_action(m_field);
            let mb = m_open.physical(1.5);
            assert_ne!(
                u.hit(((mb.left + mb.right) / 2.) as i32, ((mb.top + mb.bottom) / 2.) as i32, 1.5),
                Some(Hit::Field(Key::EnableMail))
            );
            let m_pill = switch_rect(m_field);
            let m_mid = area(m_open.x + m_open.w + 10., m_pill.y, 12., m_pill.h).physical(1.5);
            assert_eq!(
                u.hit(((m_mid.left + m_mid.right) / 2.) as i32, ((m_mid.top + m_mid.bottom) / 2.) as i32, 1.5),
                Some(Hit::Field(Key::EnableMail))
            );
        }

        u.change_page(QUOTA_PAGE);
        let q_row = u.reveal_quota(QuotaAction::Enable(0)).unwrap();
        let q_left = area(q_row.x + 8., q_row.y + 8., 40., 16.).physical(1.25);
        assert_eq!(
            u.hit(((q_left.left + q_left.right) / 2.) as i32, ((q_left.top + q_left.bottom) / 2.) as i32, 1.25),
            Some(Hit::Quota(QuotaAction::Enable(0)))
        );

        u.change_page(MAIL_PAGE);
        let m_row = u.reveal_mail(MailAction::ToggleLive).unwrap();
        let m_left = area(m_row.x + 8., m_row.y + 8., 40., 16.).physical(1.5);
        assert_eq!(
            u.hit(((m_left.left + m_left.right) / 2.) as i32, ((m_left.top + m_left.bottom) / 2.) as i32, 1.5),
            Some(Hit::Mail(MailAction::ToggleLive))
        );
    }

    #[test]
    fn reveal_cancels_scroll_spring_and_aligns_edit_rects_in_viewport() {
        let mut u = Ui::new(Config {
            settings_advanced: true,
            enable_quota: true,
            enable_mail: true,
            ..Default::default()
        });
        u.base = u.draft.clone();
        u.bounds = area(0., 0., 640., 420.);
        let view = u.viewport();
        for page in 0..7 {
            u.change_page(page);
            for row in ROWS.iter().filter(|r| r.page == page && matches!(r.kind, Text | Number | Color | Slider(..))) {
                u.anim(Motion::Scroll, 300., 55., 0.);
                assert!(u.springs.contains_key(&Motion::Scroll));
                u.reveal(row.key);
                assert!(!u.springs.contains_key(&Motion::Scroll));
                assert_eq!(u.scroll, u.scroll_goal);
                let er = u.edit_rect(row.key);
                assert!(er.y >= view.y - 0.01 && er.y + er.h <= view.y + view.h + 0.01);
            }
        }
        u.change_page(QUOTA_PAGE);
        u.anim(Motion::Scroll, 300., 55., 0.);
        assert!(u.reveal_quota(QuotaAction::Input).is_some());
        assert!(!u.springs.contains_key(&Motion::Scroll));
        assert_eq!(u.scroll, u.scroll_goal);

        u.change_page(MAIL_PAGE);
        u.anim(Motion::Scroll, 300., 55., 0.);
        assert!(u.reveal_mail(MailAction::ToggleLive).is_some());
        assert!(!u.springs.contains_key(&Motion::Scroll));
        assert_eq!(u.scroll, u.scroll_goal);
    }

    fn assert_box_close(actual: Box2, expected: Box2, what: &str) {
        assert!(
            (actual.x - expected.x).abs() < 1e-3
                && (actual.y - expected.y).abs() < 1e-3
                && (actual.w - expected.w).abs() < 1e-3
                && (actual.h - expected.h).abs() < 1e-3,
            "{what} mismatch: got ({}, {}, {}, {}), expected ({}, {}, {}, {})",
            actual.x,
            actual.y,
            actual.w,
            actual.h,
            expected.x,
            expected.y,
            expected.w,
            expected.h
        );
    }

    fn assert_layout_close(actual: &PageLayout, expected: &PageLayout, ctx: &str) {
        assert_box_close(actual.heading, expected.heading, &format!("{ctx} heading"));
        assert!(
            (actual.bottom - expected.bottom).abs() < 1e-3,
            "{ctx} bottom mismatch: {} vs {}",
            actual.bottom,
            expected.bottom
        );
        assert_eq!(actual.groups.len(), expected.groups.len(), "{ctx} group count");
        for (gi, (ag, eg)) in actual.groups.iter().zip(&expected.groups).enumerate() {
            assert_eq!(ag.title, eg.title, "{ctx} group {gi} title");
            assert_box_close(ag.card, eg.card, &format!("{ctx} group {gi} card"));
            assert_box_close(ag.header, eg.header, &format!("{ctx} group {gi} header"));
            assert!(
                (ag.header_rule_y - eg.header_rule_y).abs() < 1e-3,
                "{ctx} group {gi} header_rule_y"
            );
            assert_eq!(ag.rows.len(), eg.rows.len(), "{ctx} group {gi} row count");
            for (ri, (ar, er)) in ag.rows.iter().zip(&eg.rows).enumerate() {
                assert_eq!(ar.row.key, er.row.key, "{ctx} g{gi} r{ri} key");
                assert_box_close(ar.label, er.label, &format!("{ctx} g{gi} r{ri} label"));
                assert_box_close(ar.field, er.field, &format!("{ctx} g{gi} r{ri} field"));
                match (ar.switch_hit, er.switch_hit) {
                    (Some(a), Some(e)) => {
                        assert_box_close(a, e, &format!("{ctx} g{gi} r{ri} switch_hit"))
                    }
                    (None, None) => {}
                    _ => panic!("{ctx} g{gi} r{ri} switch_hit presence mismatch"),
                }
                assert!(
                    (ar.bottom - er.bottom).abs() < 1e-3,
                    "{ctx} g{gi} r{ri} bottom"
                );
                match (ar.divider_y, er.divider_y) {
                    (Some(a), Some(e)) => {
                        assert!(
                            (a - e).abs() < 1e-3,
                            "{ctx} g{gi} r{ri} divider_y: {a} vs {e}"
                        )
                    }
                    (None, None) => {}
                    _ => panic!("{ctx} g{gi} r{ri} divider_y presence mismatch"),
                }
            }
        }
    }

    #[test]
    fn advance_scroll_matches_fresh_page_layout_and_preserves_quota_mail_bounds() {
        use std::time::Duration;

        let mut u = Ui::new(Config {
            settings_advanced: true,
            enable_quota: true,
            enable_mail: true,
            enable_lyrics: true,
            enable_clipboard: true,
            enable_notifications: true,
            bg_alpha: 0,
            ..Default::default()
        });
        u.base = u.draft.clone();

        for page in 0..QUOTA_PAGE {
            u.bounds = if page == 2 {
                area(0., 0., 1140., 750.)
            } else {
                area(0., 0., 640., 420.)
            };
            u.change_page(page);
            if page == Key::Accent.row().page {
                u.open_color(Key::Accent);
            }
            for step in 0..4 {
                if step == 0 {
                    u.scroll_by(120.);
                } else if step == 1 {
                    u.scroll_by(10_000.);
                } else if step == 2 {
                    u.scroll_by(-180.);
                } else {
                    u.bounds.h = (u.bounds.h - 120.).max(300.);
                }
                for tick in 0..3 {
                    u.now += Duration::from_millis(16);
                    let (limit, layout) = u.advance_scroll();
                    let expected_limit = u.scroll_limit();
                    assert!(
                        (limit - expected_limit).abs() < 1e-3,
                        "page {page} step {step} tick {tick} limit: {limit} vs {expected_limit}"
                    );
                    assert!(u.scroll >= 0. && u.scroll <= limit);
                    assert!(u.scroll_goal >= 0. && u.scroll_goal <= limit);
                    let fresh = u.page_layout(page);
                    let layout = layout.expect("normal page returns layout");
                    assert_layout_close(&layout, &fresh, &format!("p{page} s{step} t{tick}"));
                }
            }
        }

        // Verify visible row hit-testing on page 2 at 1140x750 @ 1.5x during mid-scroll and bottom scroll.
        u.bounds = area(0., 0., 1140., 750.);
        u.change_page(2);
        let view = u.viewport();
        let full_limit = u.scroll_limit();
        for target in [full_limit * 0.5, full_limit] {
            u.scroll_goal = target;
            for _ in 0..20 {
                u.now += Duration::from_millis(16);
                let _ = u.advance_scroll();
            }
            let targets = u.targets();
            let mut checked = 0usize;
            for (id, r) in targets {
                if !matches!(id, Hit::Field(_)) {
                    continue;
                }
                if r.y >= view.y + 4. && r.y + r.h <= view.y + view.h - 4. {
                    let b = r.physical(1.5);
                    let x = ((b.left + b.right) * 0.5) as i32;
                    let y = ((b.top + b.bottom) * 0.5) as i32;
                    assert_eq!(u.hit(x, y, 1.5), Some(id));
                    checked += 1;
                }
            }
            assert!(checked > 0, "expected visible field targets at scroll={}", u.scroll);
        }

        // Verify QUOTA_PAGE and MAIL_PAGE return None and preserve scroll_limit & hit targets.
        u.bounds = area(0., 0., 640., 420.);
        u.change_page(QUOTA_PAGE);
        u.scroll_goal = 99_999.;
        u.now += Duration::from_millis(16);
        let (limit, layout) = u.advance_scroll();
        assert!(layout.is_none());
        assert!((limit - u.scroll_limit()).abs() < 1e-3);
        assert!(u.scroll >= 0. && u.scroll <= limit);
        assert!(u.scroll_goal >= 0. && u.scroll_goal <= limit);
        let r = u.reveal_quota(QuotaAction::Clear).expect("quota target");
        let b = r.physical(1.5);
        assert_eq!(
            u.hit(((b.left + b.right) * 0.5) as i32, ((b.top + b.bottom) * 0.5) as i32, 1.5),
            Some(Hit::Quota(QuotaAction::Clear))
        );

        u.change_page(MAIL_PAGE);
        u.scroll_goal = 99_999.;
        u.now += Duration::from_millis(16);
        let (limit, layout) = u.advance_scroll();
        assert!(layout.is_none());
        assert!((limit - u.scroll_limit()).abs() < 1e-3);
        assert!(u.scroll >= 0. && u.scroll <= limit);
        assert!(u.scroll_goal >= 0. && u.scroll_goal <= limit);
        let r = u.reveal_mail(MailAction::ToggleLive).expect("mail target");
        let b = r.physical(1.5);
        assert_eq!(
            u.hit(((b.left + b.right) * 0.5) as i32, ((b.top + b.bottom) * 0.5) as i32, 1.5),
            Some(Hit::Mail(MailAction::ToggleLive))
        );
    }
}
