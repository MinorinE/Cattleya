//! One geometry for painting, keyboard reveal and hit testing.
use super::*;
use quota_page::Action;
use widgets::{button, effects, PALETTE};
use crate::quota::SOURCES;

pub(super) struct Layout {
    pub(super) targets: Vec<(Hit, Box2)>,
    pub(super) bottom: f32,
    card: Box2,
    toggles: [Box2; SOURCES.len()],
    dividers: Vec<f32>,
    status: Box2,
}

impl Ui {
    pub(super) fn quota_layout(&self) -> Layout {
        use Action::*;
        let h = self.page_heading();
        let width = h.w.min(770.);
        let right = h.x + width;
        let card_top = h.y + h.h + 8.;
        let mut y = card_top + 10.;
        let mut targets = Vec::new();
        let mut toggles = [Box2::default(); SOURCES.len()];
        let mut dividers = Vec::with_capacity(SOURCES.len());
        let mut add = |a, r| targets.push((Hit::Quota(a), r));
        for (i, toggle) in toggles.iter_mut().enumerate() {
            let pill = area(right - 34., y + 6., 28., 14.);
            *toggle = pill;
            add(Enable(i), layout::switch_hit_rect(area(h.x, y, width, 46.), pill, None));
            dividers.push(y + 52.);
            y += 58.;
        }
        let input_y = y + 2.;
        add(Input, area(h.x, input_y, width - 88., 30.));
        add(Clear, area(right - 80., input_y, 80., 30.));
        let card_bottom = input_y + 30. + 12.;
        let card = area(h.x - 12., card_top, width + 24., card_bottom - card_top);
        let fy = self.bounds.h - FOOTER_HEIGHT + 12.;
        add(Save, area(self.bounds.w - 138., fy, 118., 32.));
        Layout {
            targets,
            bottom: card_bottom,
            card,
            toggles,
            dividers,
            status: area(16., fy, (self.bounds.w - 166.).max(80.), 32.),
        }
    }

    pub(super) fn reveal_quota(&mut self, action: Action) -> Option<Box2> {
        let (_, r) = self.quota_layout().targets.into_iter().find(|(id, _)| *id == Hit::Quota(action))?;
        if action.footer() { return Some(r); }
        let shift = self.reveal_span(r.y, r.y + r.h, 6.);
        Some(r.offset(0., shift))
    }
}

pub(super) unsafe fn draw(g: &mut Canvas, surf: &mut Surface<'_>, u: &mut Ui, footer: bool) {
    use Action::*;
    let form = u.quota_layout();
    let h = u.page_heading();
    if footer {
        if !u.quota.notice.is_empty() && form.status.w > 24. {
            let dot = area(form.status.x, form.status.y + 13., 6., 6.);
            g.fill(surf, dot, 3., PALETTE.label, 1.);
            g.text(
                surf,
                area(form.status.x + 12., form.status.y, (form.status.w - 12.).max(40.), form.status.h),
                u.quota.notice,
                1,
                LEFT,
                PALETTE.label,
                1.,
            );
        }
    } else {
        g.fill(surf, form.card, 12., PALETTE.card, 1.);
        g.stroke(surf, form.card, 12., PALETTE.line, 0.9);
        let hairline = 1. / g.s;
        for dy in &form.dividers {
            g.fill(surf, area(h.x, *dy, h.w.min(770.), hairline), 0., PALETTE.line, 0.55);
        }
    }
    for (id, r) in form.targets {
        let Hit::Quota(action) = id else { continue };
        if action.footer() != footer { continue; }
        match action {
            Enable(i) => {
                let enabled = u.quota.data.enabled[i];
                let pill = form.toggles[i];
                widgets::toggle(g, surf, pill, flag(enabled), effects(u, id));
                let title = area(h.x, pill.y - 6., pill.x - h.x - 12., 26.);
                g.text(surf, title, SOURCES[i], 0, LEFT, WHITE, 1.);
                let status = area(h.x, pill.y + 21., pill.x - h.x + pill.w, 21.);
                g.text(surf, status, u.quota.source_hint(i), 1, LEFT, PALETTE.label, 1.);
            }
            Input => {
                let (hover, press, focus) = effects(u, id);
                g.fill(surf, r, 6., WHITE, 0.05 + 0.03 * hover + 0.02 * focus + 0.04 * press);
                g.stroke(surf, r, 6., PALETTE.focus, 0.14 + 0.14 * hover + 0.52 * focus);
                if !u.quota.editing {
                    g.text(surf, layout::edit_text(r), u.quota.secret_hint(), 0, LEFT, PALETTE.label, 1.);
                }
            }
            Clear => button(g, surf, u, id, r, "清除密钥", false),
            Save => button(g, surf, u, id, r, "保存配置", true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quota::{AGY, CLAUDE, CODEX, DEEPSEEK};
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
            assert_eq!(targets.iter().filter(|t| matches!(t, Hit::Quota(_))).count(), 7);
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
        for a in [Enable(CODEX), Enable(CLAUDE), Enable(AGY), Enable(DEEPSEEK), Input, Clear, Save] {
            assert!(targets.contains(&Hit::Quota(a)));
        }
        assert_eq!(targets.iter().filter(|t| matches!(t, Hit::Quota(_))).count(), 7);
        assert!(!targets.contains(&Hit::Button(2)));
        assert!(!u.draft.settings_advanced);
    }
}
