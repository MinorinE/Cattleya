//! Shell icons only. Never read toast content or invoke launch verbs.
use super::{activation::registered_app, image_path, open_process, Target, Window};
use crate::render::Image;
use std::{mem::size_of, os::windows::{fs::MetadataExt, io::AsRawHandle}, path::{Component, Path, Prefix}};
use windows::{
    core::{Interface, PCWSTR},
    Win32::{
        Foundation::{HANDLE, HWND, LPARAM, SIZE, WPARAM},
        Graphics::{Gdi::{DeleteObject, GetObjectW, BITMAP, HBITMAP}, Imaging::*},
        Storage::FileSystem::{GetDriveTypeW, FILE_ATTRIBUTE_REPARSE_POINT},
        UI::{Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
            SIIGBF_ICONONLY}, WindowsAndMessaging::*},
    },
};

pub(crate) const READY: u32 = WM_APP + 15;
const SIDE: u32 = 32;

struct Bitmap(HBITMAP);
impl Drop for Bitmap {
    fn drop(&mut self) { unsafe { let _ = DeleteObject(self.0); } }
}

// WIC copies a borrowed HICON (including legacy masks) or the Shell's premultiplied
// HBITMAP. No selected objects, HDCs or caller-sized GetDIBits buffers.
unsafe fn pixels(wic: &IWICImagingFactory, bitmap: IWICBitmap) -> Option<Image> {
    let mut source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &bitmap).ok()?;
    let (mut w, mut h) = (0, 0);
    source.GetSize(&mut w, &mut h).ok()?;
    if (w, h) != (SIDE, SIDE) {
        let scaler = wic.CreateBitmapScaler().ok()?;
        scaler.Initialize(&source, SIDE, SIDE, WICBitmapInterpolationModeHighQualityCubic).ok()?;
        source = scaler.cast().ok()?;
    }
    let mut pixels = vec![0u32; (SIDE * SIDE) as usize];
    let bytes = std::slice::from_raw_parts_mut(pixels.as_mut_ptr().cast(), pixels.len() * 4);
    source.CopyPixels(std::ptr::null(), SIDE * 4, bytes).ok()?;
    pixels.iter().any(|p| p >> 24 != 0).then_some(Image { w: SIDE, h: SIDE, pixels })
}

unsafe fn from_bitmap(wic: &IWICImagingFactory, bitmap: Bitmap) -> Option<Image> {
    let mut info = BITMAP::default();
    let size = size_of::<BITMAP>() as i32;
    if GetObjectW(bitmap.0, size, Some(std::ptr::addr_of_mut!(info).cast())) != size
        || !(1..=512).contains(&info.bmWidth) || !(1..=512).contains(&info.bmHeight.unsigned_abs())
        || info.bmBitsPixel != 32 { return None; }
    let source = wic.CreateBitmapFromHBITMAP(bitmap.0, None, WICBitmapUsePremultipliedAlpha).ok()?;
    pixels(wic, source)
}

unsafe fn window_icon(wic: &IWICImagingFactory, hwnd: HWND) -> Option<Image> {
    // Neither the class icon nor WM_GETICON's result is owned by this process.
    let image = |raw: usize| {
        if raw == 0 { return None; }
        pixels(wic, wic.CreateBitmapFromHICON(HICON(raw as _)).ok()?)
    };
    for kind in [ICON_BIG, ICON_SMALL2] {
        let mut raw = 0;
        if SendMessageTimeoutW(hwnd, WM_GETICON, WPARAM(kind as usize), LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK, 60, Some(&mut raw)).0 == 0 { break; }
        if let Some(icon) = image(raw) { return Some(icon); }
    }
    image(GetClassLongPtrW(hwnd, GCLP_HICON))
}

// Do not hand the Shell a UNC path, mapped drive or a junction into a share.
fn local_exe(path: &str) -> Option<Vec<u16>> {
    let [drive, b':', b'\\', ..] = path.as_bytes() else { return None; };
    if !drive.is_ascii_alphabetic() || !path.get(path.len().saturating_sub(4)..)?.eq_ignore_ascii_case(".exe")
        || path[3..].contains([':', '/', '\0'])
        || path[3..].split('\\').any(|s| s.is_empty() || s.ends_with(['.', ' '])) { return None; }
    let root = [*drive as u16, 58, 92, 0];
    if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != 3 { return None; } // DRIVE_FIXED
    for ancestor in Path::new(path).ancestors().collect::<Vec<_>>().into_iter().rev() {
        let attr = ancestor.symlink_metadata().ok()?;
        if attr.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            || (!attr.is_file() && ancestor == Path::new(path)) { return None; }
    }
    // Reject drive substitutions and aliases too. The Shell receives only a
    // verified local filename, not a verbatim path or a command line.
    let resolved = Path::new(path).canonicalize().ok()?;
    let full = resolved.to_str()?;
    full.strip_prefix(r"\\?\").unwrap_or(full).eq_ignore_ascii_case(path)
        .then(|| path.encode_utf16().chain(Some(0)).collect())
}

unsafe fn file_factory(path: &str) -> Option<IShellItemImageFactory> {
    let name = local_exe(path)?;
    SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None).ok()
}

pub(crate) struct ShelfIcon {
    pub(crate) image: Option<Image>,
    pub(crate) directory: bool,
}

