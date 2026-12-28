//! Multi-account mail settings, DPAPI-sealed credential drafts, and Outlook OAuth actions.
use super::*;
use crate::mail::{self, Account, Checked, Profile, Provider};
use crate::quota::Sensitive;

pub(super) const MAX_ACCOUNTS: usize = 8;
pub(super) const PROVIDERS: [(Provider, &str); 4] = [
    (Provider::Qq, "QQ / Foxmail"),
    (Provider::Gmail, "Gmail"),
    (Provider::Outlook, "Outlook 个人"),
    (Provider::Custom, "自定义 IMAP"),
];

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Field {
    Address,
    Host,
    Port,
    Webmail,
    ClientId,
    Secret,
}

impl Field {
    pub(super) fn is_secret(self) -> bool {
        self == Self::Secret
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Action {
    New,
    Select(usize),
    ChooseProvider(usize),
    Input(Field),
    ClearSecret,
    Authorize,
    CancelAuth,
    ToggleLive,
    Delete,
    Save,
}

impl Action {
    pub(super) fn footer(self) -> bool {
        matches!(self, Self::Delete | Self::Save)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Tone {
    #[default]
    Info,
    Ok,
    Err,
}

pub(super) fn provider_short(provider: Provider) -> &'static str {
    match provider {
        Provider::Qq => "QQ / Foxmail",
        Provider::Gmail => "Gmail",
        Provider::Outlook => "Outlook",
        Provider::Custom => "自定义 IMAP",
    }
}

pub(super) fn account_auth_badge(account: &Account) -> &'static str {
    if !account.sealed.is_empty() {
        if account.provider == Provider::Outlook { "已授权" } else { "已保存凭据" }
    } else if account.provider == Provider::Outlook {
        "未授权"
    } else {
        "未配置凭据"
    }
}

#[derive(Clone)]
pub(super) struct Draft {
    pub(super) id: u64,
    pub(super) existing: bool,
    pub(super) provider: Provider,
    pub(super) address: String,
    pub(super) host: String,
    pub(super) port: String,
    pub(super) webmail: String,
    pub(super) client_id: String,
    pub(super) live: bool,
    pub(super) clear_secret: bool,
}

impl Default for Draft {
    fn default() -> Self {
        Self::new_for(Provider::Qq)
    }
}

impl Draft {
    pub(super) fn new_for(provider: Provider) -> Self {
        let acc = Account::new(provider);
        Self {
            id: acc.id,
            existing: false,
            provider,
            address: String::new(),
            host: acc.host,
            port: if provider == Provider::Custom && acc.port == 0 {
                "993".into()
            } else {
                acc.port.to_string()
            },
            webmail: acc.webmail,
            client_id: String::new(),
            live: false,
            clear_secret: false,
        }
    }

    pub(super) fn from_account(acc: &Account) -> Self {
        Self {
            id: acc.id,
            existing: true,
            provider: acc.provider,
            address: acc.address.clone(),
            host: acc.host.clone(),
            port: if acc.provider == Provider::Custom && acc.port == 0 {
                "993".into()
            } else {
                acc.port.to_string()
            },
            webmail: acc.webmail.clone(),
            client_id: acc.client_id.clone(),
            live: acc.live,
            clear_secret: false,
        }
    }

    pub(super) fn set_provider(&mut self, provider: Provider) {
        if self.provider == provider {
            return;
        }
        let template = Account::new(provider);
        self.provider = provider;
        self.host = template.host;
        self.port = if provider == Provider::Custom && template.port == 0 {
            "993".into()
        } else {
            template.port.to_string()
        };
        self.webmail = template.webmail;
        if provider != Provider::Outlook {
            self.client_id.clear();
        }
        self.clear_secret = false;
    }

    pub(super) fn field_text(&self, field: Field) -> &str {
        match field {
            Field::Address => &self.address,
            Field::Host => &self.host,
            Field::Port => &self.port,
            Field::Webmail => &self.webmail,
            Field::ClientId => &self.client_id,
            Field::Secret => "",
        }
    }

    pub(super) fn set_field_text(&mut self, field: Field, value: String) {
        match field {
            Field::Address => self.address = value,
            Field::Host => self.host = value,
            Field::Port => self.port = value,
            Field::Webmail => self.webmail = value,
            Field::ClientId => self.client_id = value,
            Field::Secret => (),
        }
    }

    fn parse_port(&self) -> Checked<u16> {
        let trimmed = self.port.trim();
        if self.provider == Provider::Custom {
            let port = trimmed.parse::<u16>().ok().filter(|&p| p != 0)
                .ok_or("IMAP 端口须为 1 至 65535 的整数")?;
            Ok(port)
        } else {
            Ok(trimmed.parse::<u16>().unwrap_or(0))
        }
    }

    fn to_account_unsealed(&self) -> Checked<Account> {
        let mut account = Account::new(self.provider);
        if self.id != 0 {
            account.id = self.id;
        }
        account.provider = self.provider;
        account.address = self.address.trim().to_owned();
        if self.provider == Provider::Custom {
            account.host = self.host.trim().to_owned();
            account.port = self.parse_port()?;
            account.webmail = self.webmail.trim().to_owned();
        }
        account.client_id = if self.provider == Provider::Outlook {
            self.client_id.trim().to_owned()
        } else {
            String::new()
        };
        account.live = self.live;
        account.sealed = Vec::new();
        Ok(account)
    }

    pub(super) fn matches_login(&self, saved: &Account) -> bool {
        self.to_account_unsealed().is_ok_and(|candidate| candidate.same_credentials(saved))
    }
}

pub(super) struct Form {
    pub(super) profile: Profile,
    pub(super) draft: Draft,
    pub(super) editing: Option<Field>,
    pub(super) notice: &'static str,
    pub(super) tone: Tone,
    pub(super) delete_armed: bool,
    load_error: Option<&'static str>,
    typed_secret: Option<Sensitive<u16>>,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            profile: Profile::default(),
            draft: Draft::new_for(Provider::Qq),
            editing: None,
            notice: "",
            tone: Tone::Info,
            delete_armed: false,
            load_error: None,
            typed_secret: None,
        }
    }
}

