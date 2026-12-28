use super::animation::Animation;
use super::card::{draw_horizontal_dynamic, horizontal_controls_dynamic, DrawCtx, DrawPass};
use super::cover::CoverId;
use super::layout::CompactMusic;
use super::{modules::Body, CardManifest};
use super::surface;
use super::{modules, portrait, rect, ActiveModule, Cache, ModuleHit, ModuleView, RectF, Surface, ThemePalette};
use crate::config::{
    CardStyle, Config, DockMode, MiniStyle, MAX_HEIGHT, MAX_ISLAND_WIDTH, MAX_WIDTH,
    MIN_HEIGHT, MIN_ISLAND_WIDTH, MIN_WIDTH,
};
use crate::smtc::{MediaSnapshot, Order};
use std::rc::Rc;
use windows::core::Result;

use crate::notifications::{icons, Target};
#[cfg(test)]
use crate::notifications::Entry;
use std::sync::{mpsc, Arc, Weak};
use windows::Win32::{Foundation::{HWND, LPARAM, WPARAM},
    Graphics::Imaging::{CLSID_WICImagingFactory, IWICImagingFactory},
    System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER}, UI::WindowsAndMessaging::PostMessageW};

const ICON_LIMIT: usize = 16;
type Icon<K> = (K, Option<<K as IconKey>::Value>);

pub(super) trait IconKey: Clone + Send + 'static {
    type Value: Send + 'static;
    const SAME: fn(&Self, &Self) -> bool;
    const EXTRACT: unsafe fn(&IWICImagingFactory, &Self) -> Option<Self::Value>;
}

impl IconKey for Target {
    type Value = super::Image;
    const SAME: fn(&Self, &Self) -> bool = Self::same_app;
    const EXTRACT: unsafe fn(&IWICImagingFactory, &Self) -> Option<Self::Value> = icons::extract;
}

impl IconKey for std::path::PathBuf {
    type Value = icons::ShelfIcon;
    const SAME: fn(&Self, &Self) -> bool = <Self as PartialEq>::eq;
    const EXTRACT: unsafe fn(&IWICImagingFactory, &Self) -> Option<Self::Value> =
        |wic, path| unsafe { icons::shelf_icon(wic, path) };
}

pub(super) struct IconCache<K: IconKey> {
    entries: Vec<Icon<K>>, // None also caches an unsuccessful query.
    pending: Option<mpsc::Receiver<Icon<K>>>,
    // Keep the busy flag across release: a Shell call cannot be interrupted.
    worker: Option<Weak<mpsc::Sender<Icon<K>>>>,
}

impl<K: IconKey> Default for IconCache<K> {
    fn default() -> Self { Self { entries: Vec::new(), pending: None, worker: None } }
}

impl<K: IconKey> IconCache<K> {
    pub(super) fn value(&self, target: &K) -> Option<&K::Value> {
        self.entries.iter().find(|(key, _)| K::SAME(key, target))?.1.as_ref()
    }

