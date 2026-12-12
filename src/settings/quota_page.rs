//! Page 7 is a separate, explicitly saved quota.ini draft, never a config.ini preview.
use super::*;
use crate::quota::{self, EditableProvider, LocalDetectResult, PendingKey, Sensitive};
use std::sync::{atomic::{AtomicUsize, Ordering}, mpsc};

pub(super) const READY: u32 = WM_APP + 41;
pub(super) use crate::quota::PRESETS as CHANNELS;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Field {
    Endpoint, Header, Secret, Name, Remaining, Total, Used, Unit, Reset,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Action {
    Tab(usize), Enable, Read, Input(Field), Method, Clear, Ini, Save,
}

impl Action {
    pub(super) fn footer(self) -> bool {
        matches!(self, Self::Ini | Self::Save)
    }
}

#[derive(Default)]
pub(super) struct Form {
    pub(super) index: usize,
    pub(super) data: EditableProvider,
    pub(super) editing: Option<Field>,
    pub(super) notice: &'static str,
    typed: Option<Sensitive<u16>>,
    imported: Option<PendingKey>,
    inbox: Option<(usize, mpsc::Receiver<LocalDetectResult>)>,
}

impl Form {
    fn load(index: usize) -> Self {
        let mut form = Self { index, ..Self::default() };
        match quota::load_editable_providers() {
            Ok(providers) => {
                if let Some(data) = providers.into_iter().nth(index) {
                    form.data = data;
                    form.notice = "仅保存当前渠道，切换前请先保存。";
                } else {
                    form.notice = "未找到渠道，请检查 quota.ini";
                }
            }
            Err(message) => form.notice = message,
        }
        form
    }

    pub(super) fn loading(&self) -> bool {
        self.inbox.is_some()
    }

    fn cancel_read(&mut self) {
        if self.inbox.take().is_some() {
            self.notice = "已取消读取";
        }
    }

    fn read(&mut self, hwnd: HWND) {
        if self.loading() { return; }
        self.imported = None;
        // The message carries no pointers or text. Closing/reopening a page drops
        // its receiver; the monotonic ID also guards against HWND reuse.
        static SEQUENCE: AtomicUsize = AtomicUsize::new(1);
        let id = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let owner = hwnd.0 as isize;
        let kind = self.data.kind.clone();
        let (tx, rx) = mpsc::channel();
        let job = std::thread::Builder::new().name("quota-local".into()).spawn(move || {
            if tx.send(quota::detect_local_provider(&kind)).is_ok() {
                unsafe { let _ = PostMessageW(HWND(owner as _), READY, WPARAM(id), LPARAM(0)); }
            }
        });
        if job.is_ok() {
            self.inbox = Some((id, rx));
            self.notice = "正在读取本地配置…";
        } else {
            self.notice = "无法启动本地读取，请手动填写";
        }
    }

    pub(super) fn receive(&mut self, id: usize) {
        let Some((token, rx)) = &self.inbox else { return };
        if *token != id { return; }
        let Ok(found) = rx.try_recv() else { return };
        self.inbox = None;
        self.notice = found.message;
        let Some(src) = found.provider.filter(|p| p.kind == self.data.kind) else { return };
        self.typed = None;
        self.imported = found.key;
        if self.data.kind == "custom" {
            self.data = src;
        } else {
            self.data.endpoint = src.endpoint;
            self.data.exact_endpoint = src.exact_endpoint;
            self.data.header = src.header;
            self.data.method = src.method;
        }
    }

    // Never send password content to the DirectWrite mask cache or to an ordinary EDIT.
    pub(super) fn text(&self, field: Field) -> &str {
        use Field::*;
        let p = &self.data;
        match field {
            Endpoint => &p.endpoint,
            Header => &p.header,
            Name => &p.name,
            Remaining => &p.remaining_path,
            Total => &p.total_path,
            Used => &p.used_path,
            Unit => &p.unit,
            Reset => &p.reset_path,
            Secret if self.typed.is_some() => "已输入新密钥（待保存）",
            Secret if self.imported.is_some() => "已读取密钥（待确认）",
            Secret if p.has_secret => "已加密保存（留空保持不变）",
            Secret => "输入 API 密钥",
        }
    }

    fn update(&mut self, field: Field, text: Sensitive<u16>) {
        use Field::*;
        if field == Secret {
            if !text.0.is_empty() {
                self.typed = Some(text);
                self.imported = None;
                self.notice = "密钥待保存，切换渠道前请保存。";
            }
            return;
        }
        let value = String::from_utf16_lossy(&text.0);
        if self.text(field) == value { return; }
        if matches!(field, Endpoint | Header) {
            self.unbind();
        }
        let p = &mut self.data;
        match field {
            Endpoint => p.endpoint = value,
            Header => p.header = value,
            Name => p.name = value,
            Remaining => p.remaining_path = value,
            Total => p.total_path = value,
            Used => p.used_path = value,
            Unit => p.unit = value,
            Reset => p.reset_path = value,
            Secret => return,
        }
    }

    fn unbind(&mut self) {
        if self.typed.is_some() || self.imported.is_some() || self.data.has_secret {
            self.typed = None;
            self.imported = None;
            self.notice = "目标已变更，请重填或清除密钥";
        }
    }

    fn clear(&mut self) {
        self.typed = None;
        self.imported = None;
        self.data.has_secret = false;
        self.notice = "已清除密钥";
    }

    fn save(&mut self, refresh: bool) -> bool {
        let key = match self.typed.take() {
            Some(text) => match String::from_utf16(&text.0) {
                Ok(value) => value,
                Err(_) => {
                    self.notice = "密钥格式不正确，请重新输入";
                    return false;
                }
            },
            None => String::new(),
        };
        match quota::save_editable_provider(&self.data, key, self.imported.take()) {
            Ok(saved) => {
                self.data = saved;
                self.notice = if refresh { "已保存并请求刷新额度" } else { "已保存，启用额度并应用后可刷新" };
                true
            }
            Err(msg) => {
                self.notice = msg;
                false
            }
        }
    }
}

impl Page {
    pub(super) unsafe fn navigate(&self, i: usize) {
        self.blur();
        let mut u = self.ui.borrow_mut();
        if !u.page_visible(i) || i == u.page { return; }
        u.change_page(i);
        if i == QUOTA_PAGE {
            u.quota = Form::load(0);
        }
        drop(u);
        self.request();
    }

    pub(super) fn quota_edit(&self) -> Option<HWND> {
        self.ui.borrow().quota.editing.map(|f| self.quota_edits[usize::from(f == Field::Secret)])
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
        if let Some(edit) = edit {
            self.reset_quota_edit(edit);
        }
    }

    pub(super) unsafe fn finish_quota_edit(&self, edit: HWND) {
        let Some(field) = self.ui.borrow_mut().quota.editing.take() else { return };
        let mut text = Sensitive(vec![0u16; GetWindowTextLengthW(edit).max(0) as usize + 1]);
        let len = GetWindowTextW(edit, &mut text.0);
        text.0.truncate(len.max(0) as usize);
        self.reset_quota_edit(edit);
        self.ui.borrow_mut().quota.update(field, text);
    }

    unsafe fn show_quota_edit(&self, field: Field) -> Result<()> {
        let (value, rect) = {
            let mut u = self.ui.borrow_mut();
            let Some(rect) = u.reveal_quota(Action::Input(field)) else { return Ok(()) };
            u.quota.editing = Some(field);
            let value = if field == Field::Secret { String::new() } else { u.quota.text(field).to_owned() };
            (value, rect)
        };
        let edit = self.quota_edits[usize::from(field == Field::Secret)];
        if let Err(err) = self.place_edit(edit, value, rect) {
            self.ui.borrow_mut().quota.editing = None;
            self.reset_quota_edit(edit);
            return Err(err);
        }
        Ok(())
    }

    unsafe fn confirm_quota(&self, message: &str) -> bool {
        MessageBoxW(self.hwnd, &HSTRING::from(message), w!("Cattleya · 额度配置"),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION) == IDYES
    }

    pub(super) unsafe fn quota_action(&self, action: Action) {
        use Action::*;
        let mut u = self.ui.borrow_mut();
        if u.page != QUOTA_PAGE { return; }
        if let Tab(i) = action {
            if i < CHANNELS.len() && i != u.quota.index {
                u.quota = Form::load(i);
                u.scroll = 0.;
                u.scroll_goal = 0.;
                u.springs.remove(&Motion::Scroll);
            }
            u.focus = Some(Hit::Quota(action));
            return;
        }
        if action == Ini {
            u.quota.cancel_read();
            drop(u);
            crate::open_quota_config();
            return;
        }
        if u.quota.data.kind.is_empty() { return; }
        if action == Read {
            u.quota.read(self.hwnd);
            return;
        }
        if u.quota.loading() && action == Save { return; }
        u.quota.cancel_read();
        match action {
            Enable => u.quota.data.enabled = !u.quota.data.enabled,
            Method => {
                u.quota.unbind();
                u.quota.data.method = if u.quota.data.method.eq_ignore_ascii_case("POST") {
                    "GET"
                } else {
                    "POST"
                }.into();
            }
            Input(field) => {
                drop(u);
                crate::warn("quota field", self.show_quota_edit(field));
            }
            Clear => {
                // Clear the selected section even if a manual INI edit has not yet
                // been migrated to the vault. Never refresh as a side effect.
                let kind = u.quota.data.kind.clone();
                let label = CHANNELS[u.quota.index].1;
                drop(u);
                if !self.confirm_quota(&format!("立即清除 {label} 当前和已保存的密钥？")) { return; }
                u = self.ui.borrow_mut();
                if u.quota.data.kind != kind { return; }
                if let Err(msg) = quota::clear_provider_secret(&kind) {
                    u.quota.notice = msg;
                    return;
                }
                u.quota.clear();
                drop(u);
                crate::reload_quota_after_edit(false);
            }
            Save => {
                if u.quota.imported.is_some() {
                    let target = u.quota.data.destination();
                    let label = CHANNELS[u.quota.index].1;
                    let prompt = format!("{label} · {}\n\n确认将读取的开发者密钥绑定到以下地址？\n{target}\n\n仅在信任此地址时继续。", u.quota.notice);
                    drop(u);
                    if !self.confirm_quota(&prompt) { return; }
                    u = self.ui.borrow_mut();
                    if u.quota.imported.is_none() || u.quota.data.destination() != target { return; }
                }
                let refresh = u.quota_actions_enabled();
                if u.quota.save(refresh) {
                    drop(u);
                    crate::reload_quota_after_edit(refresh);
                }
            }
            Tab(_) | Read | Ini => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(s: &str) -> Sensitive<u16> {
        Sensitive(s.encode_utf16().collect())
    }

    #[test]
    fn native_password_control_is_separate_and_masked() -> Result<()> {
        unsafe {
            let instance = HINSTANCE::from(GetModuleHandleW(None)?);
            let owner = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP,
                0, 0, 1, 1, None, None, instance, None)?;
            let [plain, secret] = super::super::input::create_quota_edits(owner, instance)?;
            let style = |h| GetWindowLongW(h, GWL_STYLE) & ES_PASSWORD as i32;
            assert_eq!(style(plain), 0);
            assert_ne!(style(secret), 0);
            SetWindowTextW(secret, w!("fixture"))?;
            assert_eq!(GetWindowTextLengthW(plain), 0);
            SetWindowTextW(secret, w!(""))?;
            assert_eq!(GetWindowTextLengthW(secret), 0);
            DestroyWindow(owner)?;
        }
        Ok(())
    }

    #[test]
    fn password_is_presence_only_and_dropped_on_rebind_or_clear() {
        let mut f = Form::default();
        f.data.has_secret = true;
        f.update(Field::Secret, input(""));
        assert_eq!(f.text(Field::Secret), "已加密保存（留空保持不变）");
        f.update(Field::Secret, input("fixture-not-a-credential"));
        assert_eq!(f.text(Field::Secret), "已输入新密钥（待保存）");
        f.update(Field::Endpoint, input("https://other.invalid"));
        assert!(f.typed.is_none());
        f.clear();
        assert!(!f.data.has_secret);
        assert_eq!(f.text(Field::Secret), "输入 API 密钥");
    }

    #[test]
    fn detection_is_explicit_and_stale_messages_do_not_replace_the_draft() {
        let mut u = Ui::new(Config { enable_quota: true, ..Default::default() });
        u.change_page(QUOTA_PAGE);
        assert!(!u.quota.loading());
        u.quota.data.kind = "codex".into();
        u.quota.data.enabled = true;
        let (tx, rx) = mpsc::channel();
        u.quota.inbox = Some((20, rx));
        let data = EditableProvider {
            kind: "codex".into(), endpoint: "https://example.invalid".into(), ..Default::default()
        };
        assert!(tx.send(LocalDetectResult {
            provider: Some(data), key: None, message: "仅读取到地址",
        }).is_ok());
        u.quota.receive(19);
        assert!(u.quota.loading() && u.quota.data.endpoint.is_empty());
        u.quota.receive(20);
        assert!(!u.quota.loading() && u.quota.data.enabled);
        assert_eq!(u.quota.data.endpoint, "https://example.invalid");
        assert_eq!(u.quota.notice, "仅读取到地址");
        u.quota.update(Field::Secret, input("fixture"));
        u.change_page(2);
        u.change_page(QUOTA_PAGE);
        assert!(u.quota.typed.is_none() && !u.quota.loading());
        assert!(u.quota.data.endpoint.is_empty());
    }

    #[test]
    fn closing_page_cancels_only_its_receiver_and_does_not_enable_advanced() {
        let mut u = Ui::new(Config { enable_quota: true, settings_advanced: false, ..Default::default() });
        u.change_page(QUOTA_PAGE);
        let (tx, rx) = mpsc::channel();
        u.quota.inbox = Some((1, rx));
        u.reset_to_saved();
        assert_eq!(u.page, 0);
        assert!(!u.draft.settings_advanced);
        assert!(tx.send(LocalDetectResult {
            provider: None, key: None, message: "未检测到本地配置",
        }).is_err());
        u.change_page(QUOTA_PAGE);
        u.quota.receive(1);
        assert!(u.quota.notice.is_empty());
    }
}
