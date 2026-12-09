use crate::config::DockMode;
use std::time::Instant;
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

pub(crate) struct Dib {
    pub(crate) pixels: *mut u32,
    pub(crate) dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    pub(crate) size: SIZE,
}

impl Dib {
    pub(crate) unsafe fn new(size: SIZE) -> Result<Self> {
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
        Ok(Self { dc, bitmap, old, size, pixels:pixels.cast() })
    }

    pub(crate) unsafe fn present_alpha(&self, hwnd: HWND, alpha:u8) -> Result<()> {
        let screen = GetDC(None);
        if screen.is_invalid() { return Err(Error::from_win32()); }
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8, BlendFlags: 0,
            SourceConstantAlpha: alpha, AlphaFormat: AC_SRC_ALPHA as u8,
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

pub(crate) fn physical_size(c: &Config, scale: f32) -> SIZE {
    SIZE { cx: (c.width.max(176) as f32*scale).round() as i32, cy: (c.height.max(96) as f32*scale).round() as i32 }
}

fn lerp(a:f32,b:f32,m:f32)->f32 { a+(b-a)*m }
fn smooth(t:f32)->f32 { let t=t.clamp(0.0,1.0); t*t*(3.0-2.0*t) }

struct Geometry { card:D2D_RECT_F, radius:f32, k:f32, ox:f32, oy:f32 }
fn geometry(c:&Config,m:f32)->Geometry {
    use DockMode::*;
    let (w,h)=(c.width.max(176) as f32,c.height.max(96) as f32);
    let folded=match c.dock_mode {
        Island=>rect(0.0,h-36.0,176.0,h),
        MiniLeft=>rect(0.0,(h-56.0)*0.5,56.0,(h+56.0)*0.5),
        MiniRight=>rect(w-56.0,(h-56.0)*0.5,w,(h+56.0)*0.5),
        Floating=>rect(0.0,0.0,w,h),
    };
    let card=rect(lerp(folded.left,0.0,m),lerp(folded.top,0.0,m),lerp(folded.right,w,m),lerp(folded.bottom,h,m));
    let (cw,ch)=(card.right-card.left,card.bottom-card.top);
    let k=(cw/w).min(ch/h);
    let ox=if c.dock_mode==MiniRight {card.right-w*k} else {card.left};
    let oy=if c.dock_mode==Island {card.bottom-h*k} else {(card.top+card.bottom-h*k)*0.5};
    Geometry {card,radius:c.corner_radius.min(cw*0.5).min(ch*0.5),k,ox,oy}
}
pub(crate) fn card_rect(c:&Config,m:f32,s:f32)->RECT {
    let r=geometry(c,m).card;
    let px=|v:f32| (v*s).round() as i32;
    RECT {left:px(r.left),top:px(r.top),right:px(r.right),bottom:px(r.bottom)}
}
fn transform(k:f32,x:f32,y:f32)->Matrix3x2 {
    Matrix3x2 {M11:k,M12:0.0,M21:0.0,M22:k,M31:x,M32:y}
}

fn buttons(size: SIZE, s: f32) -> [(ControlButton, D2D_RECT_F); 3] {
    let (w, h) = (size.cx as f32, size.cy as f32);
    let right = w - 12.0*s;
    let area = |i: f32| {
        let x = right + (36.0*i - 104.0)*s;
        rect(x, h-44.0*s, x+32.0*s, h-12.0*s)
    };
    [(ControlButton::Previous, area(0.0)), (ControlButton::PlayPause, area(1.0)), (ControlButton::Next, area(2.0))]
}

pub(crate) fn hit_test(c: &Config, dpi: u32, m:f32, x: i32, y: i32) -> Option<ControlButton> {
    let scale = dpi as f32 / 96.0;
    if m<0.90 {return None;}
    let g=geometry(c,m);
    let (x,y)=((x as f32-g.ox*scale)/g.k,(y as f32-g.oy*scale)/g.k);
    buttons(physical_size(c, scale), scale).into_iter().find_map(|(button, r)| {
        (x >= r.left-2.0*scale && x < r.right+2.0*scale && y >= r.top-2.0*scale && y < r.bottom+2.0*scale).then_some(button)
    })
}

#[derive(Clone, Copy)]
pub(crate) struct Spring {
    from: f32, to: f32, pub(crate) value: f32, omega: f32, start: Instant,
}

impl Spring {
    pub(crate) fn fixed(value: f32, now: Instant) -> Self {
        Self { from: value, to: value, value, omega: 1.0, start: now }
    }

    pub(crate) fn update(&mut self, target: f32, omega: f32, now: Instant) -> bool {
        let phase = self.omega * now.duration_since(self.start).as_secs_f32();
        self.value = if phase >= 8.0 { self.to } else {
            self.to + (self.from - self.to) * (-phase).exp() * (1.0 + phase)
        };
        if target != self.to {
            self.from = self.value;
            self.to = target;
            self.start = now;
            self.omega = omega;
        }
        self.from != self.to && now.duration_since(self.start).as_secs_f32()*self.omega < 8.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pace { Idle, Steady, High }

struct Animation {
    last_sample: Instant, track: Option<(String,String,String,String,u64)>,
    playing: bool, cover: Spring, zoom: Spring, dot: Spring, glyph: Spring,
    bar: Spring, progress: f32, hover: [Spring;3], press: [Spring;3], bands: [Spring;12],
}

impl Animation {
    fn new() -> Self {
        let now = Instant::now();
        let fixed = |v| Spring::fixed(v, now);
        Self { last_sample: now, track: None, playing: false, cover: fixed(1.0),
            zoom: fixed(1.0), dot: fixed(0.0), glyph: fixed(1.0), bar: fixed(0.0), progress: 0.0,
            hover: [fixed(0.0);3], press: [fixed(0.0);3], bands: [fixed(2.0);12] }
    }

    fn update(&mut self, c: &Config, media: Option<&MediaSnapshot>, hover: Option<ControlButton>,
        press: Option<ControlButton>) -> (bool, bool) {
        let now = Instant::now();
        let playing = media.is_some_and(|m| m.status == "Playing");
        let progress = media.and_then(|m| m.timeline?.progress_at(now, playing));
        if let Some(value) = progress { self.progress = value; }
        match media {
            Some(m) => {
                let changed = !self.track.as_ref().is_some_and(|(app, title, artist, album, cover)| {
                    app == &m.app && title == &m.title && artist == &m.artist && album == &m.album && *cover == m.cover_hash
                });
                if changed {
                    self.track = Some((m.app.clone(), m.title.clone(), m.artist.clone(), m.album.clone(), m.cover_hash));
                    if !m.cover_bytes.is_empty() {
                        self.cover = Spring::fixed(0.0, now);
                        self.zoom = Spring::fixed(0.97, now);
                    }
                }
            }
            None => self.track = None,
        }
        if playing != self.playing && media.is_some() { self.glyph = Spring::fixed(0.0, now); }
        self.playing = playing;
        let flag = |v: bool| if v { 1.0 } else { 0.0 };
        let steady = playing && (c.spectrum_enabled || (c.progress_enabled && progress.is_some()));
        let mut tween = self.cover.update(1.0, 24.0, now);
        tween |= self.zoom.update(1.0, 26.0, now);
        tween |= self.dot.update(flag(playing), 22.0, now);
        tween |= self.glyph.update(1.0, 36.0, now);
        tween |= self.bar.update(flag(progress.is_some() && c.progress_enabled), 30.0, now);
        for (i, button) in [ControlButton::Previous, ControlButton::PlayPause, ControlButton::Next].into_iter().enumerate() {
            let hot = media.is_some() && hover == Some(button);
            let down = hot && press == Some(button);
            tween |= self.hover[i].update(flag(hot), if hot {50.0} else {40.0}, now);
            tween |= self.press[i].update(flag(down), if down {70.0} else {40.0}, now);
        }
        let dt = now.duration_since(self.last_sample).as_secs_f32();
        let sample = dt >= 0.002;
        let frames = (dt * 30.0).clamp(0.05, 3.0);
        if sample { self.last_sample = now; }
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
            } else { *band = Spring::fixed(2.0, now); }
        }
        (tween, steady)
    }
}

struct TitleLayout {
    text: String,
    room: f32,
    height: f32,
    layout: IDWriteTextLayout,
    width: f32,
    dot_offset: f32,
}

struct Target {
    island_title: Option<(String, IDWriteTextLayout)>,
    title: Option<TitleLayout>,
    rt: ID2D1DCRenderTarget,
    ink: ID2D1SolidColorBrush,
    cover_hash: Option<u64>,
    cover: Option<(ID2D1Bitmap, ID2D1BitmapBrush)>,
}

impl Target {
    unsafe fn new(factory: &ID2D1Factory) -> Result<Self> {
        let rt = factory.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0, dpiY: 96.0, ..Default::default()
        })?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let ink = rt.CreateSolidColorBrush(&rgba(0, 0.0), None)?;
        Ok(Self { rt, ink, cover: None, cover_hash: None, island_title:None, title: None })
    }