    // Retain visible apps first. Reserve the missing slots before starting any
    // work, so even pixels waiting in the channel count toward the 64 KiB cap.
    fn reserve<'a>(&mut self, visible: impl Iterator<Item = &'a K>) -> Vec<K> {
        let mut jobs = Vec::<K>::new();
        for target in visible.take(ICON_LIMIT) {
            if let Some(i) = self.entries.iter().position(|(key, _)| K::SAME(key, target)) {
                self.entries[i..].rotate_left(1);
            } else if !jobs.iter().any(|key| K::SAME(key, target)) {
                jobs.push(target.clone());
            }
        }
        self.entries.drain(..(self.entries.len() + jobs.len()).saturating_sub(ICON_LIMIT));
        jobs
    }

    fn begin(&mut self) -> Arc<mpsc::Sender<Icon<K>>> {
        let (tx, rx) = mpsc::channel();
        let tx = Arc::new(tx);
        self.worker = Some(Arc::downgrade(&tx));
        self.pending = Some(rx);
        tx
    }

    pub(super) fn clear(&mut self) {
        self.entries = Vec::new();
        self.pending = None;
    }

    // Called before the settled-list shortcut, even if the wake arrived while
    // the card was hidden. A cancelled batch releases its slot but no pixels.
    pub(super) fn finish(&mut self) -> bool {
        if self.worker.as_ref().is_none_or(|tx| tx.strong_count() != 0) { return false; }
        self.worker = None;
        if let Some(rx) = self.pending.take() { self.entries.extend(rx.try_iter()); }
        true
    }

    pub(super) fn prepare<'a>(&mut self, visible: impl Iterator<Item = &'a K>) {
        if self.worker.is_some() { return; }
        let Some(hwnd) = crate::MAIN_HWND.get() else { return; };
        let jobs = self.reserve(visible);
        if jobs.is_empty() { return; }
        let hwnd = hwnd.0 as isize;
        let tx = self.begin();
        // One transient STA for visible misses. No Shell objects cross threads.
        let _ = std::thread::Builder::new().spawn(move || unsafe {
            let apartment = super::Apartment::enter().ok();
            let wic: Option<IWICImagingFactory> = apartment.as_ref().and_then(|_|
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok());
            for target in jobs {
                let image = wic.as_ref().and_then(|wic| K::EXTRACT(wic, &target));
                if tx.send((target, image)).is_err() { break; }
            }
            drop(wic);
            drop(apartment);
            drop(tx);
            let _ = PostMessageW(HWND(hwnd as _), icons::READY, WPARAM(0), LPARAM(0));
        });
        // If spawning fails, dropping the sender also leaves finish() ready.
    }
}

impl super::Renderer {
    pub(crate) fn invalidate_shelf_icons(&mut self) {
        if crate::shelf::take_icon_invalidation() {
            self.cache.shelf_icons.clear();
            self.cache.list_key = None;
        }
    }
}

// Key the base pixels on the effective appearance, including the animated palette.
#[derive(Clone, Copy, PartialEq)]
struct AppearanceKey {
    width: i32,
    height: i32,
    island_width: i32,
    dock_mode: DockMode,
    card_style: CardStyle,
    mini_style: MiniStyle,
    card_scale_bits: u32,
    island_scale_bits: u32,
    mini_scale_bits: u32,
    corner_radius_bits: u32,
    palette: ThemePalette,
    bg_alpha: u8,
    surface_style: crate::config::SurfaceStyle,
    title_size_bits: u32,
    artist_size_bits: u32,
    spectrum_enabled: bool,
    spectrum_style: crate::config::SpectrumStyle,
    strip_lyrics: bool,
    strip_spectrum: bool,
    progress_enabled: bool,
    enable_todo: bool,
    enable_clipboard: bool,
    enable_shelf: bool,
    enable_quota: bool,
    enable_notifications: bool,
    enable_mail: bool,
    notifications_wpn_db: bool,
    notifications_show_body: bool,
    enable_lyrics: bool,
    lyrics_translation: bool,
}

impl AppearanceKey {
    fn new(c: &Config, palette: ThemePalette) -> Self {
        Self {
            width: c.width.clamp(MIN_WIDTH, MAX_WIDTH),
            height: c.height.clamp(MIN_HEIGHT, MAX_HEIGHT),
            island_width: c.island_width.clamp(MIN_ISLAND_WIDTH, MAX_ISLAND_WIDTH),
            dock_mode: c.dock_mode,
            card_style: c.card_style,
            mini_style: c.mini_style,
            card_scale_bits: c.card_scale.to_bits(),
            island_scale_bits: c.island_scale.to_bits(),
            mini_scale_bits: c.mini_scale.to_bits(),
            corner_radius_bits: c.corner_radius.to_bits(),
            palette,
            bg_alpha: c.bg_alpha,
            surface_style: c.surface_style,
            title_size_bits: c.title_size.to_bits(),
            artist_size_bits: c.artist_size.to_bits(),
            spectrum_enabled: c.spectrum_enabled,
            spectrum_style: c.spectrum_style,
            strip_lyrics: c.strip_lyrics,
            strip_spectrum: c.strip_spectrum,
            progress_enabled: c.progress_enabled,
            enable_todo: c.enable_todo,
            enable_clipboard: c.enable_clipboard,
            enable_shelf: c.enable_shelf,
            enable_quota: c.enable_quota,
            enable_notifications: c.enable_notifications,
            enable_mail: c.enable_mail,
            notifications_wpn_db: c.notifications_wpn_db,
            notifications_show_body: c.notifications_show_body,
            enable_lyrics: c.enable_lyrics,
            lyrics_translation: c.lyrics_translation,
        }
    }
}

