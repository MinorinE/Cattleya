//! Native EDIT controls, input dispatch and settings draft reconciliation.
use super::{area, layout, page, preview, schema::{copy_field, Key, Key::*, Kind::*, ROWS}, Box2, Hit, Motion, Page, Ui};
use crate::{config::Config, render::Dib, win32::{mouse_xy, track_mouse_leave}};
use std::time::{Duration, Instant};
use windows::{
    core::{w, Error, Result, HSTRING},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{Controls::EM_SETSEL, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};

pub(super) struct EditFont(HFONT);
impl Drop for EditFont {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.0);
        }
    }
}

pub(super) unsafe fn create_edits(hwnd: HWND, instance: HINSTANCE) -> Result<Vec<(Key, HWND)>> {
    let mut edits = Vec::new();
    let fields = ROWS
        .iter()
        .filter(|r| matches!(r.kind, Color | Number | Text | Slider(..)))
        .map(|r| r.key);
    for (i, key) in fields.enumerate() {
        let num = if matches!(key, Width | Height) {
            ES_NUMBER
        } else {
            0
        };
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("EDIT"),
            None,
            WS_CHILD | WINDOW_STYLE((ES_AUTOHSCROLL | num) as u32),
            0,
            0,
            0,
            0,
            hwnd,
            HMENU((100 + i) as *mut _),
            instance,
            None,
        )?;
        edits.push((key, edit));
    }
    Ok(edits)
}

