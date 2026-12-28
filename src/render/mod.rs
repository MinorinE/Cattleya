mod animation;
mod cache;
mod card;
mod cover;
mod karaoke;
mod layout;
mod mail;
mod mini;
mod modules;
mod notifications;
mod portrait;
mod quota;
mod spectrum;
mod surface;
mod switch;
mod text;
mod theme;
mod volume;

use crate::config::{CardStyle, Config, DockMode};
use crate::smtc::MediaSnapshot;
use crate::lyrics::Caption;
use std::time::Instant;
use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
use windows::core::{w, Error, Result, PCWSTR};
use windows::Win32::Foundation::{BOOL, E_FAIL, HWND, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::DirectWrite::{DWriteCreateFactory, IDWriteFactory2, DWRITE_FACTORY_TYPE_SHARED};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

use self::animation::Animation;
use self::cache::{ListKey, StaticBase};
pub(crate) use self::cover::app_image;
use self::cover::{CoverFade, CoverId};
use self::surface::MAX_CARD_DIB_BYTES;
use self::text::{ensure_fonts_for, FontCatalog, Fonts};
use self::theme::ThemeAnimator;

pub(crate) use self::animation::{shape_ease, ActiveModule, Pace, Spring, FOLD_DEPTH};
pub(crate) use self::mini::{audible, FRAME_PERIOD as MINI_PERIOD, PROGRESS_PERIOD};
pub(crate) use self::modules::{details_visible, CardAction, CardManifest, CardPose, ModuleHit, ModuleView, RowAnchor, WheelRegion};
pub(crate) use self::notifications::{island_badge, notice_back_hit, NotificationHit};
pub(crate) use self::quota::QuotaHit;
pub(crate) use self::layout::{
    anchor_delta, card_rect, card_rect_at, card_size_within_budget, contains_at as contains, effective_scale,
    contains_card, island_effective_scale,
    mini_base_width, physical_size, ControlButton, ControlHit, PILL_HEIGHT, TASKBAR_HEIGHT, TASKBAR_TOP,
};
pub(crate) use self::mail::MailHit;
pub(crate) use self::surface::{rect, Dib, Image, RectF, Surface};
pub(crate) use self::text::{rasterize_text, GlyphMask};
pub(crate) use self::theme::{contrast_ratio, refresh_taskbar, taskbar_palette, ThemePalette};

#[cfg(test)]
pub(crate) fn module_content_top(c: &Config, morph: f32, depth: f32, scale: f32) -> f32 {
    layout::content_rect(c, card_rect_at(c, morph, depth, scale), scale).top
}

pub(crate) struct Apartment(bool);
impl Apartment {
    pub(crate) unsafe fn enter() -> Result<Self> {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if hr == RPC_E_CHANGED_MODE {
            return Ok(Self(false));
        }
        hr.ok()?;
        Ok(Self(true))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

struct TitleMask {
    portrait: bool,
    text: String,
    room: f32,
    height: f32,
    mask: GlyphMask,
    width: f32,
    dot_offset: f32,
}

struct LabelMask {
    text: String,
    width: f32,
    height: f32,
    mask: GlyphMask,
}

#[derive(Default)]
struct Cache {
    volume_digits: Option<(f32, [GlyphMask; 11])>,
    module_labels: [Option<(u32, GlyphMask)>; ActiveModule::ORDER.len() + 2],
    quota_masks: quota::QuotaMasks,
    notification_icons: cache::IconCache<crate::notifications::Target>,
    shelf_icons: cache::IconCache<std::path::PathBuf>,
    karaoke: karaoke::Karaoke,
    caption: Option<Caption>,
    caption_start: Option<Instant>,
    caption_alpha: f32,
    lyric_masks: [Option<(f32, f32, GlyphMask)>; 3],
    island_title: Option<(String, f32, f32, GlyphMask)>,
    island_artist: Option<(String, f32, f32, GlyphMask)>,
    title: Option<TitleMask>,
    artist: Option<LabelMask>,
    deep_labels: [Option<LabelMask>; 3],
    cover_id: Option<CoverId>,
    attempted_cover: Option<CoverId>,
    cover: Option<std::sync::Arc<Image>>,
    placeholder: Option<Image>,
    fade: Option<CoverFade>,
    previous_click: Option<Instant>,
    ambient: Option<ThemePalette>,
    static_base: Option<StaticBase>,
    list_key: Option<ListKey>,
}

impl Cache {
    fn update_caption(&mut self, caption: Option<Caption>, now: Instant) -> bool {
        if self.caption != caption {
            self.karaoke = Default::default();
            self.caption = caption;
            self.caption_start = matches!(self.caption, Some(Caption::Line { .. })).then_some(now);
            self.lyric_masks = Default::default();
            self.island_title = None;
            self.clear_static_base();
        }
        let Some(start) = self.caption_start else {
            self.caption_alpha = 1.0;
            return false;
        };
        let phase = now.saturating_duration_since(start).as_secs_f32() / 0.140;
        self.caption_alpha = layout::smooth(phase);
        if phase >= 1.0 { self.caption_start = None; }
        self.caption_start.is_some()
    }

    fn clear_text(&mut self) {
        self.karaoke = Default::default();
        self.lyric_masks = Default::default();
        self.module_labels = Default::default();
        self.quota_masks = Default::default();
        self.title = None;
        self.island_title = None;
        self.island_artist = None;
        self.artist = None;
        self.deep_labels = Default::default();
    }

    fn clear_static_base(&mut self) {
        self.static_base = None;
        self.list_key = None;
    }
}

pub(crate) struct Renderer {
    suspended: bool,
    animation: Animation,
    pub(crate) volume: animation::VolumeHud,
    volume_hit: Option<volume::VolumeLayout>,
    mini: mini::Motion,
    mini_stamp: Option<mini::Stamp>,
    morph: Spring,
    depth: Spring,
    theme: ThemeAnimator,
    cache: Cache,
    pub(crate) presented: Option<CardManifest>,
    dib: Option<Dib>,
    last_shape: Option<switch::Shape>,
    idle_frame: Option<Box<switch::IdleFrame>>,
    switch: Option<switch::Switch>,
    fonts: Option<Fonts>,
    icon_family: PCWSTR,
    catalog: FontCatalog,
    write: IDWriteFactory2,
    _apartment: Apartment,
}

impl Renderer {
    pub unsafe fn new(initial: f32) -> Result<Self> {
        let apartment = Apartment::enter()?;
        let write = DWriteCreateFactory::<IDWriteFactory2>(DWRITE_FACTORY_TYPE_SHARED)?;
        let catalog = FontCatalog::new(&write)?;
        let mut collection = None;
        write.GetSystemFontCollection(&mut collection, false)?;
        let mut exists = BOOL::default();
        if let Some(collection) = collection {
            let mut index = 0;
            collection.FindFamilyName(w!("Segoe Fluent Icons"), &mut index, &mut exists)?;
        }
        let icon_family = if exists.as_bool() {
            w!("Segoe Fluent Icons")
        } else {
            w!("Segoe MDL2 Assets")
        };
        Ok(Self {
            suspended: false,
            animation: Animation::new(),
            volume: Default::default(),
            volume_hit: None,
            mini: mini::Motion::new(Instant::now()),
            mini_stamp: None,
            morph: Spring::fixed(initial, Instant::now()),
            depth: Spring::fixed(0.0, Instant::now()),
            theme: ThemeAnimator::new(),
            cache: Cache::default(),
            presented: None,
            dib: None,
            last_shape: None,
            idle_frame: None,
            switch: None,
            fonts: None,
            icon_family,
            catalog,
            write,
            _apartment: apartment,
        })
    }

    pub(crate) fn presented_card(&self, pose: CardPose) -> Option<&CardManifest> {
        self.presented.as_ref().filter(|card| card.pose == pose)
    }

    pub(crate) fn volume_blocks(&self, x: i32, y: i32) -> bool {
        self.volume_hit.is_some_and(|zone| zone.blocks(x, y))
    }

    pub fn morph(&self) -> f32 {
        self.morph.value
    }

    pub(crate) fn open_for_peek(&self) -> bool {
        self.morph.value == 1.0 && self.morph.settled()
    }

    pub(crate) fn input_colors(&self) -> (u32, u32) {
        modules::ModuleLayout::input_colors(&self.theme.tokens())
    }

    pub(crate) fn deep_t(&self) -> f32 {
        self.depth.value
    }

    pub(crate) fn reset_morph(&mut self, expanded: bool) {
        let now = Instant::now();
        self.animation.layers = None;
        self.morph = Spring::fixed(if expanded { 1.0 } else { 0.0 }, now);
        self.depth = Spring::fixed(0.0, now);
        self.animation.deep_t = 0.0;
        self.clear_static_cache();
    }

    pub(crate) fn writer(&self) -> &IDWriteFactory2 {
        &self.write
    }

    pub(crate) unsafe fn cjk_missing(&self, requested: &str) -> Result<bool> {
        self.catalog.cjk_missing(requested)
    }

    pub(crate) unsafe fn resolve_font_family(&self, requested: &str) -> Result<(String, bool)> {
        let resolved = self.catalog.resolve_font_family(requested)?;
        Ok((resolved.family, resolved.is_fallback))
    }

    pub(crate) fn symbols(&self) -> PCWSTR {
        self.icon_family
    }

    pub(crate) fn suspend(&mut self) {
        self.suspended = true;
        self.volume = Default::default();
        self.switch = None;
        self.dib = None;
        self.idle_frame = None;
        self.cache.placeholder = None;
        self.last_shape = None;
        self.cache.update_caption(None, Instant::now());
        self.mini.stop(Instant::now());
        self.mini_stamp = None;
        self.cache.fade = None;
        self.cache.previous_click = None;
        self.animation.reset_text();
        self.clear_static_cache();
    }

    pub(crate) fn music_tap(&mut self, hit: Option<ControlHit>, now: Instant) {
        match hit {
            Some(ControlHit::Favorite) => self.animation.favorite_tap.press(now),
            Some(ControlHit::Playback(ControlButton::Order)) => self.animation.order_tap.press(now),
            None => {
                self.animation.favorite_tap.release(now);
                self.animation.order_tap.release(now);
            }
            _ => {}
        }
    }

    pub(crate) fn lyric_deadline(&self) -> Option<Instant> {
        self.cache.karaoke.next
    }

    pub(crate) fn caption_changed(&self, next: &Option<Caption>) -> bool {
        self.cache.caption.as_ref() != next.as_ref()
    }

    // Timer ticks and position-only publications share the same pixel gate.
    // spectrum and media changes still invalidate the card immediately.
    pub(crate) fn progress_due(&self, c: &Config, dpi: u32, m: &MediaSnapshot, now: Instant) -> bool {
        let Some(next) = m.timeline.and_then(|t| t.progress_at(now, m.advancing())) else { return true };
        if next >= 1.0 || !m.advancing() { return true; }
        let old = self.animation.progress;
        let width = if self.morph.value == 0.0 {
            let scale = effective_scale(c, dpi);
            if c.dock_mode.is_mini() {
                return self.mini.ring_moved(next, scale * layout::mini_scale_ratio(c));
            }
            let r = card_rect_at(c, 0.0, 0.0, scale);
            let inset = if c.strip_has_lyrics() || c.strip_has_spectrum() { 0.0 } else { 0.5 };
            (r.right - r.left) as f32 - (r.bottom - r.top) as f32 * inset
        } else {
            if self.depth.value == 1.0 && modules::clock_seconds(Some(m), old) != modules::clock_seconds(Some(m), next) {
                return true;
            }
            self.presented.as_ref().and_then(|card| card.progress)
                .map_or(0.0, |r| (r.right - r.left) as f32)
        };
        (old * width).round() != (next * width).round()
    }

    pub(crate) fn record_navigation(&mut self, previous: bool) {
        self.cache.previous_click = previous.then(Instant::now);
    }

    pub fn clear_static_cache(&mut self) {
        self.presented = None;
        self.volume_hit = None;
        self.cache.clear_static_base();
    }

    // Drop the old DIB before allocating its compact replacement, even when
    // fullscreen suppression will defer the next paint.
    pub(crate) fn release_modules(&mut self) {
        self.cache.notification_icons.clear();
        self.cache.shelf_icons.clear();
        // A configuration transition can own a second copy of the old pixels.
        self.switch = None;
        self.dib = None;
        self.idle_frame = None;
        self.cache.placeholder = None;
        self.last_shape = None;
        self.mini_stamp = None;
        self.cache.update_caption(None, Instant::now());
        self.cache.clear_text();
        self.clear_static_cache();
    }

    unsafe fn ensure_canvas(&mut self, size: windows::Win32::Foundation::SIZE) -> Result<bool> {
        if self.dib.as_ref().map(|d| d.size) == Some(size) { return Ok(false); }
        let next = Dib::new_with_budget(size, MAX_CARD_DIB_BYTES)?;
        self.clear_static_cache();
        self.dib = Some(next);
        Ok(true)
    }

    fn advance_levels(&mut self, dock: DockMode, expanded: bool, deep: bool, now: Instant) -> bool {
        // Sample both outgoing legs at the same instant before deciding whether
        // the next axis has enough room. L3 starts as L2 clears 65%; on the
        // return trip the shell can already fold during the last 35% of depth.
        self.depth.sample(now);
        let open = expanded || self.depth.value > FOLD_DEPTH;
        let shell = if dock.is_free() {
            self.morph = Spring::fixed(1.0, now);
            false
        } else {
            self.morph.update(if open { 1.0 } else { 0.0 }, animation::OPEN_OMEGA, now)
        };
        let deepen = deep && expanded && self.morph.value >= 1.0 - FOLD_DEPTH;
        let inner = self.depth.aim(if deepen { 1.0 } else { 0.0 }, animation::DEPTH_OMEGA);
        self.animation.layers = dock.is_mini().then(|| animation::Handoff::at(self.morph.value));
        self.animation.deep_t = self.depth.value;
        shell || inner
    }

    fn music_pace(
        &mut self, c: &Config, media: Option<&MediaSnapshot>, hover: Option<ControlButton>,
        press: Option<ControlButton>, moving: bool, now: Instant,
    ) -> Pace {
        let (tween, steady) = self.animation.update(c, media, self.morph.value, hover, press, now);
        let preview = crate::interaction::seek_preview(media);
        if let Some(progress) = preview { self.animation.progress = progress; }
        if moving || tween {
            Pace::High
        } else if steady {
            Pace::Steady
        } else if self.morph.value == 1.0 && (c.progress_enabled || self.depth.value == 1.0)
            && media.is_some_and(MediaSnapshot::advancing) && self.animation.progress < 1.0
            && preview.is_none() {
            // The deep clock stays visible even when the track is disabled.
            Pace::Progress
        } else {
            Pace::Idle
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub unsafe fn paint(
        &mut self,
        hwnd: HWND,
        c: &Config,
        dpi: u32,
        media: Option<&MediaSnapshot>,
        caption: Option<Caption>,
        expanded: bool,
        deep: bool,
        module: ActiveModule,
        view: ModuleView<'_>,
        hovered: Option<ControlButton>,
        pressed: Option<ControlButton>,
    ) -> Result<Pace> {
        // An unsuccessful/partial frame cannot leave the old hit map live.
        self.idle_frame = None;
        let prior = self.presented.take();
        self.volume_hit = None;
        let now = Instant::now();
        let old_morph = self.morph.value;
        let old_depth = self.depth.value;
        let moving = self.advance_levels(c.dock_mode, expanded, deep, now);
        let caption_fading = self.cache.update_caption(caption, now);
        let mail_activity = c.enable_mail && view.activity.is_some() && view.mail.is_some();
        self.animation.module = if mail_activity && module == ActiveModule::Notifications {
            ActiveModule::Notifications
        } else {
            module.resolve(c)
        };
        let music = self.animation.module == ActiveModule::Music;
        self.cache.update_cover(media, c.cover_transition, !self.suspended && (music || old_morph < 1.0), now);
        let resumed = self.suspended;
        self.suspended = false;
        let cover_moving = self.cache.advance_cover(now);
        let target = self.cache.target_theme(c);
        let theme_moving = self.theme.update(target, now);
        let tokens = self.theme.tokens();
        let settled_fold = self.morph.value == 0.0 && !moving;
        let folded = c.dock_mode.is_mini() && settled_fold;
        if !folded { self.mini.stop(now); }
        let pace = if c.dock_mode == DockMode::Strip && settled_fold {
            self.animation.reset_text();
            let (progress, pace) = mini::strip_sample(c, media, now, crate::audio::has_signal());
            self.animation.progress = progress;
            self.animation.update_bands((pace == Pace::Steady).then(crate::audio::levels), false, now);
            if theme_moving || caption_fading { Pace::High } else { pace }
        } else if folded {
            self.animation.reset_text();
            let pace = self.mini.update(c, media, self.cache.cover.is_some(), now);
            if theme_moving || cover_moving { Pace::Mini } else { pace }
        } else if !music && self.morph.value == 1.0 {
            // A hidden spectrum, progress track or cover must not run the frame clock.
            self.animation.reset_text();
            self.cache.fade = None;
            if moving || theme_moving { Pace::High } else { Pace::Idle }
        } else {
            self.music_pace(c, media, hovered, pressed,
                moving || theme_moving || cover_moving || caption_fading, now)
        };
        self.volume.sample(now);
        let hud = self.volume.is_active();
        self.animation.volume_visibility = self.volume.visibility;
        let pace = self.volume.pace(pace, settled_fold && !theme_moving);
        self.animation.mini = c.dock_mode.is_mini().then_some(self.mini.frame);
        let steady_media = media.filter(|_| {
            music && !hud && matches!(pace, Pace::Steady | Pace::Progress)
                && self.animation.playing
                && hovered.is_none()
                && pressed.is_none()
                && self.morph.value == 1.0
                && self.animation.dot.value == 1.0
                && self.animation.glyph.value == 1.0
                && self.animation.order_mix.value == 1.0
                && self.animation.hover.iter().all(|sp| sp.value == 0.0)
                && self.animation.press.iter().all(|sp| sp.value == 0.0)
                && (c.card_style != CardStyle::Portrait
                    || self.animation.cover_shade.value
                        == if c.spectrum_enabled { 1.0 } else { 0.0 })
        });
        if steady_media.is_none() {
            self.cache.static_base = None;
        }

        let scale = layout::effective_scale(c, dpi);
        let size = layout::frame_size(c, scale, self.depth.value);
        let landing = crate::interaction::landing_origin(c, scale, self.morph.value, self.depth.value, now);
        let stamp = (folded && !hud && landing.is_none() && !cover_moving && !theme_moving).then(|| {
            mini::Stamp::new(c, scale, tokens, self.cache.cover_id, self.mini.frame)
        });
        let mut damage = self.mini_stamp.take().zip(stamp.as_ref())
            .and_then(|(old, next)| next.damage(&old, c));
        if self.ensure_canvas(size)? { damage = None; }
        if damage.is_some_and(|areas| areas.iter().all(Option::is_none)) {
            self.mini_stamp = stamp;
            return Ok(pace);
        }
        ensure_fonts_for(
            &self.write,
            &self.catalog,
            self.icon_family,
            &mut self.fonts,
            &mut self.cache,
            c,
            scale,
        )?;
        let time = crate::frame::karaoke_time(&self.cache.caption, media, now)
            .filter(|_| IsWindowVisible(hwnd).as_bool() && crate::interaction::seek_preview(media).is_none());
        if self.cache.karaoke.time.is_some() != time.is_some() || self.cache.karaoke.highlight != c.karaoke_lyrics {
            self.cache.clear_static_base();
            self.cache.karaoke = Default::default();
            self.cache.karaoke.highlight = c.karaoke_lyrics;
        }
        self.cache.karaoke.time = time;
        self.cache.karaoke.next = None;
        let list_key = (!hud && !music && self.morph.value == 1.0 && pace == Pace::Idle
            && landing.is_none() && old_morph == self.morph.value && old_depth == self.depth.value)
            .then(|| ListKey::new(c, tokens, scale, &self.animation, view));
        let epoch = match self.animation.module {
            ActiveModule::Music => media.map_or(0, |m| m.track_id),
            ActiveModule::Quota => view.quota.map_or(0, |q| q.epoch),
            ActiveModule::Notifications => view.notifications.map_or(0, |n| n.revision),
            ActiveModule::Mail => view.mail.map_or(0, |m| m.revision),
            _ => 0,
        };
        let pose = CardPose {
            hwnd, dpi, module: self.animation.module, peek: view.peek, revision: view.revision, epoch,
            morph: self.morph.value, depth: self.animation.deep_t, scale, size: (size.cx, size.cy),
        };
        if (self.animation.module == ActiveModule::Notifications && self.cache.notification_icons.finish())
            || (self.animation.module == ActiveModule::Shelf && self.cache.shelf_icons.finish()) {
            self.cache.list_key = None;
        }
        if list_key.is_some() && list_key == self.cache.list_key
            && prior.as_ref().is_some_and(|card| card.pose == pose) {
            self.presented = prior;
            return Ok(pace);
        }
        self.cache.list_key = None;
        let plan = CardManifest::prepare(c, pose, view);
        let (Some(dib), Some(fonts)) = (&mut self.dib, &self.fonts) else {
            return Err(Error::from(E_FAIL));
        };
        let ctx = card::DrawCtx { c, tokens: &tokens, fonts, write: &self.write, a: &self.animation };
        if let Some(areas) = damage {
            for area in areas.into_iter().flatten() {
                let mut surf = Surface::new(dib);
                surf.restrict_to(area);
                self.cache.draw(&mut surf, ctx, media, view, &plan)?;
            }
        } else {
            let mut surf = Surface::new(dib);
            if let Some(media) = steady_media {
                self.cache.draw_steady(&mut surf, ctx, media, &plan)?;
            } else {
                self.cache.draw(&mut surf, ctx, media, view, &plan)?;
            }
        }
        if self.cache.karaoke.placement.is_some() {
            self.cache.karaoke.draw(&mut Surface::new(dib), &tokens)?;
        }
        let volume_hit = (self.volume.visibility > 0.0).then(|| volume::VolumeLayout::new(&self.volume, c, &plan));
        if let Some(layout) = volume_hit {
            self.cache.draw_volume(&mut Surface::new(dib), &self.volume, c, &tokens, layout, &self.write)?;
        }
        let shape = switch::Shape::card(c, &plan);
        let origin = if self.switch.is_some() || resumed {
            let target = crate::interaction::configured_origin(hwnd, c, dpi, pose.morph, pose.depth)?;
            if let Some(flight) = &mut self.switch {
                if let Some(local) = flight.present(hwnd, (shape, target), dib, c, &tokens, now)? {
                    self.last_shape = Some(local);
                    return Ok(Pace::High);
                }
                self.switch = None;
            }
            Some(target)
        } else if landing.is_some() {
            landing
        } else if (self.morph.value != old_morph || self.depth.value != old_depth)
            && !crate::interaction::is_dragging() {
            Some(crate::interaction::dock_frame_origin(hwnd, c, dpi, self.morph.value, self.depth.value)?)
        } else { None };
        // Move and publish the matching pixels in one layered-window update.
        dib.publish(hwnd, 255, origin.as_ref())?;
        self.volume_hit = volume_hit;
        self.last_shape = Some(shape);
        self.presented = (pose.morph >= 0.90 && view.activity.is_none()).then_some(plan);
        self.cache.list_key = list_key;
        self.mini_stamp = stamp;
        Ok(pace)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folded_notification_uses_one_line_and_restores_media_on_the_same_canvas() -> Result<()> {
        let mut r = unsafe { Renderer::new(0.0)? };
        let mut c = Config { enable_notifications: true, enable_shelf: false, ..Default::default() };
        let media = crate::settings::media_for_card(None, true).ok_or(E_FAIL)?;
        let s = effective_scale(&c, 96);
        for dock in [DockMode::Island, DockMode::IslandTop] {
            c.dock_mode = dock;
            unsafe {
                r.ensure_canvas(physical_size(&c, s))?;
                ensure_fonts_for(&r.write, &r.catalog, r.icon_family, &mut r.fonts, &mut r.cache, &c, s)?;
            }
            for badge in [Some("2 条 · Mail"), None] {
                let view = ModuleView { notification_badge: badge, ..Default::default() };
                unsafe {
                    let mut surf = Surface::new(r.dib.as_mut().ok_or(E_FAIL)?);
                    let plan = CardManifest::sample(&c, ActiveModule::Music, s, 0.0, 0.0, view);
                    let tokens = ThemePalette::preset(c.theme);
                    let ctx = card::DrawCtx { c: &c, tokens: &tokens, fonts: r.fonts.as_ref().ok_or(E_FAIL)?, write: &r.write, a: &r.animation };
                    r.cache.draw(&mut surf, ctx, Some(media), view, &plan)?;
                }
                let expected = badge.unwrap_or(&media.title);
                assert!(r.cache.island_title.as_ref().is_some_and(|v| v.0 == expected));
                if badge.is_some() { assert!(r.cache.island_artist.is_none()); }
            }
            let large = physical_size(&c, s);
            r.release_modules();
            assert!(r.dib.is_none() && r.cache.island_title.is_none());
            let compact = Config { enable_notifications: false, ..c.clone() };
            assert!(physical_size(&compact, s).cy < large.cy);
        }
        Ok(())
    }

    #[test]
    fn island_caption_fades_then_restores_the_title_and_releases_the_large_canvas() -> Result<()> {
        use std::time::Duration;
        let mut r = unsafe { Renderer::new(0.0)? };
        let mut c = Config { dock_mode: DockMode::Island, enable_lyrics: true, ..Config::default() };
        let media = crate::settings::media_for_card(None, true).ok_or(E_FAIL)?;
        let s = effective_scale(&c, 120);
        let large = physical_size(&c, s);
        unsafe {
            assert!(r.ensure_canvas(large)?);
            ensure_fonts_for(&r.write, &r.catalog, r.icon_family, &mut r.fonts, &mut r.cache, &c, s)?;
        }
        let draw_at = |r: &mut Renderer, c: &Config, morph: f32, level: f32| -> Result<Vec<u32>> {
            let fonts = r.fonts.as_ref().ok_or(E_FAIL)?;
            let mut surface = unsafe { Surface::new(r.dib.as_mut().ok_or(E_FAIL)?) };
            r.animation.deep_t = level;
            unsafe {
                let view = ModuleView::default();
                let plan = CardManifest::sample(c, ActiveModule::Music, s, morph, level, view);
                let tokens = ThemePalette::preset(c.theme);
                let ctx = card::DrawCtx { c, tokens: &tokens, fonts, write: &r.write, a: &r.animation };
                r.cache.draw(&mut surface, ctx, Some(media), view, &plan)?;
                surface.reset_transform();
                r.cache.karaoke.draw(&mut surface, &ThemePalette::preset(c.theme))?;
            }
            Ok(surface.pixels().to_vec())
        };
        let draw = |r: &mut Renderer, c: &Config, level| draw_at(r, c, level, level);
        let line = Some(Caption::Line {
            line: crate::lyrics::LyricLine {
                at_ms: 1200, text: "One voice".into(), translation: Some("Translated line".into()), ..Default::default()
            },
            next: Some("Next verse".into()),
        });
        let at = Instant::now();
        for mode in [DockMode::Island, DockMode::IslandTop] {
            c.dock_mode = mode;
            let title = draw(&mut r, &c, 0.0)?;
            assert!(r.cache.island_title.as_ref().is_some_and(|x| x.0 == media.title));
            assert!(r.cache.update_caption(line.clone(), at));
            assert_eq!(r.cache.caption_alpha, 0.0);
            assert!(r.cache.update_caption(line.clone(), at + Duration::from_millis(70)));
            assert!((r.cache.caption_alpha - 0.5).abs() < 0.001);
            let half = draw(&mut r, &c, 0.0)?;
            assert!(!r.cache.update_caption(line.clone(), at + Duration::from_millis(140)));
            let full = draw(&mut r, &c, 0.0)?;
            assert!(full != half && full != title && r.cache.island_artist.is_none());
            assert!(!r.cache.update_caption(None, at));
            assert!(draw(&mut r, &c, 0.0)? == title);
        }
        let no_lyrics = draw(&mut r, &c, 1.0)?;
        let title = r.cache.deep_labels[0].as_ref().ok_or(E_FAIL)?;
        assert!(!title.mask.alpha.is_empty());
        let first_mask = title.mask.alpha.as_ptr();
        let _ = draw(&mut r, &c, 0.77)?;
        assert_eq!(r.cache.deep_labels[0].as_ref().ok_or(E_FAIL)?.mask.alpha.as_ptr(), first_mask);
        assert!(!r.cache.update_caption(Some(Caption::Notice("Checking lyrics")), at));
        assert!(draw(&mut r, &c, 1.0)? != no_lyrics);
        assert!(r.cache.lyric_masks[0].is_some() && r.cache.lyric_masks[1].is_none());
        r.cache.update_caption(line.clone(), at);
        r.cache.update_caption(line, at + Duration::from_millis(140));
        let bilingual = draw(&mut r, &c, 1.0)?;
        assert!(r.cache.lyric_masks.iter().all(Option::is_some));
        c.lyrics_translation = false;
        assert!(draw(&mut r, &c, 1.0)? != bilingual);
        if let Some(Caption::Line { line, .. }) = &mut r.cache.caption {
            line.words = vec![crate::lyrics::Word {
                start_ms: 1200, end_ms: 2200, byte_start: 0, byte_end: line.text.len(),
            }].into();
        }
        c.karaoke_lyrics = true;
        for (morph, level) in [(1.0, 1.0), (1.0, 0.0), (0.0, 0.0)] {
            r.cache.karaoke.highlight = true;
            r.cache.karaoke.time = Some((at, 1200));
            let baseline = draw_at(&mut r, &c, morph, level)?;
            assert!(r.lyric_deadline().is_some());
            r.cache.karaoke.time = Some((at + Duration::from_millis(500), 1700));
            assert!(draw_at(&mut r, &c, morph, level)? != baseline);
            r.cache.karaoke = Default::default();
        }
        c.karaoke_lyrics = false;
        r.cache.update_caption(Some(Caption::Line {
            line: crate::lyrics::LyricLine { text: "An extended lyric across the viewport ".repeat(5).into(),
                ..Default::default() }, next: None,
        }), at);
        r.cache.update_caption(r.cache.caption.clone(), at + Duration::from_millis(150));
        for (morph, level) in [(1.0, 1.0), (1.0, 0.0), (0.0, 0.0)] {
            r.cache.karaoke.time = Some((at, 0));
            let baseline = draw_at(&mut r, &c, morph, level)?;
            assert!(r.lyric_deadline().is_some_and(|due| due > at + Duration::from_millis(500)));
            r.cache.karaoke.time = Some((at + Duration::from_secs(1), 1000));
            assert!(draw_at(&mut r, &c, morph, level)? != baseline);
            r.cache.karaoke = Default::default();
        }
        c.dock_mode = DockMode::Strip;
        c.strip_lyrics = true;
        for spectrum in [false, true] {
            c.strip_spectrum = spectrum;
            r.cache.karaoke.time = Some((at, 0));
            let baseline = draw(&mut r, &c, 0.)?;
            assert!(r.lyric_deadline().is_some());
            r.cache.karaoke.time = Some((at + Duration::from_secs(1), 1000));
            assert!(draw(&mut r, &c, 0.)? != baseline);
        }
        // Clearing a live line must also disarm its next-pixel wakeup.
        assert!(r.lyric_deadline().is_some());
        r.cache.update_caption(None, at);
        let _ = draw(&mut r, &c, 0.)?;
        assert!(r.cache.island_title.as_ref().is_some_and(|row| row.0 == format!("{} - {}", media.title, media.artist)));
        assert!(r.lyric_deadline().is_none());
        c.enable_lyrics = false;
        r.release_modules();
        assert!(r.dib.is_none() && r.cache.static_base.is_none() && r.cache.island_title.is_none());
        assert!(r.cache.caption.is_none() && r.cache.lyric_masks.iter().all(Option::is_none));
        assert!(r.cache.deep_labels.iter().all(Option::is_none));
        let small = physical_size(&c, s);
        assert!(small.cx * small.cy < large.cx * large.cy);
        unsafe {
            assert!(r.ensure_canvas(small)?);
            let pixels = r.dib.as_mut().ok_or(E_FAIL)?.as_slice_mut();
            assert_eq!(pixels.len(), (small.cx * small.cy) as usize);
        }
        Ok(())
    }

    #[test]
    fn reversing_an_outgoing_handoff_samples_the_incoming_geometry_first() -> Result<()> {
        use std::time::Duration;
        let mut renderer = unsafe { Renderer::new(1.0)? };
        for dock in [DockMode::MiniLeft, DockMode::Island, DockMode::Strip] {
            renderer.reset_morph(true);
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            assert!(renderer.advance_levels(dock, false, false, at(0)));
            // Reverse after a gap: the previous painted shape is stale.
            assert!(renderer.advance_levels(dock, true, true, at(150)));
            assert!(renderer.advance_levels(dock, true, true, at(156)));
            assert!(renderer.morph() < 1.0 - FOLD_DEPTH);
            assert_eq!(renderer.deep_t(), 0.0);
            assert!(renderer.advance_levels(dock, true, true, at(230)));
            assert!(renderer.advance_levels(dock, true, true, at(260)));
            assert!(renderer.morph() > 1.0 - FOLD_DEPTH && renderer.morph() < 1.0);
            assert!(renderer.deep_t() > 0.0 && renderer.deep_t() < 1.0);
            assert!(!renderer.advance_levels(dock, true, true, at(600)));
            assert_eq!((renderer.morph(), renderer.deep_t()), (1.0, 1.0));
            assert!(renderer.advance_levels(dock, false, false, at(730)));
            assert!(renderer.advance_levels(dock, false, false, at(800)));
            assert!(renderer.advance_levels(dock, false, false, at(830)));
            assert!(renderer.morph() > 0.0 && renderer.morph() < 1.0);
            assert!(renderer.deep_t() > 0.0 && renderer.deep_t() < FOLD_DEPTH);
            assert!(!renderer.advance_levels(dock, false, false, at(1460)));
            assert_eq!((renderer.morph(), renderer.deep_t()), (0.0, 0.0));
        }
        Ok(())
    }

    #[test]
    fn direct_deep_transitions_overlap_and_release_the_frame_clock() -> Result<()> {
        use std::time::Duration;
        let mut r = unsafe { Renderer::new(0.0)? };
        for dock_mode in [DockMode::MiniRight, DockMode::IslandTop, DockMode::Strip] {
            let c = Config { dock_mode, enable_todo: true, ..Default::default() };
            r.reset_morph(false);
            let start = Instant::now();
            for (open, offset) in [(true, 0), (false, 500)] {
                let mut overlap = false;
                let mut previous = (r.morph(), r.deep_t());
                for step in 0..=80 {
                    let t = start + Duration::from_millis(offset + step * 6);
                    let moving = r.advance_levels(dock_mode, open, open, t);
                    let (m, d) = (r.morph(), r.deep_t());
                    assert!(if open { m >= previous.0 && d >= previous.1 }
                        else { m <= previous.0 && d <= previous.1 });
                    overlap |= m > 0.0 && m < 1.0 && d > 0.0 && d < 1.0;
                    previous = (m, d);
                    let pace = r.music_pace(&c, None, None, None, moving, t);
                    assert!(pace == if moving { Pace::High } else { Pace::Idle });
                    if step >= 60 { assert!(!moving); }
                }
                assert!(overlap);
                assert_eq!(previous, if open { (1.0, 1.0) } else { (0.0, 0.0) });
            }
        }
        Ok(())
    }

    #[test]
    fn progress_timer_skips_subpixel_frames_but_not_deep_clock_changes() -> Result<()> {
        use std::time::Duration;
        let mut r = unsafe { Renderer::new(1.0)? };
        let c = Config { progress_enabled: true, ..Config::default() };
        let mut media = crate::settings::media_for_card(None, true).ok_or(E_FAIL)?.clone();
        let now = Instant::now();
        media.status = "Playing";
        media.timeline = Some(crate::smtc::TimelineSnapshot {
            track_id: 1, frozen: false, start_ms: 0, end_ms: 3_600_000, position_ms: 0, captured_at: now,
        });
        r.presented = Some(CardManifest::sample(&c, ActiveModule::Music, 1.0, 1.0, 0.0, ModuleView::default()));
        assert!(!r.progress_due(&c, 96, &media, now + Duration::from_millis(250)));
        assert!(r.progress_due(&c, 96, &media, now + Duration::from_secs(80)));
        r.depth.value = 1.0;
        assert!(r.progress_due(&c, 96, &media, now + Duration::from_secs(1)));
        Ok(())
    }

    #[test]
    fn music_taps_only_move_the_clicked_icon_and_restore_l2_and_l3_pixels() -> Result<()> {
        use std::time::Duration;
        let mut r = unsafe { Renderer::new(1.0)? };
        // The preview has a track but no repeat/shuffle capability.
        let media = crate::settings::media_for_card(None, true);
        assert!(media.is_some_and(|m| m.order.next().is_none()));
        for card_style in CardStyle::ALL {
            let c = Config { card_style, dock_mode: DockMode::Island, enable_todo: true, ..Default::default() };
            let tokens = ThemePalette::preset(c.theme);
            let s = effective_scale(&c, 120);
            let size = physical_size(&c, s);
            let mut dib = unsafe { Dib::new_with_budget(size, MAX_CARD_DIB_BYTES)? };
            unsafe {
                ensure_fonts_for(&r.write, &r.catalog, r.icon_family, &mut r.fonts, &mut r.cache, &c, s)?;
            }
            let mut draw = |r: &mut Renderer, liked: Option<bool>, plan: &CardManifest| -> Result<Vec<u32>> {
                let mut shown = media.ok_or(E_FAIL)?.clone();
                shown.liked = liked;
                let fonts = r.fonts.as_ref().ok_or(E_FAIL)?;
                let mut surf = unsafe { Surface::new(&mut dib) };
                let ctx = card::DrawCtx { c: &c, tokens: &tokens, fonts, write: &r.write, a: &r.animation };
                unsafe {
                    r.cache.draw(&mut surf, ctx, Some(&shown), ModuleView::default(), plan)?;
                }
                Ok(surf.pixels().to_vec())
            };
            for depth in [0.0, 1.0] {
                r.animation.deep_t = depth;
                let plan = CardManifest::sample(&c, ActiveModule::Music, s, 1.0, depth, ModuleView::default());
                let rest = draw(&mut r, None, &plan)?;
                assert!(draw(&mut r, Some(false), &plan)? == rest);
                let filled = draw(&mut r, Some(true), &plan)?;
                assert!(filled != rest);
                for (i, (old, new)) in rest.iter().zip(&filled).enumerate() {
                    if old == new { continue; }
                    let (x, y) = (i as i32 % size.cx, i as i32 / size.cx);
                    assert_eq!(plan.control(x, y), Some(ControlHit::Favorite));
                }
                for hit in [ControlHit::Favorite, ControlHit::Playback(ControlButton::Order)] {
                    let now = Instant::now();
                    r.music_tap(Some(hit), now);
                    r.music_tap(None, now + Duration::from_millis(12));
                    assert!(r.animation.advance_taps(now + Duration::from_millis(52)));
                    let pressed = draw(&mut r, None, &plan)?;
                    assert!(pressed != rest);
                    for (i, (old, new)) in rest.iter().zip(&pressed).enumerate() {
                        if old == new { continue; }
                        let (x, y) = (i as i32 % size.cx, i as i32 / size.cx);
                        assert_eq!(plan.control(x, y), Some(hit));
                    }
                    assert!(!r.animation.advance_taps(now + Duration::from_millis(220)));
                    assert!(draw(&mut r, None, &plan)? == rest);
                    assert_eq!(r.animation.order, None);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn switching_modules_clears_cover_and_shrinking_clears_canvas() -> Result<()> {
        use ActiveModule::*;
        const PIXEL: u32 = 0xffc81374;
        let mut renderer = unsafe { Renderer::new(1.0)? };
        renderer.cache.cover = Some(Image { w: 1, h: 1, pixels: vec![PIXEL] }.into());
        for card_style in CardStyle::ALL {
            let c = Config { card_style, dock_mode: DockMode::Floating, bg_alpha: 0,
                enable_todo: true, enable_clipboard: true, enable_quota: true, enable_notifications: true,
                enable_mail: true,
                ..Default::default() };
            let tokens = ThemePalette::preset(c.theme);
            let s = effective_scale(&c, 120);
            let size = physical_size(&c, s);
            let mut dib = unsafe { Dib::new_with_budget(size, MAX_CARD_DIB_BYTES)? };
            let mut surf = unsafe { Surface::new(&mut dib) };
            unsafe {
                ensure_fonts_for(&renderer.write, &renderer.catalog, renderer.icon_family,
                    &mut renderer.fonts, &mut renderer.cache, &c, s)?;
            }
            let fonts = renderer.fonts.as_ref().ok_or(E_FAIL)?;
            for (module, deep_t) in [(Music, 1.0), (Todo, 1.0), (Clipboard, 0.5),
                (Quota, 1.0), (Quota, 0.0), (Notifications, 0.0), (Notifications, 1.0),
                (Shelf, 0.0), (Shelf, 1.0), (Mail, 0.0), (Mail, 1.0), (Music, 0.0)] {
                renderer.animation.module = module;
                renderer.animation.deep_t = deep_t;
                let view = ModuleView::default();
                let plan = CardManifest::sample(&c, module, s, 1.0, deep_t, view);
                let ctx = card::DrawCtx { c: &c, tokens: &tokens, fonts, write: &renderer.write, a: &renderer.animation };
                unsafe {
                    renderer.cache.draw(&mut surf, ctx, None, view, &plan)?;
                }
                assert_eq!(surf.pixels().contains(&PIXEL), module == Music);
                let card = card_rect_at(&c, 1.0, deep_t, s);
                for (y, row) in surf.pixels().chunks_exact(size.cx as usize).enumerate() {
                    let end = if y < card.bottom as usize { card.right as usize } else { 0 };
                    assert!(row[end..].iter().all(|&pixel| pixel == 0));
                }
            }
        }
        Ok(())
    }
}
