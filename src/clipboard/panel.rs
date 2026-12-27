//! Standalone Win+V clipboard popup layout, hit-testing and native DIB rendering.
//!
//! All coordinates are derived once in physical pixels from the logical canvas
//! (`WIDTH x HEIGHT`) and shared between [`View::hit`] and [`View::draw`].
//! Only DirectWrite font formats and static chrome icon masks are cached in a
//! thread-local bank; clipboard text and images are never retained.

use windows::core::Result;

mod paint;
mod text;

use super::{Clip, Payload};
use crate::render::{rect, Dib, RectF};

pub(super) const WIDTH: i32 = 352;
pub(super) const HEIGHT: i32 = 384;
pub(super) const ROWS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hit {
    Close,
    Clear,
    Pick(usize),
    Pin(usize),
    Delete(usize),
}

#[derive(Clone, Copy, Default)]
pub(super) struct View<'a> {
    pub(super) clips: &'a [Clip],
    pub(super) first: usize,
    pub(super) selected: usize,
    pub(super) hover: Option<Hit>,
    pub(super) note: Option<&'a str>,
    pub(super) light: bool,
}

// Logical metrics inside WIDTH (352) x HEIGHT (384).
const PANEL_RADIUS: f32 = 12.0;
const PANEL_ALPHA: f32 = 0.97;
const PAD_X: f32 = 14.0;
const HEADER_BTN_TOP: f32 = 13.0;
const HEADER_BTN_H: f32 = 28.0;
const CLOSE_W: f32 = 28.0;
const CLEAR_W: f32 = 48.0;
const HEADER_BTN_GAP: f32 = 6.0;
const HEADER_DIVIDER_Y: f32 = 47.0;

const LIST_TOP: f32 = 54.0;
const LIST_BOTTOM: f32 = 346.0;
const ROW_H: f32 = 67.0;
const ROW_GAP: f32 = 8.0;
const ROW_RADIUS: f32 = 8.0;
const ACTION_SIZE: f32 = 26.0;
const ACTION_GAP: f32 = 4.0;
const ACTION_PAD_R: f32 = 8.0;
const CONTENT_PAD_L: f32 = 12.0;
const CONTENT_PAD_R: f32 = 8.0;
const CONTENT_PAD_Y: f32 = 9.5;
const THUMB_W: f32 = 66.0;
const THUMB_H: f32 = 44.0;

const SCROLL_LEFT: f32 = 342.5;
const SCROLL_RIGHT: f32 = 346.0;
const SCROLL_MIN_THUMB: f32 = 24.0;

const FOOTER_DIVIDER_Y: f32 = 350.0;
const FOOTER_TOP: f32 = 353.0;
const FOOTER_BOTTOM: f32 = 377.0;

struct Palette {
    bg: u32,
    card: u32,
    card_hover: u32,
    card_selected: u32,
    card_selected_hover: u32,
    fg: u32,
    muted: u32,
    accent: u32,
    danger: u32,
    note: u32,
    thumb_bg: u32,
    edge: u32,
    border_alpha: f32,
    hover_alpha: f32,
    selected_alpha: f32,
    pin_alpha: f32,
    button_alpha: f32,
    sheen_alpha: f32,
    inner_alpha: f32,
    divider_alpha: f32,
    scroll_alpha: f32,
}