impl Page {
    fn edit(&self, want: Key) -> Option<HWND> {
        self.edits.iter().find(|(k, _)| *k == want).map(|(_, h)| *h)
    }
    pub(super) unsafe fn new_font(&self) -> Result<()> {
        let font = CreateFontW(
            -(13. * self.scale.get()).round() as i32,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            0,
            0,
            CLEARTYPE_QUALITY.0 as u32,
            0,
            w!("Microsoft YaHei UI"),
        );
        if font.is_invalid() {
            return Err(Error::from_win32());
        }
        for (_, h) in &self.edits {
            SendMessageW(*h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }
        *self.font.borrow_mut() = Some(EditFont(font));
        Ok(())
    }
    // ULW presents the DIB, not a redirected child-window surface. Let the real EDIT
    // paint its own glyphs and selection into the same DIB before presentation.
    pub(super) unsafe fn composite_edit(&self, dib: &Dib) {
        let key = {
            let u = self.ui.borrow();
            u.editing
        };
        let Some(key) = key else { return; };
        let Some(edit) = self.edit(key) else {
            return;
        };
        let mut pos = POINT::default();
        if !ClientToScreen(edit, &mut pos).as_bool()
            || !ScreenToClient(self.hwnd, &mut pos).as_bool()
        {
            return;
        }
        let mut rect = RECT::default();
        if GetClientRect(edit, &mut rect).is_err() {
            return;
        }
        let saved = SaveDC(dib.dc);
        if saved == 0 {
            return;
        }
        let _ = SetViewportOrgEx(dib.dc, pos.x, pos.y, None);
        IntersectClipRect(dib.dc, 0, 0, rect.right, rect.bottom);
        SendMessageW(
            edit,
            WM_PRINTCLIENT,
            WPARAM(dib.dc.0 as usize),
            LPARAM(PRF_CLIENT as isize),
        );
        let _ = RestoreDC(dib.dc, saved);
        let _ = GdiFlush();
        // GDI text can zero the alpha byte. The focused field lies on opaque chrome.
        for y in pos.y.max(0)..(pos.y + rect.bottom).min(dib.size.cy) {
            for x in pos.x.max(0)..(pos.x + rect.right).min(dib.size.cx) {
                *dib.pixels
                    .add(y as usize * dib.size.cx as usize + x as usize) |= 0xff000000;
            }
        }
    }
    unsafe fn show_edit(&self, k: Key) -> Result<()> {
        let Some(h) = self.edit(k) else {
            return Ok(());
        };
        let (value, r) = {
            let mut u = self.ui.borrow_mut();
            if u.fade.is_some() {
                return Ok(());
            }
            u.editing = Some(k);
            (u.value(k), u.edit_rect(k))
        };
        self.programmatic.set(true);
        let result = SetWindowTextW(h, &HSTRING::from(value));
        self.programmatic.set(false);
        result?;
        let s = self.scale.get();
        let r = area(r.x + 10., r.y + (r.h - 20.) / 2., r.w - 20., 20.).physical(s);
        SetWindowPos(
            h,
            HWND_TOP,
            r.left as i32,
            r.top as i32,
            (r.right - r.left) as i32,
            (r.bottom - r.top) as i32,
            SWP_NOACTIVATE,
        )?;
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetFocus(h);
        SendMessageW(h, EM_SETSEL, WPARAM(0), LPARAM(-1));
        self.request();
        Ok(())
    }
    pub(super) unsafe fn input(&self, h: HWND, finish: bool) {
        if self.programmatic.get() {
            return;
        }
        let editing = self.ui.borrow().editing;
        let Some(k) = editing else { return };
        if Some(h) != self.edit(k) {
            return;
        }
        let mut buf = vec![0; GetWindowTextLengthW(h).max(0) as usize + 1];
        let len = GetWindowTextW(h, &mut buf);
        let text = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
        {
            let mut u = self.ui.borrow_mut();
            u.set(k, text);
            if finish {
                u.error = u.invalid(self.main_dpi());
                u.editing = None;
            }
        }
        if finish {
            let _ = ShowWindow(h, SW_HIDE);
        }
        self.request();
    }
    pub(super) unsafe fn blur(&self) {
        let editing = self.ui.borrow().editing;
        if let Some(h) = editing.and_then(|k| self.edit(k)) {
            self.input(h, true);
            if GetFocus() == h {
                let _ = SetFocus(self.hwnd);
            }
        }
    }
    unsafe fn apply(&self, close: bool) {
        self.blur();
        let err = self.ui.borrow().invalid(self.main_dpi());
        if let Some((k, msg)) = err {
            self.ui.borrow_mut().error = Some((k, msg));
            self.locate(k);
            self.request();
            return;
        }
        let draft = self.ui.borrow().draft.clone();
        let result = if close {
            draft.save().map_err(|e| e.to_string()).and_then(|_| {
                if SendMessageW(self.main, crate::WM_APP_RELOAD_CONFIG, WPARAM(0), LPARAM(0)).0 != 0
                {
                    Ok(())
                } else {
                    Err("主卡重载失败".into())
                }
            })
        } else {
            crate::apply_settings(self.main, draft.clone()).map_err(|e| e.to_string())
        };
        if let Err(err) = result {
            self.ui.borrow_mut().error = Some((Width, err));
            self.request();
            return;
        }
        {
            let mut u = self.ui.borrow_mut();
            u.base = draft;
            u.raw.clear();
            u.notice.clear();
            u.saved_to_disk = close;
            u.saved_until = Some(Instant::now() + Duration::from_millis(1600));
        }
        if close {
            self.close();
        } else {
            self.request();
        }
    }
    pub(super) unsafe fn cancel(&self) {
        self.blur();
        let mut u = self.ui.borrow_mut();
        let now = Instant::now();
        if u.dirty() > 0 && !u.cancel_armed.is_some_and(|end| end > now) {
            u.cancel_armed = Some(now + Duration::from_secs(3));
            drop(u);
            self.request();
            return;
        }
        drop(u);
        self.close();
    }
    fn preference(&self, advanced: bool) {
        let mut u = self.ui.borrow_mut();
        let (key, value) = if advanced {
            ("settings_advanced", !u.advanced)
        } else {
            ("settings_preview_collapsed", !u.preview_collapsed)
        };
        if let Err(e) = crate::config::write_keys(&[(key, if value { "true" } else { "false" })]) {
            u.error = Some((Width, e.to_string()));
            return;
        }
        let update = |c: &mut Config| {
            if advanced {
                c.settings_advanced = value
            } else {
                c.settings_preview_collapsed = value
            }
        };
        update(&mut u.base);
        update(&mut u.draft);
        crate::CONFIG.with(|s| update(&mut s.borrow_mut()));
        if advanced {
            u.advanced = value;
            if !value && u.page >= 3 {
                u.change_page(0);
            }
        } else {
            u.preview_collapsed = value;
        }
    }
    unsafe fn select_segment(&self, k: Key, i: usize) {
        let mut u = self.ui.borrow_mut();
        u.set(k, i.to_string());
        if k == Transition {
            u.alternate_cover = !u.alternate_cover;
        }
    }
    unsafe fn locate(&self, k: Key) {
        if k.row().page >= 3 && !self.ui.borrow().advanced {
            self.preference(true);
        }
        {
            let mut u = self.ui.borrow_mut();
            u.change_page(k.row().page);
            u.reveal(k);
            u.springs.remove(&Motion::Scroll);
            u.focus = Some(Hit::Field(k));
        }
        if matches!(k.row().kind, Number | Text | Color | Slider(..)) {
            crate::warn("focus invalid field", self.show_edit(k));
        }
    }
    unsafe fn activate(&self, id: Hit) {
        match id {
            Hit::Close | Hit::Button(3) => self.cancel(),
            Hit::Button(1) | Hit::Button(2) => self.apply(id == Hit::Button(2)),
            Hit::Button(0) => {
                let mut u = self.ui.borrow_mut();
                let now = Instant::now();
                if u.reset_armed.is_some_and(|end| end > now) {
                    let all = GetKeyState(VK_SHIFT.0 as i32) < 0;
                    let page = u.page;
                    let defaults = Config::default();
                    for r in ROWS.iter().filter(|r| all || r.page == page) {
                        copy_field(&mut u.draft, &defaults, r.key);
                        u.raw.remove(&r.key);
                    }
                    u.stage_mode = preview::stage_for(u.draft.dock_mode);
                    u.reset_armed = None;
                    u.error = u.invalid(self.main_dpi());
                } else {
                    u.reset_armed = Some(now + Duration::from_secs(3));
                }
            }
            Hit::Advanced => self.preference(true),
            Hit::PreviewCollapse => self.preference(false),
            Hit::Status => {
                let err = self.ui.borrow().error.clone();
                if let Some((k, _)) = err {
                    self.locate(k);
                }
            }
            Hit::Readout(k) => crate::warn("edit slider value", self.show_edit(k)),
            Hit::ResetColor(k) => self.ui.borrow_mut().set(k, String::new()),
            Hit::Nav(i) => self.ui.borrow_mut().change_page(i),
            Hit::Stage(i) => self.ui.borrow_mut().stage_mode = i,
            Hit::Segment(k, i) => self.select_segment(k, i),
            Hit::Swatch(k) => self.ui.borrow_mut().open_color(k),
            Hit::Field(k) => match k.row().kind {
                Color | Text | Number => crate::warn("edit field", self.show_edit(k)),
                Switch => {
                    let mut u = self.ui.borrow_mut();
                    let on = k.value(&u.draft) != "true";
                    u.set(k, on.to_string());
                }
                _ => (),
            },
            Hit::Preset(i) => {
                let mut u = self.ui.borrow_mut();
                if let Some(k) = u.popup {
                    let color = u.tokens()[i];
                    u.set(k, format!("#{color:06X}"));
                    u.popup_open = false;
                }
            }
            _ => (),
        }
        self.request();
    }
    pub(super) unsafe fn pointer(&self, msg: u32, l: LPARAM) {
        let s = self.scale.get();
        let (x, y) = mouse_xy(l);
        let (x, y) = (x as f32 / s, y as f32 / s);
        if self.ui.borrow().fade.is_some() {
            return;
        }
        let hit = self.ui.borrow().hit(x, y);
        match msg {
            WM_LBUTTONDBLCLK => {
                if let Some(Hit::Field(k)) = hit {
                    if matches!(k.row().kind, Slider(..)) {
                        let value = k.value(&Config::default());
                        self.ui.borrow_mut().set(k, value);
                    }
                }
            }
            WM_LBUTTONDOWN => {
                self.blur();
                let _ = SetFocus(self.hwnd);
                {
                    let mut u = self.ui.borrow_mut();
                    if u.popup_open && !matches!(hit, Some(Hit::Preset(_))) {
                        u.popup_open = false;
                        if !matches!(hit, Some(Hit::Swatch(_))) {
                            drop(u);
                            self.request();
                            return;
                        }
                    }
                    u.focus = hit;
                    u.pressed = hit;
                    if let Some(id) = hit {
                        u.drag(id, x, y);
                    }
                }
                if hit.is_some() {
                    SetCapture(self.hwnd);
                }
            }
            WM_MOUSEMOVE => {
                track_mouse_leave(self.hwnd);
                let mut u = self.ui.borrow_mut();
                if u.hover == hit && u.pressed.is_none() {
                    return;
                }
                u.hover = hit;
                if let Some(id) = u.pressed {
                    u.drag(id, x, y);
                }
            }
            WM_LBUTTONUP => {
                let pressed = self.ui.borrow_mut().pressed.take();
                if GetCapture() == self.hwnd {
                    let _ = ReleaseCapture();
                }
                match pressed {
                    Some(Hit::Field(k)) if matches!(k.row().kind, Slider(..)) => (),
                    Some(id) if Some(id) == hit => self.activate(id),
                    _ => (),
                }
            }
            _ => (),
        }
        self.request();
    }
    unsafe fn key(&self, v: usize) -> bool {
        let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
        let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
        let alt = GetKeyState(VK_MENU.0 as i32) < 0;
        let focus = self.ui.borrow().focus;
        if v == 27 {
            if self.ui.borrow().popup_open {
                self.blur();
                self.ui.borrow_mut().popup_open = false;
                self.request();
            } else {
                self.cancel();
            }
            return true;
        }
        if self.ui.borrow().fade.is_some() {
            return true;
        }
        if alt && (49..49 + self.ui.borrow().page_count()).contains(&v) {
            self.blur();
            self.ui.borrow_mut().change_page(v - 49);
            self.request();
            return true;
        }
        if ctrl && shift && v == 65 {
            self.blur();
            self.activate(Hit::Advanced);
            return true;
        }
        if v == 33 || v == 34 {
            self.blur();
            let mut u = self.ui.borrow_mut();
            let dy = u.viewport().h * if v == 33 { -1. } else { 1. };
            u.scroll_by(dy);
            drop(u);
            self.request();
            return true;
        }
        if ctrl && (v == 13 || v == 83) {
            self.apply(true);
            return true;
        }
        let editing = self.ui.borrow().editing.is_some();
        if v == 9 || (v == 13 && editing) {
            self.blur();
            let targets = self.ui.borrow().keyboard_targets();
            if targets.is_empty() {
                return true;
            }
            let next = targets
                .iter()
                .position(|h| Some(*h) == focus)
                .map(|i| (i + if shift { targets.len() - 1 } else { 1 }) % targets.len())
                .unwrap_or(0);
            let id = targets[next];
            if let Hit::Field(k)
            | Hit::Readout(k)
            | Hit::Swatch(k)
            | Hit::Segment(k, _)
            | Hit::ResetColor(k) = id
            {
                let mut u = self.ui.borrow_mut();
                u.reveal(k);
                u.springs.remove(&Motion::Scroll);
            }
            self.ui.borrow_mut().focus = Some(id);
            if matches!(id, Hit::Readout(_))
                || matches!(id,Hit::Field(k) if matches!(k.row().kind,Text|Number|Color))
            {
                self.activate(id);
            } else {
                let _ = SetFocus(self.hwnd);
            }
            self.request();
            return true;
        }
        if editing {
            return false;
        }
        match (v, focus) {
            (38 | 40, Some(Hit::Nav(i))) => {
                let n = self.ui.borrow().page_count();
                let next = (i + if v == 38 { n - 1 } else { 1 }) % n;
                self.ui.borrow_mut().focus = Some(Hit::Nav(next));
                self.activate(Hit::Nav(next));
            }
            (37 | 39, Some(Hit::Segment(k, i))) => {
                let n = if v == 37 {
                    i.saturating_sub(1)
                } else {
                    (i + 1).min(k.segment_names().len() - 1)
                };
                let id = Hit::Segment(k, n);
                self.ui.borrow_mut().focus = Some(id);
                self.activate(id);
            }
            (35 | 36 | 37 | 39, Some(Hit::Field(k))) => {
                if let Slider(lo, hi, step) = k.row().kind {
                    let mut u = self.ui.borrow_mut();
                    let n = k.value(&u.draft).parse::<f32>().unwrap_or(lo);
                    let by = step * if shift { 10. } else { 1. };
                    let v = match v {
                        35 => hi,
                        36 => lo,
                        37 => (n - by).max(lo),
                        _ => (n + by).min(hi),
                    };
                    let v = (v * 100.).round() / 100.;
                    u.set(k, v.to_string());
                    drop(u);
                } else {
                    return false;
                }
            }
            (32, Some(id)) => self.activate(id),
            (13, Some(id @ Hit::Field(k))) if matches!(k.row().kind, Switch) => self.activate(id),
            (13, Some(id @ Hit::Button(_))) => self.activate(id),
            (13, _) => self.apply(true),
            _ => return false,
        }
        self.request();
        true
    }
    pub(super) unsafe fn wheel(&self, w: WPARAM) {
        self.blur();
        let delta = (w.0 >> 16) as i16 as f32 / 120.;
        self.ui.borrow_mut().scroll_by(-48. * delta);
        self.request();
    }
}

impl Ui {
    pub(super) fn targets(&self) -> Vec<(Hit, Box2)> {
        let mut out = Vec::new();
        for id in (0..self.page_count()).map(Hit::Nav).chain([
            Hit::Advanced,
            Hit::Close,
            Hit::PreviewCollapse,
        ]) {
            out.push((id, self.chrome(id)));
        }
        if !self.preview_collapsed {
            for i in 0..3 {
                out.push((Hit::Stage(i), self.chrome(Hit::Stage(i))));
            }
        }
        for (row, _, r) in self.rows(self.page) {
            let k = row.key;
            // Dock-page dimming shows relevance, not a disabled editing target.
            if row.page != Dock.row().page && k.dim(&self.draft) {
                continue;
            }
            match row.kind {
                Color => {
                    out.push((Hit::Swatch(k), area(r.x, r.y, 22., 30.)));
                    out.push((Hit::Field(k), layout::edit_box(k, r)));
                    out.push((Hit::ResetColor(k), area(r.x + 136., r.y, 30., 30.)));
                }
                Segments => out.extend(
                    layout::segments(k, r)
                        .into_iter()
                        .enumerate()
                        .map(|(i, b)| (Hit::Segment(k, i), b)),
                ),
                Slider(..) => {
                    out.push((Hit::Field(k), area(r.x, r.y, r.w - 90., 30.)));
                    out.push((Hit::Readout(k), layout::edit_box(k, r)));
                }
                _ => out.push((Hit::Field(k), r)),
            }
        }
        for id in [
            Hit::Button(0),
            Hit::Status,
            Hit::Button(3),
            Hit::Button(1),
            Hit::Button(2),
        ] {
            out.push((id, self.chrome(id)));
        }
        if self.popup_open {
            for i in 0..6 {
                out.push((Hit::Preset(i), self.token_rect(i)));
            }
        }
        out
    }
    pub(super) fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.targets()
            .into_iter()
            .rev()
            .find(|(id, r)| {
                r.at(x, y)
                    && (!matches!(
                        id,
                        Hit::Segment(..)
                            | Hit::Readout(_)
                            | Hit::Field(_)
                            | Hit::Swatch(_)
                            | Hit::ResetColor(_)
                            | Hit::Preset(_)
                    ) || self.viewport().at(x, y))
            })
            .map(|(id, _)| id)
    }
    // Keyboard focus includes controls above/below the viewport; reveal runs after selection.
    fn keyboard_targets(&self) -> Vec<Hit> {
        self.targets()
            .into_iter()
            .map(|(hit, _)| hit)
            .filter(|hit| !self.popup_open || matches!(hit, Hit::Preset(_)))
            .collect()
    }

