//! Dock hover, temporary expansion, card capture and landing.
use std::time::{Duration, Instant};
use windows::core::{Error, Result};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, ScreenToClient, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{self, DockMode};
use crate::frame::{redraw, refresh_hz, REFRESH_HZ};
use crate::render::{self, ActiveModule};
use crate::win32::{mouse_xy, track_mouse_leave};
use crate::{inline_edit, settings, smtc, CONFIG, RENDERER};
use super::hit::{contains, dock_resize_edge, resize_grip, ResizeEdge};
use super::list::{presented, target_at, CardTarget};
use super::placement::{drag_dock_origin, island_drag, monitor_info};
use super::{
    clear_pointer, discard_pointer, dock_frame_origin, is_dragging, list_changed, monitor_bounds,
    on_card, save_position, seek_preview, CardPress, DragTarget, Release, CARD_PRESS, DEEP,
    DEEP_T, DOCK, DRAGGING, DROP_HOVER, HOVER, LANDING, MORPH, RESIZING, SEEK,
};

#[derive(Default)]
pub(super) struct DockInteraction {
    inside:bool, hover_expanded:bool,
    pub(super) transition:Option<Instant>,
    pub(super) wait_for_leave: bool,
    pinned: bool,
    pub(super) peek_end: Option<Instant>,
    pub(super) peek:f32,
    // Keep the transient page through the closing spring, not just its dwell.
    peeking: bool,
    last_tick:Option<Instant>, counting:bool,
    track:Option<(String,String,String)>, initialized:bool,
}

impl DockInteraction {
    pub(super) fn end_peek(&mut self) {
        self.peeking = false;
        self.peek = 0.0;
        self.peek_end = None;
        self.counting = false;
    }

    fn advance(&mut self,c:&config::Config,inside:bool,m:f32,now:Instant)->(bool,Option<Instant>) {
        let elapsed=self.last_tick.replace(now).map_or(0.0,|t|now.duration_since(t).as_secs_f32());
        if c.dock_mode.is_free() {
            self.inside = false;
            self.hover_expanded = false;
            self.transition = None;
            self.counting = false;
            self.end_peek();
            return (true, None);
        }
        // A drop under a stationary mouse is not a new hover.
        self.wait_for_leave &= inside;
        let inside = inside && !self.wait_for_leave;
        if inside || self.pinned || !c.peek_on_track_change || c.peek_duration_sec <= 0.0 {
            if inside && self.peeking { self.hover_expanded = true; }
            self.end_peek();
        }
        if c.dock_mode.is_mini() {
            self.inside = inside;
            self.hover_expanded = inside;
            self.transition = None;
            if self.peek_end.is_some_and(|end| now >= end) { self.peek = 0.0; }
            if self.peek == 0.0 { self.peek_end = None; }
            return (inside || self.pinned || self.peek > 0.0, self.peek_end);
        }
        self.peek_end = None;
        if self.counting && m >= 0.95 {self.peek=(self.peek-elapsed).max(0.0);}
        if inside!=self.inside {
            self.inside=inside;
            self.transition=None;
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
        (self.pinned || self.hover_expanded || self.peek > 0.0, deadline)
    }
}

// Positions are visible top-lefts, never transparent canvas origins. During a
// Mini tear-off the outgoing shape stays in use until the handoff is complete.
#[derive(Clone, Copy)]
pub(super) struct Landing {
    pub(super) from: POINT,
    pub(super) to: POINT,
    pub(super) start: Instant,
    pub(super) source: DockMode,
    pub(super) target: DockMode,
    pub(super) start_morph: f32,
    pub(super) start_depth: f32,
}

impl Landing {
    pub(super) fn opening(self) -> bool {
        self.start_morph < 1.0 && self.source.is_mini() && self.target.is_free()
    }

