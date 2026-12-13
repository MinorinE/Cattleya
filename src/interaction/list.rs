//! Module snapshots, row actions, inline todo editing and wheel routing.
use std::time::{Duration, Instant};
use windows::core::Result;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, IsWindowVisible, WHEEL_DELTA};

use crate::frame::redraw;
use crate::render::{self, ActiveModule, CardAction, CardManifest, CardPose, ModuleHit, ModuleView, RowAnchor};
use crate::win32::mouse_xy;
use crate::{config, inline_edit, log, warn, ClipboardStore, TodoStore, CLIPBOARD, CONFIG, RENDERER, TODOS};
use super::hit::contains;
use super::{frame_config, is_dragging, pointer_busy, DEEP, DEEP_T, LIST, MODULE, MORPH};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WheelRegion {
    #[default]
    Pages,
    List,
}

fn wheel_region(
    c: &config::Config, s: f32, morph: f32, deep: bool, depth: f32, module: ActiveModule, p: POINT,
    card: Option<&CardManifest>,
) -> Option<WheelRegion> {
    if c.click_through || !c.toolbox_enabled() || morph < 0.90
        || !render::contains(c, morph, depth, s, p.x, p.y) {
        return None;
    }
    if CardManifest::supports(module) {
        // Both quick and deep content own even the final detent. Only the
        // visible navigation band above the body is a page switch.
        let card = card?;
        if card.in_navigation(p.x, p.y) { return Some(WheelRegion::Pages); }
        return (card.in_body(p.x, p.y) && render::details_visible(card.pose.depth))
            .then_some(WheelRegion::List);
    }
    // Treat the complete header band (including gaps between tabs) as a pager.
    // The legacy notifications toolbar is not part of the scrollable viewport.
    if !deep || depth < 0.5 { return Some(WheelRegion::Pages); }
    let list = match module {
        ActiveModule::Music => false,
        ActiveModule::Todo | ActiveModule::Clipboard | ActiveModule::Quota => return None,
        ActiveModule::Notifications => render::NotificationLayout::new(c, s, morph, depth, ModuleView::default())
            .in_list(p.x, p.y),
    };
    Some(if list { WheelRegion::List } else { WheelRegion::Pages })
}

#[derive(Clone, Copy, Default)]
pub(super) struct ListState {
    pub(super) revision: u64,
    todo: Option<RowAnchor>,
    clipboard: Option<RowAnchor>,
    quota: Option<RowAnchor>,
    scroll: usize,
    wheel: i32,
    wheel_region: WheelRegion,
    hovered: Option<ModuleHit>,
    copied: Option<(usize, Instant)>,
}

impl ListState {
    fn anchor(&self, module: ActiveModule) -> Option<RowAnchor> {
        match module {
            ActiveModule::Todo => self.todo,
            ActiveModule::Clipboard => self.clipboard,
            ActiveModule::Quota => self.quota,
            _ => None,
        }
    }

    fn remember(&mut self, module: ActiveModule, row: Option<RowAnchor>) {
        match module {
            ActiveModule::Todo => self.todo = row,
            ActiveModule::Clipboard => self.clipboard = row,
            ActiveModule::Quota => self.quota = row,
            _ => {}
        }
    }

    fn detents(&mut self, region: WheelRegion, delta: i32) -> isize {
        if self.wheel_region != region {
            self.wheel_region = region;
            self.wheel = 0;
        }
        let sum = self.wheel + delta;
        self.wheel = sum % WHEEL_DELTA as i32;
        -(sum / WHEEL_DELTA as i32) as isize
    }

    fn page_by(&mut self, c: &config::Config, module: ActiveModule, delta: i32) -> Option<ActiveModule> {
        let steps = self.detents(WheelRegion::Pages, delta);
        if steps == 0 || !c.toolbox_enabled() { return None; }
        // Coalesced input must not skip an entire page in a single message.
        let mut order = ActiveModule::ORDER;
        if steps < 0 { order.reverse(); }
        let index = order.iter().position(|&item| item == module)?;
        order.into_iter().cycle().skip(index + 1).take(order.len() - 1)
            .find(|item| item.enabled(c))
    }

