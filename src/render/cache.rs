use super::animation::Animation;
use super::card::{draw_horizontal_dynamic, horizontal_controls_dynamic};
use super::cover::CoverId;
use super::layout::{buttons, card_rect_at, content_rect, expanded_size, geometry_at, progress_track, scaled_size};
use super::surface;
use super::text::Fonts;
use super::{modules, portrait, rect, ActiveModule, Cache, ModuleHit, ModuleView, RectF, Surface, ThemePalette};
use crate::config::{
    CardStyle, Config, DockMode, MiniStyle, MAX_HEIGHT, MAX_ISLAND_WIDTH, MAX_WIDTH,
    MIN_HEIGHT, MIN_ISLAND_WIDTH, MIN_WIDTH,
};
use crate::smtc::{MediaSnapshot, Order};
use std::rc::Rc;
use windows::core::Result;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::DirectWrite::IDWriteFactory2;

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
    title_size_bits: u32,
    artist_size_bits: u32,
    spectrum_enabled: bool,
    progress_enabled: bool,
    enable_todo: bool,
    enable_clipboard: bool,
    enable_quota: bool,
    enable_notifications: bool,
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
            title_size_bits: c.title_size.to_bits(),
            artist_size_bits: c.artist_size.to_bits(),
            spectrum_enabled: c.spectrum_enabled,
            progress_enabled: c.progress_enabled,
            enable_todo: c.enable_todo,
            enable_clipboard: c.enable_clipboard,
            enable_quota: c.enable_quota,
            enable_notifications: c.enable_notifications,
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
    activity: Option<(u64, bool)>,
    scroll: usize,
    anchor: Option<super::RowAnchor>,
    save_failed: bool,
    hovered: Option<ModuleHit>,
    copied: Option<usize>,
}

impl ListKey {
    pub(super) fn new(c: &Config, tokens: ThemePalette, s: f32, a: &Animation, view: ModuleView<'_>) -> Self {
        Self {
            appearance: AppearanceKey::new(c, tokens),
            scale_bits: s.to_bits(), deep_bits: a.deep_t.to_bits(), module: a.module,
            revision: view.revision, scroll: view.scroll, hovered: view.hovered, copied: view.copied,
            anchor: view.anchor, save_failed: view.save_failed,
            notification_revision: view.notifications.map_or(0, |n| n.revision),
            activity: view.activity.map(|(row, opened)| (row.id, opened)),
        }
    }
}