    pub(super) fn point(self, now: Instant, morph: f32) -> (POINT, bool) {
        // A release can interrupt a hover morph. Normalize from the actual
        // painted geometry instead of jumping to a full-length trajectory.
        let (t, done) = if self.opening() {
            ((morph - self.start_morph) / (1.0 - self.start_morph), morph == 1.0)
        } else if self.target.is_mini() && self.start_morph > 0.0 {
            (1.0 - morph / self.start_morph, morph == 0.0)
        } else {
            // A translation with no shape change needs its own short clock.
            let phase = (now.duration_since(self.start).as_secs_f32() / 0.18).min(1.0);
            (render::shape_ease(phase), phase == 1.0)
        };
        let t = t.clamp(0.0, 1.0);
        let lerp = |a: i32, b: i32| a + ((b - a) as f32 * t).round() as i32;
        (POINT { x: lerp(self.from.x, self.to.x), y: lerp(self.from.y, self.to.y) }, done)
    }
}

// A drag borrows the presentation. Keep the resident page, depth, pin and
// list anchor untouched until a real drop commits the selection.
pub(crate) fn shelf_hover(hover: bool, dropped: bool) -> bool {
    if DROP_HOVER.replace(hover) == hover && !dropped { return false; }
    if hover || dropped { crate::notice::dismiss(); }
    if dropped {
        expand_on_click();
        let mut list = super::LIST.get();
        list.shelf = None;
        super::LIST.set(list);
        if super::MODULE.get() == ActiveModule::Shelf { list_changed(true); }
        else { crate::select_module(ActiveModule::Shelf); }
    } else if !hover {
        DOCK.with(|slot| {
            let mut dock = slot.borrow_mut();
            if !dock.hover_expanded && !dock.pinned && !dock.peeking && !DEEP.get() {
                dock.wait_for_leave = true;
                dock.transition = None;
            }
        });
    }
    crate::sync_audio();
    true
}

pub(crate) fn shown_page() -> (ActiveModule, bool) {
    if DROP_HOVER.get() { return (ActiveModule::Shelf, false); }
    if DOCK.with(|slot| slot.borrow().peeking) {
        (ActiveModule::Music, true)
    } else {
        (super::MODULE.get(), false)
    }
}

pub(crate) fn folded(c: &config::Config) {
    DOCK.with(|slot| slot.borrow_mut().end_peek());
    if c.reset_to_music && super::MODULE.get() != ActiveModule::Music && !crate::notice::active() {
        crate::select_module(ActiveModule::Music);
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
        dock.end_peek();
        dock.hover_expanded = false;
        dock.transition = None;
        dock.inside = false;
    });
}
pub(crate) fn reset_dock() {
    DEEP.set(inline_edit::is_open());
    list_changed(true);
    LANDING.set(None);
    DOCK.with(|slot| *slot.borrow_mut() = DockInteraction::default());
}

pub(crate) fn holding_card() -> bool { CARD_PRESS.get().is_some() || settling() }
pub(crate) fn settling() -> bool { LANDING.get().is_some() }

pub(crate) fn frame_config() -> config::Config {
    let mut c = CONFIG.with(|slot| slot.borrow().clone());
    if let Some(drop) = LANDING.get() {
        if drop.opening() && MORPH.get() < 1.0 {
            c.dock_mode = drop.source;
        }
    }
    c
}

pub(crate) fn landing_origin(
    c: &config::Config, s: f32, morph: f32, depth: f32, now: Instant,
) -> Option<POINT> {
    let drop = LANDING.get()?;
    let (mut p, done) = drop.point(now, morph);
    if done && c.dock_mode == drop.target { LANDING.set(None); }
    let r = render::card_rect_at(c, morph, depth, s);
    if drop.target.is_mini() && drop.start_depth > 0.0 {
        // The shell interpolates the top-left at release depth. Account for
        // L3 shrinking at the same time: keep the edge and vertical center.
        let full = render::card_rect_at(c, morph, drop.start_depth, s);
        if drop.target == DockMode::MiniRight {
            p.x += (full.right - full.left) - (r.right - r.left);
        }
        p.y += ((full.bottom - full.top) - (r.bottom - r.top)) / 2;
    }
    Some(POINT { x: p.x - r.left, y: p.y - r.top })
}

fn toggle_depth() {
    if !dismiss_deep() {
        DOCK.with(|slot| slot.borrow_mut().end_peek());
        DEEP.set(true);
    }
}

pub(crate) fn dismiss_deep() -> bool {
    if DROP_HOVER.get() || crate::shelf::OUTGOING.get() || inline_edit::is_open() { return false; }
    if crate::notice::dismiss() { return true; }
    if !DEEP.replace(false) { return false; }
    list_changed(true);
    expand_on_click();
    true
}

pub(crate) fn escape() -> bool {
    if dismiss_deep() { return true; }
    if DEEP_T.get() > 0.0 || CONFIG.with(|slot| slot.borrow().dock_mode.is_free()) { return false; }
    fold_dock();
    true
}

fn fold_dock() {
    clear_dock_hover();
    // A stationary cursor must leave before the card can open again.
    DOCK.with(|slot| slot.borrow_mut().wait_for_leave = true);
}

pub(crate) fn toggle_card() {
    if dismiss_deep() || dock_pinned() || MORPH.get() >= 0.5 {
        fold_dock();
    } else {
        toggle_dock_pin();
    }
}

pub(crate) unsafe fn open_module(hwnd: HWND, module: ActiveModule) -> Result<()> {
    if inline_edit::is_open() { return Ok(()); }
    if !CONFIG.with(|slot| module.enabled(&slot.borrow())) { return Ok(()); }
    discard_pointer(hwnd);
    DOCK.with(|slot| slot.borrow_mut().end_peek());
    crate::enter_module(module);
    let _ = SetForegroundWindow(hwnd);
    DEEP.set(true);
    redraw(hwnd)
}

fn held_level() -> Option<bool> {
    if DROP_HOVER.get() { return Some(true); }
    if let Some(press) = CARD_PRESS.get() { return Some(press.expanded); }
    if let Some(drop) = LANDING.get() { return Some(drop.target.is_free()); }
    (DEEP.get() || DEEP_T.get() > render::FOLD_DEPTH).then_some(true)
}