// A settled list is already in the layered window. Keep only its stamp,
// never another bitmap or any clipboard text in the static media cache.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct ListKey {
    appearance: AppearanceKey,
    scale_bits: u32,
    deep_bits: u32,
    module: ActiveModule,
    revision: u64,
    notification_revision: u64,
    mail_revision: u64,
    mail_busy: bool,
    mail_can_open: bool,
    mail_copied: Option<u64>,
    mail_status: &'static str,
    activity: Option<(u64, bool)>,
    scroll: usize,
    anchor: Option<super::RowAnchor>,
    save_failed: bool,
    hovered: Option<ModuleHit>,
    copied: Option<usize>,
    drop_hover: bool,
}

impl ListKey {
    pub(super) fn new(c: &Config, tokens: ThemePalette, s: f32, a: &Animation, view: ModuleView<'_>) -> Self {
        Self {
            appearance: AppearanceKey::new(c, tokens),
            scale_bits: s.to_bits(), deep_bits: a.deep_t.to_bits(), module: a.module,
            revision: view.revision, scroll: view.scroll, hovered: view.hovered, copied: view.copied,
            drop_hover: view.drop_hover,
            anchor: view.anchor, save_failed: view.save_failed,
            notification_revision: view.notifications.map_or(0, |n| n.revision),
            mail_revision: view.mail.map_or(0, |m| m.revision),
            mail_busy: view.mail.is_some_and(|m| m.busy),
            mail_can_open: view.mail.is_some_and(|m| m.can_open),
            mail_copied: view.mail.and_then(|m| m.copied),
            mail_status: view.mail.map_or("", |m| m.status),
            activity: view.activity.map(|(row, opened)| (row.id, opened)),
        }
    }
}

#[derive(Clone, PartialEq)]
struct StaticKey {
    appearance: AppearanceKey,
    cjk_font_family: Rc<str>,
    dib_size: (i32, i32),
    bounds: windows::Win32::Foundation::RECT,
    scale_bits: u32,
    deep_bits: u32,
    playing: bool,
    peek: bool,
    has_cover: bool,
    cover: Option<CoverId>,
    order_mode: Option<Order>,
    order_enabled: bool,
    liked: Option<bool>,
    clock: Option<(i64, i64)>,
}

pub(super) struct StaticBase {
    key: StaticKey,
    text: [String; 4], // resolved font, title, artist, app
    region: windows::Win32::Foundation::RECT,
    pixels: Vec<u32>,
    controls_dynamic: bool,
    masked: bool,
}

impl StaticBase {
    fn matches(&self, key: &StaticKey, text: [&str; 4]) -> bool {
        &self.key == key && self.text.each_ref().map(String::as_str) == text
    }
}

fn rect_clears_card_corners(
    r: RectF,
    bounds: RectF,
    radius: f32,
    bottom_only: bool,
    (k, tx, ty): (f32, f32, f32),
) -> bool {
    let rw = bounds.right - bounds.left;
    let rh = bounds.bottom - bounds.top;
    let rad = radius.clamp(0.0, rw.min(rh) * 0.5);
    if rad <= 0.0 {
        return true;
    }
    let clip_l = bounds.left.floor() as i32;
    let clip_t = bounds.top.floor() as i32;
    let clip_r = bounds.right.ceil() as i32;
    let clip_b = bounds.bottom.ceil() as i32;
    let x0 = ((r.left * k + tx).floor() as i32).max(clip_l);
    let y0 = ((r.top * k + ty).floor() as i32).max(clip_t);
    let x1 = ((r.right * k + tx).ceil() as i32).min(clip_r);
    let y1 = ((r.bottom * k + ty).ceil() as i32).min(clip_b);
    if x0 >= x1 || y0 >= y1 {
        return true;
    }
    let span = rad.ceil() as i32 + 1;
    let b = bounds.bottom as i32;
    let check_y0 = if bottom_only { y0.max(b - span) } else { y0 };
    if check_y0 >= y1 {
        return true;
    }
    let cx = (bounds.left + bounds.right) * 0.5;
    let cy = (bounds.top + bounds.bottom) * 0.5;
    let bx = rw * 0.5 - rad;
    let by = rh * 0.5 - rad;
    let xs = [x0 as f32 + 0.5, (x1 - 1) as f32 + 0.5];
    let ys = [check_y0 as f32 + 0.5, (y1 - 1) as f32 + 0.5];
    ys.into_iter().all(|fy| {
        xs.into_iter()
            .all(|fx| surface::rrect_sdf(fx, fy, cx, cy, bx, by, rad) <= -0.501)
    })
}

