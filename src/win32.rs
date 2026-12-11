use windows::Win32::{
    Foundation::{HWND, LPARAM},
    UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT},
};

pub(crate) const WM_MOUSELEAVE_MSG: u32 = 0x02A3;

pub(crate) fn mouse_xy(l: LPARAM) -> (i32, i32) {
    (l.0 as i16 as i32, (l.0 >> 16) as i16 as i32)
}

pub(crate) unsafe fn track_mouse_leave(hwnd: HWND) {
    let mut track = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE, hwndTrack: hwnd, ..Default::default()
    };
    let _ = TrackMouseEvent(&mut track);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_xy_sign_extends_each_word() {
        assert_eq!(mouse_xy(LPARAM(0x7fff_8000)), (-32768, 32767));
        assert_eq!(mouse_xy(LPARAM(0x8000_7fffu32 as i32 as isize)), (32767, -32768));
    }
}
