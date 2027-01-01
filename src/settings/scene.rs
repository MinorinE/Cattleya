//! Paint settings chrome into the window DIB.
use super::*;

// All chrome coordinates are logical. Only the canvas converts them to physical pixels.
pub(super) struct Canvas {
    pub(super) font_fallbacks: [bool; 5],
    write: IDWriteFactory2,
    formats: Vec<IDWriteTextFormat>,
    masks: HashMap<(usize, u8, i32, i32, String), GlyphMask>,
    pub(super) s: f32,
    pub(super) alpha: f32,
}
impl Canvas {
    unsafe fn new(card: &Renderer, s: f32, previews: bool) -> Result<Self> {
        let write = card.writer().clone();
        let mut formats = Vec::new();
        for (size, bold, icon) in [
            (13., false, false),
            (11., false, false),
            (16., true, false),
            (15., true, false),
            (13., true, false),
            (14., false, true),
            (18., false, false),
        ].into_iter().chain((!previews).then_some((25., true, false))) {
            // Slot 7 is the tour title on a welcome canvas, or the first font preset in settings.
            let family = if icon {
                card.symbols()
            } else {
                w!("Microsoft YaHei UI")
            };
            let fmt = write.CreateTextFormat(
                family,
                None,
                if bold {
                    DWRITE_FONT_WEIGHT_SEMI_BOLD
                } else {
                    DWRITE_FONT_WEIGHT_NORMAL
                },
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size * s,
                w!("zh-CN"),
            )?;
            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            formats.push(fmt);
        }
        let mut font_fallbacks = [false; 5];
        for (i, preset) in FontPreset::ALL.iter().enumerate().filter(|_| previews) {
            let (resolved, missing) = card.resolve_font_family(preset.family())?;
            font_fallbacks[i] = missing;
            let family = HSTRING::from(resolved);
            let fmt = write.CreateTextFormat(
                &family,
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                13. * s,
                w!("zh-CN"),
            )?;
            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            formats.push(fmt);
        }
        Ok(Self {
            write,
            formats,
            masks: HashMap::new(),
            font_fallbacks,
            s,
            alpha: 1.,
        })
    }
    fn rect(&self, r: Box2) -> RectF {
        r.physical(self.s)
    }
    pub(super) fn fill(&self, surf: &mut Surface<'_>, r: Box2, rad: f32, c: u32, a: f32) {
        if self.alpha * a <= 0. || r.w <= 0. || r.h <= 0. {
            return;
        }
        surf.fill_rounded_rect(self.rect(r), rad * self.s, c, a * self.alpha);
    }
    pub(super) fn stroke(&self, surf: &mut Surface<'_>, r: Box2, rad: f32, c: u32, a: f32) {
        if self.alpha * a <= 0. || r.w <= 0. || r.h <= 0. {
            return;
        }
        surf.stroke_rounded_rect(self.rect(r), rad * self.s, c, a * self.alpha);
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn text(
        &mut self,
        surf: &mut Surface<'_>,
        r: Box2,
        v: &str,
        font: usize,
        align: DWRITE_TEXT_ALIGNMENT,
        c: u32,
        a: f32,
    ) {
        if v.is_empty() || self.alpha * a <= 0. {
            return;
        }
        let phys = self.rect(r);
        let rw = (phys.right - phys.left).round() as i32;
        let rh = (phys.bottom - phys.top).round() as i32;
        if rw <= 0 || rh <= 0 {
            return;
        }
        let key = (font, align.0 as u8, rw, rh, v.to_owned());
        if !self.masks.contains_key(&key) {
            if self.masks.len() >= 256 {
                self.masks.clear();
            }
            let fmt = &self.formats[font];
            let _ = fmt.SetTextAlignment(align);
            if let Ok(mask) = rasterize_text(&self.write, v, fmt, rw as f32, rh as f32) {
                self.masks.insert(key.clone(), mask);
            }
        }
        if let Some(mask) = self.masks.get(&key) {
            surf.draw_mask(mask, phys.left, phys.top, phys, c, self.alpha * a);
        }
    }
}
pub(super) const LEFT: DWRITE_TEXT_ALIGNMENT = DWRITE_TEXT_ALIGNMENT_LEADING;
pub(super) const CENTER: DWRITE_TEXT_ALIGNMENT = DWRITE_TEXT_ALIGNMENT_CENTER;
use layout::{preset_rect, switch_rect};
use widgets::{button, button_styled, effects, row_draw, ButtonTone};

const PAGE_SUBTITLES: [&str; 9] = [
    "主题、样式与表面质感",
    "形态、缩放与边缘吸附",
    "常规行为、功能模块与快捷键",
    "高级 · 展开尺寸与主题色值",
    "高级 · 字体家族与字号",
    "高级 · 坐标与偏移微调",
    "高级 · 播放器匹配与进度源",
    "独立保存 · 凭据本机加密",
    "独立保存 · 凭据本机加密",
];
#[derive(Default)]
struct FontCheck {
    primary: String,
    actual: String,
    cjk: String,
    primary_missing: bool,
    cjk_missing: bool,
}

impl FontCheck {
    unsafe fn refresh(&mut self, c: &Config) -> Result<()> {
        let primary = c.effective_font_family();
        let cjk = c.cjk_font_family.trim();
        if self.primary == primary && self.cjk == cjk { return Ok(()); }
        crate::RENDERER.with(|r| {
            let slot = r.borrow();
            let card = slot.as_ref().ok_or(E_FAIL)?;
            let (actual, primary_missing) = card.resolve_font_family(primary)?;
            *self = Self {
                primary: primary.to_owned(), actual, primary_missing,
                cjk: cjk.to_owned(), cjk_missing: card.cjk_missing(cjk)?,
            };
            Ok(())
        })
    }