fn meter_bounds(style: CardStyle, music: &CompactMusic, s: f32) -> RectF {
    match style {
        CardStyle::Portrait => rect(62.0 * s, 150.0 * s, 131.0 * s, 172.0 * s),
        CardStyle::Horizontal => {
            let h = music.size.cy as f32;
            let left = 98.0 * s;
            rect(left, h - 40.0 * s, left + 69.0 * s, h - 18.0 * s)
        }
    }
}

// Everything outside the changing pixels is already present in the live DIB.
// Include a pixel of antialiasing on each edge after transforming to device space.
fn playback_region(c: &Config, music: &CompactMusic, plan: &CardManifest) -> windows::Win32::Foundation::RECT {
    let (k, x, y) = music.transform;
    let track = music.track;
    let meter = if c.spectrum_enabled { meter_bounds(c.card_style, music, plan.pose.scale) } else { track };
    let mut r = plan.bounds;
    r.left = r.left.max((x + k * track.left.min(meter.left)).floor() as i32 - 1);
    r.top = r.top.max((y + k * track.top.min(meter.top)).floor() as i32 - 1);
    r.right = r.right.min((x + k * track.right.max(meter.right)).ceil() as i32 + 1);
    r.bottom = r.bottom.min((y + k * track.bottom.max(meter.bottom)).ceil() as i32 + 1);
    if r.left < r.right && r.top < r.bottom { r } else { plan.bounds }
}

#[allow(clippy::too_many_arguments)]
fn dynamic_clears_corners(
    c: &Config,
    music: &CompactMusic,
    s: f32,
    bounds: RectF,
    radius: f32,
    island_top: bool,
    controls_dynamic: bool,
) -> bool {
    let clears = |area| rect_clears_card_corners(area, bounds, radius, island_top, music.transform);
    let track = music.track;
    if c.progress_enabled && track.right > track.left && !clears(track) {
        return false;
    }
    if c.spectrum_enabled && !clears(meter_bounds(c.card_style, music, s)) { return false; }
    !controls_dynamic || (c.bg_alpha > 0 && music.buttons().all(|(_, (_, area))| clears(area)))
}

