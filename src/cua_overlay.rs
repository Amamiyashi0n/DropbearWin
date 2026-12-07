//! Pure-Rust pixel-exact Windows Computer Use (CUA) visual overlay subsystem.
//!
//! Faithfully reproduces every geometry, OKLab/WCAG color, Gaussian blur, gradient stop,
//! typography metric, and animation curve of the original cua-amiya-helper.exe overlay:
//!
//! 1. Perceptual OKLab Palette (OverlayPalette):
//!    - Default accent #339CFF (rgb(51, 156, 255)), fallback #0169CC.
//!    - Pill background (#0073D2): 20-step binary search on OKLab lightness L so WCAG
//!      contrast against #FFFFFF is >= 4.80:1.
//!    - Pill ambient shadow tint (#AFDEFF): OKLab L' = L + (1 - L) * 0.644,
//!      a' = 0.51 * a, b' = 0.51 * b.
//!    - Muted foreground (rgba(255, 255, 255, 0.952)): 20-step binary search on alpha for
//!      >= 4.50:1 WCAG contrast against pill_bg.
//!
//! 2. Display Overlay (CodexComputerUseDisplayOverlay + CodexComputerUseStatusPill):
//!    - Four 96px-thick (96 * dpi / 96) screen-edge linear gradients in #339CFF with
//!      exact 4 stops (0.0 -> 0.58, 0.18 -> 0.36, 0.58 -> 0.12, 1.0 -> 0.0) and seamless
//!      Porter-Duff corner composition, breathing between 0.76 and 1.00 opacity on a
//!      3.0s smooth cycle (no per-window border box).
//!    - Top-centered status card at y = 56px (56 * scale from top of monitor),
//!      height = 48px, corner_radius = 8px, 18px centered #AFDEFF Gaussian drop shadow
//!      (BlurRadius = 18px, sigma = 6px), 16px horizontal padding, "Segoe UI Variable"
//!      / "Segoe UI" 16px text, "Cua is using your computer" with 2.0s 4-stop
//!      (0.0:0, 0.4:1, 0.6:1, 1.0:0) shimmer sweep (width = 0.5 * text_w), 12px gap +
//!      4px (r = 2px) rgba(255,255,255,0.8) dot + 12px gap + "Esc to cancel".
//!
//! 3. Cursor Overlay (CodexComputerUseCursorOverlay):
//!    - 126 x 126 surface (hotspot = (59, 59) at 96 DPI), #339CFF circle (r = 28px at
//!      (hotspot + 6, hotspot + 7)) convolved with a true separable 2D Gaussian blur of
//!      sigma = 16.0 * scale.
//!    - Exact 8-segment cubic-Bezier + line concave AI pointer (arrow_scale = 18.0 * scale),
//!      8x8 supersampled FillGeometry (rgba(8, 8, 8, 1.0)) + centered 2.0px DrawGeometry
//!      stroke (rgba(255, 255, 255, 0.80)), 550ms cubic ease-out press/release scale
//!      (1.0 <-> 0.70), and smoothed velocity tilt ([-20, +20] deg), with zero invented ripples.

#[cfg(windows)]
use serde_json::{json, Value};

pub const OVERLAY_CLASS_PREFIX: &str = "CodexComputerUse";
pub const DEFAULT_ACCENT_HEX: &str = "#339cff";
pub const DEFAULT_USING_TEXT: &str = "Cua is using your computer";
pub const DEFAULT_CANCEL_TEXT: &str = "Esc to cancel";

/// Returns true if a Win32 window class belongs to the CUA visual overlay subsystem.
pub fn is_cua_overlay_class(class_name: &str) -> bool {
    class_name.starts_with(OVERLAY_CLASS_PREFIX)
}