impl Form {
    fn from_loaded(loaded: Checked<Profile>) -> Self {
        match loaded {
            Ok(profile) => {
                let draft = profile.accounts.first()
                    .map(Draft::from_account)
                    .unwrap_or_else(|| Draft::new_for(Provider::Qq));
                let notice = if profile.accounts.is_empty() {
                    "最多添加 8 个账号 · 默认按需刷新，可按账号开启实时监听"
                } else {
                    "保存账号单独提交 · 切换地址/服务器/类型/Client ID 后需重新凭据"
                };
                Self {
                    profile,
                    draft,
                    notice,
                    tone: Tone::Info,
                    ..Self::default()
                }
            }
            Err(err) => Self {
                notice: err,
                tone: Tone::Err,
                load_error: Some(err),
                ..Self::default()
            },
        }
    }

    pub(super) fn load() -> Self {
        Self::from_loaded(Profile::load())
    }

    pub(super) fn has_load_error(&self) -> bool {
        self.load_error.is_some()
    }

    pub(super) fn saved_for_draft(&self) -> Option<&Account> {
        if !self.draft.existing {
            return None;
        }
        self.profile.accounts.iter().find(|a| a.id == self.draft.id)
    }

    pub(super) fn draft_keeps_sealed(&self) -> bool {
        !self.draft.clear_secret
            && self.saved_for_draft()
                .is_some_and(|s| !s.sealed.is_empty() && self.draft.matches_login(s))
    }

    pub(super) fn can_authorize(&self) -> bool {
        self.load_error.is_none()
            && self.draft.provider == Provider::Outlook
            && self.draft.existing
            && self.saved_for_draft().is_some_and(|s| self.draft.matches_login(s))
    }

    pub(super) fn can_clear_secret(&self) -> bool {
        self.typed_secret.is_some() || self.draft_keeps_sealed()
    }

