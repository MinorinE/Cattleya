//! Pointer input, dock state, and window placement in physical screen coordinates.
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};
use windows::core::{w, Error, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, ScreenToClient, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{self, DockMode, MAX_ISLAND_WIDTH, MAX_MINI_SCALE, MAX_CARD_SCALE,
    MIN_ISLAND_WIDTH, MIN_MINI_SCALE, MIN_CARD_SCALE};
use crate::frame::{redraw, redraw_frame, refresh_hz, REFRESH_HZ};
use crate::render::{self, ActiveModule, ControlButton, ControlHit, ModuleHit, ModuleLayout, ModuleView};
use crate::win32::{mouse_xy, track_mouse_leave, WM_MOUSELEAVE_MSG};
use crate::{inline_edit, log, settings, smtc, sync_audio, warn, ClipboardStore, TodoStore,
    CLIPBOARD, CONFIG, RENDERER, TODOS, WORKER};

#[derive(Default)]
struct DockInteraction {
    inside:bool, hover_expanded:bool, transition:Option<Instant>,
    wait_for_leave: bool,
    pinned: bool, peek_end: Option<Instant>,
    peek:f32, last_tick:Option<Instant>, counting:bool,
    track:Option<(String,String,String)>, initialized:bool,
}

impl DockInteraction {
    fn advance(&mut self,c:&config::Config,inside:bool,m:f32,now:Instant)->(bool,Option<Instant>) {
        let elapsed=self.last_tick.replace(now).map_or(0.0,|t|now.duration_since(t).as_secs_f32());
        if c.dock_mode.is_free() {
            self.inside = false;
            self.hover_expanded = false;
            self.transition = None;
            self.counting = false;
            self.peek = 0.0;
            return (true, None);
        }
        // A drop under a stationary mouse is not a new hover.
        self.wait_for_leave &= inside;
        let inside = inside && !self.wait_for_leave;
        if !c.peek_on_track_change || c.peek_duration_sec<=0.0 {self.peek=0.0;}
        if c.dock_mode.is_mini() {
            self.inside = inside;
            self.hover_expanded = inside;
            self.transition = None;
            if inside || self.pinned || self.peek_end.is_some_and(|end| now >= end) { self.peek = 0.0; }
            if self.peek == 0.0 { self.peek_end = None; }
            return (inside || self.pinned || self.peek > 0.0, self.peek_end);
        }
        self.peek_end = None;
        if self.counting && m >= 0.95 {self.peek=(self.peek-elapsed).max(0.0);}
        if inside!=self.inside {
            self.inside=inside;
            self.transition=None;
            if !inside && self.peek>0.0 {self.peek=self.peek.max(0.30);}
        }
        if inside == self.hover_expanded {
            self.transition = None;
        } else if self.transition.is_none() {
            self.transition = Some(now + Duration::from_millis(if inside { 150 } else { 300 }));
        }
        if self.transition.is_some_and(|deadline|now>=deadline) {
            self.hover_expanded=inside;
            self.transition=None;
        }
        self.counting=self.peek>0.0 && m>=0.95 && !inside;
        let peek_end = self.counting.then(|| now + Duration::from_secs_f32(self.peek));
        let deadline = self.transition.into_iter().chain(peek_end).min();
        (self.hover_expanded || self.peek > 0.0, deadline)
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum ResizeEdge {
    Corner,
    Left,
    Right,
}

#[derive(Clone, Copy)]
enum ResizeTarget {
    Main { scale: f32, width: f32, height: f32 },
    Island { width: i32, offset: i32, scale: f32, dpi_scale: f32, centered: bool },
    Mini { scale: f32, width: f32 },
}

#[derive(Clone, Copy)]
struct ResizeDrag {
    origin: POINT,
    edge: ResizeEdge,
    target: ResizeTarget,
    last_frame: Instant,
}

#[derive(Clone, Copy)]
enum DragTarget {
    // A relative grab point survives a DPI change. No mode is selected until release.
    Card { grip: (f32, f32) },
    Island { top: i32, offset: i32 },
}

#[derive(Clone, Copy)]
struct CardPress {
    origin: POINT,
    target: DragTarget,
    expanded: bool,
}

impl CardPress {
    fn new(c: &config::Config, dpi: u32, window: RECT, point: POINT, morph: f32, depth: f32) -> Self {
        let expanded = c.dock_mode.is_free() || morph == 1.0;
        // Expansion changes click behavior, not docking. Only the explicit
        // settings/tray switch can take an island off its horizontal rail.
        let target = if matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop) {
            DragTarget::Island { top: window.top, offset: c.island_offset_x }
        } else {
            let r = render::card_rect_at(c, morph, depth, render::effective_scale(c, dpi));
            DragTarget::Card { grip: (
                (point.x - r.left) as f32 / (r.right - r.left) as f32,
                (point.y - r.top) as f32 / (r.bottom - r.top) as f32,
            ) }
        };
        let origin = POINT { x: window.left + point.x, y: window.top + point.y };
        Self { origin, target, expanded }
    }

    fn dragged(self, cursor: POINT, threshold: SIZE, was_dragging: bool) -> bool {
        was_dragging || cursor.x.abs_diff(self.origin.x) > threshold.cx.max(1) as u32
            || cursor.y.abs_diff(self.origin.y) > threshold.cy.max(1) as u32
    }

    fn release(self, dragged: bool) -> Release {
        if dragged { Release::Drop }
        else if self.expanded { Release::ToggleDepth }
        else { Release::Expand }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Release { Drop, Expand, ToggleDepth }

// Positions are visible top-lefts, never transparent canvas origins. During a
// Mini tear-off the outgoing shape stays in use until the handoff is complete.
#[derive(Clone, Copy)]
struct Landing {
    from: POINT, to: POINT, start: Instant,
    source: DockMode, target: DockMode, was_open: bool,
}

impl Landing {
    fn opening(self) -> bool { !self.was_open && self.source.is_mini() && self.target.is_free() }

    fn point(self, now: Instant, morph: f32) -> (POINT, bool) {
        let elapsed = now.duration_since(self.start);
        let (t, done) = if self.opening() {
            (morph, elapsed >= Duration::from_millis(380) && morph == 1.0)
        } else if self.target.is_mini() && self.was_open {
            (1.0 - morph, morph == 0.0)
        } else {
            let phase = (elapsed.as_secs_f32() / 0.18).min(1.0);
            (render::shape_ease(phase), phase == 1.0)
        };
        let lerp = |a: i32, b: i32| a + ((b - a) as f32 * t).round() as i32;
        (POINT { x: lerp(self.from.x, self.to.x), y: lerp(self.from.y, self.to.y) }, done)
    }
}

#[derive(Clone, Copy, PartialEq)]
struct SeekDrag {
    track_id: u64,
    progress: f32,
}

thread_local! {
    static SEEK: Cell<Option<SeekDrag>> = const { Cell::new(None) };
    static LIST: Cell<ListState> = Cell::new(ListState::default());
    static LIST_PRESS: Cell<Option<(ModuleHit, u64)>> = const { Cell::new(None) };
    static RESIZING: Cell<Option<ResizeDrag>> = const { Cell::new(None) };
    static DOCK: RefCell<DockInteraction> = RefCell::new(DockInteraction::default());
    static CARD_PRESS: Cell<Option<CardPress>> = const { Cell::new(None) };
    static DRAGGING: Cell<bool> = const {Cell::new(false)};
    static LANDING: Cell<Option<Landing>> = const { Cell::new(None) };
    pub(crate) static DEEP: Cell<bool> = const { Cell::new(false) };
    pub(crate) static DEEP_T: Cell<f32> = const { Cell::new(0.0) };
    pub(crate) static MODULE: Cell<ActiveModule> = const { Cell::new(ActiveModule::Music) };
    pub(crate) static MORPH: Cell<f32> = const {Cell::new(1.0)};
    pub(crate) static HOVER: Cell<Option<ControlButton>> = const { Cell::new(None) };
    pub(crate) static PRESS: Cell<Option<ControlButton>> = const { Cell::new(None) };
}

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
struct ListState {
    revision: u64,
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
        notification_badge: None,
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
    if !can_edit(MODULE.get(), DEEP.get(), is_dragging()) { return Ok(None); }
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

unsafe fn open_todo_input(hwnd: HWND) -> Result<()> {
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

unsafe fn module_hit(hwnd: HWND, x: i32, y: i32) -> Option<ModuleHit> {
    if MODULE.get() == ActiveModule::Music || MORPH.get() < 0.90 { return None; }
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

fn hover_list(hovered: Option<ModuleHit>) -> bool {
    let mut state = LIST.get();
    if state.hovered == hovered { return false; }
    state.hovered = hovered;
    LIST.set(state);
    true
}

fn reset_wheel() {
    LIST.set(ListState { wheel: 0, ..LIST.get() });
}

pub(crate) fn pointer_busy() -> bool {
    holding_card() || is_dragging() || RESIZING.get().is_some() || SEEK.get().is_some()
        || PRESS.get().is_some() || LIST_PRESS.get().is_some()
}

unsafe fn route_wheel(hwnd: HWND, w: WPARAM, l: LPARAM) {
    if pointer_busy() {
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

pub(crate) fn dock_pinned() -> bool { DOCK.with(|slot| slot.borrow().pinned) }
pub(crate) fn toggle_dock_pin() {
    DOCK.with(|slot| { let mut dock = slot.borrow_mut(); dock.pinned = !dock.pinned; });
}
pub(crate) fn clear_dock_hover() {
    DOCK.with(|slot| {
        let mut dock = slot.borrow_mut();
        dock.pinned = false;
        dock.wait_for_leave = false;
        dock.peek_end = None;
        dock.peek = 0.0;
        dock.hover_expanded = false;
        dock.transition = None;
        dock.inside = false;
    });
}
pub(crate) fn reset_dock() {
    DEEP.set(false);
    list_changed(true);
    unsafe { inline_edit::hide(); }
    LANDING.set(None);
    DOCK.with(|slot| *slot.borrow_mut() = DockInteraction::default());
}

pub(crate) fn holding_card() -> bool { CARD_PRESS.get().is_some() || settling() }
pub(crate) fn settling() -> bool { LANDING.get().is_some() }

pub(crate) fn frame_config() -> config::Config {
    let mut c = CONFIG.with(|slot| slot.borrow().clone());
    if let Some(drop) = LANDING.get() {
        if drop.opening() && !drop.point(Instant::now(), MORPH.get()).1 {
            c.dock_mode = drop.source;
        }
    }
    c
}

pub(crate) fn landing_origin(
    c: &config::Config, s: f32, morph: f32, depth: f32, now: Instant,
) -> Option<POINT> {
    let drop = LANDING.get()?;
    let (p, done) = drop.point(now, morph);
    if done && c.dock_mode == drop.target { LANDING.set(None); }
    let r = render::card_rect_at(c, morph, depth, s);
    Some(POINT { x: p.x - r.left, y: p.y - r.top })
}

fn toggle_depth() {
    if !dismiss_deep() { DEEP.set(true); }
}

pub(crate) fn dismiss_deep() -> bool {
    if !DEEP.replace(false) { return false; }
    list_changed(true);
    unsafe { inline_edit::hide(); }
    expand_on_click();
    true
}

pub(crate) unsafe fn open_module(hwnd: HWND, module: ActiveModule) -> Result<()> {
    if !CONFIG.with(|slot| module.enabled(&slot.borrow())) { return Ok(()); }
    discard_pointer(hwnd);
    crate::select_module(module);
    let _ = SetForegroundWindow(hwnd);
    DEEP.set(true);
    redraw(hwnd)
}

pub(crate) fn is_dragging() -> bool { DRAGGING.get() }

fn held_level() -> Option<bool> {
    if let Some(press) = CARD_PRESS.get() { return Some(press.expanded); }
    if let Some(drop) = LANDING.get() { return Some(drop.target.is_free()); }
    (DEEP.get() || DEEP_T.get() > 0.0).then_some(true)
}

pub(crate) unsafe fn advance_dock(
    hwnd: HWND, config: &config::Config, dpi: u32, generation: u64, media: Option<&smtc::MediaSnapshot>,
) -> (bool, Option<Instant>) {
    // Keep the level at button-down through every move, even if a hover or
    // track-change timer fires while capture is held.
    if let Some(expanded) = held_level() { return (expanded, None); }
    if SEEK.get().is_some() {
        if seek_preview(media).is_some() { return (true, None); }
        clear_pointer(hwnd);
    }
    let mut screen = POINT::default();
    let have_cursor = !config.dock_mode.is_free() && !config.click_through && GetCursorPos(&mut screen).is_ok();
    let mut cursor = screen;
    let resizing = RESIZING.get().is_some_and(|drag| drag.edge != ResizeEdge::Corner);
    let inside=!resizing && !config.dock_mode.is_free() && !config.click_through &&
        have_cursor && ScreenToClient(hwnd,&mut cursor).as_bool() &&
        {
            let scale = render::effective_scale(config, dpi);
            (contains(config, scale, cursor.x, cursor.y)
                && dock_resize_edge(config, dpi, MORPH.get(), cursor.x, cursor.y).is_none())
                || (MORPH.get() > 0.0 && DOCK.with(|slot| slot.borrow().inside)
                    && dock_frame_origin(hwnd, config, dpi, 0.0, 0.0).is_ok_and(|base|
                        render::contains(config, 0.0, 0.0, scale, screen.x - base.x, screen.y - base.y)))
        };
    if inside && !DOCK.with(|slot| slot.borrow().inside) {
        track_mouse_leave(hwnd);
    }
    if !config.dock_mode.is_free() {
        HOVER.set(if inside && media.is_some() {
            match render::hit_test(config, dpi, MORPH.get(), DEEP_T.get(), MODULE.get(), cursor.x, cursor.y) {
                Some(ControlHit::Playback(button)) => Some(button),
                _ => None,
            }
        } else { None });
    }
    DOCK.with(|slot| {
        let mut state=slot.borrow_mut();
        if generation!=0 {
            if let Some(snapshot)=media {
                let changed=!state.track.as_ref().is_some_and(|(a,t,r)|a==&snapshot.app && t==&snapshot.title && r==&snapshot.artist);
                if changed {
                    if state.initialized && !resizing && !config.dock_mode.is_free() && config.peek_on_track_change {
                        state.peek=config.peek_duration_sec;
                        state.counting=false;
                        state.peek_end=None;
                    }
                    state.track=Some((snapshot.app.clone(),snapshot.title.clone(),snapshot.artist.clone()));
                }
                state.initialized=true;
            } else {state.track=None;state.peek=0.0;}
        }
        state.advance(config, inside, MORPH.get(), Instant::now())
    })
}

pub(crate) fn arm_mini_peek(renderer: &render::Renderer) -> Option<Instant> {
    DOCK.with(|slot| {
        let mut dock = slot.borrow_mut();
        if dock.peek <= 0.0 || dock.peek_end.is_some() { return None; }
        let end = renderer.open_at().max(Instant::now()) + Duration::from_secs_f32(dock.peek);
        dock.peek_end = Some(end);
        Some(end)
    })
}

fn snap_mode(bounds: RECT, work: RECT, threshold: i32) -> DockMode {
    let near_left = bounds.left <= work.left.saturating_add(threshold);
    let near_right = bounds.right >= work.right.saturating_sub(threshold);
    match (near_left, near_right) {
        (true, true) if bounds.right.abs_diff(work.right) < bounds.left.abs_diff(work.left) => DockMode::MiniRight,
        (true, _) => DockMode::MiniLeft,
        (false, true) => DockMode::MiniRight,
        (false, false) => DockMode::Floating,
    }
}

pub(crate) unsafe fn monitor_bounds(hwnd:HWND)->Result<MONITORINFO> {
    monitor_info(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST))
}

unsafe fn monitor_info(monitor: HMONITOR) -> Result<MONITORINFO> {
    let mut mi=MONITORINFO{cbSize:std::mem::size_of::<MONITORINFO>() as u32,..Default::default()};
    if !GetMonitorInfoW(monitor,&mut mi).as_bool() {
        SystemParametersInfoW(SPI_GETWORKAREA,0,Some((&mut mi.rcWork as *mut RECT).cast()),SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))?;
        mi.rcMonitor=mi.rcWork;
    }
    Ok(mi)
}

/// Choose a physical-pixel origin on this monitor. Keep a saved position when it
/// leaves the card clear; otherwise minimize overlap, then movement. Coordinates
/// stay signed throughout (a monitor may be left of or above the primary one).
pub(crate) fn settings_origin(card: RECT, work: RECT, size: SIZE, dpi: u32, preferred: Option<POINT>) -> POINT {
    let (w, h) = (i64::from(size.cx), i64::from(size.cy));
    let (l, t, r, b) = (i64::from(card.left), i64::from(card.top), i64::from(card.right), i64::from(card.bottom));
    let (xmin, ymin) = (i64::from(work.left), i64::from(work.top));
    let xmax = (i64::from(work.right) - w).max(xmin);
    let ymax = (i64::from(work.bottom) - h).max(ymin);
    let gap = (12 * i64::from(dpi) + 48) / 96;
    let (x0, y0) = preferred.map_or((r + gap, t), |p| (i64::from(p.x), i64::from(p.y)));
    let (x0, y0) = (x0.clamp(xmin, xmax), y0.clamp(ymin, ymax));
    // Each axis' overlap is flat or linear between rectangle edges; include
    // the work-area extremes so cramped displays choose the least overlap.
    let mut best = (i64::MAX, i64::MAX, i64::MAX);
    let mut point = POINT::default();
    for x in [x0, r + gap, l - w - gap, xmin, xmax] {
        let x = x.clamp(xmin, xmax);
        for y in [y0, b + gap, t - h - gap, ymin, ymax] {
            let y = y.clamp(ymin, ymax);
            let overlap = |pad: i64| {
                ((x + w).min(r + pad) - x.max(l - pad)).max(0)
                    * ((y + h).min(b + pad) - y.max(t - pad)).max(0)
            };
            let score = (overlap(0), overlap(gap), (x - x0).abs() + (y - y0).abs());
            if score < best {
                best = score;
                point = POINT { x: x as i32, y: y as i32 };
            }
        }
    }
    point
}

// Clamp only the painted rectangle. Negative canvas origins are valid, including
// above a top-docked Mini on the primary monitor.
fn fit_visible(origin: POINT, r: RECT, work: RECT) -> POINT {
    let fit = |value: i32, lo: i32, hi: i32| value.clamp(lo, hi.max(lo));
    POINT {
        x: fit(origin.x, work.left - r.left, work.right - r.right),
        y: fit(origin.y, work.top - r.top, work.bottom - r.bottom),
    }
}

fn dock_origin(c: &config::Config, s: f32, work: RECT, saved: POINT, morph: f32, depth: f32) -> POINT {
    let folded = render::card_rect(c, 0.0, s);
    let x = match c.dock_mode {
        DockMode::MiniLeft => work.left - folded.left,
        DockMode::MiniRight => work.right - folded.right,
        _ => saved.x,
    };
    let anchor = fit_visible(POINT { x, y: saved.y }, folded, work);
    if morph == 0.0 { return anchor; }
    // Recompute from the folded anchor. Edge pushes during expansion are never saved.
    fit_visible(anchor, render::card_rect_at(c, morph, depth, s), work)
}

fn physical(logical: i32, dpi: u32) -> i32 {
    (f64::from(logical) * f64::from(dpi) / 96.0).round() as i32
}

fn saved_origin(c: &config::Config, dpi: u32) -> POINT {
    let delta = render::anchor_delta(c, render::effective_scale(c, dpi));
    POINT { x: physical(c.x, dpi).saturating_add(delta.x), y: physical(c.y, dpi).saturating_add(delta.y) }
}

// Round outward at the endpoints; on restore fit_visible puts back the last
// physical pixel even at fractional DPI and on monitors with negative origins.
fn saved_axis(p: i32, lo: i32, hi: i32, dpi: u32) -> i32 {
    let dip = f64::from(p) * 96.0 / f64::from(dpi);
    (if p <= lo { dip.floor() } else if p >= hi { dip.ceil() } else { dip.round() }) as i32
}

fn save_strip_anchor(c: &mut config::Config, origin: POINT, work: RECT, monitor: RECT, dpi: u32) {
    let s = render::effective_scale(c, dpi);
    let r = render::card_rect(c, 0.0, s);
    let tolerance = if c.edge_snap_enabled { physical(c.edge_snap_distance, dpi) } else { 0 };
    let delta = render::anchor_delta(c, s);
    let snap = |p: i32, lo: i32, hi: i32, shift: i32| {
        let hi = hi.max(lo);
        let p = p.clamp(lo, hi);
        let nearest = if p - lo <= hi - p { lo } else { hi };
        let aligned = if (p - nearest).abs() <= tolerance { nearest } else { p };
        saved_axis(aligned - shift, lo - shift, hi - shift, dpi)
    };
    c.x = snap(origin.x, work.left - r.left, work.right - r.right, delta.x);
    c.y = snap(origin.y, work.top - r.top, work.bottom - r.bottom, delta.y);

    // The taskbar owns the island's vertical baseline. Carry the horizontal
    // center across modes; the open card can shift without moving this anchor.
    let anchor = fit_visible(saved_origin(c, dpi), r, work);
    let pill = (c.island_width as f32 * render::island_effective_scale(c, dpi)).round() as i32;
    let room = (monitor.right - monitor.left - pill).max(0);
    let offset = anchor.x + (r.left + r.right - pill) / 2 - monitor.left;
    let dip = 96.0 / f64::from(dpi);
    c.island_offset_x = (f64::from(offset) * dip).round().clamp(0.0, (f64::from(room) * dip).floor()) as i32;
}

pub(crate) unsafe fn dock_frame_origin(
    hwnd: HWND, c: &config::Config, dpi: u32, morph: f32, deep_t: f32,
) -> Result<POINT> {
    let monitor = monitor_bounds(hwnd)?;
    let s = render::effective_scale(c, dpi);
    if matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop) {
        let mut bounds = RECT::default();
        GetWindowRect(hwnd, &mut bounds)?;
        let (base, lo, hi) = island_axis(c, &monitor, s, morph, deep_t);
        return Ok(POINT { x: base.saturating_add(physical(c.island_offset_x, dpi)).clamp(lo, hi), y: bounds.top });
    }
    Ok(dock_origin(c, s, monitor.rcWork, saved_origin(c, dpi), morph, deep_t))
}

// Both settings and tray callers have already selected Floating. Compute the
// old Strip's visible L2 before storing the new free card's top-left.
pub(crate) unsafe fn float_from_strip(hwnd: HWND, c: &mut config::Config) -> Result<()> {
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let strip = config::Config { dock_mode: DockMode::Strip, ..c.clone() };
    let p = dock_frame_origin(hwnd, &strip, dpi, 1.0, 0.0)?;
    let r = render::card_rect(&strip, 1.0, render::effective_scale(c, dpi));
    c.x = (f64::from(p.x + r.left) * 96.0 / f64::from(dpi)).round() as i32;
    c.y = (f64::from(p.y + r.top) * 96.0 / f64::from(dpi)).round() as i32;
    Ok(())
}

// Clamp the visible pill, not the clear L3 canvas. Expansion can temporarily
// move either island away from an edge without changing the saved DIP offset.
fn island_axis(c: &config::Config, monitor: &MONITORINFO, s: f32, m: f32, d: f32) -> (i32, i32, i32) {
    let screen = monitor.rcMonitor;
    let work = monitor.rcWork;
    let base = if c.dock_mode == DockMode::IslandTop {
        screen.left + (screen.right - screen.left - render::physical_size(c, s).cx) / 2
    } else { screen.left };
    let r = render::card_rect_at(c, m, d, s);
    let lo = work.left - r.left;
    (base, lo, (work.right - r.right).max(lo))
}

pub(crate) unsafe fn position(hwnd:HWND,c:&config::Config,move_floating:bool)->Result<()> {
    if c.dock_mode.is_free() && !move_floating {return Ok(());}
    let dpi=GetDpiForWindow(hwnd);
    if dpi==0 {return Err(Error::from_win32());}
    let px = |v| physical(v, dpi);
    let size = || render::physical_size(c, render::effective_scale(c, dpi));
    let mi=monitor_bounds(hwnd)?;
    let work=mi.rcWork;
    let (x,y)=match c.dock_mode {
        DockMode::Island | DockMode::IslandTop => {
            let mut monitor = mi;
            let y = if c.dock_mode == DockMode::IslandTop {
                monitor.rcMonitor.top
            } else {
                let mut tb = RECT::default();
                let tray = FindWindowW(w!("Shell_TrayWnd"), None).and_then(|tray| {
                    GetWindowRect(tray, &mut tb)?;
                    monitor_bounds(tray)
                });
                match tray {
                    Ok(info) => monitor = info,
                    Err(err) => {
                        log(format_args!("WARN taskbar bounds: {err}"));
                        tb = mi.rcMonitor;
                        tb.top = if work.bottom < tb.bottom { work.bottom } else { tb.bottom - px(48) };
                    }
                }
                let tb_h = (tb.bottom - tb.top).max(1);
                render::TASKBAR_HEIGHT.set(tb_h);
                let pill_h = (render::PILL_HEIGHT * render::island_effective_scale(c, dpi)).round() as i32;
                let slack = tb_h - pill_h;
                // The legacy default of six logical pixels is the centered position.
                let offset = px(c.island_offset_y.saturating_sub(6));
                let margin = (slack / 2).saturating_sub(offset).clamp(0, slack);
                tb.top + margin + pill_h - size().cy
            };
            let (base, lo, hi) = island_axis(c, &monitor, render::effective_scale(c, dpi), MORPH.get(), DEEP_T.get());
            (base.saturating_add(px(c.island_offset_x)).clamp(lo, hi), y)
        }
        DockMode::Floating | DockMode::MiniLeft | DockMode::MiniRight | DockMode::Strip => {
            let p = dock_origin(c, render::effective_scale(c, dpi), work, saved_origin(c, dpi), MORPH.get(), DEEP_T.get());
            (p.x, p.y)
        }
    };
    SetWindowPos(hwnd,None,x,y,0,0,SWP_NOZORDER|SWP_NOSIZE|SWP_NOACTIVATE)?;
    REFRESH_HZ.set(refresh_hz(hwnd));
    Ok(())
}

fn place_drop(
    c: &mut config::Config, visible: RECT, monitor: &MONITORINFO, dpi: u32,
    expanded: bool, depth: f32, now: Instant,
) -> Option<Landing> {
    let source = c.dock_mode;
    let work = monitor.rcWork;
    let from = POINT { x: visible.left, y: visible.top };
    let s = render::effective_scale(c, dpi);
    let to = if !expanded && source == DockMode::Strip {
        let strip = render::card_rect(c, 0.0, s);
        let origin = POINT { x: from.x - strip.left, y: from.y - strip.top };
        save_strip_anchor(c, origin, work, monitor.rcMonitor, dpi);
        let saved = dock_origin(c, s, work, saved_origin(c, dpi), 0.0, 0.0);
        POINT { x: saved.x + strip.left, y: saved.y + strip.top }
    } else {
        // The sole snap decision. This is called on button-up, never on move.
        c.dock_mode = if c.edge_snap_enabled {
            snap_mode(visible, work, physical(c.edge_snap_distance, dpi))
        } else { DockMode::Floating };
        if c.dock_mode.is_mini() {
            let folded = render::card_rect(c, 0.0, s);
            let delta = render::anchor_delta(c, s);
            let top = work.top - folded.top;
            let bottom = (work.bottom - folded.bottom).max(top);
            let y = (visible.top + (visible.bottom - visible.top - (folded.bottom - folded.top)) / 2
                - folded.top).clamp(top, bottom);
            c.y = saved_axis(y - delta.y, top - delta.y, bottom - delta.y, dpi);
            let anchor = dock_origin(c, s, work, saved_origin(c, dpi), 0.0, 0.0);
            POINT { x: anchor.x + folded.left, y: anchor.y + folded.top }
        } else {
            let plate = render::card_rect_at(c, 1.0, depth, s);
            let point = if expanded { from } else {
                POINT {
                    x: if source == DockMode::MiniRight { visible.right - plate.right } else { visible.left },
                    y: visible.top + (visible.bottom - visible.top - plate.bottom) / 2,
                }
            };
            let p = fit_visible(point, plate, work);
            c.x = saved_axis(p.x, work.left, work.right - plate.right, dpi);
            c.y = saved_axis(p.y, work.top, work.bottom - plate.bottom, dpi);
            p
        }
    };
    (source != c.dock_mode || from != to || (expanded && c.dock_mode.is_mini()))
        .then_some(Landing { from, to, source, target: c.dock_mode, was_open: expanded, start: now })
}

pub(crate) unsafe fn save_position(hwnd: HWND, snap: bool) -> Result<()> {
    let mut c = CONFIG.with(|slot| slot.borrow().clone());
    if snap {
        let mut bounds = RECT::default();
        GetWindowRect(hwnd, &mut bounds)?;
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 { return Err(Error::from_win32()); }
        let mut cursor = POINT::default();
        GetCursorPos(&mut cursor)?;
        let monitor = monitor_info(MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST))?;
        let depth = DEEP_T.get();
        let m = MORPH.get();
        let r = render::card_rect_at(&c, m, depth, render::effective_scale(&c, dpi));
        let visible = RECT { left: bounds.left + r.left, right: bounds.left + r.right,
            top: bounds.top + r.top, bottom: bounds.top + r.bottom };
        let expanded = m == 1.0 || c.dock_mode.is_free();
        LANDING.set(place_drop(&mut c, visible, &monitor, dpi, expanded, depth, Instant::now()));
        if !c.dock_mode.is_free() { DEEP.set(false); list_changed(true); }
        clear_dock_hover();
        DOCK.with(|slot| slot.borrow_mut().wait_for_leave = true);
    }
    let (mode, x, y, offset) = (c.dock_mode, c.x, c.y, c.island_offset_x);
    CONFIG.with(|slot| *slot.borrow_mut() = c);
    match mode {
        DockMode::Strip if snap => config::update_keys(&[
            ("dock_mode", mode.as_str()), ("x", &x.to_string()), ("y", &y.to_string()),
            ("island_offset_x", &offset.to_string()),
        ]),
        DockMode::Island | DockMode::IslandTop | DockMode::Strip => config::update_keys(&[("dock_mode", mode.as_str())]),
        DockMode::MiniLeft | DockMode::MiniRight =>
            config::update_keys(&[("dock_mode", mode.as_str()), ("y", &y.to_string())]),
        DockMode::Floating =>
            config::update_keys(&[("dock_mode", mode.as_str()), ("x", &x.to_string()), ("y", &y.to_string())]),
    }
    settings::sync_external();
    sync_audio();
    Ok(())
}

// Reconfiguring a card is not a mouse-up. In particular, ReleaseCapture can
// synchronously send WM_CAPTURECHANGED, which normally *saves* an active resize.
pub(crate) unsafe fn discard_pointer(hwnd: HWND) {
    LANDING.set(None);
    RESIZING.set(None);
    clear_pointer(hwnd);
    DRAGGING.set(false);
}

pub(crate) unsafe fn clear_pointer(hwnd: HWND) {
    reset_wheel();
    LIST_PRESS.set(None);
    hover_list(None);
    SEEK.set(None);
    if let Some(press) = CARD_PRESS.take() {
        if DRAGGING.replace(false) {
            let c = CONFIG.with(|slot| {
                let mut c = slot.borrow_mut();
                if let DragTarget::Island { offset, .. } = press.target {
                    c.island_offset_x = offset;
                }
                c.clone()
            });
            warn("restore cancelled drag", position(hwnd, &c, true));
        }
    }
    HOVER.set(None);
    PRESS.set(None);
    if GetCapture() == hwnd { let _ = ReleaseCapture(); }
}

fn contains(c:&config::Config,s:f32,x:i32,y:i32)->bool {
    render::contains(c, MORPH.get(), DEEP_T.get(), s, x, y)
}

// Settings opens before the preview animates. Reserve the expanded plate
// and the folded Mini shown on the docking page, not the clear L3 canvas.
fn mini_preview_rect(c: &config::Config, dpi: u32, work: RECT, depth: f32) -> RECT {
    let s = render::effective_scale(c, dpi);
    let saved = saved_origin(c, dpi);
    let bounds = |m, d| {
        let p = dock_origin(c, s, work, saved, m, d);
        let r = render::card_rect_at(c, m, d, s);
        RECT { left: p.x + r.left, top: p.y + r.top, right: p.x + r.right, bottom: p.y + r.bottom }
    };
    let open = bounds(1.0, depth);
    let folded = bounds(0.0, 0.0);
    RECT {
        left: open.left.min(folded.left), top: open.top.min(folded.top),
        right: open.right.max(folded.right), bottom: open.bottom.max(folded.bottom),
    }
}

pub(crate) unsafe fn card_screen_rect(main: HWND) -> Result<RECT> {
    let dpi = GetDpiForWindow(main);
    if dpi == 0 { return Err(Error::from_win32()); }
    let c = frame_config();
    if c.dock_mode.is_mini() {
        return Ok(mini_preview_rect(&c, dpi, monitor_bounds(main)?.rcWork, DEEP_T.get()));
    }
    let mut bounds = RECT::default();
    GetWindowRect(main, &mut bounds)?;
    let local = render::card_rect_at(&c, MORPH.get(), DEEP_T.get(), render::effective_scale(&c, dpi));
    Ok(RECT {
        left: bounds.left.saturating_add(local.left),
        right: bounds.left.saturating_add(local.right),
        top: bounds.top.saturating_add(local.top),
        bottom: bounds.top.saturating_add(local.bottom),
    })
}

pub(crate) unsafe fn on_card(hwnd:HWND,l:LPARAM)->bool {
    let dpi = GetDpiForWindow(hwnd);
    let (x, y) = mouse_xy(l);
    CONFIG.with(|slot| {
        let c = slot.borrow();
        contains(&c, render::effective_scale(&c, dpi), x, y)
    })
}

unsafe fn control_at(hwnd: HWND, x: i32, y: i32) -> Option<ControlHit> {
    let dpi = GetDpiForWindow(hwnd);
    CONFIG.with(|slot| {
        let c = slot.borrow();
        if !contains(&c, render::effective_scale(&c, dpi), x, y) { return None; }
        render::hit_test(&c, dpi, MORPH.get(), DEEP_T.get(), MODULE.get(), x, y)
    })
}

pub(crate) unsafe fn over_favorite(hwnd: HWND) -> bool {
    let mut p = POINT::default();
    GetCursorPos(&mut p).is_ok() && ScreenToClient(hwnd, &mut p).as_bool()
        && control_at(hwnd, p.x, p.y) == Some(ControlHit::Favorite)
}

fn music_tap(hit: Option<ControlHit>) {
    RENDERER.with(|slot| {
        if let Ok(mut state) = slot.try_borrow_mut() {
            if let Some(renderer) = state.as_mut() { renderer.music_tap(hit, Instant::now()); }
        }
    });
}

unsafe fn button_at(hwnd: HWND, lparam: LPARAM) -> Option<ControlButton> {
    let (x, y) = mouse_xy(lparam);
    match control_at(hwnd, x, y) {
        Some(ControlHit::Playback(button)) if smtc::shared_snapshot().1.is_some() => Some(button),
        _ => None,
    }
}

fn seek_track(timeline: Option<smtc::TimelineSnapshot>) -> Option<u64> {
    timeline.filter(|t| t.end_ms > t.start_ms.max(0)).map(|t| t.track_id)
}

pub(crate) fn seek_preview(media: Option<&smtc::MediaSnapshot>) -> Option<f32> {
    let drag = SEEK.get()?;
    (seek_track(media?.timeline)? == drag.track_id).then_some(drag.progress)
}

fn seek_target(r: RECT, (x, y): (i32, i32), track_id: u64, held: Option<SeekDrag>) -> Option<SeekDrag> {
    if let Some(drag) = held {
        if drag.track_id != track_id { return None; }
    } else if x < r.left || x >= r.right || y < r.top || y >= r.bottom {
        return None;
    }
    let progress = (x - r.left) as f32 / (r.right - r.left - 1) as f32;
    Some(SeekDrag { track_id, progress: progress.clamp(0.0, 1.0) })
}

unsafe fn progress_area(hwnd: HWND) -> Option<RECT> {
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return None; }
    CONFIG.with(|slot| render::progress_rect(&slot.borrow(), dpi, MORPH.get(), DEEP_T.get(), MODULE.get()))
}

unsafe fn on_progress(hwnd: HWND, x: i32, y: i32) -> bool {
    progress_area(hwnd).is_some_and(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
}

unsafe fn seek_at(hwnd: HWND, lparam: LPARAM, held: Option<SeekDrag>) -> Option<SeekDrag> {
    let r = progress_area(hwnd)?;
    let track = seek_track(smtc::shared_snapshot().1?.timeline)?;
    seek_target(r, mouse_xy(lparam), track, held)
}

fn dock_resize_edge(c: &config::Config, dpi: u32, morph: f32, x: i32, y: i32) -> Option<ResizeEdge> {
    if morph != 0.0 || c.click_through || matches!(c.dock_mode, DockMode::Floating | DockMode::Strip) { return None; }
    let scale = render::effective_scale(c, dpi);
    if !render::contains(c, morph, 0.0, scale, x, y) { return None; }
    let bounds = render::card_rect(c, morph, scale);
    let zone = (7.0 * dpi as f32 / 96.0).round() as i32;
    if c.dock_mode != DockMode::MiniLeft && x - bounds.left < zone {
        Some(ResizeEdge::Left)
    } else if c.dock_mode != DockMode::MiniRight && bounds.right - 1 - x < zone {
        Some(ResizeEdge::Right)
    } else {
        None
    }
}

unsafe fn resize_grip(hwnd: HWND, x: i32, y: i32) -> Option<ResizeEdge> {
    let dpi = GetDpiForWindow(hwnd);
    CONFIG.with(|slot| {
        let c = slot.borrow();
        let morph = MORPH.get();
        if render::in_resize_grip(&c, dpi, morph, DEEP_T.get(), MODULE.get(), x, y) {
            Some(ResizeEdge::Corner)
        } else {
            dock_resize_edge(&c, dpi, morph, x, y)
        }
    })
}

unsafe fn resize_origin(hwnd: HWND, edge: ResizeEdge) -> Option<ResizeDrag> {
    let mut origin = POINT::default();
    GetCursorPos(&mut origin).ok()?;
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return None; }
    CONFIG.with(|slot| {
        let c = slot.borrow();
        let scale = render::effective_scale(&c, dpi);
        let dpi_scale = dpi as f32 / 96.0;
        let target = match c.dock_mode {
            DockMode::Strip => return None,
            DockMode::Floating => {
                let r = render::card_rect(&c, 1.0, scale);
                ResizeTarget::Main { scale: c.card_scale, width: (r.right - r.left) as f32 / c.card_scale,
                    height: (r.bottom - r.top) as f32 / c.card_scale }
            }
            DockMode::Island | DockMode::IslandTop => ResizeTarget::Island {
                width: c.island_width, offset: c.island_offset_x, scale: render::island_effective_scale(&c, dpi), dpi_scale,
                centered: c.dock_mode == DockMode::IslandTop,
            },
            DockMode::MiniLeft | DockMode::MiniRight => ResizeTarget::Mini {
                scale: c.mini_scale, width: render::mini_base_width(&c) * dpi_scale,
            },
        };
        Some(ResizeDrag { origin, edge, target, last_frame: Instant::now() })
    })
}

unsafe fn update_resize(hwnd: HWND, drag: ResizeDrag) -> Result<bool> {
    let mut point = POINT::default();
    GetCursorPos(&mut point)?;
    let dx = point.x as f32 - drag.origin.x as f32;
    let dy = point.y as f32 - drag.origin.y as f32;
    let outward = if drag.edge == ResizeEdge::Left { -dx } else { dx };
    let hundredths = |v: f32| (v * 100.0).round() / 100.0;
    let changed = CONFIG.with(|slot| {
        let mut c = slot.borrow_mut();
        match drag.target {
            ResizeTarget::Main { scale, width, height } => {
                let delta = (dx * width + dy * height) / (width * width + height * height);
                let next = hundredths((scale + delta).clamp(MIN_CARD_SCALE, MAX_CARD_SCALE));
                std::mem::replace(&mut c.card_scale, next) != next
            }
            ResizeTarget::Island { width, offset, scale, dpi_scale, centered } => {
                let multiplier = if centered { 2.0 } else { 1.0 };
                let next = (width as f32 + multiplier * outward / scale).round() as i32;
                let next = next.clamp(MIN_ISLAND_WIDTH, MAX_ISLAND_WIDTH);
                if !centered && drag.edge == ResizeEdge::Left {
                    // Hold the opposite edge until the island reaches the taskbar's left edge.
                    let shift = ((width - next) as f32 * scale / dpi_scale).round() as i32;
                    c.island_offset_x = offset.saturating_add(shift).max(offset.min(0));
                }
                std::mem::replace(&mut c.island_width, next) != next
            }
            ResizeTarget::Mini { scale, width } => {
                let next = hundredths((scale + outward / width).clamp(MIN_MINI_SCALE, MAX_MINI_SCALE));
                std::mem::replace(&mut c.mini_scale, next) != next
            }
        }
    });
    if changed && drag.edge != ResizeEdge::Corner {
        let c = CONFIG.with(|slot| slot.borrow().clone());
        position(hwnd, &c, false)?;
    }
    Ok(changed)
}

pub(crate) fn resize_frame_due() -> bool {
    if let Some(mut drag) = RESIZING.get() {
        let now = Instant::now();
        if now.duration_since(drag.last_frame) < Duration::from_millis(16) { return false; }
        drag.last_frame = now;
        RESIZING.set(Some(drag));
    }
    true
}

pub(crate) unsafe fn rebase_resize(hwnd: HWND) {
    if let Some(active) = RESIZING.get() {
        if let Some(drag) = resize_origin(hwnd, active.edge) { RESIZING.set(Some(drag)); }
    }
}

pub(crate) unsafe fn finish_resize(hwnd: HWND) {
    let Some(drag) = RESIZING.take() else { return; };
    if GetCapture() == hwnd { let _ = ReleaseCapture(); }
    CONFIG.with(|slot| {
        let c = slot.borrow();
        match drag.target {
            ResizeTarget::Main { .. } => config::update_keys(&[("card_scale", &format!("{:.2}", c.card_scale))]),
            ResizeTarget::Mini { .. } => config::update_keys(&[("mini_scale", &format!("{:.2}", c.mini_scale))]),
            ResizeTarget::Island { centered, .. } => {
                let width = c.island_width.to_string();
                if !centered && drag.edge == ResizeEdge::Left {
                    config::update_keys(&[("island_width", &width), ("island_offset_x", &c.island_offset_x.to_string())]);
                } else {
                    config::update_keys(&[("island_width", &width)]);
                }
            }
        }
    });
    settings::sync_external();
    warn("resize complete", redraw(hwnd));
}

fn expand_on_click() {
    DOCK.with(|slot| {
        let mut dock = slot.borrow_mut();
        dock.wait_for_leave = false;
        dock.hover_expanded = true;
        dock.transition = None;
    });
}

unsafe fn press_card(hwnd: HWND, x: i32, y: i32) -> Result<()> {
    let mut window = RECT::default();
    GetWindowRect(hwnd, &mut window)?;
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let press = CONFIG.with(|slot| CardPress::new(&slot.borrow(), dpi, window, POINT { x, y },
        MORPH.get(), DEEP_T.get()));
    SetCapture(hwnd);
    if GetCapture() != hwnd { return Err(Error::from_win32()); }
    CARD_PRESS.set(Some(press));
    if !press.expanded {
        // Cancel a just-armed hover before its first visible frame. During an
        // in-flight reversal let the existing animation converge normally.
        clear_dock_hover();
        if MORPH.get() == 0.0 {
            RENDERER.with(|slot| {
                if let Ok(mut renderer) = slot.try_borrow_mut() {
                    if let Some(renderer) = renderer.as_mut() { renderer.reset_morph(false); }
                }
            });
        }
    }
    redraw(hwnd)
}

fn drag_dock_origin(r: RECT, work: RECT, cursor: POINT, grip: (f32, f32)) -> POINT {
    fit_visible(POINT {
        x: cursor.x - r.left - (grip.0 * (r.right - r.left) as f32).round() as i32,
        y: cursor.y - r.top - (grip.1 * (r.bottom - r.top) as f32).round() as i32,
    }, r, work)
}

fn island_drag(
    c: &config::Config, monitor: &MONITORINFO, dpi: u32, offset: i32, dx: i32, morph: f32, depth: f32,
) -> (i32, i32) {
    // An expanded card near an edge may have been pushed inward. Apply the
    // delta to the original pill, never persist that temporary displacement.
    let s = render::effective_scale(c, dpi);
    let (base, lo, hi) = island_axis(c, monitor, s, 0.0, 0.0);
    let start = base.saturating_add(physical(offset, dpi)).clamp(lo, hi);
    let x = start.saturating_add(dx).clamp(lo, hi);
    let saved = if x == start { offset } else { saved_axis(x - base, lo - base, hi - base, dpi) };
    let (_, left, right) = island_axis(c, monitor, s, morph, depth);
    (x.clamp(left, right), saved)
}

unsafe fn move_press(hwnd: HWND, press: CardPress) -> Result<()> {
    let mut cursor = POINT::default();
    GetCursorPos(&mut cursor)?;
    let dragging = is_dragging();
    let limit = if dragging { SIZE::default() } else {
        SIZE { cx: GetSystemMetrics(SM_CXDRAG), cy: GetSystemMetrics(SM_CYDRAG) }
    };
    if !press.dragged(cursor, limit, dragging) { return Ok(()); }
    if !dragging {
        DRAGGING.set(true);
        inline_edit::hide();
    }
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    // The hot path only moves the existing layered window. In particular, no
    // snap, dock-mode mutation, file I/O or forced transition to a Mini here.
    let p = match press.target {
        DragTarget::Island { top, offset } => {
            let monitor = monitor_bounds(hwnd)?;
            CONFIG.with(|slot| {
                let mut c = slot.borrow_mut();
                let dx = cursor.x.saturating_sub(press.origin.x);
                let (x, saved) = island_drag(&c, &monitor, dpi, offset, dx, MORPH.get(), DEEP_T.get());
                c.island_offset_x = saved;
                POINT { x, y: top }
            })
        }
        DragTarget::Card { grip } => {
            let work = monitor_info(MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST))?.rcWork;
            let r = CONFIG.with(|slot| {
                let c = slot.borrow();
                render::card_rect_at(&c, MORPH.get(), DEEP_T.get(), render::effective_scale(&c, dpi))
            });
            drag_dock_origin(r, work, cursor, grip)
        }
    };
    SetWindowPos(hwnd, None, p.x, p.y, 0, 0, SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE)
}

unsafe fn release_card(hwnd: HWND, press: CardPress, lparam: LPARAM) -> Result<()> {
    if GetCapture() != hwnd {
        clear_pointer(hwnd);
        return Ok(());
    }
    // Coalescing can leave the entire drag visible only on the final mouse-up.
    move_press(hwnd, press)?;
    if CARD_PRESS.take().is_none() { return Ok(()); }
    let action = press.release(DRAGGING.replace(false));
    ReleaseCapture()?;
    match action {
        Release::Drop => match press.target {
            DragTarget::Island { offset, .. } => {
                let saved = CONFIG.with(|slot| slot.borrow().island_offset_x);
                if saved != offset {
                    config::update_keys(&[("island_offset_x", &saved.to_string())]);
                    settings::sync_external();
                }
                DOCK.with(|slot| slot.borrow_mut().wait_for_leave = !press.expanded);
            }
            DragTarget::Card { .. } => {
                REFRESH_HZ.set(refresh_hz(hwnd));
                save_position(hwnd, true)?;
            }
        },
        Release::ToggleDepth => {
            let (x, y) = mouse_xy(lparam);
            if on_card(hwnd, lparam) && control_at(hwnd, x, y).is_none() && module_hit(hwnd, x, y).is_none()
                && !on_progress(hwnd, x, y) && resize_grip(hwnd, x, y).is_none() {
                toggle_depth();
            }
        }
        Release::Expand => expand_on_click(),
    }
    Ok(())
}

pub(crate) unsafe fn pointer_message(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if let Some(press) = CARD_PRESS.get() {
        let lost = matches!(message, WM_CAPTURECHANGED | WM_CANCELMODE | WM_KILLFOCUS
            | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN)
            || (message == WM_ACTIVATEAPP && wparam.0 == 0);
        let stale_axis = matches!(press.target, DragTarget::Island { .. })
            && matches!(message, WM_DPICHANGED | WM_DISPLAYCHANGE | WM_SETTINGCHANGE);
        let escape = message == WM_KEYDOWN && wparam.0 == crate::VK_ESCAPE_KEY;
        if lost || stale_axis || escape {
            if escape { dismiss_deep(); }
            clear_pointer(hwnd);
            warn("cancel card press", redraw(hwnd));
            if escape { return Some(LRESULT(0)); }
        }
    }
    if let Some(drag) = SEEK.get() {
        if matches!(message, WM_MOUSEMOVE | WM_LBUTTONUP) {
            let next = seek_at(hwnd, lparam, Some(drag));
            if let (WM_MOUSEMOVE, Some(target)) = (message, next) {
                if target != drag {
                    SEEK.set(Some(target));
                    warn("preview seek", redraw(hwnd));
                }
            } else {
                // Clear before ReleaseCapture can synchronously re-enter the window.
                clear_pointer(hwnd);
                if let (WM_LBUTTONUP, Some(target)) = (message, next) {
                    WORKER.with(|slot| {
                        if let Some(worker) = slot.borrow().as_ref() {
                            worker.command(smtc::MediaCommand::Seek {
                                track_id: drag.track_id, progress: target.progress,
                            });
                        }
                    });
                }
                warn("finish seek", redraw(hwnd));
            }
            return Some(LRESULT(0));
        }
        if matches!(message, WM_CAPTURECHANGED | WM_CANCELMODE)
            || (message == WM_KEYDOWN && wparam.0 == crate::VK_ESCAPE_KEY)
        {
            clear_pointer(hwnd);
            if message == WM_KEYDOWN { dismiss_deep(); }
            warn("cancel seek", redraw(hwnd));
            return Some(LRESULT(0));
        }
    }
    if LIST_PRESS.get().is_some() && (matches!(message, WM_CAPTURECHANGED | WM_CANCELMODE | WM_KILLFOCUS)
        || (message == WM_ACTIVATEAPP && wparam.0 == 0)
        || (message == WM_KEYDOWN && wparam.0 == crate::VK_ESCAPE_KEY)) {
        LIST_PRESS.set(None);
        if GetCapture() == hwnd { let _ = ReleaseCapture(); }
    }
    match message {
        WM_MOUSEWHEEL => {
            route_wheel(hwnd, wparam, lparam);
            Some(LRESULT(0))
        }
        WM_SETCURSOR if lparam.0 as u16 == HTCLIENT as u16 => {
            let mut point = POINT::default();
            let held = is_dragging();
            let icon = if held {
                Some(IDC_SIZEALL)
            } else {
                let edge = if let Some(drag) = RESIZING.get() {
                    Some(drag.edge)
                } else if GetCursorPos(&mut point).is_ok() && ScreenToClient(hwnd, &mut point).as_bool() {
                    resize_grip(hwnd, point.x, point.y)
                } else {
                    return Some(DefWindowProcW(hwnd, message, wparam, lparam));
                };
                match edge {
                    Some(ResizeEdge::Corner) => Some(IDC_SIZENWSE),
                    Some(_) => Some(IDC_SIZEWE),
                    None => match module_hit(hwnd, point.x, point.y) {
                        Some(ModuleHit::TodoInput) => Some(IDC_IBEAM),
                        Some(_) => Some(IDC_HAND),
                        None => None,
                    },
                }
            };
            if let Some(icon) = icon {
                if let Ok(cursor) = LoadCursorW(None, icon) {
                    SetCursor(cursor);
                    return Some(LRESULT(1));
                }
            }
            Some(DefWindowProcW(hwnd, message, wparam, lparam))
        }
        WM_MOUSEMOVE => {
            if let Some(drag) = RESIZING.get() {
                let result = update_resize(hwnd, drag).and_then(|changed| {
                    if drag.edge == ResizeEdge::Corner { redraw_frame(hwnd) }
                    else if changed { redraw(hwnd) }
                    else { Ok(()) }
                });
                warn("resize", result);
                return Some(LRESULT(0));
            }
            if let Some(press) = CARD_PRESS.get() {
                if let Err(err) = move_press(hwnd, press) {
                    clear_pointer(hwnd);
                    log(format_args!("WARN card drag: {err}"));
                    warn("cancel card drag", redraw(hwnd));
                }
                return Some(LRESULT(0));
            }
            track_mouse_leave(hwnd);
            let button = button_at(hwnd, lparam);
            let (x, y) = mouse_xy(lparam);
            let changed = hover_list(module_hit(hwnd, x, y));
            if HOVER.replace(button) != button || changed || CONFIG.with(|c| !c.borrow().dock_mode.is_free()) {
                warn("hover", redraw(hwnd));
            }
            Some(LRESULT(0))
        }
        WM_MOUSELEAVE_MSG => {
            reset_wheel();
            let changed = hover_list(None);
            if HOVER.take().is_some() || changed || CONFIG.with(|c| !c.borrow().dock_mode.is_free()) {
                warn("mouse leave", redraw(hwnd));
            }
            Some(LRESULT(0))
        }
        WM_LBUTTONDOWN => {
            reset_wheel();
            if settling() || !on_card(hwnd,lparam) {return Some(LRESULT(0));}
            inline_edit::hide();
            let (x, y) = mouse_xy(lparam);
            let hit = control_at(hwnd, x, y);
            let mode = CONFIG.with(|slot| slot.borrow().dock_mode);
            if hit == Some(ControlHit::Favorite) {
                if let Some(media) = smtc::shared_snapshot().1.filter(|m| m.is_cloudmusic()) {
                    WORKER.with(|slot| {
                        if let Some(worker) = slot.borrow().as_ref() {
                            worker.command(smtc::MediaCommand::Favorite { track_id: media.track_id });
                        }
                    });
                }
                music_tap(hit);
                warn("favorite tap", redraw(hwnd));
                return Some(LRESULT(0));
            }
            if let Some(ControlHit::Module(module)) = hit {
                crate::select_module(module);
                warn("switch module", redraw(hwnd));
                return Some(LRESULT(0));
            }
            // Do not let row controls turn into a body drag or depth toggle.
            if let Some(target) = module_hit(hwnd, x, y) {
                let revision = LIST.get().revision;
                SetCapture(hwnd);
                if GetCapture() == hwnd { LIST_PRESS.set(Some((target, revision))); }
                return Some(LRESULT(0));
            }
            // The lane stays a control even if the current track cannot seek.
            if on_progress(hwnd, x, y) {
                if let Some(drag) = seek_at(hwnd, lparam, None) {
                    SetCapture(hwnd);
                    if GetCapture() == hwnd {
                        HOVER.set(None);
                        SEEK.set(Some(drag));
                        warn("begin seek", redraw(hwnd));
                    }
                }
                return Some(LRESULT(0));
            }
            if let Some(edge) = resize_grip(hwnd, x, y) {
                let Some(drag) = resize_origin(hwnd, edge) else { return Some(LRESULT(0)); };
                SetCapture(hwnd);
                if GetCapture() != hwnd { return Some(LRESULT(0)); }
                RESIZING.set(Some(drag));
                if !mode.is_free() {
                    DOCK.with(|slot| {
                        let mut dock = slot.borrow_mut();
                        dock.peek = 0.0;
                        dock.peek_end = None;
                        dock.transition = None;
                    });
                }
                return Some(LRESULT(0));
            }
            if hit.is_none() {
                warn("press card", press_card(hwnd, x, y));
                return Some(LRESULT(0));
            }
            if let (Some(ControlHit::Playback(button)), Some(media)) = (hit, smtc::shared_snapshot().1) {
                if button == ControlButton::Order {
                    music_tap(hit);
                    if media.order.next().is_none() {
                        // A muted press acknowledges the pointer, not a mode change.
                        warn("order tap", redraw(hwnd));
                        return Some(LRESULT(0));
                    }
                }
                SetCapture(hwnd);
                if GetCapture() != hwnd { return Some(LRESULT(0)); }
                HOVER.set(Some(button));
                PRESS.set(Some(button));
                warn("button down", redraw(hwnd));
            }
            Some(LRESULT(0))
        }
        WM_LBUTTONUP => {
            music_tap(None);
            if let Some((target, revision)) = LIST_PRESS.take() {
                if GetCapture() != hwnd { return Some(LRESULT(0)); }
                let _ = ReleaseCapture();
                // An intervening clipboard notification may have reordered the rows.
                let (x, y) = mouse_xy(lparam);
                if revision == LIST.get().revision && module_hit(hwnd, x, y) == Some(target) {
                    if target == ModuleHit::TodoInput {
                        warn("open todo input", open_todo_input(hwnd));
                    } else if target == ModuleHit::Quota(render::QuotaHit::Configure) {
                        warn("open quota settings", settings::open_page(hwnd, settings::QUOTA_PAGE));
                    } else if apply_list_action(target) {
                        hover_list(module_hit(hwnd, x, y));
                        warn("update list", redraw(hwnd));
                    }
                }
                return Some(LRESULT(0));
            }
            if let Some(drag) = RESIZING.get() {
                warn("final resize", update_resize(hwnd, drag).map(|_| ()));
                finish_resize(hwnd);
                return Some(LRESULT(0));
            }
            if let Some(press) = CARD_PRESS.get() {
                let result = release_card(hwnd, press, lparam);
                if result.is_err() { clear_pointer(hwnd); }
                warn("release card", result);
                warn("card release redraw", redraw(hwnd));
                return Some(LRESULT(0));
            }
            if let Some(pressed) = PRESS.take() {
                if GetCapture() == hwnd { let _ = ReleaseCapture(); }
                let hit = button_at(hwnd, lparam);
                HOVER.set(hit);
                if hit == Some(pressed) {
                    let command = match pressed {
                        ControlButton::Order => smtc::MediaCommand::CycleOrder,
                        ControlButton::Previous => smtc::MediaCommand::Previous,
                        ControlButton::PlayPause => smtc::MediaCommand::PlayPause,
                        ControlButton::Next => smtc::MediaCommand::Next,
                    };
                    if matches!(pressed, ControlButton::Previous | ControlButton::Next) {
                        RENDERER.with(|slot| {
                            if let Ok(mut state) = slot.try_borrow_mut() {
                                if let Some(renderer) = state.as_mut() {
                                    renderer.record_navigation(pressed == ControlButton::Previous);
                                }
                            }
                        });
                    }
                    WORKER.with(|slot| {
                        if let Some(worker) = slot.borrow().as_ref() { worker.command(command); }
                    });
                }
                warn("button up", redraw(hwnd));
            }
            Some(LRESULT(0))
        }
        WM_CAPTURECHANGED => {
            finish_resize(hwnd);
            if PRESS.take().is_some() { HOVER.set(None); warn("capture changed", redraw(hwnd)); }
            Some(LRESULT(0))
        }
        _ => None,
    }
}

#[cfg(test)]
mod peek_tests {
    use super::*;

    #[test]
    fn wheel_cycles_enabled_pages_in_both_directions_without_skipping() {
        use ActiveModule::*;
        let mut state = ListState::default();
        let mut c = config::Config { enable_todo: true, enable_clipboard: true, ..Default::default() };
        for (current, next) in [(Music, Todo), (Todo, Clipboard), (Clipboard, Music)] {
            assert_eq!(state.page_by(&c, current, -120), Some(next));
            assert_eq!(state.page_by(&c, next, 120), Some(current));
        }
        c.enable_todo = false;
        assert_eq!(state.page_by(&c, Music, -120), Some(Clipboard));
        assert_eq!(state.page_by(&c, Clipboard, -120), Some(Music));
        c.enable_clipboard = false;
        c.enable_todo = true;
        assert_eq!(state.page_by(&c, Music, 120), Some(Todo));
        assert_eq!(state.page_by(&c, Todo, -120), Some(Music));
        c.enable_clipboard = false;
        c.enable_todo = false;
        assert_eq!(state.page_by(&c, Music, -120), None);
        let r = render::card_rect_at(&c, 1.0, 1.0, 1.0);
        let p = POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
        assert_eq!(wheel_region(&c, 1.0, 1.0, true, 1.0, Music, p), None);
    }

    #[test]
    fn quota_follows_enabled_pages_and_only_its_deep_viewport_scrolls() {
        use ActiveModule::*;
        use WheelRegion::*;
        let mut c = config::Config { enable_quota: true, ..Default::default() };
        let mut state = ListState::default();
        assert_eq!(state.page_by(&c, Music, -120), Some(Quota));
        assert_eq!(state.page_by(&c, Quota, -120), Some(Music));
        c.enable_todo = true;
        c.enable_clipboard = true;
        for (from, to) in [(Music, Todo), (Todo, Clipboard), (Clipboard, Quota), (Quota, Music)] {
            assert_eq!(state.page_by(&c, from, -120), Some(to));
            assert_eq!(state.page_by(&c, to, 120), Some(from));
        }
        for scale in [0.75, 1.0, 1.5] {
            for depth in [0.0, 1.0] {
                let card = render::card_rect_at(&c, 1.0, depth, scale);
                let top = render::module_content_top(&c, 1.0, depth, scale);
                let x = (card.left + card.right) / 2;
                let route = |y| wheel_region(&c, scale, 1.0, depth > 0.5, depth, Quota, POINT { x, y });
                assert_eq!(route((top - 12.0 * scale) as i32), Some(Pages));
                assert_eq!(route((top + 18.0 * scale) as i32), Some(Pages));
                let center = (top as i32 + card.bottom) / 2;
                assert_eq!(route(center), Some(if depth > 0.5 { List } else { Pages }));
            }
        }
    }

    #[test]
    fn notification_wheel_respects_enabled_order_and_deep_content_bounds() {
        use ActiveModule::*;
        use WheelRegion::*;
        let mut c = config::Config { enable_notifications: true, ..Default::default() };
        let mut state = ListState::default();
        assert_eq!(state.page_by(&c, Music, -120), Some(Notifications));
        assert_eq!(state.page_by(&c, Notifications, -120), Some(Music));
        c.enable_todo = true;
        c.enable_clipboard = true;
        c.enable_quota = true;
        for (from, to) in [(Music, Todo), (Todo, Clipboard), (Clipboard, Quota),
            (Quota, Notifications), (Notifications, Music)] {
            assert_eq!(state.page_by(&c, from, -120), Some(to));
            assert_eq!(state.page_by(&c, to, 120), Some(from));
        }
        for scale in [0.75, 1.0, 1.5] {
            for depth in [0.0, 1.0] {
                let card = render::card_rect_at(&c, 1.0, depth, scale);
                let top = render::module_content_top(&c, 1.0, depth, scale);
                let x = (card.left + card.right) / 2;
                let route = |y| wheel_region(&c, scale, 1.0, depth > 0.5, depth, Notifications, POINT { x, y });
                assert_eq!(route((top - 12.0 * scale) as i32), Some(Pages));
                assert_eq!(route((top + 18.0 * scale) as i32), Some(Pages));
                assert_eq!(route((top as i32 + card.bottom) / 2), Some(if depth > 0.5 { List } else { Pages }));
            }
        }
        c.enable_notifications = false;
        assert_eq!(state.page_by(&c, Quota, -120), Some(Music));
    }

    #[test]
    fn wheel_accumulates_partial_ticks_but_never_carries_them_across_regions() {
        use ActiveModule::*;
        let c = config::Config { enable_todo: true, enable_clipboard: true, ..Default::default() };
        let mut state = ListState::default();
        for _ in 0..3 { assert_eq!(state.page_by(&c, Music, -30), None); }
        assert_eq!(state.page_by(&c, Music, -60), Some(Todo));
        assert_eq!(state.wheel, -30);
        assert_eq!(state.page_by(&c, Todo, -90), Some(Clipboard));
        assert_eq!(state.page_by(&c, Clipboard, 360), Some(Todo));
        assert_eq!(state.page_by(&c, Todo, -60), None);
        assert!(!state.scroll_by(-60, 8));
        assert_eq!(state.page_by(&c, Todo, -60), None);
        assert!(!state.scroll_by(-60, 8));
        assert!(state.scroll_by(-60, 8));
        assert_eq!(state.scroll, 1);
    }

    #[test]
    fn wheel_respects_hover_depth_list_body_and_header_on_every_dock() {
        use ActiveModule::*;
        use WheelRegion::*;
        for dock_mode in DockMode::ALL {
            let c = config::Config { dock_mode, enable_todo: true, enable_clipboard: true, ..Default::default() };
            for s in [0.75, 1.0, 1.5] {
                for (deep, d) in [(false, 0.0), (true, 0.49), (true, 0.5), (true, 1.0), (false, 0.8)] {
                    let r = render::card_rect_at(&c, 1.0, d, s);
                    let top = render::module_content_top(&c, 1.0, d, s) as i32;
                    let x = (r.left + r.right) / 2;
                    let body = POINT { x, y: top };
                    let header = POINT { x, y: top - 1 };
                    for module in [Music, Todo, Clipboard] {
                        let route = |p| wheel_region(&c, s, 1.0, deep, d, module, p);
                        assert_eq!(route(header), Some(Pages));
                        assert_eq!(route(POINT { x: r.right, y: top }), None);
                        assert_eq!(wheel_region(&c, s, 0.89, deep, d, module, body), None);
                        if module != Music && deep && d >= 0.5 {
                            assert_eq!(route(body), Some(List));
                            let mut state = ListState::default();
                            assert!(!state.scroll_by(-120, 0));
                            assert_eq!(route(body), Some(List));
                        } else {
                            assert_eq!(route(body), Some(Pages));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn wheel_retains_fractional_detents_clamps_and_resets_on_switch() {
        let mut state = ListState::default();
        assert!(!state.scroll_by(120, 10));
        assert!(!state.scroll_by(-60, 10));
        assert!(state.scroll_by(-60, 10));
        assert_eq!(state.scroll, 1);
        assert!(state.scroll_by(-1200, 10));
        assert_eq!(state.scroll, 10);
        assert!(!state.scroll_by(-120, 10));
        assert!(state.scroll_by(120, 4));
        assert_eq!(state.scroll, 3);
        assert!(state.scroll_by(1200, 4));
        assert_eq!(state.scroll, 0);
        assert!(state.scroll_by(-240, 4));
        assert!(!state.scroll_by(-30, 4));
        LIST.set(state);
        CONFIG.with(|slot| slot.borrow_mut().enable_clipboard = true);
        MODULE.set(ActiveModule::Music);
        crate::select_module(ActiveModule::Clipboard);
        assert_eq!((LIST.get().scroll, LIST.get().wheel), (0, 0));
        crate::select_module(ActiveModule::Music);
    }

    #[test]
    fn successful_copy_has_one_deadline_and_failed_copy_never_claims_success() {
        let mut state = ListState::default();
        let now = Instant::now();
        assert!(!state.copy_result(0, false, now));
        assert!(state.copy_result(2, true, now));
        assert_eq!(state.copied.map(|c| c.0), Some(2));
        let end = now + Duration::from_millis(900);
        assert_eq!(state.deadline(now), Some(end));
        assert_eq!(state.deadline(end), None);
        assert!(state.copied.is_none());
        assert!(state.copy_result(1, true, now));
        assert!(state.copy_result(1, false, now));
        assert!(state.copied.is_none());
    }

    #[test]
    fn inline_input_lives_only_on_a_stationary_deep_todo_card() {
        use ActiveModule::*;
        for module in [Todo, Music, Clipboard, Quota, Notifications] {
            for deep in [false, true] {
                for dragging in [false, true] {
                    assert_eq!(can_edit(module, deep, dragging), (module, deep, dragging) == (Todo, true, false));
                }
            }
        }
    }

    #[test]
    fn folded_body_capture_keeps_every_dock_until_release() {
        use DockMode::*;
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1000 };
        let monitor = MONITORINFO { rcWork: work, rcMonitor: work, ..Default::default() };
        let limit = SIZE { cx: 4, cy: 6 };
        let window = RECT { left: 500, top: 160, ..Default::default() };
        for dock_mode in [Island, IslandTop, Strip, MiniLeft, MiniRight] {
            let mut c = config::Config { dock_mode, ..Default::default() };
            let (base, _, _) = island_axis(&c, &monitor, 1.0, 0.0, 0.0);
            c.island_offset_x = window.left - base;
            CONFIG.with(|slot| *slot.borrow_mut() = c.clone());
            let r = render::card_rect(&c, 0.0, 1.0);
            let center = POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
            let press = CardPress::new(&c, 96, window, center, 0.0, 0.0);
            CARD_PRESS.set(Some(press));
            assert_eq!(press.release(false), Release::Expand);
            let mut dragging = false;
            for (dx, dy) in [(4, 6), (5, 6), (90, 11), (-20, -30), (0, 0)] {
                let cursor = POINT { x: press.origin.x + dx, y: press.origin.y + dy };
                dragging = press.dragged(cursor, limit, dragging);
                assert_eq!(dragging, (dx, dy) != (4, 6));
                assert_eq!(held_level(), Some(false));
                assert_eq!(frame_config().dock_mode, dock_mode);
                if !dragging { continue; }
                match press.target {
                    DragTarget::Island { top, offset } => {
                        assert!(matches!(dock_mode, Island | IslandTop));
                        let (x, saved) = island_drag(&c, &monitor, 96, offset, dx, 0.0, 0.0);
                        assert_eq!((x, top), (window.left + dx, window.top));
                        assert_eq!(base + saved, x);
                    }
                    DragTarget::Card { grip } => {
                        assert!(matches!(dock_mode, Strip | MiniLeft | MiniRight));
                        let p = drag_dock_origin(r, work, cursor, grip);
                        assert_eq!((p.x, p.y), (window.left + dx, window.top + dy));
                    }
                }
            }
            assert_eq!(press.release(dragging), Release::Drop);
            CARD_PRESS.set(None);
            let mut state = DockInteraction { wait_for_leave: true, ..Default::default() };
            assert_eq!(state.advance(&c, true, 0.0, Instant::now()), (false, None));
            state.advance(&c, false, 0.0, Instant::now());
            assert!(!state.wait_for_leave);
        }
    }

    #[test]
    fn open_body_toggles_depth_only_for_a_click_even_after_returning_to_origin() {
        let threshold = SIZE { cx: 5, cy: 3 };
        for dock_mode in DockMode::ALL {
            let c = config::Config { dock_mode, ..Default::default() };
            for deep in [false, true] {
                DEEP.set(deep);
                let d = if deep { 1.0 } else { 0.0 };
                let r = render::card_rect_at(&c, 1.0, d, 1.0);
                let point = POINT { x: r.left + 50, y: r.top + 50 };
                assert!(render::hit_test(&c, 96, 1.0, d, ActiveModule::Music, point.x, point.y).is_none());
                let press = CardPress::new(&c, 96, RECT::default(), point, 1.0, d);
                assert_eq!(matches!(press.target, DragTarget::Island { .. }),
                    matches!(dock_mode, DockMode::Island | DockMode::IslandTop));
                CARD_PRESS.set(Some(press));
                assert_eq!(held_level(), Some(true));
                for (dx, dy) in [(6, 0), (0, -4)] {
                    let p = POINT { x: point.x + dx, y: point.y + dy };
                    let moved = press.dragged(p, threshold, false);
                    assert_eq!(press.release(moved), Release::Drop);
                    assert_eq!(press.release(press.dragged(point, threshold, moved)), Release::Drop);
                    assert_eq!(DEEP.get(), deep);
                }
                let near = POINT { x: point.x - 5, y: point.y + 3 };
                assert_eq!(press.release(press.dragged(near, threshold, false)), Release::ToggleDepth);
                CARD_PRESS.set(None);
                toggle_depth();
                assert_eq!(DEEP.get(), !deep);
            }
        }
        DEEP.set(true);
        assert!(dismiss_deep());
        assert!(!dismiss_deep());
        DEEP_T.set(0.4);
        assert_eq!(held_level(), Some(true));
        DEEP_T.set(0.0);
        assert_eq!(held_level(), None);
    }

    #[test]
    fn expanded_islands_only_slide_even_after_a_vertical_or_large_drag() {
        let work = RECT { left: -1920, top: -144, right: 0, bottom: 900 };
        let monitor = MONITORINFO { rcWork: work, rcMonitor: work, ..Default::default() };
        for dock_mode in [DockMode::Island, DockMode::IslandTop] {
            let mut c = config::Config { dock_mode, enable_todo: true, ..Default::default() };
            for depth in [0.0, 1.0] {
                let (base, lo, hi) = island_axis(&c, &monitor, 1.0, 1.0, depth);
                let window = RECT { left: -1120, top: if dock_mode == DockMode::IslandTop { work.top } else { 320 },
                    ..Default::default() };
                c.island_offset_x = window.left - base;
                let press = CardPress::new(&c, 96, window, POINT { x: 48, y: 56 }, 1.0, depth);
                let DragTarget::Island { top, offset } = press.target else { panic!("island detached") };
                assert_eq!(top, window.top);
                for (dx, dy) in [(4, 0), (0, 4), (-5, 100), (4000, 600), (-4000, -600)] {
                    let cursor = POINT { x: press.origin.x + dx, y: press.origin.y + dy };
                    assert_eq!(press.release(press.dragged(cursor, SIZE { cx: 3, cy: 3 }, false)), Release::Drop);
                    let (x, saved) = island_drag(&c, &monitor, 96, offset, dx, 1.0, depth);
                    assert_eq!(x, (window.left + dx).clamp(lo, hi));
                    assert_eq!((base + saved).clamp(lo, hi), x);
                    if dx == 0 { assert_eq!(saved, offset); }
                }
            }
        }
    }

    #[test]
    fn expanded_edge_fit_is_not_saved_as_a_pill_move() {
        let work = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let monitor = MONITORINFO { rcWork: work, rcMonitor: work, ..Default::default() };
        for dock_mode in [DockMode::Island, DockMode::IslandTop] {
            let c = config::Config { dock_mode, ..Default::default() };
            let s = render::effective_scale(&c, 144);
            let (base, _, pill_max) = island_axis(&c, &monitor, s, 0.0, 0.0);
            let (_, _, card_max) = island_axis(&c, &monitor, s, 1.0, 1.0);
            assert!(pill_max > card_max);
            let offset = saved_axis(pill_max - base, 0, pill_max - base, 144);
            let (x, saved) = island_drag(&c, &monitor, 144, offset, 0, 1.0, 1.0);
            assert_eq!((x, saved), (card_max, offset));
            let (_, nudged) = island_drag(&c, &monitor, 144, offset, -6, 1.0, 1.0);
            assert!(physical(nudged, 144).abs_diff(pill_max - base - 6) <= 1);
        }
    }

    #[test]
    fn switching_enabled_modules_keeps_depth_and_disabling_restores_music() {
        use ActiveModule::*;
        CONFIG.with(|slot| slot.borrow_mut().enable_clipboard = true);
        for deep in [false, true] {
            DEEP.set(deep);
            for requested in [Clipboard, Music, Clipboard] {
                crate::select_module(requested);
                assert_eq!(MODULE.get(), requested);
                assert_eq!(DEEP.get(), deep);
            }
        }
        CONFIG.with(|slot| slot.borrow_mut().enable_clipboard = false);
        crate::select_module(MODULE.get());
        assert_eq!(MODULE.get(), Music);
        let c = frame_config();
        let plate = render::card_rect(&c, 1.0, 1.0);
        assert_eq!(plate.bottom - plate.top, c.height);
        for x in plate.left..plate.right {
            assert!(!matches!(render::hit_test(&c, 96, 1.0, 0.0, Music, x, plate.top + 10),
                Some(ControlHit::Module(_))));
        }
        DEEP.set(false);
    }

    #[test]
    fn release_alone_snaps_or_tears_off_and_landing_uses_visible_pixels() {
        let work = RECT { left: -1920, top: -40, right: 0, bottom: 1040 };
        let monitor = MONITORINFO { rcWork: work, rcMonitor: work, ..Default::default() };
        let now = Instant::now();
        for dock_mode in [DockMode::MiniLeft, DockMode::MiniRight] {
            let mut c = config::Config { dock_mode, ..Default::default() };
            let mini = RECT { left: -1050, top: 240, right: -1018, bottom: 340 };
            let Some(drop) = place_drop(&mut c, mini, &monitor, 96, false, 0.0, now) else {
                panic!("missing tear-off")
            };
            assert!(drop.opening());
            assert_eq!(c.dock_mode, DockMode::Floating);
            assert_eq!(drop.point(now, 0.0), (drop.from, false));
            assert_eq!(drop.point(now + Duration::from_millis(380), 1.0), (drop.to, true));
            let card = RECT { left: -340, top: 120, right: -4, bottom: 216 };
            let Some(drop) = place_drop(&mut c, card, &monitor, 96, true, 0.0, now) else {
                panic!("missing right edge snap")
            };
            assert_eq!(c.dock_mode, DockMode::MiniRight);
            assert_eq!(drop.point(now, 1.0), (drop.from, false));
            let folded = render::card_rect(&c, 0.0, 1.0);
            let (to, done) = drop.point(now + Duration::from_millis(370), 0.0);
            assert!(done);
            assert_eq!(to.x + folded.right - folded.left, work.right);
        }
    }

    #[test]
    fn temporary_deep_fit_returns_to_saved_l2_anchor() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let c = config::Config { dock_mode: DockMode::Floating, x: 1584, y: 984, ..Default::default() };
        let saved = saved_origin(&c, 96);
        for d in [0.0, 0.4, 1.0, 0.4, 0.0] {
            let p = dock_origin(&c, 1.0, work, saved, 1.0, d);
            let r = render::card_rect_at(&c, 1.0, d, 1.0);
            assert_eq!((p.x + r.right, p.y + r.bottom), (work.right, work.bottom));
            if d == 0.0 { assert_eq!(p, saved); }
        }
    }

    #[test]
    fn mini_settings_avoid_both_the_preview_and_docking_page() {
        let work = RECT { left: -2560, top: -144, right: 0, bottom: 1296 };
        for dock_mode in [DockMode::MiniLeft, DockMode::MiniRight] {
            for y in [-300, 300, 960] {
                let c = config::Config { dock_mode, y, enable_todo: true, ..Default::default() };
                let area = mini_preview_rect(&c, 144, work, 0.0);
                let size = SIZE { cx: 1140, cy: 750 };
                let stale = POINT { x: if dock_mode == DockMode::MiniLeft { work.left + 66 } else { -1206 },
                    y: area.top };
                for saved in [None, Some(stale)] {
                    let p = settings_origin(area, work, size, 144, saved);
                    for m in [0.0, 1.0] {
                        let origin = dock_origin(&c, 1.5, work, saved_origin(&c, 144), m, 0.0);
                        let plate = render::card_rect(&c, m, 1.5);
                        assert!(p.x >= origin.x + plate.right || p.x + size.cx <= origin.x + plate.left
                            || p.y >= origin.y + plate.bottom || p.y + size.cy <= origin.y + plate.top);
                    }
                }
            }
        }
    }

    #[test]
    fn settings_obeys_signed_work_bounds_and_scales_only_the_gap() {
        let work = RECT { left: -2560, top: -320, right: 0, bottom: 1080 };
        let card = RECT { left: -2100, top: -200, right: -1620, bottom: -64 };
        let size = SIZE { cx: 1080, cy: 720 };
        let p = settings_origin(card, work, size, 144, None);
        assert_eq!((p.x, p.y), (-1602, -200));
        let saved = POINT { x: -2400, y: 50 };
        let p = settings_origin(card, work, size, 144, Some(saved));
        assert_eq!((p.x, p.y), (saved.x, saved.y));
        let p = settings_origin(card, work, size, 144, Some(POINT { x: -2150, y: -230 }));
        assert!(p.x >= card.right || p.y >= card.bottom || p.x + size.cx <= card.left || p.y + size.cy <= card.top);
    }

    #[test]
    fn cramped_settings_placement_minimizes_overlap_and_keeps_title_reachable() {
        let work = RECT { left: -1000, top: 0, right: 0, bottom: 650 };
        let card = RECT { left: -600, top: 200, right: -200, bottom: 500 };
        let p = settings_origin(card, work, SIZE { cx: 800, cy: 560 }, 96, None);
        assert_eq!(p.x, -1000); // Covers 400 x 300 on the right, but only 200 x 300 here.
        let p = settings_origin(card, work, SIZE { cx: 1200, cy: 700 }, 96, None);
        assert_eq!((p.x, p.y), (work.left, work.top));
    }

    #[test]
    fn dock_resize_hits_only_the_folded_inward_mini_edge_or_either_island_edge() {
        for dpi in [96, 144] {
            for (dock_mode, left, right) in [
                (DockMode::Strip, false, false),
                (DockMode::MiniLeft, false, true),
                (DockMode::MiniRight, true, false),
                (DockMode::Island, true, true),
                (DockMode::IslandTop, true, true),
            ] {
                let c = config::Config { dock_mode, ..Default::default() };
                let r = render::card_rect(&c, 0.0, render::effective_scale(&c, dpi));
                let y = (r.top + r.bottom) / 2;
                let hit = |m, x| dock_resize_edge(&c, dpi, m, x, y).is_some();
                assert_eq!(hit(0.0, r.left + (5 * dpi / 96) as i32), left);
                assert_eq!(hit(0.0, r.right - 1 - (5 * dpi / 96) as i32), right);
                assert!(!hit(0.0, (r.left + r.right) / 2));
                assert!(!hit(0.1, r.left + (5 * dpi / 96) as i32));
            }
        }
    }

    #[test]
    fn mini_peek_expires_at_deadline_or_yields_to_hover_or_pin() {
        let c = config::Config { dock_mode: DockMode::MiniRight, ..Default::default() };
        let now = Instant::now();
        let end = now + Duration::from_millis(2080);
        for (hover, pin) in [(false, false), (true, false), (false, true)] {
            let mut dock = DockInteraction { peek: 1.7, peek_end: Some(end), ..Default::default() };
            assert_eq!(dock.advance(&c, false, 1.0, now), (true, Some(end)));
            dock.pinned = pin;
            if hover || pin {
                assert_eq!(dock.advance(&c, hover, 1.0, now), (true, None));
                assert_eq!(dock.advance(&c, hover, 1.0, end), (true, None));
            }
            dock.pinned = false;
            assert_eq!(dock.advance(&c, false, 1.0, end), (false, None));
        }
    }

    #[test]
    fn maximum_card_scale_mini_can_drag_to_all_four_corners_and_return_after_expansion() {
        use config::{CardStyle, MiniStyle, MAX_CARD_SCALE};
        let work = RECT { left: -1920, top: -233, right: 0, bottom: 847 };
        for dpi in [96, 120, 144] {
            for dock_mode in [DockMode::MiniLeft, DockMode::MiniRight] {
                for card_style in [CardStyle::Horizontal, CardStyle::Portrait] {
                    for mini_style in [MiniStyle::Capsule, MiniStyle::Tab, MiniStyle::HalfDisc, MiniStyle::Vinyl] {
                        let c = config::Config { dock_mode, card_style, mini_style,
                            card_scale: MAX_CARD_SCALE, ..Default::default() };
                        let s = render::effective_scale(&c, dpi);
                        let r = render::card_rect(&c, 0.0, s);
                        let canvas = render::physical_size(&c, s);
                        let left = dock_mode == DockMode::MiniLeft;
                        for top in [true, false] {
                            let cursor = POINT { x: if left { work.left } else { work.right - 1 },
                                y: if top { work.top } else { work.bottom - 1 } };
                            let drag = drag_dock_origin(r, work, cursor, (0.5, 0.5));
                            let y = saved_axis(drag.y, work.top - r.top, work.bottom - r.bottom, dpi);
                            let saved = POINT { x: 0, y: physical(y, dpi) };
                            let anchor = dock_origin(&c, s, work, saved, 0.0, 0.0);
                            assert_eq!((drag.x, drag.y), (anchor.x, anchor.y));
                            assert_eq!(if left { anchor.x + r.left } else { anchor.x + r.right },
                                if left { work.left } else { work.right });
                            assert_eq!(if top { anchor.y + r.top } else { anchor.y + r.bottom },
                                if top { work.top } else { work.bottom });
                            assert!(if top { anchor.y < work.top } else { anchor.y + canvas.cy > work.bottom });

                            let mut previous = anchor;
                            for frame in 1..=20 {
                                let m = frame as f32 / 20.0;
                                let p = dock_origin(&c, s, work, saved, m, 0.0);
                                let visible = render::card_rect(&c, m, s);
                                assert!(p.x + visible.left >= work.left && p.x + visible.right <= work.right);
                                assert!(p.y + visible.top >= work.top && p.y + visible.bottom <= work.bottom);
                                assert!(p.y.abs_diff(previous.y) <= (canvas.cy / 20 + 2) as u32);
                                previous = p;
                            }
                            let closed = dock_origin(&c, s, work, saved, 0.0, 0.0);
                            assert_eq!((closed.x, closed.y), (anchor.x, anchor.y));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn seek_requires_a_live_track_and_keeps_capture_beyond_the_bar() {
        let mut t = smtc::TimelineSnapshot {
            track_id: 21, frozen: false, start_ms: 300, position_ms: 350, end_ms: 300, captured_at: Instant::now(),
        };
        assert_eq!(seek_track(None), None);
        assert_eq!(seek_track(Some(t)), None);
        t.end_ms = 500;
        assert_eq!(seek_track(Some(t)), Some(21));
        let r = RECT { left: 20, top: 50, right: 121, bottom: 58 };
        for p in [(19, 50), (121, 50), (20, 49), (120, 58)] {
            assert!(seek_target(r, p, 21, None).is_none());
        }
        let start = seek_target(r, (70, 50), 21, None);
        assert_eq!(start.map(|s| s.progress), Some(0.5));
        for (x, progress) in [(-500, 0.0), (20, 0.0), (45, 0.25), (120, 1.0), (500, 1.0)] {
            assert_eq!(seek_target(r, (x, -10), 21, start).map(|s| s.progress), Some(progress));
        }
        assert!(seek_target(r, (70, 50), 22, start).is_none());
    }

    #[test]
    fn strip_drag_preserves_all_edges_through_open_close_at_fractional_dpi() {
        let work = RECT { left: -2153, top: -217, right: -19, bottom: 1031 };
        for dpi in [96, 120, 144, 168, 192] {
            for card_style in [config::CardStyle::Horizontal, config::CardStyle::Portrait] {
                let mut c = config::Config { dock_mode: DockMode::Strip, card_style,
                    card_scale: MAX_CARD_SCALE, ..Default::default() };
                let s = render::effective_scale(&c, dpi);
                let strip = render::card_rect(&c, 0.0, s);
                for x in [work.left, -1050, work.right - 1] {
                    for y in [work.top, 420, work.bottom - 1] {
                        let drag = drag_dock_origin(strip, work, POINT { x, y }, (0.3, 0.5));
                        save_strip_anchor(&mut c, drag, work, work, dpi);
                        let saved = saved_origin(&c, dpi);
                        let folded = dock_origin(&c, s, work, saved, 0.0, 0.0);
                        assert_eq!(c.dock_mode, DockMode::Strip);
                        assert!(folded.x.abs_diff(drag.x) <= 1 && folded.y.abs_diff(drag.y) <= 1);
                        if x == work.left { assert_eq!(folded.x + strip.left, work.left); }
                        if x == work.right - 1 { assert_eq!(folded.x + strip.right, work.right); }
                        if y == work.top { assert_eq!(folded.y + strip.top, work.top); }
                        if y == work.bottom - 1 { assert_eq!(folded.y + strip.bottom, work.bottom); }
                        for m in [0.05, 0.25, 0.5, 0.95, 1.0, 0.5, 0.0] {
                            let p = dock_origin(&c, s, work, saved, m, 0.0);
                            let r = render::card_rect(&c, m, s);
                            assert!(p.x + r.left >= work.left && p.x + r.right <= work.right);
                            assert!(p.y + r.top >= work.top && p.y + r.bottom <= work.bottom);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn strip_body_moves_card_and_island_and_snap_is_optional() {
        let work = RECT { left: -1920, top: 0, right: 0, bottom: 1040 };
        let mut c = config::Config { dock_mode: DockMode::Strip, ..Default::default() };
        let r = render::card_rect(&c, 0.0, 1.0);
        let initial = POINT { x: -1100, y: 500 };
        let moved = POINT { x: -1010, y: 432 };
        let mut last = None;
        for cursor in [initial, moved] {
            let p = drag_dock_origin(r, work, cursor, (0.25, 0.5));
            save_strip_anchor(&mut c, p, work, work, 96);
            let card = dock_origin(&c, 1.0, work, saved_origin(&c, 96), 1.0, 0.0);
            assert_eq!(card.x + r.left + 36, cursor.x);
            assert_eq!(card.y + r.top + 4, cursor.y);
            let main = render::card_rect(&c, 1.0, 1.0);
            assert_eq!(work.left + c.island_offset_x + c.island_width / 2, card.x + (main.left + main.right) / 2);
            if let Some((x, y, offset)) = last {
                assert_eq!((c.x - x, c.y - y, c.island_offset_x - offset), (90, -68, 90));
            }
            last = Some((c.x, c.y, c.island_offset_x));
        }
        let near = POINT { x: work.left - r.left + 8, y: work.bottom - r.bottom - 8 };
        for enabled in [false, true] {
            c.edge_snap_enabled = enabled;
            save_strip_anchor(&mut c, near, work, work, 96);
            let gap = if enabled { 0 } else { 8 };
            let p = saved_origin(&c, 96);
            assert_eq!((p.x + r.left, p.y + r.bottom), (work.left + gap, work.bottom - gap));
        }
    }

    #[test]
    fn snap_prefers_the_closer_edge_and_resolves_equal_distances_to_the_left() {
        let work = RECT { left: -1920, right: 0, ..Default::default() };
        for (left, right, mode) in [
            (-1915, -5, DockMode::MiniLeft), (-1912, -3, DockMode::MiniRight),
            (-1918, -7, DockMode::MiniLeft), (-1700, -20, DockMode::Floating),
        ] {
            assert_eq!(snap_mode(RECT { left, right, ..Default::default() }, work, 10), mode);
        }
    }
}
