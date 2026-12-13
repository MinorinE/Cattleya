//! Compile-time contract for list cards. A frame owns geometry and
//! identities only. Text and the mutable stores never outlive the draw call here.
use super::{inside, ActiveModule, Config, ModuleHit, ModuleLayout, ModuleView, RectF};
use super::super::layout::{card_rect_at, module_tabs};
use super::super::quota::QuotaLayout;
use windows::Win32::Foundation::{HWND, RECT};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RowAnchor {
    pub(crate) id: u64,
    pub(crate) index: usize,
}

impl ModuleView<'_> {
    pub(crate) fn row(self, module: ActiveModule, index: usize) -> Option<RowAnchor> {
        let id = match module {
            ActiveModule::Todo => self.todos.get(index)?.id,
            ActiveModule::Clipboard => self.clips.get(index)?.id,
            ActiveModule::Quota => self.quota?.rows.get(index)?.id,
            _ => return None,
        };
        Some(RowAnchor { id, index })
    }

    pub(crate) fn resolved_anchor(self, module: ActiveModule) -> Option<RowAnchor> {
        let total = match module {
            ActiveModule::Todo => self.todos.len(),
            ActiveModule::Clipboard => self.clips.len(),
            ActiveModule::Quota => self.quota?.rows.len(),
            _ => return None,
        };
        let index = self.resolve(module, total)?;
        self.row(module, index.min(total.saturating_sub(1)))
    }

    pub(crate) fn resolve(self, module: ActiveModule, total: usize) -> Option<usize> {
        let anchor = self.anchor?;
        let same = |i| self.row(module, i).is_some_and(|r| r.id == anchor.id);
        if anchor.index < total && same(anchor.index) { return Some(anchor.index); }
        Some((0..total).find(|&i| same(i)).unwrap_or(anchor.index))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CardPose {
    pub(crate) hwnd: HWND,
    pub(crate) dpi: u32,
    pub(crate) module: ActiveModule,
    pub(crate) revision: u64,
    pub(crate) quota_epoch: u64,
    pub(crate) morph: f32,
    pub(crate) depth: f32,
    pub(crate) scale: f32,
    pub(crate) size: (i32, i32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CardAction {
    pub(crate) pose: CardPose,
    pub(crate) hit: ModuleHit,
    pub(crate) object: Option<RowAnchor>,
}

impl CardAction {
    pub(crate) fn live(self, view: ModuleView<'_>) -> bool {
        use ModuleHit::*;
        if view.revision != self.pose.revision { return false; }
        match self.hit {
            Quota(_) => view.quota.is_some_and(|q| q.epoch == self.pose.quota_epoch),
            TodoInput => true,
            TodoClearCompleted => view.todos.last().is_some_and(|r| r.done),
            ClipClearUnpinned => view.clips.last().is_some_and(|r| !r.pinned),
            _ => self.object.is_some_and(|r| view.row(self.pose.module, r.index) == Some(r)),
        }
    }
}

enum Body {
    List(ModuleLayout),
    Quota(QuotaLayout),
}

pub(crate) struct CardManifest {
    pub(crate) pose: CardPose,
    pub(crate) tabs: Vec<(ActiveModule, RectF)>,
    navigation: Option<RectF>,
    layout: Body,
    field: Option<RECT>,
}

impl CardManifest {
    pub(crate) fn supports(module: ActiveModule) -> bool {
        matches!(module, ActiveModule::Todo | ActiveModule::Clipboard | ActiveModule::Quota)
    }

    pub(crate) fn prepare(c: &Config, pose: CardPose, view: ModuleView<'_>) -> Self {
        let CardPose { scale, morph, depth, module, .. } = pose;
        let card = card_rect_at(c, morph, depth, scale);
        let layout = if module == ActiveModule::Quota {
            Body::Quota(QuotaLayout::for_card(c, card, scale, morph, depth, view))
        } else {
            Body::List(ModuleLayout::for_card(c, card, scale, morph, depth, module, view))
        };
        let field = match &layout { Body::List(g) => g.input_rect(), Body::Quota(_) => None };
        let tabs: Vec<_> = module_tabs(c, card, scale).collect();
        let navigation = tabs.first().zip(tabs.last()).map(|((_, first), (_, last))|
            RectF { right: last.right, ..*first });
        Self {
            pose, tabs, navigation,
            field, layout,
        }
    }

    pub(super) fn list(&self) -> Option<&ModuleLayout> {
        if let Body::List(g) = &self.layout { Some(g) } else { None }
    }

    pub(crate) fn quota(&self) -> Option<&QuotaLayout> {
        if let Body::Quota(g) = &self.layout { Some(g) } else { None }
    }

    pub(crate) fn editor(&self) -> Option<(RECT, u32)> {
        Some((self.field?, (96.0 * self.pose.scale).round() as u32))
    }

    pub(crate) fn tab_at(&self, x: i32, y: i32) -> Option<ActiveModule> {
        self.tabs.iter().find(|(_, r)| inside(*r, x, y)).map(|(module, _)| *module)
    }

    pub(crate) fn in_navigation(&self, x: i32, y: i32) -> bool {
        self.navigation.is_some_and(|band| inside(band, x, y))
    }

    pub(crate) fn in_body(&self, x: i32, y: i32) -> bool {
        match &self.layout {
            Body::List(g) => inside(g.body, x, y),
            Body::Quota(g) => g.in_list(x, y),
        }
    }

    pub(crate) fn scroll(&self) -> (usize, usize) {
        match &self.layout {
            Body::List(g) => (g.first, g.max_scroll()),
            Body::Quota(g) => (g.first, g.max_scroll()),
        }
    }

    pub(crate) fn action(&self, x: i32, y: i32) -> Option<CardAction> {
        use ModuleHit::*;
        let hit = match &self.layout {
            Body::List(g) => g.hit_test(x, y)?,
            Body::Quota(g) => Quota(g.hit_test(x, y)?),
        };
        let object = match hit {
            TodoToggle(i) | TodoDelete(i) | ClipCopy(i) | ClipPin(i) | ClipDelete(i) =>
                Some(self.list()?.rows.get(i.checked_sub(self.list()?.first)?)?.object),
            _ => None,
        };
        Some(CardAction { pose: self.pose, hit, object })
    }
}