    fn merge_external(&mut self, c: &Config, now: Instant) -> (bool, Option<(Key, String)>) {
        let mut replace_edit = None;
        let mut should_redraw = false;
        let mut conflicts = 0usize;
        for row in ROWS {
            let k = row.key;
            let base_val = k.value(&self.base);
            let ext_val = k.value(c);
            if ext_val == base_val {
                continue;
            }
            let has_raw = self.raw.contains_key(&k);
            let draft_val = k.value(&self.draft);
            let same_as_draft = !has_raw && draft_val == ext_val;
            let field_dirty = has_raw || draft_val != base_val;
            copy_field(&mut self.base, c, k);
            should_redraw = true;
            if same_as_draft {
                continue;
            }
            if field_dirty {
                conflicts += 1;
                continue;
            }
            copy_field(&mut self.draft, c, k);
            self.pulses.insert(k, now + Duration::from_millis(200));
            if self.editing == Some(k) {
                replace_edit = Some((k, ext_val));
            }
        }
        if conflicts > 0 {
            self.notice = format!("外部配置已变更，已保留 {conflicts} 项未保存草稿。");
        }
        (should_redraw, replace_edit)
    }
}

pub(crate) unsafe fn sync_external() {
    let Some(p) = page() else { return };
    let c = crate::CONFIG.with(|slot| slot.borrow().clone());
    let (should_redraw, replace_edit) = p.ui.borrow_mut().merge_external(&c, Instant::now());
    if let Some((k, value)) = replace_edit {
        if let Some(h) = p.edit(k) {
            p.programmatic.set(true);
            crate::warn(
                "sync settings edit",
                SetWindowTextW(h, &HSTRING::from(value)),
            );
            p.programmatic.set(false);
        }
    }
    if should_redraw {
        p.request();
    }
}

