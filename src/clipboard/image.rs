//! Packed CF_DIB input is untrusted. Only normalized pixels reach WIC.
use crate::render::{Apartment, Image};
use std::hash::{DefaultHasher, Hasher};
use std::ptr::{null, null_mut};
use windows::core::{Interface, Result};
use windows::Win32::{
    Foundation::{E_FAIL, E_OUTOFMEMORY},
    Graphics::Imaging::*,
    System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER, STREAM_SEEK_END, STREAM_SEEK_SET},
    UI::Shell::SHCreateMemStream,
};

const HEADER: usize = 40;
const MAX_DIB_BYTES: usize = 32 * 1024 * 1024;
const MAX_SIDE: u32 = 16_384;
const MAX_PNG_BYTES: u64 = 2 * 1024 * 1024;

pub(crate) struct ClipImage {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(super) hash: u64,
    pub(super) png: Box<[u8]>,
    pub(crate) thumbnail: Image,
}

// Copy only the validated scanlines while the clipboard is locked. Channel
// conversion, hashing and compression run after CloseClipboard.
pub(super) struct Dib {
    width: u32,
    height: u32,
    bottom_up: bool,
    stride: usize,
    bytes_per_pixel: usize,
    bgr: [usize; 3],
    alpha: Option<usize>,
    rows: Vec<u8>,
}

impl Dib {
    pub(super) fn parse(data: &[u8]) -> Option<Self> {
        if !(HEADER..=MAX_DIB_BYTES).contains(&data.len()) { return None; }
        let dword = |i: usize| Some(u32::from_le_bytes(data.get(i..i + 4)?.try_into().ok()?));
        let header = dword(0)? as usize;
        let width = dword(4)?;
        let signed_height = dword(8)? as i32;
        let height = signed_height.unsigned_abs();
        let planes_depth = dword(12)?;
        let compression = dword(16)?;
        let declared = dword(20)? as usize;
        let colors = dword(32)?;
        if !matches!(header, 40 | 52 | 56 | 108 | 124) || header > data.len()
            || !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height)
            || planes_depth & 0xffff != 1 || !matches!(compression, 0 | 3)
            || colors > 256 || (header == 124 && (dword(112)? != 0 || dword(116)? != 0)) {
            return None;
        }
        let bytes_per_pixel: usize = match planes_depth >> 16 {
            24 => 3,
            32 => 4,
            _ => return None,
        };
        let mut offset = header;
        let mut bgr = [0, 1, 2];
        let mut alpha = None;
        if compression == 3 {
            // BITMAPINFOHEADER has three trailing masks. Later headers embed
            // them at the same byte offsets. Accept disjoint full-byte channels.
            if header == HEADER { offset += 12; }
            let mut used = 0u32;
            let mut channel = |mask: u32| {
                let index = (0..bytes_per_pixel).find(|i| mask == 0xffu32 << (i * 8))?;
                if used & mask != 0 { return None; }
                used |= mask;
                Some(index)
            };
            bgr = [channel(dword(48)?)?, channel(dword(44)?)?, channel(dword(40)?)?];
            if header >= 56 {
                let mask = dword(52)?;
                if mask != 0 { alpha = Some(channel(mask)?); }
            }
        }
        // The bounds above also bound the stride and palette on 32-bit hosts.
        offset += colors as usize * 4;
        let stride = (width as usize * bytes_per_pixel + 3) & !3;
        let size = stride.checked_mul(height as usize)?;
        let decoded = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if decoded > MAX_DIB_BYTES - HEADER || (declared != 0 && declared != size) { return None; }
        let rows = data.get(offset..offset.checked_add(size)?)?.to_vec();
        Some(Self { width, height, bottom_up: signed_height > 0, stride, bytes_per_pixel, bgr, alpha, rows })
    }

    fn normalize(self) -> Vec<u8> {
        let mut pixels = Vec::with_capacity((self.width * self.height * 4) as usize);
        let [b, g, r] = self.bgr;
        for y in 0..self.height {
            let row = (if self.bottom_up { self.height - 1 - y } else { y }) as usize * self.stride;
            let end = row + self.width as usize * self.bytes_per_pixel;
            for p in self.rows[row..end].chunks_exact(self.bytes_per_pixel) {
                // The high byte of BI_RGB is reserved, often all zeroes.
                pixels.extend_from_slice(&[p[b], p[g], p[r], self.alpha.map_or(255, |a| p[a])]);
            }
        }
        pixels
    }

    pub(super) fn encode(self) -> Result<ClipImage> {
        let (width, height) = (self.width, self.height);
        let pixels = self.normalize();
        let mut hash = DefaultHasher::new();
        hash.write(&pixels);
        unsafe {
            let _apartment = Apartment::enter()?;
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let stream = SHCreateMemStream(None).ok_or(E_OUTOFMEMORY)?;
            let region = wic.CreateStream()?;
            // Reserve one overflow byte so even a short write at the region
            // boundary cannot turn a truncated PNG into an accepted image.
            region.InitializeFromIStreamRegion(&stream, 0, MAX_PNG_BYTES + 1)?;
            let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, null())?;
            encoder.Initialize(&region, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            encoder.CreateNewFrame(&mut frame, null_mut())?;
            let frame = frame.ok_or(E_FAIL)?;
            frame.Initialize(None)?;
            frame.SetSize(width, height)?;
            let mut format = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut format)?;
            if format != GUID_WICPixelFormat32bppBGRA { return Err(E_FAIL.into()); }
            frame.WritePixels(height, width * 4, &pixels)?;
            frame.Commit()?;
            encoder.Commit()?;
            // The backing stream reports bytes written, not the region capacity.
            let mut len = 0;
            stream.Seek(0, STREAM_SEEK_END, Some(&mut len))?;
            if !(1..=MAX_PNG_BYTES).contains(&len) { return Err(E_FAIL.into()); }
            stream.Seek(0, STREAM_SEEK_SET, None)?;
            let mut png = vec![0u8; len as usize].into_boxed_slice();
            let mut read = 0;
            stream.Read(png.as_mut_ptr().cast(), len as u32, Some(&mut read)).ok()?;
            if read != len as u32 { return Err(E_FAIL.into()); }

            let bitmap = wic.CreateBitmapFromMemory(width, height, &format, width * 4, &pixels)?;
            let mut source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &bitmap)?;
            let scale = (48.0 / width as f32).min(32.0 / height as f32).min(1.0);
            let w = (width as f32 * scale).round().max(1.0) as u32;
            let h = (height as f32 * scale).round().max(1.0) as u32;
            if scale < 1.0 {
                let scaler = wic.CreateBitmapScaler()?;
                scaler.Initialize(&source, w, h, WICBitmapInterpolationModeFant)?;
                source = scaler.cast()?;
            }
            let mut pixels = vec![0u32; (w * h) as usize];
            let bytes = std::slice::from_raw_parts_mut(pixels.as_mut_ptr().cast(), pixels.len() * 4);
            source.CopyPixels(null(), w * 4, bytes)?;
            Ok(ClipImage { width, height, hash: hash.finish(), png, thumbnail: Image { w, h, pixels } })
        }
    }
}

