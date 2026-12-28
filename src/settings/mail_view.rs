//! Single geometry for painting, keyboard reveal, and hit testing on the mail page.
use super::*;
use crate::mail::{self, Provider};
use mail_page::{account_auth_badge, provider_short, Action, Field, Tone, MAX_ACCOUNTS, PROVIDERS};
use widgets::{button, button_styled, effects, ButtonTone, PALETTE};

const PROVIDER_GAP: f32 = 10.;
const PROVIDER_HEIGHT: f32 = 28.;
const FIELD_HEIGHT: f32 = 30.;
const LABEL_WIDTH: f32 = 112.;
const ACCOUNT_ROW_HEIGHT: f32 = 36.;

struct LabelItem {
    rect: Box2,
    text: &'static str,
    dim: bool,
}

struct TextNote {
    rect: Box2,
    text: &'static str,
    color: u32,
}

pub(super) struct Layout {
    pub(super) targets: Vec<(Hit, Box2)>,
    pub(super) bottom: f32,
    accounts_card: Box2,
    editor_card: Box2,
    accounts_header: Box2,
    editor_header: Box2,
    labels: Vec<LabelItem>,
    notes: Vec<TextNote>,
    reveal_tops: Vec<(Action, f32)>,
    status: Box2,
    status_dot: Box2,
    status_text: Box2,
    live_title: Box2,
    live_hint: Box2,
    live_toggle: Box2,
    empty_hint: Option<Box2>,
    auth_status_rect: Option<Box2>,
}

fn pill_width(label: &str) -> f32 {
    label.chars()
        .map(|c| if c.is_ascii() { 7. } else { 13. })
        .sum::<f32>()
        .max(48.)
        + 20.
}

fn wrap_pills(items: &[&str], x0: f32, y0: f32, max_w: f32, h: f32, gap: f32) -> (Vec<Box2>, f32) {
    let mut rects = Vec::with_capacity(items.len());
    let (mut x, mut y) = (x0, y0);
    for &label in items {
        let w = pill_width(label).min(max_w);
        if x > x0 && x + w > x0 + max_w {
            x = x0;
            y += h + 8.;
        }
        rects.push(area(x, y, w, h));
        x += w + gap;
    }
    (rects, y + h)
}

struct FieldArea {
    x: f32,
    y: f32,
    width: f32,
    stacked: bool,
}

fn push_labeled_field(
    targets: &mut Vec<(Hit, Box2)>,
    labels: &mut Vec<LabelItem>,
    reveal_tops: &mut Vec<(Action, f32)>,
    FieldArea { x, y, width, stacked }: FieldArea,
    label: &'static str,
    action: Action,
    trailing_button: Option<(Action, f32)>,
) -> (Box2, f32) {
    let (label_rect, field_rect) = if stacked {
        (
            area(x, y, width, 18.),
            area(x, y + 22., width, FIELD_HEIGHT),
        )
    } else {
        (
            area(x, y, LABEL_WIDTH, FIELD_HEIGHT),
            area(x + LABEL_WIDTH, y, (width - LABEL_WIDTH).max(80.), FIELD_HEIGHT),
        )
    };
    let input_rect = if let Some((btn_action, btn_w)) = trailing_button {
        let input_w = (field_rect.w - btn_w - 8.).max(80.);
        let btn_rect = area(field_rect.x + input_w + 8., field_rect.y, btn_w, FIELD_HEIGHT);
        targets.push((Hit::Mail(btn_action), btn_rect));
        reveal_tops.push((btn_action, y));
        area(field_rect.x, field_rect.y, input_w, FIELD_HEIGHT)
    } else {
        field_rect
    };
    labels.push(LabelItem { rect: label_rect, text: label, dim: false });
    targets.push((Hit::Mail(action), input_rect));
    reveal_tops.push((action, y));
    (input_rect, field_rect.y + field_rect.h)
}