    fn warning(&self) -> String {
        if self.primary_missing && self.cjk_missing {
            format!("主字体和中日文字体均缺失，已回退到 {} 和系统字体", self.actual)
        } else if self.cjk_missing {
            format!("中日文字体未安装，已跟随系统：{}", self.cjk)
        } else {
            format!("字体「{}」未安装 → 当前使用 {}", self.primary, self.actual)
        }
    }
}

#[inline(always)]
fn div255(x: u32) -> u32 {
    (x + 128 + ((x + 128) >> 8)) >> 8
}

#[inline(always)]
fn blend_white_over_opaque(base_rgb: u32, sa: u32) -> u32 {
    if sa == 0 {
        return 0xff00_0000 | base_rgb;
    }
    if sa >= 255 {
        return 0xff00_0000 | WHITE;
    }
    let inv = 255 - sa;
    let or = (sa + div255(((base_rgb >> 16) & 255) * inv)).min(255);
    let og = (sa + div255(((base_rgb >> 8) & 255) * inv)).min(255);
    let ob = (sa + div255((base_rgb & 255) * inv)).min(255);
    0xff00_0000 | (or << 16) | (og << 8) | ob
}

fn fill_window_backdrop(
    pixels: &mut [u32],
    width: i32,
    height: i32,
    bounds: Box2,
    scale: f32,
) -> bool {
    if bounds.x != 0. || bounds.y != 0. || width <= 0 || height <= 0 {
        return false;
    }
    let stride = width as usize;
    if pixels.len() < stride.saturating_mul(height as usize) {
        return false;
    }
    if bounds.w <= 0. || bounds.h <= 0. {
        return true;
    }
    let bg = bounds.physical(scale);
    let x1 = (bg.right as i32).clamp(0, width) as usize;
    let y1 = (bg.bottom as i32).clamp(0, height) as usize;
    if x1 == 0 || y1 == 0 {
        return true;
    }
    let base = 0xff00_0000 | WIN;
    let shine = area(0., 0., bounds.w, bounds.h * 0.4).physical(scale);
    let dy = shine.bottom;
    let len2 = dy * dy;
    let grad_end = if len2 > 1e-6 {
        (shine.bottom as i32).clamp(0, height).min(y1 as i32) as usize
    } else {
        0
    };
    if grad_end > 0 {
        let inv_len2 = 1.0 / len2;
        for py in 0..grad_end {
            let t = ((py as f32 + 0.5) * dy) * inv_len2;
            let idx = (t.clamp(0.0, 1.0) * 255.0 + 0.5) as usize;
            let f = idx as f32 / 255.0;
            let sa = ((0.03 + (0.0 - 0.03) * f) * 255.0 + 0.5).clamp(0.0, 255.0) as u32;
            let pixel = blend_white_over_opaque(WIN, sa);
            let start = py * stride;
            pixels[start..start + x1].fill(pixel);
        }
    }
    if grad_end < y1 {
        if x1 == stride {
            pixels[grad_end * stride..y1 * stride].fill(base);
        } else {
            for py in grad_end..y1 {
                let start = py * stride;
                pixels[start..start + x1].fill(base);
            }
        }
    }
    true
}

pub(super) unsafe fn window_canvas(scale: f32, previews: bool) -> Result<Canvas> {
    crate::RENDERER.with(|r| {
        let slot = r.borrow();
        Canvas::new(slot.as_ref().ok_or(E_FAIL)?, scale, previews)
    })
}

pub(super) unsafe fn paint_window(
    dib: &mut Dib,
    g: &mut Canvas,
    bounds: Box2,
    draw: impl FnOnce(&mut Surface<'_>, &mut Canvas) -> Result<()>,
) -> Result<()> {
    let clip = bounds.physical(g.s);
    let radius = 16. * g.s;
    let (width, height) = (dib.size.cx, dib.size.cy);
    let painted_backdrop = fill_window_backdrop(dib.as_slice_mut(), width, height, bounds, g.s);
    let mut surf = Surface::new(dib);
    g.alpha = 1.;
    if !painted_backdrop {
        g.fill(&mut surf, bounds, 0., WIN, 1.);
        let shine = g.rect(area(0., 0., bounds.w, bounds.h * 0.4));
        surf.fill_linear_gradient(
            shine, 0., (0., 0.), (0., shine.bottom), &[(WHITE, 0.03), (WHITE, 0.)], 1.,
        );
    }
    draw(&mut surf, g)?;
    surf.mask_rounded_corners(clip, radius);
    surf.stroke_rounded_rect(clip, radius, widgets::PALETTE.line, 1.);
    Ok(())
}

pub(super) unsafe fn window_title(surf: &mut Surface<'_>, g: &mut Canvas, width: f32, title: &str) {
    let hairline = 1. / g.s;
    g.text(surf, area(24., 4., 134., 36.), title, 3, LEFT, WHITE, 1.);
    g.fill(surf, area(0., TITLE_HEIGHT - hairline, width, hairline), 0., widgets::PALETTE.line, 0.7);
}

pub(super) fn window_footer(surf: &mut Surface<'_>, g: &Canvas, bounds: Box2) {
    let footer = bounds.h - FOOTER_HEIGHT;
    g.fill(surf, area(0., footer, bounds.w, FOOTER_HEIGHT), 0., RAIL, 1.);
    g.fill(surf, area(0., footer, bounds.w, 1. / g.s), 0., widgets::PALETTE.line, 1.);
}

pub(super) struct Graphics {
    canvas: Canvas,
    pub(super) dib: Option<Dib>,
    pub(super) has_frame: bool,
    font_check: FontCheck,
}
impl Graphics {
    pub(super) unsafe fn new(s: f32, size: SIZE) -> Result<Self> {
        let canvas = window_canvas(s, true)?;
        let dib = Dib::new(size)?;
        Ok(Self {
            canvas,
            dib: Some(dib),
            has_frame: false,
            font_check: FontCheck::default(),
        })
    }
    pub(super) fn release_dib(&mut self) {
        self.dib = None;
        self.has_frame = false;
    }
    pub(super) unsafe fn ensure_dib(&mut self, size: SIZE) -> Result<()> {
        if self.dib.as_ref().is_none_or(|d| d.size != size) {
            self.release_dib();
            self.dib = Some(Dib::new(size)?);
        }
        Ok(())
    }
    pub(super) unsafe fn draw(&mut self, u: &mut Ui) -> Result<()> {
        let dib = self.dib.as_mut().ok_or(E_FAIL)?;
        u.moving = false;
        paint_window(dib, &mut self.canvas, u.bounds, |surf, g| {
            Self::scene(surf, g, &mut self.font_check, u)
        })?;
        self.has_frame = true;
        Ok(())
    }
    unsafe fn scene(
        surf: &mut Surface<'_>,
        g: &mut Canvas,
        font_check: &mut FontCheck,
        u: &mut Ui,
    ) -> Result<()> {
        let palette = widgets::PALETTE;
        let bounds = u.bounds;
        g.alpha = 1.;
        // Box2 rounds each edge separately, so a logical 1 / scale spans one pixel.
        let hairline = 1. / g.s;
        let footer = bounds.h - FOOTER_HEIGHT;
        g.fill(
            surf,
            area(0., TITLE_HEIGHT, SIDEBAR_WIDTH, footer - TITLE_HEIGHT),
            0.,
            RAIL,
            1.,
        );
        g.fill(
            surf,
            area(SIDEBAR_WIDTH, TITLE_HEIGHT, hairline, footer - TITLE_HEIGHT),
            0.,
            palette.line,
            1.,
        );
        window_title(surf, g, bounds.w, "Cattleya  设置");
        let adv = u.chrome(Hit::Advanced);
        let enabled = flag(u.draft.settings_advanced);
        let t = u.tween(Motion::Advanced, enabled, 160., 0.);
        let (adv_h, adv_p, adv_f) = effects(u, Hit::Advanced);
        g.fill(surf, adv, 8., WHITE, 0.03 + 0.05 * adv_h + 0.04 * adv_p);
        g.stroke(surf, adv, 8., palette.focus, 0.55 * adv_f + 0.14 * adv_h);
        g.text(surf, adv.offset(10., 0.), "高级模式", 1, LEFT, palette.label, 1.);
        widgets::toggle(
            g,
            surf,
            switch_rect(area(adv.x, adv.y, adv.w - 6., adv.h)),
            t,
            (adv_h, adv_p, adv_f),
        );
        let close = u.chrome(Hit::Close);
        button(g, surf, u, Hit::Close, close, "\u{E711}", false);
        g.fill(surf, area(20., 168., 136., hairline), 0., palette.line, 1.);
        for (i, title) in PAGES.iter().enumerate() {
            let alpha = if i == QUOTA_PAGE || i == MAIL_PAGE {
                flag(u.page_visible(i))
            } else if i >= 3 {
                u.tween(
                    Motion::NavFade(i),
                    enabled,
                    if u.draft.settings_advanced { 120. } else { 90. },
                    if u.draft.settings_advanced { 30. * (i - 3) as f32 } else { 0. },
                )
            } else {
                1.
            };
            if alpha == 0. {
                continue;
            }
            g.alpha = alpha;
            let id = Hit::Nav(i);
            let r = u.chrome(id);
            let (hover, press, focus) = effects(u, id);
            let selected = i == u.page;
            if selected {
                g.fill(surf, r, 8., palette.card, 0.92);
                g.fill(
                    surf,
                    r,
                    8.,
                    palette.focus,
                    0.14 + 0.04 * hover + 0.04 * press,
                );
                g.stroke(surf, r, 8., palette.focus, 0.30 + focus * 0.45);
                g.fill(
                    surf,
                    area(r.x + 4., r.y + (r.h - 16.) * 0.5, 3., 16.),
                    1.5,
                    palette.focus,
                    1.,
                );
                g.text(surf, r.offset(14., 0.), title, 4, LEFT, WHITE, 1.);
            } else {
                g.fill(surf, r, 8., WHITE, 0.05 * hover + 0.04 * press);
                g.text(
                    surf,
                    r.offset(14., 0.),
                    title,
                    0,
                    LEFT,
                    palette.fg,
                    0.68 + 0.26 * hover,
                );
                g.stroke(surf, r, 8., palette.focus, focus * 0.6);
            }
        }
        g.alpha = 1.;
        let n = schema::advanced_custom_count(&u.draft, &u.defaults);
        if n > 0 && !u.draft.settings_advanced {
            g.text(
                surf,
                area(18., 175., 150., 24.),
                &format!("{n} 项高级参数已自定义"),
                1,
                LEFT,
                palette.label,
                1.,
            );
        }
        let last_nav = u.chrome(Hit::Nav(PAGES.len() - 1));
        if !u.draft.settings_advanced || footer - (last_nav.y + last_nav.h) > 36. {
            g.text(surf, area(24., footer - 32., 132., 24.),
                crate::updater::TAG, 1, LEFT, palette.dim, 1.);
        }
        font_check.refresh(&u.draft)?;
        let fallback = font_check.primary_missing || font_check.cjk_missing;
        let view = u.viewport();
        let (limit, page_layout) = u.advance_scroll();
        surf.set_clip(view.physical(g.s));
        let heading = page_layout
            .as_ref()
            .map_or_else(|| u.page_heading(), |l| l.heading);
        g.text(surf, heading, PAGES[u.page], 2, LEFT, WHITE, 1.);
        if heading.w >= 300. {
            g.text(
                surf,
                area(heading.x + 108., heading.y + 2., heading.w - 108., heading.h - 2.),
                PAGE_SUBTITLES[u.page],
                1,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                palette.dim,
                0.95,
            );
        }
        if u.page == QUOTA_PAGE {
            quota_view::draw(g, surf, u, false);
        } else if u.page == MAIL_PAGE {
            mail_view::draw(g, surf, u, false);
        } else if let Some(page_layout) = page_layout {
            for group in page_layout.groups {
                if group.card.y + group.card.h <= view.y || group.card.y >= view.y + view.h {
                    continue;
                }
                g.fill(surf, group.card, 12., palette.card, 1.);
                g.stroke(surf, group.card, 12., palette.line, 0.9);
                g.fill(
                    surf,
                    area(group.header.x, group.header.y + 3., 3., 12.),
                    1.5,
                    palette.focus,
                    0.75,
                );
                g.text(
                    surf,
                    area(
                        group.header.x + 9.,
                        group.header.y,
                        (group.header.w - 9.).max(0.),
                        group.header.h,
                    ),
                    group.title,
                    4,
                    LEFT,
                    palette.fg,
                    0.95,
                );
                g.fill(
                    surf,
                    area(
                        group.card.x + 12.,
                        group.header_rule_y,
                        group.card.w - 24.,
                        hairline,
                    ),
                    0.,
                    palette.line,
                    0.55,
                );
                for row_box in group.rows {
                    if row_box.bottom <= view.y || row_box.label.y >= view.y + view.h {
                        continue;
                    }
                    if let Some(dy) = row_box.divider_y {
                        g.fill(
                            surf,
                            area(heading.x, dy, heading.w, hairline),
                            0.,
                            palette.line,
                            0.55,
                        );
                    }
                    let (row, label, field) = (row_box.row, row_box.label, row_box.field);
                    row_draw(g, surf, u, row, label, field);
                    if (font_check.primary_missing && matches!(row.key, FontKey | Family))
                        || (font_check.cjk_missing && row.key == CjkFamily)
                    {
                        g.fill(
                            surf,
                            area(label.x + label.w - 9., label.y + label.h / 2. - 2., 4., 4.),
                            2.,
                            palette.warn,
                            1.,
                        );
                    }
                    if u.popup_open && u.popup == Some(row.key) {
                        for (i, color) in u.tokens().into_iter().enumerate() {
                            let r = preset_rect(field, i);
                            let (hover, press, focus) = effects(u, Hit::Preset(i));
                            g.fill(surf, r, 7., color, 1.);
                            g.stroke(surf, r, 7., palette.label, 0.7);
                            g.stroke(
                                surf,
                                r.inset(-2.),
                                9.,
                                palette.focus,
                                focus * 0.55 + hover * 0.3 + press * 0.15,
                            );
                        }
                    }
                }
            }
        }
        if limit > 0. {
            let active = u.scroll_until.is_some_and(|end| end > u.now);
            let alpha = u.anim(Motion::ScrollBar, flag(active), 22., 0.);
            let h = view.h * view.h / (view.h + limit);
            g.fill(
                surf,
                area(
                    bounds.w - 6.,
                    view.y + (view.h - h) * u.scroll / limit,
                    2.,
                    h,
                ),
                1.,
                palette.label,
                alpha,
            );
        }
        surf.set_clip(bounds.physical(g.s));
        window_footer(surf, g, bounds);
        if u.page == QUOTA_PAGE {
            quota_view::draw(g, surf, u, true);
            return Ok(());
        }
        if u.page == MAIL_PAGE {
            mail_view::draw(g, surf, u, true);
            return Ok(());
        }
        for (i, title) in ["恢复默认", "应用", "保存", "取消"].into_iter().enumerate() {
            let r = u.chrome(Hit::Button(i));
            let armed = i == 0 && u.reset_armed.is_some_and(|end| end > u.now);
            let (text, tone) = match i {
                0 if armed => ("再次点击以恢复默认", ButtonTone::Warn),
                1 => (title, ButtonTone::Secondary),
                2 => (title, ButtonTone::Primary),
                _ => (title, ButtonTone::Ghost),
            };
            button_styled(g, surf, u, Hit::Button(i), r, text, tone);
        }
        let dirty = u.dirty();
        let (_, media) = crate::smtc::shared_snapshot();
        let player = media.as_deref().filter(|m| {
            u.draft.fallback_any_player
                && u.draft
                    .preferred_app
                    .as_ref()
                    .is_some_and(|p| !m.app.to_lowercase().contains(&p.to_lowercase()))
        });
        let saved = u.saved_until.is_some_and(|end| end > u.now);
        use widgets::StatusKind::*;
        let (msg, tint) = match widgets::status_priority(
            u.error.is_some(),
            fallback,
            player.is_some(),
            saved,
            dirty > 0,
        ) {
            Error => (
                u.error.as_ref().map(|(_, s)| s.clone()).unwrap_or_default(),
                palette.err,
            ),
            FontFallback => (font_check.warning(), palette.warn),
            PlayerFallback => (
                player
                    .map(|m| format!("首选播放器未运行，已回退到 {}", m.app))
                    .unwrap_or_default(),
                palette.label,
            ),
            Saved => ("已保存".into(), palette.ok),
            _ if !u.notice.is_empty() => (u.notice.clone(), palette.warn),
            _ if widgets::contrast(u.draft.title_color, u.draft.bg_color) < 4.5 => {
                ("歌名与背景的对比度低于 4.5:1".into(), palette.warn)
            }
            Dirty => (format!("{dirty} 项未保存"), palette.label),
            _ => (String::new(), palette.label),
        };
        let r = u.chrome(Hit::Status);
        if saved && !fallback && u.error.is_none() && player.is_none() {
            let remaining = u
                .saved_until
                .map(|end| end.saturating_duration_since(u.now).as_secs_f32())
                .unwrap_or(0.);
            g.alpha = (remaining / 0.2).clamp(0., 1.);
            u.moving |= remaining <= 0.2;
        }
        if !msg.is_empty() {
            let dot = area(r.x, r.y + 13., 6., 6.);
            if fallback && u.error.is_none() {
                g.stroke(surf, dot, 3., tint, 1.);
            } else {
                g.fill(surf, dot, 3., tint, 1.);
            }
            g.text(
                surf,
                area(r.x + 12., r.y, r.w - 12., r.h),
                &msg,
                1,
                LEFT,
                tint,
                1.,
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RendererGuard(Option<Renderer>);
    impl Drop for RendererGuard {
        fn drop(&mut self) {
            crate::RENDERER.with(|slot| {
                *slot.borrow_mut() = self.0.take();
            });
        }
    }

    #[test]
    fn graphics_releases_recreates_and_reuses_dib_across_idle_resize_and_dpi() -> Result<()> {
        let renderer = unsafe { Renderer::new(1.0)? };
        let prev = crate::RENDERER.with(|slot| slot.replace(Some(renderer)));
        let _guard = RendererGuard(prev);
        let size = SIZE { cx: 640, cy: 480 };
        let mut u = Ui::new(Config::default());
        u.bounds = area(0., 0., 640., 480.);
        unsafe {
            let mut gfx = Graphics::new(1., size)?;
            gfx.draw(&mut u)?;
            let first = gfx.dib.as_mut().ok_or(E_FAIL)?;
            let address = first.pixels;
            let pixels = first.as_slice_mut().to_vec();
            assert_eq!(pixels[0] >> 24, 0);
            assert_eq!(pixels[240 * 640 + 320] >> 24, 255);
            gfx.ensure_dib(size)?;
            assert!(gfx.has_frame && gfx.dib.as_ref().is_some_and(|d| d.pixels == address));
            gfx.release_dib();
            assert!(!gfx.has_frame && gfx.dib.is_none());
            gfx.ensure_dib(size)?;
            gfx.draw(&mut u)?;
            assert!(gfx.dib.as_mut().ok_or(E_FAIL)?.as_slice_mut() == pixels);
            let larger = SIZE { cx: 960, cy: 720 };
            gfx.ensure_dib(larger)?;
            assert!(!gfx.has_frame && gfx.dib.as_ref().is_some_and(|d| d.size == larger));
            let mut scaled = Graphics::new(1.5, larger)?;
            scaled.draw(&mut u)?;
            assert!(scaled.has_frame);
        }
        Ok(())
    }

    #[test]
    fn single_pass_backdrop_matches_surface_gradient_bit_for_bit() -> Result<()> {
        for (w, h, scale) in [
            (640., 480., 1.0_f32),
            (641., 421., 1.25),
            (1140., 750., 1.5),
            (800., 500., 2.0),
            (10., 1., 1.0),
        ] {
            let size = SIZE {
                cx: (w * scale).round() as i32,
                cy: (h * scale).round() as i32,
            };
            let bounds = area(0., 0., w, h);
            let shine = area(0., 0., w, h * 0.4).physical(scale);
            unsafe {
                let mut fast_dib = Dib::new(size)?;
                let mut ref_dib = Dib::new(size)?;
                fast_dib.as_slice_mut().fill(0xdead_beef);
                ref_dib.as_slice_mut().fill(0xdead_beef);

                let (fast_w, fast_h) = (fast_dib.size.cx, fast_dib.size.cy);
                assert!(fill_window_backdrop(
                    fast_dib.as_slice_mut(),
                    fast_w,
                    fast_h,
                    bounds,
                    scale,
                ));

                let mut ref_surf = Surface::new(&mut ref_dib);
                ref_surf.fill_rounded_rect(bounds.physical(scale), 0., WIN, 1.);
                ref_surf.fill_linear_gradient(
                    shine,
                    0.,
                    (0., 0.),
                    (0., shine.bottom),
                    &[(WHITE, 0.03), (WHITE, 0.)],
                    1.,
                );

                assert_eq!(
                    fast_dib.as_slice_mut(),
                    ref_dib.as_slice_mut(),
                    "backdrop mismatch at {w}x{h} @ {scale}x"
                );
            }
        }

        // Smoke-test Graphics::draw on page 2 (交互) at 1140x750 @ 1.5x while scrolled.
        let renderer = unsafe { Renderer::new(1.5)? };
        let prev = crate::RENDERER.with(|slot| slot.replace(Some(renderer)));
        let _guard = RendererGuard(prev);
        let size = SIZE { cx: 1710, cy: 1125 };
        let mut u = Ui::new(Config::default());
        u.bounds = area(0., 0., 1140., 750.);
        u.change_page(2);
        u.scroll_by(240.);
        unsafe {
            let mut gfx = Graphics::new(1.5, size)?;
            gfx.draw(&mut u)?;
            u.now += Duration::from_millis(16);
            gfx.draw(&mut u)?;
            assert!(u.scroll > 0.);
            let pixels = gfx.dib.as_mut().ok_or(E_FAIL)?.as_slice_mut();
            assert_eq!(pixels[0] >> 24, 0);
            assert_eq!(pixels[562 * 1710 + 855] >> 24, 255);
        }
        Ok(())
    }
}
