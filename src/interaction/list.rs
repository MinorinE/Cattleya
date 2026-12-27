//! Module snapshots, row actions, inline todo editing and wheel routing.
use std::time::{Duration, Instant};
use windows::core::Result;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, IsWindowVisible, WHEEL_DELTA};

use crate::frame::redraw;
use crate::render::{self, ActiveModule, CardAction, CardManifest, CardPose, ControlHit,
    ModuleHit, ModuleView, RowAnchor, WheelRegion};
use crate::win32::mouse_xy;
use crate::{config, inline_edit, log, warn, ClipboardStore, TodoStore, CLIPBOARD, CONFIG, RENDERER, TODOS};
use super::{is_dragging, pointer_busy, DEEP, DEEP_T, LIST, MODULE, MORPH};

#[derive(Clone, Copy, Default)]
pub(super) struct ListState {
    pub(super) revision: u64,
    todo: Option<RowAnchor>,
    pub(super) shelf: Option<RowAnchor>,
    clipboard: Option<RowAnchor>,
    quota: Option<RowAnchor>,
    notifications: Option<RowAnchor>,
    mail: Option<RowAnchor>,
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
            ActiveModule::Shelf => self.shelf,
            ActiveModule::Clipboard => self.clipboard,
            ActiveModule::Quota => self.quota,
            ActiveModule::Notifications => self.notifications,
            ActiveModule::Mail => self.mail,
            _ => None,
        }
    }

    fn remember(&mut self, module: ActiveModule, row: Option<RowAnchor>) {
        match module {
            ActiveModule::Todo => self.todo = row,
            ActiveModule::Shelf => self.shelf = row,
            ActiveModule::Clipboard => self.clipboard = row,
            ActiveModule::Quota => self.quota = row,
            ActiveModule::Notifications => self.notifications = row,
            ActiveModule::Mail => self.mail = row,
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

    fn page_by(&mut self, card: &CardManifest, delta: i32) -> Option<ActiveModule> {
        let steps = self.detents(WheelRegion::Pages, delta);
        if steps == 0 { return None; }
        // One step through the displayed tabs, including coalesced detents.
        let i = card.tabs.iter().position(|&(module, _)| module == card.pose.module)?;
        let n = card.tabs.len();
        let next = if steps < 0 { i + n - 1 } else { i + 1 };
        Some(card.tabs[next % n].0)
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
    let shelf = (module == ActiveModule::Shelf).then(|| crate::shelf::ROWS.with(|s| s.borrow().clone()));
    let todos = if module == ActiveModule::Todo {
        TODOS.with(|slot| slot.borrow().as_ref().map(TodoStore::snapshot))
    } else { None };
    let clips = (module == ActiveModule::Clipboard)
        .then(|| CLIPBOARD.with(|slot| slot.borrow().snapshot()));
    let quota = if module == ActiveModule::Quota {
        crate::QUOTA.with(|slot| slot.borrow().as_ref().map(crate::quota::Quota::snapshot))
    } else { None };
    let mail = (module == ActiveModule::Mail).then(crate::mail::snapshot).flatten();
    let notifications = if module == ActiveModule::Notifications {
        crate::NOTIFICATIONS.with(|slot| slot.try_borrow().ok()
            .and_then(|s| s.as_ref().map(crate::notifications::Notifications::snapshot)))
    } else { None };
    let state = LIST.get();
    draw(ModuleView {
        shelf: shelf.as_deref().map(Vec::as_slice).unwrap_or_default(), drop_hover: false,
        notifications: notifications.as_deref(), mail: mail.as_deref(),
        notification_badge: None, activity: None, peek: false,
        quota: quota.as_deref(),
        todos: todos.as_deref().map(Vec::as_slice).unwrap_or_default(),
        clips: clips.as_deref().map(Vec::as_slice).unwrap_or_default(),
        anchor: state.anchor(module), save_failed: inline_edit::save_failed(),
        revision: state.revision, scroll: state.scroll,
        hovered: state.hovered, copied: state.copied.map(|(index, _)| index),
    })
}

pub(super) unsafe fn presented<T>(hwnd: HWND, f: impl FnOnce(&CardManifest) -> T) -> Option<T> {
    let (module, peek) = super::shown_page();
    if super::DROP_HOVER.get() || crate::notice::active() || crate::FULLSCREEN_HIDDEN.get()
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
        epoch: match module {
            ActiveModule::Mail => crate::mail::snapshot()?.revision,
            ActiveModule::Quota => crate::QUOTA.with(|s| Some(s.try_borrow().ok()?.as_ref()?.epoch()))?,
            ActiveModule::Notifications => crate::NOTIFICATIONS.with(|s|
                Some(s.try_borrow().ok()?.as_ref()?.snapshot().revision))?,
            ActiveModule::Music => crate::smtc::shared_snapshot().1.map_or(0, |m| m.track_id),
            _ => 0,
        },
        hwnd, dpi, module, peek, scale, size: (client.right, client.bottom),
        revision: LIST.get().revision, morph: MORPH.get(), depth: DEEP_T.get(),
    };
    RENDERER.with(|slot| {
        let renderer = slot.try_borrow().ok()?;
        let card = renderer.as_ref()?.presented_card(pose)?;
        Some(f(card))
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum CardTarget {
    Control(CardPose, ControlHit),
    Row(CardAction),
}

impl CardTarget {
    pub(super) fn on_card(card: &CardManifest, x: i32, y: i32) -> Option<Self> {
        if let Some(hit) = card.control(x, y) {
            return (matches!(hit, ControlHit::Module(_)) || render::details_visible(card.pose.depth))
                .then_some(Self::Control(card.pose, hit));
        }
        if !render::details_visible(card.pose.depth) { return None; }
        card.action(x, y).map(Self::Row)
    }

    pub(super) fn playback(self) -> Option<render::ControlButton> {
        match self {
            Self::Control(_, ControlHit::Playback(button)) => Some(button),
            _ => None,
        }
    }

    pub(super) unsafe fn valid(self, hwnd: HWND, x: i32, y: i32) -> bool {
        if target_at(hwnd, x, y) != Some(self) { return false; }
        if inline_edit::is_open() && !matches!(self, Self::Row(a) if a.object.is_some()) { return false; }
        match self {
            Self::Control(_, ControlHit::Module(tab)) => CONFIG.with(|slot| tab.enabled(&slot.borrow())),
            Self::Control(pose, _) => crate::smtc::shared_snapshot().1.is_some_and(|m| m.track_id == pose.epoch),
            Self::Row(action) => with_module_view(|view| action.live(view)),
        }
    }
}

pub(crate) fn list_changed(reset: bool) {
    let previous = LIST.get();
    let module = MODULE.get();
    let mut next = ListState {
        todo: previous.todo, clipboard: previous.clipboard, quota: previous.quota,
        notifications: previous.notifications, shelf: previous.shelf, mail: previous.mail,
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
    if !c.enable_shelf { state.shelf = None; }
    if !c.enable_clipboard { state.clipboard = None; }
    if !c.enable_notifications { state.notifications = None; }
    if !c.enable_mail { state.mail = None; }
    LIST.set(state);
}

pub(crate) fn list_deadline() -> Option<Instant> {
    let mut state = LIST.get();
    let end = state.deadline(Instant::now());
    LIST.set(state);
    end
}

fn todo_change(edit: impl FnOnce(&mut TodoStore) -> std::io::Result<bool>) -> bool {
    let changed = TODOS.with(|slot| slot.borrow_mut().as_mut().map(edit));
    match changed {
        Some(Ok(true)) => true,
        Some(Err(err)) => {
            if err.kind() == std::io::ErrorKind::WouldBlock { list_changed(false); }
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

// A click on an existing todo keeps its original row until mouse-up. Saving
// inserts at index zero, so resolve the frozen ID, not the newly occupied slot.
pub(super) unsafe fn release_row(action: CardAction) -> Option<ModuleHit> {
    if !inline_edit::is_open() { return Some(action.hit); }
    let row = action.object?;
    if !inline_edit::finish(false) { return None; }
    let index = TODOS.with(|slot| slot.borrow().as_ref()?.items().iter().position(|r| r.id == row.id))?;
    match action.hit {
        ModuleHit::TodoToggle(_) => Some(ModuleHit::TodoToggle(index)),
        ModuleHit::TodoDelete(_) => Some(ModuleHit::TodoDelete(index)),
        _ => None,
    }
}

pub(crate) fn apply_list_action(hit: ModuleHit) -> bool {
    use ModuleHit::*;
    let changed = match hit {
        TodoToggle(i) => todo_change(|todos| todos.toggle(i)),
        TodoDelete(i) => todo_change(|todos| todos.remove(i)),
        TodoClearCompleted => todo_change(TodoStore::clear_completed),
        ClipCopy(i) | ShelfCopy(i) => {
            let revision = LIST.get().revision;
            let ok = if matches!(hit, ShelfCopy(_)) {
                let Some(hwnd) = crate::MAIN_HWND.get() else { return false };
                let bytes = crate::shelf::ROWS.with(|slot| slot.borrow().get(i).map(|r| r.item.unicode()));
                let cf = windows::Win32::System::Ole::CF_UNICODETEXT;
                bytes.is_some_and(|b| crate::clipboard::write_clipboard(hwnd, cf.0.into(), &b).is_some())
            } else { CLIPBOARD.with(|slot| ClipboardStore::copy(slot, i)) };
            let mut state = LIST.get();
            if state.revision != revision { return false; }
            let repaint = state.copy_result(i, ok, Instant::now());
            LIST.set(state);
            return repaint;
        }
        ShelfDelete(i) => crate::shelf::ROWS.with(|slot| slot.borrow().get(i).map(|r| r.id))
            .is_some_and(crate::shelf::remove),
        ShelfClear => crate::shelf::clear(),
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
                        .find(|r| r.id == id).and_then(|r| r.target.clone()),
                    ClearOne(id) => history.remove(id),
                    ClearAll => history.clear(),
                }
                history.snapshot().revision != before
            });
            // SetForegroundWindow can synchronously re-enter the main window.
            if let Some(target) = target { target.activate(); }
            changed
        }
        Mail(render::MailHit::Refresh) => crate::mail::refresh(),
        Mail(render::MailHit::Copy(id)) => crate::mail::copy(id),
        Mail(render::MailHit::Open(id)) => crate::mail::open(id),
        Mail(render::MailHit::Configure) => return false,
        Quota(render::QuotaHit::Refresh) => crate::refresh_quota(true),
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
    if crate::updater::installing() { return Ok(()); }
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

pub(super) unsafe fn target_at(hwnd: HWND, x: i32, y: i32) -> Option<CardTarget> {
    presented(hwnd, |card| {
        if !CONFIG.with(|s| card.contains(&s.borrow(), x, y)) { return None; }
        CardTarget::on_card(card, x, y)
    }).flatten()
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
    let (x, y) = mouse_xy(l);
    let mut p = POINT { x, y };
    if !ScreenToClient(hwnd, &mut p).as_bool() { reset_wheel(); return; }
    let delta = (w.0 >> 16) as i16 as i32;
    let mut state = LIST.get();
    let mut next = None;
    let mut moved = false;
    let routed = presented(hwnd, |card| {
        match CONFIG.with(|s| card.wheel(&s.borrow(), p.x, p.y))? {
            WheelRegion::Pages => next = state.page_by(card, delta),
            WheelRegion::List => {
                let (first, max) = card.scroll();
                state.scroll = first;
                moved = state.scroll_by(delta, max);
            }
        }
        Some(())
    });
    if routed.flatten().is_none() { reset_wheel(); return; }
    if moved {
        let module = MODULE.get();
        let row = with_module_view(|view| view.row(module, state.scroll));
        state.remember(module, row);
        state.revision = state.revision.wrapping_add(1);
    }
    LIST.set(state);
    if let Some(module) = next {
        crate::select_module(module);
        // Selection resets the list but keeps the remaining fractional detent.
        LIST.set(ListState { wheel: state.wheel, ..LIST.get() });
    }
    if moved || next.is_some() { warn("wheel", redraw(hwnd)); }
}

#[cfg(test)]
mod tests;