impl Cache {
    pub(super) unsafe fn draw_steady(
        &mut self,
        surf: &mut Surface<'_>,
        ctx: DrawCtx<'_>,
        media: &MediaSnapshot,
        plan: &CardManifest,
    ) -> Result<()> {
        let DrawCtx { c, tokens, fonts, a, .. } = ctx;
        let s = plan.pose.scale;
        let deep = matches!(plan.body, Body::DeepMusic(_));
        let key = StaticKey {
            cjk_font_family: fonts.cjk_font_family.clone(),
            appearance: AppearanceKey::new(c, *tokens),
            dib_size: plan.pose.size,
            bounds: plan.bounds,
            scale_bits: s.to_bits(),
            deep_bits: a.deep_t.to_bits(),
            playing: a.playing,
            peek: plan.pose.peek,
            has_cover: self.cover.is_some(),
            cover: self.cover_id,
            order_mode: a.order,
            order_enabled: media.order.next().is_some(),
            liked: media.liked,
            clock: if deep { modules::clock_seconds(Some(media), a.progress) } else { None },
        };
        let text = [fonts.family.as_str(), media.title.as_str(), media.artist.as_str(), media.app.as_str()];

        let island_top = c.dock_mode == DockMode::IslandTop;
        let radius = plan.geometry.r_bottom * s;
        let bounds = RectF::from(plan.bounds);

        let hit = self
            .static_base
            .as_ref()
            .filter(|base| base.matches(&key, text))
            .and_then(|base| {
                surf.restore_region(base.region, &base.pixels)
                    .then_some((base.controls_dynamic, base.masked))
            });

        let (controls_dynamic, masked) = if let Some(flags) = hit {
            flags
        } else {
            let (controls_dynamic, masked) = if let Body::Music(music) = &plan.body {
                let dynamic = c.card_style == CardStyle::Horizontal && horizontal_controls_dynamic(c, music, s);
                (dynamic, dynamic_clears_corners(c, music, s, bounds, radius, island_top, dynamic))
            } else {
                (false, true) // Deep dynamic pixels stay on the cover and padded center track.
            };
            self.draw_inner(surf, ctx, Some(media), ModuleView::default(), plan,
                DrawPass { dynamic: false, controls: !controls_dynamic, mask: masked })?;
            let mut pixels = self.static_base.take().map(|b| b.pixels).unwrap_or_default();
            // Animated controls, karaoke, and an unmasked plate can all draw
            // outside the meter. A volume HUD bypasses this cache entirely.
            let region = match &plan.body {
                Body::Music(music) if masked && !controls_dynamic && self.karaoke.time.is_none() =>
                    playback_region(c, music, plan),
                _ => plan.bounds,
            };
            if !surf.save_region(region, &mut pixels) {
                crate::log(format_args!("WARN steady static base allocation skipped"));
            } else {
                self.static_base = Some(StaticBase {
                    key,
                    text: text.map(str::to_owned),
                    region,
                    pixels,
                    controls_dynamic,
                    masked,
                });
            }
            (controls_dynamic, masked)
        };

        surf.set_opacity(1.0);
        if let Body::DeepMusic(g) = &plan.body {
            g.draw_dynamic(surf, c, tokens, a);
            return Ok(());
        }
        if let Body::Music(g) = &plan.body {
            surf.set_clip(plan.geometry.content);
            let (k, ox, oy) = g.transform;
            surf.set_transform(k, ox, oy);
            match c.card_style {
                CardStyle::Horizontal => draw_horizontal_dynamic(surf, ctx, Some(media), s, g, controls_dynamic),
                CardStyle::Portrait => portrait::draw_dynamic(surf, c, tokens, s, a, g.track),
            }
        }
        surf.reset_transform();
        surf.set_opacity(1.0);
        if !masked {
            surf.mask_card_corners(bounds, radius, island_top);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shelf_icons_are_bounded_and_reuse_only_matching_paths() {
        use std::path::PathBuf;
        let mut cache = IconCache::<PathBuf>::default();
        let paths: Vec<_> = (0..30).map(|i| PathBuf::from(format!(r"C:\{i}\file.txt"))).collect();
        let batch = cache.reserve(paths.iter());
        assert_eq!(batch.len(), ICON_LIMIT);
        cache.entries.extend(batch.into_iter().map(|path| (path, None)));
        assert!(cache.reserve(paths[..ICON_LIMIT].iter()).is_empty());
        assert_eq!(cache.reserve(paths[ICON_LIMIT..].iter()), paths[ICON_LIMIT..]);
        assert_eq!(cache.entries.len(), 2 * ICON_LIMIT - paths.len());
        let tx = cache.begin();
        cache.clear();
        assert!(tx.send((paths[0].clone(), None)).is_err());
        drop(tx);
        assert!(cache.finish());
        assert!(cache.entries.is_empty());
    }

    #[test]
    fn icons_share_misses_evict_oldest_and_disconnect_on_release() -> Result<()> {
        let mut r = unsafe { super::super::Renderer::new(1.)? };
        let key = |i| Target::App(format!("Editor{i}"));
        let cache = &mut r.cache.notification_icons;
        for i in 0..ICON_LIMIT { cache.entries.push((key(i), None)); }
        let existing = Target::App("editor0".into());
        assert!(cache.reserve(std::iter::once(&existing)).is_empty());
        let jobs = cache.reserve([existing, key(16), key(16)].iter());
        assert_eq!(jobs, [key(16)]);
        assert_eq!(cache.entries.len(), ICON_LIMIT - 1);
        assert!(!cache.entries.iter().any(|(k, _)| *k == key(1)));
        let tx = cache.begin();
        let image = super::super::Image { w: 32, h: 32, pixels: vec![u32::MAX; 1024] };
        assert!(tx.send((key(16), Some(image))).is_ok());
        drop(tx);
        assert!(cache.finish());
        assert_eq!(cache.entries.len(), ICON_LIMIT);
        assert!(cache.value(&key(16)).is_some());
        let tx = cache.begin();
        r.release_modules();
        let cache = &mut r.cache.notification_icons;
        assert!(tx.send((key(17), None)).is_err());
        assert!(cache.entries.is_empty() && !cache.finish());
        drop(tx);
        assert!(cache.finish() && cache.entries.is_empty() && !cache.finish());
        Ok(())
    }

    #[test]
    fn finished_icons_replace_the_fallback_on_a_settled_card() -> Result<()> {
        use crate::{notifications::Snapshot, render::{Image, Renderer}};
        use windows::core::w;
        use windows::Win32::{Foundation::{E_FAIL, HINSTANCE}, System::LibraryLoader::GetModuleHandleW,
            UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_POPUP}};
        unsafe {
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED, w!("STATIC"), None, WS_POPUP,
                -500, -500, 320, 200, None, None, HINSTANCE::from(GetModuleHandleW(None)?), None)?;
            let c = Config { dock_mode: DockMode::Floating, enable_notifications: true, ..Default::default() };
            let key = Target::App("Demo.Editor".into());
            let row = Entry { app: "Editor".into(), target: Some(key.clone()), ..Default::default() };
            let snapshot = Snapshot { rows: vec![row], ..Default::default() };
            let view = ModuleView { notifications: Some(&snapshot), ..Default::default() };
            let mut r = Renderer::new(1.)?;
            let draw = |r: &mut Renderer| -> Result<Vec<u32>> {
                r.paint(hwnd, &c, 96, None, None, true, false, ActiveModule::Notifications, view, None, None)?;
                Ok(Surface::new(r.dib.as_mut().ok_or(E_FAIL)?).pixels().to_vec())
            };
            let fallback = draw(&mut r)?;
            assert!(r.cache.list_key.is_some());
            let tx = r.cache.notification_icons.begin();
            let image = Image { w: 32, h: 32, pixels: vec![0xff12ed91; 1024] };
            assert!(tx.send((key, Some(image))).is_ok());
            assert!(fallback == draw(&mut r)?);
            drop(tx);
            let changed = draw(&mut r)?;
            assert!(!fallback.contains(&0xff12ed91) && changed.contains(&0xff12ed91));
            r.release_modules();
            assert!(fallback == draw(&mut r)?);
            DestroyWindow(hwnd)?;
        }
        Ok(())
    }

