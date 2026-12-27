//! Paint the same physical rectangles used for pointer hit testing.
use super::{text::{draw_text, draw_two_line_preview, sanitize_single_line, FontBank, MAX_NOTE_CHARS},
    palette, rect, Dib, Hit, Layout, Payload, RectF, Result, View, PANEL_ALPHA, PANEL_RADIUS,
    ROWS, ROW_RADIUS, THUMB_H, THUMB_W, inset};
use crate::render::Surface;

fn draw_clipboard_icon(surf: &mut Surface<'_>, area: RectF, ink: u32, fill_alpha: f32) {
    let w = area.right - area.left;
    let h = area.bottom - area.top;
    if w <= 2.0 || h <= 2.0 {
        return;
    }
    let unit = (w / 16.0).max(0.5);
    let board = rect(area.left, area.top + h * 0.14, area.right, area.bottom);
    let board_r = 2.4 * unit;
    if fill_alpha > 0.0 {
        surf.fill_rounded_rect(board, board_r, ink, fill_alpha);
    }
    surf.stroke_rounded_rect(board, board_r, ink, 0.92);

    let clip_w = w * 0.46;
    let clip_x = (area.left + area.right - clip_w) * 0.5;
    let clasp = rect(clip_x, area.top, clip_x + clip_w, area.top + h * 0.27);
    surf.fill_rounded_rect(clasp, 1.4 * unit, ink, 0.96);

    let line_h = (1.5 * unit).max(1.0);
    let line_r = line_h * 0.5;
    let l1_y = area.top + h * 0.47;
    let l2_y = area.top + h * 0.68;
    surf.fill_rounded_rect(
        rect(area.left + w * 0.24, l1_y, area.right - w * 0.24, l1_y + line_h),
        line_r,
        ink,
        0.85,
    );
    surf.fill_rounded_rect(
        rect(area.left + w * 0.24, l2_y, area.right - w * 0.36, l2_y + line_h),
        line_r,
        ink,
        0.65,
    );
}

