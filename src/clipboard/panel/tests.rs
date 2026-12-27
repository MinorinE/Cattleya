use super::*;
use super::text::{prepare_preview, sanitize_single_line, MAX_NOTE_CHARS, MAX_PREVIEW_CHARS};
use crate::clipboard::image::ClipImage;
use crate::render::{contrast_ratio, Image};
use std::rc::Rc;
use windows::Win32::Foundation::SIZE;

const SCALES: [f32; 4] = [1.0, 1.25, 1.5, 2.0];

fn text_clip(id: u64, text: &str, pinned: bool) -> Clip {
    Clip {
        id,
        payload: Payload::Text(text.to_owned()),
        pinned,
    }
}

fn image_clip(id: u64, w: u32, h: u32, pixel: u32, pinned: bool) -> Clip {
    Clip {
        id,
        payload: Payload::Image(Rc::new(ClipImage {
            width: w,
            height: h,
            hash: id,
            png: Box::new([id as u8]),
            thumbnail: Image {
                w: 24,
                h: 16,
                pixels: vec![pixel; 24 * 16],
            },
        })),
        pinned,
    }
}

fn rect_center(r: RectF) -> (i32, i32) {
    (((r.left + r.right) * 0.5).floor() as i32, ((r.top + r.bottom) * 0.5).floor() as i32)
}

fn first_inside(edge: f32) -> i32 {
    (edge - 0.5).ceil() as i32
}

fn last_inside(edge: f32) -> i32 {
    let candidate = (edge - 0.5).floor() as i32;
    if (candidate as f32 + 0.5) >= edge {
        candidate - 1
    } else {
        candidate
    }
}

fn render_pixels(view: &View<'_>, scale: f32) -> Result<(SIZE, Vec<u32>)> {
    let size = SIZE {
        cx: (WIDTH as f32 * scale).round() as i32,
        cy: (HEIGHT as f32 * scale).round() as i32,
    };
    unsafe {
        let mut dib = Dib::new(size)?;
        // Fill with sentinel pixels first to confirm draw() clears the whole DIB.
        dib.as_slice_mut().fill(0xdead_beef);
        view.draw(&mut dib, scale)?;
        Ok((size, dib.as_slice_mut().to_vec()))
    }
}

fn rect_slice_differs(a: &[u32], b: &[u32], stride: i32, area: RectF) -> bool {
    let x0 = (area.left.floor() as i32).max(0);
    let y0 = (area.top.floor() as i32).max(0);
    let x1 = (area.right.ceil() as i32).min(stride);
    let y1 = (area.bottom.ceil() as i32).min((a.len() as i32) / stride);
    for y in y0..y1 {
        let row = (y * stride) as usize;
        for x in x0..x1 {
            let idx = row + x as usize;
            if a[idx] != b[idx] {
                return true;
            }
        }
    }
    false
}