    #[test]
    fn appearance_tracks_geometry_scales_and_visual_inputs() {
        let c = Config::default();
        let palette = ThemePalette::preset(c.theme);
        let key = AppearanceKey::new(&c, palette);
        assert!(key == AppearanceKey::new(&c, palette));
        let edits: [fn(&mut Config); 29] = [
            |c| c.surface_style = crate::config::SurfaceStyle::Glass,
            |c| c.width += 1, |c| c.height += 1, |c| c.island_width += 1,
            |c| c.dock_mode = DockMode::MiniRight, |c| c.card_style = CardStyle::Portrait,
            |c| c.mini_style = MiniStyle::Vinyl, |c| c.mini_scale += 0.1,
            |c| c.card_scale += 0.1, |c| c.island_scale += 0.1,
            |c| c.corner_radius += 1.0, |c| c.bg_alpha ^= 1, |c| c.title_size += 1.0,
            |c| c.artist_size += 1.0, |c| c.spectrum_enabled = !c.spectrum_enabled,
            |c| c.spectrum_style = crate::config::SpectrumStyle::Mirror,
            |c| c.strip_lyrics = true, |c| c.strip_spectrum = true,
            |c| c.progress_enabled = !c.progress_enabled,
            |c| c.enable_shelf = !c.enable_shelf,
            |c| c.enable_todo = !c.enable_todo,
            |c| c.enable_clipboard = !c.enable_clipboard,
            |c| c.enable_quota = !c.enable_quota,
            |c| c.enable_notifications = !c.enable_notifications,
            |c| c.enable_mail = !c.enable_mail,
            |c| c.notifications_wpn_db = !c.notifications_wpn_db,
            |c| c.notifications_show_body = !c.notifications_show_body,
            |c| c.enable_lyrics = !c.enable_lyrics,
            |c| c.lyrics_translation = !c.lyrics_translation,
        ];
        for (i, edit) in edits.into_iter().enumerate() {
            let mut changed = c.clone();
            edit(&mut changed);
            assert!(key != AppearanceKey::new(&changed, palette), "appearance input {i}");
        }
        assert!(key != AppearanceKey::new(&c, ThemePalette { fg: palette.fg ^ 1, ..palette }));
        let mut clamped = c;
        clamped.width = MAX_WIDTH;
        clamped.height = MIN_HEIGHT;
        clamped.island_width = MIN_ISLAND_WIDTH;
        let at_limits = AppearanceKey::new(&clamped, palette);
        clamped.width += 1;
        clamped.height -= 1;
        clamped.island_width -= 1;
        assert!(at_limits == AppearanceKey::new(&clamped, palette));
    }

