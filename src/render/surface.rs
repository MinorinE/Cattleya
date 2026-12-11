use super::text::GlyphMask;
use windows::core::{Error, Result};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

pub(crate) const MAX_DIB_EDGE: i32 = 4096;
pub(crate) const MAX_DIB_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_CARD_DIB_BYTES: usize = 8 * 1024 * 1024;

pub(crate) fn check_dib_budget(size: SIZE, max_bytes: usize) -> Option<usize> {
    if size.cx <= 0 || size.cy <= 0 || size.cx > MAX_DIB_EDGE || size.cy > MAX_DIB_EDGE {
        return None;
    }
    let pixels = usize::try_from(size.cx)
        .ok()?
        .checked_mul(usize::try_from(size.cy).ok()?)?;
    let bytes = pixels.checked_mul(4)?;
    (bytes <= max_bytes && bytes <= isize::MAX as usize).then_some(pixels)
}

pub(crate) struct Dib {
    pub(crate) pixels: *mut u32,
    pub(crate) dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    pub(crate) size: SIZE,
}

impl Dib {
    pub(crate) unsafe fn new(size: SIZE) -> Result<Self> {
        Self::new_with_budget(size, MAX_DIB_BYTES)
    }

    pub(crate) unsafe fn new_with_budget(size: SIZE, max_bytes: usize) -> Result<Self> {
        if check_dib_budget(size, max_bytes).is_none() {
            return Err(Error::new(E_INVALIDARG, "DIB dimensions exceed budget"));
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.cx,
                biHeight: -size.cy,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return Err(Error::from_win32());
        }
        let mut pixels = std::ptr::null_mut();
        let bitmap = match CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut pixels, None, 0) {
            Ok(bitmap) => bitmap,
            Err(err) => {
                let _ = DeleteDC(dc);
                return Err(err);
            }
        };
        if pixels.is_null() {
            let _ = DeleteObject(bitmap);
            let _ = DeleteDC(dc);
            return Err(Error::new(E_FAIL, "Null DIB pixel pointer"));
        }
        let old = SelectObject(dc, bitmap);
        if old.is_invalid() {
            let _ = DeleteObject(bitmap);
            let _ = DeleteDC(dc);
            return Err(Error::new(E_FAIL, "Cannot select DIB"));
        }
        Ok(Self {
            dc,
            bitmap,
            old,
            size,
            pixels: pixels.cast(),
        })
    }

    pub(crate) unsafe fn as_slice_mut(&mut self) -> &mut [u32] {
        std::slice::from_raw_parts_mut(self.pixels, (self.size.cx as usize) * (self.size.cy as usize))
    }

    pub(crate) unsafe fn present_alpha(&self, hwnd: HWND, alpha: u8) -> Result<()> {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err(Error::from_win32());
        }
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let result = UpdateLayeredWindow(
            hwnd,
            screen,
            None,
            Some(&self.size),
            self.dc,
            Some(&POINT::default()),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        ReleaseDC(None, screen);
        result
    }
}
impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.dc);
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct RectF {
    pub(crate) left: f32,
    pub(crate) top: f32,
    pub(crate) right: f32,
    pub(crate) bottom: f32,
}

#[inline(always)]
pub(crate) fn rect(left: f32, top: f32, right: f32, bottom: f32) -> RectF {
    RectF { left, top, right, bottom }
}

pub(crate) struct Image {
    pub(crate) w: u32,
    pub(crate) h: u32,
    pub(crate) pixels: Vec<u32>,
}

#[inline(always)]
pub(super) fn div255(x: u32) -> u32 {
    (x + 128 + ((x + 128) >> 8)) >> 8
}

#[inline(always)]
fn pack_premul(r: u32, g: u32, b: u32, a: u32) -> u32 {
    let pr = div255(r * a);
    let pg = div255(g * a);
    let pb = div255(b * a);
    (a << 24) | (pr << 16) | (pg << 8) | pb
}

#[inline(always)]
fn blend_premul_over(dst: &mut u32, sa: u32, pr: u32, pg: u32, pb: u32) {
    if sa == 0 {
        return;
    }
    if sa >= 255 {
        *dst = (255u32 << 24) | (pr << 16) | (pg << 8) | pb;
        return;
    }
    let inv = 255 - sa;
    let d = *dst;
    let da = d >> 24;
    let dr = (d >> 16) & 255;
    let dg = (d >> 8) & 255;
    let db = d & 255;
    let oa = (sa + div255(da * inv)).min(255);
    let or = (pr + div255(dr * inv)).min(255);
    let og = (pg + div255(dg * inv)).min(255);
    let ob = (pb + div255(db * inv)).min(255);
    *dst = (oa << 24) | (or << 16) | (og << 8) | ob;
}

#[inline(always)]
fn blend_over(dst: &mut u32, sr: u32, sg: u32, sb: u32, a8: u32) {
    if a8 == 0 {
        return;
    }
    if a8 >= 255 {
        *dst = 0xff00_0000 | (sr << 16) | (sg << 8) | sb;
        return;
    }
    let pr = div255(sr * a8);
    let pg = div255(sg * a8);
    let pb = div255(sb * a8);
    blend_premul_over(dst, a8, pr, pg, pb);
}

#[inline(always)]
pub(super) fn rrect_sdf(x: f32, y: f32, cx: f32, cy: f32, bx: f32, by: f32, rad: f32) -> f32 {
    let qx = (x - cx).abs() - bx;
    let qy = (y - cy).abs() - by;
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - rad
}

#[inline(always)]
fn sample_bilinear_premul(img: &Image, fx: f32, fy: f32) -> (u32, u32, u32, u32) {
    let max_x = img.w.saturating_sub(1) as f32;
    let max_y = img.h.saturating_sub(1) as f32;
    let u = fx.clamp(0.0, max_x);
    let v = fy.clamp(0.0, max_y);
    let x0 = u as u32;
    let y0 = v as u32;
    let x1 = (x0 + 1).min(img.w - 1);
    let y1 = (y0 + 1).min(img.h - 1);
    let wx = ((u - x0 as f32) * 256.0) as u32;
    let wy = ((v - y0 as f32) * 256.0) as u32;
    let ix = 256 - wx;
    let iy = 256 - wy;
    let w = img.w as usize;
    let p00 = img.pixels[y0 as usize * w + x0 as usize];
    let p10 = img.pixels[y0 as usize * w + x1 as usize];
    let p01 = img.pixels[y1 as usize * w + x0 as usize];
    let p11 = img.pixels[y1 as usize * w + x1 as usize];
    let w00 = ix * iy;
    let w10 = wx * iy;
    let w01 = ix * wy;
    let w11 = wx * wy;
    let ch = |shift: u32| -> u32 {
        (((p00 >> shift) & 255) * w00
            + ((p10 >> shift) & 255) * w10
            + ((p01 >> shift) & 255) * w01
            + ((p11 >> shift) & 255) * w11
            + 32768)
            >> 16
    };
    (ch(24), ch(16), ch(8), ch(0))
}