    pub(super) fn secret_hint(&self) -> &'static str {
        if self.typed_secret.is_some() {
            "已输入新凭据（待保存）"
        } else if self.draft_keeps_sealed() {
            "已加密保存（留空不变）"
        } else if self.draft.clear_secret {
            if self.draft.provider == Provider::Outlook {
                "保存后将清除已保存授权"
            } else {
                "已清除，请重新输入凭据"
            }
        } else if self.saved_for_draft().is_some_and(|s| !s.sealed.is_empty()) {
            "登录信息已变更，请重新输入凭据"
        } else {
            match self.draft.provider {
                Provider::Qq => "输入 QQ / Foxmail 客户端授权码",
                Provider::Gmail => "输入 Google 应用专用密码",
                Provider::Custom => "输入 IMAP 密码或授权码",
                Provider::Outlook => "使用系统浏览器完成授权",
            }
        }
    }

    pub(super) fn auth_hint(&self, live_status: &'static str) -> &'static str {
        if !live_status.is_empty() {
            live_status
        } else if self.draft_keeps_sealed() {
            "已授权 · 令牌由 Windows 加密保存"
        } else if self.can_authorize() {
            "未授权 · 点击「浏览器授权」在系统浏览器登录个人微软账号"
        } else if self.draft.existing {
            "登录信息已修改，请先点击「保存账号」再发起浏览器授权"
        } else {
            "请先填写邮箱与 Client ID 并「保存账号」，再点击「浏览器授权」"
        }
    }

    fn set_notice(&mut self, tone: Tone, notice: &'static str) {
        self.tone = tone;
        self.notice = notice;
    }

    pub(super) fn start_new(&mut self) -> Checked<()> {
        if let Some(err) = self.load_error {
            self.set_notice(Tone::Err, err);
            return Err(err);
        }
        if self.profile.accounts.len() >= MAX_ACCOUNTS {
            let err = "最多保存 8 个邮箱账号";
            self.set_notice(Tone::Err, err);
            return Err(err);
        }
        self.typed_secret = None;
        self.delete_armed = false;
        self.draft = Draft::new_for(Provider::Qq);
        self.set_notice(Tone::Info, "新建账号 · 默认按需刷新，保存后立即生效");
        Ok(())
    }

    pub(super) fn select(&mut self, idx: usize) {
        let Some(acc) = self.profile.accounts.get(idx) else { return };
        self.typed_secret = None;
        self.delete_armed = false;
        self.draft = Draft::from_account(acc);
        self.set_notice(Tone::Info, "编辑账号 · 修改凭据留空则保留原密文");
    }

    pub(super) fn select_provider(&mut self, idx: usize) {
        let Some(&(provider, _)) = PROVIDERS.get(idx) else { return };
        if self.draft.provider == provider {
            return;
        }
        self.typed_secret = None;
        self.delete_armed = false;
        self.draft.set_provider(provider);
        self.set_notice(Tone::Info, "已切换邮箱类型 · 原凭据不会复用");
    }

    pub(super) fn clear_secret(&mut self) {
        self.typed_secret = None;
        self.delete_armed = false;
        if self.draft_keeps_sealed() {
            self.draft.clear_secret = true;
            if self.draft.provider == Provider::Outlook {
                self.set_notice(Tone::Info, "保存账号后将清除已保存的 Outlook 授权令牌");
            } else {
                self.set_notice(Tone::Info, "已标记清除 · 请输入新凭据后再保存账号");
            }
        } else {
            self.set_notice(Tone::Info, "已清除待保存的新凭据输入");
        }
    }

    pub(super) fn merge_loaded(&mut self, loaded: Checked<Profile>, auth_status: &'static str) {
        match loaded {
            Ok(fresh) => {
                self.load_error = None;
                if self.draft.existing && !fresh.accounts.iter().any(|a| a.id == self.draft.id) {
                    self.draft.existing = false;
                }
                self.profile = fresh;
                if !auth_status.is_empty() {
                    let tone = if auth_status.contains("失败") || auth_status.contains("错误")
                        || auth_status.contains("取消") || auth_status.contains("无效")
                    {
                        Tone::Err
                    } else if auth_status.contains("成功") || auth_status.contains("完成")
                        || auth_status.contains("已授权")
                    {
                        Tone::Ok
                    } else {
                        Tone::Info
                    };
                    self.set_notice(tone, auth_status);
                }
            }
            Err(err) => {
                self.load_error = Some(err);
                self.set_notice(Tone::Err, err);
            }
        }
    }

    fn encode_secret(text: &Sensitive<u16>) -> Checked<Sensitive<u8>> {
        if text.0.iter().any(|&u| u == 0 || u == b'\r' as u16 || u == b'\n' as u16) {
            return Err("凭据不能包含换行或空字符");
        }
        let decoded = char::decode_utf16(text.0.iter().copied())
            .collect::<std::result::Result<String, _>>()
            .map_err(|_| "凭据包含无效字符")?;
        let mut out = Sensitive(decoded.into_bytes());
        // Drop `decoded` promptly via zeroed conversion check; keep only Sensitive<u8>.
        if out.0.iter().any(|&b| b == 0 || b == b'\r' || b == b'\n') {
            out.0.clear();
            return Err("凭据不能包含换行或空字符");
        }
        Ok(out)
    }

    fn save_account_with(
        &mut self,
        load_latest: impl FnOnce() -> Checked<Profile>,
        persist: impl FnOnce(&Profile) -> Checked<()>,
    ) -> Checked<()> {
        if let Some(err) = self.load_error {
            self.set_notice(Tone::Err, err);
            return Err(err);
        }
        self.delete_armed = false;
        let mut candidate = match self.draft.to_account_unsealed() {
            Ok(account) => account,
            Err(err) => {
                self.set_notice(Tone::Err, err);
                return Err(err);
            }
        };
        if candidate.address.is_empty() {
            let err = "请输入邮箱地址";
            self.set_notice(Tone::Err, err);
            return Err(err);
        }
        if candidate.provider == Provider::Custom {
            if candidate.host.is_empty() {
                let err = "请输入自定义 IMAP 服务器地址";
                self.set_notice(Tone::Err, err);
                return Err(err);
            }
            if !candidate.webmail.is_empty() && !candidate.webmail.starts_with("https://") {
                let err = "网页邮箱 URL 必须以 https:// 开头";
                self.set_notice(Tone::Err, err);
                return Err(err);
            }
        }
        if candidate.provider == Provider::Outlook && candidate.client_id.is_empty() {
            let err = "请输入个人微软应用的 Client ID";
            self.set_notice(Tone::Err, err);
            return Err(err);
        }

        let mut latest = match load_latest() {
            Ok(profile) => profile,
            Err(err) => {
                self.load_error = Some(err);
                self.set_notice(Tone::Err, err);
                return Err(err);
            }
        };
        let pos = self.draft.existing
            .then(|| latest.accounts.iter().position(|a| a.id == candidate.id))
            .flatten();
        if pos.is_none() && latest.accounts.len() >= MAX_ACCOUNTS {
            let err = "最多保存 8 个邮箱账号";
            self.set_notice(Tone::Err, err);
            return Err(err);
        }

        let keep_sealed = !self.draft.clear_secret
            && pos.and_then(|i| latest.accounts.get(i))
                .is_some_and(|orig| !orig.sealed.is_empty() && candidate.same_credentials(orig));

        if candidate.provider == Provider::Outlook {
            if keep_sealed {
                if let Some(i) = pos {
                    candidate.sealed = latest.accounts[i].sealed.clone();
                }
            } else {
                candidate.sealed.clear();
            }
        } else if let Some(encoded) = self.typed_secret.as_ref().map(Self::encode_secret) {
            let raw = match encoded {
                Ok(raw) => raw,
                Err(err) => {
                    self.set_notice(Tone::Err, err);
                    return Err(err);
                }
            };
            let slice = if matches!(candidate.provider, Provider::Qq | Provider::Gmail) {
                raw.0.trim_ascii()
            } else {
                raw.0.as_slice()
            };
            if slice.is_empty() {
                let err = "请输入有效的授权码或应用专用密码";
                self.set_notice(Tone::Err, err);
                return Err(err);
            }
            if let Err(err) = candidate.set_secret(slice) {
                self.set_notice(Tone::Err, err);
                return Err(err);
            }
        } else if keep_sealed {
            if let Some(i) = pos {
                candidate.sealed = latest.accounts[i].sealed.clone();
            }
        } else {
            candidate.sealed.clear();
            let err = match candidate.provider {
                Provider::Qq => "请输入 QQ / Foxmail 客户端授权码",
                Provider::Gmail => "请输入 Google 应用专用密码",
                _ => "请输入 IMAP 密码或授权码",
            };
            self.set_notice(Tone::Err, err);
            return Err(err);
        }

        if let Err(err) = candidate.validate() {
            self.set_notice(Tone::Err, err);
            return Err(err);
        }

        if let Some(i) = pos {
            latest.accounts[i] = candidate.clone();
        } else {
            latest.accounts.push(candidate.clone());
        }
        if let Err(err) = persist(&latest) {
            self.set_notice(Tone::Err, err);
            return Err(err);
        }

        self.profile = latest;
        self.draft = Draft::from_account(&candidate);
        self.typed_secret = None;
        let msg = if candidate.provider == Provider::Outlook && candidate.sealed.is_empty() {
            "已保存 Client ID · 请点击「浏览器授权」完成登录"
        } else {
            "账号已保存"
        };
        self.set_notice(Tone::Ok, msg);
        Ok(())
    }

    fn delete_account_with(
        &mut self,
        load_latest: impl FnOnce() -> Checked<Profile>,
        persist: impl FnOnce(&Profile) -> Checked<()>,
    ) -> Checked<bool> {
        if let Some(err) = self.load_error {
            self.set_notice(Tone::Err, err);
            return Err(err);
        }
        if !self.draft.existing {
            return Ok(false);
        }
        if !self.delete_armed {
            self.delete_armed = true;
            self.set_notice(Tone::Info, "再次点击「确认删除」以移除该账号");
            return Ok(false);
        }
        self.delete_armed = false;
        let mut latest = match load_latest() {
            Ok(profile) => profile,
            Err(err) => {
                self.load_error = Some(err);
                self.set_notice(Tone::Err, err);
                return Err(err);
            }
        };
        let target_id = self.draft.id;
        latest.accounts.retain(|a| a.id != target_id);
        if let Err(err) = persist(&latest) {
            self.set_notice(Tone::Err, err);
            return Err(err);
        }
        self.typed_secret = None;
        self.draft = latest.accounts.first()
            .map(Draft::from_account)
            .unwrap_or_else(|| Draft::new_for(Provider::Qq));
        self.profile = latest;
        self.set_notice(Tone::Ok, "账号已删除");
        Ok(true)
    }
}