pub(crate) unsafe fn advance_dock(
    hwnd: HWND, config: &config::Config, dpi: u32, generation: u64, media: Option<&smtc::MediaSnapshot>,
) -> (bool, Option<Instant>) {
    if SEEK.get().is_some() {
        if seek_preview(media).is_some() { return (true, None); }
        clear_pointer(hwnd);
    }
    // Hold card and dock levels, but never hold a stale seek across a track change.
    if let Some(expanded) = held_level() { return (expanded, None); }
    let mut screen = POINT::default();
    let have_cursor = !config.dock_mode.is_free() && !config.click_through
        && !crate::runtime::switching() && GetCursorPos(&mut screen).is_ok();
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
            target_at(hwnd, cursor.x, cursor.y).and_then(CardTarget::playback)
        } else { None });
    }
    let preview = settings::preview_page().is_some();
    let was_peeking = shown_page().1;
    let result = DOCK.with(|slot| {
        let mut state=slot.borrow_mut();
        if preview { state.end_peek(); }
        if generation!=0 {
            if let Some(snapshot)=media {
                let changed=!state.track.as_ref().is_some_and(|(a,t,r)|a==&snapshot.app && t==&snapshot.title && r==&snapshot.artist);
                if changed {
                    if state.initialized && !resizing && !config.dock_mode.is_free() && config.peek_on_track_change
                        && !preview && !inside && !state.hover_expanded && !state.pinned && !crate::notice::active()
                        && (MORPH.get() == 0.0 || state.peeking) {
                        state.peeking = true;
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
    });
    if was_peeking != shown_page().1 { crate::sync_audio(); }
    result
}

pub(crate) fn arm_mini_peek(renderer: &render::Renderer) -> Option<Instant> {
    DOCK.with(|slot| {
        let mut dock = slot.borrow_mut();
        // Start the dwell exactly once, after the actual opening has settled.
        if dock.peek <= 0.0 || dock.peek_end.is_some() || !renderer.open_for_peek() { return None; }
        let end = Instant::now() + Duration::from_secs_f32(dock.peek);
        dock.peek_end = Some(end);
        Some(end)
    })
}

fn expand_on_click() {
    DOCK.with(|slot| {
        let mut dock = slot.borrow_mut();
        dock.end_peek();
        dock.wait_for_leave = false;
        dock.hover_expanded = true;
        dock.transition = None;
    });
}

pub(super) unsafe fn press_card(hwnd: HWND, x: i32, y: i32, bounds: Option<RECT>) -> Result<()> {
    let mut window = RECT::default();
    GetWindowRect(hwnd, &mut window)?;
    let dpi = GetDpiForWindow(hwnd);
    if dpi == 0 { return Err(Error::from_win32()); }
    let press = CONFIG.with(|slot| {
        let c = slot.borrow();
        let r = bounds.unwrap_or_else(||
            render::card_rect_at(&c, MORPH.get(), DEEP_T.get(), render::effective_scale(&c, dpi)));
        CardPress::new(&c, dpi, window, POINT { x, y }, MORPH.get(), r)
    });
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

pub(super) unsafe fn move_press(hwnd: HWND, press: CardPress) -> Result<()> {
    let mut cursor = POINT::default();
    GetCursorPos(&mut cursor)?;
    let dragging = is_dragging();
    let limit = if dragging { SIZE::default() } else {
        SIZE { cx: GetSystemMetrics(SM_CXDRAG), cy: GetSystemMetrics(SM_CYDRAG) }
    };
    if !press.dragged(cursor, limit, dragging) { return Ok(()); }
    if !dragging {
        DRAGGING.set(true);
        if press.notice.is_some() && crate::notice::dismiss() { redraw(hwnd)?; }
        crate::runtime::try_update_renderer(render::Renderer::clear_static_cache);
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

pub(super) unsafe fn release_card(hwnd: HWND, press: CardPress, lparam: LPARAM) -> Result<()> {
    if GetCapture() != hwnd {
        clear_pointer(hwnd);
        return Ok(());
    }
    // Coalescing can leave the entire drag visible only on the final mouse-up.
    move_press(hwnd, press)?;
    if GetCapture() != hwnd {
        clear_pointer(hwnd);
        return Ok(());
    }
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
        Release::Notice(pressed) => {
            let (x, y) = mouse_xy(lparam);
            let dpi = GetDpiForWindow(hwnd);
            if dpi != 0 && !super::volume_blocks(x, y) && on_card(hwnd, lparam)
                && CONFIG.with(|slot| crate::notice::hit(&slot.borrow(), dpi, MORPH.get(), x, y)) == Some(pressed)
            {
                crate::notice::release(hwnd, pressed);
            }
        }
        Release::ToggleDepth => {
            let (x, y) = mouse_xy(lparam);
            if !super::volume_blocks(x, y) && render::details_visible(DEEP_T.get()) && on_card(hwnd, lparam)
                && presented(hwnd, |card| CardTarget::on_card(card, x, y).is_none()
                    && card.track_at(x, y).is_none()) == Some(true)
                && resize_grip(hwnd, x, y).is_none() {
                toggle_depth();
            }
        }
        Release::Expand => {
            let (x, y) = mouse_xy(lparam);
            if !super::volume_blocks(x, y) { expand_on_click(); }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
