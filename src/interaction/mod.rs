//! Pointer input, dock state, and window placement in physical screen coordinates.
mod dock;
mod hit;
mod list;
mod placement;

use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{self, DockMode};
use crate::frame::{redraw, redraw_frame};
use crate::render::{self, ActiveModule, ControlButton, ControlHit, ModuleHit};
use crate::win32::{mouse_xy, track_mouse_leave, WM_MOUSELEAVE_MSG};
use crate::{inline_edit, log, settings, smtc, warn, CONFIG, WORKER};

pub(crate) use dock::{
    advance_dock, arm_mini_peek, clear_dock_hover, dismiss_deep, dock_pinned, escape, frame_config,
    folded, holding_card, landing_origin, open_module, reset_dock, settling, shelf_hover, shown_page, toggle_card, toggle_dock_pin,
};
pub(crate) use hit::{finish_resize, on_card, over_favorite, rebase_resize, resize_frame_due, seek_preview};
pub(crate) use list::{
    apply_list_action, list_changed, list_deadline, release_disabled, submit_todo, sync_inline, with_module_view,
};
pub(crate) use placement::{
    align_new_strip, card_screen_rect, configured_origin, dock_frame_origin, float_from_strip, monitor_bounds,
    position, save_position, settings_origin, startup_monitor_point,
};

use dock::{move_press, press_card, release_card, DockInteraction, Landing};
use hit::{music_tap, resize_grip, resize_origin, update_resize, ResizeDrag, ResizeEdge, SeekDrag};
use list::{hover_list, open_todo_input, reset_wheel, route_wheel, target_at, CardTarget, ListState};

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
    notice: Option<crate::notice::Hit>,
}

fn beyond_drag(origin: POINT, cursor: POINT, threshold: SIZE) -> bool {
    cursor.x.abs_diff(origin.x) > threshold.cx.max(1) as u32
        || cursor.y.abs_diff(origin.y) > threshold.cy.max(1) as u32
}

impl CardPress {
    fn new(c: &config::Config, dpi: u32, window: RECT, point: POINT, morph: f32, r: RECT) -> Self {
        let notice = crate::notice::hit(c, dpi, morph, point.x, point.y);
        let expanded = c.dock_mode.is_free() || morph == 1.0 || (notice.is_some() && morph > 0.0);
        // Expansion changes click behavior, not docking. Only the explicit
        // settings/tray switch can take an island off its horizontal rail.
        let target = if matches!(c.dock_mode, DockMode::Island | DockMode::IslandTop) {
            DragTarget::Island { top: window.top, offset: c.island_offset_x }
        } else {
            DragTarget::Card { grip: (
                (point.x - r.left) as f32 / (r.right - r.left) as f32,
                (point.y - r.top) as f32 / (r.bottom - r.top) as f32,
            ) }
        };
        let origin = POINT { x: window.left + point.x, y: window.top + point.y };
        Self { origin, target, expanded, notice }
    }

    fn dragged(self, cursor: POINT, threshold: SIZE, was_dragging: bool) -> bool {
        was_dragging || beyond_drag(self.origin, cursor, threshold)
    }