pub(crate) unsafe fn mail_updated() {
    if let Some(p) = page() {
        p.on_mail_updated();
    }
}

impl Page {
    pub(super) fn mail_edit(&self) -> Option<HWND> {
        let editing = self.ui.borrow().mail.editing?;
        if editing.is_secret() {
            self.edits.mail_secret()
        } else {
            self.edits.mail_text()
        }
    }

    unsafe fn reset_mail_edit(&self, edit: HWND) {
        if edit.is_invalid() { return; }
        self.programmatic.set(true);
        let _ = SetWindowTextW(edit, w!(""));
        let _ = ShowWindow(edit, SW_HIDE);
        self.programmatic.set(false);
    }

    pub(super) unsafe fn clear_mail_edits(&self) {
        self.ui.borrow_mut().mail.editing = None;
        if let Some(edit) = self.edits.mail_text() {
            self.reset_mail_edit(edit);
        }
        if let Some(edit) = self.edits.mail_secret() {
            self.reset_mail_edit(edit);
        }
    }

    pub(super) unsafe fn discard_mail(&self) {
        self.ui.borrow_mut().mail = Form::default();
        if let Some(edit) = self.edits.mail_text() {
            self.reset_mail_edit(edit);
        }
        if let Some(edit) = self.edits.mail_secret() {
            self.reset_mail_edit(edit);
        }
    }

