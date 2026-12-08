use crate::{config::Config, smtc::MediaSnapshot};
use windows::core::{w, Error, Result, HSTRING, PCWSTR};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::{
    Direct2D::{Common::*, *}, DirectWrite::*, Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
    Gdi::*, Imaging::*,
};
use windows::Win32::System::Com::*;
use windows::Win32::UI::{Shell::SHCreateMemStream, WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA}};

struct Apartment(bool);
impl Apartment {
    unsafe fn enter() -> Result<Self> {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if hr == RPC_E_CHANGED_MODE { return Ok(Self(false)); }
        hr.ok()?;
        Ok(Self(true))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 { unsafe { CoUninitialize() }; }
    }
}

struct Dib {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    size: SIZE,
}

impl Dib {
    unsafe fn new(size: SIZE) -> Result<Self> {
        if size.cx <= 0 || size.cy <= 0 || size.cx.checked_mul(size.cy).and_then(|n| n.checked_mul(4)).is_none() {
            return Err(Error::new(E_INVALIDARG, "Invalid DIB dimensions"));
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.cx, biHeight: -size.cy, biPlanes: 1, biBitCount: 32,
                biCompression: BI_RGB.0, ..Default::default()
            }, ..Default::default()
        };
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() { return Err(Error::from_win32()); }
        let mut pixels = std::ptr::null_mut();
        let bitmap = match CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut pixels, None, 0) {
            Ok(bitmap) => bitmap,
            Err(err) => { let _ = DeleteDC(dc); return Err(err); }
        };
        let old = SelectObject(dc, bitmap);
        if old.is_invalid() {
            let _ = DeleteObject(bitmap);
            let _ = DeleteDC(dc);
            return Err(Error::new(E_FAIL, "Cannot select DIB"));
        }
        Ok(Self { dc, bitmap, old, size })
    }

    unsafe fn present(&self, hwnd: HWND) -> Result<()> {
        let screen = GetDC(None);
        if screen.is_invalid() { return Err(Error::from_win32()); }
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8, BlendFlags: 0,
            SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let result = UpdateLayeredWindow(hwnd, screen, None, Some(&self.size), self.dc,
            Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA);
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

fn rgba(rgb: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: ((rgb >> 16) & 255) as f32 / 255.0,
        g: ((rgb >> 8) & 255) as f32 / 255.0, b: (rgb & 255) as f32 / 255.0, a }
}

fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F { left, top, right, bottom }
}

fn rounded(rect: D2D_RECT_F, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect, radiusX: radius, radiusY: radius }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ControlButton { Previous, PlayPause, Next }

fn physical_size(c: &Config, scale: f32) -> SIZE {
    SIZE { cx: (c.width as f32*scale).round() as i32, cy: (c.height as f32*scale).round() as i32 }
}

fn buttons(size: SIZE, s: f32) -> [(ControlButton, D2D_RECT_F); 3] {
    let (w, h) = (size.cx as f32, size.cy as f32);
    let pad = (10.0*s).min(w.min(h)*0.12);
    let cell = (27.0*s).min(w*0.10).min(h*0.7);
    let left = w-pad-3.0*cell;
    let top = (h-cell)*0.5;
    let area = |i: f32| rect(left+i*cell, top, left+(i+1.0)*cell, top+cell);
    [(ControlButton::Previous, area(0.0)), (ControlButton::PlayPause, area(1.0)), (ControlButton::Next, area(2.0))]
}

pub(crate) fn hit_test(c: &Config, dpi: u32, x: i32, y: i32) -> Option<ControlButton> {
    let scale = dpi as f32 / 96.0;
    let (x, y) = (x as f32, y as f32);
    buttons(physical_size(c, scale), scale).into_iter().find_map(|(button, r)| {
        (x >= r.left && x < r.right && y >= r.top && y < r.bottom).then_some(button)
    })
}

struct Target {
    rt: ID2D1DCRenderTarget,
    ink: ID2D1SolidColorBrush,
    cover_hash: Option<u64>,
    cover: Option<(ID2D1Bitmap, ID2D1BitmapBrush)>,
}

