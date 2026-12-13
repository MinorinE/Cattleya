//! Four source toggles. A native client is selected explicitly, never via PATH.
use super::*;
use crate::quota::{self, Sensitive, Settings, AGY, CODEX, DEEPSEEK};
use windows::{core::PWSTR, Win32::UI::Controls::Dialogs::*};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Action {
    Enable(usize), Choose(usize), Input, Clear, Save,
}

impl Action {
    pub(super) fn footer(self) -> bool { self == Self::Save }
}

#[derive(Default)]
pub(super) struct Form {
    pub(super) data: Settings,
    pub(super) editing: bool,
    pub(super) notice: &'static str,
    typed: Option<Sensitive<u16>>,
}

impl Form {
    fn load() -> Self {
        match Settings::load() {
            Ok(data) => Self { data, notice: "保存后请手动刷新 · 冷却 5 分钟", ..Self::default() },
            Err(notice) => Self { notice, ..Self::default() },
        }
    }

    pub(super) fn secret_hint(&self) -> &'static str {
        if self.typed.is_some() { "新密钥待保存" }
        else if self.data.has(DEEPSEEK) { "已加密保存（留空不变）" }
        else { "输入 DeepSeek API Key" }
    }

    fn save(&mut self) -> std::result::Result<(), &'static str> {
        if let Some(text) = &self.typed {
            if !text.0.iter().all(|&n| (33..=126).contains(&n)) { return Err("密钥格式不正确"); }
            let bytes = Sensitive(text.0.iter().map(|&n| n as u8).collect());
            self.data.bind(DEEPSEEK, &bytes.0)?;
        }
        self.data.save()?;
        self.typed = None;
        self.notice = "已保存 · 请在冷却结束后刷新";
        Ok(())
    }
}

impl Page {
    pub(super) unsafe fn navigate(&self, i: usize) {
        self.blur();
        let mut u = self.ui.borrow_mut();
        if !u.page_visible(i) || i == u.page { return; }
        u.change_page(i);
        if i == QUOTA_PAGE { u.quota = Form::load(); }
        drop(u);
        self.request();
    }

    pub(super) fn quota_edit(&self) -> Option<HWND> {
        self.ui.borrow().quota.editing.then_some(self.quota_secret)
    }

    unsafe fn reset_quota_edit(&self, edit: HWND) {
        self.programmatic.set(true);
        let _ = SetWindowTextW(edit, w!(""));
        let _ = ShowWindow(edit, SW_HIDE);
        self.programmatic.set(false);
    }

    pub(super) unsafe fn discard_quota(&self) {
        let edit = self.quota_edit();
        self.ui.borrow_mut().quota = Form::default();
        if let Some(edit) = edit { self.reset_quota_edit(edit); }
    }

    pub(super) unsafe fn finish_quota_edit(&self, edit: HWND) {
        if !std::mem::take(&mut self.ui.borrow_mut().quota.editing) { return; }
        let mut text = Sensitive(vec![0u16; GetWindowTextLengthW(edit).max(0) as usize + 1]);
        let len = GetWindowTextW(edit, &mut text.0);
        text.0.truncate(len.max(0) as usize);
        self.reset_quota_edit(edit);
        if !text.0.is_empty() { self.ui.borrow_mut().quota.typed = Some(text); }
    }

    unsafe fn choose_cli(&self, i: usize) {
        let mut buf = [0u16; 4096];
        let mut dialog = OPENFILENAMEW {
            lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: self.hwnd,
            lpstrFilter: if i == CODEX { w!("Codex\0codex.exe\0") } else { w!("Antigravity\0agy.exe\0") },
            lpstrTitle: w!("仅选择你信任的官方客户端 · 刷新时将启动此程序"),
            lpstrFile: PWSTR(buf.as_mut_ptr()),
            nMaxFile: buf.len() as u32,
            Flags: OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR | OFN_DONTADDTORECENT | OFN_PATHMUSTEXIST,
            ..Default::default()
        };
        if !GetOpenFileNameW(&mut dialog).as_bool() { return; }
        let Some(n) = buf.iter().position(|v| *v == 0) else { return };
        let Ok(path) = String::from_utf16(&buf[..n]) else { return };
        let mut u = self.ui.borrow_mut();
        if u.page != QUOTA_PAGE { return; }
        if !quota::native_path(i, std::path::Path::new(&path)) {
            u.quota.notice = if i == AGY { "请选择本机 agy.exe" } else { "请选择本机 codex.exe" };
            return;
        }
        u.quota.notice = match u.quota.data.bind(i, path.as_bytes()) {
            Ok(()) => "已选择客户端，请保存",
            Err(msg) => msg,
        };
    }

    pub(super) unsafe fn quota_action(&self, action: Action) {
        use Action::*;
        let mut u = self.ui.borrow_mut();
        if u.page != QUOTA_PAGE { return; }
        match action {
            Enable(i) => u.quota.data.enabled[i] = !u.quota.data.enabled[i],
            Choose(i) => {
                drop(u);
                self.choose_cli(i);
            }
            Input => {
                let Some(rect) = u.reveal_quota(Input) else { return };
                u.quota.editing = true;
                drop(u);
                if let Err(e) = self.place_edit(self.quota_secret, String::new(), rect) {
                    self.ui.borrow_mut().quota.editing = false;
                    self.reset_quota_edit(self.quota_secret);
                    crate::warn("quota input", Err(e));
                }
            }
            Clear => {
                u.quota.typed = None;
                u.quota.notice = match u.quota.data.bind(DEEPSEEK, &[]) {
                    Ok(()) => "保存后清除 DeepSeek 密钥",
                    Err(msg) => msg,
                };
            }
            Save => match u.quota.save() {
                Ok(()) => {
                    drop(u);
                    crate::reload_quota_after_edit();
                }
                Err(msg) => u.quota.notice = msg,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_password_never_enters_labels_and_navigation_discards_the_draft() -> Result<()> {
        unsafe {
            let instance = HINSTANCE::from(GetModuleHandleW(None)?);
            let owner = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP,
                0, 0, 1, 1, None, None, instance, None)?;
            let secret = super::super::input::create_quota_secret(owner, instance)?;
            assert_ne!(GetWindowLongW(secret, GWL_STYLE) & ES_PASSWORD as i32, 0);
            SetWindowTextW(secret, w!("fixture"))?;
            SetWindowTextW(secret, w!(""))?;
            assert_eq!(GetWindowTextLengthW(secret), 0);
            DestroyWindow(owner)?;
        }
        let mut u = Ui::new(Config { enable_quota: true, ..Default::default() });
        u.change_page(QUOTA_PAGE);
        u.quota.typed = Some(Sensitive("fixture".encode_utf16().collect()));
        assert_eq!(u.quota.secret_hint(), "新密钥待保存");
        u.change_page(0);
        assert!(u.quota.typed.is_none());
        Ok(())
    }
}