    pub(super) unsafe fn on_mail_input(&self, edit: HWND, finish: bool) {
        let editing = self.ui.borrow().mail.editing;
        let Some(field) = editing else { return };
        let expected = if field.is_secret() {
            self.edits.mail_secret()
        } else {
            self.edits.mail_text()
        };
        if expected != Some(edit) {
            return;
        }
        if field.is_secret() {
            if finish {
                self.finish_mail_edit(edit);
            }
            self.request();
            return;
        }
        let mut buf = vec![0u16; GetWindowTextLengthW(edit).max(0) as usize + 1];
        let len = GetWindowTextW(edit, &mut buf);
        let text = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
        {
            let mut u = self.ui.borrow_mut();
            u.mail.draft.set_field_text(field, text);
            u.mail.delete_armed = false;
            if finish {
                u.mail.editing = None;
            }
        }
        if finish {
            self.reset_mail_edit(edit);
        }
        self.request();
    }

    pub(super) unsafe fn finish_mail_edit(&self, edit: HWND) {
        let Some(field) = self.ui.borrow_mut().mail.editing.take() else { return };
        if field.is_secret() && self.edits.mail_secret() == Some(edit) {
            let mut text = Sensitive(vec![0u16; GetWindowTextLengthW(edit).max(0) as usize + 1]);
            let len = GetWindowTextW(edit, &mut text.0);
            text.0.truncate(len.max(0) as usize);
            self.reset_mail_edit(edit);
            if !text.0.is_empty() {
                let mut u = self.ui.borrow_mut();
                u.mail.typed_secret = Some(text);
                u.mail.draft.clear_secret = false;
                u.mail.delete_armed = false;
                u.mail.set_notice(Tone::Info, "已输入新凭据 · 点击「保存账号」提交");
            }
        } else if !field.is_secret() && self.edits.mail_text() == Some(edit) {
            let mut buf = vec![0u16; GetWindowTextLengthW(edit).max(0) as usize + 1];
            let len = GetWindowTextW(edit, &mut buf);
            let text = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
            self.reset_mail_edit(edit);
            let mut u = self.ui.borrow_mut();
            u.mail.draft.set_field_text(field, text);
            u.mail.delete_armed = false;
        } else if self.edits.mail_text() == Some(edit) || self.edits.mail_secret() == Some(edit) {
            self.reset_mail_edit(edit);
        }
    }

