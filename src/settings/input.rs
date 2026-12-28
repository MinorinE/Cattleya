//! Native EDIT controls, input dispatch and settings draft reconciliation.
use super::{layout, page, schema::{copy_field, Key, Key::*, Kind::*, ROWS},
    Hit, Motion, Page, Ui, MailAction, QuotaAction, MAIL_PAGE, QUOTA_PAGE, PAGES};
use crate::{config::{Config, DockMode}, render::Dib, win32::{mouse_xy, track_mouse_leave}};
use std::{cell::{OnceCell, RefCell}, time::{Duration, Instant}};
use windows::{
    core::{w, Error, Result, HSTRING},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{Controls::EM_SETSEL, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};

struct EditFont {
    handle: HFONT,
    height: i32,
}
impl Drop for EditFont {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.handle);
        }
    }
}

const EDIT_COUNT: usize = {
    let mut count = 0;
    let mut i = 0;
    while i < ROWS.len() {
        if matches!(ROWS[i].kind, Color | Number | Text | Slider(..)) {
            count += 1;
        }
        i += 1;
    }
    count
};

fn field_edit_spec(want: Key) -> Option<(usize, usize, u32)> {
    ROWS.iter()
        .filter(|r| matches!(r.kind, Color | Number | Text | Slider(..)))
        .enumerate()
        .find(|(_, r)| r.key == want)
        .map(|(i, _)| {
            let style = if matches!(want, Width | Height | ClipboardLimit | NeteaseCdpPort) {
                ES_NUMBER as u32
            } else {
                0
            };
            (i, 100 + i, style)
        })
}

fn font_height(scale: f32) -> i32 {
    -(13. * scale).round() as i32
}