pub(super) unsafe fn draw(
    view: &View<'_>,
    g: &Layout,
    dib: &mut Dib,
    fonts: &FontBank,
) -> Result<()> {
    let s = g.scale;
    let pal = palette(view.light);
    let radius = PANEL_RADIUS * s;
    let mut surf = Surface::new(dib);
    surf.clear();
    surf.set_clip(g.panel);

    // Panel backdrop + soft top Win11 sheen.
    surf.fill_rounded_rect(g.panel, radius, pal.bg, PANEL_ALPHA);
    let sheen_clip = rect(g.panel.left, g.panel.top, g.panel.right, (g.panel.top + 108.0 * s).min(g.panel.bottom));
    surf.set_clip(sheen_clip);
    surf.fill_linear_gradient(
        g.panel,
        radius,
        (g.panel.left, g.panel.top),
        (g.panel.left, sheen_clip.bottom),
        &[(0xffffff, pal.sheen_alpha), (0xffffff, 0.0)],
        1.0,
    );
    surf.set_clip(g.panel);

    // Header and actions.
    draw_clipboard_icon(&mut surf, g.icon, pal.accent, 0.14);
    draw_text(&mut surf, &fonts.write, &fonts.scaled.title, "剪贴板", g.title, pal.fg, 1.0)?;

    if g.total > ROWS {
        let range_label = format!("{}–{} / {}", g.first + 1, g.first + g.visible, g.total);
        draw_text(&mut surf, &fonts.write, &fonts.scaled.range, &range_label, g.range, pal.muted, 0.92)?;
    }

    let clear_hover = g.can_clear && view.hover == Some(Hit::Clear);
    let btn_r = 6.0 * s;
    if g.can_clear {
        surf.fill_rounded_rect(
            g.clear,
            btn_r,
            pal.edge,
            if clear_hover { pal.button_alpha * 1.45 } else { pal.button_alpha * 0.70 },
        );
        surf.stroke_rounded_rect(
            g.clear,
            btn_r,
            pal.edge,
            if clear_hover { pal.hover_alpha } else { pal.border_alpha },
        );
        draw_text(
            &mut surf,
            &fonts.write,
            &fonts.scaled.button,
            "清空",
            g.clear,
            if clear_hover { pal.accent } else { pal.fg },
            1.0,
        )?;
    } else {
        surf.stroke_rounded_rect(g.clear, btn_r, pal.edge, pal.border_alpha * 0.55);
        draw_text(&mut surf, &fonts.write, &fonts.scaled.button, "清空", g.clear, pal.muted, 0.45)?;
    }

    let close_hover = view.hover == Some(Hit::Close);
    if close_hover {
        surf.fill_rounded_rect(g.close, btn_r, pal.danger, pal.pin_alpha);
    }
    surf.draw_mask(
        &fonts.scaled.close_icon,
        g.close.left,
        g.close.top,
        g.close,
        if close_hover { pal.danger } else { pal.muted },
        if close_hover { 1.0 } else { 0.88 },
    );

    surf.fill_rounded_rect(g.header_divider, 0.0, pal.edge, pal.divider_alpha);

    // List or empty state.
    if g.total == 0 {
        let cx = (g.list.left + g.list.right) * 0.5;
        let cy = (g.list.top + g.list.bottom) * 0.5 - 12.0 * s;
        let badge = rect(cx - 26.0 * s, cy - 42.0 * s, cx + 26.0 * s, cy + 10.0 * s);
        surf.fill_rounded_rect(badge, 14.0 * s, pal.card, 0.95);
        surf.stroke_rounded_rect(badge, 14.0 * s, pal.edge, pal.border_alpha);
        let emblem = rect(cx - 12.0 * s, cy - 29.0 * s, cx + 12.0 * s, cy - 3.0 * s);
        draw_clipboard_icon(&mut surf, emblem, pal.muted, 0.08);

        let title_r = rect(g.list.left + 12.0 * s, cy + 20.0 * s, g.list.right - 12.0 * s, cy + 44.0 * s);
        let sub_r = rect(g.list.left + 12.0 * s, cy + 44.0 * s, g.list.right - 12.0 * s, cy + 66.0 * s);
        draw_text(&mut surf, &fonts.write, &fonts.scaled.empty_title, "剪贴板为空", title_r, pal.fg, 0.95)?;
        draw_text(
            &mut surf,
            &fonts.write,
            &fonts.scaled.empty_sub,
            "复制文本或图片后会显示在这里",
            sub_r,
            pal.muted,
            0.90,
        )?;
    } else {
        let card_r = ROW_RADIUS * s;
        for row in g.rows.iter().flatten() {
            let idx = row.index;
            let clip = &view.clips[idx];
            let selected = idx == view.selected;
            let pick_hover = view.hover == Some(Hit::Pick(idx));
            let pin_hover = view.hover == Some(Hit::Pin(idx));
            let del_hover = view.hover == Some(Hit::Delete(idx));

            let card_bg = match (selected, pick_hover) {
                (true, true) => pal.card_selected_hover,
                (true, false) => pal.card_selected,
                (false, true) => pal.card_hover,
                (false, false) => pal.card,
            };
            surf.fill_rounded_rect(row.card, card_r, card_bg, 1.0);

            let (border_rgb, border_a) = if selected {
                (
                    pal.accent,
                    if pick_hover {
                        (pal.selected_alpha + 0.22).min(0.95)
                    } else {
                        pal.selected_alpha
                    },
                )
            } else if pick_hover {
                (pal.edge, pal.hover_alpha)
            } else {
                (pal.edge, pal.border_alpha)
            };
            surf.stroke_rounded_rect(row.card, card_r, border_rgb, border_a);

            if selected {
                let indicator = rect(
                    row.card.left + 2.5 * s,
                    row.card.top + 13.0 * s,
                    row.card.left + 5.5 * s,
                    row.card.bottom - 13.0 * s,
                );
                surf.fill_rounded_rect(indicator, 1.5 * s, pal.accent, 1.0);
            }

            match &clip.payload {
                Payload::Text(text) => {
                    draw_two_line_preview(&mut surf, fonts, text, row.content, s, pal.fg, 1.0)?;
                }
                Payload::Image(image) => {
                    let mid_y = (row.content.top + row.content.bottom) * 0.5;
                    let thumb_w = (THUMB_W * s).min((row.content.right - row.content.left).max(0.0));
                    let thumb_h = (THUMB_H * s).min(row.content.bottom - row.content.top);
                    let thumb = rect(
                        row.content.left,
                        mid_y - thumb_h * 0.5,
                        row.content.left + thumb_w,
                        mid_y + thumb_h * 0.5,
                    );
                    let thumb_r = 5.0 * s;
                    surf.fill_rounded_rect(thumb, thumb_r, pal.thumb_bg, 1.0);
                    surf.blit_cover(&image.thumbnail, thumb, thumb_r, 1.0);
                    surf.stroke_rounded_rect(thumb, thumb_r, pal.edge, (pal.border_alpha * 1.4).min(1.0));

                    let text_left = thumb.right + 10.0 * s;
                    if text_left < row.content.right {
                        let top_r = rect(text_left, mid_y - 19.0 * s, row.content.right, mid_y);
                        let bot_r = rect(text_left, mid_y, row.content.right, mid_y + 18.0 * s);
                        let label = if clip.pinned { "已置顶图片" } else { "图片" };
                        let dims = format!("{} × {} px", image.width, image.height);
                        draw_text(&mut surf, &fonts.write, &fonts.scaled.body_single, label, top_r, pal.fg, 1.0)?;
                        draw_text(&mut surf, &fonts.write, &fonts.scaled.meta, &dims, bot_r, pal.muted, 0.95)?;
                    }
                }
            }

            // Pin button.
            if clip.pinned {
                surf.fill_rounded_rect(
                    row.pin,
                    btn_r,
                    pal.accent,
                    if pin_hover {
                        (pal.pin_alpha * 1.55).min(0.35)
                    } else {
                        pal.pin_alpha
                    },
                );
                surf.draw_mask(
                    &fonts.scaled.pinned_icon,
                    row.pin.left,
                    row.pin.top,
                    row.pin,
                    pal.accent,
                    1.0,
                );
            } else {
                if pin_hover {
                    surf.fill_rounded_rect(row.pin, btn_r, pal.edge, pal.button_alpha * 1.35);
                }
                surf.draw_mask(
                    &fonts.scaled.pin_icon,
                    row.pin.left,
                    row.pin.top,
                    row.pin,
                    if pin_hover { pal.fg } else { pal.muted },
                    if pin_hover { 0.95 } else { 0.72 },
                );
            }

            // Delete button.
            if del_hover {
                surf.fill_rounded_rect(row.delete, btn_r, pal.danger, pal.pin_alpha);
            }
            surf.draw_mask(
                &fonts.scaled.delete_icon,
                row.delete.left,
                row.delete.top,
                row.delete,
                if del_hover { pal.danger } else { pal.muted },
                if del_hover { 1.0 } else { 0.72 },
            );
        }

        if let (Some(track), Some(thumb)) = (g.scroll_track, g.scroll_thumb) {
            let track_r = (track.right - track.left) * 0.5;
            surf.fill_rounded_rect(track, track_r, pal.edge, pal.button_alpha);
            surf.fill_rounded_rect(thumb, track_r, pal.muted, pal.scroll_alpha);
        }
    }

    // Footer divider and keyboard hint or status/error note.
    surf.fill_rounded_rect(g.footer_divider, 0.0, pal.edge, pal.divider_alpha);
    if let Some(note) = view.note.map(str::trim).filter(|text| !text.is_empty()) {
        let bounded = sanitize_single_line(note, MAX_NOTE_CHARS);
        let cy = (g.footer.top + g.footer.bottom) * 0.5;
        surf.fill_circle(g.footer.left + 4.0 * s, cy, 3.0 * s, pal.note, 1.0);
        let text_area = rect(g.footer.left + 12.0 * s, g.footer.top, g.footer.right, g.footer.bottom);
        draw_text(&mut surf, &fonts.write, &fonts.scaled.footer, &bounded, text_area, pal.note, 1.0)?;
    } else {
        let hint = if g.total == 0 {
            "复制内容后按 Win+V 打开 · Esc 关闭"
        } else {
            "↑↓ 选择 · Enter 粘贴 · Del 删除 · Esc 关闭"
        };
        draw_text(&mut surf, &fonts.write, &fonts.scaled.footer, hint, g.footer, pal.muted, 0.95)?;
    }

    // Final rounded-corner mask + Win11 inner highlight rim + crisp outer border.
    surf.set_clip(g.panel);
    surf.mask_rounded_corners(g.panel, radius);
    let inner = inset(g.panel, 1.0);
    if inner.right > inner.left && inner.bottom > inner.top {
        surf.stroke_rounded_rect(inner, (radius - 1.0).max(0.0), 0xffffff, pal.inner_alpha);
    }
    surf.stroke_rounded_rect(g.panel, radius, pal.edge, 0.14);
    Ok(())
}
