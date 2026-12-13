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
use crate::{inline_edit, log, settings, smtc, warn, CONFIG, RENDERER, WORKER};

pub(crate) use dock::{
    advance_dock, arm_mini_peek, clear_dock_hover, dismiss_deep, dock_pinned, escape, frame_config,
    holding_card, landing_origin, open_module, reset_dock, settling, toggle_dock_pin,
};
pub(crate) use hit::{finish_resize, on_card, over_favorite, rebase_resize, resize_frame_due, seek_preview};
pub(crate) use list::{
    apply_list_action, list_changed, list_deadline, release_disabled, submit_todo, sync_inline, with_module_view,
};
pub(crate) use placement::{
    card_screen_rect, dock_frame_origin, float_from_strip, monitor_bounds, position, save_position, settings_origin,
};

use dock::{move_press, press_card, release_card, DockInteraction, Landing};
use hit::{
    button_at, control_at, music_tap, on_progress, resize_grip, resize_origin, seek_at,
    update_resize, ResizeDrag, ResizeEdge, SeekDrag,
};
use list::{hover_list, module_hit, open_todo_input, reset_wheel, route_wheel, ListPress, ListState};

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

impl CardPress {
    fn new(c: &config::Config, dpi: u32, window: RECT, point: POINT, morph: f32, depth: f32) -> Self {
        let notice = crate::notice::hit(c, dpi, morph, point.x, point.y);
        let expanded = c.dock_mode.is_free() || morph == 1.0 || (notice.is_some() && morph > 0.0);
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
        Self { origin, target, expanded, notice }
    }

    fn dragged(self, cursor: POINT, threshold: SIZE, was_dragging: bool) -> bool {
        was_dragging || cursor.x.abs_diff(self.origin.x) > threshold.cx.max(1) as u32
            || cursor.y.abs_diff(self.origin.y) > threshold.cy.max(1) as u32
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
    static SEEK: Cell<Option<SeekDrag>> = const { Cell::new(None) };
    static LIST: Cell<ListState> = Cell::new(ListState::default());
    static LIST_PRESS: Cell<Option<ListPress>> = const { Cell::new(None) };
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

pub(crate) fn pointer_busy() -> bool {
    holding_card() || is_dragging() || RESIZING.get().is_some() || SEEK.get().is_some()
        || PRESS.get().is_some() || LIST_PRESS.get().is_some()
}

pub(crate) fn is_dragging() -> bool { DRAGGING.get() }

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
    PRESS.set(None);
    if GetCapture() == hwnd { let _ = ReleaseCapture(); }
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
    if LIST_PRESS.get().is_some() && (matches!(message, WM_CAPTURECHANGED | WM_CANCELMODE | WM_KILLFOCUS
        | WM_DPICHANGED | WM_DISPLAYCHANGE | WM_SETTINGCHANGE | WM_SHOWWINDOW)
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
                    None if crate::notice::active() => {
                        let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd);
                        let action = CONFIG.with(|s| crate::notice::hit(&s.borrow(), dpi, MORPH.get(), point.x, point.y));
                        matches!(action, Some(crate::notice::Hit::Open(_) | crate::notice::Hit::Back(_))).then_some(IDC_HAND)
                    }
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
            if inline_edit::is_open() || LIST_PRESS.get().is_some() { return Some(LRESULT(0)); }
            let (x, y) = mouse_xy(lparam);
            if crate::notice::active() {
                if resize_grip(hwnd, x, y).is_none() {
                    warn("press notification", press_card(hwnd, x, y));
                    return Some(LRESULT(0));
                }
                crate::notice::dismiss();
            }
            let migrated = render::CardManifest::supports(MODULE.get());
            if migrated && MORPH.get() >= 0.90 {
                let Some(target) = list::presented(hwnd, |card| ListPress::on_card(card, x, y)) else {
                    // No authoritative frame: don't reinterpret a stale row as a body press.
                    return Some(LRESULT(0));
                };
                if let Some(target) = target {
                    SetCapture(hwnd);
                    if GetCapture() == hwnd { LIST_PRESS.set(Some(target)); }
                    return Some(LRESULT(0));
                }
            }
            let hit = if migrated { None } else { control_at(hwnd, x, y) };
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
                if module == ActiveModule::Quota {
                    // A press passing over the tab is not consent to fetch.
                    let target = ListPress::QuotaEntry(MODULE.get(), LIST.get().revision);
                    SetCapture(hwnd);
                    if GetCapture() == hwnd { LIST_PRESS.set(Some(target)); }
                } else {
                    crate::select_module(module);
                    warn("switch module", redraw(hwnd));
                }
                return Some(LRESULT(0));
            }
            // The tabs remain visible across L2/L3. Under them, neither the
            // old controls nor the card body should steal a click mid-fade.
            if !render::details_visible(DEEP_T.get()) { return Some(LRESULT(0)); }
            // Do not let row controls turn into a body drag or depth toggle.
            if let Some(target) = (!migrated).then(|| module_hit(hwnd, x, y)).flatten() {
                let revision = LIST.get().revision;
                SetCapture(hwnd);
                if GetCapture() == hwnd { LIST_PRESS.set(Some(ListPress::Other(target, revision))); }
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
                crate::runtime::try_update_renderer(render::Renderer::clear_static_cache);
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
            if let Some(press) = LIST_PRESS.take() {
                // ReleaseCapture itself can dispatch messages. Validate identity,
                // current presentation and live store *after* those callbacks.
                if GetCapture() != hwnd || ReleaseCapture().is_err() { return Some(LRESULT(0)); }
                let (x, y) = mouse_xy(lparam);
                if press.valid(hwnd, x, y) {
                    let target = match press {
                        ListPress::QuotaEntry(..) => {
                            crate::enter_module(ActiveModule::Quota);
                            warn("enter quota", redraw(hwnd));
                            return Some(LRESULT(0));
                        }
                        ListPress::Tab(_, module) => {
                            crate::enter_module(module);
                            warn("switch module", redraw(hwnd));
                            return Some(LRESULT(0));
                        }
                        ListPress::Row(action) => action.hit,
                        ListPress::Other(hit, _) => hit,
                    };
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
