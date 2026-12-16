use super::animation::VolumeHud;
use super::layout::{island_scale_ratio, lerp, mini_scale_ratio, smooth};
use super::surface::{lerp_rgb, rect, rrect_sdf, RectF, Surface};
use super::{rasterize_text, text, Cache, CardManifest, ThemePalette};
use crate::config::{Config, DockMode};
use std::f32::consts::FRAC_1_SQRT_2;
use windows::core::{w, Result};
use windows::Win32::Graphics::DirectWrite::{IDWriteFactory2, DWRITE_FONT_WEIGHT_BOLD};

#[derive(Clone, Copy)]
pub(super) struct VolumeLayout {
    plate: RectF,
    unit: f32,
    open: f32,
    cx: f32,
    cy: f32,
    half: f32,
    radius: f32,
    stacked: bool,
    folded: bool,
}

impl VolumeLayout {
    pub(super) fn new(hud: &VolumeHud, c: &Config, plan: &CardManifest) -> Self {
        let plate = RectF::from(plan.bounds);
        let (s, m) = (plan.pose.scale, plan.pose.morph);
        let open = smooth((m - 0.15) / 0.55);
        let folded_scale = match c.dock_mode {
            DockMode::Island | DockMode::IslandTop => s * island_scale_ratio(c, s),
            d if d.is_mini() => s * mini_scale_ratio(c),
            _ => s,
        };
        let unit = lerp(folded_scale, s, open);
        let width = plate.right - plate.left;
        let height = plate.bottom - plate.top;
        let cx = (plate.left + plate.right) * 0.5;
        let top = plan.tabs.first().map_or(plate.top, |(_, tab)| tab.bottom);
        let radius = 13.0 * unit;
        let stacked = width < 116.0 * unit;
        let center = plate.top + 0.5 * height;
        let slide = top + radius + (2.0 + 4.0 * hud.visibility) * unit;
        let cy = if stacked { center } else { lerp(center, slide.min(plate.bottom - radius - unit), open) };
        let mut half = (width * 0.5 - 3.0 * unit).min(127.0 * unit);
        if open > 0.0 && !stacked {
            let mut room = (width * 0.5 - 16.0 * unit).min(94.0 * unit);
            if let super::modules::Body::Music(layout) = &plan.body {
                if let Some(fav) = layout.favorite {
                    let (k, x, y) = layout.transform;
                    if m >= 0.60 && y + k * fav.top < cy + radius {
                        room = room.min(x + k * fav.left - cx - 7.0 * unit);
                    }
                }
            }
            half = lerp(half, room, open);
        }
        Self { plate, unit, open, cx, cy, half, radius, stacked, folded: m < 0.90 }
    }

    pub(super) fn blocks(self, x: i32, y: i32) -> bool {
        let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
        if x < self.plate.left || x >= self.plate.right || y < self.plate.top || y >= self.plate.bottom {
            return false;
        }
        // Folded captions (including notification badges) are replaced by the HUD.
        if self.folded || self.stacked { return true; }
        rrect_sdf(x, y, self.cx, self.cy, (self.half - self.radius).max(0.0), 0.0, self.radius) <= 0.0
    }
}

