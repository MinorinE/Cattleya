//! One local-space meter for the cards, the island and the folded strip.
use super::animation::Animation;
use super::layout::{lerp, smooth};
use super::surface::{rect, RectF, Surface};
use crate::config::SpectrumStyle;

pub(super) fn draw(
    surf: &mut Surface<'_>, style: SpectrumStyle, a: &Animation, area: RectF, rgb: u32, alpha: f32,
) {
    if style == SpectrumStyle::Curve {
        // shade() takes client pixels, including the portrait/compact card transform.
        let (r, _, _) = surf.overlay(area, 1.0);
        let h = r.bottom - r.top;
        let stroke = (h * 0.05).max(0.65);
        surf.shade(r, rgb, |x, y| {
            let u = ((x - r.left) * 11.0 / (r.right - r.left)).clamp(0.0, 11.0);
            let i = (u as usize).min(10);
            let level = lerp(a.bands[i].value, a.bands[i + 1].value, smooth(u - i as f32));
            let dy = y - (r.bottom - stroke - (h - stroke * 2.0) * level / 22.0);
            let line = (stroke + 0.5 - dy.abs()).clamp(0.0, 1.0);
            let glow = (1.0 - dy.abs() / (stroke * 5.0)).max(0.0);
            let fill = if dy > 0.0 { 0.26 * (r.bottom - y) / h } else { 0.0 };
            alpha * (line + 0.32 * glow * glow + fill).clamp(0.0, 1.0)
        });
        return;
    }

    let w = area.right - area.left;
    let h = area.bottom - area.top;
    // The square island slot has room for four groups of three bands.
    let group = if w < 1.5 * h { 3 } else { 1 };
    let pitch = w / (12.0 / group as f32 - 0.5);
    let cy = (area.top + area.bottom) * 0.5;
    for (i, bands) in a.bands.chunks_exact(group).enumerate() {
        let x = area.left + i as f32 * pitch;
        let value = bands.iter().map(|b| b.value).fold(2.0, f32::max);
        let height = h * value / 22.0;
        if style == SpectrumStyle::Dots {
            let peak = a.peaks[i * group..(i + 1) * group].iter().copied().fold(value, f32::max);
            let r = (pitch * 0.22).min(h * 0.08);
            let cx = x + pitch * 0.25;
            let top = area.bottom - (h * peak / 22.0).clamp(r, h - r);
            let mut y = area.bottom - r;
            while y >= area.bottom - height && y - top > 2.0 * r {
                surf.fill_circle(cx, y, r, rgb, alpha * 0.78);
                y -= 2.7 * r;
            }
            surf.fill_circle(cx, top, r, rgb, alpha);
        } else {
            let y = if style == SpectrumStyle::Mirror { cy - height * 0.5 } else { area.bottom - height };
            surf.fill_rounded_rect(rect(x, y, x + pitch * 0.5, y + height), pitch * 0.25, rgb, alpha);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::Dib;
    use windows::Win32::Foundation::SIZE;

    #[test]
    fn all_four_styles_are_distinct_and_mirror_is_symmetric_in_client_pixels() -> windows::core::Result<()> {
        let mut a = Animation::new();
        for (i, band) in a.bands.iter_mut().enumerate() {
            band.value = 4.0 + i as f32;
        }
        let mut dib = unsafe { Dib::new(SIZE { cx: 80, cy: 32 })? };
        let mut surf = unsafe { Surface::new(&mut dib) };
        surf.set_transform(1.0, 5.0, 5.0);
        let mut frames: Vec<Vec<u32>> = Vec::new();
        for style in SpectrumStyle::ALL {
            surf.clear();
            draw(&mut surf, style, &a, rect(0., 0., 69., 22.), 0xffffff, 0.8);
            let pixels = surf.pixels();
            assert!(pixels.iter().any(|&p| p != 0));
            assert!(pixels[..80 * 5].iter().all(|&p| p == 0));
            if style == SpectrumStyle::Mirror {
                let rows = pixels.as_chunks::<80>().0.iter();
                assert!(rows.clone().eq(rows.rev()));
            }
            assert!(!frames.iter().any(|f| f.as_slice() == pixels));
            frames.push(pixels.to_vec());
        }
        Ok(())
    }
}
