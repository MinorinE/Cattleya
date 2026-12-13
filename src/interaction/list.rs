//! Module snapshots, row actions, inline todo editing and wheel routing.
use std::time::{Duration, Instant};
use windows::core::{Error, Result};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::WHEEL_DELTA;

use crate::frame::redraw;
use crate::render::{self, ActiveModule, ModuleHit, ModuleLayout, ModuleView};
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
) -> Option<WheelRegion> {
    if c.click_through || !c.toolbox_enabled() || morph < 0.90
        || !render::contains(c, morph, depth, s, p.x, p.y) {
        return None;
    }
    // Treat the complete header band (including gaps between tabs) as a pager.
    // Quota and notifications have toolbars. Only their actual lists own detents,
    // even when the list is empty or has reached its boundary.
    if !deep || depth < 0.5 { return Some(WheelRegion::Pages); }
    let list = match module {
        ActiveModule::Music => false,
        ActiveModule::Todo | ActiveModule::Clipboard =>
            p.y as f32 >= render::module_content_top(c, morph, depth, s),
        ActiveModule::Quota => render::QuotaLayout::new(c, s, morph, depth, ModuleView::default())
            .in_list(p.x, p.y),
        ActiveModule::Notifications => render::NotificationLayout::new(c, s, morph, depth, ModuleView::default())
            .in_list(p.x, p.y),
    };
    Some(if list { WheelRegion::List } else { WheelRegion::Pages })
}

#[derive(Clone, Copy, Default)]
pub(super) struct ListState {
    pub(super) revision: u64,
    scroll: usize,
    wheel: i32,
    wheel_region: WheelRegion,
    hovered: Option<ModuleHit>,
    copied: Option<(usize, Instant)>,
}

impl ListState {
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
        revision: state.revision, scroll: state.scroll,
        hovered: state.hovered, copied: state.copied.map(|(index, _)| index),
    })
}

fn list_layout(c: &config::Config, dpi: u32) -> ModuleLayout {
    with_module_view(|view| ModuleLayout::new(c, render::effective_scale(c, dpi),
        MORPH.get(), DEEP_T.get(), MODULE.get(), view))
}

fn quota_layout(c: &config::Config, dpi: u32) -> render::QuotaLayout {
    with_module_view(|view| render::QuotaLayout::new(c, render::effective_scale(c, dpi),
        MORPH.get(), DEEP_T.get(), view))
}

fn with_notifications<T>(
    c: &config::Config, dpi: u32, f: impl FnOnce(render::NotificationLayout<'_>) -> T,
) -> T {
    with_module_view(|view| f(render::NotificationLayout::new(c, render::effective_scale(c, dpi),
        MORPH.get(), DEEP_T.get(), view)))
}

fn max_scroll(c: &config::Config, dpi: u32) -> usize {
    match MODULE.get() {
        ActiveModule::Quota => quota_layout(c, dpi).max_scroll(),
        ActiveModule::Notifications => with_notifications(c, dpi, |layout| layout.max_scroll()),
        _ => list_layout(c, dpi).max_scroll(),
    }
}

pub(crate) fn list_changed(reset: bool) {
    let previous = LIST.get();
    LIST.set(ListState {
        revision: previous.revision.wrapping_add(1),
        scroll: if reset { 0 } else { previous.scroll },
        ..Default::default()
    });
}

pub(crate) fn list_deadline(c: &config::Config, dpi: u32) -> Option<Instant> {
    let mut state = LIST.get();
    if state.scroll > 0 {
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
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let c = frame_config();
    let Some(mut r) = list_layout(&c, dpi).input_rect() else { return Ok(None); };
    let mut origin = POINT::default();
    ClientToScreen(hwnd, &mut origin).ok()?;
    r.left += origin.x;
    r.right += origin.x;
    r.top += origin.y;
    r.bottom += origin.y;
    Ok(Some((r, (96.0 * render::effective_scale(&c, dpi)).round() as u32)))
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
        Some((r, _)) => inline_edit::reposition(r),
        None => { inline_edit::hide(); Ok(()) }
    }
}

pub(super) unsafe fn module_hit(hwnd: HWND, x: i32, y: i32) -> Option<ModuleHit> {
    if crate::notice::active() { return None; }
    if MODULE.get() == ActiveModule::Music || MORPH.get() < 0.90 || !render::details_visible(DEEP_T.get()) {
        return None;
    }
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return None; }
    CONFIG.with(|slot| {
        let c = slot.borrow();
        if !contains(&c, render::effective_scale(&c, dpi), x, y) { return None; }
        match MODULE.get() {
            ActiveModule::Quota => quota_layout(&c, dpi).hit_test(x, y).map(ModuleHit::Quota),
            ActiveModule::Notifications => with_notifications(&c, dpi, |layout| layout.hit_test(x, y))
                .map(ModuleHit::Notifications),
            _ => list_layout(&c, dpi).hit_test(x, y),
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
    if pointer_busy() || crate::notice::active() {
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
    match wheel_region(&c, s, MORPH.get(), DEEP.get(), DEEP_T.get(), module, p) {
        None => reset_wheel(),
        Some(WheelRegion::List) => scroll_list(hwnd, &c, dpi, p, delta),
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

unsafe fn scroll_list(hwnd: HWND, c: &config::Config, dpi: u32, p: POINT, delta: i32) {
    let mut state = LIST.get();
    let changed = state.scroll_by(delta, max_scroll(c, dpi));
    LIST.set(state);
    if changed {
        hover_list(module_hit(hwnd, p.x, p.y));
        warn("scroll list", redraw(hwnd));
    }
}

#[cfg(test)]
mod tests;