    pub(super) unsafe fn on_mail_updated(&self) {
        if self.ui.borrow().page != MAIL_PAGE {
            return;
        }
        let loaded = Profile::load();
        let status = mail::auth_status();
        self.ui.borrow_mut().mail.merge_loaded(loaded, status);
        self.request();
    }

    pub(super) unsafe fn mail_action(&self, action: Action) {
        use Action::*;
        if self.ui.borrow().page != MAIL_PAGE {
            return;
        }
        match action {
            New => {
                let _ = self.ui.borrow_mut().mail.start_new();
            }
            Select(i) => {
                self.ui.borrow_mut().mail.select(i);
            }
            ChooseProvider(i) => {
                self.ui.borrow_mut().mail.select_provider(i);
            }
            Input(field) => {
                let rect = {
                    let mut u = self.ui.borrow_mut();
                    if u.fade.is_some() { return; }
                    let Some(rect) = u.reveal_mail(Input(field)) else { return };
                    rect
                };
                let target = if field.is_secret() {
                    self.edits.ensure_mail_secret(self.scale.get())
                } else {
                    self.edits.ensure_mail_text(self.scale.get())
                };
                let target = match target {
                    Ok(target) => target,
                    Err(e) => {
                        crate::warn("mail input", Err(e));
                        return;
                    }
                };
                let value = {
                    let mut u = self.ui.borrow_mut();
                    if u.page != MAIL_PAGE || u.fade.is_some() { return; }
                    u.mail.editing = Some(field);
                    u.mail.delete_armed = false;
                    if field.is_secret() {
                        String::new()
                    } else {
                        u.mail.draft.field_text(field).to_owned()
                    }
                };
                if let Err(e) = self.place_edit(target, value, rect) {
                    {
                        let mut u = self.ui.borrow_mut();
                        if u.mail.editing == Some(field) {
                            u.mail.editing = None;
                        }
                    }
                    self.reset_mail_edit(target);
                    crate::warn("mail input", Err(e));
                }
            }
            ClearSecret => {
                self.ui.borrow_mut().mail.clear_secret();
            }
            Authorize => {
                let target_id = {
                    let mut u = self.ui.borrow_mut();
                    if !u.mail.can_authorize() {
                        u.mail.set_notice(Tone::Err, "请先保存当前 Outlook 账号及 Client ID，再发起授权");
                        return;
                    }
                    u.mail.delete_armed = false;
                    u.mail.draft.id
                };
                let result = mail::authorize(target_id);
                let status = mail::auth_status();
                let mut u = self.ui.borrow_mut();
                match result {
                    Ok(()) => {
                        u.mail.draft.clear_secret = false;
                        u.mail.set_notice(
                            Tone::Info,
                            if status.is_empty() { "已在系统浏览器打开授权页面" } else { status },
                        );
                    }
                    Err(err) => u.mail.set_notice(Tone::Err, err),
                }
            }
            CancelAuth => {
                mail::cancel_auth();
                let status = mail::auth_status();
                self.ui.borrow_mut().mail.set_notice(
                    Tone::Info,
                    if status.is_empty() { "已取消浏览器授权" } else { status },
                );
            }
            ToggleLive => {
                let mut u = self.ui.borrow_mut();
                u.mail.draft.live ^= true;
                u.mail.delete_armed = false;
                let live = u.mail.draft.live;
                u.mail.set_notice(
                    Tone::Info,
                    if live {
                        "已切换为实时监听 · 点击「保存账号」后生效"
                    } else {
                        "已切换为按需刷新 · 点击「保存账号」后生效"
                    },
                );
            }
            Delete => {
                let result = self.ui.borrow_mut().mail.delete_account_with(Profile::load, Profile::save);
                if matches!(result, Ok(true)) {
                    mail::settings_changed();
                }
            }
            Save => {
                let result = self.ui.borrow_mut().mail.save_account_with(Profile::load, Profile::save);
                if result.is_ok() {
                    mail::settings_changed();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn mock_store(initial: Profile) -> RefCell<Profile> {
        RefCell::new(initial)
    }

    fn save_into(store: &RefCell<Profile>, profile: &Profile) -> Checked<()> {
        *store.borrow_mut() = profile.clone();
        Ok(())
    }

    #[test]
    fn native_secret_edit_is_masked_and_page_switch_discards_draft() -> Result<()> {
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
            let plain = super::super::input::create_mail_text(owner, instance)?;
            let secret = super::super::input::create_mail_secret(owner, instance)?;
            assert_eq!(GetWindowLongW(plain, GWL_STYLE) & ES_PASSWORD, 0);
            assert_ne!(GetWindowLongW(secret, GWL_STYLE) & ES_PASSWORD, 0);
            SetWindowTextW(secret, w!("fixture-secret"))?;
            SetWindowTextW(secret, w!(""))?;
            assert_eq!(GetWindowTextLengthW(secret), 0);
            DestroyWindow(owner)?;
        }
        let mut u = Ui::new(Config { enable_mail: true, ..Default::default() });
        u.change_page(MAIL_PAGE);
        u.mail.typed_secret = Some(Sensitive("fixture-secret".encode_utf16().collect()));
        assert!(u.mail.draft.field_text(Field::Secret).is_empty());
        assert_eq!(u.mail.secret_hint(), "已输入新凭据（待保存）");
        assert!(!u.mail.secret_hint().contains("fixture"));
        u.change_page(0);
        assert!(u.mail.typed_secret.is_none());
        Ok(())
    }

    #[test]
    fn unreadable_profile_blocks_save_delete_and_authorize() {
        let mut form = Form::from_loaded(Err("邮箱配置损坏"));
        form.draft.provider = Provider::Outlook;
        form.draft.address = "user@example.com".into();
        form.draft.client_id = "client-123".into();
        form.draft.existing = true;
        assert!(!form.can_authorize());
        assert_eq!(
            form.save_account_with(|| panic!("must not load"), |_| panic!("must not save")),
            Err("邮箱配置损坏")
        );
        assert_eq!(
            form.delete_account_with(|| panic!("must not load"), |_| panic!("must not save")),
            Err("邮箱配置损坏")
        );
    }

    #[test]
    fn multi_account_crud_limit_eight_and_default_on_demand() {
        let store = mock_store(Profile::default());
        let mut form = Form::from_loaded(Ok(Profile::default()));
        for i in 0..MAX_ACCOUNTS {
            if i > 0 {
                assert!(form.start_new().is_ok());
            }
            assert!(!form.draft.live);
            form.draft.address = format!("u{i}@example.com");
            form.typed_secret = Some(Sensitive(format!("code-{i}").encode_utf16().collect()));
            assert!(form.save_account_with(|| Ok(store.borrow().clone()), |p| save_into(&store, p)).is_ok());
            assert!(form.typed_secret.is_none());
            assert!(!form.profile.accounts[i].live);
            assert!(!form.profile.accounts[i].sealed.is_empty());
        }
        assert_eq!(form.profile.accounts.len(), MAX_ACCOUNTS);
        assert!(form.start_new().is_err());

        // Two-step delete frees a slot.
        form.select(0);
        let removed_id = form.draft.id;
        assert_eq!(
            form.delete_account_with(|| Ok(store.borrow().clone()), |p| save_into(&store, p)),
            Ok(false)
        );
        assert!(form.delete_armed);
        assert_eq!(
            form.delete_account_with(|| Ok(store.borrow().clone()), |p| save_into(&store, p)),
            Ok(true)
        );
        assert_eq!(form.profile.accounts.len(), MAX_ACCOUNTS - 1);
        assert!(!form.profile.accounts.iter().any(|a| a.id == removed_id));
        assert!(form.start_new().is_ok());
    }

    #[test]
    fn login_changes_never_reuse_old_sealed_and_live_toggle_keeps_it() {
        let store = mock_store(Profile::default());
        let mut form = Form::from_loaded(Ok(Profile::default()));
        form.draft.address = "a@example.com".into();
        form.typed_secret = Some(Sensitive("secret-1".encode_utf16().collect()));
        assert!(form.save_account_with(|| Ok(store.borrow().clone()), |p| save_into(&store, p)).is_ok());
        assert!(form.draft_keeps_sealed());

        // Live toggle alone keeps sealed ciphertext.
        form.draft.live = true;
        assert!(form.draft_keeps_sealed());
        assert!(form.save_account_with(|| Ok(store.borrow().clone()), |p| save_into(&store, p)).is_ok());
        assert!(!form.profile.accounts[0].sealed.is_empty());
        assert!(form.profile.accounts[0].live);

        // Changing address invalidates old sealed and blocks saving without new secret.
        form.draft.address = "b@example.com".into();
        assert!(!form.draft_keeps_sealed());
        assert!(form.save_account_with(|| Ok(store.borrow().clone()), |p| save_into(&store, p)).is_err());

        // Changing provider clears client_id/secret reuse.
        form.select(0);
        form.select_provider(2); // Outlook
        assert!(form.draft.provider == Provider::Outlook);
        assert!(!form.draft_keeps_sealed());
        assert!(!form.can_authorize());
        form.draft.address = "outlook@example.com".into();
        form.draft.client_id = "11111111-2222-4333-8444-555555555555".into();
        assert!(!form.can_authorize());
        assert!(form.save_account_with(|| Ok(store.borrow().clone()), |p| save_into(&store, p)).is_ok());
        assert!(form.can_authorize());
        assert!(form.profile.accounts[0].sealed.is_empty());

        // Changing Outlook client_id disables authorize until re-saved.
        form.draft.client_id = "11111111-2222-4333-8444-666666666666".into();
        assert!(!form.can_authorize());
        assert!(!form.draft_keeps_sealed());

        // Custom IMAP host/port/webmail validation.
        form.select_provider(3);
        assert!(form.draft.provider == Provider::Custom);
        form.draft.address = "c@example.com".into();
        form.draft.host = "imap.example.com".into();
        form.draft.port = "0".into();
        form.typed_secret = Some(Sensitive("pw".encode_utf16().collect()));
        assert!(form.save_account_with(|| Ok(store.borrow().clone()), |p| save_into(&store, p)).is_err());
        form.draft.port = "993".into();
        form.draft.webmail = "http://insecure.example.com".into();
        assert!(form.save_account_with(|| Ok(store.borrow().clone()), |p| save_into(&store, p)).is_err());
        form.draft.webmail = "https://mail.example.com".into();
        assert!(form.save_account_with(|| Ok(store.borrow().clone()), |p| save_into(&store, p)).is_ok());
        assert!(!form.profile.accounts[0].sealed.is_empty());
        form.draft.host = "other.example.com".into();
        assert!(!form.draft_keeps_sealed());
    }

    #[test]
    fn mail_updated_refreshes_sealed_without_discarding_draft_or_writing_stale_empty_token() {
        let mut initial = Account::new(Provider::Outlook);
        initial.address = "me@outlook.example".into();
        initial.client_id = "11111111-2222-4333-8444-555555555555".into();
        let initial_profile = Profile { accounts: vec![initial.clone()] };
        let store = mock_store(initial_profile.clone());

        let mut form = Form::from_loaded(Ok(initial_profile));
        assert!(form.can_authorize());
        form.draft.live = true; // unsaved draft change

        // Background OAuth writes sealed token to disk profile.
        let mut authed = initial;
        authed.sealed = vec![1, 2, 3, 4];
        *store.borrow_mut() = Profile { accounts: vec![authed] };

        form.merge_loaded(Ok(store.borrow().clone()), "授权成功");
        assert!(form.draft.live);
        assert!(form.draft_keeps_sealed());
        assert_eq!(form.notice, "授权成功");

        // Saving draft preserves the newly written OAuth token.
        assert!(form.save_account_with(|| Ok(store.borrow().clone()), |p| save_into(&store, p)).is_ok());
        assert!(form.profile.accounts[0].live);
        assert_eq!(form.profile.accounts[0].sealed, vec![1, 2, 3, 4]);

        // Failed reload preserves existing profile and draft.
        form.draft.address = "edited@outlook.example".into();
        form.merge_loaded(Err("读取失败"), "");
        assert!(form.has_load_error());
        assert_eq!(form.draft.address, "edited@outlook.example");
        assert_eq!(form.profile.accounts.len(), 1);
    }
}