impl ClipImage {
    // Standard bottom-up 32-bpp BI_RGB for widest Win32 paste compatibility.
    pub(super) fn to_dib(&self) -> Result<Vec<u8>> {
        unsafe {
            let _apartment = Apartment::enter()?;
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let stream = SHCreateMemStream(Some(&self.png)).ok_or(E_OUTOFMEMORY)?;
            let decoder = wic.CreateDecoderFromStream(&stream, null(), WICDecodeMetadataCacheOnDemand)?;
            let frame = decoder.GetFrame(0)?;
            let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &frame)?;
            let row_bytes = (self.width * 4) as usize;
            let size = row_bytes * self.height as usize;
            let mut dib = vec![0; HEADER + size];
            dib[..4].copy_from_slice(&(HEADER as u32).to_le_bytes());
            dib[4..8].copy_from_slice(&self.width.to_le_bytes());
            dib[8..12].copy_from_slice(&(self.height as i32).to_le_bytes());
            dib[12..16].copy_from_slice(&[1, 0, 32, 0]);
            dib[20..24].copy_from_slice(&(size as u32).to_le_bytes());
            let pixels = &mut dib[HEADER..];
            source.CopyPixels(null(), self.width * 4, pixels)?;
            let half = self.height as usize / 2;
            let (upper, lower) = pixels.split_at_mut(half * row_bytes);
            let lower_offset = lower.len() - half * row_bytes;
            for (top, bottom) in upper.chunks_exact_mut(row_bytes)
                .zip(lower[lower_offset..].chunks_exact_mut(row_bytes).rev()) {
                top.swap_with_slice(bottom);
            }
            Ok(dib)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(width: i32, height: i32, depth: u16) -> Vec<u8> {
        let mut data = vec![0; HEADER];
        data[0] = HEADER as u8;
        data[4..8].copy_from_slice(&width.to_le_bytes());
        data[8..12].copy_from_slice(&height.to_le_bytes());
        data[12] = 1;
        data[14..16].copy_from_slice(&depth.to_le_bytes());
        data
    }

    #[test]
    fn padded_bottom_up_bgr_and_top_down_bgrx_normalize_identically() -> Result<()> {
        let mut a = header(1, 2, 24);
        a.extend([4, 5, 6, 99, 1, 2, 3, 98]);
        let mut b = header(1, -2, 32);
        b.extend([1, 2, 3, 0, 4, 5, 6, 120]);
        for data in [a, b] {
            assert_eq!(Dib::parse(&data).ok_or(E_FAIL)?.normalize(), [1, 2, 3, 255, 4, 5, 6, 255]);
        }
        Ok(())
    }

    #[test]
    fn bitfields_honor_trailing_or_embedded_masks_and_color_table() -> Result<()> {
        for size in [40, 52, 56, 108, 124] {
            for depth in [24, 32] {
                let mut data = header(1, 1, depth);
                data[0] = size;
                data[16] = 3;
                data[32] = 1;
                data.extend([0xffu32, 0xff00, 0xff0000].into_iter().flat_map(u32::to_le_bytes));
                data.resize(usize::from(size.max(52)), 0);
                data.extend([0, 0, 0, 0, 1, 2, 3, 4]);
                assert_eq!(Dib::parse(&data).ok_or(E_FAIL)?.normalize(), [3, 2, 1, 255]);
            }
        }
        Ok(())
    }

    #[test]
    fn rejects_invalid_dimensions_headers_stride_and_allocation_bounds() {
        let mut data = header(1, 1, 24);
        data.extend([1, 2, 3, 0]);
        for len in 0..data.len() { assert!(Dib::parse(&data[..len]).is_none()); }
        for (at, value) in [(0, 39u32), (0, 41), (0, 124), (0, u32::MAX), (4, 0), (4, u32::MAX),
            (4, MAX_SIDE + 1), (8, 0), (8, 1 << 31), (12, 24 << 16), (12, (16 << 16) + 1),
            (16, 1), (16, 3), (20, 3), (20, u32::MAX), (32, 1), (32, u32::MAX)] {
            let mut bad = data.clone();
            bad[at..at + 4].copy_from_slice(&value.to_le_bytes());
            assert!(Dib::parse(&bad).is_none(), "offset {at}, value {value}");
        }
        data.resize(MAX_DIB_BYTES + 1, 0);
        assert!(Dib::parse(&data).is_none());
        data.pop();
        assert!(Dib::parse(&data).is_some());
        data[..HEADER].copy_from_slice(&header(4096, 2048, 24));
        assert!(Dib::parse(&data).is_none()); // 32-bit writeback would exceed the limit.
        data[..HEADER].copy_from_slice(&header(16_385, 1, 24));
        assert!(Dib::parse(&data).is_none());
    }

    #[test]
    fn rejects_bad_masks_and_v5_profile_offsets() {
        let mut data = header(1, -1, 24);
        data[16] = 3;
        data.extend([0xff0000u32, 0xff00, 0xff, 0].into_iter().flat_map(u32::to_le_bytes));
        for mask in [0u32, 0xff, 0xfff000, 0xff000000, 0xf0f000] {
            data[40..44].copy_from_slice(&mask.to_le_bytes());
            assert!(Dib::parse(&data).is_none());
        }
        data[0] = 124;
        data[16] = 0;
        data.resize(128, 0);
        data[112] = 124;
        data[116] = 4;
        assert!(Dib::parse(&data).is_none());
    }

    #[test]
    fn wic_png_round_trip_preserves_pixels_hash_and_scales_thumbnail() -> Result<()> {
        let mut data = header(96, 64, 24);
        for y in 0..64u8 {
            for x in 0..96u8 { data.extend([x, y, 255]); }
        }
        let image = Dib::parse(&data).ok_or(E_FAIL)?.encode()?;
        assert_eq!(&image.png[..8], b"\x89PNG\r\n\x1a\n");
        assert!(image.png.len() < data.len());
        assert_eq!((image.thumbnail.w, image.thumbnail.h), (48, 32));
        let output = image.to_dib()?;
        assert_eq!(&output[8..12], &64i32.to_le_bytes());
        assert_eq!(&output[12..20], &[1, 0, 32, 0, 0, 0, 0, 0]);
        assert_eq!(&output[HEADER..HEADER + 4], &[0, 0, 255, 255]);
        assert_eq!(Dib::parse(&output).ok_or(E_FAIL)?.encode()?.hash, image.hash);
        Ok(())
    }

    #[test]
    fn wic_thumbnail_premultiplies_explicit_alpha_without_upscaling() -> Result<()> {
        let mut data = header(1, -1, 32);
        data[0] = 56;
        data[16] = 3;
        data.extend([0xff0000u32, 0xff00, 0xff, 0xff000000].into_iter().flat_map(u32::to_le_bytes));
        data.extend([0, 0, 255, 128]);
        let image = Dib::parse(&data).ok_or(E_FAIL)?.encode()?;
        assert_eq!(image.thumbnail.pixels, [0x80800000]);
        assert_eq!(&image.to_dib()?[HEADER..], &[0, 0, 255, 128]);
        Ok(())
    }

    #[test]
    fn wic_rejects_incompressible_png_over_two_mib() -> Result<()> {
        let mut data = header(1024, 1024, 24);
        let mut noise = 1u32;
        for _ in 0..(1024 * 1024 * 3 / 4) {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            data.extend(noise.to_le_bytes());
        }
        assert!(Dib::parse(&data).ok_or(E_FAIL)?.encode().is_err());
        Ok(())
    }
}