    #[test]
    fn list_pixels_invalidate_only_on_visible_changes() {
        let c = Config { enable_todo: true, enable_clipboard: true, ..Default::default() };
        let mut a = Animation::new();
        a.module = ActiveModule::Clipboard;
        a.deep_t = 1.0;
        let stamp = |a: &Animation, view| ListKey::new(&c, ThemePalette::preset(c.theme), 1.0, a, view);
        let view = ModuleView::default();
        let live = stamp(&a, view);
        assert!(stamp(&a, view) == live);
        for v in [
            ModuleView { drop_hover: true, ..view },
            ModuleView { revision: 1, ..view },
            ModuleView { scroll: 1, ..view },
            ModuleView { hovered: Some(ModuleHit::ClipCopy(0)), ..view },
            ModuleView { copied: Some(0), ..view },
        ] { assert!(stamp(&a, v) != live); }
        a.module = ActiveModule::Todo;
        assert!(stamp(&a, view) != live);
    }

    #[test]
    fn notification_cache_uses_revision_not_text() {
        let c = Config { enable_notifications: true, ..Default::default() };
        let mut a = Animation::new();
        a.module = ActiveModule::Notifications;
        let key = |revision| {
            let snapshot = crate::notifications::Snapshot { revision, ..Default::default() };
            let view = ModuleView { notifications: Some(&snapshot), ..Default::default() };
            ListKey::new(&c, ThemePalette::preset(c.theme), 1.0, &a, view)
        };
        assert!(key(1) == key(1));
        assert!(key(1) != key(2));
    }

    #[test]
    fn mail_cache_tracks_revision_and_state() {
        let c = Config { enable_mail: true, ..Default::default() };
        let mut a = Animation::new();
        a.module = ActiveModule::Mail;
        let key = |snapshot: &crate::mail::Snapshot| {
            let view = ModuleView { mail: Some(snapshot), ..Default::default() };
            ListKey::new(&c, ThemePalette::preset(c.theme), 1.0, &a, view)
        };
        let base = crate::mail::Snapshot { revision: 1, status: "", busy: false, can_open: false, copied: None, rows: Vec::new() };
        let stamp = key(&base);
        assert!(key(&base) == stamp);
        for changed in [
            crate::mail::Snapshot { revision: 2, ..base.clone() },
            crate::mail::Snapshot { busy: true, ..base.clone() },
            crate::mail::Snapshot { can_open: true, ..base.clone() },
            crate::mail::Snapshot { copied: Some(7), ..base.clone() },
            crate::mail::Snapshot { status: "连接失败", ..base.clone() },
        ] {
            assert!(key(&changed) != stamp);
        }
    }