#[test]
fn hit_regions_and_edges_align_at_100_125_150_200_percent() {
    let clips = [
        text_clip(1, "第一条置顶文本", true),
        image_clip(2, 1920, 1080, 0xffff_2222, false),
        text_clip(3, "第三条普通文本", false),
        text_clip(4, "第四条普通文本", false),
    ];
    let view = View {
        clips: &clips,
        first: 0,
        selected: 0,
        hover: None,
        note: None,
        light: false,
    };

    for scale in SCALES {
        let g = Layout::new(&view, scale).expect("valid layout");
        let w = (WIDTH as f32 * scale).round() as i32;
        let h = (HEIGHT as f32 * scale).round() as i32;
        assert_eq!((g.panel.right as i32, g.panel.bottom as i32), (w, h));

        // Outside panel boundaries.
        for (x, y) in [(-1, 0), (0, -1), (w, 0), (0, h), (w, h), (w - 1, h)] {
            assert_eq!(view.hit(x, y, scale), None, "outside ({x},{y}) at {scale}");
        }

        // Close button edges and outside neighbors.
        let (cx, cy) = rect_center(g.close);
        assert_eq!(view.hit(cx, cy, scale), Some(Hit::Close));
        let cl = first_inside(g.close.left);
        let cr = last_inside(g.close.right);
        let ct = first_inside(g.close.top);
        let cb = last_inside(g.close.bottom);
        assert_eq!(view.hit(cl, ct, scale), Some(Hit::Close));
        assert_eq!(view.hit(cr, cb, scale), Some(Hit::Close));
        assert_eq!(view.hit(cl - 1, cy, scale), None);
        assert_eq!(view.hit(cr + 1, cy, scale), None);
        assert_eq!(view.hit(cx, ct - 1, scale), None);
        assert_eq!(view.hit(cx, cb + 1, scale), None);

        // Clear button edges and outside neighbors.
        let (qx, qy) = rect_center(g.clear);
        assert_eq!(view.hit(qx, qy, scale), Some(Hit::Clear));
        let ql = first_inside(g.clear.left);
        let qr = last_inside(g.clear.right);
        let qt = first_inside(g.clear.top);
        let qb = last_inside(g.clear.bottom);
        assert_eq!(view.hit(ql, qt, scale), Some(Hit::Clear));
        assert_eq!(view.hit(qr, qb, scale), Some(Hit::Clear));
        assert_eq!(view.hit(ql - 1, qy, scale), None);
        assert_eq!(view.hit(qr + 1, qy, scale), None);
        assert_eq!(view.hit(qx, qt - 1, scale), None);
        assert_eq!(view.hit(qx, qb + 1, scale), None);

        // Every visible row: Pick, Pin, Delete, edges and inter-row gap.
        for (slot, row) in g.rows.iter().enumerate() {
            let row = row.expect("visible row");
            assert_eq!(row.index, slot);

            let (px, py) = rect_center(row.content);
            assert_eq!(view.hit(px, py, scale), Some(Hit::Pick(slot)));
            assert_eq!(
                view.hit(first_inside(row.card.left), first_inside(row.card.top), scale),
                Some(Hit::Pick(slot))
            );
            assert_eq!(
                view.hit(first_inside(row.card.left) - 1, py, scale),
                None,
                "left outer margin at {scale}"
            );
            assert_eq!(
                view.hit(last_inside(row.card.right) + 1, py, scale),
                None,
                "right outer margin at {scale}"
            );

            let (pin_x, pin_y) = rect_center(row.pin);
            assert_eq!(view.hit(pin_x, pin_y, scale), Some(Hit::Pin(slot)));
            assert_eq!(
                view.hit(first_inside(row.pin.left), first_inside(row.pin.top), scale),
                Some(Hit::Pin(slot))
            );
            assert_eq!(
                view.hit(last_inside(row.pin.right), last_inside(row.pin.bottom), scale),
                Some(Hit::Pin(slot))
            );

            let (del_x, del_y) = rect_center(row.delete);
            assert_eq!(view.hit(del_x, del_y, scale), Some(Hit::Delete(slot)));
            assert_eq!(
                view.hit(first_inside(row.delete.left), first_inside(row.delete.top), scale),
                Some(Hit::Delete(slot))
            );
            assert_eq!(
                view.hit(last_inside(row.delete.right), last_inside(row.delete.bottom), scale),
                Some(Hit::Delete(slot))
            );

            // Gap between Pin and Delete stays inside card -> Pick.
            let between_x = ((row.pin.right + row.delete.left) * 0.5).floor() as i32;
            assert_eq!(view.hit(between_x, pin_y, scale), Some(Hit::Pick(slot)));

            // Gap between adjacent rows misses.
            if slot + 1 < ROWS {
                let next = g.rows[slot + 1].expect("next row");
                let gap_y = ((row.card.bottom + next.card.top) * 0.5).floor() as i32;
                assert_eq!(view.hit(px, gap_y, scale), None, "row gap {slot} at {scale}");
            }
        }

        // Footer and header title do not produce false hits.
        let (fx, fy) = rect_center(g.footer);
        assert_eq!(view.hit(fx, fy, scale), None);
        let (tx, ty) = rect_center(g.title);
        assert_eq!(view.hit(tx, ty, scale), None);
    }

    for bad_scale in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(view.hit(50, 80, bad_scale), None);
    }
}

