//! Configuration changes, unlike the normal L1/L2/L3 springs, can replace
//! both the anchor and the canvas. Only the shell moves in screen space.
use super::{layout::{lerp, mini_scale_ratio, smooth}, mini, rect, shape_ease, CardManifest,
    Config, Dib, DockMode, Renderer, Surface, ThemePalette};
use std::time::Instant;
use windows::core::Result;
use windows::Win32::Foundation::{HWND, POINT, RECT, SIZE};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shape {
    bounds: RECT,
    // top-left, top-right, bottom-left, bottom-right, in physical pixels.
    corners: [f32; 4],
}

impl Shape {
    pub(super) fn card(c: &Config, plan: &CardManifest) -> Self {
        let bounds = plan.bounds;
        let s = plan.pose.scale;
        let top = plan.geometry.r_top * s;
        let bottom = plan.geometry.r_bottom * s;
        let corners = if c.dock_mode.is_mini() && plan.pose.morph < 1. {
            let (a, b) = mini::Shape::new(c, bounds.into(), s * mini_scale_ratio(c)).radii(bottom, plan.pose.morph);
            if c.dock_mode == DockMode::MiniLeft { [b, a, b, a] } else { [a, b, a, b] }
        } else { [top, top, bottom, bottom] };
        Self { bounds, corners }
    }

    fn offset(self, x: i32, y: i32) -> Self {
        let r = self.bounds;
        Self { bounds: RECT { left: r.left + x, top: r.top + y, right: r.right + x, bottom: r.bottom + y }, ..self }
    }

    fn sample(self, to: Self, elapsed: f32) -> Option<(Self, f32)> {
        let phase = elapsed / 0.240;
        if phase >= 1.0 || self == to { return None; }
        let t = shape_ease(phase).min(1.);
        let px = |a: i32, b: i32| lerp(a as f32, b as f32, t).round() as i32;
        let (a, b) = (self.bounds, to.bounds);
        let bounds = RECT { left: px(a.left, b.left), top: px(a.top, b.top),
            right: px(a.right, b.right), bottom: px(a.bottom, b.bottom) };
        let corners = std::array::from_fn(|i| lerp(self.corners[i], to.corners[i], t));
        // Negative selects the old snapshot, positive the live new frame.
        let fade = if phase < 0.35 { -smooth(1. - phase / 0.35) } else { smooth((phase - 0.35) / 0.65) };
        Some((Self { bounds, corners }, fade))
    }
}

// The layered window retains the published pixels. For a settled music card
// we can reconstruct the old image on the rare configuration switch using
// the same inputs and cached masks, without sampling the player a second time.
pub(super) struct IdleFrame {
    config: Config,
    pose: super::CardPose,
    media: Option<std::sync::Arc<crate::smtc::MediaSnapshot>>,
}

pub(super) struct Switch {
    start: Instant,
    from: Shape,
    source: Dib,
    crop: RECT,
    canvas: Option<Dib>,
}

impl Renderer {
    pub(crate) fn switching(&self) -> bool { self.switch.is_some() }

    pub(crate) unsafe fn compact_idle_frame(&mut self, config: Config,
        media: Option<std::sync::Arc<crate::smtc::MediaSnapshot>>) {
        if self.switch.is_some() || self.volume.is_active() || self.cache.karaoke.time.is_some() { return; }
        if let Some(card) = &self.presented {
            let pose = card.pose;
            if pose.module != super::ActiveModule::Music || pose.morph != 1.0 { return; }
            self.idle_frame = Some(Box::new(IdleFrame { config, pose, media }));
            self.dib = None;
            self.cache.placeholder = None;
            return;
        }
        // Folded docks may contain a badge outside the music snapshot. Keep
        // their exact visible pixels, without the transparent expansion area.
        let (Some(shape), Some(dib)) = (self.last_shape, &mut self.dib) else { return };
        let r = shape.bounds;
        let size = SIZE { cx: r.right - r.left, cy: r.bottom - r.top };
        let stride = dib.size.cx as usize;
        if r.left < 0 || r.top < 0 || r.right > dib.size.cx || r.bottom > dib.size.cy
            || size.cx <= 0 || size.cy <= 0 || size.cx * size.cy * 2 > dib.size.cx * dib.size.cy {
            return;
        }
        // Allocation failure just keeps the original usable canvas.
        let Ok(mut compact) = Dib::new(size) else { return };
        let src = dib.as_slice_mut().chunks_exact(stride).skip(r.top as usize);
        for (to, from) in compact.as_slice_mut().chunks_exact_mut(size.cx as usize).zip(src) {
            to.copy_from_slice(&from[r.left as usize..r.right as usize]);
        }
        self.dib = Some(compact);
        self.cache.placeholder = None;
        self.mini_stamp = None;
    }

