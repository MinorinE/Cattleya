use super::surface::{lerp_rgb, Image};
use std::cell::Cell;
use windows::core::{w, PCWSTR};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use crate::config::Theme;
use std::time::Instant;

const TRANSITION_SECS: f32 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ThemePalette {
    pub(crate) card: u32,
    pub(crate) fg: u32,
    pub(crate) mut_fg: u32,
    pub(crate) ln: ThemeLine,
    pub(crate) ac: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ThemeLine {
    pub(crate) rgb: u32,
    pub(crate) alpha: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Hsl {
    h: f32,
    s: f32,
    l: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ThemeHsl {
    card: Hsl,
    fg: Hsl,
    muted: Hsl,
    line: Hsl,
    line_alpha: f32,
    accent: Hsl,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ThemePair {
    hsl: ThemeHsl,
    pub(super) tokens: ThemePalette,
}

impl ThemePalette {
    pub(crate) const fn preset(theme: Theme) -> Self {
        match theme {
            Theme::Graphite | Theme::Ambient | Theme::Taskbar => Self {
                card: 0x18191B,
                fg: 0xE6E6E3,
                mut_fg: 0x7D7F83,
                ln: ThemeLine { rgb: 0xFFFFFF, alpha: 0.07 },
                ac: 0xD8D8D4,
            },
            Theme::Vinyl => Self {
                card: 0x1C1915,
                fg: 0xECE3D5,
                mut_fg: 0x8C8171,
                ln: ThemeLine { rgb: 0xFFECD2, alpha: 0.08 },
                ac: 0xD6B78A,
            },
            Theme::Studio => Self {
                card: 0x131A1F,
                fg: 0xDDE7EE,
                mut_fg: 0x6C7F8E,
                ln: ThemeLine { rgb: 0xBEE1FF, alpha: 0.09 },
                ac: 0x98C4DE,
            },
            Theme::Paper => Self {
                card: 0xF4F1E9,
                fg: 0x222220,
                mut_fg: 0x8A857A,
                ln: ThemeLine { rgb: 0x000000, alpha: 0.09 },
                ac: 0x3A3936,
            },
            Theme::Amber => Self {
                card: 0x16120D,
                fg: 0xF0D8AE,
                mut_fg: 0x8E7553,
                ln: ThemeLine { rgb: 0xFFBE6E, alpha: 0.12 },
                ac: 0xFFB25A,
            },
            Theme::Mist => Self {
                card: 0x14222F,
                fg: 0xF2F7FC,
                mut_fg: 0xC1D0DC,
                ln: ThemeLine { rgb: 0xDAEDFF, alpha: 0.17 },
                ac: 0xA6D4F1,
            },
            Theme::Sage => Self {
                card: 0x182824,
                fg: 0xF0F7F2,
                mut_fg: 0xBFD1C8,
                ln: ThemeLine { rgb: 0xD9F5EA, alpha: 0.16 },
                ac: 0xA8D9BD,
            },
            Theme::Dusk => Self {
                card: 0x251F30,
                fg: 0xF8F4FD,
                mut_fg: 0xD4C9DE,
                ln: ThemeLine { rgb: 0xF2E6FF, alpha: 0.17 },
                ac: 0xD3B7ED,
            },
            Theme::Frost => Self {
                card: 0xEAF0F4,
                fg: 0x182433,
                mut_fg: 0x405469,
                ln: ThemeLine { rgb: 0xFFFFFF, alpha: 0.48 },
                ac: 0x365D78,
            },
        }
    }
}

impl ThemePair {
    fn from_tokens(tokens: ThemePalette) -> Self {
        Self {
            hsl: ThemeHsl {
                card: rgb_u32_to_hsl(tokens.card),
                fg: rgb_u32_to_hsl(tokens.fg),
                muted: rgb_u32_to_hsl(tokens.mut_fg),
                line: rgb_u32_to_hsl(tokens.ln.rgb),
                line_alpha: tokens.ln.alpha,
                accent: rgb_u32_to_hsl(tokens.ac),
            },
            tokens,
        }
    }

    fn from_hsl(hsl: ThemeHsl) -> Self {
        Self {
            hsl,
            tokens: ThemePalette {
                card: hsl_to_rgb(hsl.card),
                fg: hsl_to_rgb(hsl.fg),
                mut_fg: hsl_to_rgb(hsl.muted),
                ln: ThemeLine { rgb: hsl_to_rgb(hsl.line), alpha: hsl.line_alpha },
                ac: hsl_to_rgb(hsl.accent),
            },
        }
    }

    fn lerp_hsl(from: Self, to: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.0 {
            return from;
        }
        if t >= 1.0 {
            return to;
        }
        let hsl = ThemeHsl {
            card: lerp_hsl_color(from.hsl.card, to.hsl.card, t),
            fg: lerp_hsl_color(from.hsl.fg, to.hsl.fg, t),
            muted: lerp_hsl_color(from.hsl.muted, to.hsl.muted, t),
            line: lerp_hsl_color(from.hsl.line, to.hsl.line, t),
            line_alpha: from.hsl.line_alpha + (to.hsl.line_alpha - from.hsl.line_alpha) * t,
            accent: lerp_hsl_color(from.hsl.accent, to.hsl.accent, t),
        };
        Self::from_hsl(hsl)
    }
}

fn rgb_to_hsl(r: f32, g: f32, b: f32) -> Hsl {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d <= 1e-6 {
        return Hsl { h: 0.0, s: 0.0, l };
    }
    let denom = 1.0 - (2.0 * l - 1.0).abs();
    let s = if denom > 1e-6 {
        (d / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    Hsl {
        h: (h * 60.0).rem_euclid(360.0),
        s,
        l,
    }
}

fn rgb_u32_to_hsl(rgb: u32) -> Hsl {
    rgb_to_hsl(
        ((rgb >> 16) & 255) as f32 / 255.0,
        ((rgb >> 8) & 255) as f32 / 255.0,
        (rgb & 255) as f32 / 255.0,
    )
}

fn hsl_to_rgb_f32(hsl: Hsl) -> (f32, f32, f32) {
    let h = hsl.h.rem_euclid(360.0);
    let s = hsl.s.clamp(0.0, 1.0);
    let l = hsl.l.clamp(0.0, 1.0);
    if s <= 1e-6 {
        return (l, l, l);
    }
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r1, g1, b1) = if hp < 1.0 {
        (c, x, 0.0)
    } else if hp < 2.0 {
        (x, c, 0.0)
    } else if hp < 3.0 {
        (0.0, c, x)
    } else if hp < 4.0 {
        (0.0, x, c)
    } else if hp < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let m = l - c * 0.5;
    (
        (r1 + m).clamp(0.0, 1.0),
        (g1 + m).clamp(0.0, 1.0),
        (b1 + m).clamp(0.0, 1.0),
    )
}

fn hsl_to_rgb(hsl: Hsl) -> u32 {
    let (r, g, b) = hsl_to_rgb_f32(hsl);
    let r8 = (r * 255.0 + 0.5).clamp(0.0, 255.0) as u32;
    let g8 = (g * 255.0 + 0.5).clamp(0.0, 255.0) as u32;
    let b8 = (b * 255.0 + 0.5).clamp(0.0, 255.0) as u32;
    (r8 << 16) | (g8 << 8) | b8
}

fn lerp_hsl_color(a: Hsl, b: Hsl, t: f32) -> Hsl {
    let h = if a.s <= 1e-4 {
        b.h
    } else if b.s <= 1e-4 {
        a.h
    } else {
        let mut dh = (b.h - a.h).rem_euclid(360.0);
        if dh > 180.0 {
            dh -= 360.0;
        }
        (a.h + dh * t).rem_euclid(360.0)
    };
    Hsl {
        h,
        s: (a.s + (b.s - a.s) * t).clamp(0.0, 1.0),
        l: (a.l + (b.l - a.l) * t).clamp(0.0, 1.0),
    }
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn relative_luminance_u32(rgb: u32) -> f32 {
    let r = srgb_to_linear(((rgb >> 16) & 255) as f32 / 255.0);
    let g = srgb_to_linear(((rgb >> 8) & 255) as f32 / 255.0);
    let b = srgb_to_linear((rgb & 255) as f32 / 255.0);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn luminance_ratio(a: f32, b: f32) -> f32 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

pub(crate) fn contrast_ratio(a: u32, b: u32) -> f32 {
    luminance_ratio(relative_luminance_u32(a), relative_luminance_u32(b))
}

fn ensure_contrast(mut color: Hsl, bg: Hsl, min_ratio: f32) -> Hsl {
    let background = relative_luminance_u32(hsl_to_rgb(bg));
    let contrast = |candidate| luminance_ratio(relative_luminance_u32(hsl_to_rgb(candidate)), background);
    if contrast(color) >= min_ratio {
        return color;
    }
    let lighten = Hsl { l: 1.0, ..color };
    let darken = Hsl { l: 0.0, ..color };
    let go_up = contrast(lighten) >= contrast(darken);
    let (mut lo, mut hi) = if go_up { (color.l, 1.0) } else { (0.0, color.l) };
    for _ in 0..20 {
        let mid = (lo + hi) * 0.5;
        let candidate = Hsl { l: mid, ..color };
        if contrast(candidate) >= min_ratio {
            if go_up {
                hi = mid;
            } else {
                lo = mid;
            }
        } else if go_up {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    color.l = if go_up { hi } else { lo };
    color
}

pub(super) fn readable(rgb: u32, bg: u32, ratio: f32) -> u32 {
    if contrast_ratio(rgb, bg) >= ratio { return rgb; }
    hsl_to_rgb(ensure_contrast(rgb_u32_to_hsl(rgb), rgb_u32_to_hsl(bg), ratio))
}

fn taskbar_colors(light: bool, prevalence: bool, abgr: u32) -> ThemePalette {
    let accent = (abgr & 0xff00) | ((abgr & 0xff) << 16) | ((abgr >> 16) & 0xff);
    let neutral = if light { 0xf3f3f3 } else { 0x202020 };
    let card = if prevalence { lerp_rgb(neutral, accent, 0.24) } else { neutral };
    let fg = if light { 0x161719 } else { 0xf9fafb };
    ThemePalette {
        card,
        fg: readable(fg, card, 7.0),
        mut_fg: readable(lerp_rgb(card, fg, 0.72), card, 5.5),
        ac: readable(accent, card, 5.0),
        ln: ThemeLine { rgb: if light { 0 } else { 0xffffff }, alpha: 0.12 },
    }
}

fn registry_dword(path: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    let result = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, path, name, RRF_RT_REG_DWORD, None,
            Some(std::ptr::from_mut(&mut value).cast()), Some(&mut size))
    };
    (result.is_ok() && size == 4).then_some(value)
}

thread_local! {
    static TASKBAR: Cell<Option<ThemePalette>> = const { Cell::new(None) };
}

pub(crate) fn refresh_taskbar() {
    TASKBAR.set(None);
}

pub(crate) fn taskbar_palette() -> ThemePalette {
    if let Some(palette) = TASKBAR.get() { return palette; }
    let personalize = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let dwm = w!(r"Software\Microsoft\Windows\DWM");
    let palette = taskbar_colors(
        registry_dword(personalize, w!("SystemUsesLightTheme")) == Some(1),
        registry_dword(personalize, w!("ColorPrevalence")) == Some(1),
        registry_dword(dwm, w!("AccentColor")).unwrap_or(0xffd77800),
    );
    TASKBAR.set(Some(palette));
    palette
}

#[cfg(test)]
mod contrast_tests {
    use super::*;

    #[test]
    fn taskbar_reads_abgr_and_keeps_both_modes_readable() {
        for light in [true, false] {
            let a = taskbar_colors(light, false, 0xff0000ff);
            assert_eq!(a.card, taskbar_colors(light, false, 0xffff0000).card);
            let red = taskbar_colors(light, true, 0xff0000ff).card;
            assert!(red >> 16 > red & 255);
            for prevalence in [true, false] {
                for accent in [0, 0xffffffff, 0xff0000ff, 0xff808080, 0xffd77800, 0xff00ffff] {
                    let t = taskbar_colors(light, prevalence, accent);
                    for (ink, ratio) in [(t.fg, 7.), (t.mut_fg, 4.5), (t.ac, 4.5)] {
                        assert!(contrast_ratio(ink, t.card) >= ratio, "{t:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn glass_text_passes_on_the_least_favorable_desktop() {
        use super::super::surface::lerp_rgb;

        for theme in [Theme::Mist, Theme::Sage, Theme::Dusk, Theme::Frost] {
            let p = ThemePalette::preset(theme);
            // Layered-window sRGB composition, at preset opacity. On dark plates
            // a white desktop and the full 4.5% top sheen wash text out most.
            // For Frost, test black underneath and no brightening highlight.
            let light = theme == Theme::Frost;
            let desktop = if light { 0 } else { 0xffffff };
            let plate = lerp_rgb(desktop, p.card, f32::from(theme.preset_alpha()) / 255.0);
            let bg = if light { plate } else { lerp_rgb(plate, 0xffffff, 0.045) };
            assert!(contrast_ratio(p.fg, bg) >= 7.0, "{theme:?} title");
            assert!(contrast_ratio(p.mut_fg, bg) >= 4.5, "{theme:?} artist");
            assert!(contrast_ratio(p.ac, bg) >= 3.0, "{theme:?} accent");
        }
    }

    #[test]
    fn rgb_contrast_respects_wcag_endpoints_and_text_warning_boundary() {
        assert!((contrast_ratio(0, 0xffffff) - 21.0).abs() < 0.00001);
        assert_eq!(contrast_ratio(0x123456, 0x123456), 1.0);
        assert!(contrast_ratio(0x767676, 0xffffff) >= 4.5);
        assert!(contrast_ratio(0x777777, 0xffffff) < 4.5);
        assert_eq!(contrast_ratio(0x767676, 0xffffff), contrast_ratio(0xffffff, 0x767676));
    }

    #[test]
    fn contrast_search_preserves_passing_colors_and_crosses_the_quantized_threshold() {
        let black = rgb_u32_to_hsl(0);
        let white = rgb_u32_to_hsl(0xffffff);
        assert_eq!(ensure_contrast(white, black, 4.5), white);
        for (color, bg) in [(black, black), (white, white)] {
            let adjusted = ensure_contrast(color, bg, 4.5);
            let l = relative_luminance_u32(hsl_to_rgb(adjusted));
            let b = relative_luminance_u32(hsl_to_rgb(bg));
            assert!((l.max(b) + 0.05) / (l.min(b) + 0.05) >= 4.5);
            assert_eq!(ensure_contrast(adjusted, bg, 4.5), adjusted);
        }
    }
}

fn sample_bilinear_premul_f32(img: &Image, fx: f32, fy: f32) -> (f32, f32, f32, f32) {
    let max_x = img.w.saturating_sub(1) as f32;
    let max_y = img.h.saturating_sub(1) as f32;
    let u = fx.clamp(0.0, max_x);
    let v = fy.clamp(0.0, max_y);
    let x0 = u as u32;
    let y0 = v as u32;
    let x1 = (x0 + 1).min(img.w - 1);
    let y1 = (y0 + 1).min(img.h - 1);
    let wx = u - x0 as f32;
    let wy = v - y0 as f32;
    let ix = 1.0 - wx;
    let iy = 1.0 - wy;
    let w = img.w as usize;
    let p00 = img.pixels[y0 as usize * w + x0 as usize];
    let p10 = img.pixels[y0 as usize * w + x1 as usize];
    let p01 = img.pixels[y1 as usize * w + x0 as usize];
    let p11 = img.pixels[y1 as usize * w + x1 as usize];
    let w00 = ix * iy;
    let w10 = wx * iy;
    let w01 = ix * wy;
    let w11 = wx * wy;
    let ch = |shift: u32| -> f32 {
        (((p00 >> shift) & 255) as f32 * w00
            + ((p10 >> shift) & 255) as f32 * w10
            + ((p01 >> shift) & 255) as f32 * w01
            + ((p11 >> shift) & 255) as f32 * w11)
            / 255.0
    };
    (ch(24), ch(16), ch(8), ch(0))
}

pub(super) fn extract_ambient(img: &Image) -> ThemePalette {
    let Some(pixel_count) = (img.w as usize).checked_mul(img.h as usize) else {
        return ThemePalette::preset(Theme::Graphite);
    };
    if img.w == 0 || img.h == 0 || img.pixels.len() < pixel_count {
        return ThemePalette::preset(Theme::Graphite);
    }

    let mut bucket_weight = [0.0f32; 24];
    let mut bucket_offset_sum = [0.0f32; 24];
    let mut total_weight = 0.0f32;
    let mut weighted_saturation = 0.0f32;

    let sw = img.w as f32;
    let sh = img.h as f32;
    for gy in 0..16 {
        let fy = (gy as f32 + 0.5) * (sh / 16.0) - 0.5;
        for gx in 0..16 {
            let fx = (gx as f32 + 0.5) * (sw / 16.0) - 0.5;
            let (pa, pr, pg, pb) = sample_bilinear_premul_f32(img, fx, fy);
            if pa <= 1.0 / 255.0 {
                continue;
            }
            let r = (pr / pa).clamp(0.0, 1.0);
            let g = (pg / pa).clamp(0.0, 1.0);
            let b = (pb / pa).clamp(0.0, 1.0);
            let hsl = rgb_to_hsl(r, g, b);
            if hsl.l < 0.12 || hsl.l > 0.92 {
                continue;
            }
            let weight = hsl.s;
            total_weight += weight;
            weighted_saturation += hsl.s * weight;
            let bucket = ((hsl.h / 15.0).floor() as usize).min(23);
            let offset = (hsl.h - bucket as f32 * 15.0).clamp(0.0, 15.0);
            bucket_weight[bucket] += weight;
            bucket_offset_sum[bucket] += offset * weight;
        }
    }

    if total_weight == 0.0 || weighted_saturation / total_weight < 0.08 {
        return ThemePalette::preset(Theme::Graphite);
    }

    // Circular 1-2-1 smoothing across the 24 hue buckets before picking the peak.
    let mut smoothed = [0.0f32; 24];
    for i in 0..24 {
        let prev = bucket_weight[(i + 23) % 24];
        let curr = bucket_weight[i];
        let next = bucket_weight[(i + 1) % 24];
        smoothed[i] = 0.25 * prev + 0.5 * curr + 0.25 * next;
    }

    let mut peak = 0usize;
    for i in 1..24 {
        if smoothed[i] > smoothed[peak]
            || ((smoothed[i] - smoothed[peak]).abs() <= 1e-6
                && bucket_weight[i] > bucket_weight[peak])
        {
            peak = i;
        }
    }
    if smoothed[peak] / total_weight < 0.15 {
        return ThemePalette::preset(Theme::Graphite);
    }

    let hue = if bucket_weight[peak] > 1e-6 {
        (peak as f32 * 15.0 + bucket_offset_sum[peak] / bucket_weight[peak]).rem_euclid(360.0)
    } else {
        (peak as f32 + 0.5) * 15.0
    };

    ambient_from_hue(hue)
}

fn ambient_from_hue(hue: f32) -> ThemePalette {
    let h = hue.rem_euclid(360.0);
    let card = Hsl { h, s: 0.13, l: 0.11 };
    let fg = ensure_contrast(Hsl { h, s: 0.18, l: 0.90 }, card, 7.0);
    let muted = ensure_contrast(Hsl { h, s: 0.09, l: 0.58 }, card, 3.0);
    let line = Hsl { h, s: 0.40, l: 0.80 };
    let accent = Hsl { h, s: 0.42, l: 0.72 };
    ThemePair::from_hsl(ThemeHsl { card, fg, muted, line, line_alpha: 0.09, accent }).tokens
}

#[derive(Clone, Copy)]
pub(super) struct ThemeAnimator {
    initialized: bool,
    from: ThemePair,
    to: ThemePair,
    current: ThemePair,
    start: Instant,
    active: bool,
}

impl ThemeAnimator {
    pub(super) fn new() -> Self {
        let base = ThemePair::from_tokens(ThemePalette::preset(Theme::Graphite));
        Self {
            initialized: false,
            from: base,
            to: base,
            current: base,
            start: Instant::now(),
            active: false,
        }
    }

    fn snap(&mut self, target: ThemePalette, now: Instant) {
        let target = ThemePair::from_tokens(target);
        self.initialized = true;
        self.from = target;
        self.to = target;
        self.current = target;
        self.start = now;
        self.active = false;
    }

    pub(super) fn update(&mut self, target: ThemePalette, now: Instant) -> bool {
        if !self.initialized {
            self.snap(target, now);
            return false;
        }
        if self.active {
            let elapsed = now.saturating_duration_since(self.start).as_secs_f32();
            if elapsed >= TRANSITION_SECS {
                self.current = self.to;
                self.from = self.to;
                self.active = false;
            } else {
                let t = (elapsed / TRANSITION_SECS).clamp(0.0, 1.0);
                let eased = 1.0 - (1.0 - t).powi(3);
                self.current = ThemePair::lerp_hsl(self.from, self.to, eased);
            }
        }
        if target != self.to.tokens {
            self.from = self.current;
            self.to = ThemePair::from_tokens(target);
            self.start = now;
            self.active = true;
        }
        self.active
    }

    pub(super) fn tokens(&self) -> ThemePalette {
        self.current.tokens
    }
}
