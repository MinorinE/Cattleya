//! Fixed preview stage and its sample media.

pub(super) const PREVIEW_COLLAPSED_HEIGHT: f32 = 36.;

pub(super) fn stage_height(window_height: f32, collapsed: bool) -> f32 {
    if collapsed {
        PREVIEW_COLLAPSED_HEIGHT
    } else {
        (window_height * 0.30).clamp(168., 260.)
    }
}

pub(super) fn fit_scale(
    stage_width: f32,
    stage_height: f32,
    card_width: f32,
    card_height: f32,
) -> f32 {
    if card_width <= 0. || card_height <= 0. {
        return 1.;
    }
    1_f32
        .min((stage_width - 48.).max(1.) / card_width)
        .min((stage_height - 40.).max(1.) / card_height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_height_is_clamped_and_collapsed_is_fixed() {
        assert_eq!(stage_height(100., false), 168.);
        assert_eq!(stage_height(860., false), 258.);
        assert_eq!(stage_height(1200., false), 260.);
        assert_eq!(stage_height(620., true), 36.);
    }

    #[test]
    fn fit_scale_never_enlarges_the_preview() {
        assert_eq!(fit_scale(560., 144., 336., 96.), 1.);
        assert!((fit_scale(200., 100., 336., 296.) - 0.2027).abs() < 0.001);
    }
}

use super::*;
pub(super) fn stage_for(mode: DockMode) -> usize {
    match mode {
        DockMode::Floating => 0,
        DockMode::MiniLeft | DockMode::MiniRight => 1,
        DockMode::Island | DockMode::IslandTop => 2,
    }
}

pub(super) unsafe fn draw(
    g: &mut Canvas,
    surf: &mut Surface<'_>,
    u: &mut Ui,
    sample: &MediaSnapshot,
    alternate: &std::sync::Arc<[u8]>,
) -> Result<()> {
    let well = u.well();
    g.fill(surf, well, 12., widgets::PALETTE.panel, 1.);
    g.stroke(surf, well, 12., widgets::PALETTE.line, 1.);
    if let Some(img) = &u.resize_preview {
        surf.blit_image_rect(
            img,
            crate::render::rect(0., 0., img.w as f32, img.h as f32),
            well.physical(g.s),
            1.,
        );
        return Ok(());
    }
    let expanded = u.stage_mode == 0;
    let mut c = u.draft.clone();
    if stage_for(c.dock_mode) != u.stage_mode {
        c.dock_mode = match u.stage_mode {
            1 => DockMode::MiniRight,
            2 => DockMode::Island,
            _ => DockMode::Floating,
        };
    }
    let m = u.anim(Motion::Stage, flag(expanded), 32., flag(expanded));
    let card = card_rect(&c, m, 1.);
    let goal = fit_scale(
        well.w,
        well.h,
        (card.right - card.left) as f32,
        (card.bottom - card.top) as f32,
    );
    let scale = goal;
    let preview_area = area(
        well.x + 12.,
        well.y + 30.,
        well.w - 24.,
        (well.h - 40.).max(1.),
    );
    let style_alpha = ((well.h - 36.) / 80.).clamp(0., 1.);
    if c.bg_alpha == 0 && style_alpha > 0. {
        let rows = (preview_area.h / 8.).ceil() as i32;
        let cols = (preview_area.w / 8.).ceil() as i32;
        for y in 0..rows {
            for x in 0..cols {
                let dx = x as f32 * 8.;
                let dy = y as f32 * 8.;
                g.fill(
                    surf,
                    area(
                        preview_area.x + dx,
                        preview_area.y + dy,
                        (preview_area.w - dx).min(8.),
                        (preview_area.h - dy).min(8.),
                    ),
                    0.,
                    if (x + y) % 2 == 0 { 0x1a1a1c } else { 0x202022 },
                    style_alpha,
                );
            }
        }
    }
    if style_alpha > 0. {
        let visible = card_rect(&c, m, g.s * scale);
        let w = (visible.right - visible.left) as f32;
        let h = (visible.bottom - visible.top) as f32;
        let x = preview_area.x * g.s + (preview_area.w * g.s - w) / 2.;
        let y = preview_area.y * g.s + (preview_area.h * g.s - h) / 2.;
        let (_, current) = crate::smtc::shared_snapshot();
        let mut preview_media = sample.clone();
        if u.alternate_cover {
            preview_media.cover_bytes = alternate.clone();
            preview_media.cover_hash = 2;
        } else if let Some(current) = current.as_deref().filter(|m| !m.cover_bytes.is_empty()) {
            preview_media.cover_bytes = current.cover_bytes.clone();
            preview_media.cover_hash = current.cover_hash;
        }
        let (x, y) = if (scale - goal).abs() < 1e-4 {
            (x.round(), y.round())
        } else {
            (x, y)
        };
        let preview_dst = crate::render::rect(x, y, x + w, y + h);
        if c.bg_alpha == 0 {
            let r = area(x / g.s, y / g.s, w / g.s, h / g.s);
            for i in (0..r.w.ceil() as i32).step_by(7) {
                for dy in [0., r.h - 1.] {
                    g.fill(
                        surf,
                        area(r.x + i as f32, r.y + dy, (r.w - i as f32).min(4.), 1.),
                        0.,
                        WHITE,
                        0.35,
                    );
                }
            }
            for i in (0..r.h.ceil() as i32).step_by(7) {
                for dx in [0., r.w - 1.] {
                    g.fill(
                        surf,
                        area(r.x + dx, r.y + i as f32, 1., (r.h - i as f32).min(4.)),
                        0.,
                        WHITE,
                        0.35,
                    );
                }
            }
        }
        surf.set_opacity(style_alpha);
        let result = crate::RENDERER.with(|r| {
            r.borrow_mut().as_mut().ok_or(E_FAIL)?.draw_cached_preview(
                surf,
                &c,
                g.s * goal,
                m,
                preview_dst,
                &preview_media,
                current.as_deref(),
            )
        });
        surf.set_opacity(1.);
        u.moving |= result?;
    }
    if u.preview_collapsed {
        g.fill(
            surf,
            area(well.x + 12., well.y + 13., 22., 10.),
            5.,
            widgets::PALETTE.track,
            1.,
        );
        g.text(
            surf,
            area(well.x + 42., well.y + 3., 120., 30.),
            ["展开", "Mini", "灵动岛"][u.stage_mode],
            1,
            LEFT,
            WHITE,
            0.7,
        );
    } else {
        for (i, name) in ["展开", "Mini", "灵动岛"].into_iter().enumerate() {
            let r = u.chrome(Hit::Stage(i));
            g.text(
                surf,
                r,
                name,
                1,
                CENTER,
                WHITE,
                if i == u.stage_mode { 1. } else { 0.55 },
            );
            if i == u.stage_mode {
                g.fill(
                    surf,
                    area(r.x + 8., r.y + r.h - 2., r.w - 16., 1.),
                    0.,
                    WHITE,
                    1.,
                );
            }
        }
        if goal < 0.999 {
            g.text(
                surf,
                area(well.x + well.w - 102., well.y + well.h - 20., 90., 18.),
                &format!("预览 {:.0}%", goal * 100.),
                1,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                WHITE,
                0.6,
            );
        }
        if c.bg_alpha == 0 {
            g.text(
                surf,
                area(well.x + 12., well.y + well.h - 20., 210., 18.),
                "全透明 · 仅保留命中区",
                1,
                LEFT,
                widgets::PALETTE.warn,
                1.,
            );
        }
    }
    g.text(
        surf,
        u.chrome(Hit::PreviewCollapse),
        if u.preview_collapsed {
            "展开 ▾"
        } else {
            "折叠 ▴"
        },
        1,
        CENTER,
        WHITE,
        0.7,
    );
    Ok(())
}

// Two diagonal color studies keep the settings demonstration available without media.
pub(super) fn preview_cover(colors: [[u8; 3]; 4]) -> std::sync::Arc<[u8]> {
    let mut bmp = [0u8; 70];
    bmp[..2].copy_from_slice(b"BM");
    bmp[2] = 70;
    bmp[10] = 54;
    bmp[14] = 40;
    bmp[18] = 2;
    bmp[22] = 2;
    bmp[26] = 1;
    bmp[28] = 24;
    for (i, [r, g, b]) in colors.into_iter().enumerate() {
        let offset = 54 + (i / 2) * 8 + (i % 2) * 3;
        bmp[offset..offset + 3].copy_from_slice(&[b, g, r]);
    }
    std::sync::Arc::from(&bmp[..])
}