impl Cache {
    pub(super) unsafe fn draw_volume(&mut self, surf: &mut Surface<'_>, hud: &VolumeHud,
        c: &Config, colors: &ThemePalette, layout: VolumeLayout, write: &IDWriteFactory2) -> Result<()> {
        let VolumeLayout { plate, unit, open, cx, cy, half, radius, stacked, .. } = layout;
        let height = plate.bottom - plate.top;
        surf.set_clip(plate);
        if open > 0.0 && !stacked {
            let pill = rect(cx - half, cy - radius, cx + half, cy + radius);
            surf.set_opacity(hud.visibility * open);
            let shadow = RectF { top: pill.top + 1.5 * unit, bottom: pill.bottom + 1.5 * unit, ..pill };
            surf.shade(shadow.inset(-4.0 * unit), 0, |x, y| {
                let d = rrect_sdf(x, y, cx, cy + 1.5 * unit, half - radius, 0.0, radius);
                0.19 * (1.0 - smooth(d / (4.0 * unit)))
            });
            surf.draw_card_plate(pill, (radius, radius), 245, colors, c.surface_style);
        }
        surf.set_opacity(hud.visibility);
        let pct = (hud.displayed * 100.0).round() as usize;
        let quiet = hud.muted || pct == 0;
        let ink = if quiet { lerp_rgb(colors.fg, colors.mut_fg, 0.55) } else { colors.fg };
        let accent = if quiet { lerp_rgb(colors.ac, colors.mut_fg, 0.75) } else { colors.ac };
        let compact = height < 15.0 * unit || half < 60.0 * unit;
        let em = (if stacked { 10.0 * unit } else if compact { (11.0 * unit).min(height) } else { 13.0 * unit }).round();
        let pad = if compact { 5.0 } else { 10.0 } * unit;
        let icon = (if compact { 0.82 } else { 1.0 } * unit).min(height / 17.0);
        let (ix, iy) = if stacked { (cx, cy - 11.0 * unit) } else { (cx - half + pad + 10.0 * icon, cy) };
        let waves = (hud.displayed * 3.0).ceil() as usize;
        surf.shade(rect(ix - 11.0 * icon, iy - 8.5 * icon, ix + 11.0 * icon, iy + 8.5 * icon), ink, |x, y| {
            let u = (x - ix) / icon;
            let v = (y - iy) / icon;
            let stem = rrect_sdf(u, v, -7.0, 0.0, 1.4, 2.0, 0.85);
            let cone = (-6.0 - u).max(u + 1.2).max((v.abs() - 7.5 - u * 0.8) * 0.78);
            let mut d = stem.min(cone);
            if quiet {
                let slash = ((u + v).abs() * FRAC_1_SQRT_2).max((u - v).abs() * FRAC_1_SQRT_2 - 8.6);
                d = d.max(2.0 - slash).min(slash - 0.85);
            } else {
                let x = u + 2.0;
                let y = v.abs();
                for r in [4.0, 7.5, 11.0].into_iter().take(waves) {
                    let arc = if y <= 0.75 * x { (x.hypot(y) - r).abs() }
                        else { (x - 0.8 * r).hypot(y - 0.6 * r) };
                    d = d.min(arc - 0.78);
                }
            }
            (0.5 - d * icon).clamp(0.0, 1.0)
        });

        let pitch = 0.59 * em;
        let (left, right, y) = if stacked {
            (cx - 9.0 * unit, cx + 9.0 * unit, cy + 2.0 * unit)
        } else {
            (ix + 10.0 * icon + 7.0 * unit, cx + half - pad - 4.0 * pitch - 5.0 * unit, cy)
        };
        let r = (if compact { 1.65 } else { 2.5 } * unit).min(height * 0.21);
        let track = rect(left + hud.bump, y - r, right + hud.bump, y + r);
        surf.fill_rounded_rect(track, r, colors.fg, 0.15);
        let length = (right - left) * hud.displayed;
        if length > 0.0 {
            let cap = r.min(length * 0.5);
            let fill = rect(track.left, y - cap, track.left + length, y + cap);
            let low = lerp_rgb(accent, colors.card, 0.21);
            let high = lerp_rgb(accent, colors.fg, 0.28);
            surf.fill_linear_gradient(fill, cap, (fill.left, y), (fill.right, y),
                &[(low, 1.0), (accent, 1.0), (high, 1.0)], if quiet { 0.60 } else { 1.0 });
            surf.fill_rounded_rect(rect(fill.left + cap, fill.top + cap * 0.25, fill.right - cap, fill.top + cap * 0.62),
                cap * 0.2, 0xffffff, 0.24);
        }

        if self.volume_digits.as_ref().is_none_or(|(size, _)| *size != em) {
            let fmt = text::font(write, w!("Consolas"), None, em, DWRITE_FONT_WEIGHT_BOLD, true)?;
            let mut digits: [super::GlyphMask; 11] = Default::default();
            for (slot, glyph) in digits.iter_mut().zip("0123456789%".chars()) {
                *slot = rasterize_text(write, &glyph.to_string(), &fmt, em, 1.5 * em)?;
            }
            self.volume_digits = Some((em, digits));
        }
        if let Some((_, digits)) = &self.volume_digits {
            let count = if pct == 100 { 4 } else if pct >= 10 { 3 } else { 2 };
            let (end, line) = if stacked { (cx + count as f32 * pitch * 0.5, cy + 13.0 * unit) } else { (cx + half - pad, cy) };
            for (i, index) in [10, pct % 10, pct / 10 % 10, pct / 100].into_iter().take(count).enumerate() {
                let mask = &digits[index];
                let x = end - (i as f32 + 0.5) * pitch - em * 0.5;
                surf.draw_mask(mask, x, line - mask.y as f32 - mask.h as f32 * 0.5, plate, ink, 1.0);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{physical_size, ActiveModule, Dib, ModuleView, Renderer};
    use std::time::{Duration, Instant};

    #[test]
    fn volume_blocks_covered_shelf_clear_and_folded_badges_not_uncovered_tabs() {
        use crate::render::ModuleHit;
        let now = Instant::now();
        let mut hud = VolumeHud::default();
        hud.trigger(crate::audio::VolumeState { previous: 0.4, level: 0.5, muted: false }, 1, now);
        hud.sample(now + Duration::from_millis(300));
        let c = Config { dock_mode: DockMode::Floating, width: 224, ..Default::default() };
        let shelf = [crate::shelf::Row { id: 1, item: crate::shelf::Item::Text("fixture".into()) }];
        let plan = CardManifest::sample(&c, ActiveModule::Shelf, 1.0, 1.0, 0.0,
            ModuleView { shelf: &shelf, ..Default::default() });
        let layout = VolumeLayout::new(&hud, &c, &plan);
        assert_eq!(plan.action(180, 45).map(|action| action.hit), Some(ModuleHit::ShelfClear));
        assert!(layout.blocks(180, 45));
        assert!(plan.control(95, 10).is_some());
        assert!(!layout.blocks(95, 10));
        let c = Config { dock_mode: DockMode::IslandTop, enable_notifications: true, ..c };
        let plan = CardManifest::sample(&c, ActiveModule::Notifications, 1.0, 0.0, 0.0, ModuleView::default());
        let r = plan.bounds;
        assert!(VolumeLayout::new(&hud, &c, &plan).blocks((r.left + r.right) / 2, (r.top + r.bottom) / 2));
    }

    #[test]
    fn published_volume_frame_blocks_shelf_clear_until_the_overlay_disappears() -> Result<()> {
        use windows::Win32::Foundation::{HINSTANCE, LPARAM, WPARAM};
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*};
        use crate::shelf::{Item, Row, ROWS};
        let c = Config { dock_mode: DockMode::Floating, width: 224, ..Default::default() };
        crate::CONFIG.set(c.clone());
        crate::interaction::MODULE.set(ActiveModule::Shelf);
        let rows = std::rc::Rc::new(vec![Row { id: 1, item: Item::Text("fixture".into()) }]);
        ROWS.replace(rows.clone());
        unsafe {
            let instance = HINSTANCE::from(GetModuleHandleW(None)?);
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED, w!("STATIC"), None, WS_POPUP,
                -30000, -30000, 224, 126, None, None, instance, None)?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let dpi = GetDpiForWindow(hwnd);
            let scale = crate::render::effective_scale(&c, dpi);
            let x = (180.0 * scale).round() as i32;
            let y = (45.0 * scale).round() as i32;
            let l = LPARAM((x | y << 16) as isize);
            let mut renderer = Renderer::new(1.0)?;
            let now = Instant::now() - Duration::from_millis(300);
            renderer.volume.trigger(crate::audio::VolumeState { previous: 0.4, level: 0.5, muted: false }, 1, now);
            renderer.paint(hwnd, &c, dpi, None, None, true, false, ActiveModule::Shelf,
                ModuleView { shelf: &rows, ..Default::default() }, None, None)?;
            assert!(renderer.volume_blocks(x, y));
            crate::RENDERER.set(Some(renderer));
            let click = |msg| crate::interaction::pointer_message(hwnd, msg, WPARAM(0), l);
            assert!(click(WM_LBUTTONDOWN).is_some());
            assert!(!crate::interaction::pointer_busy());
            assert!(click(WM_LBUTTONUP).is_some());
            assert_eq!(ROWS.with(|slot| slot.borrow().len()), 1);
            crate::runtime::try_update_renderer(|r| r.volume = Default::default());
            crate::frame::redraw(hwnd)?;
            assert!(click(WM_LBUTTONDOWN).is_some());
            assert!(click(WM_LBUTTONUP).is_some());
            assert!(ROWS.with(|slot| slot.borrow().is_empty()));
            crate::frame::stop_timers(hwnd);
            crate::RENDERER.take();
            DestroyWindow(hwnd)?;
        }
        Ok(())
    }

    #[test]
    fn volume_stays_inside_the_plate_and_clear_of_music_controls() -> Result<()> {
        let mut renderer = unsafe { Renderer::new(0.0)? };
        let start = Instant::now();
        renderer.volume.trigger(crate::audio::VolumeState { previous: 1.0, level: 1.0, muted: false }, 1, start);
        renderer.volume.sample(start + Duration::from_millis(300));
        for (dock_mode, morph, width) in [(DockMode::Strip, 0.0, 176), (DockMode::Island, 0.0, 176),
            (DockMode::IslandTop, 0.0, 176), (DockMode::Floating, 1.0, 176), (DockMode::Floating, 1.0, 224)] {
            let c = Config { dock_mode, width, enable_todo: true, strip_lyrics: false, strip_spectrum: false, ..Default::default() };
            let s = 1.25;
            let plan = CardManifest::sample(&c, ActiveModule::Music, s, morph, 0.0, ModuleView::default());
            let size = physical_size(&c, s);
            let mut dib = unsafe { Dib::new(size)? };
            let mut surf = unsafe { Surface::new(&mut dib) };
            surf.clear();
            unsafe {
                renderer.cache.draw_volume(&mut surf, &renderer.volume, &c, &ThemePalette::preset(c.theme),
                    VolumeLayout::new(&renderer.volume, &c, &plan), &renderer.write)?;
            }
            assert!(surf.pixels().iter().any(|&p| p != 0));
            for (i, &p) in surf.pixels().iter().enumerate() {
                if p == 0 { continue; }
                let (x, y) = (i as i32 % size.cx, i as i32 / size.cx);
                assert!(plan.contains(&c, x, y));
                assert!(plan.control(x, y).is_none());
            }
        }
        Ok(())
    }
}