fn palette(light: bool) -> Palette {
    if light {
        Palette {
            bg: 0xf4f5f7, card: 0xffffff, card_hover: 0xeef2f7,
            card_selected: 0xe3effc, card_selected_hover: 0xd5e6fa,
            fg: 0x16181d, muted: 0x4e5663, accent: 0x005fb8, danger: 0xc42b1c,
            note: 0xb34200, thumb_bg: 0xe5e9f0, edge: 0,
            border_alpha: 0.09, hover_alpha: 0.18, selected_alpha: 0.55,
            pin_alpha: 0.12, button_alpha: 0.06, sheen_alpha: 0.45,
            inner_alpha: 0.78, divider_alpha: 0.08, scroll_alpha: 0.50,
        }
    } else {
        Palette {
            bg: 0x1e1f22, card: 0x282a2f, card_hover: 0x32353c,
            card_selected: 0x2b3340, card_selected_hover: 0x333d4e,
            fg: 0xf3f5f8, muted: 0xa8b0bc, accent: 0x6cc4ff, danger: 0xff7b72,
            note: 0xf5b971, thumb_bg: 0x151618, edge: 0xffffff,
            border_alpha: 0.08, hover_alpha: 0.18, selected_alpha: 0.62,
            pin_alpha: 0.16, button_alpha: 0.10, sheen_alpha: 0.04,
            inner_alpha: 0.06, divider_alpha: 0.09, scroll_alpha: 0.58,
        }
    }
}

#[derive(Clone, Copy)]
struct RowGeom {
    index: usize,
    card: RectF,
    content: RectF,
    pin: RectF,
    delete: RectF,
}

struct Layout {
    scale: f32,
    panel: RectF,
    icon: RectF,
    title: RectF,
    range: RectF,
    clear: RectF,
    close: RectF,
    header_divider: RectF,
    list: RectF,
    footer_divider: RectF,
    footer: RectF,
    can_clear: bool,
    first: usize,
    visible: usize,
    total: usize,
    rows: [Option<RowGeom>; ROWS],
    scroll_track: Option<RectF>,
    scroll_thumb: Option<RectF>,
}

fn valid_scale(scale: f32) -> bool {
    scale.is_finite() && scale > 0.0
}

fn scaled_rect(s: f32, l: f32, t: f32, r: f32, b: f32) -> RectF {
    rect(l * s, t * s, r * s, b * s)
}

fn inset(r: RectF, d: f32) -> RectF {
    rect(r.left + d, r.top + d, r.right - d, r.bottom - d)
}

fn inside(r: RectF, x: i32, y: i32) -> bool {
    let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
    r.left <= fx && fx < r.right && r.top <= fy && fy < r.bottom
}