impl Ui {
    pub(super) fn mail_layout(&self) -> Layout {
        use Action::*;
        let h = self.page_heading();
        let width = h.w.min(770.);
        let right = h.x + width;
        let stacked = width < 440.;
        let mut targets = Vec::new();
        let mut labels = Vec::new();
        let mut notes = Vec::new();
        let mut reveal_tops = Vec::new();

        // Card 1: Saved accounts list
        let card1_top = h.y + h.h + 8.;
        let mut y = card1_top + 12.;
        let accounts = &self.mail.profile.accounts;
        let can_add = accounts.len() < MAX_ACCOUNTS && !self.mail.has_load_error();
        let new_btn_w = 92.;
        let accounts_header = area(
            h.x,
            y,
            (width - if can_add { new_btn_w + 10. } else { 0. }).max(80.),
            28.,
        );
        if can_add {
            let r = area(right - new_btn_w, y, new_btn_w, 28.);
            targets.push((Hit::Mail(New), r));
            reveal_tops.push((New, y));
        }
        y += 36.;
        let empty_hint = if accounts.is_empty() {
            let r = area(h.x, y, width, 28.);
            y += 32.;
            Some(r)
        } else {
            for i in 0..accounts.len() {
                let r = area(h.x, y, width, ACCOUNT_ROW_HEIGHT);
                targets.push((Hit::Mail(Select(i)), r));
                reveal_tops.push((Select(i), y));
                y += ACCOUNT_ROW_HEIGHT + 6.;
            }
            None
        };
        let card1_bottom = y + 6.;
        let accounts_card = area(h.x - 12., card1_top, width + 24., card1_bottom - card1_top);

        // Card 2: Account editor
        let card2_top = card1_bottom + 14.;
        y = card2_top + 12.;
        let editor_header = area(h.x, y, width, 24.);
        y += 32.;

        // Provider pills
        let provider_labels: [&str; 4] = PROVIDERS.map(|(_, label)| label);
        let (pills, pills_end) = wrap_pills(&provider_labels, h.x, y, width, PROVIDER_HEIGHT, PROVIDER_GAP);
        for (i, r) in pills.into_iter().enumerate() {
            reveal_tops.push((ChooseProvider(i), r.y));
            targets.push((Hit::Mail(ChooseProvider(i)), r));
        }
        y = pills_end + 12.;

        // Address field (all providers)
        let (_, end) = push_labeled_field(
            &mut targets,
            &mut labels,
            &mut reveal_tops,
            FieldArea { x: h.x, y, width, stacked },
            "邮箱地址",
            Input(Field::Address),
            None,
        );
        y = end + 10.;

        let mut auth_status_rect = None;
        let provider = self.mail.draft.provider;
        match provider {
            Provider::Qq | Provider::Gmail => {
                let secret_label = if provider == Provider::Qq {
                    "客户端授权码"
                } else {
                    "应用专用密码"
                };
                let trailing = self.mail.can_clear_secret().then_some((ClearSecret, 78.));
                let (_, end) = push_labeled_field(
                    &mut targets,
                    &mut labels,
                    &mut reveal_tops,
                    FieldArea { x: h.x, y, width, stacked },
                    secret_label,
                    Input(Field::Secret),
                    trailing,
                );
                y = end + 8.;
                let hint_lines: &[&str] = if provider == Provider::Qq {
                    if width < 460. {
                        &["请在 QQ / Foxmail 邮箱设置开启 IMAP/SMTP，", "并在此粘贴客户端授权码（仅掩码输入）。"]
                    } else {
                        &["请在 QQ / Foxmail 邮箱设置开启 IMAP/SMTP 并生成客户端授权码（仅掩码输入，保存后清除）。"]
                    }
                } else if width < 460. {
                    &["请在 Google 账号两步验证下创建应用专用密码，", "勿填写登录密码（仅掩码输入，保存后清除）。"]
                } else {
                    &["请在 Google 账号两步验证下创建应用专用密码（勿填写登录密码，仅掩码输入，保存后清除）。"]
                };
                for line in hint_lines {
                    notes.push(TextNote { rect: area(h.x, y, width, 18.), text: line, color: PALETTE.label });
                    y += 18.;
                }
                y += 6.;
            }
            Provider::Outlook => {
                let (_, end) = push_labeled_field(
                    &mut targets,
                    &mut labels,
                    &mut reveal_tops,
                    FieldArea { x: h.x, y, width, stacked },
                    "应用 Client ID",
                    Input(Field::ClientId),
                    None,
                );
                y = end + 10.;
                let mut auth_actions = vec![(Authorize, "浏览器授权"), (CancelAuth, "取消授权")];
                if self.mail.draft_keeps_sealed() {
                    auth_actions.push((ClearSecret, "清除授权"));
                }
                let btn_x0 = if stacked { h.x } else { h.x + LABEL_WIDTH };
                let btn_max_w = if stacked { width } else { (width - LABEL_WIDTH).max(120.) };
                let btn_labels: Vec<&str> = auth_actions.iter().map(|(_, s)| *s).collect();
                let (btns, btns_end) = wrap_pills(&btn_labels, btn_x0, y, btn_max_w, 30., 8.);
                if !stacked {
                    labels.push(LabelItem { rect: area(h.x, y, LABEL_WIDTH, 30.), text: "OAuth 授权", dim: false });
                }
                for ((action, _), r) in auth_actions.into_iter().zip(btns) {
                    reveal_tops.push((action, r.y));
                    targets.push((Hit::Mail(action), r));
                }
                y = btns_end + 8.;
                auth_status_rect = Some(area(h.x, y, width, 20.));
                y += 22.;
                let hint_lines: &[&str] = if width < 460. {
                    &["先保存个人微软应用 Client ID，再点击「浏览器授权」，", "不会自动打开浏览器。"]
                } else {
                    &["先保存个人微软应用 Client ID，再由用户点击「浏览器授权」走系统浏览器登录（不自动弹出）。"]
                };
                for line in hint_lines {
                    notes.push(TextNote { rect: area(h.x, y, width, 18.), text: line, color: PALETTE.label });
                    y += 18.;
                }
                y += 6.;
            }
            Provider::Custom => {
                if width >= 500. {
                    let port_group_w = 148.;
                    let port_label_w = 50.;
                    let gap = 12.;
                    let host_group_w = (width - port_group_w - gap).max(180.);
                    let (_, host_end) = push_labeled_field(
                        &mut targets,
                        &mut labels,
                        &mut reveal_tops,
                        FieldArea { x: h.x, y, width: host_group_w, stacked: false },
                        "IMAP 服务器",
                        Input(Field::Host),
                        None,
                    );
                    let px = h.x + host_group_w + gap;
                    labels.push(LabelItem { rect: area(px, y, port_label_w, FIELD_HEIGHT), text: "端口", dim: false });
                    let port_rect = area(px + port_label_w, y, port_group_w - port_label_w, FIELD_HEIGHT);
                    reveal_tops.push((Input(Field::Port), y));
                    targets.push((Hit::Mail(Input(Field::Port)), port_rect));
                    y = host_end + 10.;
                } else {
                    let (_, host_end) = push_labeled_field(
                        &mut targets,
                        &mut labels,
                        &mut reveal_tops,
                        FieldArea { x: h.x, y, width, stacked },
                        "IMAP 服务器",
                        Input(Field::Host),
                        None,
                    );
                    y = host_end + 10.;
                    let (_, port_end) = push_labeled_field(
                        &mut targets,
                        &mut labels,
                        &mut reveal_tops,
                        FieldArea { x: h.x, y, width, stacked },
                        "IMAP 端口",
                        Input(Field::Port),
                        None,
                    );
                    y = port_end + 10.;
                }
                let trailing = self.mail.can_clear_secret().then_some((ClearSecret, 78.));
                let (_, secret_end) = push_labeled_field(
                    &mut targets,
                    &mut labels,
                    &mut reveal_tops,
                    FieldArea { x: h.x, y, width, stacked },
                    "密码 / 授权码",
                    Input(Field::Secret),
                    trailing,
                );
                y = secret_end + 10.;
                let (_, web_end) = push_labeled_field(
                    &mut targets,
                    &mut labels,
                    &mut reveal_tops,
                    FieldArea { x: h.x, y, width, stacked },
                    "网页邮箱 URL",
                    Input(Field::Webmail),
                    None,
                );
                y = web_end + 8.;
                notes.push(TextNote {
                    rect: area(h.x, y, width, 18.),
                    text: "仅支持 TLS/IMAP 端口 1–65535；网页 URL 可选，须以 https:// 开头。",
                    color: PALETTE.label,
                });
                y += 24.;
            }
        }

        // Per-account live monitoring toggle (defaults to on-demand / false)
        let rule_y = y + 2.;
        y = rule_y + 10.;
        let live_toggle = area(right - 34., y + 6., 28., 14.);
        let live_title = area(h.x, y, (live_toggle.x - h.x - 12.).max(80.), 24.);
        let live_hint = area(h.x, y + 24., width, 18.);
        reveal_tops.push((ToggleLive, y));
        targets.push((
            Hit::Mail(ToggleLive),
            layout::switch_hit_rect(area(h.x, y, width, 44.), live_toggle, None),
        ));
        y += 46.;

        let card2_bottom = y + 8.;
        let editor_card = area(h.x - 12., card2_top, width + 24., card2_bottom - card2_top);

        // Independent footer: Save Account, optional Delete Account, and status text
        let fy = self.bounds.h - FOOTER_HEIGHT + 12.;
        let save_w = 104.;
        let save_rect = area(self.bounds.w - save_w - 20., fy, save_w, 32.);
        let mut status_right = save_rect.x - 12.;
        if self.mail.draft.existing {
            let del_w = if self.mail.delete_armed { 88. } else { 80. };
            let del_rect = area(save_rect.x - del_w - 10., fy, del_w, 32.);
            targets.push((Hit::Mail(Delete), del_rect));
            status_right = del_rect.x - 12.;
        }
        targets.push((Hit::Mail(Save), save_rect));
        let status = area(16., fy, (status_right - 16.).max(80.), 32.);
        let status_dot = area(status.x, status.y + 13., 6., 6.);
        let status_text = area(status.x + 12., status.y, (status.w - 12.).max(40.), status.h);

        Layout {
            targets,
            bottom: card2_bottom,
            accounts_card,
            editor_card,
            accounts_header,
            editor_header,
            labels,
            notes,
            reveal_tops,
            status,
            status_dot,
            status_text,
            live_title,
            live_hint,
            live_toggle,
            empty_hint,
            auth_status_rect,
        }
    }