impl Target {
    unsafe fn new(factory: &ID2D1Factory) -> Result<Self> {
        let rt = factory.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0, dpiY: 96.0, ..Default::default()
        })?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let ink = rt.CreateSolidColorBrush(&rgba(0, 0.0), None)?;
        Ok(Self { rt, ink, cover: None, cover_hash: None })
    }

    unsafe fn decode(&self, wic: &IWICImagingFactory, bytes: &[u8]) -> Result<(ID2D1Bitmap, ID2D1BitmapBrush)> {
        let stream = SHCreateMemStream(Some(bytes)).ok_or_else(|| Error::from(E_OUTOFMEMORY))?;
        let decoder = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?;
        let (mut fw, mut fh) = (0u32, 0u32);
        frame.GetSize(&mut fw, &mut fh)?;
        if fw == 0 || fh == 0 { return Err(Error::new(E_INVALIDARG, "Empty cover dimensions")); }
        let converter = wic.CreateFormatConverter()?;
        if fw > 256 || fh > 256 {
            let longest = u64::from(fw.max(fh));
            let scaled = |n: u32| ((u64::from(n) * 256 + longest / 2) / longest).max(1) as u32;
            let scaler = wic.CreateBitmapScaler()?;
            scaler.Initialize(&frame, scaled(fw), scaled(fh), WICBitmapInterpolationModeHighQualityCubic)?;
            converter.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone,
                None, 0.0, WICBitmapPaletteTypeCustom)?;
        } else {
            converter.Initialize(&frame, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone,
                None, 0.0, WICBitmapPaletteTypeCustom)?;
        }
        let bitmap = self.rt.CreateBitmapFromWicBitmap(&converter, None)?;
        let brush = self.rt.CreateBitmapBrush(&bitmap, None, None)?;
        Ok((bitmap, brush))
    }

    unsafe fn update_cover(&mut self, wic: &IWICImagingFactory, media: Option<&MediaSnapshot>) -> Result<()> {
        let cover = media.filter(|m| !m.cover_bytes.is_empty());
        let hash = cover.map(|m| m.cover_hash);
        if self.cover_hash == hash { return Ok(()); }
        self.cover = None;
        if let Some(m) = cover {
            match self.decode(wic, &m.cover_bytes) {
                Ok(decoded) => self.cover = Some(decoded),
                Err(err) if err.code() == D2DERR_RECREATE_TARGET => return Err(err),
                Err(err) => crate::log(format_args!("WARN cover decode: {err}")),
            }
        }
        self.cover_hash = hash;
        Ok(())
    }

    unsafe fn fill(&self, shape: &D2D1_ROUNDED_RECT, rgb: u32, alpha: f32) {
        self.ink.SetColor(&rgba(rgb, alpha));
        self.rt.FillRoundedRectangle(shape, &self.ink);
    }

    unsafe fn text(&self, text: &str, font: &IDWriteTextFormat, area: D2D_RECT_F, rgb: u32) {
        if area.right <= area.left || area.bottom <= area.top { return; }
        self.ink.SetColor(&rgba(rgb, 1.0));
        let utf16: Vec<_> = text.encode_utf16().collect();
        self.rt.DrawText(&utf16, font, &area, &self.ink, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
    }

    unsafe fn draw(&self, c: &Config, media: Option<&MediaSnapshot>, fonts: &Fonts, size: SIZE, s: f32,
        hovered: Option<ControlButton>, pressed: Option<ControlButton>) -> Result<()> {
        let (w, h) = (size.cx as f32, size.cy as f32);
        let radius = (c.corner_radius * s).min(w.min(h) * 0.5);
        self.rt.BeginDraw();
        self.rt.Clear(Some(&rgba(0, 0.0)));
        self.fill(&rounded(rect(0.0, 0.0, w, h), radius), c.bg_color, c.bg_alpha as f32 / 255.0);
        self.ink.SetColor(&rgba(0xffffff, 0.12));
        self.rt.DrawRoundedRectangle(&rounded(rect(0.5, 0.5, w-0.5, h-0.5), (radius-0.5).max(0.0)), &self.ink, 1.0, None);

        let pad = (10.0*s).min(w.min(h)*0.12);
        let side = (h-2.0*pad).min(w*0.28);
        let top = (h-side)*0.5;
        let tile = rounded(rect(pad, top, pad+side, top+side), (9.0*s).min(side*0.5));
        if let Some((bitmap, brush)) = &self.cover {
            let source = bitmap.GetSize();
            let zoom = (side/source.width).max(side/source.height);
            brush.SetTransform(&Matrix3x2 { M11: zoom, M12: 0.0, M21: 0.0, M22: zoom,
                M31: pad+(side-source.width*zoom)*0.5, M32: top+(side-source.height*zoom)*0.5 });
            self.rt.FillRoundedRectangle(&tile, brush);
        } else {
            self.fill(&tile, c.accent_color, 0.18);
            self.text("\u{E8D6}", &fonts.icon, tile.rect, c.accent_color);
        }

        let controls = buttons(size, s);
        let left = pad+side+10.0*s;
        let right = controls[0].1.left-5.0*s;
        let mid = h*0.5;
        let title = media.map_or("Floatune", |m| m.title.as_str());
        let artist = media.map_or("等待媒体播放…", |m| if m.artist.is_empty() { &m.app } else { &m.artist });
        self.text(title, &fonts.title, rect(left, (mid-c.title_size*s*1.55).max(0.0), right, mid), c.title_color);
        self.text(artist, &fonts.artist, rect(left, mid, right, (mid+c.artist_size*s*1.55).min(h)), c.artist_color);
        let playing = media.is_some_and(|m| m.status == "Playing");
        for (button, area) in controls {
            let glyph = match button {
                ControlButton::Previous => "\u{E892}",
                ControlButton::Next => "\u{E893}",
                ControlButton::PlayPause if playing => "\u{E769}",
                ControlButton::PlayPause => "\u{E768}",
            };
            let middle = button == ControlButton::PlayPause;
            let color = if middle && playing { c.accent_color } else { c.title_color };
            let alpha = if pressed == Some(button) && hovered == Some(button) { 0.40 }
                else if hovered == Some(button) { 0.28 } else if middle { 0.18 } else { 0.0 };
            if alpha > 0.0 { self.fill(&rounded(area, (area.right-area.left)*0.5), color, alpha); }
            self.text(glyph, &fonts.icon, area, color);
        }
        self.rt.EndDraw(None, None)
    }
}