#[test]
fn scrolled_indices_map_to_absolute_clip_positions_and_clamp_safely() {
    let clips: Vec<Clip> = (0..10)
        .map(|i| text_clip(i as u64 + 1, &format!("条目 #{i}"), i < 2))
        .collect();

    for scale in SCALES {
        for (requested_first, expected_first) in [(0, 0), (1, 1), (3, 3), (6, 6), (99, 6)] {
            let view = View {
                clips: &clips,
                first: requested_first,
                selected: expected_first,
                hover: None,
                note: None,
                light: false,
            };
            let g = Layout::new(&view, scale).expect("valid layout");
            assert_eq!(g.first, expected_first);
            assert_eq!(g.visible, ROWS);
            for (slot, entry) in g.rows.iter().enumerate() {
                let abs = expected_first + slot;
                let row = entry.expect("row");
                assert_eq!(row.index, abs);
                let (px, py) = rect_center(row.content);
                let (nx, ny) = rect_center(row.pin);
                let (dx, dy) = rect_center(row.delete);
                assert_eq!(view.hit(px, py, scale), Some(Hit::Pick(abs)));
                assert_eq!(view.hit(nx, ny, scale), Some(Hit::Pin(abs)));
                assert_eq!(view.hit(dx, dy, scale), Some(Hit::Delete(abs)));
            }
        }
    }

    // Fewer than ROWS clips leave trailing slots empty and un-hittable.
    let short = &clips[..2];
    let short_view = View {
        clips: short,
        first: 5,
        selected: 0,
        hover: None,
        note: None,
        light: true,
    };
    let g = Layout::new(&short_view, 1.0).expect("valid layout");
    assert_eq!(g.first, 0);
    assert_eq!(g.visible, 2);
    assert!(g.rows[2].is_none() && g.rows[3].is_none());
    let slot2_y = (LIST_TOP + 2.0 * (ROW_H + ROW_GAP) + ROW_H * 0.5) as i32;
    assert_eq!(short_view.hit(120, slot2_y, 1.0), None);
}

#[test]
fn empty_and_all_pinned_lists_disable_clear_but_preserve_close() {
    let empty = View {
        clips: &[],
        first: 0,
        selected: 0,
        hover: None,
        note: None,
        light: false,
    };
    let g = Layout::new(&empty, 1.0).expect("valid layout");
    assert!(!g.can_clear);
    let (cx, cy) = rect_center(g.close);
    let (qx, qy) = rect_center(g.clear);
    assert_eq!(empty.hit(cx, cy, 1.0), Some(Hit::Close));
    assert_eq!(empty.hit(qx, qy, 1.0), None);
    assert_eq!(empty.hit(120, 120, 1.0), None);

    let all_pinned = [
        text_clip(1, "已置顶 A", true),
        text_clip(2, "已置顶 B", true),
    ];
    let pinned_view = View {
        clips: &all_pinned,
        first: 0,
        selected: 1,
        hover: Some(Hit::Clear),
        note: None,
        light: true,
    };
    let gp = Layout::new(&pinned_view, 1.25).expect("valid layout");
    assert!(!gp.can_clear);
    let (cx, cy) = rect_center(gp.close);
    let (qx, qy) = rect_center(gp.clear);
    assert_eq!(pinned_view.hit(cx, cy, 1.25), Some(Hit::Close));
    assert_eq!(pinned_view.hit(qx, qy, 1.25), None);
    let row0 = gp.rows[0].expect("row 0");
    let (px, py) = rect_center(row0.pin);
    assert_eq!(pinned_view.hit(px, py, 1.25), Some(Hit::Pin(0)));
}