/// Deterministic loopback UDP port for the per-WTS-session CUA overlay daemon.
pub fn overlay_udp_port(session_id: u32) -> u16 {
    49720u16.wrapping_add((session_id % 500) as u16)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RgbaF32 {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl RgbaF32 {
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    #[inline]
    pub fn to_rgb_u8(self) -> (u8, u8, u8) {
        (
            (self.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub struct OverlayPalette {
    pub accent: RgbaF32,
    pub pill_bg: RgbaF32,
    pub pill_shadow: RgbaF32,
    pub fg_solid: RgbaF32,
    pub fg_muted: RgbaF32,
    pub cancel_fg: RgbaF32,
}

#[inline]
fn srgb_to_linear(c: f32) -> f32 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_srgb(c: f32) -> f32 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.0031308 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
fn relative_luminance(r: f32, g: f32, b: f32) -> f32 {
    0.2126 * srgb_to_linear(r) + 0.7152 * srgb_to_linear(g) + 0.0722 * srgb_to_linear(b)
}

#[inline]
pub fn wcag_contrast_ratio(fg: RgbaF32, bg: RgbaF32) -> f32 {
    let a = fg.a.clamp(0.0, 1.0);
    let cr = fg.r * a + bg.r * (1.0 - a);
    let cg = fg.g * a + bg.g * (1.0 - a);
    let cb = fg.b * a + bg.b * (1.0 - a);
    let l1 = relative_luminance(cr, cg, cb);
    let l2 = relative_luminance(bg.r, bg.g, bg.b);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

#[inline]
fn srgb_to_oklab(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let rl = srgb_to_linear(r);
    let gl = srgb_to_linear(g);
    let bl = srgb_to_linear(b);
    let l = (0.41222147 * rl + 0.53633254 * gl + 0.05144599 * bl).max(0.0).cbrt();
    let m = (0.21190350 * rl + 0.68069955 * gl + 0.10739696 * bl).max(0.0).cbrt();
    let s = (0.08830246 * rl + 0.28171884 * gl + 0.62997870 * bl).max(0.0).cbrt();
    (
        0.21045426 * l + 0.79361779 * m - 0.00407205 * s,
        1.97799850 * l - 2.42859221 * m + 0.45059371 * s,
        0.02590404 * l + 0.78277177 * m - 0.80867577 * s,
    )
}

#[inline]
fn oklab_to_srgb(l_ok: f32, a_ok: f32, b_ok: f32) -> (f32, f32, f32) {
    let l_ = l_ok + 0.39633778 * a_ok + 0.21580376 * b_ok;
    let m_ = l_ok - 0.10556135 * a_ok - 0.06385417 * b_ok;
    let s_ = l_ok - 0.08948418 * a_ok - 1.29148555 * b_ok;
    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;
    let r = 4.0767417 * l - 3.3077116 * m + 0.23096993 * s;
    let g = -1.2684380 * l + 2.6097574 * m - 0.34131940 * s;
    let b = -0.00419609 * l - 0.70341861 * m + 1.7076147 * s;
    (linear_to_srgb(r), linear_to_srgb(g), linear_to_srgb(b))
}

fn parse_hex_rgb(hex_str: &str) -> Option<RgbaF32> {
    let bytes = hex_str.trim().as_bytes();
    if bytes.len() != 7 || bytes[0] != b'#' {
        return None;
    }
    let hex_val = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let r = (hex_val(bytes[1])? << 4) | hex_val(bytes[2])?;
    let g = (hex_val(bytes[3])? << 4) | hex_val(bytes[4])?;
    let b = (hex_val(bytes[5])? << 4) | hex_val(bytes[6])?;
    Some(RgbaF32::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0))
}

impl OverlayPalette {
    pub fn from_hex(accent_hex: &str) -> Self {
        let fallback = RgbaF32::new(1.0 / 255.0, 105.0 / 255.0, 204.0 / 255.0, 1.0);
        let accent = parse_hex_rgb(accent_hex).unwrap_or(fallback);
        let white = RgbaF32::new(1.0, 1.0, 1.0, 1.0);
        let black = RgbaF32::new(0.0, 0.0, 0.0, 1.0);

        let pill_bg = if wcag_contrast_ratio(white, accent) >= 4.5 {
            accent
        } else {
            let (l0, a0, b0) = srgb_to_oklab(accent.r, accent.g, accent.b);
            let mut lo = (l0 - 0.30).max(0.0);
            let mut hi = l0;
            let (dr, dg, db) = oklab_to_srgb(lo, a0, b0);
            let darkest = RgbaF32::new(dr, dg, db, 1.0);
            if wcag_contrast_ratio(white, darkest) < 4.8 {
                accent
            } else {
                for _ in 0..20 {
                    let mid = 0.5 * (lo + hi);
                    let (mr, mg, mb) = oklab_to_srgb(mid, a0, b0);
                    let cand = RgbaF32::new(mr, mg, mb, 1.0);
                    if wcag_contrast_ratio(white, cand) >= 4.8 {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                let (fr, fg, fb) = oklab_to_srgb(lo, a0, b0);
                RgbaF32::new(fr, fg, fb, 1.0)
            }
        };

        let c_black = wcag_contrast_ratio(black, pill_bg);
        let c_white = wcag_contrast_ratio(white, pill_bg);
        let (fg_solid, fg_lum) = if c_black > c_white {
            (black, 0.0f32)
        } else {
            (white, 1.0f32)
        };

        let fg_muted = if wcag_contrast_ratio(fg_solid, pill_bg) < 4.5 {
            fg_solid
        } else {
            let mut a_lo = 0.0f32;
            let mut a_hi = 1.0f32;
            for _ in 0..20 {
                let mid = 0.5 * (a_lo + a_hi);
                let cand = RgbaF32::new(fg_lum, fg_lum, fg_lum, mid);
                if wcag_contrast_ratio(cand, pill_bg) >= 4.5 {
                    a_hi = mid;
                } else {
                    a_lo = mid;
                }
            }
            RgbaF32::new(fg_lum, fg_lum, fg_lum, a_hi)
        };

        let (al, aa, ab) = srgb_to_oklab(accent.r, accent.g, accent.b);
        let l_tint = al + (1.0 - al) * 0.644;
        let (sr, sg, sb) = oklab_to_srgb(l_tint, aa * 0.51, ab * 0.51);
        let pill_shadow = RgbaF32::new(sr, sg, sb, 1.0);

        Self {
            accent,
            pill_bg,
            pill_shadow,
            fg_solid,
            fg_muted,
            cancel_fg: fg_solid,
        }
    }
}

#[inline]
pub fn cursor_metrics_for_dpi(dpi: u32) -> (usize, f32, f32) {
    let eff_dpi = dpi.max(96);
    let scale = (eff_dpi as f32) / 96.0;
    let size = ((eff_dpi * 126 + 48) / 96) as usize;
    let hotspot = (58.5 * scale).round();
    (size, hotspot, scale)
}

pub fn eval_cubic_bezier(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    t: f32,
) -> ((f32, f32), (f32, f32)) {
    let u = t.clamp(0.0, 1.0);
    let inv = 1.0 - u;
    let inv2 = inv * inv;
    let u2 = u * u;

    let b0 = inv2 * inv;
    let b1 = 3.0 * inv2 * u;
    let b2 = 3.0 * inv * u2;
    let b3 = u2 * u;

    let x = b0 * p0.0 + b1 * p1.0 + b2 * p2.0 + b3 * p3.0;
    let y = b0 * p0.1 + b1 * p1.1 + b2 * p2.1 + b3 * p3.1;

    let dx = 3.0 * inv2 * (p1.0 - p0.0)
        + 6.0 * inv * u * (p2.0 - p1.0)
        + 3.0 * u2 * (p3.0 - p2.0);
    let dy = 3.0 * inv2 * (p1.1 - p0.1)
        + 6.0 * inv * u * (p2.1 - p1.1)
        + 3.0 * u2 * (p3.1 - p2.1);

    ((x, y), (dx, dy))
}

pub fn build_cursor_bezier_controls(p0: (f32, f32), p3: (f32, f32)) -> ((f32, f32), (f32, f32)) {
    let vx = p3.0 - p0.0;
    let vy = p3.1 - p0.1;
    let dist = vx.hypot(vy);
    if dist < 4.0 {
        return (p0, p3);
    }
    let nx = -vy / dist;
    let ny = vx / dist;
    let arc = (dist * 0.08).min(24.0);
    let p1 = (p0.0 + vx * 0.28 + nx * arc, p0.1 + vy * 0.28 + ny * arc);
    let p2 = (
        p0.0 + vx * 0.74 + nx * (arc * 0.35),
        p0.1 + vy * 0.74 + ny * (arc * 0.35),
    );
    (p1, p2)
}

pub fn compute_motion_tilt_deg(vx: f32, vy: f32) -> f32 {
    let speed = vx.hypot(vy);
    if speed < 1.0 {
        return 0.0;
    }
    (vx * 0.016 - vy * 0.004).clamp(-20.0, 20.0)
}

pub fn gaussian_blur_alpha_2d(src: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    if w == 0 || h == 0 || src.len() < w * h || sigma <= 0.15 {
        return src.to_vec();
    }
    let radius = (sigma * 3.0).ceil() as isize;
    let k_len = (radius * 2 + 1) as usize;
    let mut kernel = vec![0.0f32; k_len];
    let inv_2s2 = 1.0 / (2.0 * sigma * sigma);
    let mut k_sum = 0.0f32;
    for i in -radius..=radius {
        let w_i = (-(i as f32 * i as f32) * inv_2s2).exp();
        kernel[(i + radius) as usize] = w_i;
        k_sum += w_i;
    }
    for v in &mut kernel {
        *v /= k_sum;
    }

    let mut tmp = vec![0.0f32; w * h];
    for y in 0..h {
        let row_off = y * w;
        for x in 0..w {
            let mut acc = 0.0f32;
            for k in -radius..=radius {
                let sx = x as isize + k;
                if sx >= 0 && (sx as usize) < w {
                    acc += src[row_off + sx as usize] * kernel[(k + radius) as usize];
                }
            }
            tmp[row_off + x] = acc;
        }
    }

    let mut dst = vec![0.0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0f32;
            for k in -radius..=radius {
                let sy = y as isize + k;
                if sy >= 0 && (sy as usize) < h {
                    acc += tmp[(sy as usize) * w + x] * kernel[(k + radius) as usize];
                }
            }
            dst[y * w + x] = acc;
        }
    }
    dst
}

pub fn build_cursor_fog_field(size: usize, hotspot: f32, dpi_scale: f32) -> Vec<f32> {
    let pad = (32.0 * dpi_scale).ceil() as usize;
    let pw = size + pad * 2;
    let ph = size + pad * 2;
    let mut disk = vec![0.0f32; pw * ph];

    let cx = pad as f32 + hotspot + 6.0 * dpi_scale;
    let cy = pad as f32 + hotspot + 7.0 * dpi_scale;
    let radius = 28.0 * dpi_scale;

    for y in 0..ph {
        let py = y as f32 + 0.5;
        for x in 0..pw {
            let px = x as f32 + 0.5;
            let d = (px - cx).hypot(py - cy);
            if d <= radius + 0.5 {
                disk[y * pw + x] = (radius + 0.5 - d).clamp(0.0, 1.0);
            }
        }
    }

    let blurred = gaussian_blur_alpha_2d(&disk, pw, ph, 16.0 * dpi_scale);
    let half = size as f32 * 0.5;
    let mut out = vec![0.0f32; size * size];
    for y in 0..size {
        for x in 0..size {
            let raw_a = blurred[(y + pad) * pw + (x + pad)];
            let edge_dx = (x as f32 + 0.5 - half).abs() / half;
            let edge_dy = (y as f32 + 0.5 - half).abs() / half;
            let edge_r = edge_dx.hypot(edge_dy);
            let feather = if edge_r <= 0.78 {
                1.0
            } else {
                ((1.0 - edge_r) / 0.22).clamp(0.0, 1.0)
            };
            out[y * size + x] = raw_a * feather * feather;
        }
    }
    out
}

pub fn build_normalized_cursor_outline() -> Vec<(f32, f32)> {
    let mut pts = Vec::with_capacity(52);
    let push_cubic = |out: &mut Vec<(f32, f32)>,
                      p0: (f32, f32),
                      c1: (f32, f32),
                      c2: (f32, f32),
                      p3: (f32, f32),
                      steps: usize| {
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let (pt, _) = eval_cubic_bezier(p0, c1, c2, p3, t);
            out.push(pt);
        }
    };

    let s0 = (0.00599f32, 0.15864f32);
    pts.push(s0);
    let e1 = (0.15158f32, 0.00627f32);
    push_cubic(&mut pts, s0, (-0.02364, 0.06456), (0.06169, -0.02474), e1, 16);
    let l1 = (0.87634f32, 0.25652f32);
    pts.push(l1);
    let e2 = (0.88794f32, 0.48095f32);
    push_cubic(&mut pts, l1, (0.97594, 0.29096), (0.98340, 0.43547), e2, 16);
    pts.push((0.59343, 0.62108));
    let l2 = (0.45955f32, 0.92925f32);
    pts.push(l2);
    let e3 = (0.24510f32, 0.91717f32);
    push_cubic(&mut pts, l2, (0.41611, 1.02925), (0.27801, 1.02146), e3, 16);
    pts
}

#[inline]
fn blend_premul_bgra(dst: &mut [u8], src_r: u8, src_g: u8, src_b: u8, src_a: u8) {
    if src_a == 0 {
        return;
    }
    let sa = src_a as u32;
    let inv_sa = 255 - sa;
    let sr = ((src_r as u32) * sa + 127) / 255;
    let sg = ((src_g as u32) * sa + 127) / 255;
    let sb = ((src_b as u32) * sa + 127) / 255;

    dst[0] = (sb + ((dst[0] as u32) * inv_sa + 127) / 255).min(255) as u8;
    dst[1] = (sg + ((dst[1] as u32) * inv_sa + 127) / 255).min(255) as u8;
    dst[2] = (sr + ((dst[2] as u32) * inv_sa + 127) / 255).min(255) as u8;
    dst[3] = (sa + ((dst[3] as u32) * inv_sa + 127) / 255).min(255) as u8;
}

#[inline]
fn point_in_poly(px: f32, py: f32, poly: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        let intersect =
            ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / ((yj - yi) + 1e-7) + xi);
        if intersect {
            inside = !inside;
        }
        j = i;
    }
    inside
}

#[inline]
fn dist_to_segment_sq(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let wx = px - ax;
    let wy = py - ay;
    let len_sq = vx * vx + vy * vy;
    if len_sq <= 1e-7 {
        return wx * wx + wy * wy;
    }
    let t = ((wx * vx + wy * vy) / len_sq).clamp(0.0, 1.0);
    let dx = px - (ax + t * vx);
    let dy = py - (ay + t * vy);
    dx * dx + dy * dy
}

fn min_dist_to_poly_edges_sq(px: f32, py: f32, poly: &[(f32, f32)]) -> f32 {
    let mut best = f32::MAX;
    for i in 0..poly.len() {
        let (ax, ay) = poly[i];
        let (bx, by) = poly[(i + 1) % poly.len()];
        let d2 = dist_to_segment_sq(px, py, ax, ay, bx, by);
        if d2 < best {
            best = d2;
        }
    }
    best
}

#[inline]
fn sample_fog_bilinear(fog: &[f32], size: usize, fx: f32, fy: f32) -> f32 {
    if fx < 0.0 || fy < 0.0 || fx >= (size - 1) as f32 || fy >= (size - 1) as f32 {
        return 0.0;
    }
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let a00 = fog[y0 * size + x0];
    let a10 = fog[y0 * size + x0 + 1];
    let a01 = fog[(y0 + 1) * size + x0];
    let a11 = fog[(y0 + 1) * size + x0 + 1];
    let top = a00 + (a10 - a00) * tx;
    let bot = a01 + (a11 - a01) * tx;
    top + (bot - top) * ty
}

pub fn render_cursor_sprite_bgra(
    size: usize,
    hotspot: f32,
    dpi_scale: f32,
    press_scale: f32,
    tilt_deg: f32,
    fog_field: &[f32],
    norm_outline: &[(f32, f32)],
    accent_rgb: (u8, u8, u8),
    master_opacity: f32,
) -> Vec<u8> {
    let mut buf = vec![0u8; size * size * 4];
    let op = master_opacity.clamp(0.0, 1.0);
    if op <= 0.004 || size == 0 {
        return buf;
    }

    let p_scale = press_scale.clamp(0.65, 1.15);
    let inv_p_scale = 1.0 / p_scale;
    let rad = tilt_deg.to_radians();
    let (sin_r, cos_r) = rad.sin_cos();

    if fog_field.len() == size * size {
        for y in 0..size {
            let dy = (y as f32 + 0.5) - hotspot;
            for x in 0..size {
                let dx = (x as f32 + 0.5) - hotspot;
                let sx = hotspot + (dx * cos_r + dy * sin_r) * inv_p_scale - 0.5;
                let sy = hotspot + (-dx * sin_r + dy * cos_r) * inv_p_scale - 0.5;
                let fa_f = sample_fog_bilinear(fog_field, size, sx, sy) * op;
                if fa_f >= (1.0 / 510.0) {
                    let fa = (fa_f * 255.0).round().clamp(0.0, 255.0) as u8;
                    let idx = (y * size + x) * 4;
                    blend_premul_bgra(
                        &mut buf[idx..idx + 4],
                        accent_rgb.0,
                        accent_rgb.1,
                        accent_rgb.2,
                        fa,
                    );
                }
            }
        }
    }

    let arrow_scale = 18.0 * dpi_scale * p_scale;
    let mut poly = Vec::with_capacity(norm_outline.len());
    let mut min_x = f32::MAX;
    let mut max_x = f32::MIN;
    let mut min_y = f32::MAX;
    let mut max_y = f32::MIN;

    for &(nx, ny) in norm_outline {
        let lx = nx * arrow_scale;
        let ly = ny * arrow_scale;
        let rx = lx * cos_r - ly * sin_r;
        let ry = lx * sin_r + ly * cos_r;
        let wx = hotspot + rx;
        let wy = hotspot + ry;
        min_x = min_x.min(wx);
        max_x = max_x.max(wx);
        min_y = min_y.min(wy);
        max_y = max_y.max(wy);
        poly.push((wx, wy));
    }

    let stroke_half = 1.0 * dpi_scale * p_scale;
    let stroke_half_sq = stroke_half * stroke_half;

    let x0 = ((min_x - stroke_half - 1.5).floor().max(0.0)) as usize;
    let x1 = ((max_x + stroke_half + 1.5).ceil().min(size as f32)) as usize;
    let y0 = ((min_y - stroke_half - 1.5).floor().max(0.0)) as usize;
    let y1 = ((max_y + stroke_half + 1.5).ceil().min(size as f32)) as usize;

    for y in y0..y1 {
        for x in x0..x1 {
            let mut fill_hits = 0u32;
            let mut stroke_hits = 0u32;
            for sy_i in 0..8 {
                let sy = y as f32 + (sy_i as f32 + 0.5) * 0.125;
                for sx_i in 0..8 {
                    let sx = x as f32 + (sx_i as f32 + 0.5) * 0.125;
                    if point_in_poly(sx, sy, &poly) {
                        fill_hits += 1;
                    }
                    if min_dist_to_poly_edges_sq(sx, sy, &poly) <= stroke_half_sq {
                        stroke_hits += 1;
                    }
                }
            }
            if fill_hits > 0 || stroke_hits > 0 {
                let idx = (y * size + x) * 4;
                if fill_hits > 0 {
                    let fa = ((fill_hits as f32 / 64.0) * 255.0 * op).round() as u8;
                    blend_premul_bgra(&mut buf[idx..idx + 4], 8, 8, 8, fa);
                }
                if stroke_hits > 0 {
                    let sa = ((stroke_hits as f32 / 64.0) * 204.0 * op).round() as u8;
                    blend_premul_bgra(&mut buf[idx..idx + 4], 255, 255, 255, sa);
                }
            }
        }
    }

    buf
}

#[inline]
pub fn eval_edge_gradient_alpha(norm_pos: f32) -> f32 {
    let t = norm_pos.clamp(0.0, 1.0);
    if t <= 0.18 {
        0.58 + (0.36 - 0.58) * (t / 0.18)
    } else if t <= 0.58 {
        0.36 + (0.12 - 0.36) * ((t - 0.18) / 0.40)
    } else {
        0.12 * (1.0 - (t - 0.58) / 0.42)
    }
}

#[inline]
pub fn eval_shimmer_gradient_alpha(norm_pos: f32) -> f32 {
    if norm_pos <= 0.0 || norm_pos >= 1.0 {
        0.0
    } else if norm_pos < 0.4 {
        norm_pos / 0.4
    } else if norm_pos <= 0.6 {
        1.0
    } else {
        (1.0 - norm_pos) / 0.4
    }
}

#[inline]
pub fn eval_edge_breath_multiplier(elapsed_s: f32) -> f32 {
    let cycle = (elapsed_s / 3.0).fract();
    let half = if cycle <= 0.5 {
        cycle * 2.0
    } else {
        (1.0 - cycle) * 2.0
    };
    let smooth = half * half * (3.0 - 2.0 * half);
    0.76 + 0.24 * smooth
}

#[inline]
pub fn sdf_rounded_rect(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    let out_d = qx.max(0.0).hypot(qy.max(0.0));
    let in_d = qx.max(qy).min(0.0);
    out_d + in_d - r
}

/// Software-blits a premultiplied BGRA sprite (`UpdateLayeredWindow` `AC_SRC_OVER`) onto `dst_bgra`.
pub fn blit_premul_bgra_layer(
    dst_bgra: &mut [u8],
    cap_x: i32,
    cap_y: i32,
    cap_w: u32,
    cap_h: u32,
    src_x: i32,
    src_y: i32,
    src_w: u32,
    src_h: u32,
    src_bgra: &[u8],
    source_alpha: u8,
) {
    if source_alpha == 0
        || cap_w == 0
        || cap_h == 0
        || src_w == 0
        || src_h == 0
        || dst_bgra.len() < (cap_w as usize) * (cap_h as usize) * 4
        || src_bgra.len() < (src_w as usize) * (src_h as usize) * 4
    {
        return;
    }
    let rel_x = src_x - cap_x;
    let rel_y = src_y - cap_y;
    let x0 = rel_x.max(0);
    let y0 = rel_y.max(0);
    let x1 = (rel_x + src_w as i32).min(cap_w as i32);
    let y1 = (rel_y + src_h as i32).min(cap_h as i32);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let sa_scale = source_alpha as u32;
    let cw = cap_w as usize;
    let sw = src_w as usize;
    for dy in y0..y1 {
        let sy = (dy - rel_y) as usize;
        let dst_row = (dy as usize) * cw * 4;
        let src_row = sy * sw * 4;
        for dx in x0..x1 {
            let sx = (dx - rel_x) as usize;
            let sidx = src_row + sx * 4;
            let raw_a = src_bgra[sidx + 3] as u32;
            if raw_a == 0 {
                continue;
            }
            let eff_a = (raw_a * sa_scale + 127) / 255;
            if eff_a == 0 {
                continue;
            }
            let sb = (src_bgra[sidx] as u32 * sa_scale + 127) / 255;
            let sg = (src_bgra[sidx + 1] as u32 * sa_scale + 127) / 255;
            let sr = (src_bgra[sidx + 2] as u32 * sa_scale + 127) / 255;
            let inv_a = 255 - eff_a;
            let didx = dst_row + (dx as usize) * 4;
            dst_bgra[didx] = (sb + (dst_bgra[didx] as u32 * inv_a + 127) / 255).min(255) as u8;
            dst_bgra[didx + 1] =
                (sg + (dst_bgra[didx + 1] as u32 * inv_a + 127) / 255).min(255) as u8;
            dst_bgra[didx + 2] =
                (sr + (dst_bgra[didx + 2] as u32 * inv_a + 127) / 255).min(255) as u8;
            dst_bgra[didx + 3] = 255;
        }
    }
}

#[cfg(windows)]
pub fn composite_live_overlay_onto_bgra(
    sid: u32,
    cap_x: i32,
    cap_y: i32,
    cap_w: u32,
    cap_h: u32,
    dst_bgra: &mut [u8],
) -> bool {
    win::composite_live_overlay(sid, cap_x, cap_y, cap_w, cap_h, dst_bgra)
}

#[cfg(not(windows))]
pub fn run_overlay_daemon_cli() -> i32 {
    1
}

#[cfg(windows)]
pub fn run_overlay_daemon_cli() -> i32 {
    win::run_daemon()
}

#[cfg(not(windows))]
pub fn notify_all_sessions_stop() {}

#[cfg(windows)]
pub fn notify_all_sessions_stop() {
    for sid in 1..=12 {
        client::notify_stop(sid);
    }
}

#[cfg(windows)]
#[allow(dead_code)]
pub mod client {
    use super::*;
    use std::net::UdpSocket;
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use std::thread;
    use std::time::Duration;

    const CREATE_NO_WINDOW_FLAG: u32 = 0x0800_0000;
    const DETACHED_PROCESS_FLAG: u32 = 0x0000_0008;

    fn overlay_disabled() -> bool {
        matches!(
            std::env::var("CUA_DISABLE_OVERLAY").ok().as_deref(),
            Some("1") | Some("true") | Some("TRUE")
        )
    }

    pub fn send_udp(sid: u32, payload: &Value) -> Option<Value> {
        if overlay_disabled() || sid == 0 {
            return None;
        }
        let sock = UdpSocket::bind("127.0.0.1:0").ok()?;
        let _ = sock.set_read_timeout(Some(Duration::from_millis(25)));
        let addr = format!("127.0.0.1:{}", overlay_udp_port(sid));
        let msg = payload.to_string();
        let _ = sock.send_to(msg.as_bytes(), &addr).ok()?;
        if payload.get("expectReply").and_then(|v| v.as_bool()).unwrap_or(false) {
            let mut buf = [0u8; 2048];
            if let Ok((n, _)) = sock.recv_from(&mut buf) {
                return serde_json::from_slice(&buf[..n]).ok();
            }
            None
        } else {
            Some(json!({ "sent": true }))
        }
    }

    pub fn ensure_overlay(sid: u32, hwnd: Option<isize>, title: Option<&str>) -> Result<(), String> {
        if overlay_disabled() || sid == 0 {
            return Ok(());
        }
        let ping = json!({
            "cmd": "ping",
            "expectReply": true,
            "hwnd": hwnd.unwrap_or(0),
            "title": title.unwrap_or(""),
        });
        if let Some(reply) = send_udp(sid, &ping) {
            if reply.get("escaped").and_then(|v| v.as_bool()).unwrap_or(false) {
                return Err(
                    "Computer Use was stopped by the user with the physical Escape key.".to_string(),
                );
            }
            return Ok(());
        }

        if let Ok(exe) = std::env::current_exe() {
            unsafe {
                use windows_sys::Win32::Foundation::SetHandleInformation;
                use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
                for h_id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
                    let h = GetStdHandle(h_id);
                    if !h.is_null() {
                        let _ = SetHandleInformation(h, 1, 0);
                    }
                }
            }
            crate::rdp::win_clear_std_inherit();
            let _ = Command::new(exe)
                .arg("--cua-overlay-daemon")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW_FLAG | DETACHED_PROCESS_FLAG)
                .spawn();
            for _ in 0..14 {
                thread::sleep(Duration::from_millis(20));
                if send_udp(sid, &ping).is_some() {
                    break;
                }
            }
        }
        Ok(())
    }

    pub fn notify_move(
        sid: u32,
        x: i32,
        y: i32,
        hwnd: Option<isize>,
        title: Option<&str>,
        wait_glide: bool,
    ) {
        if overlay_disabled() || sid == 0 {
            return;
        }
        let dur_ms = if wait_glide { 190u64 } else { 32u64 };
        let _ = send_udp(
            sid,
            &json!({
                "cmd": "move",
                "x": x,
                "y": y,
                "duration_ms": dur_ms,
                "hwnd": hwnd.unwrap_or(0),
                "title": title.unwrap_or(""),
            }),
        );
        if wait_glide {
            thread::sleep(Duration::from_millis(175));
        }
    }

    pub fn notify_press(sid: u32, x: i32, y: i32) {
        let _ = send_udp(sid, &json!({ "cmd": "press", "x": x, "y": y }));
    }

    pub fn notify_release(sid: u32, x: i32, y: i32) {
        let _ = send_udp(sid, &json!({ "cmd": "release", "x": x, "y": y }));
    }

    pub fn notify_ripple(sid: u32, x: i32, y: i32) {
        let _ = send_udp(sid, &json!({ "cmd": "impulse", "x": x, "y": y }));
    }

    pub fn notify_suppress_esc(sid: u32, ms: u64) {
        let _ = send_udp(sid, &json!({ "cmd": "suppress_esc", "ms": ms }));
    }

    pub fn notify_capture_visibility(sid: u32, visible: bool) {
        let _ = send_udp(
            sid,
            &json!({
                "cmd": if visible { "show_capture" } else { "hide_capture" },
                "expectReply": true,
            }),
        );
    }

    pub fn notify_stop(sid: u32) {
        let _ = send_udp(sid, &json!({ "cmd": "stop" }));
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::OsStr;
    use std::mem::{size_of, zeroed};
    use std::net::UdpSocket;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GetDC,
        GetDeviceCaps, GetMonitorInfoW, GetTextExtentPoint32W, GetTextFaceW, MonitorFromPoint,
        ReleaseDC, SelectObject, SetBkColor, SetBkMode, SetTextColor, TextOutW, AC_SRC_ALPHA,
        AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
        MONITORINFO, MONITOR_DEFAULTTOPRIMARY, OPAQUE, TRANSPARENT,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
        GetSystemMetrics, PeekMessageW, RegisterClassW, SetProcessDPIAware, SetWindowPos,
        ShowWindow, TranslateMessage, UpdateLayeredWindow, HWND_TOPMOST, MSG, PM_REMOVE,
        SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE,
        SW_SHOWNOACTIVATE, ULW_ALPHA, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    const GDI_LOGPIXELSX: i32 = 88;
    const GDI_ANTIALIASED_QUALITY: u32 = 4;

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn current_session_id() -> u32 {
        let mut sid: u32 = 0;
        unsafe {
            let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut sid);
        }
        sid
    }

    fn query_monitor_bounds(pt: POINT) -> (i32, i32, i32, i32) {
        unsafe {
            let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
            if !hmon.is_null() {
                let mut mi: MONITORINFO = zeroed();
                mi.cbSize = size_of::<MONITORINFO>() as u32;
                if GetMonitorInfoW(hmon, &mut mi) != 0 {
                    let mw = (mi.rcMonitor.right - mi.rcMonitor.left).max(640);
                    let mh = (mi.rcMonitor.bottom - mi.rcMonitor.top).max(480);
                    return (mi.rcMonitor.left, mi.rcMonitor.top, mw, mh);
                }
            }
            let sw = GetSystemMetrics(SM_CXSCREEN).max(1024);
            let sh = GetSystemMetrics(SM_CYSCREEN).max(720);
            (0, 0, sw, sh)
        }
    }

    fn query_screen_dpi() -> u32 {
        unsafe {
            let dc = GetDC(ptr::null_mut());
            if dc.is_null() {
                return 96;
            }
            let dpi = GetDeviceCaps(dc, GDI_LOGPIXELSX);
            ReleaseDC(ptr::null_mut(), dc);
            if dpi >= 96 { dpi as u32 } else { 96 }
        }
    }

    unsafe extern "system" fn overlay_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    unsafe fn register_overlay_class(class_name: &str) {
        let wide = to_wide(class_name);
        let hinst = GetModuleHandleW(ptr::null());
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(overlay_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: ptr::null_mut(),
            hCursor: ptr::null_mut(),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: wide.as_ptr(),
        };
        let _ = RegisterClassW(&wc);
    }

    unsafe fn create_layered_overlay(
        class_name: &str,
        win_title: &str,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    ) -> HWND {
        let cls_w = to_wide(class_name);
        let title_w = to_wide(win_title);
        let hinst = GetModuleHandleW(ptr::null());
        let ex_style = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE;
        let hwnd = CreateWindowExW(
            ex_style,
            cls_w.as_ptr(),
            title_w.as_ptr(),
            WS_POPUP,
            x,
            y,
            w,
            h,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            ptr::null(),
        );
        if !hwnd.is_null() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        hwnd
    }

    unsafe fn update_layered_bgra(
        hwnd: HWND,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        bgra: &[u8],
        source_alpha: u8,
    ) {
        if hwnd.is_null() || w <= 0 || h <= 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
            return;
        }
        let screen_dc = GetDC(ptr::null_mut());
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            if !screen_dc.is_null() {
                ReleaseDC(ptr::null_mut(), screen_dc);
            }
            return;
        }
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let hbmp: HBITMAP =
            CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
        if !hbmp.is_null() && !bits.is_null() {
            ptr::copy_nonoverlapping(
                bgra.as_ptr(),
                bits.cast::<u8>(),
                (w as usize) * (h as usize) * 4,
            );
            let old = SelectObject(mem_dc, hbmp);
            let pt_dst = POINT { x, y };
            let sz = SIZE { cx: w, cy: h };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: source_alpha,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                screen_dc,
                &pt_dst,
                &sz,
                mem_dc,
                &pt_src,
                0,
                &blend,
                ULW_ALPHA,
            );
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            SelectObject(mem_dc, old);
            DeleteObject(hbmp);
        }
        DeleteDC(mem_dc);
        if !screen_dc.is_null() {
            ReleaseDC(ptr::null_mut(), screen_dc);
        }
    }

    unsafe fn rasterize_dwrite_style_text(
        text: &str,
        font_dip_px: f32,
        weight: i32,
    ) -> (usize, usize, Vec<u8>) {
        let wide: Vec<u16> = OsStr::new(text).encode_wide().collect();
        if wide.is_empty() {
            return (1, 1, vec![0]);
        }
        let dc = CreateCompatibleDC(ptr::null_mut());
        let px_2x = (font_dip_px * 2.0).round().max(16.0) as i32;

        let mut hfont: *mut core::ffi::c_void = ptr::null_mut();
        let mut old_f: *mut core::ffi::c_void = ptr::null_mut();

        for family in ["Segoe UI Variable Text", "Segoe UI Variable", "Segoe UI"] {
            let face = to_wide(family);
            let candidate = CreateFontW(
                -px_2x,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                1,
                0,
                0,
                GDI_ANTIALIASED_QUALITY,
                0,
                face.as_ptr(),
            );
            if candidate.is_null() {
                continue;
            }
            let prev = SelectObject(dc, candidate as _);
            if old_f.is_null() {
                old_f = prev;
            }
            let mut realized_buf = [0u16; 64];
            let n = GetTextFaceW(dc, realized_buf.len() as i32, realized_buf.as_mut_ptr());
            let realized = if n > 0 {
                String::from_utf16_lossy(&realized_buf[..(n as usize).saturating_sub(1)])
            } else {
                String::new()
            };
            if family == "Segoe UI" || realized.starts_with("Segoe UI") {
                hfont = candidate;
                break;
            }
            SelectObject(dc, old_f);
            DeleteObject(candidate as _);
        }

        let mut sz_2x: SIZE = zeroed();
        let _ = GetTextExtentPoint32W(dc, wide.as_ptr(), wide.len() as i32, &mut sz_2x);
        let w2 = (sz_2x.cx.max(2) + 4) as usize;
        let h2 = (sz_2x.cy.max(2) + 4) as usize;
        let w = (w2 + 1) / 2;
        let h = (h2 + 1) / 2;

        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w2 as i32;
        bmi.bmiHeader.biHeight = -(h2 as i32);
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let hbmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
        let mut cov_full = vec![0u8; w * h];

        if !hbmp.is_null() && !bits.is_null() {
            ptr::write_bytes(bits.cast::<u8>(), 0, w2 * h2 * 4);
            let old_b = SelectObject(dc, hbmp);
            SetBkMode(dc, OPAQUE as i32);
            SetBkColor(dc, 0x0000_0000);
            SetTextColor(dc, 0x00FF_FFFF);
            let _ = TextOutW(dc, 2, 2, wide.as_ptr(), wide.len() as i32);
            SetBkMode(dc, TRANSPARENT as i32);

            let slice = std::slice::from_raw_parts(bits.cast::<u8>(), w2 * h2 * 4);
            for dy in 0..h {
                for dx in 0..w {
                    let mut sum = 0u32;
                    for oy in 0..2 {
                        let sy = (dy * 2 + oy).min(h2 - 1);
                        for ox in 0..2 {
                            let sx = (dx * 2 + ox).min(w2 - 1);
                            let p = (sy * w2 + sx) * 4;
                            let lum =
                                (slice[p] as u32 + slice[p + 1] as u32 + slice[p + 2] as u32) / 3;
                            sum += lum;
                        }
                    }
                    cov_full[dy * w + dx] = ((sum + 2) / 4).min(255) as u8;
                }
            }
            SelectObject(dc, old_b);
            DeleteObject(hbmp);
        }
        if !old_f.is_null() {
            SelectObject(dc, old_f);
        }
        if !hfont.is_null() {
            DeleteObject(hfont as _);
        }
        DeleteDC(dc);

        let mut min_x = w;
        let mut max_x = 0usize;
        for y in 0..h {
            for x in 0..w {
                if cov_full[y * w + x] > 4 {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                }
            }
        }
        if min_x > max_x {
            return (w, h, cov_full);
        }
        let trim_l = min_x.saturating_sub(1);
        let trim_r = (max_x + 1).min(w - 1);
        let tw = trim_r - trim_l + 1;
        let mut trimmed = vec![0u8; tw * h];
        for y in 0..h {
            for x in 0..tw {
                trimmed[y * tw + x] = cov_full[y * w + (trim_l + x)];
            }
        }
        (tw, h, trimmed)
    }

    fn build_static_edge_strip_bgra(
        w: usize,
        h: usize,
        dir: u8,
        edge_len: usize,
        accent_rgb: (u8, u8, u8),
    ) -> Vec<u8> {
        let mut buf = vec![0u8; w * h * 4];
        let span = edge_len.max(1) as f32;

        if dir == 0 || dir == 1 {
            for y in 0..h {
                let dy = if dir == 0 {
                    y as f32 + 0.5
                } else {
                    (h - 1 - y) as f32 + 0.5
                };
                let ay = eval_edge_gradient_alpha(dy / span);
                let row_off = y * w * 4;
                for x in 0..w {
                    let ax = if x < edge_len {
                        eval_edge_gradient_alpha((x as f32 + 0.5) / span)
                    } else if x >= w.saturating_sub(edge_len) {
                        eval_edge_gradient_alpha(((w - 1 - x) as f32 + 0.5) / span)
                    } else {
                        0.0
                    };
                    let a_comb = ay + ax * (1.0 - ay);
                    let a_u8 = (a_comb * 255.0).round().clamp(0.0, 255.0) as u8;
                    let o = row_off + x * 4;
                    blend_premul_bgra(
                        &mut buf[o..o + 4],
                        accent_rgb.0,
                        accent_rgb.1,
                        accent_rgb.2,
                        a_u8,
                    );
                }
            }
        } else {
            for x in 0..w {
                let dx = if dir == 2 {
                    x as f32 + 0.5
                } else {
                    (w - 1 - x) as f32 + 0.5
                };
                let ax = eval_edge_gradient_alpha(dx / span);
                let a_u8 = (ax * 255.0).round().clamp(0.0, 255.0) as u8;
                let mut px = [0u8; 4];
                blend_premul_bgra(&mut px, accent_rgb.0, accent_rgb.1, accent_rgb.2, a_u8);
                for y in 0..h {
                    let o = (y * w + x) * 4;
                    buf[o..o + 4].copy_from_slice(&px);
                }
            }
        }
        buf
    }

    struct PrebakedStatusCard {
        total_w: usize,
        total_h: usize,
        pill_w: usize,
        shadow_pad: usize,
        primary_x: usize,
        primary_y: usize,
        primary_w: usize,
        primary_h: usize,
        primary_cov: Vec<u8>,
        base_bgra: Vec<u8>,
        fg_solid_rgb: (u8, u8, u8),
        fg_muted_alpha: f32,
    }

    fn build_prebaked_status_card(
        using_str: &str,
        cancel_str: &str,
        dpi_scale: f32,
        palette: &OverlayPalette,
    ) -> PrebakedStatusCard {
        let font_px = 16.0 * dpi_scale;
        let (pw_txt, ph_txt, p_cov) =
            unsafe { rasterize_dwrite_style_text(using_str, font_px, 460) };
        let (cw_txt, ch_txt, c_cov) =
            unsafe { rasterize_dwrite_style_text(cancel_str, font_px, 460) };

        let pad_x = (16.0 * dpi_scale).round() as usize;
        let dot_gap = (12.0 * dpi_scale).round() as usize;
        let dot_diam = (4.0 * dpi_scale).round().max(2.0) as usize;
        let pill_h = (48.0 * dpi_scale).round() as usize;
        let shadow_pad = (18.0 * dpi_scale).ceil() as usize;
        let corner_r = 8.0 * dpi_scale;

        let pill_w = pad_x + pw_txt + dot_gap + dot_diam + dot_gap + cw_txt + pad_x;
        let total_w = pill_w + shadow_pad * 2;
        let total_h = pill_h + shadow_pad * 2;

        let cx = total_w as f32 * 0.5;
        let cy = total_h as f32 * 0.5;
        let hx = pill_w as f32 * 0.5;
        let hy = pill_h as f32 * 0.5;

        let mut mask = vec![0.0f32; total_w * total_h];
        for y in 0..total_h {
            let py = y as f32 + 0.5;
            for x in 0..total_w {
                let px = x as f32 + 0.5;
                let d = sdf_rounded_rect(px, py, cx, cy, hx, hy, corner_r);
                if d <= 0.5 {
                    mask[y * total_w + x] = (0.5 - d).clamp(0.0, 1.0);
                }
            }
        }
        let shadow_field = gaussian_blur_alpha_2d(&mask, total_w, total_h, 6.0 * dpi_scale);
        let shadow_rgb = palette.pill_shadow.to_rgb_u8();
        let bg_rgb = palette.pill_bg.to_rgb_u8();
        let fg_rgb = palette.fg_solid.to_rgb_u8();
        let cancel_rgb = palette.cancel_fg.to_rgb_u8();

        let mut base_bgra = vec![0u8; total_w * total_h * 4];

        for y in 0..total_h {
            let py = y as f32 + 0.5;
            for x in 0..total_w {
                let px = x as f32 + 0.5;
                let idx = (y * total_w + x) * 4;

                let sh_a = (shadow_field[y * total_w + x] * 0.62 * 255.0)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                if sh_a > 0 {
                    blend_premul_bgra(
                        &mut base_bgra[idx..idx + 4],
                        shadow_rgb.0,
                        shadow_rgb.1,
                        shadow_rgb.2,
                        sh_a,
                    );
                }

                let d_center = sdf_rounded_rect(px, py, cx, cy, hx, hy, corner_r);
                if d_center <= 1.2 {
                    let body_cov = if d_center <= -1.0 {
                        1.0
                    } else {
                        let mut hits = 0u32;
                        for sy in 0..4 {
                            let sp_y = y as f32 + (sy as f32 + 0.5) * 0.25;
                            for sx in 0..4 {
                                let sp_x = x as f32 + (sx as f32 + 0.5) * 0.25;
                                if sdf_rounded_rect(sp_x, sp_y, cx, cy, hx, hy, corner_r) <= 0.0 {
                                    hits += 1;
                                }
                            }
                        }
                        hits as f32 / 16.0
                    };
                    let body_a = (body_cov * 255.0).round() as u8;
                    blend_premul_bgra(
                        &mut base_bgra[idx..idx + 4],
                        bg_rgb.0,
                        bg_rgb.1,
                        bg_rgb.2,
                        body_a,
                    );
                }
            }
        }

        let dot_cx = (shadow_pad + pad_x + pw_txt + dot_gap) as f32 + (dot_diam as f32 * 0.5);
        let dot_cy = cy;
        let dot_r = dot_diam as f32 * 0.5;
        let dy0 = (dot_cy - dot_r - 2.0).floor().max(0.0) as usize;
        let dy1 = (dot_cy + dot_r + 2.0).ceil().min(total_h as f32) as usize;
        let dx0 = (dot_cx - dot_r - 2.0).floor().max(0.0) as usize;
        let dx1 = (dot_cx + dot_r + 2.0).ceil().min(total_w as f32) as usize;
        for y in dy0..dy1 {
            for x in dx0..dx1 {
                let d = (x as f32 + 0.5 - dot_cx).hypot(y as f32 + 0.5 - dot_cy);
                if d <= dot_r + 0.5 {
                    let cov = (dot_r + 0.5 - d).clamp(0.0, 1.0);
                    let da = (cov * 204.0).round() as u8;
                    let idx = (y * total_w + x) * 4;
                    blend_premul_bgra(
                        &mut base_bgra[idx..idx + 4],
                        fg_rgb.0,
                        fg_rgb.1,
                        fg_rgb.2,
                        da,
                    );
                }
            }
        }

        let cancel_x = shadow_pad + pad_x + pw_txt + dot_gap + dot_diam + dot_gap;
        let cancel_y = shadow_pad + pill_h.saturating_sub(ch_txt) / 2;
        for gy in 0..ch_txt {
            let py = cancel_y + gy;
            if py >= total_h {
                break;
            }
            for gx in 0..cw_txt {
                let px = cancel_x + gx;
                if px >= total_w {
                    break;
                }
                let cov = c_cov[gy * cw_txt + gx];
                if cov > 0 {
                    let idx = (py * total_w + px) * 4;
                    blend_premul_bgra(
                        &mut base_bgra[idx..idx + 4],
                        cancel_rgb.0,
                        cancel_rgb.1,
                        cancel_rgb.2,
                        cov,
                    );
                }
            }
        }

        let primary_x = shadow_pad + pad_x;
        let primary_y = shadow_pad + pill_h.saturating_sub(ph_txt) / 2;

        PrebakedStatusCard {
            total_w,
            total_h,
            pill_w,
            shadow_pad,
            primary_x,
            primary_y,
            primary_w: pw_txt,
            primary_h: ph_txt,
            primary_cov: p_cov,
            base_bgra,
            fg_solid_rgb: fg_rgb,
            fg_muted_alpha: palette.fg_muted.a,
        }
    }

    fn render_status_card_frame(card: &PrebakedStatusCard, elapsed_s: f32) -> Vec<u8> {
        let mut frame = card.base_bgra.clone();
        let phase = (elapsed_s / 2.0).fract();
        let pw_f = card.primary_w.max(1) as f32;
        let shimmer_w = (pw_f * 0.5).ceil().max(1.0);
        let shimmer_x0 = -shimmer_w + phase * (pw_f + shimmer_w);
        let base_alpha = 0.72 * card.fg_muted_alpha;

        for gx in 0..card.primary_w {
            let norm = (gx as f32 + 0.5 - shimmer_x0) / shimmer_w;
            let boost = eval_shimmer_gradient_alpha(norm);
            let col_alpha = base_alpha + (1.0 - base_alpha) * boost;

            for gy in 0..card.primary_h {
                let cov = card.primary_cov[gy * card.primary_w + gx];
                if cov > 0 {
                    let ta = ((cov as f32) * col_alpha).round().clamp(0.0, 255.0) as u8;
                    let py = card.primary_y + gy;
                    let px = card.primary_x + gx;
                    if py < card.total_h && px < card.total_w {
                        let idx = (py * card.total_w + px) * 4;
                        blend_premul_bgra(
                            &mut frame[idx..idx + 4],
                            card.fg_solid_rgb.0,
                            card.fg_solid_rgb.1,
                            card.fg_solid_rgb.2,
                            ta,
                        );
                    }
                }
            }
        }

        frame
    }

    pub fn composite_live_overlay(
        sid: u32,
        cap_x: i32,
        cap_y: i32,
        cap_w: u32,
        cap_h: u32,
        dst_bgra: &mut [u8],
    ) -> bool {
        let Some(snap) = client::send_udp(
            sid,
            &json!({
                "cmd": "snapshot",
                "expectReply": true,
            }),
        ) else {
            return false;
        };
        if !snap.get("active").and_then(|v| v.as_bool()).unwrap_or(false) {
            return false;
        }
        let dpi = snap.get("dpi").and_then(|v| v.as_u64()).unwrap_or(96) as u32;
        let mon_x = snap.get("mon_x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let mon_y = snap.get("mon_y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let screen_w = snap.get("screen_w").and_then(|v| v.as_i64()).unwrap_or(1920).max(640) as i32;
        let screen_h = snap.get("screen_h").and_then(|v| v.as_i64()).unwrap_or(1080).max(480) as i32;
        let cur_x = snap.get("cur_x").and_then(|v| v.as_f64()).unwrap_or(960.0) as f32;
        let cur_y = snap.get("cur_y").and_then(|v| v.as_f64()).unwrap_or(540.0) as f32;
        let press_scale = snap.get("press_scale").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32;
        let tilt = snap.get("tilt").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
        let elapsed_s = snap.get("elapsed_s").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32;
        let master_op = snap.get("master_op").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32;
        let using_text = snap
            .get("using_text")
            .and_then(|v| v.as_str())
            .unwrap_or(DEFAULT_USING_TEXT);
        let cancel_text = snap
            .get("cancel_text")
            .and_then(|v| v.as_str())
            .unwrap_or(DEFAULT_CANCEL_TEXT);
        let accent_hex = snap
            .get("accent_hex")
            .and_then(|v| v.as_str())
            .unwrap_or(DEFAULT_ACCENT_HEX);

        let palette = OverlayPalette::from_hex(accent_hex);
        let accent_rgb = palette.accent.to_rgb_u8();
        let (cursor_size, cursor_hotspot, dpi_scale) = cursor_metrics_for_dpi(dpi);
        let edge_len = (96.0 * dpi_scale)
            .round()
            .min(screen_w as f32 * 0.5)
            .min(screen_h as f32 * 0.5)
            .max(16.0) as i32;
        let side_h = (screen_h - edge_len * 2).max(1);

        let edge_alpha = (eval_edge_breath_multiplier(elapsed_s) * master_op * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8;
        let top_strip = build_static_edge_strip_bgra(
            screen_w as usize,
            edge_len as usize,
            0,
            edge_len as usize,
            accent_rgb,
        );
        let bot_strip = build_static_edge_strip_bgra(
            screen_w as usize,
            edge_len as usize,
            1,
            edge_len as usize,
            accent_rgb,
        );
        let left_strip = build_static_edge_strip_bgra(
            edge_len as usize,
            side_h as usize,
            2,
            edge_len as usize,
            accent_rgb,
        );
        let right_strip = build_static_edge_strip_bgra(
            edge_len as usize,
            side_h as usize,
            3,
            edge_len as usize,
            accent_rgb,
        );

        blit_premul_bgra_layer(
            dst_bgra,
            cap_x,
            cap_y,
            cap_w,
            cap_h,
            mon_x,
            mon_y,
            screen_w as u32,
            edge_len as u32,
            &top_strip,
            edge_alpha,
        );
        blit_premul_bgra_layer(
            dst_bgra,
            cap_x,
            cap_y,
            cap_w,
            cap_h,
            mon_x,
            mon_y + screen_h - edge_len,
            screen_w as u32,
            edge_len as u32,
            &bot_strip,
            edge_alpha,
        );
        blit_premul_bgra_layer(
            dst_bgra,
            cap_x,
            cap_y,
            cap_w,
            cap_h,
            mon_x,
            mon_y + edge_len,
            edge_len as u32,
            side_h as u32,
            &left_strip,
            edge_alpha,
        );
        blit_premul_bgra_layer(
            dst_bgra,
            cap_x,
            cap_y,
            cap_w,
            cap_h,
            mon_x + screen_w - edge_len,
            mon_y + edge_len,
            edge_len as u32,
            side_h as u32,
            &right_strip,
            edge_alpha,
        );

        let card = build_prebaked_status_card(using_text, cancel_text, dpi_scale, &palette);
        let pill_win_x = mon_x + ((screen_w - card.pill_w as i32) / 2) - card.shadow_pad as i32;
        let pill_win_y = mon_y + (56.0 * dpi_scale).round() as i32 - card.shadow_pad as i32;
        let pill_bgra = render_status_card_frame(&card, elapsed_s);
        let pill_alpha = (master_op * 255.0).round().clamp(0.0, 255.0) as u8;
        blit_premul_bgra_layer(
            dst_bgra,
            cap_x,
            cap_y,
            cap_w,
            cap_h,
            pill_win_x,
            pill_win_y,
            card.total_w as u32,
            card.total_h as u32,
            &pill_bgra,
            pill_alpha,
        );

        let fog_field = build_cursor_fog_field(cursor_size, cursor_hotspot, dpi_scale);
        let norm_outline = build_normalized_cursor_outline();
        let cursor_bgra = render_cursor_sprite_bgra(
            cursor_size,
            cursor_hotspot,
            dpi_scale,
            press_scale,
            tilt,
            &fog_field,
            &norm_outline,
            accent_rgb,
            master_op,
        );
        blit_premul_bgra_layer(
            dst_bgra,
            cap_x,
            cap_y,
            cap_w,
            cap_h,
            (cur_x - cursor_hotspot).round() as i32,
            (cur_y - cursor_hotspot).round() as i32,
            cursor_size as u32,
            cursor_size as u32,
            &cursor_bgra,
            255,
        );
        true
    }

    pub fn run_daemon() -> i32 {
        unsafe {
            let _ = SetProcessDPIAware();
        }
        let sid = current_session_id();
        if sid == 0 {
            return 1;
        }
        let Ok(sock) = UdpSocket::bind(format!("127.0.0.1:{}", overlay_udp_port(sid))) else {
            return 0;
        };
        let _ = sock.set_nonblocking(true);

        let idle_timeout_ms: u64 = std::env::var("CUA_OVERLAY_IDLE_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(22_000);

        let accent_hex = std::env::var("CUA_OVERLAY_ACCENT")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_ACCENT_HEX.to_string());
        let palette = OverlayPalette::from_hex(&accent_hex);
        let accent_rgb = palette.accent.to_rgb_u8();

        let dpi = query_screen_dpi();
        let (cursor_size, cursor_hotspot, dpi_scale) = cursor_metrics_for_dpi(dpi);
        let fog_field = build_cursor_fog_field(cursor_size, cursor_hotspot, dpi_scale);
        let norm_outline = build_normalized_cursor_outline();

        unsafe {
            register_overlay_class("CodexComputerUseDisplayOverlay");
            register_overlay_class("CodexComputerUseStatusPill");
            register_overlay_class("CodexComputerUseCursorOverlay");
        }

        let mut pt_init = POINT { x: 960, y: 540 };
        unsafe {
            let _ = GetCursorPos(&mut pt_init);
        }
        let (mut mon_x, mut mon_y, screen_w, screen_h) = query_monitor_bounds(pt_init);
        let edge_len = (96.0 * dpi_scale)
            .round()
            .min(screen_w as f32 * 0.5)
            .min(screen_h as f32 * 0.5)
            .max(16.0) as i32;
        let side_h = (screen_h - edge_len * 2).max(1);

        let top_strip = build_static_edge_strip_bgra(
            screen_w as usize,
            edge_len as usize,
            0,
            edge_len as usize,
            accent_rgb,
        );
        let bot_strip = build_static_edge_strip_bgra(
            screen_w as usize,
            edge_len as usize,
            1,
            edge_len as usize,
            accent_rgb,
        );
        let left_strip = build_static_edge_strip_bgra(
            edge_len as usize,
            side_h as usize,
            2,
            edge_len as usize,
            accent_rgb,
        );
        let right_strip = build_static_edge_strip_bgra(
            edge_len as usize,
            side_h as usize,
            3,
            edge_len as usize,
            accent_rgb,
        );

        let edge_top = unsafe {
            create_layered_overlay(
                "CodexComputerUseDisplayOverlay",
                "Codex Computer Use Display Overlay",
                mon_x,
                mon_y,
                screen_w,
                edge_len,
            )
        };
        let edge_bot = unsafe {
            create_layered_overlay(
                "CodexComputerUseDisplayOverlay",
                "Codex Computer Use Display Overlay",
                mon_x,
                mon_y + screen_h - edge_len,
                screen_w,
                edge_len,
            )
        };
        let edge_left = unsafe {
            create_layered_overlay(
                "CodexComputerUseDisplayOverlay",
                "Codex Computer Use Display Overlay",
                mon_x,
                mon_y + edge_len,
                edge_len,
                side_h,
            )
        };
        let edge_right = unsafe {
            create_layered_overlay(
                "CodexComputerUseDisplayOverlay",
                "Codex Computer Use Display Overlay",
                mon_x + screen_w - edge_len,
                mon_y + edge_len,
                edge_len,
                side_h,
            )
        };

        let using_str = std::env::var("CUA_OVERLAY_USING_TEXT")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_USING_TEXT.to_string());
        let cancel_str = std::env::var("CUA_OVERLAY_CANCEL_TEXT")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_CANCEL_TEXT.to_string());

        let status_card = build_prebaked_status_card(&using_str, &cancel_str, dpi_scale, &palette);
        let mut pill_win_x =
            mon_x + ((screen_w - status_card.pill_w as i32) / 2) - status_card.shadow_pad as i32;
        let mut pill_win_y =
            mon_y + (56.0 * dpi_scale).round() as i32 - status_card.shadow_pad as i32;

        let pill_hwnd = unsafe {
            create_layered_overlay(
                "CodexComputerUseStatusPill",
                "codex-computer-use-status-pill",
                pill_win_x,
                pill_win_y,
                status_card.total_w as i32,
                status_card.total_h as i32,
            )
        };
        let cursor_hwnd = unsafe {
            create_layered_overlay(
                "CodexComputerUseCursorOverlay",
                "Codex Computer Use Cursor Overlay",
                pt_init.x - cursor_hotspot as i32,
                pt_init.y - cursor_hotspot as i32,
                cursor_size as i32,
                cursor_size as i32,
            )
        };

        let all_hwnds = [edge_top, edge_bot, edge_left, edge_right, pill_hwnd, cursor_hwnd];

        let start_t = Instant::now();
        let mut last_activity = Instant::now();
        let mut exiting_since: Option<Instant> = None;
        let mut escaped_until: Option<Instant> = None;
        let mut suppress_esc_until = Instant::now();
        let mut capture_hidden = false;

        let mut cur_pos = (pt_init.x as f32, pt_init.y as f32);
        let mut anim_p0 = cur_pos;
        let mut anim_p1 = cur_pos;
        let mut anim_p2 = cur_pos;
        let mut anim_p3 = cur_pos;
        let mut anim_start = Instant::now();
        let mut anim_dur = Duration::from_millis(1);
        let mut moving = false;
        let mut smoothed_tilt = 0.0f32;

        let mut press_target_down = false;
        let mut press_hold_until: Option<Instant> = None;
        let mut scale_anim_from = 1.0f32;
        let mut scale_anim_to = 1.0f32;
        let mut scale_anim_start = Instant::now();
        let mut cur_press_scale = 1.0f32;

        let mut last_edge_alpha: u8 = 0;
        let mut frame_idx: u64 = 0;
        let mut udp_buf = [0u8; 4096];

        loop {
            unsafe {
                let mut msg: MSG = zeroed();
                while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            let now = Instant::now();
            if now > suppress_esc_until && exiting_since.is_none() {
                let esc_state = unsafe { GetAsyncKeyState(VK_ESCAPE as i32) };
                if (esc_state as u16 & 0x8000) != 0 {
                    escaped_until = Some(now + Duration::from_millis(2500));
                    exiting_since = Some(now);
                }
            }

            while let Ok((n, src_addr)) = sock.recv_from(&mut udp_buf) {
                if let Ok(v) = serde_json::from_slice::<Value>(&udp_buf[..n]) {
                    let cmd = v.get("cmd").and_then(|c| c.as_str()).unwrap_or("");
                    let expect_reply = v
                        .get("expectReply")
                        .and_then(|b| b.as_bool())
                        .unwrap_or(false);

                    match cmd {
                        "ping" => {
                            let is_esc = escaped_until.map(|u| now < u).unwrap_or(false);
                            if !is_esc {
                                last_activity = now;
                                if exiting_since.is_some() {
                                    exiting_since = None;
                                    escaped_until = None;
                                    if !capture_hidden {
                                        unsafe {
                                            for h in all_hwnds {
                                                if !h.is_null() {
                                                    let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                                                }
                                            }
                                        }
                                        last_edge_alpha = 0;
                                    }
                                }
                            }
                            if expect_reply {
                                let rep = json!({ "ok": true, "escaped": is_esc }).to_string();
                                let _ = sock.send_to(rep.as_bytes(), src_addr);
                            }
                        }
                        "move" => {
                            if escaped_until.map(|u| now < u).unwrap_or(false) {
                                continue;
                            }
                            last_activity = now;
                            exiting_since = None;
                            let tx = v
                                .get("x")
                                .and_then(|x| x.as_i64())
                                .unwrap_or(cur_pos.0 as i64)
                                as f32;
                            let ty = v
                                .get("y")
                                .and_then(|x| x.as_i64())
                                .unwrap_or(cur_pos.1 as i64)
                                as f32;
                            let dms = v
                                .get("duration_ms")
                                .and_then(|x| x.as_u64())
                                .unwrap_or(160)
                                .max(8);
                            anim_p0 = cur_pos;
                            anim_p3 = (tx, ty);
                            let (c1, c2) = build_cursor_bezier_controls(anim_p0, anim_p3);
                            anim_p1 = c1;
                            anim_p2 = c2;
                            anim_start = now;
                            anim_dur = Duration::from_millis(dms);
                            moving = true;
                        }
                        "drag_to" => {
                            if escaped_until.map(|u| now < u).unwrap_or(false) { continue; }
                            last_activity = now;
                            let tx = v
                                .get("x")
                                .and_then(|x| x.as_i64())
                                .unwrap_or(cur_pos.0 as i64)
                                as f32;
                            let ty = v
                                .get("y")
                                .and_then(|x| x.as_i64())
                                .unwrap_or(cur_pos.1 as i64)
                                as f32;
                            let dx = tx - cur_pos.0;
                            let dy = ty - cur_pos.1;
                            smoothed_tilt = smoothed_tilt * 0.62
                                + compute_motion_tilt_deg(dx * 35.0, dy * 35.0) * 0.38;
                            cur_pos = (tx, ty);
                            moving = false;
                            if !press_target_down {
                                press_target_down = true;
                                scale_anim_from = cur_press_scale;
                                scale_anim_to = 0.70;
                                scale_anim_start = now;
                            }
                        }
                        "press" => {
                            if escaped_until.map(|u| now < u).unwrap_or(false) { continue; }
                            last_activity = now;
                            if let (Some(tx), Some(ty)) = (
                                v.get("x").and_then(|x| x.as_i64()),
                                v.get("y").and_then(|x| x.as_i64()),
                            ) {
                                cur_pos = (tx as f32, ty as f32);
                                moving = false;
                            }
                            press_target_down = true;
                            press_hold_until = Some(now + Duration::from_millis(90));
                            scale_anim_from = cur_press_scale;
                            scale_anim_to = 0.70;
                            scale_anim_start = now;
                        }
                        "release" => {
                            if escaped_until.map(|u| now < u).unwrap_or(false) { continue; }
                            last_activity = now;
                            if let (Some(tx), Some(ty)) = (
                                v.get("x").and_then(|x| x.as_i64()),
                                v.get("y").and_then(|x| x.as_i64()),
                            ) {
                                cur_pos = (tx as f32, ty as f32);
                                moving = false;
                            }
                            press_target_down = false;
                            if press_hold_until.map(|u| now >= u).unwrap_or(true) {
                                press_hold_until = None;
                                scale_anim_from = cur_press_scale;
                                scale_anim_to = 1.00;
                                scale_anim_start = now;
                            }
                        }
                        "impulse" | "ripple" => {
                            if escaped_until.map(|u| now < u).unwrap_or(false) { continue; }
                            last_activity = now;
                            if let (Some(tx), Some(ty)) = (
                                v.get("x").and_then(|x| x.as_i64()),
                                v.get("y").and_then(|x| x.as_i64()),
                            ) {
                                cur_pos = (tx as f32, ty as f32);
                                moving = false;
                            }
                            press_target_down = false;
                            press_hold_until = Some(now + Duration::from_millis(85));
                            scale_anim_from = cur_press_scale;
                            scale_anim_to = 0.70;
                            scale_anim_start = now;
                        }
                        "suppress_esc" => {
                            let ms = v.get("ms").and_then(|x| x.as_u64()).unwrap_or(450);
                            suppress_esc_until = now + Duration::from_millis(ms);
                        }
                        "hide_capture" => {
                            capture_hidden = true;
                            unsafe {
                                for h in all_hwnds {
                                    if !h.is_null() {
                                        let _ = ShowWindow(h, SW_HIDE);
                                    }
                                }
                            }
                            if expect_reply {
                                let _ = sock.send_to(b"{\"ok\":true}", src_addr);
                            }
                        }
                        "show_capture" => {
                            capture_hidden = false;
                            unsafe {
                                for h in all_hwnds {
                                    if !h.is_null() {
                                        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                                    }
                                }
                            }
                            last_edge_alpha = 0;
                            if expect_reply {
                                let _ = sock.send_to(b"{\"ok\":true}", src_addr);
                            }
                        }
                        "snapshot" => {
                            if expect_reply {
                                let el_s = now.duration_since(start_t).as_secs_f32();
                                let en_op = (el_s / 0.18).clamp(0.0, 1.0);
                                let ex_op = exiting_since
                                    .map(|ex| (1.0 - now.duration_since(ex).as_secs_f32() / 0.24).clamp(0.0, 1.0))
                                    .unwrap_or(1.0);
                                let m_op = en_op * ex_op;
                                let rep = json!({
                                    "ok": true,
                                    "active": !capture_hidden && m_op > 0.01,
                                    "dpi": dpi,
                                    "mon_x": mon_x,
                                    "mon_y": mon_y,
                                    "screen_w": screen_w,
                                    "screen_h": screen_h,
                                    "cur_x": cur_pos.0,
                                    "cur_y": cur_pos.1,
                                    "press_scale": cur_press_scale,
                                    "tilt": smoothed_tilt,
                                    "elapsed_s": el_s,
                                    "master_op": m_op,
                                    "using_text": using_str,
                                    "cancel_text": cancel_str,
                                    "accent_hex": accent_hex,
                                })
                                .to_string();
                                let _ = sock.send_to(rep.as_bytes(), src_addr);
                            }
                        }
                        "stop" => {
                            escaped_until = None;
                            if exiting_since.is_none() {
                                exiting_since = Some(now);
                            }
                        }
                        _ => {}
                    }
                }
            }

            if !press_target_down {
                if let Some(hold_u) = press_hold_until {
                    if now >= hold_u {
                        press_hold_until = None;
                        scale_anim_from = cur_press_scale;
                        scale_anim_to = 1.00;
                        scale_anim_start = now;
                    }
                }
            }

            if exiting_since.is_none()
                && now.duration_since(last_activity).as_millis() as u64 > idle_timeout_ms
            {
                exiting_since = Some(now);
            }

            let elapsed_s = now.duration_since(start_t).as_secs_f32();
            let enter_op = (elapsed_s / 0.18).clamp(0.0, 1.0);
            let exit_op = if let Some(ex) = exiting_since {
                let d = now.duration_since(ex).as_secs_f32();
                if d >= 0.24 {
                    if escaped_until.map(|u| now < u).unwrap_or(false) {
                        unsafe {
                            for h in all_hwnds {
                                if !h.is_null() {
                                    let _ = ShowWindow(h, SW_HIDE);
                                }
                            }
                        }
                        std::thread::sleep(Duration::from_millis(16));
                        continue;
                    }
                    break;
                }
                (1.0 - d / 0.24).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let master_op = enter_op * exit_op;

            if !capture_hidden {
                let mut inst_tilt = 0.0f32;
                if moving {
                    let raw_t = (now.duration_since(anim_start).as_secs_f32()
                        / anim_dur.as_secs_f32())
                    .clamp(0.0, 1.0);
                    let eased = 1.0 - (1.0 - raw_t).powi(3);
                    let (pos, vel) = eval_cubic_bezier(anim_p0, anim_p1, anim_p2, anim_p3, eased);
                    cur_pos = pos;
                    if raw_t < 1.0 {
                        inst_tilt = compute_motion_tilt_deg(vel.0, vel.1) * (1.0 - raw_t * 0.55);
                    } else {
                        moving = false;
                    }
                } else if now.duration_since(last_activity).as_millis() > 260 && !press_target_down
                {
                    let mut os_pt = POINT { x: 0, y: 0 };
                    if unsafe { GetCursorPos(&mut os_pt) } != 0 {
                        cur_pos.0 += (os_pt.x as f32 - cur_pos.0) * 0.35;
                        cur_pos.1 += (os_pt.y as f32 - cur_pos.1) * 0.35;
                    }
                }
                smoothed_tilt = smoothed_tilt * 0.62 + inst_tilt * 0.38;
                if smoothed_tilt.abs() < 0.05 {
                    smoothed_tilt = 0.0;
                }

                let sc_t =
                    (now.duration_since(scale_anim_start).as_secs_f32() / 0.55).clamp(0.0, 1.0);
                let sc_eased = 1.0 - (1.0 - sc_t).powi(3);
                cur_press_scale = scale_anim_from + (scale_anim_to - scale_anim_from) * sc_eased;

                let (nmx, nmy, nmw, nmh) = query_monitor_bounds(POINT {
                    x: cur_pos.0.round() as i32,
                    y: cur_pos.1.round() as i32,
                });
                if (nmx != mon_x || nmy != mon_y) && nmw == screen_w && nmh == screen_h {
                    mon_x = nmx;
                    mon_y = nmy;
                    pill_win_x = mon_x + ((screen_w - status_card.pill_w as i32) / 2)
                        - status_card.shadow_pad as i32;
                    pill_win_y = mon_y + (56.0 * dpi_scale).round() as i32
                        - status_card.shadow_pad as i32;
                    last_edge_alpha = 0;
                }

                let breath_mult = eval_edge_breath_multiplier(elapsed_s);
                let edge_alpha =
                    (breath_mult * master_op * 255.0).round().clamp(0.0, 255.0) as u8;
                if edge_alpha != last_edge_alpha || frame_idx == 0 {
                    last_edge_alpha = edge_alpha;
                    unsafe {
                        update_layered_bgra(
                            edge_top,
                            mon_x,
                            mon_y,
                            screen_w,
                            edge_len,
                            &top_strip,
                            edge_alpha,
                        );
                        update_layered_bgra(
                            edge_bot,
                            mon_x,
                            mon_y + screen_h - edge_len,
                            screen_w,
                            edge_len,
                            &bot_strip,
                            edge_alpha,
                        );
                        update_layered_bgra(
                            edge_left,
                            mon_x,
                            mon_y + edge_len,
                            edge_len,
                            side_h,
                            &left_strip,
                            edge_alpha,
                        );
                        update_layered_bgra(
                            edge_right,
                            mon_x + screen_w - edge_len,
                            mon_y + edge_len,
                            edge_len,
                            side_h,
                            &right_strip,
                            edge_alpha,
                        );
                    }
                }

                if frame_idx % 2 == 0 {
                    let pill_bgra = render_status_card_frame(&status_card, elapsed_s);
                    let pill_alpha = (master_op * 255.0).round().clamp(0.0, 255.0) as u8;
                    unsafe {
                        update_layered_bgra(
                            pill_hwnd,
                            pill_win_x,
                            pill_win_y,
                            status_card.total_w as i32,
                            status_card.total_h as i32,
                            &pill_bgra,
                            pill_alpha,
                        );
                    }
                }

                let cursor_bgra = render_cursor_sprite_bgra(
                    cursor_size,
                    cursor_hotspot,
                    dpi_scale,
                    cur_press_scale,
                    smoothed_tilt,
                    &fog_field,
                    &norm_outline,
                    accent_rgb,
                    master_op,
                );
                unsafe {
                    update_layered_bgra(
                        cursor_hwnd,
                        (cur_pos.0 - cursor_hotspot).round() as i32,
                        (cur_pos.1 - cursor_hotspot).round() as i32,
                        cursor_size as i32,
                        cursor_size as i32,
                        &cursor_bgra,
                        255,
                    );
                }
            }

            frame_idx = frame_idx.wrapping_add(1);
            std::thread::sleep(Duration::from_millis(16));
        }

        unsafe {
            for h in all_hwnds {
                if !h.is_null() {
                    let _ = DestroyWindow(h);
                }
            }
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_oklab_palette_exact_default_accent() {
        let pal = OverlayPalette::from_hex(DEFAULT_ACCENT_HEX);
        assert_eq!(pal.accent.to_rgb_u8(), (51, 156, 255));
        let bg = pal.pill_bg.to_rgb_u8();
        assert_eq!(bg.0, 0);
        assert!((bg.1 as i32 - 115).abs() <= 1);
        assert!((bg.2 as i32 - 210).abs() <= 1);
        let c_bg = wcag_contrast_ratio(pal.fg_solid, pal.pill_bg);
        assert!(c_bg >= 4.79 && c_bg <= 4.82, "unexpected contrast: {c_bg}");
        let c_muted = wcag_contrast_ratio(pal.fg_muted, pal.pill_bg);
        assert!(
            c_muted >= 4.49 && c_muted <= 4.52,
            "unexpected muted contrast: {c_muted}"
        );
        let sh = pal.pill_shadow.to_rgb_u8();
        assert!((sh.0 as i32 - 175).abs() <= 1 && (sh.1 as i32 - 222).abs() <= 1 && sh.2 == 255);
    }

    #[test]
    fn test_cursor_metrics_and_exact_dart_sprite() {
        let (sz, hs, sc) = cursor_metrics_for_dpi(96);
        assert_eq!(sz, 126);
        assert!((hs - 59.0).abs() < 1e-4);
        assert!((sc - 1.0).abs() < 1e-4);

        let pal = OverlayPalette::from_hex(DEFAULT_ACCENT_HEX);
        let fog = build_cursor_fog_field(sz, hs, sc);
        let outline = build_normalized_cursor_outline();
        assert_eq!(outline.len(), 52);

        let sprite = render_cursor_sprite_bgra(
            sz,
            hs,
            sc,
            1.0,
            0.0,
            &fog,
            &outline,
            pal.accent.to_rgb_u8(),
            1.0,
        );
        assert_eq!(sprite.len(), sz * sz * 4);

        let mut dark_core_px = 0usize;
        let mut sky_fog_px = 0usize;
        for px in sprite.chunks_exact(4) {
            assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
            if px[3] == 255 && px[0] <= 12 && px[1] <= 12 && px[2] <= 12 {
                dark_core_px += 1;
            } else if px[3] > 15 && px[0] > px[2] {
                sky_fog_px += 1;
            }
        }
        assert!(
            dark_core_px > 60,
            "expected dark #080808 interior pixels, got {dark_core_px}"
        );
        assert!(
            sky_fog_px > 1200,
            "expected sigma=16 #339CFF Gaussian fog cloud, got {sky_fog_px}"
        );
    }

    #[test]
    fn test_edge_and_shimmer_gradients_and_breath() {
        assert!((eval_edge_gradient_alpha(0.0) - 0.58).abs() < 1e-5);
        assert!((eval_edge_gradient_alpha(0.18) - 0.36).abs() < 1e-5);
        assert!((eval_edge_gradient_alpha(0.58) - 0.12).abs() < 1e-5);
        assert!((eval_edge_gradient_alpha(1.0) - 0.0).abs() < 1e-5);

        assert!((eval_shimmer_gradient_alpha(0.0) - 0.0).abs() < 1e-5);
        assert!((eval_shimmer_gradient_alpha(0.5) - 1.0).abs() < 1e-5);
        assert!((eval_shimmer_gradient_alpha(1.0) - 0.0).abs() < 1e-5);

        assert!((eval_edge_breath_multiplier(0.0) - 0.76).abs() < 1e-4);
        assert!((eval_edge_breath_multiplier(1.5) - 1.00).abs() < 1e-4);
    }

    #[test]
    fn test_cubic_bezier_and_overlay_port() {
        assert_eq!(DEFAULT_USING_TEXT, "Cua is using your computer");
        assert_eq!(DEFAULT_CANCEL_TEXT, "Esc to cancel");
        let p0 = (100.0, 200.0);
        let p3 = (500.0, 400.0);
        let (p1, p2) = build_cursor_bezier_controls(p0, p3);
        let (mid, vel) = eval_cubic_bezier(p0, p1, p2, p3, 0.5);
        assert!((mid.0 - 300.0).hypot(mid.1 - 300.0) > 1.0);
        let tilt = compute_motion_tilt_deg(vel.0, vel.1);
        assert!(tilt.abs() <= 20.0);
        assert!(is_cua_overlay_class("CodexComputerUseCursorOverlay"));
        assert!(!is_cua_overlay_class("Chrome_WidgetWin_1"));
        assert!(sdf_rounded_rect(50.0, 50.0, 50.0, 50.0, 20.0, 10.0, 4.0) < 0.0); assert_eq!(OverlayPalette::from_hex(DEFAULT_ACCENT_HEX).cancel_fg.to_rgb_u8(), (255, 255, 255)); assert_eq!(overlay_udp_port(2), 49722);
    }

    #[test]
    fn test_blit_premul_bgra_layer() {
        let mut dst = vec![255u8; 4 * 4 * 4]; // 4x4 white canvas
        // 2x2 premultiplied 50% sky-blue sprite (#339CFF -> R=51,G=156,B=255 at a=128)
        let sprite = [
            128, 78, 26, 128, 128, 78, 26, 128,
            128, 78, 26, 128, 128, 78, 26, 128,
        ];
        blit_premul_bgra_layer(&mut dst, 0, 0, 4, 4, 1, 1, 2, 2, &sprite, 255);
        let center_idx = (1 * 4 + 1) * 4;
        assert_eq!(dst[center_idx], 255); // B stays 255
        assert!((dst[center_idx + 1] as i32 - 205).abs() <= 2); // G blended
        assert!((dst[center_idx + 2] as i32 - 153).abs() <= 2); // R blended
        assert_eq!(dst[0], 255);
        assert_eq!(dst[2], 255); // corner untouched
    }
}