struct Fonts {
    dpi: u32,
    family: String,
    sizes: (u32, u32),
    title: IDWriteTextFormat,
    artist: IDWriteTextFormat,
    icon: IDWriteTextFormat,
}

unsafe fn font(factory: &IDWriteFactory, family: PCWSTR, size: f32, weight: DWRITE_FONT_WEIGHT, icon: bool) -> Result<IDWriteTextFormat> {
    let fmt = factory.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!(""))?;
    fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
    fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
    if icon {
        fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
    } else {
        let sign = factory.CreateEllipsisTrimmingSign(&fmt)?;
        fmt.SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() }, &sign)?;
    }
    Ok(fmt)
}

pub(crate) struct Renderer {
    target: Target,
    dib: Option<Dib>,
    fonts: Option<Fonts>,
    icon_family: PCWSTR,
    factory: ID2D1Factory,
    wic: IWICImagingFactory,
    write: IDWriteFactory,
    _apartment: Apartment,
}

impl Renderer {
    pub unsafe fn new() -> Result<Self> {
        let apartment = Apartment::enter()?;
        let factory = D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let wic = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let write = DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED)?;
        let mut collection = None;
        write.GetSystemFontCollection(&mut collection, false)?;
        let mut exists = BOOL::default();
        if let Some(collection) = collection {
            let mut index = 0;
            collection.FindFamilyName(w!("Segoe Fluent Icons"), &mut index, &mut exists)?;
        }
        let icon_family = if exists.as_bool() { w!("Segoe Fluent Icons") } else { w!("Segoe MDL2 Assets") };
        let target = Target::new(&factory)?;
        Ok(Self { target, dib: None, fonts: None, icon_family, factory, wic, write, _apartment: apartment })
    }

    pub unsafe fn paint(&mut self, hwnd: HWND, c: &Config, dpi: u32, media: Option<&MediaSnapshot>,
        hovered: Option<ControlButton>, pressed: Option<ControlButton>) -> Result<()> {
        let scale = dpi as f32 / 96.0;
        let size = physical_size(c, scale);
        if self.dib.as_ref().map(|d| d.size) != Some(size) {
            self.dib = Some(Dib::new(size)?);
        }
        let sizes = (c.title_size.to_bits(), c.artist_size.to_bits());
        if self.fonts.as_ref().map(|f| (f.dpi, &f.family, f.sizes)) != Some((dpi, &c.font_family, sizes)) {
            let name = HSTRING::from(c.font_family.as_str());
            let family = PCWSTR(name.as_ptr());
            self.fonts = Some(Fonts { dpi, family: c.font_family.clone(), sizes,
                title: font(&self.write, family, c.title_size*scale, DWRITE_FONT_WEIGHT_SEMI_BOLD, false)?,
                artist: font(&self.write, family, c.artist_size*scale, DWRITE_FONT_WEIGHT_NORMAL, false)?,
                icon: font(&self.write, self.icon_family, 15.0*scale, DWRITE_FONT_WEIGHT_NORMAL, true)?,
            });
        }
        let (Some(dib), Some(fonts)) = (&self.dib, &self.fonts) else { return Err(Error::from(E_FAIL)); };
        let bounds = RECT { left: 0, top: 0, right: size.cx, bottom: size.cy };
        for attempt in 0..2 {
            let result = self.target.rt.BindDC(dib.dc, &bounds)
                .and_then(|_| self.target.update_cover(&self.wic, media))
                .and_then(|_| self.target.draw(c, media, fonts, size, scale, hovered, pressed));
            match result {
                Err(err) if err.code() == D2DERR_RECREATE_TARGET && attempt == 0 => {
                    self.target = Target::new(&self.factory)?;
                }
                other => { other?; return dib.present(hwnd); }
            }
        }
        Err(Error::from(D2DERR_RECREATE_TARGET))
    }
}