    pub(super) fn reveal_mail(&mut self, action: Action) -> Option<Box2> {
        let layout = self.mail_layout();
        let (_, r) = layout.targets.into_iter().find(|(id, _)| *id == Hit::Mail(action))?;
        if action.footer() {
            return Some(r);
        }
        let top = layout.reveal_tops
            .into_iter()
            .find(|(a, _)| *a == action)
            .map_or(r.y, |(_, y)| y.min(r.y));
        let shift = self.reveal_span(top, r.y + r.h, 8.);
        Some(r.offset(0., shift))
    }
}

pub(super) unsafe fn draw(g: &mut Canvas, surf: &mut Surface<'_>, u: &mut Ui, footer: bool) {
    use Action::*;
    let layout = u.mail_layout();
    if footer {
        if !u.mail.notice.is_empty() && layout.status.w > 24. {
            let color = match u.mail.tone {
                Tone::Info => PALETTE.label,
                Tone::Ok => PALETTE.ok,
                Tone::Err => PALETTE.err,
            };
            g.fill(surf, layout.status_dot, 3., color, 1.);
            g.text(surf, layout.status_text, u.mail.notice, 1, LEFT, color, 1.);
        }
        for (id, r) in layout.targets {
            let Hit::Mail(action) = id else { continue };
            if !action.footer() {
                continue;
            }
            match action {
                Delete => {
                    let (title, tone) = if u.mail.delete_armed {
                        ("确认删除", ButtonTone::Danger)
                    } else {
                        ("删除账号", ButtonTone::Ghost)
                    };
                    let prev_alpha = g.alpha;
                    if u.mail.has_load_error() {
                        g.alpha *= 0.45;
                    }
                    button_styled(g, surf, u, id, r, title, tone);
                    g.alpha = prev_alpha;
                }
                Save => {
                    let prev_alpha = g.alpha;
                    if u.mail.has_load_error() {
                        g.alpha *= 0.45;
                    }
                    button(g, surf, u, id, r, "保存账号", true);
                    g.alpha = prev_alpha;
                }
                _ => (),
            }
        }
        return;
    }

    // Card backgrounds
    g.fill(surf, layout.accounts_card, 12., PALETTE.card, 1.);
    g.stroke(surf, layout.accounts_card, 12., PALETTE.line, 1.);
    g.fill(surf, layout.editor_card, 12., PALETTE.card, 1.);
    g.stroke(surf, layout.editor_card, 12., PALETTE.line, 1.);

    let count_title = format!("已保存账号 ({}/{MAX_ACCOUNTS})", u.mail.profile.accounts.len());
    g.fill(
        surf,
        area(layout.accounts_header.x, layout.accounts_header.y + 8., 3., 12.),
        1.5,
        PALETTE.focus,
        0.75,
    );
    g.text(
        surf,
        area(
            layout.accounts_header.x + 9.,
            layout.accounts_header.y,
            (layout.accounts_header.w - 9.).max(0.),
            layout.accounts_header.h,
        ),
        &count_title,
        4,
        LEFT,
        WHITE,
        1.,
    );
    if let Some(empty) = layout.empty_hint {
        let msg = if u.mail.has_load_error() {
            "邮箱配置文件读取失败，已阻止覆盖；请检查文件后重新打开此页。"
        } else {
            "尚未保存邮箱账号。下方填写后点击「保存账号」添加。"
        };
        g.text(surf, empty, msg, 1, LEFT, PALETTE.label, 1.);
    }

    let editor_title = if u.mail.draft.existing { "编辑账号" } else { "新建账号" };
    g.fill(
        surf,
        area(layout.editor_header.x, layout.editor_header.y + 6., 3., 12.),
        1.5,
        PALETTE.focus,
        0.75,
    );
    g.text(
        surf,
        area(
            layout.editor_header.x + 9.,
            layout.editor_header.y,
            (layout.editor_header.w - 9.).max(0.),
            layout.editor_header.h,
        ),
        editor_title,
        4,
        LEFT,
        WHITE,
        1.,
    );

    for item in layout.labels {
        g.text(surf, item.rect, item.text, 0, LEFT, PALETTE.fg, if item.dim { 0.45 } else { 0.86 });
    }
    for note in layout.notes {
        g.text(surf, note.rect, note.text, 1, LEFT, note.color, 1.);
    }

    let hairline = 1. / g.s;
    g.fill(
        surf,
        area(layout.live_title.x, layout.live_title.y - 8., layout.editor_card.w - 24., hairline),
        0.,
        PALETTE.line,
        0.75,
    );
    g.text(surf, layout.live_title, "实时监听", 0, LEFT, WHITE, 1.);
    let live_desc = if u.mail.draft.live {
        "保存后在后台监听新邮件，首次连接会跳过已有邮件。"
    } else {
        "点邮箱页的「查收」才会连接，查找近 5 分钟的验证码。"
    };
    g.text(surf, layout.live_hint, live_desc, 1, LEFT, PALETTE.label, 1.);

    if let Some(status_rect) = layout.auth_status_rect {
        let live_status = mail::auth_status();
        let text = u.mail.auth_hint(live_status);
        let color = if text.contains("失败") || text.contains("错误") || text.contains("无效") {
            PALETTE.err
        } else if u.mail.draft_keeps_sealed() && live_status.is_empty() || text.contains("成功") || text.contains("已授权") {
            PALETTE.ok
        } else {
            PALETTE.label
        };
        g.text(surf, status_rect, text, 1, LEFT, color, 1.);
    }

    let active_provider = u.mail.draft.provider;
    let draft_id = u.mail.draft.id;
    let draft_existing = u.mail.draft.existing;
    let draft_live = u.mail.draft.live;
    let can_auth = u.mail.can_authorize();
    let editing = u.mail.editing;
    let secret_hint = u.mail.secret_hint();
    let load_error = u.mail.has_load_error();

    for (id, r) in layout.targets {
        let Hit::Mail(action) = id else { continue };
        if action.footer() {
            continue;
        }
        match action {
            New => button(g, surf, u, id, r, "+ 添加账号", false),
            Select(i) => {
                let Some((addr, provider, badge, live, selected)) = u.mail.profile.accounts.get(i).map(|a| {
                    (
                        a.address.clone(),
                        provider_short(a.provider),
                        account_auth_badge(a),
                        a.live,
                        draft_existing && a.id == draft_id,
                    )
                }) else {
                    continue;
                };
                let (hover, press, focus) = effects(u, id);
                g.fill(
                    surf,
                    r,
                    8.,
                    PALETTE.focus,
                    0.12 * flag(selected) + 0.05 * hover + 0.04 * press,
                );
                g.stroke(
                    surf,
                    r,
                    8.,
                    PALETTE.focus,
                    if selected { 0.45 } else { 0.55 * focus + 0.14 * hover },
                );
                if selected {
                    g.fill(surf, area(r.x + 3., r.y + 9., 2., 18.), 1., PALETTE.focus, 1.);
                }
                let meta = if live {
                    format!("{provider} · 实时 · {badge}")
                } else {
                    format!("{provider} · 按需 · {badge}")
                };
                let meta_w = 188_f32.min(r.w * 0.52);
                let addr_w = (r.w - meta_w - 22.).max(60.);
                g.text(surf, area(r.x + 12., r.y, addr_w, r.h), &addr, 0, LEFT, WHITE, 1.);
                let badge_color = if badge.starts_with('已') { PALETTE.ok } else { PALETTE.label };
                g.text(
                    surf,
                    area(r.x + r.w - meta_w - 10., r.y, meta_w, r.h),
                    &meta,
                    1,
                    DWRITE_TEXT_ALIGNMENT_TRAILING,
                    badge_color,
                    1.,
                );
            }
            ChooseProvider(i) => {
                let Some(&(provider, label)) = PROVIDERS.get(i) else { continue };
                let selected = provider == active_provider;
                let (hover, press, focus) = effects(u, id);
                g.fill(
                    surf,
                    r,
                    6.,
                    PALETTE.focus,
                    0.14 * flag(selected) + 0.06 * hover + 0.04 * press,
                );
                g.stroke(
                    surf,
                    r,
                    6.,
                    PALETTE.focus,
                    if selected { 0.65 } else { 0.14 + 0.16 * hover + 0.5 * focus },
                );
                g.text(surf, r, label, 1, CENTER, WHITE, if selected { 1. } else { 0.72 + 0.24 * hover });
            }
            Input(field) => {
                let (hover, press, focus) = effects(u, id);
                g.fill(surf, r, 6., WHITE, 0.05 + 0.03 * hover + 0.02 * focus + 0.04 * press);
                g.stroke(surf, r, 6., PALETTE.focus, 0.14 + 0.14 * hover + 0.52 * focus);
                if editing != Some(field) {
                    if field.is_secret() {
                        g.text(surf, layout::edit_text(r), secret_hint, 0, LEFT, PALETTE.label, 1.);
                    } else {
                        let text = u.mail.draft.field_text(field).to_owned();
                        if text.is_empty() {
                            let placeholder = match field {
                                Field::Address => "example@domain.com",
                                Field::Host => "imap.example.com",
                                Field::Port => "993",
                                Field::Webmail => "可选，https://mail.example.com",
                                Field::ClientId => "Azure 应用注册的客户端 ID",
                                Field::Secret => "",
                            };
                            g.text(surf, layout::edit_text(r), placeholder, 0, LEFT, PALETTE.dim, 1.);
                        } else {
                            g.text(surf, layout::edit_text(r), &text, 0, LEFT, WHITE, 1.);
                        }
                    }
                }
            }
            ClearSecret => {
                let label = if active_provider == Provider::Outlook { "清除授权" } else { "清除凭据" };
                button(g, surf, u, id, r, label, false);
            }
            Authorize => {
                let prev_alpha = g.alpha;
                if !can_auth || load_error {
                    g.alpha *= 0.45;
                }
                button(g, surf, u, id, r, "浏览器授权", can_auth && !load_error);
                g.alpha = prev_alpha;
            }
            CancelAuth => button(g, surf, u, id, r, "取消授权", false),
            ToggleLive => widgets::toggle(g, surf, layout.live_toggle, flag(draft_live), effects(u, id)),
            Delete | Save => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail::{Account, Profile};

    #[test]
    fn all_providers_and_eight_accounts_stay_clickable_across_widths_and_dpis() {
        let mut accounts = Vec::new();
        for i in 0..MAX_ACCOUNTS {
            let mut acc = Account::new(PROVIDERS[i % PROVIDERS.len()].0);
            acc.address = format!("acct{i}@example.com");
            acc.client_id = if acc.provider == Provider::Outlook { format!("cid-{i}") } else { String::new() };
            accounts.push(acc);
        }
        let mut u = Ui::new(Config { enable_mail: true, ..Config::default() });
        u.change_page(MAIL_PAGE);
        u.mail.profile = Profile { accounts };

        for provider_idx in 0..PROVIDERS.len() {
            u.mail.select_provider(provider_idx);
            for width in [560., 640., 817., 1140.] {
                u.bounds = area(0., 0., width, 420.);
                let targets = u.keyboard_targets();
                assert!(u.scroll_limit() > 0.);
                for id in targets {
                    let Hit::Mail(action) = id else { continue };
                    let Some(r) = u.reveal_mail(action) else { panic!("missing {action:?}") };
                    assert!(
                        r.x >= 0. && r.x + r.w <= width + 0.01 && r.w > 0. && r.h > 0.,
                        "out of bounds at width={width}, provider={provider_idx}: {action:?}"
                    );
                    for scale in [1., 1.25, 1.5, 2.] {
                        let b = r.physical(scale);
                        let x = ((b.left + b.right) / 2.) as i32;
                        let y = ((b.top + b.bottom) / 2.) as i32;
                        assert_eq!(
                            u.hit(x, y, scale),
                            Some(id),
                            "hit mismatch at width={width}, scale={scale}, provider={provider_idx}: {action:?}"
                        );
                    }
                }
                assert!(u.hit(210, 25, 1.).is_none());
            }
        }
    }

    #[test]
    fn basic_and_advanced_sidebar_nav_items_never_overlap_at_min_height() {
        let mut u = Ui::new(Config { settings_advanced: false, ..Default::default() });
        u.bounds = area(0., 0., 760., 420.);
        assert!(!u.keyboard_targets().contains(&Hit::Nav(MAIL_PAGE)));
        u.base.enable_quota = true;
        u.draft.enable_quota = true;
        u.base.enable_mail = true;
        u.draft.enable_mail = true;
        let q = u.chrome(Hit::Nav(QUOTA_PAGE));
        let m = u.chrome(Hit::Nav(MAIL_PAGE));
        assert!(q.y + q.h <= m.y);
        assert!(m.y + m.h <= u.bounds.h - FOOTER_HEIGHT);

        u.draft.settings_advanced = true;
        let mut prev_bottom = 0_f32;
        for i in 0..PAGES.len() {
            let r = u.chrome(Hit::Nav(i));
            assert!(r.y >= prev_bottom, "nav {i} overlaps previous");
            assert!(r.y + r.h <= u.bounds.h - FOOTER_HEIGHT, "nav {i} clips footer");
            prev_bottom = r.y + r.h;
        }
    }
}
