//! The presented frame owns geometry and identities, never a store or its text.
use super::{details_visible, inside, ActiveModule, Config, ModuleHit, ModuleLayout, ModuleView, MusicLayout, RectF};
use super::super::layout::{card_rect_at, geometry, geometry_at, module_tabs, CompactMusic, ControlHit, Geometry};
use super::super::mail::{MailHit, MailLayout};
use super::super::notifications::{NotificationHit, NotificationLayout};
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
            ActiveModule::Shelf => self.shelf.get(index)?.id,
            ActiveModule::Clipboard => self.clips.get(index)?.id,
            ActiveModule::Quota => self.quota?.rows.get(index)?.id,
            ActiveModule::Notifications => self.notifications?.rows.get(index)?.id,
            ActiveModule::Mail => self.mail?.rows.get(index)?.id,
            _ => return None,
        };
        Some(RowAnchor { id, index })
    }

    pub(crate) fn resolved_anchor(self, module: ActiveModule) -> Option<RowAnchor> {
        let total = match module {
            ActiveModule::Todo => self.todos.len(),
            ActiveModule::Shelf => self.shelf.len(),
            ActiveModule::Clipboard => self.clips.len(),
            ActiveModule::Quota => self.quota?.rows.len(),
            ActiveModule::Notifications => self.notifications?.rows.len(),
            ActiveModule::Mail => self.mail?.rows.len(),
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
    pub(crate) peek: bool,
    pub(crate) revision: u64,
    pub(crate) epoch: u64, // media track, quota profile or notification snapshot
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
            Quota(_) => view.quota.is_some_and(|q| q.epoch == self.pose.epoch),
            Notifications(hit) => view.notifications.is_some_and(|n| n.revision == self.pose.epoch && match hit {
                NotificationHit::ClearAll => !n.rows.is_empty(),
                NotificationHit::ClearOne(id) => n.rows.iter().any(|r| r.id == id),
                NotificationHit::Activate(id) => n.rows.iter().any(|r| r.id == id && r.target.is_some()),
            }),
            Mail(hit) => view.mail.is_some_and(|m| m.revision == self.pose.epoch && match hit {
                MailHit::Refresh | MailHit::Configure => true,
                MailHit::Copy(id) => m.rows.iter().any(|r| r.id == id),
                MailHit::Open(Some(id)) => m.rows.iter().any(|r| r.id == id && r.can_open),
                MailHit::Open(None) => m.can_open,
            }),
            ShelfClear => !view.shelf.is_empty(),
            TodoInput => true,
            TodoClearCompleted => view.todos.last().is_some_and(|r| r.done),
            ClipClearUnpinned => view.clips.last().is_some_and(|r| !r.pinned),
            _ => self.object.is_some_and(|r| view.row(self.pose.module, r.index) == Some(r)),
        }
    }
}

pub(in crate::render) enum Body {
    Music(CompactMusic),
    DeepMusic(MusicLayout),
    List(ModuleLayout),
    Quota(QuotaLayout),
    Notifications(NotificationLayout),
    Mail(MailLayout),
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) enum WheelRegion {
    #[default]
    Pages,
    List,
}

pub(crate) struct CardManifest {
    pub(crate) pose: CardPose,
    pub(crate) bounds: RECT,
    pub(crate) tabs: Vec<(ActiveModule, RectF)>,
    pub(crate) progress: Option<RECT>,
    pub(in crate::render) geometry: Geometry,
    pub(in crate::render) slot: Geometry,
    pub(in crate::render) body: Body,
    navigation: Option<RectF>,
}

impl CardManifest {
    pub(crate) fn prepare(c: &Config, pose: CardPose, view: ModuleView<'_>) -> Self {
        use ActiveModule::*;
        let CardPose { scale: s, morph, depth, module, .. } = pose;
        let bounds = card_rect_at(c, morph, depth, s);
        let geometry = geometry(c, bounds, morph, depth, s, pose.peek);
        let open = if c.dock_mode.is_mini() { 1.0 } else { morph.max(0.60) };
        let slot = if open == morph { geometry } else { geometry_at(c, open, depth, s, pose.peek) };
        let body = match module {
            Music if depth >= 0.5 => Body::DeepMusic(MusicLayout::for_card(c, bounds, s)),
            Music => Body::Music(CompactMusic::new(c, &slot, s)),
            Todo | Clipboard | Shelf => Body::List(ModuleLayout::for_card(c, bounds, s, morph, depth, module, view)),
            Quota => Body::Quota(QuotaLayout::for_card(c, bounds, s, morph, depth, view)),
            Notifications => Body::Notifications(NotificationLayout::for_card(c, bounds, s, morph, depth, view)),
            Mail => Body::Mail(MailLayout::for_card(c, bounds, s, morph, depth, view)),
        };
        let progress = match &body {
            Body::Music(g) => Some(g.progress_rect(c.card_style, s)),
            Body::DeepMusic(g) => Some(g.progress_rect()),
            _ => None,
        }.filter(|r| c.progress_enabled && morph >= 0.90 && r.right - r.left > 1 && r.bottom > r.top);
        let tabs: Vec<_> = if pose.peek { Vec::new() } else { module_tabs(c, bounds, s).collect() };
        let navigation = tabs.first().zip(tabs.last()).map(|((_, first), (_, last))|
            RectF { right: last.right, ..*first });
        Self { pose, bounds, tabs, progress, geometry, slot, body, navigation }
    }

