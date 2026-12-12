//! Quota controls share one logical layout for paint, pointer and keyboard reveal.
use super::*;
use quota_page::{Action, Field, CHANNELS};
use widgets::{button, effects, PALETTE};

pub(super) struct Layout {
    pub(super) targets: Vec<(Hit, Box2)>,
    pub(super) bottom: f32,
    labels: Vec<(&'static str, Box2)>,
    status: Box2,
}

impl Ui {
    pub(super) fn quota_layout(&self) -> Layout {
        use Action::*;
        use Field::*;
        let h = self.page_heading();
        let mut y = h.y + h.h + 10.;
        let width = h.w.min(770.);
        let mut targets = Vec::new();
        let mut labels = Vec::new();
        let mut add = |a, r| targets.push((Hit::Quota(a), r));
        if width < 414. {
            let w = (width - 8.) / 3.;
            for i in 0..CHANNELS.len() {
                add(Tab(i), area(h.x + (i % 3) as f32 * (w + 4.), y + (i / 3) as f32 * 34., w, 30.));
            }
            y += 34.;
        } else {
            let mut x = h.x;
            for (i, w) in [53., 58., 77., 62., 89., 55.].into_iter().enumerate() {
                let w = w + (width - 414.) / 6.;
                add(Tab(i), area(x, y, w, 30.));
                x += w + 4.;
            }
        }
        y += 42.;
        let p = &self.quota.data;
        if !p.kind.is_empty() {
            labels.push(("启用此渠道", area(h.x, y, 80., 30.)));
            add(Enable, area(h.x + 84., y + 8., 28., 14.));
            add(Read, area(h.x + width - 128., y, 128., 30.));
            y += 42.;
            let mut row = |label, action| {
                let stack = width < 385.;
                let offset = if stack { 0. } else { 108. };
                labels.push((label, area(h.x, y, if stack { width } else { offset }, if stack { 20. } else { 30. })));
                if stack { y += 22.; }
                let mut r = area(h.x + offset, y, width - offset, 30.);
                if action == Input(Secret) {
                    r.w -= 86.;
                } else if action == Method {
                    r.w = 88.;
                }
                add(action, r);
                if action == Input(Secret) {
                    add(Clear, area(r.x + r.w + 8., y, 78., r.h));
                }
                y += 42.;
            };
            let base = p.kind == "magpie" && !p.exact_endpoint;
            row(if base { "基础地址" } else { "接口地址" }, Input(Endpoint));
            row("认证头", Input(Header));
            row("API 密钥", Input(Secret));
            if p.kind == "custom" {
                row("显示名称", Input(Name));
                row("请求方法", Method);
                row("剩余额度路径", Input(Remaining));
                row("总额度路径", Input(Total));
                row("已使用路径", Input(Used));
                row("单位", Input(Unit));
                row("重置时间路径", Input(Reset));
            }
        }
        let fy = self.bounds.h - FOOTER_HEIGHT + 12.;
        add(Ini, area(16., fy, 136., 32.));
        if !p.kind.is_empty() {
            add(Save, area(self.bounds.w - 142., fy, 118., 32.));
        }
        Layout {
            targets, labels, bottom: y - 12.,
            status: area(168., fy, self.bounds.w - 320., 32.),
        }
    }

    pub(super) fn reveal_quota(&mut self, action: Action) -> Option<Box2> {
        let (_, r) = self.quota_layout().targets.into_iter().find(|(id, _)| *id == Hit::Quota(action))?;
        if action.footer() { return Some(r); }
        let view = self.viewport();
        let previous = self.scroll;
        let delta = if r.y < view.y + 6. {
            r.y - view.y - 6.
        } else {
            (r.y + r.h + 6. - view.y - view.h).max(0.)
        };
        self.scroll = (previous + delta).clamp(0., self.scroll_limit());
        self.scroll_goal = self.scroll;
        self.springs.remove(&Motion::Scroll);
        Some(r.offset(0., previous - self.scroll))
    }
}

fn hint(field: Field) -> &'static str {
    match field {
        Field::Header => "Authorization / x-api-key / none",
        Field::Endpoint => "https://…",
        Field::Remaining => "remaining_path · 如 data.0.balance",
        Field::Total => "total_path",
        Field::Used => "used_path",
        Field::Unit => "unit · 如 USD",
        Field::Reset => "reset_path",
        Field::Name => "自定义渠道名称",
        Field::Secret => "",
    }
}