    pub(crate) unsafe fn begin_switch(&mut self, hwnd: HWND) -> Result<()> {
        // A second preview can arrive before the first frame. The unpainted
        // flight already owns the correct source; paint reads the latest target.
        if self.switch.as_ref().is_some_and(|flight| flight.canvas.is_none()) { return Ok(()); }
        let Some(last) = self.last_shape else { return Ok(()) };
        let mut win = RECT::default();
        GetWindowRect(hwnd, &mut win)?;
        if let Some(idle) = self.idle_frame.take() {
            let (cx, cy) = idle.pose.size;
            let mut source = Dib::new_with_budget(SIZE { cx, cy }, super::MAX_CARD_DIB_BYTES)?;
            let view = super::ModuleView { peek: idle.pose.peek, ..Default::default() };
            let plan = CardManifest::prepare(&idle.config, idle.pose, view);
            let fonts = self.fonts.as_ref().ok_or(windows::Win32::Foundation::E_FAIL)?;
            let ctx = super::card::DrawCtx { c: &idle.config, tokens: &self.theme.tokens(),
                fonts, write: &self.write, a: &self.animation };
            self.cache.draw(&mut Surface::new(&mut source), ctx, idle.media.as_deref(), view, &plan)?;
            self.dib = Some(source);
        }
        // On interruption take the last *presented* composite, not the target
        // currently being painted behind it. No stack of transition images.
        let source = match self.switch.take() {
            Some(flight) => flight.canvas,
            None => self.dib.take(),
        };
        if let Some(source) = source {
            let r = last.bounds;
            // The compact DIB starts at (0,0); the on-screen shape still uses
            // the window's original origin including all transparent margins.
            let crop = if (r.right - r.left, r.bottom - r.top) == (source.size.cx, source.size.cy) {
                RECT { right: source.size.cx, bottom: source.size.cy, ..Default::default() }
            } else { r };
            self.switch = Some(Switch { start: Instant::now(), from: last.offset(win.left, win.top),
                source, crop, canvas: None });
            self.mini_stamp = None;
            self.clear_static_cache();
        }
        Ok(())
    }
}

impl Switch {
    pub(super) unsafe fn present(
        &mut self, hwnd: HWND, target: (Shape, POINT), live: &mut Dib, c: &Config, tokens: &ThemePalette, now: Instant,
    ) -> Result<Option<Shape>> {
        let (shape, origin) = target;
        let to = shape.offset(origin.x, origin.y);
        let Some((frame, fade)) = self.from.sample(to, now.duration_since(self.start).as_secs_f32()) else {
            return Ok(None);
        };
        let at = POINT { x: frame.bounds.left, y: frame.bounds.top };
        let local = frame.offset(-at.x, -at.y);
        let (w, h) = (local.bounds.right, local.bounds.bottom);
        // Size for the larger endpoint, not the distance travelled. The rest
        // stays transparent. Normally a single temporary DIB per switch.
        let canvas = match &mut self.canvas {
            Some(dib) if dib.size.cx >= w && dib.size.cy >= h => dib,
            slot => {
                let size = SIZE { cx: w.max(to.bounds.right - to.bounds.left),
                    cy: h.max(to.bounds.bottom - to.bounds.top) };
                let Ok(dib) = Dib::new(size) else { return Ok(None) };
                slot.insert(dib)
            }
        };
        let (pixels, crop) = if fade < 0. { (&mut self.source, self.crop) } else { (live, shape.bounds) };
        composite(canvas, local, pixels, crop, fade.abs(), c, tokens);
        canvas.publish(hwnd, 255, Some(&at))?;
        Ok(Some(local))
    }
}

// Blend premultiplied pixels, not a scaled bitmap or a second opaque backdrop.
fn mix(a: u32, b: u32, weight: u32) -> u32 {
    let pair = |lo: u32, hi: u32| {
        let mask = 0x00ff00ff;
        (((lo & mask) * (256 - weight) + (hi & mask) * weight) >> 8) & mask
    };
    pair(a, b) | (pair(a >> 8, b >> 8) << 8)
}