    fn scroll_by(&mut self, delta: i32, max: usize) -> bool {
        let steps = self.detents(WheelRegion::List, delta);
        let old = self.scroll;
        self.scroll = old.min(max).saturating_add_signed(steps).min(max);
        if self.scroll == old { return false; }
        self.hovered = None;
        true
    }

    fn copy_result(&mut self, index: usize, ok: bool, now: Instant) -> bool {
        let previous = self.copied;
        self.copied = ok.then(|| (index, now + Duration::from_millis(900)));
        previous != self.copied
    }

    fn deadline(&mut self, now: Instant) -> Option<Instant> {
        self.copied = self.copied.filter(|(_, end)| *end > now);
        self.copied.map(|(_, end)| end)
    }
}

// Snapshot the backing vectors, not their strings. Do not keep a RefCell
// borrow across DirectWrite, Win32 window messages or clipboard callbacks.
pub(crate) fn with_module_view<T>(draw: impl FnOnce(ModuleView<'_>) -> T) -> T {
    let module = MODULE.get();
    if module == ActiveModule::Music { return draw(ModuleView::default()); }
    let todos = if module == ActiveModule::Todo {
        TODOS.with(|slot| slot.borrow().as_ref().map(TodoStore::snapshot))
    } else { None };
    let clips = (module == ActiveModule::Clipboard)
        .then(|| CLIPBOARD.with(|slot| slot.borrow().snapshot()));
    let quota = if module == ActiveModule::Quota {
        crate::QUOTA.with(|slot| slot.borrow().as_ref().map(crate::quota::Quota::snapshot))
    } else { None };
    let notifications = if module == ActiveModule::Notifications {
        crate::NOTIFICATIONS.with(|slot| slot.try_borrow().ok()
            .and_then(|s| s.as_ref().map(crate::notifications::Notifications::snapshot)))
    } else { None };
    let state = LIST.get();
    draw(ModuleView {
        notifications: notifications.as_deref(),
        notification_badge: None, activity: None,
        quota: quota.as_deref(),
        todos: todos.as_deref().map(Vec::as_slice).unwrap_or_default(),
        clips: clips.as_deref().map(Vec::as_slice).unwrap_or_default(),
        anchor: state.anchor(module), card: None, save_failed: inline_edit::save_failed(),
        revision: state.revision, scroll: state.scroll,
        hovered: state.hovered, copied: state.copied.map(|(index, _)| index),
    })
}

pub(super) unsafe fn presented<T>(hwnd: HWND, f: impl FnOnce(&CardManifest) -> T) -> Option<T> {
    let module = MODULE.get();
    if !CardManifest::supports(module) || crate::notice::active() || crate::FULLSCREEN_HIDDEN.get()
        || !IsWindowVisible(hwnd).as_bool() || is_dragging() || super::settling()
        || super::RESIZING.get().is_some() || MORPH.get() < 0.90 {
        return None;
    }
    let dpi = GetDpiForWindow(hwnd);
    let mut client = RECT::default();
    if dpi == 0 || GetClientRect(hwnd, &mut client).is_err() { return None; }
    let scale = CONFIG.with(|slot| {
        let c = slot.try_borrow().ok()?;
        (!c.click_through && module.enabled(&c)).then(|| render::effective_scale(&c, dpi))
    })?;
    let pose = CardPose {
        quota_epoch: if module == ActiveModule::Quota {
            crate::QUOTA.with(|slot| Some(slot.try_borrow().ok()?.as_ref()?.epoch()))?
        } else { 0 },
        hwnd, dpi, module, scale, size: (client.right, client.bottom),
        revision: LIST.get().revision, morph: MORPH.get(), depth: DEEP_T.get(),
    };
    RENDERER.with(|slot| {
        let renderer = slot.try_borrow().ok()?;
        let card = renderer.as_ref()?.presented_card(pose)?;
        Some(f(card))
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ListPress {
    Tab(CardPose, ActiveModule),
    QuotaEntry(ActiveModule, u64), // other cards still own their navigation bar
    Row(CardAction),
    Other(ModuleHit, u64),
}

impl ListPress {
    pub(super) fn on_card(card: &CardManifest, x: i32, y: i32) -> Option<Self> {
        if let Some(tab) = card.tab_at(x, y) { return Some(Self::Tab(card.pose, tab)); }
        if !render::details_visible(card.pose.depth) { return None; }
        card.action(x, y).map(Self::Row)
    }

    pub(super) unsafe fn valid(self, hwnd: HWND, x: i32, y: i32) -> bool {
        if inline_edit::is_open() { return false; }
        if let Self::QuotaEntry(from, revision) = self {
            return from == MODULE.get() && revision == LIST.get().revision
                && IsWindowVisible(hwnd).as_bool() && !crate::FULLSCREEN_HIDDEN.get()
                && CONFIG.with(|s| !s.borrow().click_through && s.borrow().enable_quota)
                && super::hit::control_at(hwnd, x, y) == Some(render::ControlHit::Module(ActiveModule::Quota));
        }
        if let Self::Other(hit, revision) = self {
            return revision == LIST.get().revision && module_hit(hwnd, x, y) == Some(hit);
        }
        if presented(hwnd, |card| Self::on_card(card, x, y)).flatten() != Some(self) {
            return false;
        }
        match self {
            Self::Tab(_, tab) => CONFIG.with(|slot| tab.enabled(&slot.borrow())),
            Self::Row(action) => with_module_view(|view| action.live(view)),
            Self::Other(..) | Self::QuotaEntry(..) => false,
        }
    }
}

fn with_notifications<T>(
    c: &config::Config, dpi: u32, f: impl FnOnce(render::NotificationLayout<'_>) -> T,
) -> T {
    with_module_view(|view| f(render::NotificationLayout::new(c, render::effective_scale(c, dpi),
        MORPH.get(), DEEP_T.get(), view)))
}

fn max_scroll(c: &config::Config, dpi: u32) -> usize {
    match MODULE.get() {
        ActiveModule::Notifications => with_notifications(c, dpi, |layout| layout.max_scroll()),
        _ => 0,
    }
}

pub(crate) fn list_changed(reset: bool) {
    let previous = LIST.get();
    let module = MODULE.get();
    let mut next = ListState {
        todo: previous.todo, clipboard: previous.clipboard, quota: previous.quota,
        revision: previous.revision.wrapping_add(1),
        scroll: if reset { 0 } else { previous.scroll },
        ..Default::default()
    };
    if previous.anchor(module).is_some() {
        next.remember(module, with_module_view(|view| view.resolved_anchor(module)));
    }
    LIST.set(next);
}

pub(crate) fn release_disabled(c: &config::Config) {
    let mut state = LIST.get();
    if !c.enable_todo { state.todo = None; }
    if !c.enable_quota { state.quota = None; }
    if !c.enable_clipboard { state.clipboard = None; }
    LIST.set(state);
}

pub(crate) fn list_deadline(c: &config::Config, dpi: u32) -> Option<Instant> {
    let mut state = LIST.get();
    if state.scroll > 0 && !CardManifest::supports(MODULE.get()) {
        state.scroll = state.scroll.min(max_scroll(c, dpi));
    }
    let end = state.deadline(Instant::now());
    LIST.set(state);
    end
}

fn todo_change(edit: impl FnOnce(&mut TodoStore) -> std::io::Result<bool>) -> bool {
    let changed = TODOS.with(|slot| slot.borrow_mut().as_mut().map(edit));
    match changed {
        Some(Ok(true)) => true,
        Some(Err(err)) => {
            log(format_args!("WARN saving todo: {err}"));
            false
        }
        _ => false,
    }
}

pub(crate) fn submit_todo(text: &str) -> bool {
    if !todo_change(|todos| todos.add(text)) { return false; }
    list_changed(true);
    true
}

pub(crate) fn apply_list_action(hit: ModuleHit) -> bool {
    use ModuleHit::*;
    let changed = match hit {
        TodoToggle(i) => todo_change(|todos| todos.toggle(i)),
        TodoDelete(i) => todo_change(|todos| todos.remove(i)),
        TodoClearCompleted => todo_change(TodoStore::clear_completed),
        ClipCopy(i) => {
            let revision = LIST.get().revision;
            let ok = CLIPBOARD.with(|slot| ClipboardStore::copy(slot, i));
            let mut state = LIST.get();
            if state.revision != revision { return false; }
            let repaint = state.copy_result(i, ok, Instant::now());
            LIST.set(state);
            return repaint;
        }
        ClipPin(i) => CLIPBOARD.with(|slot| slot.borrow_mut().toggle_pin(i)),
        ClipDelete(i) => CLIPBOARD.with(|slot| slot.borrow_mut().remove(i)),
        ClipClearUnpinned => CLIPBOARD.with(|slot| slot.borrow_mut().clear_unpinned()),
        Notifications(action) => {
            use render::NotificationHit::*;
            let mut target = None;
            let changed = crate::NOTIFICATIONS.with(|slot| {
                let mut state = slot.borrow_mut();
                let Some(history) = state.as_mut() else { return false };
                let before = history.snapshot().revision;
                match action {
                    Activate(id) => target = history.snapshot().rows.iter()
                        .find(|r| r.id == id).and_then(|r| r.target),
                    ClearOne(id) => history.remove(id),
                    ClearAll => history.clear(),
                }
                history.snapshot().revision != before
            });
            // SetForegroundWindow can synchronously re-enter the main window.
            if let Some(window) = target { window.activate(); }
            changed
        }
        Quota(render::QuotaHit::Refresh) => crate::refresh_quota(),
        // Native focus changes are handled after capture is released, outside model mutations.
        Quota(render::QuotaHit::Configure) | TodoInput => return false,
    };
    if changed { list_changed(false); }
    changed
}

fn can_edit(module: ActiveModule, deep: bool, dragging: bool) -> bool {
    module == ActiveModule::Todo && deep && !dragging
}

unsafe fn edit_position(hwnd: HWND) -> Result<Option<(RECT, u32)>> {
    if !can_edit(MODULE.get(), DEEP.get(), is_dragging()) || !render::details_visible(DEEP_T.get()) {
        return Ok(None);
    }
    let Some((mut r, dpi)) = presented(hwnd, CardManifest::editor).flatten() else {
        return Ok(None);
    };
    let mut origin = POINT::default();
    ClientToScreen(hwnd, &mut origin).ok()?;
    r.left += origin.x;
    r.right += origin.x;
    r.top += origin.y;
    r.bottom += origin.y;
    Ok(Some((r, dpi)))
}

pub(super) unsafe fn open_todo_input(hwnd: HWND) -> Result<()> {
    let Some((r, dpi)) = edit_position(hwnd)? else { return Ok(()); };
    if TODOS.with(|slot| slot.borrow().is_none()) {
        crate::select_module(ActiveModule::Todo);
        if TODOS.with(|slot| slot.borrow().is_none()) { return Ok(()); }
    }
    let colors = RENDERER.with(|slot| slot.try_borrow().ok()
        .and_then(|renderer| renderer.as_ref().map(render::Renderer::input_colors)));
    if let Some((bg, fg)) = colors {
        inline_edit::open(hwnd, r, bg, fg, dpi)?;
    }
    Ok(())
}

// An input opened mid-animation must follow the moving field, not its final
// destination. Only a live EDIT pays for ClientToScreen.
pub(crate) unsafe fn sync_inline(hwnd: HWND) -> Result<()> {
    if !inline_edit::is_open() { return Ok(()); }
    match edit_position(hwnd)? {
        Some((r, dpi)) => inline_edit::reposition(r, dpi),
        None => { inline_edit::suspend(); Ok(()) }
    }
}

pub(super) unsafe fn module_hit(hwnd: HWND, x: i32, y: i32) -> Option<ModuleHit> {
    if crate::notice::active() { return None; }
    if MODULE.get() == ActiveModule::Music || MORPH.get() < 0.90 || !render::details_visible(DEEP_T.get()) {
        return None;
    }
    if CardManifest::supports(MODULE.get()) {
        return presented(hwnd, |card| card.action(x, y).map(|a| a.hit)).flatten();
    }
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return None; }
    CONFIG.with(|slot| {
        let c = slot.borrow();
        if !contains(&c, render::effective_scale(&c, dpi), x, y) { return None; }
        match MODULE.get() {
            ActiveModule::Notifications => with_notifications(&c, dpi, |layout| layout.hit_test(x, y))
                .map(ModuleHit::Notifications),
            _ => None,
        }
    })
}

pub(super) fn hover_list(hovered: Option<ModuleHit>) -> bool {
    let mut state = LIST.get();
    if state.hovered == hovered { return false; }
    state.hovered = hovered;
    LIST.set(state);
    true
}

pub(super) fn reset_wheel() {
    LIST.set(ListState { wheel: 0, ..LIST.get() });
}

pub(super) unsafe fn route_wheel(hwnd: HWND, w: WPARAM, l: LPARAM) {
    if pointer_busy() || crate::notice::active() || inline_edit::is_open() {
        reset_wheel();
        return;
    }
    let dpi = GetDpiForWindow(hwnd);
    let (x, y) = mouse_xy(l);
    let mut p = POINT { x, y };
    if dpi == 0 || !ScreenToClient(hwnd, &mut p).as_bool() {
        reset_wheel();
        return;
    }
    let c = frame_config();
    let s = render::effective_scale(&c, dpi);
    let module = MODULE.get();
    let delta = (w.0 >> 16) as i16 as i32;
    let route = |card: Option<&CardManifest>| wheel_region(&c, s, MORPH.get(), DEEP.get(), DEEP_T.get(), module, p, card);
    let (region, range) = if CardManifest::supports(module) {
        let Some(pair) = presented(hwnd, |card| (route(Some(card)), Some(card.scroll()))) else {
            reset_wheel();
            return;
        };
        pair
    } else { (route(None), None) };
    match region {
        None => reset_wheel(),
        Some(WheelRegion::List) => scroll_list(hwnd, &c, dpi, p, delta, range),
        Some(WheelRegion::Pages) => {
            let mut state = LIST.get();
            let next = state.page_by(&c, module, delta);
            LIST.set(state);
            if let Some(next) = next {
                crate::select_module(next);
                // Selection resets the list, but the same paging gesture can continue.
                LIST.set(ListState { wheel: state.wheel, ..LIST.get() });
                hover_list(module_hit(hwnd, p.x, p.y));
                warn("wheel switch module", redraw(hwnd));
            }
        }
    }
}

unsafe fn scroll_list(
    hwnd: HWND, c: &config::Config, dpi: u32, p: POINT, delta: i32, range: Option<(usize, usize)>,
) {
    let mut state = LIST.get();
    let changed = if let Some((first, max)) = range {
        state.scroll = first;
        let moved = state.scroll_by(delta, max);
        if moved {
            let module = MODULE.get();
            let row = with_module_view(|view| view.row(module, state.scroll));
            state.remember(module, row);
            state.revision = state.revision.wrapping_add(1);
        }
        moved
    } else {
        state.scroll_by(delta, max_scroll(c, dpi))
    };
    LIST.set(state);
    if changed {
        hover_list(module_hit(hwnd, p.x, p.y));
        warn("scroll list", redraw(hwnd));
    }
}

#[cfg(test)]
mod tests;