pub(crate) struct Surface<'a> {
    pixels: &'a mut [u32],
    w: i32,
    h: i32,
    clip: RECT,
    scissor: Option<RECT>,
    scale: f32,
    tx: f32,
    ty: f32,
    opacity: f32,
}

impl<'a> Surface<'a> {
    pub(crate) unsafe fn new(dib: &'a mut Dib) -> Self {
        let w = dib.size.cx;
        let h = dib.size.cy;
        Self {
            pixels: dib.as_slice_mut(),
            w,
            h,
            clip: RECT { left: 0, top: 0, right: w, bottom: h },
            scissor: None,
            scale: 1.0,
            tx: 0.0,
            ty: 0.0,
            opacity: 1.0,
        }
    }

    pub(crate) fn from_image(image: &'a mut Image) -> Self {
        let (w, h) = (image.w as i32, image.h as i32);
        Self { pixels: &mut image.pixels, w, h,
            clip: RECT { left: 0, top: 0, right: w, bottom: h },
            scissor: None,
            scale: 1.0, tx: 0.0, ty: 0.0, opacity: 1.0 }
    }

    pub(super) fn pixels(&self) -> &[u32] {
        self.pixels
    }

    pub(super) fn copy_from(&mut self, src: &[u32]) -> bool {
        if self.pixels.len() != src.len() {
            return false;
        }
        self.pixels.copy_from_slice(src);
        true
    }

    pub(crate) fn clear(&mut self) {
        if let Some(r) = self.scissor {
            let stride = self.w as usize;
            for y in r.top as usize..r.bottom as usize {
                self.pixels[y * stride + r.left as usize..y * stride + r.right as usize].fill(0);
            }
        } else {
            self.pixels.fill(0);
        }
    }

    pub(super) fn restrict_to(&mut self, r: RectF) {
        self.set_clip(r);
        self.scissor = Some(self.clip);
    }

    pub(crate) fn set_clip(&mut self, r: RectF) {
        self.clip = RECT {
            left: (r.left.floor() as i32).clamp(0, self.w),
            top: (r.top.floor() as i32).clamp(0, self.h),
            right: (r.right.ceil() as i32).clamp(0, self.w),
            bottom: (r.bottom.ceil() as i32).clamp(0, self.h),
        };
        if let Some(scissor) = self.scissor {
            self.clip.left = self.clip.left.max(scissor.left);
            self.clip.top = self.clip.top.max(scissor.top);
            self.clip.right = self.clip.right.min(scissor.right);
            self.clip.bottom = self.clip.bottom.min(scissor.bottom);
        }
    }

    pub(crate) fn set_transform(&mut self, scale: f32, tx: f32, ty: f32) {
        self.scale = scale;
        self.tx = tx;
        self.ty = ty;
    }

    pub(crate) fn reset_transform(&mut self) {
        self.scale = 1.0;
        self.tx = 0.0;
        self.ty = 0.0;
    }

    pub(crate) fn set_opacity(&mut self, opacity: f32) {
        self.opacity = opacity.clamp(0.0, 1.0);
    }

    #[inline(always)]
    fn xform_rect(&self, r: RectF) -> RectF {
        RectF {
            left: r.left * self.scale + self.tx,
            top: r.top * self.scale + self.ty,
            right: r.right * self.scale + self.tx,
            bottom: r.bottom * self.scale + self.ty,
        }
    }

    pub(super) fn shade(&mut self, bounds: RectF, rgb: u32, coverage: impl Fn(f32, f32) -> f32) {
        let stride = self.w as usize;
        let x0 = (bounds.left.floor() as i32).max(self.clip.left);
        let x1 = (bounds.right.ceil() as i32).min(self.clip.right);
        let opacity = self.opacity;
        for y in (bounds.top.floor() as i32).max(self.clip.top)..(bounds.bottom.ceil() as i32).min(self.clip.bottom) {
            let row = &mut self.pixels[y as usize * stride..][..stride];
            for x in x0..x1 {
                let alpha = coverage(x as f32 + 0.5, y as f32 + 0.5) * opacity;
                let a = (alpha * 255.0 + 0.5) as u32;
                if a != 0 {
                    let r = div255(((rgb >> 16) & 255) * a);
                    let g = div255(((rgb >> 8) & 255) * a);
                    let b = div255((rgb & 255) * a);
                    blend_premul_over(&mut row[x as usize], a, r, g, b);
                }
            }
        }
    }

    pub(super) fn draw_card_plate(
        &mut self,
        bounds: RectF,
        (top_radius, bottom_radius): (f32, f32),
        opacity: u8,
        tokens: &super::ThemePalette,
        stroke_width: f32,
    ) {
        // A one-byte black fill keeps the layered window hit-testable inside the shape.
        let (rgb, alpha) = if opacity == 0 { (0, 1) } else { (tokens.card, opacity) };
        let alpha = f32::from(alpha) / 255.0;
        if top_radius == bottom_radius {
            self.fill_rounded_rect(bounds, bottom_radius, rgb, alpha);
        } else {
            self.fill_rounded_rect_tb(bounds, top_radius, bottom_radius, rgb, alpha);
        }
        if opacity == 0 {
            return;
        }

        let q = self.xform_rect(bounds);
        let (hw, hh) = ((q.right - q.left) * 0.5, (q.bottom - q.top) * 0.5);
        let rad = (top_radius * self.scale).min(hw.min(hh));
        self.card_highlight(q, |x, y| {
            if rad == 0.0 || (q.left + rad..=q.right - rad).contains(&x) || y >= q.top + rad {
                1.0
            } else {
                let d = rrect_sdf(x, y, q.left + hw, q.top + hh, hw - rad, hh - rad, rad);
                (0.5 - d).clamp(0.0, 1.0)
            }
        });
        if top_radius == bottom_radius {
            self.stroke_rounded_rect_width(bounds, bottom_radius, tokens.ln.rgb, tokens.ln.alpha, stroke_width);
        } else {
            self.stroke_rounded_rect_tb(bounds, top_radius, bottom_radius, tokens.ln.rgb, tokens.ln.alpha);
        }
    }