unsafe fn composite(
    canvas: &mut Dib, local: Shape, image: &mut Dib, crop: RECT, fade: f32, c: &Config, tokens: &ThemePalette,
) {
    let (w, h) = (local.bounds.right, local.bounds.bottom);
    let mut surface = Surface::new(canvas);
    surface.clear();
    let r = local.corners;
    let plate = rect(0., 0., w as f32, h as f32);
    surface.set_clip(plate);
    surface.draw_card_plate(plate, (r[0].min(r[1]), r[2].min(r[3])), c.bg_alpha, tokens, c.surface_style);
    let (src_stride, stride) = (image.size.cx as usize, canvas.size.cx as usize);
    let src = image.as_slice_mut();
    let dst = canvas.as_slice_mut();
    let weight = (fade * 256.).round() as u32;
    let dx = crop.left + (crop.right - crop.left - w) / 2;
    let dy = crop.top + (crop.bottom - crop.top - h) / 2;
    let first = (crop.left - dx).max(0);
    let end = (crop.right - dx).min(w);
    for y in 0..h {
        let sy = y + dy;
        let row = &mut dst[y as usize * stride..][..w as usize];
        if (crop.top..crop.bottom).contains(&sy) {
            let start = sy as usize * src_stride + (first + dx) as usize;
            for (pixel, &color) in row[first as usize..end as usize].iter_mut().zip(&src[start..]) {
                *pixel = mix(*pixel, color, weight);
            }
        }
        // Clip to each interpolated corner, including a Mini's flat dock edge.
        let i = if y < h / 2 { 0 } else { 2 };
        let edge = y.min(h - 1 - y) as f32 + 0.5;
        for (right, &radius) in r[i..i + 2].iter().enumerate() {
            if edge >= radius { continue; }
            let inset = radius - (edge * (2. * radius - edge)).sqrt();
            for x in 0..(inset.ceil() as i32).min(w) {
                let slot = if right == 0 { x } else { w - 1 - x };
                let pixel = &mut row[slot as usize];
                *pixel = mix(*pixel, 0, ((inset - x as f32).min(1.) * 256.) as u32);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_uses_screen_coordinates_fades_and_stops() {
        let a = Shape { bounds: RECT { left: -800, top: 64, right: -536, bottom: 90 }, corners: [13.; 4] };
        let b = Shape { bounds: RECT { left: 320, top: 0, right: 660, bottom: 200 }, corners: [0.,0.,20.,20.] };
        assert_eq!(a.sample(b, 0.), Some((a, -1.)));
        let mut last = a;
        for ms in 1..240 {
            let Some((cur, alpha)) = a.sample(b, ms as f32 / 1000.) else { panic!("ended early") };
            assert!(cur.bounds.left >= last.bounds.left && cur.bounds.bottom >= last.bounds.bottom);
            assert!(cur.corners[0] <= last.corners[0] + 1e-5 && cur.corners[2] >= last.corners[2] - 1e-5);
            if ms == 84 { assert!(alpha.abs() < 0.001); }
            if ms < 84 { assert!(alpha < 0.); }
            if ms > 84 { assert!(alpha > 0.); }
            assert_eq!(cur.sample(a, 0.), Some((cur, -1.)));
            last = cur;
        }
        assert_eq!(last.bounds, b.bounds);
        assert!(a.sample(b, 0.240).is_none() && a.sample(a, 0.).is_none());
    }

    #[test]
    fn idle_music_rebuilds_identical_switch_pixels_even_after_hit_map_invalidation() -> Result<()> {
        use crate::render::{ActiveModule, ModuleView, Spring};
        use windows::core::w;
        use windows::Win32::Foundation::{E_FAIL, HINSTANCE};
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_POPUP};
        unsafe {
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED, w!("STATIC"), None, WS_POPUP,
                -500, -500, 320, 200, None, None, HINSTANCE::from(GetModuleHandleW(None)?), None)?;
            for deep in [false, true] {
                let c = Config { dock_mode: DockMode::Floating, enable_shelf: true, ..Default::default() };
                let mut r = Renderer::new(1.)?;
                if deep { r.depth = Spring::fixed(1., Instant::now()); }
                r.paint(hwnd, &c, 144, None, None, true, deep, ActiveModule::Music, ModuleView::default(), None, None)?;
                let original = r.dib.as_mut().ok_or(E_FAIL)?.as_slice_mut().to_vec();
                assert!(r.cache.placeholder.is_some());
                r.compact_idle_frame(c, None);
                assert!(r.dib.is_none() && r.cache.placeholder.is_none() && r.presented.is_some());
                r.clear_static_cache();
                r.begin_switch(hwnd)?;
                let source = &mut r.switch.as_mut().ok_or(E_FAIL)?.source;
                assert!(source.as_slice_mut() == original);
                assert!(r.idle_frame.is_none());
            }
            DestroyWindow(hwnd)?;
        }
        Ok(())
    }

    #[test]
    fn layered_switch_retargets_from_the_actual_frame_then_returns_to_idle() -> Result<()> {
        use crate::render::{ActiveModule, ModuleView, Pace};
        use windows::core::w;
        use windows::Win32::Foundation::{E_FAIL, HINSTANCE};
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_POPUP};
        unsafe {
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED, w!("STATIC"), None, WS_POPUP,
                -500, -500, 320, 200, None, None, HINSTANCE::from(GetModuleHandleW(None)?), None)?;
            let mut r = Renderer::new(0.)?;
            let mut c = Config { dock_mode: DockMode::Strip, ..Default::default() };
            let draw = |r: &mut Renderer, c: &Config| r.paint(hwnd, c, 96, None, None, false, false,
                ActiveModule::Music, ModuleView::default(), None, None);
            assert!(draw(&mut r, &c)? == Pace::Idle);
            let bounds = r.last_shape.ok_or(E_FAIL)?.bounds;
            let original = r.dib.as_mut().ok_or(E_FAIL)?;
            let mut expected = Vec::new();
            assert!(Surface::new(original).save_region(bounds, &mut expected));
            assert!(expected.len() * 2 < original.as_slice_mut().len());
            r.compact_idle_frame(c.clone(), None);
            assert_eq!(r.dib.as_mut().ok_or(E_FAIL)?.as_slice_mut(), expected);
            r.begin_switch(hwnd)?;
            let initial = r.switch.as_ref().ok_or(E_FAIL)?;
            assert_eq!(initial.crop, RECT { right: bounds.right - bounds.left,
                bottom: bounds.bottom - bounds.top, ..Default::default() });
            let start = initial.start;
            r.begin_switch(hwnd)?;
            assert_eq!(r.switch.as_ref().ok_or(E_FAIL)?.start, start);
            c.strip_spectrum = true;
            assert!(draw(&mut r, &c)? == Pace::High);
            assert!(r.presented.is_none() && r.switching());
            let mut win = RECT::default();
            GetWindowRect(hwnd, &mut win)?;
            let prior = r.last_shape.ok_or(E_FAIL)?.offset(win.left, win.top);
            r.begin_switch(hwnd)?;
            let flight = r.switch.as_mut().ok_or(E_FAIL)?;
            assert_eq!(flight.from, prior);
            flight.start -= std::time::Duration::from_millis(250);
            c.enable_lyrics = true;
            c.strip_lyrics = true;
            assert!(draw(&mut r, &c)? == Pace::Idle);
            assert!(!r.switching());
            let origin = crate::interaction::configured_origin(hwnd, &c, 96, 0., 0.)?;
            GetWindowRect(hwnd, &mut win)?;
            assert_eq!((win.left, win.top), (origin.x, origin.y));
            assert_eq!(r.last_shape.ok_or(E_FAIL)?.bounds, super::super::card_rect(&c, 0., 1.));
            r.begin_switch(hwnd)?;
            c.dock_mode = DockMode::Floating;
            c.enable_clipboard = true;
            r.reset_morph(true);
            r.switch.as_mut().ok_or(E_FAIL)?.start -= std::time::Duration::from_millis(250);
            let pace = r.paint(hwnd, &c, 96, None, None, true, false, ActiveModule::Clipboard,
                ModuleView::default(), None, None)?;
            assert!(pace == Pace::Idle && !r.switching());
            assert!(r.presented.is_some() && r.cache.list_key.is_some());
            r.begin_switch(hwnd)?;
            assert!(r.switching());
            r.release_modules();
            assert!(!r.switching() && r.dib.is_none() && r.presented.is_none());
            DestroyWindow(hwnd)?;
        }
        Ok(())
    }

    #[test]
    fn centered_content_is_not_resampled_or_leaked_beyond_corners() -> Result<()> {
        let mut canvas = unsafe { Dib::new(SIZE { cx: 40, cy: 32 })? };
        let mut image = unsafe { Dib::new(SIZE { cx: 26, cy: 20 })? };
        let c = Config::default();
        let tokens = ThemePalette::preset(c.theme);
        let shape = Shape { bounds: RECT { left: 0, top: 0, right: 18, bottom: 16 }, corners: [8.; 4] };
        unsafe {
            image.as_slice_mut().fill(0xff00ab00);
            image.as_slice_mut()[10 * 26 + 13] = 0xff123456;
            let crop = RECT { left: 1, top: 1, right: 25, bottom: 19 };
            composite(&mut canvas, shape, &mut image, crop, 1., &c, &tokens);
            let p = canvas.as_slice_mut();
            assert_eq!(p[0], 0);
            assert_eq!(p[8 * 40 + 9], 0xff123456);
            assert_eq!(p[8 * 40 + 10], 0xff00ab00);
            assert_eq!(p[8 * 40 + 18], 0);
        }
        Ok(())
    }
}