    #[test]
    fn cached_playback_matches_a_fresh_frame_when_meter_and_track_shrink() -> Result<()> {
        use super::super::{ensure_fonts_for, layout::frame_size, Dib, Renderer};
        use windows::Win32::Foundation::E_FAIL;
        let mut r = unsafe { Renderer::new(1.)? };
        let media = crate::settings::media_for_card(None, true).ok_or(E_FAIL)?;
        r.animation.playing = true;
        r.animation.bar.value = 1.;
        for (card_style, dock_mode, s) in [(CardStyle::Horizontal, DockMode::Floating, 1.5),
            (CardStyle::Portrait, DockMode::Island, 1.25), (CardStyle::Horizontal, DockMode::MiniRight, 1.)] {
            for spectrum_style in crate::config::SpectrumStyle::ALL {
                let c = Config { dock_mode, card_style, spectrum_style, enable_shelf: true,
                    spectrum_enabled: true, progress_enabled: true, ..Default::default() };
                let size = frame_size(&c, s, 0.);
                let mut plan = CardManifest::sample(&c, ActiveModule::Music, s, 1., 0., ModuleView::default());
                plan.pose.size = (size.cx, size.cy);
                let tokens = ThemePalette::preset(c.theme);
                unsafe {
                    ensure_fonts_for(&r.write, &r.catalog, r.icon_family, &mut r.fonts, &mut r.cache, &c, s)?;
                    let mut dib = Dib::new(size)?;
                    let mut draw = |r: &mut Renderer, level: f32| -> Result<Vec<u32>> {
                        r.animation.progress = level / 22.;
                        for band in &mut r.animation.bands { band.value = level; }
                        r.animation.peaks.fill(level);
                        let ctx = DrawCtx { c: &c, tokens: &tokens, fonts: r.fonts.as_ref().ok_or(E_FAIL)?,
                            write: &r.write, a: &r.animation };
                        let mut surf = Surface::new(&mut dib);
                        r.cache.draw_steady(&mut surf, ctx, media, &plan)?;
                        Ok(surf.pixels().to_vec())
                    };
                    r.cache.clear_static_base();
                    let loud = draw(&mut r, 22.)?;
                    let quiet = draw(&mut r, 2.)?;
                    assert!(loud != quiet);
                    let saved = r.cache.static_base.take().ok_or(E_FAIL)?;
                    assert!(saved.pixels.len() * 2 < loud.len());
                    assert!(quiet == draw(&mut r, 2.)?, "stale pixels in {card_style:?} {spectrum_style:?}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn static_base_invalidates_on_render_inputs_and_text() {
        let c = Config::default();
        let appearance = AppearanceKey::new(&c, ThemePalette::preset(c.theme));
        let live = StaticKey {
            cjk_font_family: Rc::from(""),
            appearance, bounds: Default::default(), dib_size: (2, 3), scale_bits: 1.0f32.to_bits(), deep_bits: 0, playing: true,
            peek: false, has_cover: false, cover: None, order_mode: None, order_enabled: false, liked: None, clock: None,
        };
        let text = ["font", "title", "artist", "app"];
        let base = StaticBase { key: live.clone(), text: text.map(str::to_owned), region: live.bounds,
            pixels: vec![], controls_dynamic: false, masked: false };
        assert!(base.matches(&live, text));
        for changed in [
            StaticKey { cjk_font_family: Rc::from("Yu Gothic UI"), ..live.clone() },
            StaticKey { dib_size: (3, 2), ..live.clone() }, StaticKey { scale_bits: 1.5f32.to_bits(), ..live.clone() },
            StaticKey { bounds: windows::Win32::Foundation::RECT { top: 1, ..live.bounds }, ..live.clone() },
            StaticKey { deep_bits: 1.0f32.to_bits(), ..live.clone() },
            StaticKey { clock: Some((61, 120)), ..live.clone() },
            StaticKey { peek: true, ..live.clone() },
            StaticKey { liked: Some(true), ..live.clone() },
            StaticKey { liked: Some(false), ..live.clone() },
            StaticKey { playing: false, ..live.clone() }, StaticKey { has_cover: true, ..live.clone() },
            StaticKey { order_mode: Some(Order::Shuffle), ..live.clone() }, StaticKey { order_enabled: true, ..live.clone() },
        ] { assert!(!base.matches(&changed, text)); }
        for i in 0..text.len() {
            let mut changed = text;
            changed[i] = "changed";
            assert!(!base.matches(&live, changed));
        }
    }
}