#[test]
fn draw_renders_valid_premultiplied_frames_across_scales_themes_and_payloads() -> Result<()> {
    let clips = [
        text_clip(1, "置顶短文本", true),
        text_clip(2, "第一行内容\r\n第二行内容，展示两行折行和省略效果以及超长尾部内容截断测试\r\n第三行隐藏", false),
        image_clip(3, 1280, 720, 0xff18_d840, false),
        text_clip(4, &"超长无换行字符串ABC123".repeat(40), false),
    ];

    for scale in SCALES {
        let dark = View {
            clips: &clips,
            first: 0,
            selected: 1,
            hover: Some(Hit::Pick(2)),
            note: None,
            light: false,
        };
        let light = View { light: true, ..dark };

        let (size, dark_px) = render_pixels(&dark, scale)?;
        let (_, light_px) = render_pixels(&light, scale)?;
        assert_ne!(dark_px, light_px, "light and dark themes must differ at {scale}");

        for pixels in [&dark_px, &light_px] {
            // Rounded outer corners are cleared to transparent.
            assert_eq!(pixels[0], 0, "top-left corner must be transparent at {scale}");
            assert_eq!(pixels[size.cx as usize - 1], 0, "top-right corner must be transparent");
            assert_eq!(pixels[pixels.len() - 1], 0, "bottom-right corner must be transparent");
            // Premultiplied alpha invariant holds for every pixel.
            for &p in pixels {
                let a = p >> 24;
                assert!(((p >> 16) & 255) <= a && ((p >> 8) & 255) <= a && (p & 255) <= a);
            }
        }

        // Verify the bright green image thumbnail actually painted inside row 2.
        let g = Layout::new(&dark, scale).expect("layout");
        let row2 = g.rows[2].expect("image row");
        let mid_y = ((row2.content.top + row2.content.bottom) * 0.5).floor() as usize;
        let thumb_x = (row2.content.left + 20.0 * scale).floor() as usize;
        let sample = dark_px[mid_y * size.cx as usize + thumb_x];
        let (r, g_ch, b) = ((sample >> 16) & 255, (sample >> 8) & 255, sample & 255);
        assert!(g_ch > 150 && g_ch > r + 80 && g_ch > b + 80, "expected green thumbnail pixel, got {sample:#010x}");

        // Empty state with selected = 0 renders cleanly without panic.
        let empty = View {
            clips: &[],
            first: 0,
            selected: 0,
            hover: None,
            note: None,
            light: false,
        };
        let (_, empty_px) = render_pixels(&empty, scale)?;
        assert_eq!(empty_px[0], 0);
        assert_ne!(empty_px, dark_px);
    }

    // Invalid scale fails cleanly instead of panicking.
    let empty = View::default();
    unsafe {
        let mut dib = Dib::new(SIZE { cx: WIDTH, cy: HEIGHT })?;
        assert!(empty.draw(&mut dib, 0.0).is_err());
        assert!(empty.draw(&mut dib, -1.5).is_err());
        assert!(empty.draw(&mut dib, f32::NAN).is_err());
    }
    Ok(())
}