    pub(super) fn card_highlight(&mut self, bounds: RectF, coverage: impl Fn(f32, f32) -> f32) {
        let height = (bounds.bottom - bounds.top) * 0.40;
        if height > 0.0 {
            let top = rect(bounds.left, bounds.top, bounds.right, bounds.top + height);
            self.shade(top, 0xffffff, |x, y| {
                (1.0 - (y - top.top) / height).clamp(0.0, 1.0) * 0.045 * coverage(x, y)
            });
        }
    }

    pub(crate) fn fill_rounded_rect(&mut self, r: RectF, radius: f32, rgb: u32, alpha: f32) {
        let eff = (alpha * self.opacity).clamp(0.0, 1.0);
        if eff <= 0.0 {
            return;
        }
        let q = self.xform_rect(r);
        let rw = q.right - q.left;
        let rh = q.bottom - q.top;
        if rw <= 0.0 || rh <= 0.0 {
            return;
        }
        let rad = (radius * self.scale).clamp(0.0, rw.min(rh) * 0.5);
        let x0 = (q.left.floor() as i32).max(self.clip.left);
        let y0 = (q.top.floor() as i32).max(self.clip.top);
        let x1 = (q.right.ceil() as i32).min(self.clip.right);
        let y1 = (q.bottom.ceil() as i32).min(self.clip.bottom);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let sr = (rgb >> 16) & 255;
        let sg = (rgb >> 8) & 255;
        let sb = rgb & 255;
        let a_full = (eff * 255.0 + 0.5) as u32;
        if a_full == 0 {
            return;
        }
        let cx = (q.left + q.right) * 0.5;
        let cy = (q.top + q.bottom) * 0.5;
        let bx = rw * 0.5 - rad;
        let by = rh * 0.5 - rad;
        let solid_y0 = (q.top + rad + 0.5).ceil() as i32;
        let solid_y1 = (q.bottom - rad - 0.5).floor() as i32;
        let flat_x0 = (q.left + 0.5).ceil() as i32;
        let flat_x1 = (q.right - 0.5).floor() as i32;
        let mid_x0 = (q.left + rad + 0.5).ceil() as i32;
        let mid_x1 = (q.right - rad - 0.5).floor() as i32;
        let flat_y0 = (q.top + 0.5).ceil() as i32;
        let flat_y1 = (q.bottom - 0.5).floor() as i32;
        let full_packed = pack_premul(sr, sg, sb, a_full);
        let pr_full = div255(sr * a_full);
        let pg_full = div255(sg * a_full);
        let pb_full = div255(sb * a_full);
        let stride = self.w as usize;

        for py in y0..y1 {
            let fy = py as f32 + 0.5;
            let row = &mut self.pixels[py as usize * stride..][..stride];
            let (sx0, sx1) = if py >= solid_y0 && py < solid_y1 {
                let a = flat_x0.clamp(x0, x1);
                let b = flat_x1.clamp(x0, x1);
                if a < b { (a, b) } else { (x1, x1) }
            } else if py >= flat_y0 && py < flat_y1 {
                let a = mid_x0.clamp(x0, x1);
                let b = mid_x1.clamp(x0, x1);
                if a < b { (a, b) } else { (x1, x1) }
            } else {
                (x1, x1)
            };
            for px in x0..sx0 {
                let d = rrect_sdf(px as f32 + 0.5, fy, cx, cy, bx, by, rad);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    blend_over(&mut row[px as usize], sr, sg, sb, (eff * cov * 255.0 + 0.5) as u32);
                }
            }
            if sx0 < sx1 {
                if a_full >= 255 {
                    row[sx0 as usize..sx1 as usize].fill(full_packed);
                } else {
                    for dst in &mut row[sx0 as usize..sx1 as usize] {
                        blend_premul_over(dst, a_full, pr_full, pg_full, pb_full);
                    }
                }
            }
            for px in sx1..x1 {
                let d = rrect_sdf(px as f32 + 0.5, fy, cx, cy, bx, by, rad);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    blend_over(&mut row[px as usize], sr, sg, sb, (eff * cov * 255.0 + 0.5) as u32);
                }
            }
        }
    }

    pub(crate) fn stroke_rounded_rect(&mut self, r: RectF, radius: f32, rgb: u32, alpha: f32) {
        self.stroke_rounded_rect_width(r, radius, rgb, alpha, 1.0);
    }

    pub(super) fn stroke_rounded_rect_width(
        &mut self,
        r: RectF,
        radius: f32,
        rgb: u32,
        alpha: f32,
        width: f32,
    ) {
        let eff = (alpha * self.opacity).clamp(0.0, 1.0);
        if eff <= 0.0 {
            return;
        }
        let q = self.xform_rect(r);
        let rw = q.right - q.left;
        let rh = q.bottom - q.top;
        if rw <= 0.0 || rh <= 0.0 {
            return;
        }
        let rad = (radius * self.scale).clamp(0.0, rw.min(rh) * 0.5);
        let x0 = ((q.left - 1.0).floor() as i32).max(self.clip.left);
        let y0 = ((q.top - 1.0).floor() as i32).max(self.clip.top);
        let x1 = ((q.right + 1.0).ceil() as i32).min(self.clip.right);
        let y1 = ((q.bottom + 1.0).ceil() as i32).min(self.clip.bottom);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let sr = (rgb >> 16) & 255;
        let sg = (rgb >> 8) & 255;
        let sb = rgb & 255;
        let cx = (q.left + q.right) * 0.5;
        let cy = (q.top + q.bottom) * 0.5;
        let bx = rw * 0.5 - rad;
        let by = rh * 0.5 - rad;
        let skip = width + 1.0;
        let coverage = |d: f32| (0.5 - d).clamp(0.0, 1.0) - (0.5 - d - width).clamp(0.0, 1.0);
        let inner_y0 = (q.top + rad + skip).ceil() as i32;
        let inner_y1 = (q.bottom - rad - skip).floor() as i32;
        let inner_x0 = (q.left + skip).ceil() as i32;
        let inner_x1 = (q.right - skip).floor() as i32;
        let mid_x0 = (q.left + rad + skip).ceil() as i32;
        let mid_x1 = (q.right - rad - skip).floor() as i32;
        let flat_y0 = (q.top + skip).ceil() as i32;
        let flat_y1 = (q.bottom - skip).floor() as i32;
        let stride = self.w as usize;

        for py in y0..y1 {
            let fy = py as f32 + 0.5;
            let row = &mut self.pixels[py as usize * stride..][..stride];
            let (skip0, skip1) = if py >= inner_y0 && py < inner_y1 {
                let a = inner_x0.clamp(x0, x1);
                let b = inner_x1.clamp(x0, x1);
                if a < b { (a, b) } else { (x1, x1) }
            } else if py >= flat_y0 && py < flat_y1 {
                let a = mid_x0.clamp(x0, x1);
                let b = mid_x1.clamp(x0, x1);
                if a < b { (a, b) } else { (x1, x1) }
            } else {
                (x1, x1)
            };
            for px in x0..skip0 {
                let d = rrect_sdf(px as f32 + 0.5, fy, cx, cy, bx, by, rad);
                let cov = coverage(d);
                if cov > 0.0 {
                    blend_over(&mut row[px as usize], sr, sg, sb, (eff * cov * 255.0 + 0.5) as u32);
                }
            }
            for px in skip1..x1 {
                let d = rrect_sdf(px as f32 + 0.5, fy, cx, cy, bx, by, rad);
                let cov = coverage(d);
                if cov > 0.0 {
                    blend_over(&mut row[px as usize], sr, sg, sb, (eff * cov * 255.0 + 0.5) as u32);
                }
            }
        }
    }

    pub(super) fn fill_rounded_rect_tb(&mut self, r: RectF, r_top: f32, r_bottom: f32, rgb: u32, alpha: f32) {
        self.draw_rounded_rect_tb(r, r_top, r_bottom, rgb, alpha, Self::fill_rounded_rect);
    }

    pub(super) fn stroke_rounded_rect_tb(&mut self, r: RectF, r_top: f32, r_bottom: f32, rgb: u32, alpha: f32) {
        self.draw_rounded_rect_tb(r, r_top, r_bottom, rgb, alpha, Self::stroke_rounded_rect);
    }

    fn draw_rounded_rect_tb(
        &mut self,
        r: RectF,
        r_top: f32,
        r_bottom: f32,
        rgb: u32,
        alpha: f32,
        draw: fn(&mut Self, RectF, f32, u32, f32),
    ) {
        let clip = self.clip;
        let q = self.xform_rect(r);
        // Each radius is clamped to half the height by the original primitives.
        // Split the clip by pixel centers so each row is drawn exactly once.
        let split = ((q.top + q.bottom) * 0.5).round() as i32;
        self.clip.bottom = clip.bottom.min(split);
        draw(self, r, r_top, rgb, alpha);
        self.clip = RECT { top: clip.top.max(split), ..clip };
        draw(self, r, r_bottom, rgb, alpha);
        self.clip = clip;
    }

    pub(crate) fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, rgb: u32, alpha: f32) {
        let eff = (alpha * self.opacity).clamp(0.0, 1.0);
        let rad = radius * self.scale;
        if eff <= 0.0 || rad <= 0.0 {
            return;
        }
        let gx = cx * self.scale + self.tx;
        let gy = cy * self.scale + self.ty;
        let x0 = ((gx - rad - 1.0).floor() as i32).max(self.clip.left);
        let y0 = ((gy - rad - 1.0).floor() as i32).max(self.clip.top);
        let x1 = ((gx + rad + 1.0).ceil() as i32).min(self.clip.right);
        let y1 = ((gy + rad + 1.0).ceil() as i32).min(self.clip.bottom);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let sr = (rgb >> 16) & 255;
        let sg = (rgb >> 8) & 255;
        let sb = rgb & 255;
        let stride = self.w as usize;
        for py in y0..y1 {
            let dy = py as f32 + 0.5 - gy;
            let row = &mut self.pixels[py as usize * stride..][..stride];
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - gx;
                let dist = (dx * dx + dy * dy).sqrt() - rad;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    blend_over(&mut row[px as usize], sr, sg, sb, (eff * cov * 255.0 + 0.5) as u32);
                }
            }
        }
    }

    pub(crate) fn fill_linear_gradient(
        &mut self,
        r: RectF,
        radius: f32,
        from: (f32, f32),
        to: (f32, f32),
        stops: &[(u32, f32)],
        alpha: f32,
    ) {
        let eff = (alpha * self.opacity).clamp(0.0, 1.0);
        if eff <= 0.0 || stops.len() < 2 {
            return;
        }
        let q = self.xform_rect(r);
        let rw = q.right - q.left;
        let rh = q.bottom - q.top;
        if rw <= 0.0 || rh <= 0.0 {
            return;
        }
        let rad = (radius * self.scale).clamp(0.0, rw.min(rh) * 0.5);
        let x0 = (q.left.floor() as i32).max(self.clip.left);
        let y0 = (q.top.floor() as i32).max(self.clip.top);
        let x1 = (q.right.ceil() as i32).min(self.clip.right);
        let y1 = (q.bottom.ceil() as i32).min(self.clip.bottom);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let fx0 = from.0 * self.scale + self.tx;
        let fy0 = from.1 * self.scale + self.ty;
        let dx = (to.0 - from.0) * self.scale;
        let dy = (to.1 - from.1) * self.scale;
        let len2 = dx * dx + dy * dy;
        if len2 <= 1e-6 {
            return;
        }
        let inv_len2 = 1.0 / len2;
        let segs = (stops.len() - 1) as f32;
        let mut lut_packed = [0u32; 256];
        let mut lut_sa = [0u8; 256];
        let mut all_opaque = eff >= 1.0;
        for idx in 0..256 {
            let t = idx as f32 / 255.0;
            let pos = t * segs;
            let i = (pos.floor() as usize).min(stops.len() - 2);
            let f = pos - i as f32;
            let (c0, a0) = stops[i];
            let (c1, a1) = stops[i + 1];
            let ch = |shift: u32| -> u32 {
                let v0 = ((c0 >> shift) & 255) as f32;
                let v1 = ((c1 >> shift) & 255) as f32;
                (v0 + (v1 - v0) * f + 0.5) as u32
            };
            let sa = ((a0 + (a1 - a0) * f) * eff * 255.0 + 0.5).clamp(0.0, 255.0) as u32;
            if sa < 255 {
                all_opaque = false;
            }
            lut_sa[idx] = sa as u8;
            lut_packed[idx] = pack_premul(ch(16), ch(8), ch(0), sa);
        }
        let cx = (q.left + q.right) * 0.5;
        let cy = (q.top + q.bottom) * 0.5;
        let bx = rw * 0.5 - rad;
        let by = rh * 0.5 - rad;
        let solid_y0 = (q.top + rad + 0.5).ceil() as i32;
        let solid_y1 = (q.bottom - rad - 0.5).floor() as i32;
        let flat_x0 = (q.left + 0.5).ceil() as i32;
        let flat_x1 = (q.right - 0.5).floor() as i32;
        let mid_x0 = (q.left + rad + 0.5).ceil() as i32;
        let mid_x1 = (q.right - rad - 0.5).floor() as i32;
        let flat_y0 = (q.top + 0.5).ceil() as i32;
        let flat_y1 = (q.bottom - 0.5).floor() as i32;
        let step_x = dx * inv_len2;
        let stride = self.w as usize;

        for py in y0..y1 {
            let fy = py as f32 + 0.5;
            let base_t = ((x0 as f32 + 0.5 - fx0) * dx + (fy - fy0) * dy) * inv_len2;
            let row = &mut self.pixels[py as usize * stride..][..stride];
            let (sx0, sx1) = if py >= solid_y0 && py < solid_y1 {
                let a = flat_x0.clamp(x0, x1);
                let b = flat_x1.clamp(x0, x1);
                if a < b { (a, b) } else { (x1, x1) }
            } else if py >= flat_y0 && py < flat_y1 {
                let a = mid_x0.clamp(x0, x1);
                let b = mid_x1.clamp(x0, x1);
                if a < b { (a, b) } else { (x1, x1) }
            } else {
                (x1, x1)
            };
            let mut t = base_t;
            for px in x0..sx0 {
                let d = rrect_sdf(px as f32 + 0.5, fy, cx, cy, bx, by, rad);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let idx = (t.clamp(0.0, 1.0) * 255.0 + 0.5) as usize;
                    let p = lut_packed[idx];
                    let sa = lut_sa[idx] as u32;
                    let k = (cov * 255.0 + 0.5) as u32;
                    blend_premul_over(
                        &mut row[px as usize],
                        div255(sa * k),
                        div255(((p >> 16) & 255) * k),
                        div255(((p >> 8) & 255) * k),
                        div255((p & 255) * k),
                    );
                }
                t += step_x;
            }
            if sx0 < sx1 {
                if all_opaque {
                    for dst in &mut row[sx0 as usize..sx1 as usize] {
                        let idx = (t.clamp(0.0, 1.0) * 255.0 + 0.5) as usize;
                        *dst = lut_packed[idx];
                        t += step_x;
                    }
                } else {
                    for dst in &mut row[sx0 as usize..sx1 as usize] {
                        let idx = (t.clamp(0.0, 1.0) * 255.0 + 0.5) as usize;
                        let p = lut_packed[idx];
                        blend_premul_over(
                            dst,
                            lut_sa[idx] as u32,
                            (p >> 16) & 255,
                            (p >> 8) & 255,
                            p & 255,
                        );
                        t += step_x;
                    }
                }
            }
            for px in sx1..x1 {
                let d = rrect_sdf(px as f32 + 0.5, fy, cx, cy, bx, by, rad);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let idx = (t.clamp(0.0, 1.0) * 255.0 + 0.5) as usize;
                    let p = lut_packed[idx];
                    let sa = lut_sa[idx] as u32;
                    let k = (cov * 255.0 + 0.5) as u32;
                    blend_premul_over(
                        &mut row[px as usize],
                        div255(sa * k),
                        div255(((p >> 16) & 255) * k),
                        div255(((p >> 8) & 255) * k),
                        div255((p & 255) * k),
                    );
                }
                t += step_x;
            }
        }
    }

    pub(crate) fn blit_cover(&mut self, img: &Image, dst: RectF, radius: f32, opacity: f32) {
        let eff = (opacity * self.opacity).clamp(0.0, 1.0);
        if eff <= 0.0 || img.w == 0 || img.h == 0 {
            return;
        }
        let q = self.xform_rect(dst);
        let rw = q.right - q.left;
        let rh = q.bottom - q.top;
        if rw <= 0.0 || rh <= 0.0 {
            return;
        }
        let rad = (radius * self.scale).clamp(0.0, rw.min(rh) * 0.5);
        let x0 = (q.left.floor() as i32).max(self.clip.left);
        let y0 = (q.top.floor() as i32).max(self.clip.top);
        let x1 = (q.right.ceil() as i32).min(self.clip.right);
        let y1 = (q.bottom.ceil() as i32).min(self.clip.bottom);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let sw = img.w as f32;
        let sh = img.h as f32;
        let zoom = (rw / sw).max(rh / sh);
        let inv_zoom = 1.0 / zoom;
        let map_ox = q.left + (rw - sw * zoom) * 0.5;
        let map_oy = q.top + (rh - sh * zoom) * 0.5;
        let cx = (q.left + q.right) * 0.5;
        let cy = (q.top + q.bottom) * 0.5;
        let bx = rw * 0.5 - rad;
        let by = rh * 0.5 - rad;
        let stride = self.w as usize;

        for py in y0..y1 {
            let fy = py as f32 + 0.5;
            let sy = (fy - map_oy) * inv_zoom - 0.5;
            let row = &mut self.pixels[py as usize * stride..][..stride];
            for px in x0..x1 {
                let fx = px as f32 + 0.5;
                let d = rrect_sdf(fx, fy, cx, cy, bx, by, rad);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let sx = (fx - map_ox) * inv_zoom - 0.5;
                let (pa, pr, pg, pb) = sample_bilinear_premul(img, sx, sy);
                let k = (eff * cov * 255.0 + 0.5) as u32;
                if k >= 255 {
                    blend_premul_over(&mut row[px as usize], pa, pr, pg, pb);
                } else if k > 0 {
                    blend_premul_over(
                        &mut row[px as usize],
                        div255(pa * k),
                        div255(pr * k),
                        div255(pg * k),
                        div255(pb * k),
                    );
                }
            }
        }
    }

    // Invert the image transform around the cover's center. The rounded aperture
    // stays in destination space while the sampled square moves underneath it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn blit_cover_layer(&mut self, img: &Image, tile: RectF, radius: f32,
        scale: f32, angle: f32, shift: f32, alpha: f32, reveal: f32) {
        if alpha <= 0.0 || reveal <= 0.0 || img.w == 0 || img.h == 0 { return; }
        let q = self.xform_rect(tile);
        let half = (q.right - q.left) * 0.5;
        if half <= 0.0 { return; }
        let rad = (radius * self.scale).clamp(0.0, half);
        let cx = (q.left + q.right) * 0.5;
        let cy = (q.top + q.bottom) * 0.5;
        let (sin, cos) = angle.sin_cos();
        let inv_sin = sin / scale;
        let inv_cos = cos / scale;
        let offset = shift * 2.0 * half;
        let source_scale = (img.w.min(img.h) as f32) / (2.0 * half);
        let opacity = self.opacity * alpha;
        for py in (q.top.floor() as i32).max(self.clip.top)..(q.bottom.ceil() as i32).min(self.clip.bottom) {
            let y = py as f32 + 0.5 - cy;
            let shutter = (half * reveal - y.abs() + 0.5).clamp(0.0, 1.0);
            if shutter <= 0.0 { continue; }
            for px in (q.left.floor() as i32).max(self.clip.left)..(q.right.ceil() as i32).min(self.clip.right) {
                let x = px as f32 + 0.5 - cx;
                let d = rrect_sdf(x, y, 0.0, 0.0, half - rad, half - rad, rad);
                let dx = x - offset;
                let u = inv_cos * dx + inv_sin * y;
                let v = -inv_sin * dx + inv_cos * y;
                let edge = (half - u.abs().max(v.abs())) * scale + 0.5;
                let cov = (0.5 - d).min(edge).min(shutter).clamp(0.0, 1.0);
                let k = (opacity * cov * 255.0 + 0.5) as u32;
                if k == 0 { continue; }
                let sx = u * source_scale + (img.w as f32 - 1.0) * 0.5;
                let sy = v * source_scale + (img.h as f32 - 1.0) * 0.5;
                let (a, r, g, b) = sample_bilinear_premul(img, sx, sy);
                let dst = &mut self.pixels[py as usize * self.w as usize + px as usize];
                blend_premul_over(dst, div255(a*k), div255(r*k), div255(g*k), div255(b*k));
            }
        }
    }

    pub(crate) fn blit_image_rect(&mut self, img: &Image, src: RectF, dst: RectF, opacity: f32) {
        let eff = (opacity * self.opacity).clamp(0.0, 1.0);
        if eff <= 0.0 || img.w == 0 || img.h == 0 {
            return;
        }
        let q = self.xform_rect(dst);
        let dw = q.right - q.left;
        let dh = q.bottom - q.top;
        let sw = src.right - src.left;
        let sh = src.bottom - src.top;
        if dw <= 0.0 || dh <= 0.0 || sw <= 0.0 || sh <= 0.0 {
            return;
        }
        let x0 = (q.left.floor() as i32).max(self.clip.left);
        let y0 = (q.top.floor() as i32).max(self.clip.top);
        let x1 = (q.right.ceil() as i32).min(self.clip.right);
        let y1 = (q.bottom.ceil() as i32).min(self.clip.bottom);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let k = (eff * 255.0 + 0.5) as u32;
        if k == 0 {
            return;
        }
        let is_int = |v: f32| (v - v.round()).abs() < 1e-4;
        if is_int(src.left)
            && is_int(src.top)
            && is_int(src.right)
            && is_int(src.bottom)
            && is_int(q.left)
            && is_int(q.top)
            && is_int(q.right)
            && is_int(q.bottom)
        {
            let sl = src.left.round() as i32;
            let st = src.top.round() as i32;
            let sr = src.right.round() as i32;
            let sb = src.bottom.round() as i32;
            let dl = q.left.round() as i32;
            let dt = q.top.round() as i32;
            let dr = q.right.round() as i32;
            let db = q.bottom.round() as i32;
            let img_ok = (img.w as usize)
                .checked_mul(img.h as usize)
                .is_some_and(|n| img.pixels.len() >= n);
            if img_ok
                && (sr - sl) == (dr - dl)
                && (sb - st) == (db - dt)
                && sl >= 0
                && st >= 0
                && sr >= sl
                && sb >= st
                && (sr as u32) <= img.w
                && (sb as u32) <= img.h
            {
                let cx0 = dl.max(self.clip.left);
                let cy0 = dt.max(self.clip.top);
                let cx1 = dr.min(self.clip.right);
                let cy1 = db.min(self.clip.bottom);
                if cx0 >= cx1 || cy0 >= cy1 {
                    return;
                }
                let src_stride = img.w as usize;
                let dst_stride = self.w as usize;
                let src_x0 = (sl + (cx0 - dl)) as usize;
                let width = (cx1 - cx0) as usize;
                if k >= 255 {
                    for py in cy0..cy1 {
                        let sy = (st + (py - dt)) as usize;
                        let srow = &img.pixels[sy * src_stride + src_x0..][..width];
                        let drow = &mut self.pixels[py as usize * dst_stride + cx0 as usize..][..width];
                        for (dst_px, &p) in drow.iter_mut().zip(srow) {
                            let pa = p >> 24;
                            if pa == 0 {
                                continue;
                            }
                            if pa == 255 {
                                *dst_px = p;
                            } else {
                                blend_premul_over(dst_px, pa, (p >> 16) & 255, (p >> 8) & 255, p & 255);
                            }
                        }
                    }
                } else {
                    for py in cy0..cy1 {
                        let sy = (st + (py - dt)) as usize;
                        let srow = &img.pixels[sy * src_stride + src_x0..][..width];
                        let drow = &mut self.pixels[py as usize * dst_stride + cx0 as usize..][..width];
                        for (dst_px, &p) in drow.iter_mut().zip(srow) {
                            let pa = p >> 24;
                            if pa == 0 {
                                continue;
                            }
                            blend_premul_over(
                                dst_px,
                                div255(pa * k),
                                div255(((p >> 16) & 255) * k),
                                div255(((p >> 8) & 255) * k),
                                div255((p & 255) * k),
                            );
                        }
                    }
                }
                return;
            }
        }
        let sx_scale = sw / dw;
        let sy_scale = sh / dh;
        let stride = self.w as usize;
        for py in y0..y1 {
            let sy = src.top + (py as f32 + 0.5 - q.top) * sy_scale - 0.5;
            let row = &mut self.pixels[py as usize * stride..][..stride];
            for px in x0..x1 {
                let sx = src.left + (px as f32 + 0.5 - q.left) * sx_scale - 0.5;
                let (pa, pr, pg, pb) = sample_bilinear_premul(img, sx, sy);
                if k >= 255 {
                    blend_premul_over(&mut row[px as usize], pa, pr, pg, pb);
                } else {
                    blend_premul_over(
                        &mut row[px as usize],
                        div255(pa * k),
                        div255(pr * k),
                        div255(pg * k),
                        div255(pb * k),
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_card_mask(
        &mut self,
        mask: &GlyphMask,
        x: f32,
        y: f32,
        clip_box: RectF,
        rgb: u32,
        alpha: f32,
        shadow: bool,
    ) {
        if shadow && alpha * self.opacity > 0.0 && mask.w > 0 && mask.h > 0 {
            let dy = 1.0 / self.scale;
            let shadow_clip = rect(clip_box.left - 3.0, clip_box.top - 3.0 + dy,
                                   clip_box.right + 3.0, clip_box.bottom + 3.0 + dy);
            self.draw_mask(mask.shadow(), x, y + dy, shadow_clip, 0, alpha * 0.45);
        }
        self.draw_mask(mask, x, y, clip_box, rgb, alpha);
    }

    pub(crate) fn draw_mask(&mut self, mask: &GlyphMask, x: f32, y: f32, clip_box: RectF, rgb: u32, alpha: f32) {
        let eff = (alpha * self.opacity).clamp(0.0, 1.0);
        if eff <= 0.0 || mask.w == 0 || mask.h == 0 {
            return;
        }
        let a8 = (eff * 255.0 + 0.5) as u32;
        if a8 == 0 {
            return;
        }
        let cb = self.xform_rect(clip_box);
        let cl = (cb.left.floor() as i32).max(self.clip.left);
        let ct = (cb.top.floor() as i32).max(self.clip.top);
        let cr = (cb.right.ceil() as i32).min(self.clip.right);
        let cb_b = (cb.bottom.ceil() as i32).min(self.clip.bottom);
        if cl >= cr || ct >= cb_b {
            return;
        }
        let sr = (rgb >> 16) & 255;
        let sg = (rgb >> 8) & 255;
        let sb = rgb & 255;
        let stride = self.w as usize;
        let mw = mask.w as usize;

        if (self.scale - 1.0).abs() < 1e-4 {
            let ox = (x + self.tx).round() as i32 + mask.x;
            let oy = (y + self.ty).round() as i32 + mask.y;
            let x0 = ox.max(cl);
            let y0 = oy.max(ct);
            let x1 = (ox + mask.w as i32).min(cr);
            let y1 = (oy + mask.h as i32).min(cb_b);
            if x0 >= x1 || y0 >= y1 {
                return;
            }
            for py in y0..y1 {
                let my = (py - oy) as usize;
                let src_row = &mask.alpha[my * mw..];
                let dst_row = &mut self.pixels[py as usize * stride..];
                for px in x0..x1 {
                    let cov = src_row[(px - ox) as usize] as u32;
                    if cov != 0 {
                        blend_over(&mut dst_row[px as usize], sr, sg, sb, div255(cov * a8));
                    }
                }
            }
        } else {
            let k = self.scale;
            let inv_k = 1.0 / k;
            let dl = (x + mask.x as f32) * k + self.tx;
            let dt = (y + mask.y as f32) * k + self.ty;
            let dr = dl + mask.w as f32 * k;
            let db = dt + mask.h as f32 * k;
            let x0 = (dl.floor() as i32).max(cl);
            let y0 = (dt.floor() as i32).max(ct);
            let x1 = (dr.ceil() as i32).min(cr);
            let y1 = (db.ceil() as i32).min(cb_b);
            if x0 >= x1 || y0 >= y1 {
                return;
            }
            let mw_i = mask.w as i32;
            let mh_i = mask.h as i32;
            let sample = |ix: i32, iy: i32| -> u32 {
                if ix >= 0 && ix < mw_i && iy >= 0 && iy < mh_i {
                    mask.alpha[iy as usize * mw + ix as usize] as u32
                } else {
                    0
                }
            };
            for py in y0..y1 {
                let fy = (py as f32 + 0.5 - self.ty) * inv_k - y - mask.y as f32 - 0.5;
                let iy0 = fy.floor() as i32;
                let wy = ((fy - iy0 as f32) * 256.0) as u32;
                let iy_inv = 256 - wy;
                let dst_row = &mut self.pixels[py as usize * stride..];
                for px in x0..x1 {
                    let fx = (px as f32 + 0.5 - self.tx) * inv_k - x - mask.x as f32 - 0.5;
                    let ix0 = fx.floor() as i32;
                    let wx = ((fx - ix0 as f32) * 256.0) as u32;
                    let ix_inv = 256 - wx;
                    let c00 = sample(ix0, iy0);
                    let c10 = sample(ix0 + 1, iy0);
                    let c01 = sample(ix0, iy0 + 1);
                    let c11 = sample(ix0 + 1, iy0 + 1);
                    let cov = (c00 * ix_inv * iy_inv
                        + c10 * wx * iy_inv
                        + c01 * ix_inv * wy
                        + c11 * wx * wy
                        + 32768)
                        >> 16;
                    if cov != 0 {
                        blend_over(&mut dst_row[px as usize], sr, sg, sb, div255(cov * a8));
                    }
                }
            }
        }
    }

    pub(crate) fn mask_rounded_corners(&mut self, clip_rect: RectF, radius: f32) {
        self.mask_card_corners(clip_rect, radius, false);
    }

    pub(super) fn mask_card_corners(&mut self, clip_rect: RectF, radius: f32, bottom_only: bool) {
        let rw = clip_rect.right - clip_rect.left;
        let rh = clip_rect.bottom - clip_rect.top;
        let rad = radius.clamp(0.0, rw.min(rh) * 0.5);
        if rad <= 0.0 {
            return;
        }
        let cx = (clip_rect.left + clip_rect.right) * 0.5;
        let cy = (clip_rect.top + clip_rect.bottom) * 0.5;
        let bx = rw * 0.5 - rad;
        let by = rh * 0.5 - rad;
        let l = clip_rect.left as i32;
        let t = clip_rect.top as i32;
        let r = clip_rect.right as i32;
        let b = clip_rect.bottom as i32;
        let span = rad.ceil() as i32 + 1;
        let stride = self.w as usize;
        for j in 0..span {
            for i in 0..span {
                for y in [t + j, b - 1 - j].into_iter().skip(usize::from(bottom_only)) {
                    if y < 0 || y >= self.h {
                        continue;
                    }
                    let fy = y as f32 + 0.5;
                    for x in [l + i, r - 1 - i] {
                        if x < 0 || x >= self.w {
                            continue;
                        }
                        let d = rrect_sdf(x as f32 + 0.5, fy, cx, cy, bx, by, rad);
                        let cov = (0.5 - d).clamp(0.0, 1.0);
                        if cov >= 1.0 {
                            continue;
                        }
                        let slot = &mut self.pixels[y as usize * stride + x as usize];
                        if cov <= 0.0 {
                            *slot = 0;
                        } else {
                            let k = (cov * 255.0 + 0.5) as u32;
                            let p = *slot;
                            let a = div255((p >> 24) * k);
                            let pr = div255(((p >> 16) & 255) * k);
                            let pg = div255(((p >> 8) & 255) * k);
                            let pb = div255((p & 255) * k);
                            *slot = (a << 24) | (pr << 16) | (pg << 8) | pb;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Theme, render::ThemePalette};

    #[test]
    fn blit_image_preserves_premultiplied_bytes_at_alpha_edges() {
        let src = Image { w: 4, h: 1, pixels: vec![0, 0x01010000, 0x80008000, 0xffff0000] };
        let blue = 0xff0000ff;
        for (opacity, row) in [
            (0, [blue; 4]),
            (1, [blue, blue, 0xff0001fe, 0xff0100fe]),
            (255, [blue, 0xff0100fe, 0xff00807f, 0xffff0000]),
        ] {
            let mut out = Image { w: 6, h: 1, pixels: vec![blue; 6] };
            let mut s = Surface::from_image(&mut out);
            s.blit_image_rect(&src, rect(0., 0., 4., 1.), rect(1., 0., 5., 1.), opacity as f32 / 255.);
            assert_eq!(s.pixels(), &[blue, row[0], row[1], row[2], row[3], blue]);
        }
    }

    #[test]
    fn top_island_mask_leaves_top_square_and_antialiases_bottom() {
        for bottom_only in [false, true] {
            let mut out = Image { w: 16, h: 12, pixels: vec![u32::MAX; 16 * 12] };
            let mut s = Surface::from_image(&mut out);
            s.mask_card_corners(rect(0., 0., 16., 12.), 4., bottom_only);
            let p = s.pixels();
            assert_eq!(&p[..2], if bottom_only { &[u32::MAX; 2] } else { &[0, 0x33333333] });
            assert_eq!(&p[11 * 16..11 * 16 + 2], &[0, 0x33333333]);
            assert_eq!(&p[12 * 16 - 2..], &[0x33333333, 0]);
            assert_eq!(p[11 * 16 + 8], u32::MAX);
        }
    }

    #[test]
    fn scissored_left_and_right_redraw_match_full_pixels_only_in_damage() {
        let all = rect(0., 0., 16., 8.);
        let src = Image { w: 2, h: 1, pixels: vec![0x80408000, 0xff102030] };
        let draw = |s: &mut Surface<'_>| {
            s.clear();
            s.set_clip(all);
            s.blit_image_rect(&src, rect(0., 0., 2., 1.), all, 0.75);
        };
        let old = 0xffabcdef;
        let canvas = || Image { w: 16, h: 8, pixels: vec![old; 16 * 8] };
        let mut full = canvas();
        draw(&mut Surface::from_image(&mut full));
        for x0 in [0, 12] {
            let mut partial = canvas();
            let mut s = Surface::from_image(&mut partial);
            s.restrict_to(rect(x0 as f32, 2., (x0 + 4) as f32, 6.));
            draw(&mut s);
            for (i, &p) in partial.pixels.iter().enumerate() {
                let dirty = (x0..x0 + 4).contains(&(i % 16)) && (2..6).contains(&(i / 16));
                assert_eq!(p, if dirty { full.pixels[i] } else { old });
            }
        }
    }

    #[test]
    fn restored_plate_and_identity_cover_layer_match_full_surface_pixels() {
        let tokens = ThemePalette::preset(Theme::Graphite);
        let cover = Image { w: 2, h: 2, pixels: vec![0, 0xffff0000, 0x80008000, 0xff0000ff] };
        for dpi in [96, 144, 192] {
            let k = dpi as f32 / 96.;
            let (w, h) = (32 * dpi / 96, 24 * dpi / 96);
            let image = |pixel| Image { w, h, pixels: vec![pixel; (w * h) as usize] };
            let bounds = rect(0., 0., w as f32, h as f32);
            let tile = rect(2. * k, 4. * k, 18. * k, 20. * k);
            for alpha in [0, 1, 255] {
                let mut base = image(0);
                let mut s = Surface::from_image(&mut base);
                s.draw_card_plate(bounds, (0., 6. * k), alpha, &tokens, 1.);
                let mut hit = image(0xdeadbeef);
                let mut cached = Surface::from_image(&mut hit);
                assert!(cached.copy_from(s.pixels()));
                cached.blit_cover_layer(&cover, tile, 3. * k, 1., 0., 0., 1., 1.);
                cached.mask_card_corners(bounds, 6. * k, true);

                let mut full = image(0);
                let mut fresh = Surface::from_image(&mut full);
                fresh.draw_card_plate(bounds, (0., 6. * k), alpha, &tokens, 1.);
                fresh.blit_cover(&cover, tile, 3. * k, 1.);
                fresh.mask_card_corners(bounds, 6. * k, true);
                assert_ne!(fresh.pixels(), s.pixels(), "cover must change the plate");
                assert_eq!(cached.pixels(), fresh.pixels(), "DPI {dpi}, plate alpha {alpha}");
            }
        }
    }

    #[test]
    fn frameless_plate_keeps_only_one_alpha_byte_inside_its_shape() {
        let tokens = ThemePalette::preset(Theme::Graphite);
        let bounds = rect(2.0, 2.0, 46.0, 30.0);
        for top_radius in [0.0, 8.0] {
            let mut image = Image { w: 48, h: 32, pixels: vec![0; 48 * 32] };
            let mut surface = Surface::from_image(&mut image);
            surface.set_clip(bounds);
            surface.draw_card_plate(bounds, (top_radius, 8.0), 0, &tokens, 1.0);
            let pixel = |x: usize, y: usize| surface.pixels()[y * 48 + x];
            assert_eq!(pixel(24, 14), 0x01000000, "center hit area");
            assert_eq!(pixel(24, 5), 0x01000000, "no top highlight");
            assert_eq!(pixel(24, 29), 0x01000000, "no outline at bottom edge");
            assert_eq!(pixel(2, 2), if top_radius == 0.0 { 0x01000000 } else { 0 });
            assert_eq!(pixel(2, 29), 0, "rounded bottom corner");
            assert_eq!(pixel(24, 30), 0, "outside plate");
            assert!(surface.pixels().iter().all(|&p| p == 0 || p == 0x01000000));

            surface.clear();
            surface.draw_card_plate(bounds, (top_radius, 8.0), 1, &tokens, 1.0);
            assert!(surface.pixels()[5 * 48 + 24] >> 24 > 1, "visible top highlight");
            assert!(surface.pixels()[29 * 48 + 24] >> 24 > 1, "visible bottom outline");
        }
    }
}

pub(super) fn lerp_rgb(a: u32, b: u32, t: f32) -> u32 {
    let ch = |shift: u32| -> u32 {
        let v0 = ((a >> shift) & 255) as f32;
        let v1 = ((b >> shift) & 255) as f32;
        (v0 + (v1 - v0) * t + 0.5).clamp(0.0, 255.0) as u32
    };
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}