    fn release(self, dragged: bool) -> Release {
        if dragged { Release::Drop }
        else if let Some(hit) = self.notice { Release::Notice(hit) }
        else if self.expanded { Release::ToggleDepth }
        else { Release::Expand }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Release { Drop, Expand, ToggleDepth, Notice(crate::notice::Hit) }

thread_local! {
    static SKIP_MIDDLE_UP: Cell<bool> = const { Cell::new(false) };
    static VOLUME_REMAINDER: Cell<i32> = const { Cell::new(0) };
    static SEEK: Cell<Option<SeekDrag>> = const { Cell::new(None) };
    static LIST: Cell<ListState> = Cell::new(ListState::default());
    static SHELF_DOWN: Cell<POINT> = const { Cell::new(POINT { x: 0, y: 0 }) };
    pub(crate) static DROP_HOVER: Cell<bool> = const { Cell::new(false) };
    static TARGET: Cell<Option<CardTarget>> = const { Cell::new(None) };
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
}

pub(crate) fn pointer_busy() -> bool {
    holding_card() || is_dragging() || RESIZING.get().is_some() || SEEK.get().is_some()
        || TARGET.get().is_some() || DROP_HOVER.get() || crate::shelf::OUTGOING.get()
}

pub(crate) fn is_dragging() -> bool { DRAGGING.get() }

pub(crate) fn pressed_button() -> Option<ControlButton> {
    TARGET.get().and_then(CardTarget::playback)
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
    if TARGET.take().is_some() { music_tap(None); }
    hover_list(None);
    SEEK.set(None);
    if let Some(press) = CARD_PRESS.take() {
        if press.notice.is_some() { crate::notice::dismiss(); }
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
    if GetCapture() == hwnd { let _ = ReleaseCapture(); }
}

pub(super) fn volume_blocks(x: i32, y: i32) -> bool {
    crate::RENDERER.with(|slot| slot.try_borrow().is_ok_and(|renderer|
        renderer.as_ref().is_some_and(|r| r.volume_blocks(x, y))))
}

fn media_pointer_ready() -> bool {
    !inline_edit::is_open() && !pointer_busy() && !crate::FULLSCREEN_HIDDEN.get()
        && !CONFIG.with(|c| c.borrow().click_through) && !crate::runtime::switching()
}

// Some(0) still consumes a fractional Shift detent. Never pass it to a list.
fn volume_steps(w: WPARAM) -> Option<i32> {
    if w.0 & 0x0004 == 0 { // MK_SHIFT
        VOLUME_REMAINDER.set(0);
        return None;
    }
    let sum = VOLUME_REMAINDER.get() + i32::from((w.0 >> 16) as i16);
    VOLUME_REMAINDER.set(sum % WHEEL_DELTA as i32);
    Some(sum / WHEEL_DELTA as i32)
}

pub(crate) unsafe fn pointer_message(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    // Down can cancel a drag or commit an inline edit before the matching up.
    if message == WM_MBUTTONDOWN { SKIP_MIDDLE_UP.set(!media_pointer_ready()); }
    // The transition canvas has no live targets; its coordinates are not
    // those of either endpoint.
    if matches!(message, WM_MOUSEWHEEL | WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_RBUTTONUP) && crate::runtime::switching() {
        return Some(LRESULT(0));
    }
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
            let next = drag.update(hwnd, lparam);
            if let (WM_MOUSEMOVE, Some(target)) = (message, next) {
                if target != drag {
                    SEEK.set(Some(target));
                    warn("preview seek", redraw(hwnd));
                }
            } else {
                // Clear before ReleaseCapture can synchronously re-enter the window.
                clear_pointer(hwnd);
                if let (WM_LBUTTONUP, Some(target)) = (message, next) {
                    send_media(smtc::MediaCommand::Seek {
                        track_id: drag.track_id, progress: target.progress,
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
    if TARGET.get().is_some() && (matches!(message, WM_CAPTURECHANGED | WM_CANCELMODE | WM_KILLFOCUS
        | WM_DPICHANGED | WM_DISPLAYCHANGE | WM_SETTINGCHANGE | WM_SHOWWINDOW)
        || (message == WM_ACTIVATEAPP && wparam.0 == 0)
        || (message == WM_KEYDOWN && wparam.0 == crate::VK_ESCAPE_KEY)) {
        clear_pointer(hwnd);
        warn("cancel target", redraw(hwnd));
    }
    match message {
        WM_MOUSEACTIVATE if (lparam.0 >> 16) as u32 == WM_LBUTTONDOWN => {
            let mut point = POINT::default();
            if GetCursorPos(&mut point).is_ok() && ScreenToClient(hwnd, &mut point).as_bool()
                && volume_blocks(point.x, point.y) {
                return Some(LRESULT(MA_NOACTIVATE as isize));
            }
            None
        }
        WM_MBUTTONUP => {
            if !SKIP_MIDDLE_UP.take() && media_pointer_ready() && IsWindowVisible(hwnd).as_bool()
                && on_card(hwnd, lparam) {
                send_media(smtc::MediaCommand::PlayPause);
            }
            Some(LRESULT(0))
        }
        WM_MOUSEWHEEL => {
            if let Some(steps) = volume_steps(wparam) {
                reset_wheel();
                let (x, y) = mouse_xy(lparam);
                let mut p = POINT { x, y };
                if media_pointer_ready() && IsWindowVisible(hwnd).as_bool()
                    && ScreenToClient(hwnd, &mut p).as_bool() && hit::on_card_at(hwnd, p.x, p.y) {
                    if steps != 0 {
                        match crate::audio::adjust_volume(steps) {
                            Ok(state) => {
                                crate::runtime::try_update_renderer(|r| r.volume.trigger(state, steps, std::time::Instant::now()));
                                warn("show volume", redraw(hwnd));
                            }
                            Err(err) => warn("adjust endpoint volume", Err(err)),
                        }
                    }
                } else {
                    VOLUME_REMAINDER.set(0);
                }
            } else {
                route_wheel(hwnd, wparam, lparam);
            }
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
                    None if crate::notice::active() => {
                        let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd);
                        let action = CONFIG.with(|s| crate::notice::hit(&s.borrow(), dpi, MORPH.get(), point.x, point.y));
                        matches!(action, Some(crate::notice::Hit::Open(_) | crate::notice::Hit::Back(_))).then_some(IDC_HAND)
                    }
                    None => match target_at(hwnd, point.x, point.y) {
                        Some(CardTarget::Row(a)) if a.hit == ModuleHit::TodoInput => Some(IDC_IBEAM),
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
            if let Some(CardTarget::Row(action)) = TARGET.get() {
                if let ModuleHit::ShelfCopy(i) = action.hit {
                    let mut cursor = POINT::default();
                    let threshold = SIZE { cx: GetSystemMetrics(SM_CXDRAG), cy: GetSystemMetrics(SM_CYDRAG) };
                    if GetCursorPos(&mut cursor).is_ok() && beyond_drag(SHELF_DOWN.get(), cursor, threshold) {
                        TARGET.take();
                        hover_list(None);
                        if GetCapture() == hwnd && ReleaseCapture().is_ok()
                            && wparam.0 & windows::Win32::System::SystemServices::MK_LBUTTON.0 as usize != 0
                            && list::presented(hwnd, |card| card.pose) == Some(action.pose) {
                            let row = with_module_view(|view| action.live(view).then(|| view.shelf[i].clone()));
                            if let Some(row) = row { crate::shelf::drag(hwnd, &row); }
                        }
                        if IsWindow(hwnd).as_bool() { warn("drag shelf item", redraw(hwnd)); }
                        return Some(LRESULT(0));
                    }
                }
            }
            track_mouse_leave(hwnd);
            let (x, y) = mouse_xy(lparam);
            let target = target_at(hwnd, x, y);
            let button = target.and_then(CardTarget::playback);
            let changed = hover_list(match target { Some(CardTarget::Row(a)) => Some(a.hit), _ => None });
            if HOVER.replace(button) != button || changed || CONFIG.with(|c| !c.borrow().dock_mode.is_free()) {
                warn("hover", redraw(hwnd));
            }
            Some(LRESULT(0))
        }
        WM_MOUSELEAVE_MSG => {
            VOLUME_REMAINDER.set(0);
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
            if pointer_busy() { return Some(LRESULT(0)); }
            let (x, y) = mouse_xy(lparam);
            if volume_blocks(x, y) { return Some(LRESULT(0)); }
            if inline_edit::is_open() {
                let hit = target_at(hwnd, x, y);
                if !matches!(hit, Some(CardTarget::Row(a)) if a.object.is_some()) {
                    let closed = inline_edit::finish(false);
                    warn("finish todo", redraw(hwnd));
                    if !closed || matches!(hit, Some(CardTarget::Row(a)) if a.hit == ModuleHit::TodoInput) {
                        return Some(LRESULT(0));
                    }
                }
            }
            if crate::notice::active() {
                if resize_grip(hwnd, x, y).is_none() {
                    warn("press notification", press_card(hwnd, x, y, None));
                    return Some(LRESULT(0));
                }
                crate::notice::dismiss();
            }
            let mut bounds = None;
            if MORPH.get() >= 0.90 {
                let Some((pose, rect, target, track)) = list::presented(hwnd, |card|
                    (card.pose, card.bounds, CardTarget::on_card(card, x, y), card.track_at(x, y)))
                else { return Some(LRESULT(0)); };
                if let Some(target) = target {
                    if matches!(target, CardTarget::Row(a) if matches!(a.hit, ModuleHit::ShelfCopy(_))) {
                        let mut origin = POINT { x, y };
                        if !windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut origin).as_bool() {
                            return Some(LRESULT(0));
                        }
                        SHELF_DOWN.set(origin);
                    }
                    SetCapture(hwnd);
                    if GetCapture() == hwnd {
                        TARGET.set(Some(target));
                        if let CardTarget::Control(_, hit) = target {
                            HOVER.set(target.playback());
                            music_tap(Some(hit));
                            warn("control down", redraw(hwnd));
                        }
                    }
                    return Some(LRESULT(0));
                }
                if !render::details_visible(pose.depth) { return Some(LRESULT(0)); }
                // A disabled lane must not become a body drag or a depth toggle.
                if let Some(r) = track {
                    if let Some(drag) = SeekDrag::begin(hwnd, r, (x, y), pose.epoch) {
                        SetCapture(hwnd);
                        if GetCapture() == hwnd {
                            HOVER.set(None);
                            SEEK.set(Some(drag));
                            warn("begin seek", redraw(hwnd));
                        }
                    }
                    return Some(LRESULT(0));
                }
                bounds = Some(rect);
            }
            if let Some(edge) = resize_grip(hwnd, x, y) {
                let Some(drag) = resize_origin(hwnd, edge) else { return Some(LRESULT(0)); };
                SetCapture(hwnd);
                if GetCapture() != hwnd { return Some(LRESULT(0)); }
                RESIZING.set(Some(drag));
                crate::runtime::try_update_renderer(render::Renderer::clear_static_cache);
                if CONFIG.with(|slot| !slot.borrow().dock_mode.is_free()) {
                    DOCK.with(|slot| {
                        let mut dock = slot.borrow_mut();
                        dock.end_peek();
                        dock.transition = None;
                    });
                }
                return Some(LRESULT(0));
            }
            warn("press card", press_card(hwnd, x, y, bounds));
            Some(LRESULT(0))
        }
        WM_LBUTTONUP => {
            if let Some(press) = TARGET.take() {
                music_tap(None);
                // ReleaseCapture can dispatch messages. Recheck identity,
                // current presentation and live store after those callbacks.
                if GetCapture() != hwnd || ReleaseCapture().is_err() { return Some(LRESULT(0)); }
                let (x, y) = mouse_xy(lparam);
                HOVER.set(target_at(hwnd, x, y).and_then(CardTarget::playback));
                if volume_blocks(x, y) || !press.valid(hwnd, x, y) {
                    if matches!(press, CardTarget::Control(..)) { warn("cancel control", redraw(hwnd)); }
                    return Some(LRESULT(0));
                }
                match press {
                    CardTarget::Control(pose, hit) => run_control(hit, pose.epoch),
                    CardTarget::Row(action) => if let Some(hit) = list::release_row(action) {
                        match hit {
                            ModuleHit::TodoInput => warn("open todo input", open_todo_input(hwnd)),
                            ModuleHit::Mail(render::MailHit::Configure) =>
                                warn("open mail settings", settings::open_page(hwnd, settings::MAIL_PAGE)),
                            ModuleHit::Quota(render::QuotaHit::Configure) =>
                                warn("open quota settings", settings::open_page(hwnd, settings::QUOTA_PAGE)),
                            hit => { apply_list_action(hit); hover_list(None); }
                        }
                    },
                }
                warn("target up", redraw(hwnd));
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
            Some(LRESULT(0))
        }
        WM_CAPTURECHANGED => {
            finish_resize(hwnd);
            Some(LRESULT(0))
        }
        _ => None,
    }
}

fn run_control(hit: ControlHit, track_id: u64) {
    use smtc::MediaCommand;
    let command = match hit {
        ControlHit::Module(module) => return crate::enter_module(module),
        ControlHit::Favorite => {
            if !smtc::shared_snapshot().1.is_some_and(|m| m.is_cloudmusic()) { return; }
            MediaCommand::Favorite { track_id }
        }
        ControlHit::Playback(button) => match button {
            ControlButton::Order => {
                if smtc::shared_snapshot().1.and_then(|m| m.order.next()).is_none() { return; }
                MediaCommand::CycleOrder
            }
            ControlButton::PlayPause => MediaCommand::PlayPause,
            ControlButton::Previous | ControlButton::Next => {
                let previous = button == ControlButton::Previous;
                crate::runtime::try_update_renderer(|r| r.record_navigation(previous));
                if previous { MediaCommand::Previous } else { MediaCommand::Next }
            }
        },
    };
    send_media(command);
}

pub(crate) fn send_media(command: smtc::MediaCommand) {
    WORKER.with(|slot| {
        if let Some(worker) = slot.borrow().as_ref() { worker.command(command); }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_wheel_owns_partial_and_coalesced_ticks_only_while_shift_is_set() {
        let wheel = |delta: i16, keys: usize| WPARAM(((delta as u16 as usize) << 16) | keys);
        assert_eq!(volume_steps(wheel(120, 0)), None);
        assert_eq!(volume_steps(wheel(60, 4)), Some(0));
        assert_eq!(volume_steps(wheel(60, 4)), Some(1));
        assert_eq!(volume_steps(wheel(-240, 12)), Some(-2));
        assert_eq!(volume_steps(wheel(-60, 4)), Some(0));
        assert_eq!(volume_steps(wheel(-120, 8)), None);
        assert_eq!(volume_steps(wheel(-60, 4)), Some(0));
    }
}