#[test]
fn draw_distinguishes_selection_hover_overflow_scroll_and_note() -> Result<()> {
    let clips: Vec<Clip> = (0..8)
        .map(|i| text_clip(i as u64 + 1, &format!("历史记录条目 {i}"), i == 0))
        .collect();

    let base = View {
        clips: &clips[..4],
        first: 0,
        selected: 0,
        hover: None,
        note: None,
        light: false,
    };
    let (size, base_px) = render_pixels(&base, 1.0)?;
    let g_base = Layout::new(&base, 1.0).expect("layout");
    let row1 = g_base.rows[1].expect("row 1");

    // Hover vs Selected vs Selected+Hover on row 1 are all distinct.
    let (_, hover_px) = render_pixels(&View { hover: Some(Hit::Pick(1)), ..base }, 1.0)?;
    let (_, sel_px) = render_pixels(&View { selected: 1, ..base }, 1.0)?;
    let (_, both_px) = render_pixels(&View { selected: 1, hover: Some(Hit::Pick(1)), ..base }, 1.0)?;
    assert!(rect_slice_differs(&base_px, &hover_px, size.cx, row1.card));
    assert!(rect_slice_differs(&base_px, &sel_px, size.cx, row1.card));
    assert!(rect_slice_differs(&hover_px, &sel_px, size.cx, row1.card));
    assert!(rect_slice_differs(&sel_px, &both_px, size.cx, row1.card));

    // Action button hovers visibly update their button regions.
    let row0 = g_base.rows[0].expect("row 0");
    for (hit, region) in [
        (Hit::Pin(0), row0.pin),
        (Hit::Delete(0), row0.delete),
        (Hit::Clear, g_base.clear),
        (Hit::Close, g_base.close),
    ] {
        let (_, px) = render_pixels(&View { hover: Some(hit), ..base }, 1.0)?;
        assert!(rect_slice_differs(&base_px, &px, size.cx, region), "hover {hit:?} must be visible");
    }

    // Overflow renders a scrollbar & header counter; scrolling moves the thumb.
    let overflow_top = View { clips: &clips, first: 0, selected: 0, hover: None, note: None, light: false };
    let overflow_bot = View { first: 4, selected: 4, ..overflow_top };
    let g_top = Layout::new(&overflow_top, 1.0).expect("overflow top");
    let g_bot = Layout::new(&overflow_bot, 1.0).expect("overflow bot");
    let track = g_top.scroll_track.expect("scrollbar track");
    let thumb_top = g_top.scroll_thumb.expect("top thumb");
    let thumb_bot = g_bot.scroll_thumb.expect("bottom thumb");
    assert!(thumb_bot.top > thumb_top.top);

    let (_, top_px) = render_pixels(&overflow_top, 1.0)?;
    let (_, bot_px) = render_pixels(&overflow_bot, 1.0)?;
    assert!(rect_slice_differs(&base_px, &top_px, size.cx, track));
    assert!(rect_slice_differs(&top_px, &bot_px, size.cx, track));

    // Footer error/status note replaces the default keyboard hint.
    let (_, note_px) = render_pixels(&View { note: Some("写入剪贴板失败，请重试"), ..base }, 1.0)?;
    assert!(rect_slice_differs(&base_px, &note_px, size.cx, g_base.footer));
    Ok(())
}

#[test]
fn preview_sanitization_and_theme_contrast_meet_wcag_targets() {
    assert_eq!(prepare_preview(""), (String::new(), false));
    assert_eq!(prepare_preview("  \t\r\n  "), (String::new(), false));
    assert_eq!(prepare_preview("  第一行  \r\n\r\n  第二行  "), ("第一行\n第二行".to_owned(), false));
    assert_eq!(prepare_preview("一\n二\n三"), ("一\n二".to_owned(), true));
    assert_eq!(prepare_preview("a\tb\u{202E}c"), ("a b c".to_owned(), false));

    let huge = "字".repeat(10_000);
    let (bounded, truncated) = prepare_preview(&huge);
    assert!(truncated);
    assert_eq!(bounded.chars().count(), MAX_PREVIEW_CHARS);

    let long_note = sanitize_single_line(&format!("错误\n{}", "x".repeat(200)), MAX_NOTE_CHARS);
    assert!(long_note.ends_with('…'));
    assert!(!long_note.contains('\n'));
    assert_eq!(long_note.chars().count(), MAX_NOTE_CHARS + 1);

    for light in [false, true] {
        let p = palette(light);
        for surface in [p.bg, p.card, p.card_hover, p.card_selected, p.card_selected_hover] {
            assert!(contrast_ratio(p.fg, surface) >= 7.0, "light={light} fg vs {surface:#08x}");
            assert!(contrast_ratio(p.muted, surface) >= 4.5, "light={light} muted vs {surface:#08x}");
        }
        for surface in [p.bg, p.card, p.card_selected, p.card_selected_hover] {
            assert!(contrast_ratio(p.accent, surface) >= 4.5, "light={light} accent vs {surface:#08x}");
        }
        for surface in [p.bg, p.card, p.card_hover] {
            assert!(contrast_ratio(p.danger, surface) >= 4.5, "light={light} danger vs {surface:#08x}");
        }
        assert!(contrast_ratio(p.note, p.bg) >= 4.5, "light={light} note vs bg");
    }
}