    unsafe fn decode(&self, bytes: &[u8]) -> Result<(ID2D1Bitmap, ID2D1BitmapBrush)> {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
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

    unsafe fn update_cover(&mut self, media: Option<&MediaSnapshot>) -> Result<()> {
        let cover = media.filter(|m| !m.cover_bytes.is_empty());
        let hash = cover.map(|m| m.cover_hash);
        if self.cover_hash == hash { return Ok(()); }
        self.cover = None;
        if let Some(m) = cover {
            match self.decode(&m.cover_bytes) {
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

    unsafe fn text(&self, text: &str, font: &IDWriteTextFormat, area: D2D_RECT_F, rgb: u32, alpha: f32) {
        if area.right <= area.left || area.bottom <= area.top { return; }
        self.ink.SetColor(&rgba(rgb, alpha));
        let mut short = [0u16; 128];
        let mut units = text.encode_utf16();
        let mut len = 0;
        for slot in &mut short {
            let Some(unit) = units.next() else { break };
            *slot = unit;
            len += 1;
        }
        let long: Vec<u16>;
        let utf16 = if let Some(next) = units.next() {
            long = short.into_iter().chain(std::iter::once(next)).chain(units).collect();
            long.as_slice()
        } else { &short[..len] };
        self.rt.DrawText(utf16, font, &area, &self.ink, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
    }

    unsafe fn draw(&mut self, c: &Config, media: Option<&MediaSnapshot>, fonts: &Fonts, size: SIZE, s: f32,
        a: &Animation, m:f32, write: &IDWriteFactory, origin:Option<(f32,f32)>) -> Result<()> {
        let (w, h) = (size.cx as f32, size.cy as f32);
        let g=geometry(c,m);
        let radius=g.radius*s;
        let card=card_rect(c,m,s);
        let (l,t,rr,b)=(card.left as f32,card.top as f32,card.right as f32,card.bottom as f32);
        let ac=1.0-smooth(m/0.30);
        let ae=smooth((m-0.60)/0.40);
        let left = 98.0*s;
        let right = w-12.0*s;
        let artist_bottom = h-46.0*s;
        let artist_top = artist_bottom-(c.artist_size*1.5).ceil()*s;
        let title_h = (c.title_size*1.4).ceil()*s;
        let title_top = artist_top-s-title_h;
        let room = right-left-if media.is_some() {14.0*s} else {0.0};
        let title = media.map_or("Floatune", |m| m.title.as_str());
        if room <= 0.0 {
            self.title = None;
        } else if !self.title.as_ref().is_some_and(|t| t.text == title && t.room == room && t.height == title_h) {
            let text: Vec<_> = title.encode_utf16().collect();
            let layout = write.CreateTextLayout(&text, &fonts.title, room, title_h)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            let mut lines = [DWRITE_LINE_METRICS::default()];
            let mut count = 0;
            let dot_offset = if layout.GetLineMetrics(Some(&mut lines), &mut count).is_ok() && count == 1 {
                metrics.top + lines[0].baseline - 0.37*c.title_size*s
            } else {
                title_h*0.5
            };
            self.title = Some(TitleLayout { text: title.to_owned(), room, height: title_h,
                layout, width: metrics.widthIncludingTrailingWhitespace.min(room), dot_offset });
        }
        if c.dock_mode==DockMode::Island && ac>0.001 && !self.island_title.as_ref().is_some_and(|(old,_)|old==title) {
            let units:Vec<_>=title.encode_utf16().collect();
            self.island_title=Some((title.to_owned(),write.CreateTextLayout(&units,&fonts.title,96.0*s,title_h)?));
        }
        let (ox,oy)=origin.unwrap_or_default();
        if origin.is_none() { self.rt.BeginDraw(); self.rt.Clear(Some(&rgba(0, 0.0))); }
        self.rt.SetTransform(&transform(1.0,ox,oy));
        self.fill(&rounded(rect(l,t,rr,b), radius), c.bg_color, c.bg_alpha as f32 / 255.0);
        self.ink.SetColor(&rgba(0xffffff, 0.08));
        self.rt.DrawRoundedRectangle(&rounded(rect(l+0.5,t+0.5,rr-0.5,b-0.5), (radius-0.5).max(0.0)), &self.ink, 1.0, None);

        let slot=geometry(c,m.max(0.60));
        let lh=c.height.max(96) as f32;
        let lw=c.width.max(176) as f32;
        let (x0,y0,d0,r0)=match c.dock_mode {
            DockMode::Island=>(4.0,lh-32.0,28.0,14.0),
            DockMode::MiniRight=>(lw-48.0,(lh-40.0)*0.5,40.0,10.0),
            _=>(8.0,(lh-40.0)*0.5,40.0,10.0),
        };
        let q=(m/0.60).clamp(0.0,1.0);
        let pad=(lerp(x0,slot.ox+12.0*slot.k,q)*s).round();
        let top=(lerp(y0,slot.oy+12.0*slot.k,q)*s).round();
        let side=(lerp(d0,72.0*slot.k,q)*s).round();
        let r=(lerp(r0,(slot.radius-12.0*slot.k).min(12.0*slot.k).max(2.0),q)*s).min(side*0.5);
        let tile=rounded(rect(pad,top,pad+side,top+side),r);
        if let Some((bitmap, brush)) = self.cover.as_ref().filter(|_| media.is_some_and(|m| !m.cover_bytes.is_empty())) {
            let source = bitmap.GetSize();
            let inset=((side-side*a.zoom.value)*0.5).round();
            let scaled=side-2.0*inset;
            let zoom = (scaled/source.width).max(scaled/source.height);
            brush.SetTransform(&Matrix3x2 { M11: zoom, M12: 0.0, M21: 0.0, M22: zoom,
                M31: pad+(side-source.width*zoom)*0.5, M32: top+(side-source.height*zoom)*0.5 });
            brush.SetOpacity(a.cover.value);
            let radius = r*a.zoom.value;
            self.rt.FillRoundedRectangle(&rounded(rect(pad+inset,top+inset,pad+side-inset,top+side-inset),radius), brush);
            self.ink.SetColor(&rgba(0xffffff,0.06));
            self.rt.DrawRoundedRectangle(&rounded(rect(pad+inset+0.5,top+inset+0.5,pad+side-inset-0.5,top+side-inset-0.5),
                (radius-0.5).max(0.0)), &self.ink, 1.0, None);
        } else {
            self.fill(&tile, 0xffffff, 0.05);
            let z=(side/(72.0*s)).clamp(0.5,1.0);
            self.rt.SetTransform(&transform(z,ox+pad,oy+top));
            self.text("\u{E8D6}", &fonts.note, rect(0.0,0.0,side/z,side/z), c.artist_color, 0.55);
        }
        self.rt.SetTransform(&transform(1.0,ox,oy));
        if ac>0.001 {
            let island=c.dock_mode==DockMode::Island;
            let dx=pad+side-32.0*s;
            let cy=if island {top+side*0.5} else {top+side-8.0*s};
            if island {
                if let Some((_,layout))=&self.island_title {
                    self.ink.SetColor(&rgba(c.title_color,ac));
                    self.rt.DrawTextLayout(D2D_POINT_2F{x:44.0*s+dx,y:cy-title_h*0.5},layout,&self.ink,D2D1_DRAW_TEXT_OPTIONS_CLIP);
                }
            }
            if media.is_some() {
                let cx=if island {158.0*s+dx} else {pad+side-8.0*s};
                let circle=|rad:f32,color,alpha| {
                    self.ink.SetColor(&rgba(color,alpha*ac));
                    self.rt.FillEllipse(&D2D1_ELLIPSE{point:D2D_POINT_2F{x:cx,y:cy},radiusX:rad*s,radiusY:rad*s},&self.ink);
                };
                let dot=a.dot.value;
                if island && c.spectrum_enabled {
                    for (j,bands) in a.bands.chunks_exact(3).enumerate() {
                        let height=2.0+(bands.iter().map(|b|b.value).fold(2.0,f32::max)-2.0)*0.6;
                        let x=((151.0+4.0*j as f32)*s+dx).round();
                        self.fill(&rounded(rect(x,(cy-height*s*0.5).round(),x+(2.0*s).round(),(cy+height*s*0.5).round()),s),c.accent_color,0.62*ac*dot);
                    }
                    circle(2.0,c.artist_color,0.45*(1.0-dot));
                } else {
                    if !island {circle(5.0,c.bg_color,c.bg_alpha as f32/255.0);}
                    circle(4.0,c.accent_color,0.14*dot);
                    let off=rgba(c.artist_color,0.45);
                    let on=rgba(c.accent_color,0.95);
                    self.ink.SetColor(&D2D1_COLOR_F{r:lerp(off.r,on.r,dot),g:lerp(off.g,on.g,dot),b:lerp(off.b,on.b,dot),a:ac*lerp(off.a,on.a,dot)});
                    self.rt.FillEllipse(&D2D1_ELLIPSE{point:D2D_POINT_2F{x:cx,y:cy},radiusX:2.0*s,radiusY:2.0*s},&self.ink);
                }
            }
        }
        if ae<=0.001 {self.rt.SetTransform(&transform(1.0,0.0,0.0));return if origin.is_some(){Ok(())}else{self.rt.EndDraw(None,None)};}
        self.rt.SetTransform(&transform(g.k,ox+g.ox*s,oy+g.oy*s));
        self.ink.SetOpacity(ae);
        let artist = media.map_or("等待媒体播放", |m| if m.artist.is_empty() { &m.app } else { &m.artist });
        self.text(artist, &fonts.artist, rect(left,artist_top,right,artist_bottom), c.artist_color,1.0);
        if let Some(title) = &self.title {
            self.ink.SetColor(&rgba(c.title_color,1.0));
            self.rt.DrawTextLayout(D2D_POINT_2F { x:left, y:title_top }, &title.layout, &self.ink, D2D1_DRAW_TEXT_OPTIONS_CLIP);
            if media.is_some() {
                let point = D2D_POINT_2F { x:left+title.width+10.0*s, y:title_top+title.dot_offset };
                let k = a.dot.value;
                let ellipse = |radius| D2D1_ELLIPSE { point, radiusX:radius*s, radiusY:radius*s };
                self.ink.SetColor(&rgba(c.accent_color,0.14*k));
                self.rt.FillEllipse(&ellipse(4.0), &self.ink);
                let off = rgba(c.artist_color,0.45);
                let on = rgba(c.accent_color,0.95);
                let mix = |x:f32,y:f32| x+(y-x)*k;
                self.ink.SetColor(&D2D1_COLOR_F { r:mix(off.r,on.r),g:mix(off.g,on.g),b:mix(off.b,on.b),a:mix(off.a,on.a) });
                self.rt.FillEllipse(&ellipse(2.0), &self.ink);
            }
        }
        if c.spectrum_enabled {
            for (i, band) in a.bands.iter().enumerate() {
                let x = left+i as f32*6.0*s;
                self.fill(&rounded(rect(x,h-(12.0+band.value)*s,x+3.0*s,h-12.0*s),1.5*s),c.accent_color,0.50);
            }
        }
        if right > left && a.bar.value > 0.0 {
            let bar = |end| rounded(rect(left,h-8.0*s,end,h-6.0*s),s);
            self.fill(&bar(right),c.accent_color,0.10*a.bar.value);
            let played = (right-left)*a.progress;
            if played.round() > 0.0 {
                self.fill(&bar((left+played.max(2.0*s)).min(right)),c.accent_color,0.82*a.bar.value);
            }
        }
        for (i,(button,area)) in buttons(size,s).into_iter().enumerate() {
            let hv = a.hover[i].value;
            let down = a.press[i].value;
            let scale = 1.0-0.06*down;
            let cx = (area.left+area.right)*0.5;
            let cy = (area.top+area.bottom)*0.5;
            self.rt.SetTransform(&Matrix3x2 { M11:g.k*scale,M12:0.0,M21:0.0,M22:g.k*scale,M31:ox+g.ox*s+g.k*cx*(1.0-scale),M32:oy+g.oy*s+g.k*cy*(1.0-scale) });
            if media.is_some() { self.fill(&rounded(area,8.0*s),0xffffff,0.06*hv+0.04*down); }
            let (glyph,font,alpha) = match button {
                ControlButton::Previous => ("\u{E892}", &fonts.icon,0.62*(1.0+0.6*hv)),
                ControlButton::Next => ("\u{E893}", &fonts.icon,0.62*(1.0+0.6*hv)),
                ControlButton::PlayPause => (if a.playing {"\u{E769}"} else {"\u{E768}"}, &fonts.main,a.glyph.value),
            };
            self.text(glyph,font,area,c.accent_color,if media.is_none() {0.22} else {alpha});
        }
        self.rt.SetTransform(&Matrix3x2 { M11:1.0,M12:0.0,M21:0.0,M22:1.0,M31:0.0,M32:0.0 });
        self.ink.SetOpacity(1.0);
        if origin.is_some(){Ok(())}else{self.rt.EndDraw(None, None)}
    }
}

struct Fonts {
    scale_bits: u32,
    family: String,
    sizes: (u32, u32),
    title: IDWriteTextFormat,
    artist: IDWriteTextFormat,
    main: IDWriteTextFormat,
    note: IDWriteTextFormat,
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
    animation: Animation,
    morph:Spring,
    target: Target,
    dib: Option<Dib>,
    fonts: Option<Fonts>,
    icon_family: PCWSTR,
    factory: ID2D1Factory,
    write: IDWriteFactory,
    _apartment: Apartment,
}

impl Renderer {
    pub unsafe fn new(initial:f32) -> Result<Self> {
        let apartment = Apartment::enter()?;
        let factory = D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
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
        Ok(Self { animation: Animation::new(), morph:Spring::fixed(initial,Instant::now()), target, dib: None, fonts: None, icon_family, factory, write, _apartment: apartment })
    }

    pub fn morph(&self)->f32 {self.morph.value}

    pub(crate) fn reset_morph(&mut self, expanded: bool) {
        self.morph = Spring::fixed(if expanded { 1.0 } else { 0.0 }, Instant::now());
    }

    pub(crate) fn canvas(&self) -> ID2D1DCRenderTarget {
        self.target.rt.clone()
    }
    pub(crate) fn writer(&self) -> &IDWriteFactory {
        &self.write
    }
    pub(crate) fn symbols(&self) -> PCWSTR {
        self.icon_family
    }
    pub(crate) unsafe fn recreate_target(&mut self) -> Result<()> {
        self.target = Target::new(&self.factory)?;
        Ok(())
    }

    pub(crate) unsafe fn snapshot(&self, rt: &ID2D1DCRenderTarget) -> Result<ID2D1Bitmap> {
        let dib = self.dib.as_ref().ok_or(E_FAIL)?;
        rt.CreateBitmap(
            D2D_SIZE_U {
                width: dib.size.cx as u32,
                height: dib.size.cy as u32,
            },
            Some(dib.pixels.cast()),
            dib.size.cx as u32 * 4,
            &D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            },
        )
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
            self.target.title = None;
            self.target.island_title = None;
            let name = HSTRING::from(c.font_family.as_str());
            let family = PCWSTR(name.as_ptr());
            self.fonts = Some(Fonts {
                scale_bits,
                family: c.font_family.clone(),
                sizes,
                title: font(
                    &self.write,
                    family,
                    c.title_size * scale,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    false,
                )?,
                artist: font(
                    &self.write,
                    family,
                    c.artist_size * scale,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    false,
                )?,
                main: font(
                    &self.write,
                    self.icon_family,
                    20.0 * scale,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    true,
                )?,
                note: font(
                    &self.write,
                    self.icon_family,
                    24.0 * scale,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    true,
                )?,
                icon: font(
                    &self.write,
                    self.icon_family,
                    16.0 * scale,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    true,
                )?,
            });
        }
        Ok(())
    }

    pub(crate) unsafe fn preview(
        &mut self,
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
        self.target.draw(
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

    pub unsafe fn paint(&mut self, hwnd: HWND, c: &Config, dpi: u32, media: Option<&MediaSnapshot>,
        expanded:bool, hovered: Option<ControlButton>, pressed: Option<ControlButton>) -> Result<Pace> {
        let scale = dpi as f32 / 96.0;
        let size = physical_size(c, scale);
        if self.dib.as_ref().map(|d| d.size) != Some(size) {
            self.dib = Some(Dib::new(size)?);
        }
        self.ensure_fonts(c,scale)?;
        let (Some(dib), Some(fonts)) = (&self.dib, &self.fonts) else { return Err(Error::from(E_FAIL)); };
        let bounds = RECT { left: 0, top: 0, right: size.cx, bottom: size.cy };
        let moving=if c.dock_mode==DockMode::Floating {
            self.morph=Spring::fixed(1.0,Instant::now()); false
        } else {self.morph.update(if expanded {1.0} else {0.0},if expanded {24.0} else {18.0},Instant::now())};
        let (tween, steady) = self.animation.update(c,media,hovered,pressed);
        let pace = if moving || tween { Pace::High } else if steady { Pace::Steady } else { Pace::Idle };
        for attempt in 0..2 {
            let result = self.target.rt.BindDC(dib.dc, &bounds)
                .and_then(|_| self.target.update_cover(media))
                .and_then(|_| self.target.draw(c, media, fonts, size, scale, &self.animation, self.morph.value, &self.write,None));
            match result {
                Err(err) if err.code() == D2DERR_RECREATE_TARGET && attempt == 0 => {
                    self.target = Target::new(&self.factory)?;
                }
                other => { other?; dib.present_alpha(hwnd,255)?; return Ok(pace); }
            }
        }
        Err(Error::from(D2DERR_RECREATE_TARGET))
    }
}
