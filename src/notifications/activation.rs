//! Only the shell hook and WPN handler identity can create a target.
//! A toast's XML, display label and local --notify text never enter this path.
use super::{image_path, open_process, Window};
use std::os::windows::io::AsRawHandle;
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{BOOL, HANDLE, HWND, LPARAM},
        System::Com::CoTaskMemFree,
        UI::{
            Shell::{IShellItem, SHCreateItemFromParsingName, ShellExecuteW, SIGDN_PARENTRELATIVEPARSING},
            WindowsAndMessaging::{EnumWindows, SW_SHOWNORMAL},
        },
    },
};

#[link(name = "kernel32")]
extern "system" {
    fn GetApplicationUserModelId(process: HANDLE, length: *mut u32, id: *mut u16) -> i32;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Flash(Window),
    Image(String), // match only; never execute an image or path
    App(String),
}

impl Target {
    pub(super) fn from_handler(id: String) -> Option<Self> {
        if id.get(id.len().saturating_sub(4)..).is_some_and(|ext| ext.eq_ignore_ascii_case(".exe")) {
            let path = match id.as_bytes() {
                [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic() => &id[3..],
                _ if !id.contains('\\') => &id,
                _ => return None,
            };
            if path.split('\\').any(|p| p.is_empty() || matches!(p, "." | "..")
                || !p.chars().all(|c| c.is_alphanumeric() || " ._-()".contains(c))) {
                return None;
            }
            return Some(Self::Image(id));
        }
        let part = |s: &str| s.split('.').all(|p| !p.is_empty()
            && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'));
        let valid = id.split_once('!').map_or_else(|| part(&id), |(family, app)| part(family) && part(app));
        (id.len() <= 128 && valid).then_some(Self::App(id))
    }

    fn matches(&self, pid: u32) -> bool {
        let Some(process) = open_process(pid) else { return false };
        let h = HANDLE(process.as_raw_handle());
        if let Self::App(id) = self {
            let mut buf = [0u16; 130];
            let mut n = buf.len() as u32;
            if unsafe { GetApplicationUserModelId(h, &mut n, buf.as_mut_ptr()) } == 0 {
                return String::from_utf16_lossy(&buf[..n as usize - 1]).eq_ignore_ascii_case(id);
            }
            // A packaged ID is never matched to a similarly named executable.
            if id.contains('!') { return false; }
        }
        image_path(h).is_some_and(|path| self.matches_image(&String::from_utf16_lossy(&path)))
    }

    fn matches_image(&self, path: &str) -> bool {
        let name = path.rsplit('\\').next().unwrap_or(path);
        match self {
            Self::Image(id) if id.contains('\\') => path.eq_ignore_ascii_case(id),
            Self::Image(id) => name.eq_ignore_ascii_case(id),
            Self::App(id) => name.rsplit_once('.').is_some_and(|(base, ext)|
                base.eq_ignore_ascii_case(id) && ext.eq_ignore_ascii_case("exe")),
            Self::Flash(_) => false,
        }
    }

    pub(crate) fn same_app(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::App(a), Self::App(b)) | (Self::Image(a), Self::Image(b)) => a.eq_ignore_ascii_case(b),
            (Self::Flash(a), Self::Flash(b)) => a.pid == b.pid && a.class == b.class,
            _ => false,
        }
    }

    pub(super) fn find_window(&self) -> windows::core::Result<Option<Window>> {
        struct Search<'a> { target: &'a Target, found: Option<Window> }
        unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> BOOL {
            // EnumWindows is synchronous and stops at the first matching top-level window.
            let search = &mut *(data.0 as *mut Search<'_>);
            search.found = Window::identify(hwnd).filter(|w| search.target.matches(w.pid));
            BOOL::from(search.found.is_none())
        }
        let mut search = Search { target: self, found: None };
        let result = unsafe { EnumWindows(Some(visit), LPARAM(std::ptr::addr_of_mut!(search) as isize)) };
        if search.found.is_none() { result?; }
        Ok(search.found)
    }

    pub(crate) fn activate(&self) -> bool {
        if let Self::Flash(window) = self { return window.activate(); }
        match self.find_window() {
            Ok(Some(window)) => return window.activate(),
            Ok(None) => {}
            Err(_) => return false,
        }
        let Self::App(id) = self else { return false };
        unsafe {
            let Some((_, path)) = registered_app(id) else { return false };
            (ShellExecuteW(HWND::default(), w!("open"), PCWSTR(path.as_ptr()),
                PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL).0 as isize) > 32
        }
    }
}

// Require the installed AppsFolder child to round-trip to the same parsing ID.
// This is not a general ShellExecute bridge: no paths, URLs, arguments or verbs from WPN.
pub(super) unsafe fn registered_app(id: &str) -> Option<(IShellItem, Vec<u16>)> {
    let path: Vec<_> = format!("shell:AppsFolder\\{id}").encode_utf16().chain(Some(0)).collect();
    let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None).ok()?;
    let name = item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING).ok()?;
    let registered = name.to_string().is_ok_and(|s| s.eq_ignore_ascii_case(id));
    CoTaskMemFree(Some(name.0.cast()));
    registered.then_some((item, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wpn_identity_has_no_command_or_path_launch_surface() {
        let parse = |s: &str| Target::from_handler(s.to_owned());
        assert!(matches!(parse("Example.Editor_123!App"), Some(Target::App(_))));
        for bad in ["", "a!b!c", "a..b", "https://example.com", "cmd.exe /c whoami",
            "<toast>", "file:run", "shell:AppsFolder\\Other", "x\0y", "a;evil", r"C:\..\x.exe"] {
            assert_eq!(parse(bad), None);
        }
        let path = r"C:\Program Files\Demo\Editor.exe";
        let Some(full @ Target::Image(_)) = parse(path) else { panic!("expected image identity") };
        assert!(full.matches_image(path));
        assert!(!full.matches_image(r"D:\Demo\Editor.exe"));
        assert!(parse("editor").is_some_and(|t| t.matches_image(path)));
        assert!(!parse("Edit").is_some_and(|t| t.matches_image(path)));
    }
}