#[derive(Clone, PartialEq)]
struct StaticKey {
    appearance: AppearanceKey,
    cjk_font_family: Rc<str>,
    dib_size: (i32, i32),
    scale_bits: u32,
    deep_bits: u32,
    playing: bool,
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

#[allow(clippy::too_many_arguments)]
fn dynamic_clears_corners(
    c: &Config,
    size: SIZE,
    s: f32,
    bounds: RectF,
    radius: f32,
    island_top: bool,
    transform: (f32, f32, f32),
    controls_dynamic: bool,
) -> bool {
    let track = progress_track(c, size, s);
    let bar_ok = !c.progress_enabled || track.right <= track.left
        || rect_clears_card_corners(track, bounds, radius, island_top, transform);
    match c.card_style {
        CardStyle::Portrait => {
            let area = |l: f32, t: f32, r: f32, b: f32| rect(l * s, t * s, r * s, b * s);
            let spectrum_ok = !c.spectrum_enabled
                || rect_clears_card_corners(
                    area(62.0, 150.0, 131.0, 172.0),
                    bounds,
                    radius,
                    island_top,
                    transform,
                );
            spectrum_ok && bar_ok
        }
        CardStyle::Horizontal => {
            let h = size.cy as f32;
            let left = 98.0 * s;
            let spectrum_ok = !c.spectrum_enabled
                || rect_clears_card_corners(
                    rect(left, h - 40.0 * s, left + 69.0 * s, h - 18.0 * s),
                    bounds,
                    radius,
                    island_top,
                    transform,
                );
            let controls_ok = !controls_dynamic
                || (c.bg_alpha > 0 && buttons(size, s, c.corner_radius).all(|(_, (_, area))| {
                    rect_clears_card_corners(area, bounds, radius, island_top, transform)
                }));
            spectrum_ok && bar_ok && controls_ok
        }
    }
}

impl Cache {
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn draw_steady(
        &mut self,
        surf: &mut Surface<'_>,
        c: &Config,
        tokens: &ThemePalette,
        media: &MediaSnapshot,
        fonts: &Fonts,
        dib_size: SIZE,
        s: f32,
        a: &Animation,
        write: &IDWriteFactory2,
    ) -> Result<()> {
        let deep = a.deep_t >= 0.5;
        let key = StaticKey {
            cjk_font_family: fonts.cjk_font_family.clone(),
            appearance: AppearanceKey::new(c, *tokens),
            dib_size: (dib_size.cx, dib_size.cy),
            scale_bits: s.to_bits(),
            deep_bits: a.deep_t.to_bits(),
            playing: a.playing,
            has_cover: self.cover.is_some(),
            cover: self.cover_id,
            order_mode: a.order,
            order_enabled: media.order.next().is_some(),
            liked: media.liked,
            clock: if deep { modules::clock_seconds(Some(media), a.progress) } else { None },
        };
        let text = [fonts.family.as_str(), media.title.as_str(), media.artist.as_str(), media.app.as_str()];

        let g = geometry_at(c, 1.0, a.deep_t, s);
        let island_top = c.dock_mode == DockMode::IslandTop;
        let radius = g.r_bottom * s;
        let card = card_rect_at(c, 1.0, a.deep_t, s);
        let bounds = rect(
            card.left as f32,
            card.top as f32,
            card.right as f32,
            card.bottom as f32,
        );
        let transform = (g.k, g.ox * s, g.oy * s);
        let expanded = scaled_size(expanded_size(c), s);

        let hit = self
            .static_base
            .as_ref()
            .filter(|base| base.matches(&key, text))
            .and_then(|base| {
                surf.copy_from(&base.pixels)
                    .then_some((base.controls_dynamic, base.masked))
            });

        let (controls_dynamic, masked) = if let Some(flags) = hit {
            flags
        } else {
            let controls_dynamic = !deep && c.card_style == CardStyle::Horizontal
                && horizontal_controls_dynamic(c, expanded, s);
            // Deep dynamic pixels stay on the cover and the padded center track.
            let masked = deep || dynamic_clears_corners(
                c,
                expanded,
                s,
                bounds,
                radius,
                island_top,
                transform,
                controls_dynamic,
            );
            self.draw_inner(
                surf,
                c,
                tokens,
                Some(media),
                fonts,
                s,
                a,
                1.0,
                write,
                ModuleView::default(),
                false,
                !controls_dynamic,
                masked,
            )?;
            let src = surf.pixels();
            let mut pixels = self
                .static_base
                .take()
                .map(|b| b.pixels)
                .unwrap_or_default();
            let cloned = if pixels.len() == src.len() {
                pixels.copy_from_slice(src);
                true
            } else {
                pixels.clear();
                if pixels.capacity() >= src.len() || pixels.try_reserve_exact(src.len()).is_ok() {
                    pixels.extend_from_slice(src);
                    true
                } else {
                    crate::log(format_args!("WARN steady static base allocation skipped"));
                    false
                }
            };
            if cloned {
                self.static_base = Some(StaticBase {
                    key,
                    text: text.map(str::to_owned),
                    pixels,
                    controls_dynamic,
                    masked,
                });
            }
            (controls_dynamic, masked)
        };

        surf.set_opacity(1.0);
        if deep {
            modules::MusicLayout::new(c, 1.0, a.deep_t, s).draw_dynamic(surf, c, tokens, a);
            return Ok(());
        }
        surf.set_clip(content_rect(c, card, s));
        surf.set_transform(transform.0, transform.1, transform.2);
        match c.card_style {
            CardStyle::Horizontal => {
                draw_horizontal_dynamic(
                    surf,
                    c,
                    tokens,
                    Some(media),
                    fonts,
                    expanded,
                    s,
                    a,
                    transform,
                    controls_dynamic,
                );
            }
            CardStyle::Portrait => {
                portrait::draw_dynamic(surf, c, tokens, s, a);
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
    fn appearance_tracks_geometry_scales_and_visual_inputs() {
        let c = Config::default();
        let palette = ThemePalette::preset(c.theme);
        let key = AppearanceKey::new(&c, palette);
        assert!(key == AppearanceKey::new(&c, palette));
        let edits: [fn(&mut Config); 23] = [
            |c| c.width += 1, |c| c.height += 1, |c| c.island_width += 1,
            |c| c.dock_mode = DockMode::MiniRight, |c| c.card_style = CardStyle::Portrait,
            |c| c.mini_style = MiniStyle::Vinyl, |c| c.mini_scale += 0.1,
            |c| c.card_scale += 0.1, |c| c.island_scale += 0.1,
            |c| c.corner_radius += 1.0, |c| c.bg_alpha ^= 1, |c| c.title_size += 1.0,
            |c| c.artist_size += 1.0, |c| c.spectrum_enabled = !c.spectrum_enabled,
            |c| c.progress_enabled = !c.progress_enabled,
            |c| c.enable_todo = !c.enable_todo,
            |c| c.enable_clipboard = !c.enable_clipboard,
            |c| c.enable_quota = !c.enable_quota,
            |c| c.enable_notifications = !c.enable_notifications,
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
    fn static_base_invalidates_on_render_inputs_and_text() {
        let c = Config::default();
        let appearance = AppearanceKey::new(&c, ThemePalette::preset(c.theme));
        let live = StaticKey {
            cjk_font_family: Rc::from(""),
            appearance, dib_size: (2, 3), scale_bits: 1.0f32.to_bits(), deep_bits: 0, playing: true,
            has_cover: false, cover: None, order_mode: None, order_enabled: false, liked: None, clock: None,
        };
        let text = ["font", "title", "artist", "app"];
        let base = StaticBase { key: live.clone(), text: text.map(str::to_owned), pixels: vec![], controls_dynamic: false, masked: false };
        assert!(base.matches(&live, text));
        for changed in [
            StaticKey { cjk_font_family: Rc::from("Yu Gothic UI"), ..live.clone() },
            StaticKey { dib_size: (3, 2), ..live.clone() }, StaticKey { scale_bits: 1.5f32.to_bits(), ..live.clone() },
            StaticKey { deep_bits: 1.0f32.to_bits(), ..live.clone() },
            StaticKey { clock: Some((61, 120)), ..live.clone() },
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