impl Layout {
    fn new(view: &View<'_>, scale: f32) -> Option<Self> {
        if !valid_scale(scale) {
            return None;
        }
        let s = scale;
        let pw = (WIDTH as f32 * s).round().max(1.0);
        let ph = (HEIGHT as f32 * s).round().max(1.0);
        let panel = rect(0.0, 0.0, pw, ph);

        let right_edge = WIDTH as f32 - PAD_X;
        let close_left = right_edge - CLOSE_W;
        let clear_right = close_left - HEADER_BTN_GAP;
        let clear_left = clear_right - CLEAR_W;

        let icon = scaled_rect(s, PAD_X, 18.0, PAD_X + 16.0, 36.0);
        let title = scaled_rect(s, PAD_X + 22.0, HEADER_BTN_TOP, 158.0, HEADER_BTN_TOP + HEADER_BTN_H);
        let range = scaled_rect(s, 162.0, HEADER_BTN_TOP, clear_left - 8.0, HEADER_BTN_TOP + HEADER_BTN_H);
        let clear = scaled_rect(s, clear_left, HEADER_BTN_TOP, clear_right, HEADER_BTN_TOP + HEADER_BTN_H);
        let close = scaled_rect(s, close_left, HEADER_BTN_TOP, right_edge, HEADER_BTN_TOP + HEADER_BTN_H);
        let header_divider = rect(
            PAD_X * s,
            (HEADER_DIVIDER_Y * s).round(),
            right_edge * s,
            (HEADER_DIVIDER_Y * s).round() + 1.0,
        );
        let list = scaled_rect(s, PAD_X, LIST_TOP, right_edge, LIST_BOTTOM);
        let footer_divider = rect(
            PAD_X * s,
            (FOOTER_DIVIDER_Y * s).round(),
            right_edge * s,
            (FOOTER_DIVIDER_Y * s).round() + 1.0,
        );
        let footer = scaled_rect(s, PAD_X, FOOTER_TOP, right_edge, FOOTER_BOTTOM);

        let total = view.clips.len();
        let can_clear = view.clips.iter().any(|clip| !clip.pinned);
        let max_first = total.saturating_sub(ROWS);
        let first = view.first.min(max_first);
        let visible = ROWS.min(total.saturating_sub(first));

        let mut rows = [None; ROWS];
        let del_right = right_edge - ACTION_PAD_R;
        let del_left = del_right - ACTION_SIZE;
        let pin_right = del_left - ACTION_GAP;
        let pin_left = pin_right - ACTION_SIZE;
        let content_left = PAD_X + CONTENT_PAD_L;
        let content_right = pin_left - CONTENT_PAD_R;

        for (slot, entry) in rows.iter_mut().enumerate().take(visible) {
            let top = LIST_TOP + slot as f32 * (ROW_H + ROW_GAP);
            let bottom = top + ROW_H;
            let btn_top = top + (ROW_H - ACTION_SIZE) * 0.5;
            let btn_bottom = btn_top + ACTION_SIZE;
            *entry = Some(RowGeom {
                index: first + slot,
                card: scaled_rect(s, PAD_X, top, right_edge, bottom),
                content: scaled_rect(s, content_left, top + CONTENT_PAD_Y, content_right, bottom - CONTENT_PAD_Y),
                pin: scaled_rect(s, pin_left, btn_top, pin_right, btn_bottom),
                delete: scaled_rect(s, del_left, btn_top, del_right, btn_bottom),
            });
        }

        let (scroll_track, scroll_thumb) = if total > ROWS {
            let track = scaled_rect(s, SCROLL_LEFT, LIST_TOP, SCROLL_RIGHT, LIST_BOTTOM);
            let track_h = track.bottom - track.top;
            let thumb_h = (track_h * (ROWS as f32 / total as f32))
                .max(SCROLL_MIN_THUMB * s)
                .min(track_h);
            let ratio = first as f32 / max_first as f32;
            let thumb_top = track.top + (track_h - thumb_h) * ratio;
            let thumb = rect(track.left, thumb_top, track.right, thumb_top + thumb_h);
            (Some(track), Some(thumb))
        } else {
            (None, None)
        };

        Some(Self {
            scale: s,
            panel,
            icon,
            title,
            range,
            clear,
            close,
            header_divider,
            list,
            footer_divider,
            footer,
            can_clear,
            first,
            visible,
            total,
            rows,
            scroll_track,
            scroll_thumb,
        })
    }

    fn hit_test(&self, x: i32, y: i32) -> Option<Hit> {
        if !inside(self.panel, x, y) {
            return None;
        }
        if inside(self.close, x, y) {
            return Some(Hit::Close);
        }
        if self.can_clear && inside(self.clear, x, y) {
            return Some(Hit::Clear);
        }
        for row in self.rows.iter().flatten() {
            if !inside(row.card, x, y) {
                continue;
            }
            if inside(row.delete, x, y) {
                return Some(Hit::Delete(row.index));
            }
            if inside(row.pin, x, y) {
                return Some(Hit::Pin(row.index));
            }
            return Some(Hit::Pick(row.index));
        }
        None
    }
}

impl View<'_> {
    pub(super) fn hit(&self, x: i32, y: i32, scale: f32) -> Option<Hit> {
        Layout::new(self, scale)?.hit_test(x, y)
    }

    pub(super) unsafe fn draw(&self, dib: &mut Dib, scale: f32) -> Result<()> {
        use windows::{core::Error, Win32::Foundation::E_INVALIDARG};
        let layout = Layout::new(self, scale)
            .ok_or_else(|| Error::new(E_INVALIDARG, "Invalid clipboard panel scale"))?;
        text::with_fonts(scale, |fonts| paint::draw(self, &layout, dib, fonts))
    }
}

#[cfg(test)]
mod tests;
