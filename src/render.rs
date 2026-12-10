use crate::config::{Config, DockMode};
use crate::smtc::{MediaSnapshot, Order};
use std::ffi::c_void;
use std::time::Instant;
use windows::core::{w, Error, IUnknown, IUnknown_Vtbl, Interface, Result, GUID, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::{DirectWrite::*, Gdi::*, Imaging::*};
use windows::Win32::System::Com::*;
use windows::Win32::UI::{
    Shell::SHCreateMemStream,
    WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA},
};

struct Apartment(bool);
impl Apartment {
    unsafe fn enter() -> Result<Self> {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if hr == RPC_E_CHANGED_MODE {
            return Ok(Self(false));
        }
        hr.ok()?;
        Ok(Self(true))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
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
        if size.cx <= 0
            || size.cy <= 0
            || size.cx.checked_mul(size.cy).and_then(|n| n.checked_mul(4)).is_none()
        {
            return Err(Error::new(E_INVALIDARG, "Invalid DIB dimensions"));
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

#[derive(Default)]
pub(crate) struct GlyphMask {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    alpha: Vec<u8>,
}

#[inline(always)]
fn div255(x: u32) -> u32 {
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
fn rrect_sdf(x: f32, y: f32, cx: f32, cy: f32, bx: f32, by: f32, rad: f32) -> f32 {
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
            scale: 1.0,
            tx: 0.0,
            ty: 0.0,
            opacity: 1.0,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.pixels.fill(0);
    }

    pub(crate) fn set_clip(&mut self, r: RectF) {
        self.clip = RECT {
            left: (r.left.floor() as i32).clamp(0, self.w),
            top: (r.top.floor() as i32).clamp(0, self.h),
            right: (r.right.ceil() as i32).clamp(0, self.w),
            bottom: (r.bottom.ceil() as i32).clamp(0, self.h),
        };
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
        let inner_y0 = (q.top + rad + 2.0).ceil() as i32;
        let inner_y1 = (q.bottom - rad - 2.0).floor() as i32;
        let inner_x0 = (q.left + 2.0).ceil() as i32;
        let inner_x1 = (q.right - 2.0).floor() as i32;
        let mid_x0 = (q.left + rad + 2.0).ceil() as i32;
        let mid_x1 = (q.right - rad - 2.0).floor() as i32;
        let flat_y0 = (q.top + 2.0).ceil() as i32;
        let flat_y1 = (q.bottom - 2.0).floor() as i32;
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
                let cov = (1.0 - (d + 0.5).abs()).clamp(0.0, 1.0);
                if cov > 0.0 {
                    blend_over(&mut row[px as usize], sr, sg, sb, (eff * cov * 255.0 + 0.5) as u32);
                }
            }
            for px in skip1..x1 {
                let d = rrect_sdf(px as f32 + 0.5, fy, cx, cy, bx, by, rad);
                let cov = (1.0 - (d + 0.5).abs()).clamp(0.0, 1.0);
                if cov > 0.0 {
                    blend_over(&mut row[px as usize], sr, sg, sb, (eff * cov * 255.0 + 0.5) as u32);
                }
            }
        }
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
                for y in [t + j, b - 1 - j] {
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

// Minimal static COM IDWriteTextRenderer to collect DirectWrite grayscale glyph masks.
struct MaskCollector<'a> {
    write: &'a IDWriteFactory2,
    runs: Vec<(RECT, Vec<u8>)>,
    err: Option<Error>,
}

#[repr(C)]
struct StaticTextRenderer {
    vtbl: *const IDWriteTextRenderer_Vtbl,
}
unsafe impl Sync for StaticTextRenderer {}

unsafe extern "system" fn tr_qi(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    if !iid.is_null()
        && (*iid == IUnknown::IID || *iid == IDWritePixelSnapping::IID || *iid == IDWriteTextRenderer::IID)
    {
        *out = this;
        S_OK
    } else {
        *out = std::ptr::null_mut();
        E_NOINTERFACE
    }
}
unsafe extern "system" fn tr_addref(_: *mut c_void) -> u32 {
    1
}
unsafe extern "system" fn tr_release(_: *mut c_void) -> u32 {
    1
}
unsafe extern "system" fn tr_is_snap(_: *mut c_void, _: *const c_void, disabled: *mut BOOL) -> HRESULT {
    if !disabled.is_null() {
        *disabled = BOOL(0);
    }
    S_OK
}
unsafe extern "system" fn tr_transform(_: *mut c_void, _: *const c_void, mat: *mut DWRITE_MATRIX) -> HRESULT {
    if !mat.is_null() {
        *mat = DWRITE_MATRIX {
            m11: 1.0,
            m12: 0.0,
            m21: 0.0,
            m22: 1.0,
            dx: 0.0,
            dy: 0.0,
        };
    }
    S_OK
}
unsafe extern "system" fn tr_ppd(_: *mut c_void, _: *const c_void, ppd: *mut f32) -> HRESULT {
    if !ppd.is_null() {
        *ppd = 1.0;
    }
    S_OK
}
unsafe extern "system" fn tr_draw_glyph_run(
    _: *mut c_void,
    ctx: *const c_void,
    bx: f32,
    by: f32,
    measuring: DWRITE_MEASURING_MODE,
    run: *const DWRITE_GLYPH_RUN,
    _: *const DWRITE_GLYPH_RUN_DESCRIPTION,
    _: *mut c_void,
) -> HRESULT {
    if ctx.is_null() || run.is_null() || (*run).glyphCount == 0 {
        return S_OK;
    }
    let collector = &mut *(ctx as *mut MaskCollector<'_>);
    let result = (|| -> Result<()> {
        let analysis = collector.write.CreateGlyphRunAnalysis(
            run,
            None,
            DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
            measuring,
            DWRITE_GRID_FIT_MODE_DEFAULT,
            DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE,
            bx,
            by,
        )?;
        let bounds = analysis.GetAlphaTextureBounds(DWRITE_TEXTURE_ALIASED_1x1)?;
        let w = bounds.right - bounds.left;
        let h = bounds.bottom - bounds.top;
        if w > 0 && h > 0 {
            let len = (w as usize).checked_mul(h as usize).ok_or(E_OUTOFMEMORY)?;
            let mut buf = vec![0u8; len];
            analysis.CreateAlphaTexture(DWRITE_TEXTURE_ALIASED_1x1, &bounds, &mut buf)?;
            collector.runs.push((bounds, buf));
        }
        Ok(())
    })();
    if let Err(err) = result {
        let code = err.code();
        if collector.err.is_none() {
            collector.err = Some(err);
        }
        return code;
    }
    S_OK
}
unsafe extern "system" fn tr_draw_underline(
    _: *mut c_void,
    _: *const c_void,
    _: f32,
    _: f32,
    _: *const DWRITE_UNDERLINE,
    _: *mut c_void,
) -> HRESULT {
    S_OK
}
unsafe extern "system" fn tr_draw_strikethrough(
    _: *mut c_void,
    _: *const c_void,
    _: f32,
    _: f32,
    _: *const DWRITE_STRIKETHROUGH,
    _: *mut c_void,
) -> HRESULT {
    S_OK
}
unsafe extern "system" fn tr_draw_inline(
    this: *mut c_void,
    ctx: *const c_void,
    ox: f32,
    oy: f32,
    inline_obj: *mut c_void,
    sideways: BOOL,
    rtl: BOOL,
    effect: *mut c_void,
) -> HRESULT {
    if inline_obj.is_null() {
        return S_OK;
    }
    let vtbl = *(inline_obj as *const *const IDWriteInlineObject_Vtbl);
    ((*vtbl).Draw)(inline_obj, ctx, this, ox, oy, sideways, rtl, effect)
}

static TR_VTBL: IDWriteTextRenderer_Vtbl = IDWriteTextRenderer_Vtbl {
    base__: IDWritePixelSnapping_Vtbl {
        base__: IUnknown_Vtbl {
            QueryInterface: tr_qi,
            AddRef: tr_addref,
            Release: tr_release,
        },
        IsPixelSnappingDisabled: tr_is_snap,
        GetCurrentTransform: tr_transform,
        GetPixelsPerDip: tr_ppd,
    },
    DrawGlyphRun: tr_draw_glyph_run,
    DrawUnderline: tr_draw_underline,
    DrawStrikethrough: tr_draw_strikethrough,
    DrawInlineObject: tr_draw_inline,
};
static TR_OBJ: StaticTextRenderer = StaticTextRenderer { vtbl: &TR_VTBL };

pub(crate) unsafe fn rasterize_layout(
    write: &IDWriteFactory2,
    layout: &IDWriteTextLayout,
    max_w: f32,
    max_h: f32,
) -> Result<GlyphMask> {
    let cw = max_w.ceil() as i32;
    let ch = max_h.ceil() as i32;
    if cw <= 0 || ch <= 0 {
        return Ok(GlyphMask::default());
    }
    let mut collector = MaskCollector {
        write,
        runs: Vec::new(),
        err: None,
    };
    let hr = (Interface::vtable(layout).Draw)(
        layout.as_raw(),
        (&mut collector as *mut MaskCollector<'_>).cast(),
        (&TR_OBJ as *const StaticTextRenderer as *mut StaticTextRenderer).cast(),
        0.0,
        0.0,
    );
    if let Some(err) = collector.err {
        return Err(err);
    }
    hr.ok()?;

    let (mut min_l, mut min_t, mut max_r, mut max_b) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for (b, _) in &collector.runs {
        let l = b.left.max(0);
        let t = b.top.max(0);
        let r = b.right.min(cw);
        let bt = b.bottom.min(ch);
        if l < r && t < bt {
            min_l = min_l.min(l);
            min_t = min_t.min(t);
            max_r = max_r.max(r);
            max_b = max_b.max(bt);
        }
    }
    if min_l >= max_r || min_t >= max_b {
        return Ok(GlyphMask::default());
    }
    let w = (max_r - min_l) as usize;
    let h = (max_b - min_t) as usize;
    let mut alpha = vec![0u8; w * h];
    for (b, buf) in &collector.runs {
        let bw = (b.right - b.left) as usize;
        let l = b.left.max(min_l);
        let t = b.top.max(min_t);
        let r = b.right.min(max_r);
        let bt = b.bottom.min(max_b);
        if l >= r || t >= bt {
            continue;
        }
        for y in t..bt {
            let sy = (y - b.top) as usize;
            let dy = (y - min_t) as usize;
            let srow = &buf[sy * bw..];
            let drow = &mut alpha[dy * w..];
            for x in l..r {
                let s = srow[(x - b.left) as usize];
                if s != 0 {
                    let slot = &mut drow[(x - min_l) as usize];
                    let d = *slot;
                    *slot = if d == 0 {
                        s
                    } else {
                        (d as u32 + s as u32 - div255(d as u32 * s as u32)).min(255) as u8
                    };
                }
            }
        }
    }
    Ok(GlyphMask {
        x: min_l,
        y: min_t,
        w: w as u32,
        h: h as u32,
        alpha,
    })
}

pub(crate) unsafe fn rasterize_text(
    write: &IDWriteFactory2,
    text: &str,
    fmt: &IDWriteTextFormat,
    w: f32,
    h: f32,
) -> Result<GlyphMask> {
    if text.is_empty() || w <= 0.0 || h <= 0.0 {
        return Ok(GlyphMask::default());
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let layout = write.CreateTextLayout(&units, fmt, w, h)?;
    rasterize_layout(write, &layout, w, h)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ControlButton {
    Order,
    Previous,
    PlayPause,
    Next,
}

pub(crate) fn physical_size(c: &Config, scale: f32) -> SIZE {
    SIZE {
        cx: (c.width.max(176) as f32 * scale).round() as i32,
        cy: (c.height.max(96) as f32 * scale).round() as i32,
    }
}

fn lerp(a: f32, b: f32, m: f32) -> f32 {
    a + (b - a) * m
}
fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

struct Geometry {
    card: RectF,
    radius: f32,
    k: f32,
    ox: f32,
    oy: f32,
}
fn geometry(c: &Config, m: f32) -> Geometry {
    use DockMode::*;
    let (w, h) = (c.width.max(176) as f32, c.height.max(96) as f32);
    let folded = match c.dock_mode {
        Island => rect(0.0, h - 36.0, 176.0, h),
        MiniLeft => rect(0.0, (h - 56.0) * 0.5, 56.0, (h + 56.0) * 0.5),
        MiniRight => rect(w - 56.0, (h - 56.0) * 0.5, w, (h + 56.0) * 0.5),
        Floating => rect(0.0, 0.0, w, h),
    };
    let card = rect(
        lerp(folded.left, 0.0, m),
        lerp(folded.top, 0.0, m),
        lerp(folded.right, w, m),
        lerp(folded.bottom, h, m),
    );
    let (cw, ch) = (card.right - card.left, card.bottom - card.top);
    let k = (cw / w).min(ch / h);
    let ox = if c.dock_mode == MiniRight {
        card.right - w * k
    } else {
        card.left
    };
    let oy = if c.dock_mode == Island {
        card.bottom - h * k
    } else {
        (card.top + card.bottom - h * k) * 0.5
    };
    Geometry {
        card,
        radius: c.corner_radius.min(cw * 0.5).min(ch * 0.5),
        k,
        ox,
        oy,
    }
}
pub(crate) fn card_rect(c: &Config, m: f32, s: f32) -> RECT {
    let r = geometry(c, m).card;
    let px = |v: f32| (v * s).round() as i32;
    RECT {
        left: px(r.left),
        top: px(r.top),
        right: px(r.right),
        bottom: px(r.bottom),
    }
}

fn buttons(size: SIZE, s: f32) -> impl Iterator<Item = (usize, (ControlButton, RectF))> {
    let (w, h) = (size.cx as f32, size.cy as f32);
    let right = w - 12.0 * s;
    let area = |i: f32| {
        let x = right + (36.0 * i - 104.0) * s;
        rect(x, h - 44.0 * s, x + 32.0 * s, h - 12.0 * s)
    };
    [
        (ControlButton::Order, area(-1.0)),
        (ControlButton::Previous, area(0.0)),
        (ControlButton::PlayPause, area(1.0)),
        (ControlButton::Next, area(2.0)),
    ].into_iter().enumerate().filter(move |(_, (button, area))| {
        // Reserve the spectrum and its clearance on custom narrow cards.
        *button != ControlButton::Order || area.left + 0.5 >= 184.0 * s
    })
}

fn favorite_rect(size: SIZE, s: f32) -> Option<RectF> {
    // Keep at least 52 logical pixels for the title and its existing status-dot allowance.
    if size.cx as f32 + 0.5 < 210.0 * s {
        return None;
    }
    let right = size.cx as f32 - 12.0 * s;
    Some(rect(right - 32.0 * s, 4.0 * s, right, 36.0 * s))
}

pub(crate) enum ControlHit {
    Playback(ControlButton),
    Favorite,
}

pub(crate) fn hit_test(c: &Config, dpi: u32, m: f32, x: i32, y: i32) -> Option<ControlHit> {
    let scale = dpi as f32 / 96.0;
    if m < 0.90 {
        return None;
    }
    let g = geometry(c, m);
    let (x, y) = ((x as f32 - g.ox * scale) / g.k, (y as f32 - g.oy * scale) / g.k);
    let contains = |r: RectF| {
        x >= r.left - 2.0 * scale
            && x < r.right + 2.0 * scale
            && y >= r.top - 2.0 * scale
            && y < r.bottom + 2.0 * scale
    };
    let size = physical_size(c, scale);
    if favorite_rect(size, scale).is_some_and(contains) {
        return Some(ControlHit::Favorite);
    }
    buttons(size, scale).find_map(|(_, (button, r))| {
        contains(r).then_some(ControlHit::Playback(button))
    })
}

#[derive(Clone, Copy)]
pub(crate) struct Spring {
    from: f32,
    to: f32,
    pub(crate) value: f32,
    omega: f32,
    start: Instant,
}

impl Spring {
    pub(crate) fn fixed(value: f32, now: Instant) -> Self {
        Self {
            from: value,
            to: value,
            value,
            omega: 1.0,
            start: now,
        }
    }

    pub(crate) fn update(&mut self, target: f32, omega: f32, now: Instant) -> bool {
        let phase = self.omega * now.duration_since(self.start).as_secs_f32();
        self.value = if phase >= 8.0 {
            self.to
        } else {
            self.to + (self.from - self.to) * (-phase).exp() * (1.0 + phase)
        };
        if target != self.to {
            self.from = self.value;
            self.to = target;
            self.start = now;
            self.omega = omega;
        }
        self.from != self.to && now.duration_since(self.start).as_secs_f32() * self.omega < 8.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pace {
    Idle,
    Steady,
    High,
}

struct Animation {
    last_sample: Instant,
    track: Option<(String, String, String, String, u64)>,
    playing: bool,
    cover: Spring,
    zoom: Spring,
    dot: Spring,
    glyph: Spring,
    bar: Spring,
    progress: f32,
    order: Option<Order>,
    previous_order: Option<Order>,
    order_mix: Spring,
    hover: [Spring; 4],
    press: [Spring; 4],
    bands: [Spring; 12],
}

impl Animation {
    fn new() -> Self {
        let now = Instant::now();
        let fixed = |v| Spring::fixed(v, now);
        Self {
            last_sample: now,
            track: None,
            playing: false,
            cover: fixed(1.0),
            zoom: fixed(1.0),
            dot: fixed(0.0),
            glyph: fixed(1.0),
            bar: fixed(0.0),
            progress: 0.0,
            order: None,
            previous_order: None,
            order_mix: fixed(1.0),
            hover: [fixed(0.0); 4],
            press: [fixed(0.0); 4],
            bands: [fixed(2.0); 12],
        }
    }

    fn update(
        &mut self,
        c: &Config,
        media: Option<&MediaSnapshot>,
        hover: Option<ControlButton>,
        press: Option<ControlButton>,
    ) -> (bool, bool) {
        let now = Instant::now();
        let playing = media.is_some_and(|m| m.status == "Playing");
        let progress = media.and_then(|m| m.timeline?.progress_at(now, playing));
        if let Some(value) = progress {
            self.progress = value;
        }
        match media {
            Some(m) => {
                let changed = !self.track.as_ref().is_some_and(|(app, title, artist, album, cover)| {
                    app == &m.app
                        && title == &m.title
                        && artist == &m.artist
                        && album == &m.album
                        && *cover == m.cover_hash
                });
                if changed {
                    self.track = Some((
                        m.app.clone(),
                        m.title.clone(),
                        m.artist.clone(),
                        m.album.clone(),
                        m.cover_hash,
                    ));
                    if !m.cover_bytes.is_empty() {
                        self.cover = Spring::fixed(0.0, now);
                        self.zoom = Spring::fixed(0.97, now);
                    }
                }
            }
            None => self.track = None,
        }
        if playing != self.playing && media.is_some() {
            self.glyph = Spring::fixed(0.0, now);
        }
        self.playing = playing;
        let flag = |v: bool| if v { 1.0 } else { 0.0 };
        let steady = playing && (c.spectrum_enabled || (c.progress_enabled && progress.is_some()));
        let mut tween = self.cover.update(1.0, 24.0, now);
        tween |= self.zoom.update(1.0, 26.0, now);
        tween |= self.dot.update(flag(playing), 22.0, now);
        tween |= self.glyph.update(1.0, 36.0, now);
        tween |= self.bar.update(flag(progress.is_some() && c.progress_enabled), 30.0, now);
        let order = media.and_then(|m| m.order.mode);
        if order != self.order {
            self.previous_order = self.order;
            self.order = order;
            let animate = self.previous_order.is_some() && order.is_some();
            self.order_mix = Spring::fixed(if animate { 0.0 } else { 1.0 }, now);
        }
        tween |= self.order_mix.update(1.0, 36.0, now);
        for (i, button) in [
            ControlButton::Order,
            ControlButton::Previous,
            ControlButton::PlayPause,
            ControlButton::Next,
        ]
        .into_iter()
        .enumerate()
        {
            let enabled = media.is_some_and(|m| button != ControlButton::Order || m.order.next().is_some());
            let hot = enabled && hover == Some(button);
            let down = hot && press == Some(button);
            tween |= self.hover[i].update(flag(hot), if hot { 50.0 } else { 40.0 }, now);
            tween |= self.press[i].update(flag(down), if down { 70.0 } else { 40.0 }, now);
        }
        let dt = now.duration_since(self.last_sample).as_secs_f32();
        let sample = dt >= 0.002;
        let frames = (dt * 30.0).clamp(0.05, 3.0);
        if sample {
            self.last_sample = now;
        }
        let levels = (sample && playing && c.spectrum_enabled).then(crate::audio::levels);
        for (i, band) in self.bands.iter_mut().enumerate() {
            if playing && c.spectrum_enabled {
                if let Some(levels) = &levels {
                    let delta = 2.0 + 20.0 * levels[i].clamp(0.0, 1.0) - band.value;
                    let rate = 1.0 - (1.0_f32 - if delta > 0.0 { 0.30 } else { 0.10 }).powf(frames);
                    *band = Spring::fixed(band.value + delta * rate, now);
                }
            } else if c.spectrum_enabled {
                tween |= band.update(2.0, 26.0, now);
            } else {
                *band = Spring::fixed(2.0, now);
            }
        }
        (tween, steady)
    }
}

struct TitleMask {
    text: String,
    room: f32,
    height: f32,
    mask: GlyphMask,
    width: f32,
    dot_offset: f32,
}

struct ArtistMask {
    text: String,
    width: f32,
    height: f32,
    mask: GlyphMask,
}

struct Cache {
    island_title: Option<(String, f32, GlyphMask)>,
    title: Option<TitleMask>,
    artist: Option<ArtistMask>,
    cover_hash: Option<u64>,
    cover: Option<Image>,
}

impl Cache {
    fn new() -> Self {
        Self {
            island_title: None,
            title: None,
            artist: None,
            cover_hash: None,
            cover: None,
        }
    }

    fn clear_text(&mut self) {
        self.title = None;
        self.island_title = None;
        self.artist = None;
    }

    unsafe fn decode(bytes: &[u8]) -> Result<Image> {
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = SHCreateMemStream(Some(bytes)).ok_or_else(|| Error::from(E_OUTOFMEMORY))?;
        let decoder =
            wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?;
        let (mut fw, mut fh) = (0u32, 0u32);
        frame.GetSize(&mut fw, &mut fh)?;
        if fw == 0 || fh == 0 {
            return Err(Error::new(E_INVALIDARG, "Empty cover dimensions"));
        }
        let converter = wic.CreateFormatConverter()?;
        if fw > 256 || fh > 256 {
            let longest = u64::from(fw.max(fh));
            let scaled = |n: u32| ((u64::from(n) * 256 + longest / 2) / longest).max(1) as u32;
            let scaler = wic.CreateBitmapScaler()?;
            scaler.Initialize(
                &frame,
                scaled(fw),
                scaled(fh),
                WICBitmapInterpolationModeHighQualityCubic,
            )?;
            converter.Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
        } else {
            converter.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
        }
        let (mut w, mut h) = (0u32, 0u32);
        converter.GetSize(&mut w, &mut h)?;
        let count = (w as usize)
            .checked_mul(h as usize)
            .filter(|n| n.checked_mul(4).is_some())
            .ok_or(E_OUTOFMEMORY)?;
        let mut pixels = vec![0u32; count];
        let bytes_out = std::slice::from_raw_parts_mut(pixels.as_mut_ptr().cast::<u8>(), count * 4);
        converter.CopyPixels(std::ptr::null(), w * 4, bytes_out)?;
        Ok(Image { w, h, pixels })
    }

    unsafe fn update_cover(&mut self, media: Option<&MediaSnapshot>) {
        let cover = media.filter(|m| !m.cover_bytes.is_empty());
        let hash = cover.map(|m| m.cover_hash);
        if self.cover_hash == hash {
            return;
        }
        self.cover = None;
        if let Some(m) = cover {
            match Self::decode(&m.cover_bytes) {
                Ok(decoded) => self.cover = Some(decoded),
                Err(err) => crate::log(format_args!("WARN cover decode: {err}")),
            }
        }
        self.cover_hash = hash;
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw(
        &mut self,
        surf: &mut Surface<'_>,
        c: &Config,
        media: Option<&MediaSnapshot>,
        fonts: &Fonts,
        size: SIZE,
        s: f32,
        a: &Animation,
        m: f32,
        write: &IDWriteFactory2,
        origin: Option<(f32, f32)>,
    ) -> Result<()> {
        let (w, h) = (size.cx as f32, size.cy as f32);
        let g = geometry(c, m);
        let radius = g.radius * s;
        let card = card_rect(c, m, s);
        let (l, t, rr, b) = (
            card.left as f32,
            card.top as f32,
            card.right as f32,
            card.bottom as f32,
        );
        let ac = 1.0 - smooth(m / 0.30);
        let ae = smooth((m - 0.60) / 0.40);
        let left = 98.0 * s;
        let right = w - 12.0 * s;
        let artist_bottom = h - 46.0 * s;
        let artist_h = (c.artist_size * 1.5).ceil() * s;
        let artist_top = artist_bottom - artist_h;
        let title_h = (c.title_size * 1.4).ceil() * s;
        let title_top = artist_top - s - title_h;
        let favorite = favorite_rect(size, s);
        let title_right = favorite.map_or(right, |area| area.left - 2.0 * s);
        let room = title_right - left - if media.is_some() { 14.0 * s } else { 0.0 };
        let title = media.map_or("Floatune", |m| m.title.as_str());

        if room <= 0.0 {
            self.title = None;
        } else if !self
            .title
            .as_ref()
            .is_some_and(|t| t.text == title && t.room == room && t.height == title_h)
        {
            let text: Vec<_> = title.encode_utf16().collect();
            let layout = write.CreateTextLayout(&text, &fonts.title, room, title_h)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            let mut lines = [DWRITE_LINE_METRICS::default()];
            let mut count = 0;
            let dot_offset = if layout.GetLineMetrics(Some(&mut lines), &mut count).is_ok() && count == 1 {
                metrics.top + lines[0].baseline - 0.37 * c.title_size * s
            } else {
                title_h * 0.5
            };
            let mask = rasterize_layout(write, &layout, room, title_h)?;
            self.title = Some(TitleMask {
                text: title.to_owned(),
                room,
                height: title_h,
                mask,
                width: metrics.widthIncludingTrailingWhitespace.min(room),
                dot_offset,
            });
        }
        if c.dock_mode == DockMode::Island
            && ac > 0.001
            && !self
                .island_title
                .as_ref()
                .is_some_and(|(old, old_h, _)| old == title && *old_h == title_h)
        {
            let mask = rasterize_text(write, title, &fonts.title, 96.0 * s, title_h)?;
            self.island_title = Some((title.to_owned(), title_h, mask));
        }

        let (ox, oy) = origin.unwrap_or_default();
        if origin.is_none() {
            surf.clear();
        }
        surf.set_opacity(1.0);
        surf.set_transform(1.0, ox, oy);
        surf.fill_rounded_rect(rect(l, t, rr, b), radius, c.bg_color, c.bg_alpha as f32 / 255.0);
        surf.stroke_rounded_rect(rect(l, t, rr, b), radius, 0xffffff, 0.08);

        let slot = geometry(c, m.max(0.60));
        let lh = c.height.max(96) as f32;
        let lw = c.width.max(176) as f32;
        let (x0, y0, d0, r0) = match c.dock_mode {
            DockMode::Island => (4.0, lh - 32.0, 28.0, 14.0),
            DockMode::MiniRight => (lw - 48.0, (lh - 40.0) * 0.5, 40.0, 10.0),
            _ => (8.0, (lh - 40.0) * 0.5, 40.0, 10.0),
        };
        let q = (m / 0.60).clamp(0.0, 1.0);
        let pad = (lerp(x0, slot.ox + 12.0 * slot.k, q) * s).round();
        let top = (lerp(y0, slot.oy + 12.0 * slot.k, q) * s).round();
        let side = (lerp(d0, 72.0 * slot.k, q) * s).round();
        let r = (lerp(r0, (slot.radius - 12.0 * slot.k).min(12.0 * slot.k).max(2.0), q) * s)
            .min(side * 0.5);
        let tile = rect(pad, top, pad + side, top + side);
        if let Some(cover) = self
            .cover
            .as_ref()
            .filter(|_| media.is_some_and(|m| !m.cover_bytes.is_empty()))
        {
            let inset = ((side - side * a.zoom.value) * 0.5).round();
            let dst = rect(pad + inset, top + inset, pad + side - inset, top + side - inset);
            let cr = r * a.zoom.value;
            surf.blit_cover(cover, dst, cr, a.cover.value);
            surf.stroke_rounded_rect(dst, cr, 0xffffff, 0.06);
        } else {
            surf.fill_rounded_rect(tile, r, 0xffffff, 0.05);
            let z = (side / (72.0 * s)).clamp(0.5, 1.0);
            let span = side / z;
            let shift = (span - 72.0 * s) * 0.5;
            surf.set_transform(z, ox + pad, oy + top);
            surf.draw_mask(
                &fonts.note_mask,
                shift,
                shift,
                rect(0.0, 0.0, span, span),
                c.artist_color,
                0.55,
            );
        }

        surf.set_transform(1.0, ox, oy);
        if ac > 0.001 {
            let island = c.dock_mode == DockMode::Island;
            let dx = pad + side - 32.0 * s;
            let cy = if island {
                top + side * 0.5
            } else {
                top + side - 8.0 * s
            };
            if island {
                if let Some((_, _, mask)) = &self.island_title {
                    let tx = 44.0 * s + dx;
                    let ty = cy - title_h * 0.5;
                    surf.draw_mask(
                        mask,
                        tx,
                        ty,
                        rect(tx, ty, tx + 96.0 * s, ty + title_h),
                        c.title_color,
                        ac,
                    );
                }
            }
            if media.is_some() {
                let cx = if island {
                    158.0 * s + dx
                } else {
                    pad + side - 8.0 * s
                };
                let dot = a.dot.value;
                if island && c.spectrum_enabled {
                    for (j, bands) in a.bands.chunks_exact(3).enumerate() {
                        let height = 2.0 + (bands.iter().map(|b| b.value).fold(2.0, f32::max) - 2.0) * 0.6;
                        let x = ((151.0 + 4.0 * j as f32) * s + dx).round();
                        surf.fill_rounded_rect(
                            rect(x, (cy - height * s * 0.5).round(), x + (2.0 * s).round(), (cy + height * s * 0.5).round()),
                            s,
                            c.accent_color,
                            0.62 * ac * dot,
                        );
                    }
                    surf.fill_circle(cx, cy, 2.0 * s, c.artist_color, 0.45 * (1.0 - dot) * ac);
                } else {
                    if !island {
                        surf.fill_circle(cx, cy, 5.0 * s, c.bg_color, (c.bg_alpha as f32 / 255.0) * ac);
                    }
                    surf.fill_circle(cx, cy, 4.0 * s, c.accent_color, 0.14 * dot * ac);
                    let rgb = lerp_rgb(c.artist_color, c.accent_color, dot);
                    surf.fill_circle(cx, cy, 2.0 * s, rgb, lerp(0.45, 0.95, dot) * ac);
                }
            }
        }
        if ae <= 0.001 {
            surf.reset_transform();
            surf.set_opacity(1.0);
            return Ok(());
        }

        surf.set_transform(g.k, ox + g.ox * s, oy + g.oy * s);
        surf.set_opacity(ae);
        let artist = media.map_or("等待媒体播放", |m| {
            if m.artist.is_empty() {
                &m.app
            } else {
                &m.artist
            }
        });
        let artist_w = (right - left).max(0.0);
        if artist_w > 0.0 && artist_h > 0.0 {
            if !self.artist.as_ref().is_some_and(|a| {
                a.text == artist && a.width == artist_w && a.height == artist_h
            }) {
                let mask = rasterize_text(write, artist, &fonts.artist, artist_w, artist_h)?;
                self.artist = Some(ArtistMask {
                    text: artist.to_owned(),
                    width: artist_w,
                    height: artist_h,
                    mask,
                });
            }
            if let Some(a_mask) = &self.artist {
                surf.draw_mask(
                    &a_mask.mask,
                    left,
                    artist_top,
                    rect(left, artist_top, right, artist_bottom),
                    c.artist_color,
                    1.0,
                );
            }
        }
        if let Some(title) = &self.title {
            surf.draw_mask(
                &title.mask,
                left,
                title_top,
                rect(left, title_top, left + room, title_top + title_h),
                c.title_color,
                1.0,
            );
            if media.is_some() {
                let px = left + title.width + 10.0 * s;
                let py = title_top + title.dot_offset;
                let k = a.dot.value;
                surf.fill_circle(px, py, 4.0 * s, c.accent_color, 0.14 * k);
                let rgb = lerp_rgb(c.artist_color, c.accent_color, k);
                surf.fill_circle(px, py, 2.0 * s, rgb, lerp(0.45, 0.95, k));
            }
        }
        // SMTC exposes neither the favorite state nor a command to change it.
        if let Some(area) = favorite {
            surf.draw_mask(
                &fonts.favorite_mask,
                area.left,
                area.top,
                area,
                c.accent_color,
                if media.is_some() { 0.62 } else { 0.22 },
            );
        }
        if c.spectrum_enabled {
            for (i, band) in a.bands.iter().enumerate() {
                let x = left + i as f32 * 6.0 * s;
                surf.fill_rounded_rect(
                    rect(x, h - (12.0 + band.value) * s, x + 3.0 * s, h - 12.0 * s),
                    1.5 * s,
                    c.accent_color,
                    0.50,
                );
            }
        }
        if right > left && a.bar.value > 0.0 {
            surf.fill_rounded_rect(
                rect(left, h - 8.0 * s, right, h - 6.0 * s),
                s,
                c.accent_color,
                0.10 * a.bar.value,
            );
            let played = (right - left) * a.progress;
            if played.round() > 0.0 {
                surf.fill_rounded_rect(
                    rect(left, h - 8.0 * s, (left + played.max(2.0 * s)).min(right), h - 6.0 * s),
                    s,
                    c.accent_color,
                    0.82 * a.bar.value,
                );
            }
        }
        for (i, (button, area)) in buttons(size, s) {
            let hv = a.hover[i].value;
            let down = a.press[i].value;
            let scale = 1.0 - 0.06 * down;
            let cx = (area.left + area.right) * 0.5;
            let cy = (area.top + area.bottom) * 0.5;
            surf.set_transform(
                g.k * scale,
                ox + g.ox * s + g.k * cx * (1.0 - scale),
                oy + g.oy * s + g.k * cy * (1.0 - scale),
            );
            if media.is_some() {
                surf.fill_rounded_rect(area, 8.0 * s, 0xffffff, 0.06 * hv + 0.04 * down);
            }
            let (mask, alpha) = match button {
                ControlButton::Order => {
                    let mix = a.order_mix.value.clamp(0.0, 1.0);
                    let enabled = media.is_some_and(|m| m.order.next().is_some());
                    for (mode, weight) in [(a.previous_order, 1.0 - mix), (a.order, mix)] {
                        if weight <= 0.0 { continue; }
                        let index = match mode { Some(Order::Track) => 1, Some(Order::Shuffle) => 2, _ => 0 };
                        let (color, alpha) = if !enabled {
                            (c.accent_color, 0.22)
                        } else if mode == Some(Order::Sequential) {
                            (lerp_rgb(c.artist_color, c.accent_color, hv), 0.45 + 0.55 * hv)
                        } else {
                            (c.accent_color, 0.62 + 0.38 * hv)
                        };
                        let z = scale * (0.92 + 0.08 * weight);
                        surf.set_transform(g.k * z, ox + g.ox * s + g.k * cx * (1.0 - z),
                            oy + g.oy * s + g.k * cy * (1.0 - z));
                        surf.draw_mask(&fonts.order_masks[index], area.left, area.top, area, color, alpha * weight);
                    }
                    continue;
                }
                ControlButton::Previous => (&fonts.prev_mask, 0.62 * (1.0 + 0.6 * hv)),
                ControlButton::Next => (&fonts.next_mask, 0.62 * (1.0 + 0.6 * hv)),
                ControlButton::PlayPause => (
                    if a.playing {
                        &fonts.pause_mask
                    } else {
                        &fonts.play_mask
                    },
                    a.glyph.value,
                ),
            };
            surf.draw_mask(
                mask,
                area.left,
                area.top,
                area,
                c.accent_color,
                if media.is_none() { 0.22 } else { alpha },
            );
        }
        surf.reset_transform();
        surf.set_opacity(1.0);
        Ok(())
    }
}

fn lerp_rgb(a: u32, b: u32, t: f32) -> u32 {
    let ch = |shift: u32| -> u32 {
        let v0 = ((a >> shift) & 255) as f32;
        let v1 = ((b >> shift) & 255) as f32;
        (v0 + (v1 - v0) * t + 0.5).clamp(0.0, 255.0) as u32
    };
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

struct Fonts {
    scale_bits: u32,
    family: String,
    sizes: (u32, u32),
    title: IDWriteTextFormat,
    artist: IDWriteTextFormat,
    favorite_mask: GlyphMask,
    order_masks: [GlyphMask; 3],
    prev_mask: GlyphMask,
    next_mask: GlyphMask,
    play_mask: GlyphMask,
    pause_mask: GlyphMask,
    note_mask: GlyphMask,
}

unsafe fn font(
    factory: &IDWriteFactory2,
    family: PCWSTR,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    icon: bool,
) -> Result<IDWriteTextFormat> {
    let fmt = factory.CreateTextFormat(
        family,
        None,
        weight,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        size,
        w!(""),
    )?;
    fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
    fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
    if icon {
        fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
    } else {
        let sign = factory.CreateEllipsisTrimmingSign(&fmt)?;
        fmt.SetTrimming(
            &DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                ..Default::default()
            },
            &sign,
        )?;
    }
    Ok(fmt)
}

pub(crate) struct Renderer {
    animation: Animation,
    morph: Spring,
    cache: Cache,
    dib: Option<Dib>,
    fonts: Option<Fonts>,
    icon_family: PCWSTR,
    write: IDWriteFactory2,
    _apartment: Apartment,
}

impl Renderer {
    pub unsafe fn new(initial: f32) -> Result<Self> {
        let apartment = Apartment::enter()?;
        let write = DWriteCreateFactory::<IDWriteFactory2>(DWRITE_FACTORY_TYPE_SHARED)?;
        let mut collection = None;
        write.GetSystemFontCollection(&mut collection, false)?;
        let mut exists = BOOL::default();
        if let Some(collection) = collection {
            let mut index = 0;
            collection.FindFamilyName(w!("Segoe Fluent Icons"), &mut index, &mut exists)?;
        }
        let icon_family = if exists.as_bool() {
            w!("Segoe Fluent Icons")
        } else {
            w!("Segoe MDL2 Assets")
        };
        Ok(Self {
            animation: Animation::new(),
            morph: Spring::fixed(initial, Instant::now()),
            cache: Cache::new(),
            dib: None,
            fonts: None,
            icon_family,
            write,
            _apartment: apartment,
        })
    }

    pub fn morph(&self) -> f32 {
        self.morph.value
    }

    pub(crate) fn reset_morph(&mut self, expanded: bool) {
        self.morph = Spring::fixed(if expanded { 1.0 } else { 0.0 }, Instant::now());
    }

    pub(crate) fn writer(&self) -> &IDWriteFactory2 {
        &self.write
    }

    pub(crate) fn symbols(&self) -> PCWSTR {
        self.icon_family
    }

    pub(crate) unsafe fn snapshot(&self) -> Result<Image> {
        let dib = self.dib.as_ref().ok_or(E_FAIL)?;
        let len = (dib.size.cx as usize) * (dib.size.cy as usize);
        let pixels = std::slice::from_raw_parts(dib.pixels, len).to_vec();
        Ok(Image {
            w: dib.size.cx as u32,
            h: dib.size.cy as u32,
            pixels,
        })
    }

    unsafe fn ensure_fonts(&mut self, c: &Config, scale: f32) -> Result<()> {
        let scale_bits = scale.to_bits();
        let sizes = (c.title_size.to_bits(), c.artist_size.to_bits());
        if self
            .fonts
            .as_ref()
            .map(|f| (f.scale_bits, &f.family, f.sizes))
            != Some((scale_bits, &c.font_family, sizes))
        {
            self.cache.clear_text();
            let name = HSTRING::from(c.font_family.as_str());
            let family = PCWSTR(name.as_ptr());
            let title = font(
                &self.write,
                family,
                c.title_size * scale,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                false,
            )?;
            let artist = font(
                &self.write,
                family,
                c.artist_size * scale,
                DWRITE_FONT_WEIGHT_NORMAL,
                false,
            )?;
            let main_fmt = font(
                &self.write,
                self.icon_family,
                20.0 * scale,
                DWRITE_FONT_WEIGHT_NORMAL,
                true,
            )?;
            let note_fmt = font(
                &self.write,
                self.icon_family,
                24.0 * scale,
                DWRITE_FONT_WEIGHT_NORMAL,
                true,
            )?;
            let icon_fmt = font(
                &self.write,
                self.icon_family,
                16.0 * scale,
                DWRITE_FONT_WEIGHT_NORMAL,
                true,
            )?;
            let btn = 32.0 * scale;
            let icon = |symbol: &str| rasterize_text(&self.write, symbol, &icon_fmt, btn, btn);
            let favorite_mask = icon("\u{EB51}")?;
            let order_masks = [icon("\u{E8EE}")?, icon("\u{E8ED}")?, icon("\u{E8B1}")?];
            let prev_mask = rasterize_text(&self.write, "\u{E892}", &icon_fmt, btn, btn)?;
            let next_mask = rasterize_text(&self.write, "\u{E893}", &icon_fmt, btn, btn)?;
            let play_mask = rasterize_text(&self.write, "\u{E768}", &main_fmt, btn, btn)?;
            let pause_mask = rasterize_text(&self.write, "\u{E769}", &main_fmt, btn, btn)?;
            let note_mask = rasterize_text(&self.write, "\u{E8D6}", &note_fmt, 72.0 * scale, 72.0 * scale)?;
            self.fonts = Some(Fonts {
                scale_bits,
                family: c.font_family.clone(),
                sizes,
                title,
                artist,
                favorite_mask,
                order_masks,
                prev_mask,
                next_mask,
                play_mask,
                pause_mask,
                note_mask,
            });
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn preview(
        &mut self,
        surf: &mut Surface<'_>,
        c: &Config,
        s: f32,
        m: f32,
        x: f32,
        y: f32,
        sample: &MediaSnapshot,
    ) -> Result<()> {
        self.ensure_fonts(c, s)?;
        let mut a = Animation::new();
        a.playing = true;
        a.dot.value = 1.0;
        a.progress = 0.42;
        a.bar.value = if c.progress_enabled { 1.0 } else { 0.0 };
        for (band, height) in a
            .bands
            .iter_mut()
            .zip([6., 10., 14., 8., 18., 12., 5., 9., 15., 7., 11., 4.])
        {
            band.value = height;
        }
        self.cache.draw(
            surf,
            c,
            Some(sample),
            self.fonts.as_ref().ok_or(E_FAIL)?,
            physical_size(c, s),
            s,
            &a,
            m,
            &self.write,
            Some((x, y)),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub unsafe fn paint(
        &mut self,
        hwnd: HWND,
        c: &Config,
        dpi: u32,
        media: Option<&MediaSnapshot>,
        expanded: bool,
        hovered: Option<ControlButton>,
        pressed: Option<ControlButton>,
    ) -> Result<Pace> {
        let scale = dpi as f32 / 96.0;
        let size = physical_size(c, scale);
        if self.dib.as_ref().map(|d| d.size) != Some(size) {
            self.dib = Some(Dib::new(size)?);
        }
        self.ensure_fonts(c, scale)?;
        let (Some(dib), Some(fonts)) = (&mut self.dib, &self.fonts) else {
            return Err(Error::from(E_FAIL));
        };
        let moving = if c.dock_mode == DockMode::Floating {
            self.morph = Spring::fixed(1.0, Instant::now());
            false
        } else {
            self.morph.update(
                if expanded { 1.0 } else { 0.0 },
                if expanded { 24.0 } else { 18.0 },
                Instant::now(),
            )
        };
        let (tween, steady) = self.animation.update(c, media, hovered, pressed);
        let pace = if moving || tween {
            Pace::High
        } else if steady {
            Pace::Steady
        } else {
            Pace::Idle
        };
        self.cache.update_cover(media);
        {
            let mut surf = Surface::new(dib);
            self.cache.draw(
                &mut surf,
                c,
                media,
                fonts,
                size,
                scale,
                &self.animation,
                self.morph.value,
                &self.write,
                None,
            )?;
        }
        dib.present_alpha(hwnd, 255)?;
        Ok(pace)
    }
}
