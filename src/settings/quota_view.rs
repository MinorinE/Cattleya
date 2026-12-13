//! One geometry for painting, keyboard reveal and hit testing.
use super::*;
use quota_page::Action;
use widgets::{button, effects, PALETTE};
use crate::quota::{AGY, CLAUDE, CODEX, DEEPSEEK, SOURCES};

pub(super) struct Layout {
    pub(super) targets: Vec<(Hit, Box2)>,
    pub(super) bottom: f32,
    status: Box2,
}

impl Ui {
    pub(super) fn quota_layout(&self) -> Layout {
        use Action::*;
        let h = self.page_heading();
        let mut y = h.y + h.h + 10.;
        let width = h.w.min(770.);
        let right = h.x + width;
        let mut targets = Vec::new();
        let mut add = |a, r| targets.push((Hit::Quota(a), r));
        for i in 0..SOURCES.len() {
            add(Enable(i), area(right - 34., y + 6., 28., 14.));
            if matches!(i, CODEX | AGY) { add(Choose(i), area(right - 138., y, 86., 26.)); }
            y += 60.;
        }
        add(Input, area(h.x, y, width - 88., 30.));
        add(Clear, area(right - 80., y, 80., 30.));
        let fy = self.bounds.h - FOOTER_HEIGHT + 12.;
        add(Save, area(self.bounds.w - 142., fy, 118., 32.));
        Layout { targets, bottom: y + 32., status: area(20., fy, self.bounds.w - 184., 32.) }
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

pub(super) unsafe fn draw(g: &mut Canvas, surf: &mut Surface<'_>, u: &mut Ui, footer: bool) {
    use Action::*;
    let form = u.quota_layout();
    let h = u.page_heading();
    if footer {
        g.text(surf, form.status, u.quota.notice, 1, LEFT, PALETTE.label, 1.);
    } else {
        let card = area(h.x - 12., h.y + h.h + 2., h.w.min(770.) + 24., form.bottom - h.y - h.h + 8.);
        g.fill(surf, card, 12., PALETTE.card, 1.);
        g.stroke(surf, card, 12., PALETTE.line, 1.);
    }
    for (id, r) in form.targets {
        let Hit::Quota(action) = id else { continue };
        if action.footer() != footer { continue; }
        match action {
            Enable(i) => {
                let enabled = u.quota.data.enabled[i];
                widgets::toggle(g, surf, r, flag(enabled), effects(u, id));
                let title = area(h.x, r.y - 6., r.x - h.x - 110., 26.);
                g.text(surf, title, SOURCES[i], 0, LEFT, WHITE, 1.);
                let hint = match i {
                    CLAUDE => "仅导入 Claude Code 状态栏额度快照",
                    DEEPSEEK => "仅查询 api.deepseek.com 官方余额",
                    _ if u.quota.data.has(i) => "已选本机客户端 · 刷新时检查登录状态",
                    CODEX => "选择可信的 codex.exe · 需登录 ChatGPT",
                    _ => "选择可信的 agy.exe · 需登录 Google",
                };
                let status = area(h.x, r.y + 21., r.x - h.x + r.w, 21.);
                g.text(surf, status, hint, 1, LEFT, PALETTE.label, 1.);
            }
            Input => {
                let (hover, press, focus) = effects(u, id);
                g.fill(surf, r, 6., WHITE, 0.05 + 0.03 * hover + 0.02 * focus + 0.04 * press);
                g.stroke(surf, r, 6., PALETTE.focus, 0.14 + 0.14 * hover + 0.52 * focus);
                if !u.quota.editing {
                    g.text(surf, layout::edit_text(r), u.quota.secret_hint(), 0, LEFT, PALETTE.label, 1.);
                }
            }
            Choose(_) => button(g, surf, u, id, r, "选择程序", false),
            Clear => button(g, surf, u, id, r, "清除密钥", false),
            Save => button(g, surf, u, id, r, "保存配置", true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    #[test]
    fn four_toggles_and_one_masked_input_stay_clickable_after_scroll_at_each_dpi() {
        let mut u = Ui::new(Config { enable_quota: true, ..Config::default() });
        u.change_page(QUOTA_PAGE);
        for width in [560., 640., 817., 1140.] {
            u.bounds = area(0., 0., width, 420.);
            let targets = u.keyboard_targets();
            assert_eq!(targets.iter().filter(|t| matches!(t, Hit::Quota(Enable(_)))).count(), 4);
            assert_eq!(targets.iter().filter(|t| matches!(t, Hit::Quota(Input))).count(), 1);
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
        let targets = u.keyboard_targets();
        for a in [Choose(CODEX), Choose(AGY), Input, Clear, Save] {
            assert!(targets.contains(&Hit::Quota(a)));
        }
        assert!(!targets.contains(&Hit::Quota(Choose(CLAUDE))));
        assert!(!targets.contains(&Hit::Button(2)));
        assert!(!u.draft.settings_advanced);
    }
}