pub(crate) unsafe fn is_dialog_message(msg: &MSG) -> bool {
    let Some(p) = page() else { return false };
    let child = IsChild(p.hwnd, msg.hwnd).as_bool();
    if !child && msg.hwnd != p.hwnd {
        return false;
    }
    if child
        && matches!(
            msg.message,
            WM_KEYDOWN | WM_CHAR | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK
        )
        || child && msg.message == WM_MOUSEMOVE && msg.wParam.0 & 1 != 0
    {
        p.request();
    }
    matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN) && p.key(msg.wParam.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offscreen_edit_is_tabbable_but_not_clickable_until_revealed() {
        let mut u = Ui::new(Config::default());
        u.page = Width.row().page;
        u.scroll = 96.;
        let id = Hit::Field(Width);
        assert!(u.keyboard_targets().contains(&id));
        let before = u.edit_rect(Width);
        assert!(!u.viewport().at(before.x + 1., before.y + 1.));
        assert_ne!(u.hit(before.x + 1., before.y + 1.), Some(id));
        u.reveal(Width);
        let after = u.edit_rect(Width);
        assert_eq!(u.hit(after.x + 1., after.y + 1.), Some(id));
    }

    #[test]
    fn popup_traps_keyboard_focus_within_six_swatches_in_order() {
        let mut u = Ui::new(Config::default());
        u.page = Bg.row().page;
        u.open_color(Bg);
        assert_eq!(u.keyboard_targets(), (0..6).map(Hit::Preset).collect::<Vec<_>>());
        u.popup_open = false;
        assert!(u.keyboard_targets().contains(&Hit::Close));
        assert!(!u.keyboard_targets().contains(&Hit::Preset(0)));
    }

    #[test]
    fn external_merge_refreshes_clean_editor_and_preserves_invalid_raw_draft() {
        let mut u = Ui::new(Config::default());
        let mut external = u.base.clone();
        external.width += 1;
        external.height += 1;
        u.editing = Some(Width);
        u.set(Height, "invalid".into());
        let now = Instant::now();
        assert_eq!(u.merge_external(&external, now), (true, Some((Width, external.width.to_string()))));
        assert_eq!(u.draft.width, external.width);
        assert_eq!(u.base.height, external.height);
        assert_ne!(u.draft.height, external.height);
        assert_eq!(u.value(Height), "invalid");
        assert_eq!(u.pulses.get(&Width), Some(&(now + Duration::from_millis(200))));
        assert!(!u.pulses.contains_key(&Height));
        assert!(!u.notice.is_empty());
        assert_eq!(u.merge_external(&external, now), (false, None));
    }

    #[test]
    fn external_merge_preserves_valid_dirty_field_without_false_conflict_for_equal_value() {
        let mut u = Ui::new(Config::default());
        let mut external = u.base.clone();
        u.draft.width += 1;
        external.width = u.draft.width;
        assert_eq!(u.merge_external(&external, Instant::now()), (true, None));
        assert_eq!(u.base.width, u.draft.width);
        assert!(u.notice.is_empty());
        u.draft.height += 1;
        external.height += 2;
        assert_eq!(u.merge_external(&external, Instant::now()), (true, None));
        assert_ne!(u.base.height, u.draft.height);
        assert_eq!(u.base.height, external.height);
        assert!(!u.notice.is_empty());
        assert!(u.pulses.is_empty());
    }
}
