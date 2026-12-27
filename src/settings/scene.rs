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
    unsafe fn new(card: &Renderer, s: f32) -> Result<Self> {
        let write = card.writer().clone();
        let mut formats = Vec::new();
        for (size, bold, icon) in [
            (13., false, false),
            (11., false, false),
            (16., true, false),
            (15., true, false),
            (15., false, false),
            (14., false, true),
            (18., false, false),
        ] {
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
        for (i, preset) in FontPreset::ALL.iter().enumerate() {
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
use widgets::{button, effects, row_draw};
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

pub(super) struct Graphics {
    canvas: Canvas,
    pub(super) dib: Dib,
    pub(super) has_frame: bool,
    font_check: FontCheck,
}
impl Graphics {
    pub(super) unsafe fn new(s: f32, size: SIZE) -> Result<Self> {
        let canvas = crate::RENDERER.with(|r| {
            let slot = r.borrow();
            let card = slot.as_ref().ok_or(E_FAIL)?;
            Canvas::new(card, s)
        })?;
        let dib = Dib::new(size)?;
        Ok(Self {
            canvas,
            dib,
            has_frame: false,
            font_check: FontCheck::default(),
        })
    }
    pub(super) unsafe fn draw(&mut self, u: &mut Ui) -> Result<()> {
        let clip = u.bounds.physical(self.canvas.s);
        let radius = 16. * self.canvas.s;
        let mut surf = Surface::new(&mut self.dib);
        u.moving = false;
        Self::scene(
            &mut surf,
            &mut self.canvas,
            &mut self.font_check,
            u,
        )?;
        surf.mask_rounded_corners(clip, radius);
        surf.stroke_rounded_rect(clip, radius, widgets::PALETTE.line, 1.);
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
        g.fill(surf, bounds, 0., WIN, 1.);
        let shine = g.rect(area(0., 0., bounds.w, bounds.h * 0.4));
        surf.fill_linear_gradient(
            shine,
            0.,
            (0., 0.),
            (0., shine.bottom),
            &[(WHITE, 0.03), (WHITE, 0.)],
            1.,
        );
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
        g.text(
            surf,
            area(24., 4., 134., 36.),
            "Cattleya  设置",
            3,
            LEFT,
            WHITE,
            1.,
        );
        let adv = u.chrome(Hit::Advanced);
        let enabled = flag(u.draft.settings_advanced);
        let t = u.tween(Motion::Advanced, enabled, 160., 0.);
        g.text(surf, adv, "高级模式", 1, LEFT, palette.label, 1.);
        widgets::toggle(g, surf, switch_rect(adv), t, effects(u, Hit::Advanced));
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
            g.fill(
                surf,
                r,
                8.,
                palette.focus,
                0.12 * flag(selected) + 0.06 * hover + 0.04 * press,
            );
            g.text(
                surf,
                r.offset(12., 0.),
                title,
                0,
                LEFT,
                WHITE,
                if selected { 1. } else { 0.68 + 0.26 * hover },
            );
            g.stroke(surf, r, 8., palette.focus, focus * 0.6);
            if selected {
                g.fill(surf, area(r.x + 3., r.y + (r.h - 14.) * 0.5, 2., 14.), 1., palette.focus, 1.);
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
        let limit = u.scroll_limit();
        u.scroll_goal = u.scroll_goal.clamp(0., limit);
        u.scroll = u
            .anim(Motion::Scroll, u.scroll_goal, 55., u.scroll)
            .clamp(0., limit);
        surf.set_clip(view.physical(g.s));
        let heading = u.page_heading();
        g.text(surf, heading, PAGES[u.page], 2, LEFT, WHITE, 1.);
        if u.page == QUOTA_PAGE {
            quota_view::draw(g, surf, u, false);
        } else if u.page == MAIL_PAGE {
            mail_view::draw(g, surf, u, false);
        }
        let rows = u.rows(u.page);
        // Follow the actual grid, including wrapped segments and expanded colour presets.
        if let Some((_, first, _)) = rows.first() {
            let bottom = rows
                .iter()
                .map(|(row, _, field)| u.row_bottom(row.key, *field))
                .fold(first.y, f32::max);
            let card = area(heading.x - 12., first.y - 5., heading.w + 24., bottom - first.y + 14.);
            g.fill(surf, card, 12., palette.card, 1.);
            g.stroke(surf, card, 12., palette.line, 1.);
        }
        for (i, (row, label, field)) in rows.into_iter().enumerate() {
            if u.row_bottom(row.key, field) <= view.y || label.y >= view.y + view.h {
                continue;
            }
            // Only the leading cell draws a divider across a multi-column band.
            if i != 0 && label.x == heading.x {
                let rule = area(heading.x, label.y - 2., heading.w, hairline);
                g.fill(surf, rule, 0., palette.line, 0.75);
            }
            row_draw(g, surf, u, row, label, field);
            if (font_check.primary_missing && matches!(row.key, FontKey | Family))
                || (font_check.cjk_missing && row.key == CjkFamily) {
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
                    g.stroke(surf, r.inset(-2.), 9., palette.focus, focus * 0.55 + hover * 0.3 + press * 0.15);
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
        g.fill(surf, area(0., footer, bounds.w, hairline), 0., palette.line, 1.);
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
            let text = if i == 0 && u.reset_armed.is_some_and(|end| end > u.now) {
                "再次点击以恢复默认"
            } else {
                title
            };
            button(g, surf, u, Hit::Button(i), r, text, i == 2);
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