    #[cfg(test)]
    pub(crate) fn sample(c: &Config, module: ActiveModule, s: f32, morph: f32, depth: f32, view: ModuleView<'_>) -> Self {
        let size = crate::render::physical_size(c, s);
        Self::prepare(c, CardPose {
            hwnd: HWND::default(), module, peek: view.peek, dpi: (96.0 * s / c.card_scale).round() as u32, revision: view.revision,
            epoch: match module {
                ActiveModule::Quota => view.quota.map_or(0, |q| q.epoch),
                ActiveModule::Notifications => view.notifications.map_or(0, |n| n.revision),
                ActiveModule::Mail => view.mail.map_or(0, |m| m.revision),
                _ => 0,
            },
            scale: s, morph, depth, size: (size.cx, size.cy),
        }, view)
    }

    pub(crate) fn editor(&self) -> Option<(RECT, u32)> {
        let Body::List(g) = &self.body else { return None };
        Some((g.input_rect()?, (96.0 * self.pose.scale).round() as u32))
    }

    pub(crate) fn control(&self, x: i32, y: i32) -> Option<ControlHit> {
        if self.pose.morph < 0.90 { return None; }
        if let Some(&(module, _)) = self.tabs.iter().find(|(_, r)| inside(*r, x, y)) {
            return Some(ControlHit::Module(module));
        }
        match &self.body {
            Body::Music(g) => g.hit_test(x, y),
            Body::DeepMusic(g) => g.hit_test(x, y),
            _ => None,
        }
    }

    pub(crate) fn contains(&self, c: &Config, x: i32, y: i32) -> bool {
        crate::render::contains_card(c, self.bounds, self.pose.morph, self.pose.scale, x, y)
    }

    pub(crate) fn wheel(&self, c: &Config, x: i32, y: i32) -> Option<WheelRegion> {
        use WheelRegion::*;
        if self.pose.morph < 0.90 || self.tabs.is_empty() || c.click_through
            || !self.contains(c, x, y) {
            return None;
        }
        // L2 always pages, even over a quick-list row. Only the L3 viewport scrolls.
        if self.pose.depth < 0.5 || self.navigation.is_some_and(|band| inside(band, x, y)) {
            return Some(Pages);
        }
        let list = match &self.body {
            Body::Music(_) | Body::DeepMusic(_) => return Some(Pages),
            Body::Notifications(g) if !g.in_list(x, y) => return Some(Pages),
            Body::Notifications(_) => true,
            Body::Mail(g) if !g.in_list(x, y) => return Some(Pages),
            Body::Mail(_) => true,
            Body::List(g) => inside(g.list, x, y),
            Body::Quota(g) => g.in_list(x, y),
        };
        (list && details_visible(self.pose.depth)).then_some(List)
    }

    pub(crate) fn track_at(&self, x: i32, y: i32) -> Option<RECT> {
        self.progress.filter(|r| details_visible(self.pose.depth)
            && x >= r.left && x < r.right && y >= r.top && y < r.bottom)
    }

    pub(crate) fn scroll(&self) -> (usize, usize) {
        match &self.body {
            Body::List(g) => (g.first, g.max_scroll()),
            Body::Quota(g) => (g.first, g.max_scroll()),
            Body::Notifications(g) => (g.first, g.max_scroll()),
            Body::Mail(g) => (g.first, g.max_scroll()),
            _ => (0, 0),
        }
    }

    pub(crate) fn action(&self, x: i32, y: i32) -> Option<CardAction> {
        use ModuleHit::*;
        let (hit, object) = match &self.body {
            Body::List(g) => {
                let hit = g.hit_test(x, y)?;
                let object = match hit {
                    TodoToggle(i) | TodoDelete(i) | ClipCopy(i) | ClipPin(i) | ClipDelete(i)
                    | ShelfCopy(i) | ShelfDelete(i) =>
                        Some(g.rows[i - g.first].object),
                    _ => None,
                };
                (hit, object)
            }
            Body::Quota(g) => (Quota(g.hit_test(x, y)?), None),
            Body::Notifications(g) => (Notifications(g.hit_test(x, y)?), None),
            Body::Mail(g) => (Mail(g.hit_test(x, y)?), None),
            _ => return None,
        };
        Some(CardAction { pose: self.pose, hit, object })
    }
}