unsafe fn create_font(height: i32) -> Result<HFONT> {
    let font = CreateFontW(
        height,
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
    Ok(font)
}

unsafe fn create_edit(hwnd: HWND, instance: HINSTANCE, id: usize, style: u32) -> Result<HWND> {
    CreateWindowExW(WINDOW_EX_STYLE::default(), w!("EDIT"), None,
        WS_CHILD | WINDOW_STYLE(ES_AUTOHSCROLL as u32 | style), 0, 0, 0, 0,
        hwnd, HMENU(id as *mut _), instance, None)
}

pub(super) unsafe fn create_quota_secret(hwnd: HWND, instance: HINSTANCE) -> Result<HWND> {
    create_edit(hwnd, instance, 301, ES_PASSWORD as u32)
}

pub(super) unsafe fn create_mail_text(hwnd: HWND, instance: HINSTANCE) -> Result<HWND> {
    create_edit(hwnd, instance, 302, 0)
}

pub(super) unsafe fn create_mail_secret(hwnd: HWND, instance: HINSTANCE) -> Result<HWND> {
    create_edit(hwnd, instance, 303, ES_PASSWORD as u32)
}

fn is_secret_edit(
    active_quota: Option<HWND>,
    quota_secret: Option<HWND>,
    active_mail: Option<HWND>,
    mail_secret: Option<HWND>,
) -> bool {
    active_quota.is_some_and(|h| quota_secret == Some(h))
        || active_mail.is_some_and(|h| mail_secret == Some(h))
}

fn clip_edit_to_viewport(
    pos: POINT,
    edit_rect: RECT,
    view: crate::render::RectF,
    dib_size: SIZE,
) -> Option<RECT> {
    let left = pos.x.max(view.left.round() as i32).max(0);
    let top = pos.y.max(view.top.round() as i32).max(0);
    let right = (pos.x + edit_rect.right)
        .min(view.right.round() as i32)
        .min(dib_size.cx);
    let bottom = (pos.y + edit_rect.bottom)
        .min(view.bottom.round() as i32)
        .min(dib_size.cy);
    (left < right && top < bottom).then_some(RECT {
        left,
        top,
        right,
        bottom,
    })
}

pub(super) struct Edits {
    hwnd: HWND,
    instance: HINSTANCE,
    font: RefCell<Option<EditFont>>,
    fields: [OnceCell<HWND>; EDIT_COUNT],
    quota_secret: OnceCell<HWND>,
    mail_text: OnceCell<HWND>,
    mail_secret: OnceCell<HWND>,
}

impl Edits {
    pub(super) fn new(hwnd: HWND, instance: HINSTANCE) -> Self {
        Self {
            hwnd,
            instance,
            font: RefCell::default(),
            fields: std::array::from_fn(|_| OnceCell::new()),
            quota_secret: OnceCell::new(),
            mail_text: OnceCell::new(),
            mail_secret: OnceCell::new(),
        }
    }

    pub(super) fn field(&self, want: Key) -> Option<HWND> {
        let (index, _, _) = field_edit_spec(want)?;
        self.fields[index].get().copied()
    }

    pub(super) fn quota_secret(&self) -> Option<HWND> {
        self.quota_secret.get().copied()
    }

    pub(super) fn mail_text(&self) -> Option<HWND> {
        self.mail_text.get().copied()
    }

    pub(super) fn mail_secret(&self) -> Option<HWND> {
        self.mail_secret.get().copied()
    }

    fn created_handles(&self) -> impl Iterator<Item = HWND> + '_ {
        self.fields
            .iter()
            .chain([&self.quota_secret, &self.mail_text, &self.mail_secret])
            .filter_map(|slot| slot.get().copied())
    }

    unsafe fn ensure_font(&self, scale: f32) -> Result<HFONT> {
        let height = font_height(scale);
        if let Some(font) = self.font.borrow().as_ref().filter(|f| f.height == height) {
            return Ok(font.handle);
        }
        let handle = create_font(height)?;
        for h in self.created_handles() {
            SendMessageW(h, WM_SETFONT, WPARAM(handle.0 as usize), LPARAM(1));
        }
        *self.font.borrow_mut() = Some(EditFont { handle, height });
        Ok(handle)
    }

    unsafe fn ensure_slot(
        &self,
        slot: &OnceCell<HWND>,
        scale: f32,
        create: impl FnOnce(HWND, HINSTANCE) -> Result<HWND>,
    ) -> Result<HWND> {
        if let Some(&h) = slot.get() {
            return Ok(h);
        }
        let h = create(self.hwnd, self.instance)?;
        if h.is_invalid() {
            return Err(Error::from_win32());
        }
        if let Some(&existing) = slot.get() {
            let _ = DestroyWindow(h);
            return Ok(existing);
        }
        let font = match self.ensure_font(scale) {
            Ok(font) => font,
            Err(e) => {
                let _ = DestroyWindow(h);
                return Err(e);
            }
        };
        SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        if slot.set(h).is_err() {
            let _ = DestroyWindow(h);
            return slot.get().copied().ok_or_else(Error::from_win32);
        }
        Ok(h)
    }

    pub(super) unsafe fn ensure_field(&self, want: Key, scale: f32) -> Result<Option<HWND>> {
        let Some((index, id, style)) = field_edit_spec(want) else {
            return Ok(None);
        };
        self.ensure_slot(&self.fields[index], scale, |hwnd, instance| {
            create_edit(hwnd, instance, id, style)
        })
        .map(Some)
    }

    pub(super) unsafe fn ensure_quota_secret(&self, scale: f32) -> Result<HWND> {
        self.ensure_slot(&self.quota_secret, scale, |hwnd, instance| {
            create_quota_secret(hwnd, instance)
        })
    }

    pub(super) unsafe fn ensure_mail_text(&self, scale: f32) -> Result<HWND> {
        self.ensure_slot(&self.mail_text, scale, |hwnd, instance| {
            create_mail_text(hwnd, instance)
        })
    }

    pub(super) unsafe fn ensure_mail_secret(&self, scale: f32) -> Result<HWND> {
        self.ensure_slot(&self.mail_secret, scale, |hwnd, instance| {
            create_mail_secret(hwnd, instance)
        })
    }

    pub(super) unsafe fn refresh_font(&self, scale: f32) -> Result<()> {
        if self.created_handles().next().is_none() {
            *self.font.borrow_mut() = None;
            return Ok(());
        }
        self.ensure_font(scale)?;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn has_font(&self) -> bool {
        self.font.borrow().is_some()
    }

    #[cfg(test)]
    pub(super) fn created_count(&self) -> usize {
        self.created_handles().count()
    }
}

impl Page {
    pub(super) fn edit(&self, want: Key) -> Option<HWND> {
        self.edits.field(want)
    }
    pub(super) unsafe fn new_font(&self) -> Result<()> {
        self.edits.refresh_font(self.scale.get())
    }
    pub(super) fn editing_secret(&self) -> bool {
        is_secret_edit(
            self.quota_edit(),
            self.edits.quota_secret(),
            self.mail_edit(),
            self.edits.mail_secret(),
        )
    }
    // ULW presents the DIB, not a redirected child-window surface. Let the real EDIT
    // paint its own glyphs and selection into the same DIB before presentation.
    pub(super) unsafe fn composite_edit(&self, dib: &Dib) {
        let edit = self.ui.borrow().editing.and_then(|key| self.edit(key))
            .or_else(|| self.quota_edit())
            .or_else(|| self.mail_edit());
        let Some(edit) = edit else { return };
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
        let view = self.ui.borrow().viewport().physical(self.scale.get());
        let Some(clipped) = clip_edit_to_viewport(pos, rect, view, dib.size) else {
            return;
        };
        let saved = SaveDC(dib.dc);
        if saved == 0 {
            return;
        }
        let _ = SetViewportOrgEx(dib.dc, pos.x, pos.y, None);
        IntersectClipRect(
            dib.dc,
            clipped.left - pos.x,
            clipped.top - pos.y,
            clipped.right - pos.x,
            clipped.bottom - pos.y,
        );
        SendMessageW(
            edit,
            WM_PRINTCLIENT,
            WPARAM(dib.dc.0 as usize),
            LPARAM(PRF_CLIENT as isize),
        );
        let _ = RestoreDC(dib.dc, saved);
        let _ = GdiFlush();
        // GDI text can zero the alpha byte. The focused field lies on opaque chrome.
        for y in clipped.top..clipped.bottom {
            for x in clipped.left..clipped.right {
                *dib.pixels
                    .add(y as usize * dib.size.cx as usize + x as usize) |= 0xff000000;
            }
        }
    }
    pub(super) unsafe fn show_edit(&self, k: Key) -> Result<()> {
        if field_edit_spec(k).is_none() || self.ui.borrow().fade.is_some() {
            return Ok(());
        }
        let Some(h) = self.edits.ensure_field(k, self.scale.get())? else {
            return Ok(());
        };
        let (value, r) = {
            let mut u = self.ui.borrow_mut();
            if u.fade.is_some() {
                return Ok(());
            }
            if u.page == k.row().page {
                u.reveal(k);
            } else {
                u.springs.remove(&Motion::Scroll);
                u.scroll_goal = u.scroll;
            }
            u.editing = Some(k);
            (u.value(k), u.edit_rect(k))
        };
        if let Err(e) = self.place_edit(h, value, r) {
            {
                let mut u = self.ui.borrow_mut();
                if u.editing == Some(k) {
                    u.editing = None;
                }
            }
            let _ = ShowWindow(h, SW_HIDE);
            return Err(e);
        }
        Ok(())
    }
    pub(super) unsafe fn place_edit(&self, h: HWND, value: String, r: super::Box2) -> Result<()> {
        if h.is_invalid() {
            return Err(Error::from_win32());
        }
        self.programmatic.set(true);
        let result = SetWindowTextW(h, &HSTRING::from(value));
        self.programmatic.set(false);
        result?;
        let s = self.scale.get();
        let r = layout::edit_text(r).physical(s);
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
        if self.programmatic.get() || h.is_invalid() {
            return;
        }
        if self.edits.quota_secret() == Some(h) {
            if finish && self.quota_edit() == Some(h) {
                self.finish_quota_edit(h);
            }
            self.request();
            return;
        }
        if self.edits.mail_text() == Some(h) || self.edits.mail_secret() == Some(h) {
            self.on_mail_input(h, finish);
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
        self.push_draft();
        self.request();
    }
    pub(super) unsafe fn blur(&self) {
        if let Some(h) = self.quota_edit() {
            self.finish_quota_edit(h);
            if GetFocus() == h {
                let _ = SetFocus(self.hwnd);
            }
        }
        if let Some(h) = self.mail_edit() {
            self.finish_mail_edit(h);
            if GetFocus() == h {
                let _ = SetFocus(self.hwnd);
            }
        }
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
        let hotkeys = match crate::desktop::prepare_hotkeys(self.main, Some(&draft), false) {
            Ok(change) => change,
            Err(err) => {
                self.ui.borrow_mut().error = Some((HotkeyToggle, format!("无法应用快捷键：{err}")));
                self.request();
                return;
            }
        };
        if !draft.enable_todo && !crate::inline_edit::finish(false) {
            self.ui.borrow_mut().error = Some((EnableTodo, "请先保存或取消待办草稿。".into()));
            crate::warn("show pending todo", crate::redraw(self.main));
            self.request();
            return;
        }
        let previous = self.ui.borrow().base.autostart;
        let toggled = draft.autostart != previous;
        let result = crate::preview_settings(self.main, &draft)
            .map_err(|err| (Width, err.to_string()))
            .and_then(|_| {
                let autostart = if toggled {
                    Some(crate::desktop::change_autostart(draft.autostart)
                        .map_err(|err| (Autostart, format!("无法更改开机自启：{err}")))?)
                } else { None };
                draft.save().map_err(|err| {
                    if let Some(original) = autostart {
                        if let Err(rollback) = crate::desktop::restore_autostart(original) {
                            return (Autostart, format!("配置保存失败：{err}；恢复开机自启失败：{rollback}"));
                        }
                    }
                    (Width, format!("配置保存失败：{err}"))
                })
            });
        if let Err(err) = result {
            let actual = crate::desktop::autostart_enabled().unwrap_or(previous);
            crate::CONFIG.with(|slot| slot.borrow_mut().autostart = actual);
            let mut ui = self.ui.borrow_mut();
            ui.base.autostart = actual;
            ui.error = Some(err);
            drop(ui);
            self.request();
            return;
        }
        hotkeys.commit();
        let modules = crate::apply_modules(self.main, &draft);
        self.ui.borrow_mut().mark_saved(draft);
        if let Err(err) = modules {
            self.ui.borrow_mut().error = Some((EnableClipboard, format!("已保存，切换剪贴板监听失败：{err}")));
            self.request();
            return;
        }
        if close {
            self.close();
        } else {
            self.request();
        }
    }
    fn advanced(&self, enabled: bool) {
        let mut u = self.ui.borrow_mut();
        u.draft.settings_advanced = enabled;
        u.saved_until = None;
        if !u.page_visible(u.page) {
            u.change_page(0);
        }
    }
    unsafe fn locate(&self, k: Key) {
        if k.row().page >= 3 && !self.ui.borrow().draft.settings_advanced {
            self.advanced(true);
        }
        {
            let mut u = self.ui.borrow_mut();
            u.change_page(k.row().page);
            u.reveal(k);
            u.springs.remove(&Motion::Scroll);
            u.focus = Some(if matches!(k.row().kind, Slider(..)) { Hit::Readout(k) } else { Hit::Field(k) });
        }
        if matches!(k.row().kind, Number | Text | Color | Slider(..)) {
            crate::warn("focus invalid field", self.show_edit(k));
        }
    }
    unsafe fn activate(&self, id: Hit) {
        match id {
            Hit::Close | Hit::Button(3) => { self.close(); return; }
            Hit::Button(1) | Hit::Button(2) => { self.apply(id == Hit::Button(2)); return; }
            Hit::Button(0) => {
                let mut u = self.ui.borrow_mut();
                let now = Instant::now();
                if u.reset_armed.is_some_and(|end| end > now) {
                    let all = GetKeyState(VK_SHIFT.0 as i32) < 0;
                    u.reset_fields(all);
                    u.reset_armed = None;
                    u.error = u.invalid(self.main_dpi());
                } else {
                    u.reset_armed = Some(now + Duration::from_secs(3));
                }
            }
            Hit::Quota(action) => {
                self.quota_action(action);
                self.request();
                return;
            }
            Hit::Mail(action) => {
                self.mail_action(action);
                self.request();
                return;
            }
            Hit::MailOpen => {
                if !self.ui.borrow().mail_actions_enabled() { return; }
                self.navigate(MAIL_PAGE);
                self.request();
                return;
            }
            Hit::QuotaOpen | Hit::QuotaRefresh => {
                if !self.ui.borrow().quota_actions_enabled() { return; }
                if id == Hit::QuotaOpen {
                    self.navigate(QUOTA_PAGE);
                } else if crate::refresh_quota(true) && crate::MODULE.get() == crate::ActiveModule::Quota {
                    crate::interaction::list_changed(false);
                    crate::warn("refresh quota", crate::redraw(self.main));
                }
                self.request();
                return;
            }
            Hit::Advanced => {
                let enabled = !self.ui.borrow().draft.settings_advanced;
                self.advanced(enabled);
            }
            Hit::Status => {
                let err = self.ui.borrow().error.clone();
                if let Some((k, _)) = err {
                    self.locate(k);
                }
            }
            Hit::Readout(k) => crate::warn("edit slider value", self.show_edit(k)),
            Hit::ResetColor(k) => self.ui.borrow_mut().set(k, String::new()),
            Hit::Nav(i) => {
                self.navigate(i);
                crate::warn("settings preview page", crate::redraw(self.main));
            }
            Hit::Segment(k, i) => {
                let mut u = self.ui.borrow_mut();
                let previous = u.draft.dock_mode;
                u.set(k, i.to_string());
                if k == Dock && u.draft.dock_mode == DockMode::Strip {
                    crate::warn("anchor strip", crate::interaction::align_new_strip(self.main, &mut u.draft));
                } else if k == Dock && previous == DockMode::Strip && u.draft.dock_mode.is_free() {
                    crate::warn("expand strip", crate::interaction::float_from_strip(self.main, &mut u.draft));
                }
            }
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
                    u.focus = Some(Hit::Swatch(k));
                }
            }
            Hit::Button(_) => return,
        }
        self.push_draft();
        self.request();
    }
    pub(super) unsafe fn pointer(&self, msg: u32, l: LPARAM) {
        let s = self.scale.get();
        let (x, y) = mouse_xy(l);
        if self.ui.borrow().fade.is_some() {
            return;
        }
        let hit = self.ui.borrow().hit(x, y, s);
        match msg {
            WM_LBUTTONDBLCLK => {
                if let Some(Hit::Field(k)) = hit {
                    if matches!(k.row().kind, Slider(..)) {
                        let value = k.value(&Config::default());
                        self.ui.borrow_mut().set(k, value);
                        self.push_draft();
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
                        if !matches!(hit, Some(Hit::Swatch(_) | Hit::Close | Hit::Button(1..=3))) {
                            drop(u);
                            self.request();
                            return;
                        }
                    }
                    u.focus = hit;
                    u.pressed = hit;
                }
                if let Some(id @ Hit::Field(k)) = hit {
                    if matches!(k.row().kind, Slider(..)) {
                        self.ui.borrow_mut().drag(id, x, s);
                        self.push_draft();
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
                if let Some(id @ Hit::Field(k)) = u.pressed {
                    if matches!(k.row().kind, Slider(..)) {
                        u.drag(id, x, s);
                        drop(u);
                        self.push_draft();
                    }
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
        if self.editing_secret()
            && (ctrl && matches!(v, 67 | 88 | 45) || shift && v == 46)
        {
            return true; // Do not copy/cut a password, including legacy Insert/Delete shortcuts.
        }
        let focus = self.ui.borrow().focus;
        if v == 27 {
            if self.ui.borrow().popup_open {
                self.blur();
                {
                    let mut u = self.ui.borrow_mut();
                    u.popup_open = false;
                    u.focus = u.popup.map(Hit::Swatch);
                }
                self.request();
            } else {
                self.close();
            }
            return true;
        }
        if self.ui.borrow().fade.is_some() {
            return true;
        }
        if alt && (49..49 + PAGES.len()).contains(&v) && self.ui.borrow().page_visible(v - 49) {
            self.navigate(v - 49);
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
            let page = self.ui.borrow().page;
            if page == QUOTA_PAGE {
                self.blur();
                self.activate(Hit::Quota(QuotaAction::Save));
            } else if page == MAIL_PAGE {
                self.blur();
                self.activate(Hit::Mail(MailAction::Save));
            } else {
                self.apply(true);
            }
            return true;
        }
        let editing = self.ui.borrow().editing.is_some()
            || self.quota_edit().is_some()
            || self.mail_edit().is_some();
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
            {
                let mut u = self.ui.borrow_mut();
                let key = match id {
                    Hit::Field(k) | Hit::Readout(k) | Hit::Swatch(k)
                    | Hit::Segment(k, _) | Hit::ResetColor(k) => Some(k),
                    Hit::Preset(_) => u.popup,
                    Hit::QuotaOpen | Hit::QuotaRefresh => Some(EnableQuota),
                    Hit::MailOpen => Some(EnableMail),
                    Hit::Quota(a) => {
                        u.reveal_quota(a);
                        None
                    }
                    Hit::Mail(a) => {
                        u.reveal_mail(a);
                        None
                    }
                    _ => None,
                };
                if let Some(k) = key {
                    u.reveal(k);
                    u.springs.remove(&Motion::Scroll);
                }
            }
            self.ui.borrow_mut().focus = Some(id);
            if matches!(id, Hit::Readout(_) | Hit::Quota(QuotaAction::Input) | Hit::Mail(MailAction::Input(_)))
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
                let n = PAGES.len();
                let step = if v == 38 { n - 1 } else { 1 };
                let mut next = (i + step) % n;
                while !self.ui.borrow().page_visible(next) {
                    next = (next + step) % n;
                }
                self.activate(Hit::Nav(next));
            }
            (35 | 36 | 37 | 39, Some(Hit::Segment(k, i))) => {
                let last = k.segment_names().len() - 1;
                let n = match v {
                    35 => last,
                    36 => 0,
                    37 => i.saturating_sub(1),
                    _ => (i + 1).min(last),
                };
                let id = Hit::Segment(k, n);
                {
                    let mut u = self.ui.borrow_mut();
                    u.focus = Some(id);
                    u.reveal(k);
                }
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
                    self.push_draft();
                } else {
                    return false;
                }
            }
            (32, Some(id)) => self.activate(id),
            (13, Some(id @ Hit::Field(k))) if matches!(k.row().kind, Switch) => self.activate(id),
            (13, Some(id @ (Hit::Button(_) | Hit::QuotaOpen | Hit::QuotaRefresh | Hit::Quota(_) | Hit::MailOpen | Hit::Mail(_) | Hit::Nav(_)))) => self.activate(id),
            (13, _) if matches!(self.ui.borrow().page, QUOTA_PAGE | MAIL_PAGE) => return true,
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
    fn reset_fields(&mut self, all: bool) {
        let page = self.page;
        let defaults = Config::default();
        if all || page == ThemeKey.row().page {
            self.set(ThemeKey, ThemeKey.value(&defaults));
        }
        for r in ROWS.iter().filter(|r| all || r.page == page) {
            copy_field(&mut self.draft, &defaults, r.key);
            self.raw.remove(&r.key);
        }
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
        self.base.display_anchor_dpi = c.display_anchor_dpi;
        if (self.draft.x, self.draft.y) == (c.x, c.y) {
            self.draft.display_anchor_dpi = c.display_anchor_dpi;
        }
        if c.settings_advanced != self.base.settings_advanced {
            if self.draft.settings_advanced == self.base.settings_advanced {
                self.draft.settings_advanced = c.settings_advanced;
                if !self.page_visible(self.page) {
                    self.change_page(0);
                    self.focus = None;
                }
            } else if self.draft.settings_advanced != c.settings_advanced {
                conflicts += 1;
            }
            self.base.settings_advanced = c.settings_advanced;
            should_redraw = true;
        }
        if conflicts > 0 {
            self.notice = format!("外部配置已变更，已保留 {conflicts} 项未保存草稿。");
        }
        (should_redraw, replace_edit)
    }
}

pub(crate) unsafe fn sync_external() {
    let Some(p) = page() else { return };
    let c = match Config::read_saved() {
        Ok(c) => crate::with_system_autostart(c),
        Err(e) => {
            crate::log(format_args!("WARN reading saved settings: {e}"));
            p.push_draft();
            p.request();
            return;
        }
    };
    if p.ui.borrow().page == QUOTA_PAGE && !c.enable_quota
        && (p.ui.borrow().base.enable_quota || !c.settings_advanced && p.ui.borrow().base.settings_advanced)
    {
        p.discard_quota();
        p.ui.borrow_mut().change_page(0);
    }
    if p.ui.borrow().page == MAIL_PAGE && !c.enable_mail
        && (p.ui.borrow().base.enable_mail || !c.settings_advanced && p.ui.borrow().base.settings_advanced)
    {
        p.discard_mail();
        p.ui.borrow_mut().change_page(0);
    }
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
    p.push_draft();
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
    fn reset_appearance_restores_the_theme_and_its_linked_colors() {
        let defaults = Config::default();
        let mut u = Ui::new(defaults.clone());
        u.set(ThemeKey, (crate::config::Theme::Paper as usize).to_string());
        u.set(Width, "500".into());
        assert_ne!(u.draft.bg_color, defaults.bg_color);
        u.reset_fields(false);
        assert_eq!(u.draft.theme, defaults.theme);
        assert!(!u.draft.has_custom_colors());
        assert_eq!(u.draft.width, 500);
        assert_eq!(u.dirty(), 1);
    }

    #[test]
    fn offscreen_edit_is_tabbable_but_not_clickable_until_revealed() {
        let mut u = Ui::new(Config::default());
        u.page = Width.row().page;
        u.scroll = 96.;
        let id = Hit::Field(Width);
        assert!(u.keyboard_targets().contains(&id));
        let before = u.edit_rect(Width);
        assert!(before.y < u.viewport().y);
        assert_ne!(u.hit(before.x.round() as i32 + 1, before.y.round() as i32 + 1, 1.), Some(id));
        u.reveal(Width);
        let after = u.edit_rect(Width);
        assert_eq!(u.hit(after.x.round() as i32 + 1, after.y.round() as i32 + 1, 1.), Some(id));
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
    fn external_font_and_hotkey_refresh_their_native_edits_without_losing_drafts() {
        for (key, value) in [(CjkFamily, "Yu Gothic UI"), (FavoriteHotkey, "Ctrl+F11"), (NeteaseCdpPort, "9223")] {
            let mut u = Ui::new(Config::default());
            let mut external = u.base.clone();
            u.editing = Some(key);
            assert!(key.assign(&mut external, value).is_ok());
            assert_eq!(u.merge_external(&external, Instant::now()), (true, Some((key, value.into()))));
            assert_eq!(key.value(&u.draft), value);
            u.set(key, String::new());
            assert_eq!(u.merge_external(&Config::default(), Instant::now()).1, None);
            assert!(u.value(key).is_empty());
        }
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

    #[test]
    fn lazy_edits_allocate_controls_and_font_only_on_first_use_and_preserve_ids_styles_and_dpi() -> Result<()> {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;

        unsafe {
            let instance = HINSTANCE::from(GetModuleHandleW(None)?);
            let owner = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                None,
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                instance,
                None,
            )?;
            let edits = Edits::new(owner, instance);
            assert_eq!(edits.created_count(), 0);
            assert!(!edits.has_font());
            assert!(FindWindowExW(owner, None, w!("EDIT"), None).is_err());

            edits.refresh_font(1.5)?;
            assert_eq!(edits.created_count(), 0);
            assert!(!edits.has_font());

            assert_eq!(edits.ensure_field(ThemeKey, 1.0)?, None);
            assert_eq!(edits.ensure_field(Autostart, 1.0)?, None);
            assert_eq!(edits.created_count(), 0);
            assert!(!edits.has_font());

            let width_spec = field_edit_spec(Width).expect("Width edit spec");
            let width = edits.ensure_field(Width, 1.0)?.expect("Width edit");
            assert_eq!(edits.created_count(), 1);
            assert!(edits.has_font());
            assert_eq!(GetWindowLongW(width, GWL_ID) as usize, width_spec.1);
            let width_style = GetWindowLongW(width, GWL_STYLE);
            assert_ne!(width_style & ES_AUTOHSCROLL, 0);
            assert_ne!(width_style & ES_NUMBER, 0);
            assert_eq!(width_style & ES_PASSWORD, 0);
            let f1 = HFONT(SendMessageW(width, WM_GETFONT, WPARAM(0), LPARAM(0)).0 as *mut _);
            assert!(!f1.is_invalid());
            assert_eq!(edits.ensure_field(Width, 1.0)?, Some(width));
            assert_eq!(edits.field(CjkFamily), None);
            assert_eq!(edits.quota_secret(), None);
            assert_eq!(edits.mail_text(), None);
            assert_eq!(edits.mail_secret(), None);

            let cjk_spec = field_edit_spec(CjkFamily).expect("CjkFamily edit spec");
            let cjk = edits.ensure_field(CjkFamily, 1.0)?.expect("CjkFamily edit");
            assert_eq!(edits.created_count(), 2);
            assert_eq!(GetWindowLongW(cjk, GWL_ID) as usize, cjk_spec.1);
            let cjk_style = GetWindowLongW(cjk, GWL_STYLE);
            assert_ne!(cjk_style & ES_AUTOHSCROLL, 0);
            assert_eq!(cjk_style & ES_NUMBER, 0);
            assert_eq!(cjk_style & ES_PASSWORD, 0);
            assert_eq!(HFONT(SendMessageW(cjk, WM_GETFONT, WPARAM(0), LPARAM(0)).0 as *mut _), f1);
            assert_eq!(edits.quota_secret(), None);
            assert_eq!(edits.mail_text(), None);
            assert_eq!(edits.mail_secret(), None);

            let quota = edits.ensure_quota_secret(1.0)?;
            assert_eq!(edits.created_count(), 3);
            assert_eq!(GetWindowLongW(quota, GWL_ID), 301);
            assert_ne!(GetWindowLongW(quota, GWL_STYLE) & ES_PASSWORD, 0);
            assert_eq!(edits.mail_text(), None);
            assert_eq!(edits.mail_secret(), None);

            let mail_plain = edits.ensure_mail_text(1.0)?;
            assert_eq!(edits.created_count(), 4);
            assert_eq!(GetWindowLongW(mail_plain, GWL_ID), 302);
            assert_eq!(GetWindowLongW(mail_plain, GWL_STYLE) & ES_PASSWORD, 0);
            assert_eq!(edits.mail_secret(), None);

            let mail_pw = edits.ensure_mail_secret(1.0)?;
            assert_eq!(edits.created_count(), 5);
            assert_eq!(GetWindowLongW(mail_pw, GWL_ID), 303);
            assert_ne!(GetWindowLongW(mail_pw, GWL_STYLE) & ES_PASSWORD, 0);

            edits.refresh_font(1.5)?;
            assert_eq!(edits.created_count(), 5);
            let f2 = HFONT(SendMessageW(width, WM_GETFONT, WPARAM(0), LPARAM(0)).0 as *mut _);
            assert!(!f2.is_invalid());
            assert_ne!(f2, f1);
            for h in [width, cjk, quota, mail_plain, mail_pw] {
                assert_eq!(HFONT(SendMessageW(h, WM_GETFONT, WPARAM(0), LPARAM(0)).0 as *mut _), f2);
            }
            let mut logfont = LOGFONTW::default();
            let size = std::mem::size_of::<LOGFONTW>() as i32;
            assert_eq!(GetObjectW(f2, size, Some(std::ptr::addr_of_mut!(logfont).cast())), size);
            assert_eq!(logfont.lfHeight, font_height(1.5));

            let family = edits.ensure_field(Family, 1.5)?.expect("Family edit");
            assert_eq!(edits.created_count(), 6);
            assert_eq!(HFONT(SendMessageW(family, WM_GETFONT, WPARAM(0), LPARAM(0)).0 as *mut _), f2);

            DestroyWindow(owner)?;
            drop(edits);
        }
        Ok(())
    }

    #[test]
    fn lazy_edits_handle_creation_failure_without_caching_null_or_font() -> Result<()> {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;

        unsafe {
            let instance = HINSTANCE::from(GetModuleHandleW(None)?);
            let owner = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                None,
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                instance,
                None,
            )?;
            DestroyWindow(owner)?;
            let edits = Edits::new(owner, instance);
            assert!(edits.ensure_field(Width, 1.0).is_err());
            assert!(edits.ensure_quota_secret(1.0).is_err());
            assert!(edits.ensure_mail_text(1.0).is_err());
            assert!(edits.ensure_mail_secret(1.0).is_err());
            assert_eq!(edits.created_count(), 0);
            assert!(!edits.has_font());
            assert_eq!(edits.field(Width), None);
            assert_eq!(edits.quota_secret(), None);
            assert_eq!(edits.mail_text(), None);
            assert_eq!(edits.mail_secret(), None);
            edits.refresh_font(1.0)?;
            assert!(!edits.has_font());
        }
        Ok(())
    }

    #[test]
    fn secret_edit_guard_ignores_uncreated_handles_and_plain_mail_edit() {
        let q = HWND(std::ptr::dangling_mut());
        let plain = HWND(2 as *mut _);
        let secret = HWND(3 as *mut _);
        assert!(!is_secret_edit(None, None, None, None));
        assert!(!is_secret_edit(None, None, Some(plain), None));
        assert!(!is_secret_edit(None, None, Some(plain), Some(secret)));
        assert!(!is_secret_edit(Some(q), None, None, None));
        assert!(is_secret_edit(Some(q), Some(q), None, None));
        assert!(is_secret_edit(None, None, Some(secret), Some(secret)));
    }

    #[test]
    fn clip_edit_to_viewport_bounds_partial_and_offscreen_editors() {
        let view = crate::render::RectF { left: 177., top: 44., right: 640., bottom: 364. };
        let dib = SIZE { cx: 640, cy: 420 };
        let edit = RECT { left: 0, top: 0, right: 120, bottom: 20 };

        let top_clip = clip_edit_to_viewport(POINT { x: 200, y: 36 }, edit, view, dib).unwrap();
        assert_eq!((top_clip.left, top_clip.top, top_clip.right, top_clip.bottom), (200, 44, 320, 56));

        let bottom_clip = clip_edit_to_viewport(POINT { x: 560, y: 356 }, edit, view, dib).unwrap();
        assert_eq!((bottom_clip.left, bottom_clip.top, bottom_clip.right, bottom_clip.bottom), (560, 356, 640, 364));

        assert!(clip_edit_to_viewport(POINT { x: 200, y: 20 }, edit, view, dib).is_none());
        assert!(clip_edit_to_viewport(POINT { x: 200, y: 364 }, edit, view, dib).is_none());
        assert!(clip_edit_to_viewport(POINT { x: 50, y: 100 }, edit, view, dib).is_none());
    }
}