fn disk_path(path: &Path) -> Option<u8> {
    let Component::Prefix(prefix) = path.components().next()? else { return None };
    let Prefix::Disk(drive) = prefix.kind() else { return None; };
    path.is_absolute().then_some(drive)
}

// Worker only. Keep UNC/mapped paths without resolving them for a preview.
pub(crate) unsafe fn shelf_icon(wic: &IWICImagingFactory, path: &Path) -> Option<ShelfIcon> {
    use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON};
    let drive = disk_path(path)?;
    let root = [u16::from(drive), 58, 92, 0];
    if GetDriveTypeW(PCWSTR(root.as_ptr())) != 3 { return None; }
    let mut directory = false;
    for ancestor in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let metadata = ancestor.symlink_metadata().ok()?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 { return None; }
        directory = metadata.is_dir();
    }
    let name = windows::core::HSTRING::from(path.as_os_str());
    let mut info = SHFILEINFOW::default();
    let image = if SHGetFileInfoW(&name, Default::default(), Some(&mut info), size_of::<SHFILEINFOW>() as u32,
        SHGFI_ICON | SHGFI_LARGEICON) == 0 { None } else {
        let icon = info.hIcon;
        let bitmap = wic.CreateBitmapFromHICON(icon);
        let _ = DestroyIcon(icon);
        bitmap.ok().and_then(|bitmap| pixels(wic, bitmap))
    };
    Some(ShelfIcon { image, directory })
}

pub(crate) unsafe fn extract(wic: &IWICImagingFactory, target: &Target) -> Option<Image> {
    let factory = match target {
        Target::App(id) => registered_app(id)?.0.cast::<IShellItemImageFactory>().ok()?,
        Target::Image(name) if name.contains('\\') => file_factory(name)?,
        _ => {
            let window = match target {
                Target::Flash(w) => *w,
                _ => target.find_window().ok()??,
            };
            let hwnd = HWND(window.handle as _);
            if Window::identify(hwnd) != Some(window) { return None; }
            if let Some(icon) = window_icon(wic, hwnd) {
                return (Window::identify(hwnd) == Some(window)).then_some(icon);
            }
            let process = open_process(window.pid)?;
            let path = image_path(HANDLE(process.as_raw_handle()))?;
            if Window::identify(hwnd) != Some(window) { return None; }
            file_factory(&String::from_utf16(&path).ok()?)?
        }
    };
    let size = SIZE { cx: SIDE as i32, cy: SIDE as i32 };
    let bitmap = Bitmap(factory.GetImage(size, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).ok()?);
    from_bitmap(wic, bitmap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{Foundation::E_FAIL, Graphics::Gdi::*,
        System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER}};

    #[test]
    fn no_shell_lookup_for_unresolved_or_nonlocal_images() {
        for name in [r"Editor.exe", r"\\host\share\app.exe", r"\\?\C:\file.exe", "shell:AppsFolder",
            "https://host/app.exe", r"C:\file.exe:alt.exe", r"C:\..\folder\file.exe"] {
            assert!(local_exe(name).is_none());
        }
    }

    #[test]
    fn shelf_shell_lookup_requires_a_drive_absolute_path() {
        assert_eq!(disk_path(Path::new(r"C:\folder\file.txt")), Some(b'C'));
        for bad in [r"C:file.txt", r"\file.txt", r"\\host\share\file.txt", r"\\?\C:\file.txt"] {
            assert!(disk_path(Path::new(bad)).is_none());
        }
    }

    #[test]
    fn borrowed_window_icon_survives_conversion() -> windows::core::Result<()> {
        use windows::{core::w, Win32::{Foundation::HINSTANCE, System::LibraryLoader::GetModuleHandleW}};
        unsafe {
            let _apartment = crate::render::Apartment::enter()?;
            let wic = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let icon = LoadIconW(None, IDI_APPLICATION)?;
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP,
                0, 0, 32, 32, None, None, HINSTANCE::from(GetModuleHandleW(None)?), None)?;
            SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(icon.0 as isize));
            let image = window_icon(&wic, hwnd);
            let previous = SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(0));
            DestroyWindow(hwnd)?;
            assert_eq!(previous.0, icon.0 as isize);
            assert_eq!(image.ok_or(E_FAIL)?.pixels.len(), 1024);
            wic.CreateBitmapFromHICON(icon)?;
        }
        Ok(())
    }

    #[test]
    fn shell_bitmap_preserves_top_down_premultiplied_bgra_and_rejects_empty() -> windows::core::Result<()> {
        unsafe {
            let _apartment = crate::render::Apartment::enter()?;
            let wic = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: 32, biHeight: -32,
                    biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default()
                }, ..Default::default()
            };
            for color in [0x80402010u32, 0] {
                let mut bits = std::ptr::null_mut();
                let dib = Bitmap(CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?);
                assert!(!bits.is_null());
                let raw = std::slice::from_raw_parts_mut(bits.cast::<u32>(), 1024);
                raw.fill(0);
                raw[0] = color;
                let image = from_bitmap(&wic, dib);
                if color == 0 { assert!(image.is_none()); }
                else {
                    let image = image.ok_or(E_FAIL)?;
                    assert_eq!((image.w, image.h, image.pixels.len()), (32, 32, 1024));
                    assert_eq!(image.pixels[0], color);
                    assert_eq!(image.pixels[1023], 0);
                }
            }
        }
        Ok(())
    }
}