pub(super) unsafe fn draw(g: &mut Canvas, surf: &mut Surface<'_>, u: &mut Ui, footer: bool) {
    use Action::*;
    let form = u.quota_layout();
    if footer {
        g.text(surf, form.status, u.quota.notice, 1, LEFT, PALETTE.label, 1.);
    } else {
        let h = u.page_heading();
        let card = area(h.x - 12., h.y + h.h + 2., h.w.min(770.) + 24., form.bottom - h.y - h.h + 8.);
        g.fill(surf, card, 12., PALETTE.card, 1.);
        g.stroke(surf, card, 12., PALETTE.line, 1.);
        for (label, r) in form.labels {
            g.text(surf, r, label, 0, LEFT, PALETTE.label, 1.);
        }
    }
    for (id, r) in form.targets {
        let Hit::Quota(action) = id else { continue };
        if action.footer() != footer { continue; }
        match action {
            Tab(i) => {
                let selected = i == u.quota.index;
                let (hover, press, focus) = effects(u, id);
                g.fill(surf, r, 8., PALETTE.focus, 0.16 * flag(selected) + 0.06 * hover + 0.04 * press);
                g.stroke(surf, r, 8., PALETTE.focus, 0.55 * focus);
                g.text(surf, r, CHANNELS[i].1, 0, CENTER, WHITE, if selected { 1. } else { 0.68 + 0.26 * hover });
            }
            Enable => {
                let t = flag(u.quota.data.enabled);
                widgets::toggle(g, surf, r, t, effects(u, id));
            }
            Input(field) => {
                let (hover, press, focus) = effects(u, id);
                g.fill(surf, r, 6., WHITE, 0.05 + 0.03 * hover + 0.02 * focus + 0.04 * press);
                g.stroke(surf, r, 6., PALETTE.focus, 0.14 + 0.14 * hover + 0.52 * focus);
                if u.quota.editing != Some(field) {
                    let v = u.quota.text(field);
                    let text = if v.is_empty() { hint(field) } else { v };
                    let c = if v.is_empty() || field == Field::Secret { PALETTE.label } else { WHITE };
                    g.text(surf, layout::edit_text(r), text, 0, LEFT, c, 1.);
                }
            }
            _ => {
                let title = match action {
                    Method if u.quota.data.method.eq_ignore_ascii_case("POST") => "POST  ↔",
                    Method => "GET  ↔",
                    Read if u.quota.loading() => "读取中…",
                    Read => "读取本地配置",
                    Clear => "清除密钥",
                    Ini => "打开 quota.ini",
                    Save if !u.quota_actions_enabled() => "仅保存配置",
                    Save => "保存并刷新",
                    _ => continue,
                };
                let previous = g.alpha;
                if u.quota.loading() && matches!(action, Read | Save) { g.alpha *= 0.46; }
                button(g, surf, u, id, r, title, action == Save);
                g.alpha = previous;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    #[test]
    fn six_tabs_and_custom_fields_stay_clickable_after_scroll_at_each_dpi() {
        let mut u = Ui::new(Config { enable_quota: true, ..Config::default() });
        u.change_page(QUOTA_PAGE);
        u.quota.data.kind = "custom".into();
        u.quota.index = 5;
        for width in [560., 640., 817., 1140.] {
            u.bounds = area(0., 0., width, 420.);
            let targets = u.keyboard_targets();
            assert_eq!(targets.iter().filter(|t| matches!(t, Hit::Quota(Tab(_)))).count(), 6);
            assert_eq!(targets.iter().filter(|t| matches!(t, Hit::Quota(Input(_)))).count(), 9);
            assert!(u.scroll_limit() > 0.);
            for id in targets {
                let Hit::Quota(action) = id else { continue };
                let Some(r) = u.reveal_quota(action) else { panic!("missing {action:?}") };
                assert!(r.x >= 0. && r.x + r.w <= width + 0.01 && r.w > 0.);
                for scale in [1., 1.25, 1.5, 2.] {
                    let b = r.physical(scale);
                    let x = ((b.left + b.right) / 2.) as i32;
                    let y = ((b.top + b.bottom) / 2.) as i32;
                    assert_eq!(u.hit(x, y, scale), Some(id));
                }
            }
            assert!(u.scroll > 0.);
            assert_eq!(u.hit(210, 25, 1.), None);
        }
    }

    #[test]
    fn basic_navigation_and_settings_visibility_do_not_change_opt_in() {
        let mut u = Ui::new(Config { settings_advanced: false, ..Default::default() });
        assert!(!u.keyboard_targets().contains(&Hit::Nav(QUOTA_PAGE)));
        u.base.enable_quota = true;
        u.draft.enable_quota = true;
        u.change_page(QUOTA_PAGE);
        u.quota.data.kind = "codex".into();
        let targets = u.keyboard_targets();
        for a in [Read, Input(Field::Secret), Clear, Ini, Save] {
            assert!(targets.contains(&Hit::Quota(a)));
        }
        assert!(!targets.contains(&Hit::Quota(Method)));
        assert!(!targets.contains(&Hit::Button(2)));
        assert!(!u.draft.settings_advanced);
    }
}
