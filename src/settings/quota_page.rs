//! Four source toggles and the DPAPI-protected DeepSeek API key input.
use super::*;
use crate::quota::{local_status, Sensitive, Settings, AGY, CLAUDE, CODEX, DEEPSEEK};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Action {
    Enable(usize), Input, Clear, Save,
}

impl Action {
    pub(super) fn footer(self) -> bool { self == Self::Save }
}

#[derive(Default)]
pub(super) struct Form {
    pub(super) data: Settings,
    pub(super) editing: bool,
    pub(super) notice: &'static str,
    statuses: [&'static str; 3],
    load_error: Option<&'static str>,
    typed: Option<Sensitive<u16>>,
}

impl Form {
    fn from_loaded(
        loaded: std::result::Result<Settings, &'static str>,
        statuses: [&'static str; 3],
    ) -> Self {
        match loaded {
            Ok(data) => Self {
                data,
                notice: "保存后手动刷新 · DeepSeek 冷却 5 秒，其余 5 分钟",
                statuses,
                ..Self::default()
            },
            Err(notice) => Self { notice, statuses, load_error: Some(notice), ..Self::default() },
        }
    }

    fn load() -> Self {
        Self::from_loaded(
            Settings::load(),
            [local_status(CODEX), local_status(CLAUDE), local_status(AGY)],
        )
    }

    pub(super) fn source_hint(&self, i: usize) -> &'static str {
        if i == DEEPSEEK { "仅查询 api.deepseek.com 官方余额" } else { self.statuses[i] }
    }

    pub(super) fn secret_hint(&self) -> &'static str {
        if self.typed.is_some() { "新密钥待保存" }
        else if self.data.has_key() { "已加密保存（留空不变）" }
        else { "输入 DeepSeek API Key" }
    }

    fn stage_typed(&mut self) -> std::result::Result<(), &'static str> {
        if let Some(text) = &self.typed {
            if !text.0.iter().all(|&n| (33..=126).contains(&n)) { return Err("密钥格式不正确"); }
            let bytes = Sensitive(text.0.iter().map(|&n| n as u8).collect());
            self.data.bind_key(&bytes.0)?;
        }
        Ok(())
    }

    fn save(&mut self) -> std::result::Result<(), &'static str> {
        if let Some(err) = self.load_error {
            return Err(err);
        }
        self.stage_typed()?;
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
        let leaving_mail = u.page == MAIL_PAGE;
        u.change_page(i);
        if i == QUOTA_PAGE { u.quota = Form::load(); }
        else if i == MAIL_PAGE { u.mail = mail_page::Form::load(); }
        drop(u);
        if leaving_mail {
            self.clear_mail_edits();
        }
        self.request();
    }

    pub(super) fn quota_edit(&self) -> Option<HWND> {
        self.ui.borrow().quota.editing.then(|| self.edits.quota_secret()).flatten()
    }

    unsafe fn reset_quota_edit(&self, edit: HWND) {
        if edit.is_invalid() { return; }
        self.programmatic.set(true);
        let _ = SetWindowTextW(edit, w!(""));
        let _ = ShowWindow(edit, SW_HIDE);
        self.programmatic.set(false);
    }

    pub(super) unsafe fn discard_quota(&self) {
        let edit = self.edits.quota_secret();
        self.ui.borrow_mut().quota = Form::default();
        if let Some(edit) = edit { self.reset_quota_edit(edit); }
    }

    pub(super) unsafe fn finish_quota_edit(&self, edit: HWND) {
        if !std::mem::take(&mut self.ui.borrow_mut().quota.editing) { return; }
        if self.edits.quota_secret() != Some(edit) { return; }
        let mut text = Sensitive(vec![0u16; GetWindowTextLengthW(edit).max(0) as usize + 1]);
        let len = GetWindowTextW(edit, &mut text.0);
        text.0.truncate(len.max(0) as usize);
        self.reset_quota_edit(edit);
        if !text.0.is_empty() { self.ui.borrow_mut().quota.typed = Some(text); }
    }

    pub(super) unsafe fn quota_action(&self, action: Action) {
        use Action::*;
        let mut u = self.ui.borrow_mut();
        if u.page != QUOTA_PAGE { return; }
        match action {
            Enable(i) => u.quota.data.enabled[i] ^= true,
            Input => {
                if u.fade.is_some() { return; }
                let Some(rect) = u.reveal_quota(Input) else { return };
                drop(u);
                let edit = match self.edits.ensure_quota_secret(self.scale.get()) {
                    Ok(edit) => edit,
                    Err(e) => {
                        crate::warn("quota input", Err(e));
                        return;
                    }
                };
                {
                    let mut u = self.ui.borrow_mut();
                    if u.page != QUOTA_PAGE || u.fade.is_some() { return; }
                    u.quota.editing = true;
                }
                if let Err(e) = self.place_edit(edit, String::new(), rect) {
                    self.ui.borrow_mut().quota.editing = false;
                    self.reset_quota_edit(edit);
                    crate::warn("quota input", Err(e));
                }
            }
            Clear => {
                u.quota.typed = None;
                u.quota.notice = match u.quota.data.bind_key(&[]) {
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

    #[test]
    fn an_unreadable_profile_cannot_be_overwritten_from_the_empty_form() {
        let mut form = Form::from_loaded(Err("额度配置损坏"), [""; 3]);
        form.data.enabled[DEEPSEEK] = true;
        form.typed = Some(Sensitive("replacement".encode_utf16().collect()));

        assert_eq!(form.save(), Err("额度配置损坏"));
        assert!(form.typed.is_some());
        assert!(!form.data.has_key());
    }

    #[test]
    fn cached_local_statuses_and_deepseek_key_hints_stay_consistent() {
        let mut form = Form::from_loaded(
            Ok(Settings::default()),
            ["已检测到登录文件", "未检测到 Claude 登录", "运行中"],
        );
        assert_eq!(form.source_hint(CODEX), "已检测到登录文件");
        assert_eq!(form.source_hint(CLAUDE), "未检测到 Claude 登录");
        assert_eq!(form.source_hint(AGY), "运行中");
        assert_eq!(form.source_hint(DEEPSEEK), "仅查询 api.deepseek.com 官方余额");
        assert_eq!(form.secret_hint(), "输入 DeepSeek API Key");

        form.typed = Some(Sensitive("bad key".encode_utf16().collect()));
        assert_eq!(form.stage_typed(), Err("密钥格式不正确"));
        assert!(!form.data.has_key());

        form.typed = Some(Sensitive("fixture-key".encode_utf16().collect()));
        assert_eq!(form.secret_hint(), "新密钥待保存");
        assert_eq!(form.stage_typed(), Ok(()));
        form.typed = None;
        assert!(form.data.has_key());
        assert_eq!(form.secret_hint(), "已加密保存（留空不变）");

        assert_eq!(form.data.bind_key(&[]), Ok(()));
        assert!(!form.data.has_key());
        assert_eq!(form.secret_hint(), "输入 DeepSeek API Key");

        let err_form = Form::from_loaded(Err("额度配置损坏"), ["未检测到登录文件", "未检测到 Claude 登录", "未运行"]);
        assert_eq!(err_form.notice, "额度配置损坏");
        assert_eq!(err_form.source_hint(AGY), "未运行");
    }
}
