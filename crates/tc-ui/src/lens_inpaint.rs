//! Pure-Rust Google Lens-grade screen translation analysis and inpainting engine.
//!
//! Provides ClearType-aware glyph segmentation, directional + harmonic diffusion
//! background inpainting, core-stroke typography style extraction, proportional
//! multi-line text redistribution, and obstacle-aware zero-collision clearance.

use crate::capture_overlay::OverlaySnapshot;
use crate::d2d_shared::DipRect;
use crate::theme::Color;
use crate::win32_host::sample_snapshot_rgb;

const DEFAULT_BG_RGB: [u8; 3] = [24, 24, 28];
const DEFAULT_FG_RGB: [u8; 3] = [248, 250, 252];
const FALLBACK_DARK_INK: [u8; 3] = [20, 20, 24];
const FALLBACK_LIGHT_INK: [u8; 3] = [248, 250, 252];
const MAX_INPAINT_DIM: i32 = 4096;
const MAX_ANALYSIS_PIXELS: usize = 250_000;
const SOR_OMEGA: f32 = 1.72;
const SOR_SWEEPS: usize = 12;
const CLEARANCE_MARGIN_PX: f32 = 4.0;
const MONITOR_INSET_PX: f32 = 4.0;
const RAYCAST_EDGE_DIST: f32 = 32.0;

/// Axis-aligned bounding rectangle of a single OCR text line in snapshot pixel space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LensLineRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

/// Inferred horizontal alignment for a translated text block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LensTextAlignment {
    Left,
    Center,
    Right,
}

/// Inferred font weight bucket derived from core-stroke density and stem thickness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LensFontWeight {
    Normal,
    SemiBold,
    Bold,
}

/// Local background complexity classification guiding inpainting strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundRegime {
    Flat,
    Gradient,
    Complex,
}

/// Extracted typography and background style for a single text block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockStyle {
    pub bg_rgb: [u8; 3],
    pub fg_rgb: [u8; 3],
    pub weight: LensFontWeight,
    pub alignment: LensTextAlignment,
    pub regime: BackgroundRegime,
}

/// Maximum safe expansion rectangle for rendering translated text without overlapping
/// neighboring blocks or crossing high-contrast UI borders.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClearanceBounds {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

#[derive(Debug, Clone, Copy)]
struct IntRect {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

#[derive(Debug, Clone, Copy)]
struct BgPlane {
    cx: f64,
    cy: f64,
    a: [f64; 3],
    b: [f64; 3],
    c: [f64; 3],
}

impl BgPlane {
    #[inline]
    fn constant(rgb: [u8; 3]) -> Self {
        Self {
            cx: 0.0,
            cy: 0.0,
            a: [f64::from(rgb[0]), f64::from(rgb[1]), f64::from(rgb[2])],
            b: [0.0; 3],
            c: [0.0; 3],
        }
    }

    #[inline]
    fn eval(&self, x: i32, y: i32) -> [f32; 3] {
        let dx = f64::from(x) - self.cx;
        let dy = f64::from(y) - self.cy;
        [
            (self.a[0] + self.b[0] * dx + self.c[0] * dy).clamp(0.0, 255.0) as f32,
            (self.a[1] + self.b[1] * dx + self.c[1] * dy).clamp(0.0, 255.0) as f32,
            (self.a[2] + self.b[2] * dx + self.c[2] * dy).clamp(0.0, 255.0) as f32,
        ]
    }
}

#[derive(Debug, Clone, Copy)]
struct PerimeterAnalysis {
    bg_rgb: [u8; 3],
    plane: BgPlane,
    sigma_res: f32,
    regime: BackgroundRegime,
}

#[inline]
fn default_block_style() -> BlockStyle {
    BlockStyle {
        bg_rgb: DEFAULT_BG_RGB,
        fg_rgb: DEFAULT_FG_RGB,
        weight: LensFontWeight::Normal,
        alignment: LensTextAlignment::Left,
        regime: BackgroundRegime::Flat,
    }
}

#[inline]
fn snapshot_dims(snapshot: &OverlaySnapshot) -> Option<(i32, i32)> {
    let w = i32::try_from(snapshot.width).ok()?;
    let h = i32::try_from(snapshot.height).ok()?;
    if w <= 0 || h <= 0 {
        return None;
    }
    let expected = (snapshot.width as usize)
        .checked_mul(snapshot.height as usize)?
        .checked_mul(4)?;
    if snapshot.bgra.len() < expected {
        return None;
    }
    Some((w, h))
}

#[inline]
fn sanitize_int_rect(x0: f32, y0: f32, x1: f32, y1: f32, w: i32, h: i32) -> Option<IntRect> {
    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return None;
    }
    let min_x = x0.min(x1);
    let max_x = x0.max(x1);
    let min_y = y0.min(y1);
    let max_y = y0.max(y1);
    if max_x <= 0.0 || min_x >= w as f32 || max_y <= 0.0 || min_y >= h as f32 {
        return None;
    }
    let max_xi = (w - 1) as f32;
    let max_yi = (h - 1) as f32;
    let ix0 = (min_x.floor().clamp(0.0, max_xi) as i32).clamp(0, w - 1);
    let iy0 = (min_y.floor().clamp(0.0, max_yi) as i32).clamp(0, h - 1);
    let ix1 = (max_x.ceil().clamp(ix0 as f32, max_xi) as i32).clamp(ix0, w - 1);
    let iy1 = (max_y.ceil().clamp(iy0 as f32, max_yi) as i32).clamp(iy0, h - 1);
    Some(IntRect {
        x0: ix0,
        y0: iy0,
        x1: ix1,
        y1: iy1,
    })
}

#[inline]
fn median_u8(values: &mut [u8]) -> u8 {
    if values.is_empty() {
        return 0;
    }
    let mid = values.len() / 2;
    let (_, median, _) = values.select_nth_unstable(mid);
    *median
}

#[inline]
fn rgb_distance_l2(a: [u8; 3], b: [u8; 3]) -> f32 {
    let dr = f32::from(a[0]) - f32::from(b[0]);
    let dg = f32::from(a[1]) - f32::from(b[1]);
    let db = f32::from(a[2]) - f32::from(b[2]);
    (dr * dr + dg * dg + db * db).sqrt()
}

#[inline]
fn cleartype_residual(rgb: [u8; 3], bg: [f32; 3]) -> f32 {
    let dr = (f32::from(rgb[0]) - bg[0]).abs();
    let dg = (f32::from(rgb[1]) - bg[1]).abs();
    let db = (f32::from(rgb[2]) - bg[2]).abs();
    let l2 = (dr * dr + dg * dg + db * db).sqrt();
    let linf = dr.max(dg).max(db);
    // Boost single-channel ClearType R/B subpixel fringes above scalar L2.
    l2.max(1.45 * linf)
}

/// 1D Otsu threshold on a 256-bin histogram of quantized residuals (`0..=255`).
/// Averages tied maximizing thresholds so clean bimodal UI histograms split at the midpoint.
fn otsu_threshold(hist: &[u32; 256], total: u32) -> f32 {
    if total == 0 {
        return 0.0;
    }
    let total_f = f64::from(total);
    let mut sum_all = 0.0_f64;
    for (i, &count) in hist.iter().enumerate() {
        sum_all += (i as f64) * f64::from(count);
    }

    let mut w_bg = 0.0_f64;
    let mut sum_bg = 0.0_f64;
    let mut max_var = 0.0_f64;
    let mut best_first: Option<usize> = None;
    let mut best_last: usize = 0;

    for (t, &count) in hist.iter().enumerate().take(255) {
        w_bg += f64::from(count);
        if w_bg <= 0.0 {
            continue;
        }
        let w_fg = total_f - w_bg;
        if w_fg <= 0.0 {
            break;
        }
        sum_bg += (t as f64) * f64::from(count);
        let m_bg = sum_bg / w_bg;
        let m_fg = (sum_all - sum_bg) / w_fg;
        let diff = m_bg - m_fg;
        let between_var = w_bg * w_fg * diff * diff;
        if between_var <= 0.0 {
            continue;
        }
        if between_var > max_var * (1.0 + 1e-9) + 1e-9 {
            max_var = between_var;
            best_first = Some(t);
            best_last = t;
        } else if (between_var - max_var).abs() <= max_var * 1e-9 + 1e-9 {
            best_last = t;
        }
    }

    match best_first {
        Some(first) => ((first + best_last) as f32) * 0.5,
        None => 0.0,
    }
}

/// Solve a 3x3 symmetric positive-definite normal system `M * x = rhs`.
fn solve_3x3(m: [[f64; 3]; 3], rhs: [f64; 3]) -> Option<[f64; 3]> {
    let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    if !det.is_finite() || det.abs() < 1e-6 {
        return None;
    }
    let inv_det = 1.0 / det;
    let det0 = rhs[0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (rhs[1] * m[2][2] - m[1][2] * rhs[2])
        + m[0][2] * (rhs[1] * m[2][1] - m[1][1] * rhs[2]);
    let det1 = m[0][0] * (rhs[1] * m[2][2] - m[1][2] * rhs[2])
        - rhs[0] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * rhs[2] - rhs[1] * m[2][0]);
    let det2 = m[0][0] * (m[1][1] * rhs[2] - rhs[1] * m[2][1])
        - m[0][1] * (m[1][0] * rhs[2] - rhs[1] * m[2][0])
        + rhs[0] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    let sol = [det0 * inv_det, det1 * inv_det, det2 * inv_det];
    if sol.iter().all(|v| v.is_finite()) {
        Some(sol)
    } else {
        None
    }
}

fn point_in_other_rect(x: i32, y: i32, rects: &[IntRect], self_idx: Option<usize>) -> bool {
    for (idx, r) in rects.iter().enumerate() {
        if self_idx == Some(idx) {
            continue;
        }
        if x >= r.x0 && x <= r.x1 && y >= r.y0 && y <= r.y1 {
            return true;
        }
    }
    false
}

fn collect_perimeter_points(
    snapshot: &OverlaySnapshot,
    rect: IntRect,
    w: i32,
    h: i32,
    exclude_rects: &[IntRect],
    self_idx: Option<usize>,
) -> Vec<(i32, i32, [u8; 3])> {
    let left = rect.x0.saturating_sub(2).clamp(0, w - 1);
    let top = rect.y0.saturating_sub(2).clamp(0, h - 1);
    let right = rect.x1.saturating_add(2).clamp(left, w - 1);
    let bottom = rect.y1.saturating_add(2).clamp(top, h - 1);

    let span_x = (right - left).max(0);
    let span_y = (bottom - top).max(0);
    let step_x = (span_x / 256).max(1);
    let step_y = (span_y / 256).max(1);

    let mut all_samples = Vec::new();
    let mut filtered_samples = Vec::new();

    let mut push_pt = |x: i32, y: i32| {
        if let Some(rgb) = sample_snapshot_rgb(snapshot, x, y) {
            all_samples.push((x, y, rgb));
            if exclude_rects.is_empty() || !point_in_other_rect(x, y, exclude_rects, self_idx) {
                filtered_samples.push((x, y, rgb));
            }
        }
    };

    let mut x = left;
    while x <= right {
        push_pt(x, top);
        let Some(next) = x.checked_add(step_x) else {
            break;
        };
        x = next;
    }
    if bottom > top {
        let mut y = top.saturating_add(step_y);
        while y <= bottom {
            push_pt(right, y);
            let Some(next) = y.checked_add(step_y) else {
                break;
            };
            y = next;
        }
    }
    if bottom > top && right > left {
        let mut x = right.saturating_sub(step_x);
        while x >= left {
            push_pt(x, bottom);
            let Some(next) = x.checked_sub(step_x) else {
                break;
            };
            x = next;
        }
    }
    if right > left && bottom > top + step_y {
        let mut y = bottom.saturating_sub(step_y);
        while y > top {
            push_pt(left, y);
            let Some(next) = y.checked_sub(step_y) else {
                break;
            };
            y = next;
        }
    }

    if !exclude_rects.is_empty() && filtered_samples.len() >= 8 {
        filtered_samples
    } else {
        all_samples
    }
}

fn analyze_perimeter(
    snapshot: &OverlaySnapshot,
    rect: IntRect,
    w: i32,
    h: i32,
    exclude_rects: &[IntRect],
    self_idx: Option<usize>,
) -> PerimeterAnalysis {
    let samples = collect_perimeter_points(snapshot, rect, w, h, exclude_rects, self_idx);
    if samples.is_empty() {
        return PerimeterAnalysis {
            bg_rgb: DEFAULT_BG_RGB,
            plane: BgPlane::constant(DEFAULT_BG_RGB),
            sigma_res: 0.0,
            regime: BackgroundRegime::Flat,
        };
    }

    let mut rs = Vec::with_capacity(samples.len());
    let mut gs = Vec::with_capacity(samples.len());
    let mut bs = Vec::with_capacity(samples.len());
    let mut sum_x = 0.0_f64;
    let mut sum_y = 0.0_f64;
    for &(x, y, rgb) in &samples {
        rs.push(rgb[0]);
        gs.push(rgb[1]);
        bs.push(rgb[2]);
        sum_x += f64::from(x);
        sum_y += f64::from(y);
    }
    let bg_rgb = [median_u8(&mut rs), median_u8(&mut gs), median_u8(&mut bs)];

    let n = samples.len() as f64;
    let cx = sum_x / n;
    let cy = sum_y / n;

    let plane = if samples.len() >= 6 {
        let mut s_xx = 0.0_f64;
        let mut s_xy = 0.0_f64;
        let mut s_yy = 0.0_f64;
        let mut rhs = [[0.0_f64; 3]; 3];
        for &(x, y, rgb) in &samples {
            let dx = f64::from(x) - cx;
            let dy = f64::from(y) - cy;
            s_xx += dx * dx;
            s_xy += dx * dy;
            s_yy += dy * dy;
            for c in 0..3 {
                let v = f64::from(rgb[c]);
                rhs[c][0] += v;
                rhs[c][1] += v * dx;
                rhs[c][2] += v * dy;
            }
        }
        let m = [[n, 0.0, 0.0], [0.0, s_xx, s_xy], [0.0, s_xy, s_yy]];
        match (
            solve_3x3(m, rhs[0]),
            solve_3x3(m, rhs[1]),
            solve_3x3(m, rhs[2]),
        ) {
            (Some(sr), Some(sg), Some(sb)) => BgPlane {
                cx,
                cy,
                a: [sr[0], sg[0], sb[0]],
                b: [sr[1], sg[1], sb[1]],
                c: [sr[2], sg[2], sb[2]],
            },
            _ => BgPlane::constant(bg_rgb),
        }
    } else {
        BgPlane::constant(bg_rgb)
    };

    let mut err_sq_sum = 0.0_f64;
    for &(x, y, rgb) in &samples {
        let pred = plane.eval(x, y);
        let dr = f64::from(rgb[0]) - f64::from(pred[0]);
        let dg = f64::from(rgb[1]) - f64::from(pred[1]);
        let db = f64::from(rgb[2]) - f64::from(pred[2]);
        err_sq_sum += (dr * dr + dg * dg + db * db) / 3.0;
    }
    let sigma_res = (err_sq_sum / n).sqrt() as f32;

    let mut grad_sum = 0.0_f64;
    let mut grad_cnt = 0usize;
    if samples.len() >= 2 {
        for i in 0..samples.len() {
            let (_, _, a) = samples[i];
            let (_, _, b) = samples[(i + 1) % samples.len()];
            let l1 = (f64::from(a[0]) - f64::from(b[0])).abs()
                + (f64::from(a[1]) - f64::from(b[1])).abs()
                + (f64::from(a[2]) - f64::from(b[2])).abs();
            grad_sum += l1 / 3.0;
            grad_cnt += 1;
        }
    }
    let g_perim = if grad_cnt > 0 {
        (grad_sum / grad_cnt as f64) as f32
    } else {
        0.0
    };

    let span_x = f64::from((rect.x1 - rect.x0).max(0));
    let span_y = f64::from((rect.y1 - rect.y0).max(0));
    let mut max_plane_delta = 0.0_f64;
    for c in 0..3 {
        let delta = plane.b[c].abs() * span_x + plane.c[c].abs() * span_y;
        if delta > max_plane_delta {
            max_plane_delta = delta;
        }
    }

    let regime = if sigma_res <= 3.5 && g_perim <= 3.0 && max_plane_delta <= 10.0 {
        BackgroundRegime::Flat
    } else if sigma_res <= 11.5 && g_perim <= 7.5 {
        BackgroundRegime::Gradient
    } else {
        BackgroundRegime::Complex
    };

    PerimeterAnalysis {
        bg_rgb,
        plane,
        sigma_res,
        regime,
    }
}

#[inline]
fn color_to_rgb_u8(c: Color) -> [u8; 3] {
    [
        (c.red * 255.0).round().clamp(0.0, 255.0) as u8,
        (c.green * 255.0).round().clamp(0.0, 255.0) as u8,
        (c.blue * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

fn enforce_contrast(bg_rgb: [u8; 3], fg_rgb: [u8; 3], min_ratio: f32) -> [u8; 3] {
    let bg_col = Color::rgb(bg_rgb[0], bg_rgb[1], bg_rgb[2]);
    let fg_col = Color::rgb(fg_rgb[0], fg_rgb[1], fg_rgb[2]);
    if fg_col.contrast_ratio(bg_col) >= min_ratio {
        return fg_rgb;
    }
    // Request slight headroom so 8-bit sRGB quantization does not dip just below `min_ratio`.
    let target = (min_ratio + 0.08).min(21.0);
    let adjusted = color_to_rgb_u8(fg_col.contrast_adjust(&[bg_col], target));
    let adj_cr = Color::rgb(adjusted[0], adjusted[1], adjusted[2]).contrast_ratio(bg_col);
    if adj_cr >= min_ratio {
        return adjusted;
    }
    let candidates = [
        FALLBACK_DARK_INK,
        FALLBACK_LIGHT_INK,
        [0, 0, 0],
        [255, 255, 255],
    ];
    // Prefer crisp dark/light UI ink if it already meets `min_ratio`.
    let mut best_ui: Option<([u8; 3], f32)> = None;
    for &cand in &candidates[..2] {
        let cr = Color::rgb(cand[0], cand[1], cand[2]).contrast_ratio(bg_col);
        if cr >= min_ratio && best_ui.is_none_or(|(_, best_cr)| cr > best_cr) {
            best_ui = Some((cand, cr));
        }
    }
    if let Some((cand, _)) = best_ui {
        return cand;
    }
    // For mid-gray backgrounds where `[20,20,24]` / `[248,250,252]` fall short of `min_ratio`,
    // select the highest-contrast candidate (pure black or white always achieves >= sqrt(21) > 4.58).
    let mut best_rgb = adjusted;
    let mut best_cr = adj_cr;
    for &cand in &candidates {
        let cr = Color::rgb(cand[0], cand[1], cand[2]).contrast_ratio(bg_col);
        if cr > best_cr {
            best_cr = cr;
            best_rgb = cand;
        }
    }
    best_rgb
}

fn std_dev_f32(vals: &[f32]) -> f32 {
    if vals.len() <= 1 {
        return 0.0;
    }
    let n = vals.len() as f64;
    let mean = vals.iter().map(|&v| f64::from(v)).sum::<f64>() / n;
    let var = vals
        .iter()
        .map(|&v| {
            let d = f64::from(v) - mean;
            d * d
        })
        .sum::<f64>()
        / n;
    var.sqrt() as f32
}

fn probe_uniform_margin(
    snapshot: &OverlaySnapshot,
    start_x: i32,
    mid_y: i32,
    dir: i32,
    bg_rgb: [u8; 3],
    max_steps: i32,
) -> (i32, bool) {
    let mut dist = 0i32;
    let mut hit_edge = false;
    for step in 1..=max_steps {
        let Some(px) = start_x.checked_add(dir.saturating_mul(step)) else {
            hit_edge = true;
            break;
        };
        let Some(rgb) = sample_snapshot_rgb(snapshot, px, mid_y) else {
            hit_edge = true;
            break;
        };
        if rgb_distance_l2(rgb, bg_rgb) > 20.0 {
            hit_edge = true;
            break;
        }
        dist = step;
    }
    (dist, hit_edge)
}

fn estimate_alignment(
    snapshot: &OverlaySnapshot,
    rect: IntRect,
    bg_rgb: [u8; 3],
    lines: &[LensLineRect],
) -> LensTextAlignment {
    let valid_lines: Vec<LensLineRect> = lines
        .iter()
        .copied()
        .filter(|l| l.x0.is_finite() && l.y0.is_finite() && l.x1.is_finite() && l.y1.is_finite())
        .map(|l| LensLineRect {
            x0: l.x0.min(l.x1),
            y0: l.y0.min(l.y1),
            x1: l.x0.max(l.x1),
            y1: l.y0.max(l.y1),
        })
        .collect();

    if valid_lines.len() >= 2 {
        let max_w = valid_lines
            .iter()
            .map(|l| l.x1 - l.x0)
            .fold(0.0_f32, f32::max);
        let min_w = valid_lines
            .iter()
            .map(|l| l.x1 - l.x0)
            .fold(f32::INFINITY, f32::min);
        if max_w <= 1.0 || (max_w - min_w) < 0.08 * max_w {
            return LensTextAlignment::Left;
        }
        let lefts: Vec<f32> = valid_lines.iter().map(|l| l.x0).collect();
        let centers: Vec<f32> = valid_lines.iter().map(|l| 0.5 * (l.x0 + l.x1)).collect();
        let rights: Vec<f32> = valid_lines.iter().map(|l| l.x1).collect();

        let left_spread = std_dev_f32(&lefts);
        let center_spread = std_dev_f32(&centers);
        let right_spread = std_dev_f32(&rights);

        if left_spread <= 4.0 || (left_spread <= center_spread && left_spread <= right_spread) {
            LensTextAlignment::Left
        } else if center_spread <= right_spread && center_spread < 0.5 * left_spread {
            LensTextAlignment::Center
        } else if right_spread < 0.5 * left_spread {
            LensTextAlignment::Right
        } else {
            LensTextAlignment::Left
        }
    } else {
        let mid_y = rect.y0 + (rect.y1 - rect.y0) / 2;
        let (ml, hit_l) = probe_uniform_margin(snapshot, rect.x0, mid_y, -1, bg_rgb, 120);
        let (mr, hit_r) = probe_uniform_margin(snapshot, rect.x1, mid_y, 1, bg_rgb, 120);
        let box_w = (rect.x1 - rect.x0 + 1).max(1) as f32;
        let container_w = box_w + ml as f32 + mr as f32;
        if hit_l
            && hit_r
            && ml >= 10
            && mr >= 10
            && ((ml - mr).abs() as f32) <= 0.25 * (ml + mr) as f32 + 4.0
            && container_w <= 420.0
        {
            LensTextAlignment::Center
        } else {
            LensTextAlignment::Left
        }
    }
}

/// Analyzes the background regime, foreground ink color, font weight, and text alignment
/// of a detected text block `(x0, y0)..(x1, y1)` on `snapshot`.
pub fn analyze_block_style(
    snapshot: &OverlaySnapshot,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    lines: &[LensLineRect],
) -> BlockStyle {
    let Some((w, h)) = snapshot_dims(snapshot) else {
        return default_block_style();
    };
    let Some(rect) = sanitize_int_rect(x0, y0, x1, y1, w, h) else {
        return default_block_style();
    };

    let perim = analyze_perimeter(snapshot, rect, w, h, &[], None);
    let bw = (rect.x1 - rect.x0 + 1).max(1) as usize;
    let bh = (rect.y1 - rect.y0 + 1).max(1) as usize;
    let area = bw.saturating_mul(bh);
    let step = if area > MAX_ANALYSIS_PIXELS {
        ((area as f64 / MAX_ANALYSIS_PIXELS as f64).sqrt().ceil() as usize).max(1)
    } else {
        1
    };
    let gw = bw.div_ceil(step);
    let gh = bh.div_ceil(step);
    let grid_len = gw.saturating_mul(gh);

    let mut residuals = vec![0.0_f32; grid_len];
    let mut pixels = vec![perim.bg_rgb; grid_len];
    let mut hist = [0u32; 256];
    let mut total_samples = 0u32;

    for gy in 0..gh {
        let py = (rect.y0 + (gy * step) as i32).min(rect.y1);
        for gx in 0..gw {
            let px = (rect.x0 + (gx * step) as i32).min(rect.x1);
            let idx = gy * gw + gx;
            let rgb = sample_snapshot_rgb(snapshot, px, py).unwrap_or(perim.bg_rgb);
            let bg = perim.plane.eval(px, py);
            let d = cleartype_residual(rgb, bg);
            residuals[idx] = d;
            pixels[idx] = rgb;
            let bin = (d.round().clamp(0.0, 255.0)) as usize;
            hist[bin] = hist[bin].saturating_add(1);
            total_samples = total_samples.saturating_add(1);
        }
    }

    let otsu_tau = otsu_threshold(&hist, total_samples);
    let tau = otsu_tau.max(3.5 * perim.sigma_res + 10.0);

    let mut fg_mask = vec![false; grid_len];
    let mut fg_indices = Vec::new();
    let mut min_fg_x = gw;
    let mut max_fg_x = 0usize;
    let mut min_fg_y = gh;
    let mut max_fg_y = 0usize;

    for gy in 0..gh {
        for gx in 0..gw {
            let idx = gy * gw + gx;
            if residuals[idx] >= tau {
                fg_mask[idx] = true;
                fg_indices.push(idx);
                min_fg_x = min_fg_x.min(gx);
                max_fg_x = max_fg_x.max(gx);
                min_fg_y = min_fg_y.min(gy);
                max_fg_y = max_fg_y.max(gy);
            }
        }
    }

    let avg_line_h = {
        let mut sum = 0.0_f32;
        let mut cnt = 0usize;
        for l in lines {
            if l.y0.is_finite() && l.y1.is_finite() {
                let lh = (l.y1 - l.y0).abs();
                if lh >= 1.0 {
                    sum += lh;
                    cnt += 1;
                }
            }
        }
        if cnt > 0 {
            sum / cnt as f32
        } else {
            (rect.y1 - rect.y0 + 1).max(1) as f32
        }
    };

    // Extract core-stroke foreground RGB: prefer eroded interior stroke pixels (>= 2 fg
    // 4-neighbors) to reject ClearType edge fringes and isolated single-pixel outliers,
    // falling back to top-50% residual foreground pixels for 1 px thin fonts.
    let raw_fg = if fg_indices.is_empty() {
        DEFAULT_FG_RGB
    } else {
        let mut eroded = Vec::new();
        for &idx in &fg_indices {
            let gx = idx % gw;
            let gy = idx / gw;
            let mut n4 = 0u8;
            if gx > 0 && fg_mask[idx - 1] {
                n4 += 1;
            }
            if gx + 1 < gw && fg_mask[idx + 1] {
                n4 += 1;
            }
            if gy > 0 && fg_mask[idx - gw] {
                n4 += 1;
            }
            if gy + 1 < gh && fg_mask[idx + gw] {
                n4 += 1;
            }
            if n4 >= 2 {
                eroded.push(idx);
            }
        }

        let mut core_pool = if eroded.len() >= 4 {
            eroded
        } else {
            fg_indices.clone()
        };
        core_pool.sort_by(|&a, &b| residuals[a].total_cmp(&residuals[b]));
        let half_start = core_pool.len() / 2;
        let core_slice = &core_pool[half_start..];

        let mut rs = Vec::with_capacity(core_slice.len());
        let mut gs = Vec::with_capacity(core_slice.len());
        let mut bs = Vec::with_capacity(core_slice.len());
        for &idx in core_slice {
            let rgb = pixels[idx];
            rs.push(rgb[0]);
            gs.push(rgb[1]);
            bs.push(rgb[2]);
        }
        [median_u8(&mut rs), median_u8(&mut gs), median_u8(&mut bs)]
    };

    // Preserve intentional designer polarity on flat saturated CTA buttons (e.g. crisp white
    // text on emerald `#10B981` or sky blue `#38BDF8`, where WCAG contrast is ~2.3–3.5 but RGB
    // separation is huge) instead of flipping bright button text to dark charcoal.
    let raw_cr = Color::rgb(raw_fg[0], raw_fg[1], raw_fg[2]).contrast_ratio(Color::rgb(
        perim.bg_rgb[0],
        perim.bg_rgb[1],
        perim.bg_rgb[2],
    ));
    let raw_rgb_dist = {
        let dr = f32::from(raw_fg[0]) - f32::from(perim.bg_rgb[0]);
        let dg = f32::from(raw_fg[1]) - f32::from(perim.bg_rgb[1]);
        let db = f32::from(raw_fg[2]) - f32::from(perim.bg_rgb[2]);
        (dr * dr + dg * dg + db * db).sqrt()
    };
    let fg_rgb = if perim.regime == BackgroundRegime::Flat
        && !fg_indices.is_empty()
        && raw_cr >= 2.2
        && raw_rgb_dist >= 110.0
    {
        raw_fg
    } else {
        let min_contrast = if avg_line_h <= 18.0 { 6.0 } else { 4.5 };
        enforce_contrast(perim.bg_rgb, raw_fg, min_contrast)
    };

    let weight = if fg_indices.is_empty() || max_fg_x < min_fg_x || max_fg_y < min_fg_y {
        LensFontWeight::Normal
    } else {
        let tight_w = max_fg_x - min_fg_x + 1;
        let tight_h = max_fg_y - min_fg_y + 1;
        let coverage = fg_indices.len() as f32 / (tight_w.saturating_mul(tight_h).max(1)) as f32;

        let mut runs: Vec<usize> = Vec::new();
        for gy in min_fg_y..=max_fg_y {
            let mut run = 0usize;
            for gx in min_fg_x..=max_fg_x {
                if fg_mask[gy * gw + gx] {
                    run += 1;
                } else if run > 0 {
                    runs.push(run);
                    run = 0;
                }
            }
            if run > 0 {
                runs.push(run);
            }
        }
        // Median horizontal run width tracks true vertical stem thickness rather than
        // wide horizontal crossbars (e.g. `e`, `t`, `z`), preventing regular body copy
        // (especially light-on-dark anti-aliased text) from being misclassified as Bold.
        let median_run_px = if runs.is_empty() {
            0.0
        } else {
            let mid = runs.len() / 2;
            let (_, med, _) = runs.select_nth_unstable(mid);
            (*med as f32) * step as f32
        };
        let run_ratio = median_run_px / avg_line_h.max(1.0);

        if coverage >= 0.44 || run_ratio >= 0.175 {
            LensFontWeight::Bold
        } else if coverage >= 0.35 || run_ratio >= 0.135 {
            LensFontWeight::SemiBold
        } else {
            LensFontWeight::Normal
        }
    };

    let alignment = estimate_alignment(snapshot, rect, perim.bg_rgb, lines);

    BlockStyle {
        bg_rgb: perim.bg_rgb,
        fg_rgb,
        weight,
        alignment,
        regime: perim.regime,
    }
}

#[allow(clippy::too_many_arguments)]
fn inpaint_crop_harmonic(
    crop_rgb: &[[u8; 3]],
    dilated_mask: &[bool],
    foreign_mask: &[bool],
    cw: usize,
    ch: usize,
    cx0: i32,
    cy0: i32,
    plane: &BgPlane,
) -> Vec<[f32; 3]> {
    let len = cw * ch;
    let mut u = vec![[0.0_f32; 3]; len];
    for i in 0..len {
        let rgb = crop_rgb[i];
        u[i] = [f32::from(rgb[0]), f32::from(rgb[1]), f32::from(rgb[2])];
    }

    // Precompute nearest valid unmasked background pixel distances & colors in all 4 cardinal
    // directions. Pixels belonging to another erase rect (`foreign_mask`) are never seeded as
    // boundary sources so neighboring lines cannot leak ink into this crop.
    let mut left_info: Vec<Option<(usize, [f32; 3])>> = vec![None; len];
    let mut right_info: Vec<Option<(usize, [f32; 3])>> = vec![None; len];
    let mut up_info: Vec<Option<(usize, [f32; 3])>> = vec![None; len];
    let mut down_info: Vec<Option<(usize, [f32; 3])>> = vec![None; len];

    for y in 0..ch {
        let row = y * cw;
        let mut last: Option<(usize, [f32; 3])> = None;
        for x in 0..cw {
            let idx = row + x;
            if !dilated_mask[idx] {
                if !foreign_mask[idx] {
                    last = Some((x, u[idx]));
                }
            } else if let Some((lx, lrgb)) = last {
                left_info[idx] = Some((x - lx, lrgb));
            }
        }
        let mut next: Option<(usize, [f32; 3])> = None;
        for x in (0..cw).rev() {
            let idx = row + x;
            if !dilated_mask[idx] {
                if !foreign_mask[idx] {
                    next = Some((x, u[idx]));
                }
            } else if let Some((rx, rrgb)) = next {
                right_info[idx] = Some((rx - x, rrgb));
            }
        }
    }

    for x in 0..cw {
        let mut last: Option<(usize, [f32; 3])> = None;
        for y in 0..ch {
            let idx = y * cw + x;
            if !dilated_mask[idx] {
                if !foreign_mask[idx] {
                    last = Some((y, u[idx]));
                }
            } else if let Some((uy, urgb)) = last {
                up_info[idx] = Some((y - uy, urgb));
            }
        }
        let mut next: Option<(usize, [f32; 3])> = None;
        for y in (0..ch).rev() {
            let idx = y * cw + x;
            if !dilated_mask[idx] {
                if !foreign_mask[idx] {
                    next = Some((y, u[idx]));
                }
            } else if let Some((dy, drgb)) = next {
                down_info[idx] = Some((dy - y, drgb));
            }
        }
    }

    // Directional 1D/2D inverse-distance boundary interpolation initialization.
    let mut masked_coords = Vec::new();
    for y in 0..ch {
        for x in 0..cw {
            let idx = y * cw + x;
            if !dilated_mask[idx] {
                continue;
            }
            masked_coords.push((x, y, idx));

            let horiz = match (left_info[idx], right_info[idx]) {
                (Some((dl, lrgb)), Some((dr, rrgb))) => {
                    let denom = (dl + dr) as f32;
                    let wl = dr as f32 / denom;
                    let wr = dl as f32 / denom;
                    let dx = dl.min(dr) as f32;
                    Some((
                        dx,
                        [
                            lrgb[0] * wl + rrgb[0] * wr,
                            lrgb[1] * wl + rrgb[1] * wr,
                            lrgb[2] * wl + rrgb[2] * wr,
                        ],
                    ))
                }
                (Some((dl, lrgb)), None) => Some((dl as f32, lrgb)),
                (None, Some((dr, rrgb))) => Some((dr as f32, rrgb)),
                (None, None) => None,
            };

            let vert = match (up_info[idx], down_info[idx]) {
                (Some((du, urgb)), Some((dd, drgb))) => {
                    let denom = (du + dd) as f32;
                    let wu = dd as f32 / denom;
                    let wd = du as f32 / denom;
                    let dy = du.min(dd) as f32;
                    Some((
                        dy,
                        [
                            urgb[0] * wu + drgb[0] * wd,
                            urgb[1] * wu + drgb[1] * wd,
                            urgb[2] * wu + drgb[2] * wd,
                        ],
                    ))
                }
                (Some((du, urgb)), None) => Some((du as f32, urgb)),
                (None, Some((dd, drgb))) => Some((dd as f32, drgb)),
                (None, None) => None,
            };

            u[idx] = match (horiz, vert) {
                (Some((dx, hrgb)), Some((dy, vrgb))) => {
                    let wh = 1.0 / (dx * dx + 1.0);
                    let wv = 1.0 / (dy * dy + 1.0);
                    let inv = 1.0 / (wh + wv);
                    [
                        (hrgb[0] * wh + vrgb[0] * wv) * inv,
                        (hrgb[1] * wh + vrgb[1] * wv) * inv,
                        (hrgb[2] * wh + vrgb[2] * wv) * inv,
                    ]
                }
                (Some((_, hrgb)), None) => hrgb,
                (None, Some((_, vrgb))) => vrgb,
                (None, None) => plane.eval(cx0 + x as i32, cy0 + y as i32),
            };
        }
    }

    // Red-Black SOR Harmonic Diffusion over masked pixels only (skipping foreign rect neighbors).
    let one_minus_omega = 1.0 - SOR_OMEGA;
    for _ in 0..SOR_SWEEPS {
        for parity in 0..2 {
            for &(x, y, idx) in &masked_coords {
                if ((x + y) & 1) != parity {
                    continue;
                }
                let mut sum = [0.0_f32; 3];
                let mut cnt = 0.0_f32;
                if x > 0 {
                    let nidx = idx - 1;
                    if !foreign_mask[nidx] {
                        let n = u[nidx];
                        sum[0] += n[0];
                        sum[1] += n[1];
                        sum[2] += n[2];
                        cnt += 1.0;
                    }
                }
                if x + 1 < cw {
                    let nidx = idx + 1;
                    if !foreign_mask[nidx] {
                        let n = u[nidx];
                        sum[0] += n[0];
                        sum[1] += n[1];
                        sum[2] += n[2];
                        cnt += 1.0;
                    }
                }
                if y > 0 {
                    let nidx = idx - cw;
                    if !foreign_mask[nidx] {
                        let n = u[nidx];
                        sum[0] += n[0];
                        sum[1] += n[1];
                        sum[2] += n[2];
                        cnt += 1.0;
                    }
                }
                if y + 1 < ch {
                    let nidx = idx + cw;
                    if !foreign_mask[nidx] {
                        let n = u[nidx];
                        sum[0] += n[0];
                        sum[1] += n[1];
                        sum[2] += n[2];
                        cnt += 1.0;
                    }
                }
                if cnt > 0.0 {
                    let inv_c = 1.0 / cnt;
                    let cur = u[idx];
                    u[idx] = [
                        (one_minus_omega * cur[0] + SOR_OMEGA * sum[0] * inv_c).clamp(0.0, 255.0),
                        (one_minus_omega * cur[1] + SOR_OMEGA * sum[1] * inv_c).clamp(0.0, 255.0),
                        (one_minus_omega * cur[2] + SOR_OMEGA * sum[2] * inv_c).clamp(0.0, 255.0),
                    ];
                } else {
                    u[idx] = plane.eval(cx0 + x as i32, cy0 + y as i32);
                }
            }
        }
    }

    u
}

/// Erases detected text regions from `snapshot` using ClearType-aware glyph segmentation,
/// morphological fringe dilation, and regime-adaptive background inpainting (linear plane fill
/// for flat backgrounds; directional boundary interpolation + Red-Black SOR harmonic diffusion
/// for gradient and complex backgrounds).
pub fn inpaint_text_regions_bgra(
    snapshot: &OverlaySnapshot,
    erase_rects: &[LensLineRect],
) -> Vec<u8> {
    let mut out = snapshot.bgra.clone();
    let Some((w, h)) = snapshot_dims(snapshot) else {
        return out;
    };
    if erase_rects.is_empty() {
        return out;
    }

    let mut sanitized_rects = Vec::with_capacity(erase_rects.len());
    for r in erase_rects {
        if !r.x0.is_finite() || !r.y0.is_finite() || !r.x1.is_finite() || !r.y1.is_finite() {
            continue;
        }
        let fw = (r.x1 - r.x0).abs();
        let fh = (r.y1 - r.y0).abs();
        if fw < 2.0 || fh < 2.0 || fw > MAX_INPAINT_DIM as f32 || fh > MAX_INPAINT_DIM as f32 {
            continue;
        }
        if let Some(ir) = sanitize_int_rect(r.x0, r.y0, r.x1, r.y1, w, h) {
            let iw = ir.x1 - ir.x0 + 1;
            let ih = ir.y1 - ir.y0 + 1;
            if (2..=MAX_INPAINT_DIM).contains(&iw) && (2..=MAX_INPAINT_DIM).contains(&ih) {
                sanitized_rects.push(ir);
            }
        }
    }

    if sanitized_rects.is_empty() {
        return out;
    }

    let w_usize = snapshot.width as usize;
    let mut written = vec![false; w_usize.saturating_mul(snapshot.height as usize)];

    for (rect_idx, &rect) in sanitized_rects.iter().enumerate() {
        let cx0 = rect.x0.saturating_sub(3).clamp(0, w - 1);
        let cy0 = rect.y0.saturating_sub(3).clamp(0, h - 1);
        let cx1 = rect.x1.saturating_add(3).clamp(cx0, w - 1);
        let cy1 = rect.y1.saturating_add(3).clamp(cy0, h - 1);
        let cw = (cx1 - cx0 + 1) as usize;
        let ch = (cy1 - cy0 + 1) as usize;
        let Some(crop_len) = cw.checked_mul(ch) else {
            continue;
        };

        let perim = analyze_perimeter(snapshot, rect, w, h, &sanitized_rects, Some(rect_idx));

        let mut crop_rgb = vec![perim.bg_rgb; crop_len];
        let mut residuals = vec![0.0_f32; crop_len];
        let mut foreign_mask = vec![false; crop_len];
        let mut hist = [0u32; 256];
        let mut inner_total = 0u32;

        let in_x0 = rect.x0.saturating_sub(1).max(cx0);
        let in_y0 = rect.y0.saturating_sub(1).max(cy0);
        let in_x1 = rect.x1.saturating_add(1).min(cx1);
        let in_y1 = rect.y1.saturating_add(1).min(cy1);

        for ly in 0..ch {
            let py = cy0 + ly as i32;
            for lx in 0..cw {
                let px = cx0 + lx as i32;
                let idx = ly * cw + lx;
                let is_foreign = point_in_other_rect(px, py, &sanitized_rects, Some(rect_idx));
                foreign_mask[idx] = is_foreign;
                let rgb = sample_snapshot_rgb(snapshot, px, py).unwrap_or(perim.bg_rgb);
                crop_rgb[idx] = rgb;
                let bg = perim.plane.eval(px, py);
                let d = cleartype_residual(rgb, bg);
                residuals[idx] = d;
                let inside_self = px >= rect.x0 && px <= rect.x1 && py >= rect.y0 && py <= rect.y1;
                if px >= in_x0
                    && px <= in_x1
                    && py >= in_y0
                    && py <= in_y1
                    && (inside_self || !is_foreign)
                {
                    let bin = (d.round().clamp(0.0, 255.0)) as usize;
                    hist[bin] = hist[bin].saturating_add(1);
                    inner_total = inner_total.saturating_add(1);
                }
            }
        }

        let otsu_tau = otsu_threshold(&hist, inner_total);
        let noise_floor = 3.5 * perim.sigma_res + 12.0;
        let tau_erase = (otsu_tau * 0.35).min(noise_floor + 24.0).max(noise_floor);

        let mut core_mask = vec![false; crop_len];
        let mut fg_in_box = 0usize;
        for ly in 0..ch {
            let py = cy0 + ly as i32;
            if py < in_y0 || py > in_y1 {
                continue;
            }
            for lx in 0..cw {
                let px = cx0 + lx as i32;
                if px < in_x0 || px > in_x1 {
                    continue;
                }
                let idx = ly * cw + lx;
                let inside_self = px >= rect.x0 && px <= rect.x1 && py >= rect.y0 && py <= rect.y1;
                if (inside_self || !foreign_mask[idx]) && residuals[idx] >= tau_erase {
                    core_mask[idx] = true;
                    if inside_self {
                        fg_in_box += 1;
                    }
                }
            }
        }

        // If detected foreground covers < 2% of the box (e.g. very low contrast on noisy photo),
        // fall back to masking the full inner box so original text never leaks through.
        let box_area = ((rect.x1 - rect.x0 + 1) as usize)
            .saturating_mul((rect.y1 - rect.y0 + 1) as usize)
            .max(1);
        if fg_in_box.saturating_mul(50) < box_area {
            for ly in 0..ch {
                let py = cy0 + ly as i32;
                if py < rect.y0 || py > rect.y1 {
                    continue;
                }
                for lx in 0..cw {
                    let px = cx0 + lx as i32;
                    if px >= rect.x0 && px <= rect.x1 {
                        core_mask[ly * cw + lx] = true;
                    }
                }
            }
        }

        // Morphological dilation (1 px 3x3 for line height <= 22 px, 2 px 5x5 octagon otherwise),
        // strictly clamped inside `(rect.x0 - 2..=rect.x1 + 2, rect.y0 - 2..=rect.y1 + 2)`.
        let line_h = rect.y1 - rect.y0 + 1;
        let radius: i32 = if line_h <= 22 { 1 } else { 2 };
        let clamp_x0 = rect.x0.saturating_sub(2).max(cx0);
        let clamp_y0 = rect.y0.saturating_sub(2).max(cy0);
        let clamp_x1 = rect.x1.saturating_add(2).min(cx1);
        let clamp_y1 = rect.y1.saturating_add(2).min(cy1);

        let mut dilated_mask = vec![false; crop_len];
        for ly in 0..ch {
            for lx in 0..cw {
                if !core_mask[ly * cw + lx] {
                    continue;
                }
                for dy in -radius..=radius {
                    let ny = ly as i32 + dy;
                    if ny < 0 || ny >= ch as i32 {
                        continue;
                    }
                    let py = cy0 + ny;
                    if py < clamp_y0 || py > clamp_y1 {
                        continue;
                    }
                    for dx in -radius..=radius {
                        if radius == 2 && dx.abs() + dy.abs() > 3 {
                            continue;
                        }
                        let nx = lx as i32 + dx;
                        if nx < 0 || nx >= cw as i32 {
                            continue;
                        }
                        let px = cx0 + nx;
                        if px < clamp_x0 || px > clamp_x1 {
                            continue;
                        }
                        dilated_mask[(ny as usize) * cw + (nx as usize)] = true;
                    }
                }
            }
        }

        let recon = match perim.regime {
            BackgroundRegime::Flat => {
                let mut buf = vec![[0.0_f32; 3]; crop_len];
                for ly in 0..ch {
                    let py = cy0 + ly as i32;
                    for lx in 0..cw {
                        let idx = ly * cw + lx;
                        if dilated_mask[idx] {
                            buf[idx] = perim.plane.eval(cx0 + lx as i32, py);
                        }
                    }
                }
                buf
            }
            BackgroundRegime::Gradient | BackgroundRegime::Complex => inpaint_crop_harmonic(
                &crop_rgb,
                &dilated_mask,
                &foreign_mask,
                cw,
                ch,
                cx0,
                cy0,
                &perim.plane,
            ),
        };

        for ly in 0..ch {
            let py = cy0 + ly as i32;
            for lx in 0..cw {
                let idx = ly * cw + lx;
                if !dilated_mask[idx] {
                    continue;
                }
                let px = cx0 + lx as i32;
                let Some(pixel_idx) = (py as usize)
                    .checked_mul(w_usize)
                    .and_then(|v| v.checked_add(px as usize))
                else {
                    continue;
                };
                let Some(off) = pixel_idx.checked_mul(4) else {
                    continue;
                };
                let mut out_rgb = recon[idx];

                // Soft 1 px edge feathering on the outermost halo ring: never blend back
                // genuine glyph fringes, foreign rect pixels, or previously written pixels.
                let already_written = written.get(pixel_idx).copied().unwrap_or(false);
                if !core_mask[idx]
                    && !foreign_mask[idx]
                    && !already_written
                    && residuals[idx] < noise_floor
                {
                    let on_boundary = (lx > 0 && !dilated_mask[idx - 1])
                        || (lx + 1 < cw && !dilated_mask[idx + 1])
                        || (ly > 0 && !dilated_mask[idx - cw])
                        || (ly + 1 < ch && !dilated_mask[idx + cw]);
                    if on_boundary {
                        let orig = crop_rgb[idx];
                        out_rgb = [
                            0.85 * out_rgb[0] + 0.15 * f32::from(orig[0]),
                            0.85 * out_rgb[1] + 0.15 * f32::from(orig[1]),
                            0.85 * out_rgb[2] + 0.15 * f32::from(orig[2]),
                        ];
                    }
                }

                if let Some(dst) = out.get_mut(off..off.saturating_add(4)) {
                    dst[0] = out_rgb[2].round().clamp(0.0, 255.0) as u8;
                    dst[1] = out_rgb[1].round().clamp(0.0, 255.0) as u8;
                    dst[2] = out_rgb[0].round().clamp(0.0, 255.0) as u8;
                    dst[3] = 255;
                    if let Some(flag) = written.get_mut(pixel_idx) {
                        *flag = true;
                    }
                }
            }
        }
    }

    out
}

#[inline]
fn is_unspaced_script_char(c: char) -> bool {
    let cp = c as u32;
    // CJK, Hiragana, Katakana, Bopomofo, Hangul, Thai, Lao, Myanmar, Khmer.
    (0x0E00..=0x0EFF).contains(&cp)
        || (0x1000..=0x109F).contains(&cp)
        || (0x1100..=0x11FF).contains(&cp)
        || (0x1780..=0x17FF).contains(&cp)
        || (0x19E0..=0x19FF).contains(&cp)
        || (0x2E80..=0x9FFF).contains(&cp)
        || (0xA960..=0xA97F).contains(&cp)
        || (0xAC00..=0xD7FF).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0xFE10..=0xFE6F).contains(&cp)
        || (0xFF01..=0xFFDC).contains(&cp)
        || (0x20000..=0x3FFFF).contains(&cp)
}

#[inline]
fn char_visual_weight(c: char) -> f64 {
    let cp = c as u32;
    let wide = (0x1100..=0x115F).contains(&cp)
        || (0x2E80..=0x9FFF).contains(&cp)
        || (0xAC00..=0xD7A3).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0xFE10..=0xFE6F).contains(&cp)
        || (0xFF01..=0xFF60).contains(&cp)
        || (0x1F300..=0x1FAFF).contains(&cp)
        || (0x20000..=0x3FFFF).contains(&cp);
    if wide {
        2.0
    } else {
        1.0
    }
}

fn optimal_proportional_splits(prefix_w: &[f64], cum_target: &[f64]) -> Vec<usize> {
    let num_units = prefix_w.len().saturating_sub(1);
    let num_lines = cum_target.len();
    let num_splits = num_lines.saturating_sub(1);
    if num_splits == 0 || num_units <= 1 {
        return Vec::new();
    }
    let total_w = prefix_w[num_units].max(1e-9);

    // Exact O(L * U) dynamic programming when problem size is moderate; O(L * log U)
    // greedy fallback for extreme input sizes.
    if num_splits.saturating_mul(num_units) > 200_000 {
        let mut splits = Vec::with_capacity(num_splits);
        let mut prev = 0usize;
        for (i, &target) in cum_target.iter().take(num_splits).enumerate() {
            let lo = (prev + 1).max(i + 1);
            let hi = num_units - (num_splits - i);
            let target_w = target * total_w;
            let mut best_k = lo;
            let mut best_err = f64::INFINITY;
            for (k, &pw) in prefix_w.iter().enumerate().take(hi + 1).skip(lo) {
                let err = (pw - target_w).abs();
                if err < best_err {
                    best_err = err;
                    best_k = k;
                } else if pw > target_w {
                    break;
                }
            }
            splits.push(best_k);
            prev = best_k;
        }
        return splits;
    }

    let stride = num_units + 1;
    let mut dp = vec![f64::INFINITY; num_splits * stride];
    let mut parent = vec![0usize; num_splits * stride];

    let lo0 = 1usize;
    let hi0 = num_units - (num_splits - 1);
    for k in lo0..=hi0 {
        let diff = prefix_w[k] / total_w - cum_target[0];
        dp[k] = diff * diff;
    }

    for (i, &target) in cum_target.iter().enumerate().take(num_splits).skip(1) {
        let lo = i + 1;
        let hi = num_units - (num_splits - 1 - i);
        let prev_row = (i - 1) * stride;
        let cur_row = i * stride;
        let mut best_prev_val = f64::INFINITY;
        let mut best_prev_j = i;
        for k in lo..=hi {
            let cand_j = k - 1;
            let cand_val = dp[prev_row + cand_j];
            if cand_val < best_prev_val {
                best_prev_val = cand_val;
                best_prev_j = cand_j;
            }
            let diff = prefix_w[k] / total_w - target;
            dp[cur_row + k] = best_prev_val + diff * diff;
            parent[cur_row + k] = best_prev_j;
        }
    }

    let last_i = num_splits - 1;
    let last_row = last_i * stride;
    let mut best_last_k = last_i + 1;
    let mut best_last_val = f64::INFINITY;
    for k in (last_i + 1)..=(num_units - 1) {
        if dp[last_row + k] < best_last_val {
            best_last_val = dp[last_row + k];
            best_last_k = k;
        }
    }

    let mut splits = vec![0usize; num_splits];
    let mut cur_k = best_last_k;
    for i in (0..num_splits).rev() {
        splits[i] = cur_k;
        if i > 0 {
            cur_k = parent[i * stride + cur_k];
        }
    }
    splits
}

/// Redistributes `translated` across `lines` proportionally to each line's horizontal width.
///
/// Respects explicit newline breaks when they already match `lines.len()` non-empty segments,
/// splits on whitespace for spaced scripts, and splits at safe UTF-8 character boundaries for
/// unspaced scripts (e.g. CJK or emoji sequences).
pub fn split_translation_across_lines(translated: &str, lines: &[LensLineRect]) -> Vec<String> {
    if lines.is_empty() {
        return Vec::new();
    }
    let trimmed = translated.trim();
    if lines.len() == 1 {
        return vec![trimmed.to_string()];
    }
    if trimmed.is_empty() {
        return vec![String::new(); lines.len()];
    }

    if trimmed.contains('\n') {
        let explicit: Vec<String> = trimmed
            .split('\n')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(|part| part.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        if explicit.len() == lines.len() {
            return explicit;
        }
    }

    let mut weights = Vec::with_capacity(lines.len());
    let mut total_line_w = 0.0_f64;
    for line in lines {
        let w = if line.x0.is_finite() && line.x1.is_finite() {
            let span = (f64::from(line.x1) - f64::from(line.x0)).abs();
            if span.is_finite() {
                span.max(1.0)
            } else {
                1.0
            }
        } else {
            1.0
        };
        weights.push(w);
        total_line_w += w;
    }
    let mut cum_target = Vec::with_capacity(lines.len());
    let mut acc = 0.0_f64;
    for &w in &weights {
        acc += w;
        cum_target.push(acc / total_line_w.max(1e-9));
    }

    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.len() >= 2 {
        if words.len() <= lines.len() {
            let mut out = Vec::with_capacity(lines.len());
            for i in 0..lines.len() {
                out.push(words.get(i).copied().unwrap_or("").to_string());
            }
            return out;
        }
        let mut prefix_w = Vec::with_capacity(words.len() + 1);
        prefix_w.push(0.0_f64);
        let mut sum = 0.0_f64;
        for (idx, word) in words.iter().enumerate() {
            let ww: f64 = word.chars().map(char_visual_weight).sum::<f64>().max(1.0);
            sum += ww + if idx > 0 { 1.0 } else { 0.0 };
            prefix_w.push(sum);
        }
        let splits = optimal_proportional_splits(&prefix_w, &cum_target);
        let mut out = Vec::with_capacity(lines.len());
        let mut start = 0usize;
        for split in splits {
            out.push(words[start..split].join(" "));
            start = split;
        }
        out.push(words[start..].join(" "));
        out
    } else {
        let chars: Vec<char> = trimmed.chars().collect();
        // Avoid chopping a single spaced-script word (e.g. "Settings") mid-word across
        // multi-line blocks; keep it intact on the widest line (line 0 on ties) unless it
        // uses an unspaced script or exceeds 24 characters.
        let allow_char_split =
            chars.len() > 24 || chars.iter().copied().any(is_unspaced_script_char);
        if !allow_char_split {
            let mut widest_idx = 0usize;
            let mut widest_w = weights[0];
            for (i, &w) in weights.iter().enumerate().skip(1) {
                if w > widest_w {
                    widest_w = w;
                    widest_idx = i;
                }
            }
            let mut out = vec![String::new(); lines.len()];
            out[widest_idx] = trimmed.to_string();
            return out;
        }
        if chars.len() <= lines.len() {
            let mut out = Vec::with_capacity(lines.len());
            for i in 0..lines.len() {
                match chars.get(i) {
                    Some(&ch) => out.push(ch.to_string()),
                    None => out.push(String::new()),
                }
            }
            return out;
        }
        let mut prefix_w = Vec::with_capacity(chars.len() + 1);
        prefix_w.push(0.0_f64);
        let mut sum = 0.0_f64;
        for &ch in &chars {
            sum += char_visual_weight(ch);
            prefix_w.push(sum);
        }
        let splits = optimal_proportional_splits(&prefix_w, &cum_target);
        let mut out = Vec::with_capacity(lines.len());
        let mut start = 0usize;
        for split in splits {
            out.push(chars[start..split].iter().collect());
            start = split;
        }
        out.push(chars[start..].iter().collect());
        out
    }
}

fn sanitize_monitor_bounds(monitor: DipRect, snapshot: &OverlaySnapshot) -> (f32, f32, f32, f32) {
    let (raw_l, raw_t, raw_r, raw_b) = if monitor.left.is_finite()
        && monitor.top.is_finite()
        && monitor.right.is_finite()
        && monitor.bottom.is_finite()
    {
        (
            monitor.left.min(monitor.right),
            monitor.top.min(monitor.bottom),
            monitor.left.max(monitor.right),
            monitor.top.max(monitor.bottom),
        )
    } else {
        (0.0, 0.0, snapshot.width as f32, snapshot.height as f32)
    };

    let (mon_l, mon_r) = if f64::from(raw_r) - f64::from(raw_l) >= f64::from(MONITOR_INSET_PX) * 2.0
    {
        (raw_l + MONITOR_INSET_PX, raw_r - MONITOR_INSET_PX)
    } else {
        let mid = (0.5 * (f64::from(raw_l) + f64::from(raw_r))) as f32;
        (mid, mid)
    };
    let (mon_t, mon_b) = if f64::from(raw_b) - f64::from(raw_t) >= f64::from(MONITOR_INSET_PX) * 2.0
    {
        (raw_t + MONITOR_INSET_PX, raw_b - MONITOR_INSET_PX)
    } else {
        let mid = (0.5 * (f64::from(raw_t) + f64::from(raw_b))) as f32;
        (mid, mid)
    };
    (mon_l, mon_t, mon_r, mon_b)
}

/// Computes maximum safe expansion bounds around `orig` inside `monitor` without overlapping
/// any other block in `all_blocks` or crossing high-contrast UI container borders in `snapshot`.
pub fn compute_obstacle_clearance(
    orig: DipRect,
    block_idx: usize,
    all_blocks: &[DipRect],
    snapshot: &OverlaySnapshot,
    monitor: DipRect,
) -> ClearanceBounds {
    let (mon_l, mon_t, mon_r, mon_b) = sanitize_monitor_bounds(monitor, snapshot);

    let finite_or = |v: f32, fallback: f32| if v.is_finite() { v } else { fallback };
    let ol_raw = finite_or(orig.left, mon_l);
    let or_raw = finite_or(orig.right, ol_raw);
    let ot_raw = finite_or(orig.top, mon_t);
    let ob_raw = finite_or(orig.bottom, ot_raw);

    let ol = ol_raw.min(or_raw).clamp(mon_l, mon_r);
    let or = ol_raw.max(or_raw).clamp(ol, mon_r);
    let ot = ot_raw.min(ob_raw).clamp(mon_t, mon_b);
    let ob = ot_raw.max(ob_raw).clamp(ot, mon_b);

    let orig_w = (or - ol).max(0.0);
    let orig_h = (ob - ot).max(0.0);

    let mut min_left = (ol - (orig_w * 0.45).clamp(16.0, 140.0)).max(mon_l);
    let mut max_right = (or + (orig_w * 0.85).clamp(24.0, 260.0)).min(mon_r);
    let mut min_top = (ot - (orig_h * 0.25).clamp(4.0, 24.0)).max(mon_t);
    let mut max_bottom = (ob + (orig_h * 0.85).clamp(16.0, 140.0)).min(mon_b);

    let mut sanitized_others = Vec::new();
    for (idx, other) in all_blocks.iter().enumerate() {
        if idx == block_idx {
            continue;
        }
        if !other.left.is_finite()
            || !other.top.is_finite()
            || !other.right.is_finite()
            || !other.bottom.is_finite()
        {
            continue;
        }
        let oth_l = other.left.min(other.right);
        let oth_r = other.left.max(other.right);
        let oth_t = other.top.min(other.bottom);
        let oth_b = other.top.max(other.bottom);
        sanitized_others.push((oth_l, oth_t, oth_r, oth_b));

        // Primary cardinal clamps.
        if oth_t < ob && oth_b > ot {
            if oth_l >= or - 1.0 {
                max_right = max_right.min((oth_l - CLEARANCE_MARGIN_PX).max(or));
            }
            if oth_r <= ol + 1.0 {
                min_left = min_left.max((oth_r + CLEARANCE_MARGIN_PX).min(ol));
            }
        }
        if oth_l < or && oth_r > ol {
            if oth_t >= ob - 1.0 {
                max_bottom = max_bottom.min((oth_t - CLEARANCE_MARGIN_PX).max(ob));
            }
            if oth_b <= ot + 1.0 {
                min_top = min_top.max((oth_b + CLEARANCE_MARGIN_PX).min(ot));
            }
        }
    }

    // Secondary diagonal zero-overlap guard: if expanding both horizontally and vertically
    // would intrude into a diagonally adjacent block, clamp vertical clearance first so
    // horizontal text flow stays generous while strictly preserving zero overlap.
    for &(oth_l, oth_t, oth_r, oth_b) in &sanitized_others {
        let orig_overlaps_other = ol < oth_r && or > oth_l && ot < oth_b && ob > oth_t;
        if orig_overlaps_other {
            continue;
        }
        let expanded_overlaps =
            min_left < oth_r && max_right > oth_l && min_top < oth_b && max_bottom > oth_t;
        if !expanded_overlaps {
            continue;
        }
        if oth_t >= ob {
            max_bottom = max_bottom.min((oth_t - CLEARANCE_MARGIN_PX).max(ob));
        } else if oth_b <= ot {
            min_top = min_top.max((oth_b + CLEARANCE_MARGIN_PX).min(ot));
        } else if oth_l >= or {
            max_right = max_right.min((oth_l - CLEARANCE_MARGIN_PX).max(or));
        } else if oth_r <= ol {
            min_left = min_left.max((oth_r + CLEARANCE_MARGIN_PX).min(ol));
        }
    }

    // UI edge / background-jump raycast along 3 parallel probe lines per direction.
    if let Some((w, h)) = snapshot_dims(snapshot) {
        if let Some(orig_ir) = sanitize_int_rect(ol, ot, or, ob, w, h) {
            let bg = analyze_perimeter(snapshot, orig_ir, w, h, &[], None).bg_rgb;
            let y_probes = [
                (ot + orig_h * 0.25).round().clamp(0.0, (h - 1) as f32) as i32,
                (ot + orig_h * 0.50).round().clamp(0.0, (h - 1) as f32) as i32,
                (ot + orig_h * 0.75).round().clamp(0.0, (h - 1) as f32) as i32,
            ];
            let x_probes = [
                (ol + orig_w * 0.25).round().clamp(0.0, (w - 1) as f32) as i32,
                (ol + orig_w * 0.50).round().clamp(0.0, (w - 1) as f32) as i32,
                (ol + orig_w * 0.75).round().clamp(0.0, (w - 1) as f32) as i32,
            ];

            // Rightward raycast.
            let rx_start = (or.ceil().clamp(0.0, (w - 1) as f32) as i32).saturating_add(2);
            let rx_end = (max_right.floor().clamp(0.0, (w - 1) as f32) as i32).min(w - 1);
            if rx_start <= rx_end {
                for x in rx_start..=rx_end {
                    let mut hits = 0u8;
                    for &py in &y_probes {
                        if let Some(rgb) = sample_snapshot_rgb(snapshot, x, py) {
                            if rgb_distance_l2(rgb, bg) > RAYCAST_EDGE_DIST {
                                hits += 1;
                            }
                        }
                    }
                    if hits >= 2 {
                        max_right = max_right.min(((x as f32) - 2.0).max(or));
                        break;
                    }
                }
            }

            // Leftward raycast.
            let lx_start = (ol.floor().clamp(0.0, (w - 1) as f32) as i32).saturating_sub(2);
            let lx_end = (min_left.ceil().clamp(0.0, (w - 1) as f32) as i32).max(0);
            if lx_start >= lx_end {
                let mut x = lx_start;
                while x >= lx_end {
                    let mut hits = 0u8;
                    for &py in &y_probes {
                        if let Some(rgb) = sample_snapshot_rgb(snapshot, x, py) {
                            if rgb_distance_l2(rgb, bg) > RAYCAST_EDGE_DIST {
                                hits += 1;
                            }
                        }
                    }
                    if hits >= 2 {
                        min_left = min_left.max(((x as f32) + 2.0).min(ol));
                        break;
                    }
                    if x == lx_end {
                        break;
                    }
                    x -= 1;
                }
            }

            // Downward raycast.
            let by_start = (ob.ceil().clamp(0.0, (h - 1) as f32) as i32).saturating_add(2);
            let by_end = (max_bottom.floor().clamp(0.0, (h - 1) as f32) as i32).min(h - 1);
            if by_start <= by_end {
                for y in by_start..=by_end {
                    let mut hits = 0u8;
                    for &px in &x_probes {
                        if let Some(rgb) = sample_snapshot_rgb(snapshot, px, y) {
                            if rgb_distance_l2(rgb, bg) > RAYCAST_EDGE_DIST {
                                hits += 1;
                            }
                        }
                    }
                    if hits >= 2 {
                        max_bottom = max_bottom.min(((y as f32) - 2.0).max(ob));
                        break;
                    }
                }
            }

            // Upward raycast.
            let ty_start = (ot.floor().clamp(0.0, (h - 1) as f32) as i32).saturating_sub(2);
            let ty_end = (min_top.ceil().clamp(0.0, (h - 1) as f32) as i32).max(0);
            if ty_start >= ty_end {
                let mut y = ty_start;
                while y >= ty_end {
                    let mut hits = 0u8;
                    for &px in &x_probes {
                        if let Some(rgb) = sample_snapshot_rgb(snapshot, px, y) {
                            if rgb_distance_l2(rgb, bg) > RAYCAST_EDGE_DIST {
                                hits += 1;
                            }
                        }
                    }
                    if hits >= 2 {
                        min_top = min_top.max(((y as f32) + 2.0).min(ot));
                        break;
                    }
                    if y == ty_end {
                        break;
                    }
                    y -= 1;
                }
            }
        }
    }

    let left = min_left.min(max_right);
    let right = max_right.max(left);
    let top = min_top.min(max_bottom);
    let bottom = max_bottom.max(top);

    ClearanceBounds {
        left,
        top,
        right,
        bottom,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn make_snapshot(w: u32, h: u32, mut fill: impl FnMut(u32, u32) -> [u8; 3]) -> OverlaySnapshot {
        let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
        for y in 0..h {
            for x in 0..w {
                let rgb = fill(x, y);
                let off = ((y as usize) * (w as usize) + (x as usize)) * 4;
                bgra[off] = rgb[2];
                bgra[off + 1] = rgb[1];
                bgra[off + 2] = rgb[0];
                bgra[off + 3] = 255;
            }
        }
        OverlaySnapshot {
            origin_x: 0,
            origin_y: 0,
            width: w,
            height: h,
            bgra,
        }
    }

    fn paint_rect(snap: &mut OverlaySnapshot, x0: u32, y0: u32, x1: u32, y1: u32, rgb: [u8; 3]) {
        for y in y0..=y1.min(snap.height.saturating_sub(1)) {
            for x in x0..=x1.min(snap.width.saturating_sub(1)) {
                let off = ((y as usize) * (snap.width as usize) + (x as usize)) * 4;
                snap.bgra[off] = rgb[2];
                snap.bgra[off + 1] = rgb[1];
                snap.bgra[off + 2] = rgb[0];
                snap.bgra[off + 3] = 255;
            }
        }
    }

    fn draw_synthetic_glyphs(
        snap: &mut OverlaySnapshot,
        bounds: (u32, u32, u32, u32),
        stroke_w: u32,
        gap: u32,
        ink: [u8; 3],
    ) {
        let (x0, y0, x1, y1) = bounds;
        let mut x = x0 + 2;
        let step = stroke_w + gap;
        while x + stroke_w <= x1.saturating_sub(2) {
            // Vertical stem
            paint_rect(snap, x, y0 + 2, x + stroke_w - 1, y1.saturating_sub(2), ink);
            // Crossbar on alternating glyphs
            let mid_y = (y0 + y1) / 2;
            if (x - x0) % (step * 2) == 2 {
                paint_rect(
                    snap,
                    x,
                    mid_y,
                    (x + stroke_w + gap / 2).min(x1.saturating_sub(2)),
                    (mid_y + stroke_w.saturating_sub(1)).min(y1.saturating_sub(2)),
                    ink,
                );
            }
            x += step;
        }
    }

    #[test]
    fn flat_card_style_and_inpaint_recover_exact_bg_and_ignore_noise_corners() {
        let bg = [242, 244, 248];
        let ink = [28, 34, 46];
        let mut snap = make_snapshot(180, 90, |_, _| bg);
        let box_rect = LensLineRect {
            x0: 20.0,
            y0: 24.0,
            x1: 156.0,
            y1: 48.0,
        };
        draw_synthetic_glyphs(&mut snap, (22, 26, 154, 46), 2, 7, ink);
        // Inject single-pixel extreme noise outliers at corners inside the text box.
        paint_rect(&mut snap, 20, 24, 20, 24, [255, 0, 255]);
        paint_rect(&mut snap, 156, 48, 156, 48, [0, 255, 0]);

        let style = analyze_block_style(&snap, 20.0, 24.0, 156.0, 48.0, &[box_rect]);
        assert_eq!(style.regime, BackgroundRegime::Flat);
        assert_eq!(style.bg_rgb, bg);
        assert_eq!(style.fg_rgb, ink);

        let inpainted = inpaint_text_regions_bgra(&snap, &[box_rect]);
        let inpainted_snap = OverlaySnapshot {
            bgra: inpainted,
            ..snap.clone()
        };
        let mut max_err = 0i32;
        for y in 24..=48 {
            for x in 20..=156 {
                let rgb = sample_snapshot_rgb(&inpainted_snap, x, y).unwrap();
                for c in 0..3 {
                    max_err = max_err.max((i32::from(rgb[c]) - i32::from(bg[c])).abs());
                }
            }
        }
        assert!(
            max_err <= 2,
            "expected flat card inpaint error <= 2 RGB levels, got {max_err}"
        );
    }

    #[test]
    fn horizontal_gradient_card_classifies_gradient_and_inpaints_with_low_mae() {
        let grad_rgb = |x: u32, _y: u32| -> [u8; 3] {
            let r = (30 + (x * 160) / 200).min(255) as u8;
            let g = (50 + (x * 110) / 200).min(255) as u8;
            let b = (190u32.saturating_sub((x * 100) / 200)) as u8;
            [r, g, b]
        };
        let clean = make_snapshot(200, 90, grad_rgb);
        let mut with_text = clean.clone();
        let line = LensLineRect {
            x0: 24.0,
            y0: 30.0,
            x1: 176.0,
            y1: 54.0,
        };
        draw_synthetic_glyphs(&mut with_text, (26, 32, 174, 52), 2, 8, [250, 250, 252]);

        let style = analyze_block_style(&with_text, 24.0, 30.0, 176.0, 54.0, &[line]);
        assert_eq!(style.regime, BackgroundRegime::Gradient);

        let inpainted = inpaint_text_regions_bgra(&with_text, &[line]);
        let inpainted_snap = OverlaySnapshot {
            bgra: inpainted,
            ..with_text.clone()
        };

        let mut err_sum = 0.0_f64;
        let mut flat_err_sum = 0.0_f64;
        let mut stroke_px = 0usize;
        for y in 30..=54 {
            for x in 24..=176 {
                let orig_px = sample_snapshot_rgb(&with_text, x, y).unwrap();
                let true_px = sample_snapshot_rgb(&clean, x, y).unwrap();
                if rgb_distance_l2(orig_px, true_px) > 20.0 {
                    let rec_px = sample_snapshot_rgb(&inpainted_snap, x, y).unwrap();
                    for c in 0..3 {
                        err_sum += (f64::from(rec_px[c]) - f64::from(true_px[c])).abs();
                        flat_err_sum += (f64::from(style.bg_rgb[c]) - f64::from(true_px[c])).abs();
                    }
                    stroke_px += 1;
                }
            }
        }
        assert!(stroke_px > 40, "expected synthetic strokes in test");
        let mae = err_sum / (stroke_px as f64 * 3.0);
        let flat_mae = flat_err_sum / (stroke_px as f64 * 3.0);
        assert!(
            mae < 6.0,
            "expected gradient inpaint MAE < 6.0, got {mae:.2}"
        );
        assert!(
            mae * 3.0 < flat_mae,
            "expected harmonic inpaint ({mae:.2}) to vastly outperform flat fill ({flat_mae:.2})"
        );
    }

    #[test]
    fn complex_checkerboard_background_classifies_complex_and_preserves_wcag_contrast() {
        let mut snap = make_snapshot(160, 80, |x, y| {
            if ((x / 2) + (y / 2)) % 2 == 0 {
                [36, 40, 48]
            } else {
                [112, 118, 128]
            }
        });
        let line = LensLineRect {
            x0: 20.0,
            y0: 24.0,
            x1: 140.0,
            y1: 48.0,
        };
        // Low-contrast gray text deliberately painted to verify contrast guard lifts ink.
        draw_synthetic_glyphs(&mut snap, (22, 26, 138, 46), 2, 7, [95, 100, 108]);

        let style = analyze_block_style(&snap, 20.0, 24.0, 140.0, 48.0, &[line]);
        assert_eq!(style.regime, BackgroundRegime::Complex);
        let cr = Color::rgb(style.fg_rgb[0], style.fg_rgb[1], style.fg_rgb[2]).contrast_ratio(
            Color::rgb(style.bg_rgb[0], style.bg_rgb[1], style.bg_rgb[2]),
        );
        assert!(cr >= 4.5, "expected WCAG contrast >= 4.5, got {cr:.2}");
    }

    #[test]
    fn font_weight_distinguishes_normal_and_bold_strokes() {
        let bg = [250, 250, 252];
        let ink = [18, 22, 30];
        let line = LensLineRect {
            x0: 20.0,
            y0: 20.0,
            x1: 160.0,
            y1: 50.0,
        };

        let mut normal_snap = make_snapshot(180, 70, |_, _| bg);
        draw_synthetic_glyphs(&mut normal_snap, (22, 22, 158, 48), 2, 12, ink);
        let normal_style = analyze_block_style(&normal_snap, 20.0, 20.0, 160.0, 50.0, &[line]);
        assert_eq!(normal_style.weight, LensFontWeight::Normal);

        let mut bold_snap = make_snapshot(180, 70, |_, _| bg);
        draw_synthetic_glyphs(&mut bold_snap, (22, 22, 158, 48), 6, 6, ink);
        let bold_style = analyze_block_style(&bold_snap, 20.0, 20.0, 160.0, 50.0, &[line]);
        assert_eq!(bold_style.weight, LensFontWeight::Bold);

        // White text on saturated emerald CTA button (`#10B981`) must preserve white polarity.
        let emerald = [16u8, 185, 129];
        let white = [255u8, 255, 255];
        let mut cta_snap = make_snapshot(180, 70, |_, _| emerald);
        draw_synthetic_glyphs(&mut cta_snap, (24, 22, 156, 48), 3, 8, white);
        let cta_style = analyze_block_style(&cta_snap, 20.0, 20.0, 160.0, 50.0, &[line]);
        assert!(
            cta_style.fg_rgb[0] >= 240 && cta_style.fg_rgb[1] >= 240 && cta_style.fg_rgb[2] >= 240,
            "expected white ink preserved on emerald button, got {:?}",
            cta_style.fg_rgb
        );
    }

    #[test]
    fn alignment_detects_multiline_left_center_right_and_centered_button() {
        let snap = make_snapshot(300, 140, |_, _| [245, 245, 248]);

        let left_lines = [
            LensLineRect {
                x0: 30.0,
                y0: 20.0,
                x1: 220.0,
                y1: 40.0,
            },
            LensLineRect {
                x0: 31.0,
                y0: 44.0,
                x1: 140.0,
                y1: 64.0,
            },
        ];
        assert_eq!(
            analyze_block_style(&snap, 30.0, 20.0, 220.0, 64.0, &left_lines).alignment,
            LensTextAlignment::Left
        );

        let center_lines = [
            LensLineRect {
                x0: 40.0,
                y0: 20.0,
                x1: 240.0,
                y1: 40.0,
            },
            LensLineRect {
                x0: 90.0,
                y0: 44.0,
                x1: 190.0,
                y1: 64.0,
            },
        ];
        assert_eq!(
            analyze_block_style(&snap, 40.0, 20.0, 240.0, 64.0, &center_lines).alignment,
            LensTextAlignment::Center
        );

        let right_lines = [
            LensLineRect {
                x0: 40.0,
                y0: 20.0,
                x1: 240.0,
                y1: 40.0,
            },
            LensLineRect {
                x0: 130.0,
                y0: 44.0,
                x1: 240.0,
                y1: 64.0,
            },
        ];
        assert_eq!(
            analyze_block_style(&snap, 40.0, 20.0, 240.0, 64.0, &right_lines).alignment,
            LensTextAlignment::Right
        );

        // Single-line centered pill button: blue button inside dark window.
        let mut btn_snap = make_snapshot(320, 120, |_, _| [24, 26, 32]);
        paint_rect(&mut btn_snap, 60, 30, 260, 82, [38, 99, 235]);
        draw_synthetic_glyphs(&mut btn_snap, (118, 46, 202, 66), 2, 6, [252, 252, 255]);
        let btn_line = LensLineRect {
            x0: 118.0,
            y0: 46.0,
            x1: 202.0,
            y1: 66.0,
        };
        assert_eq!(
            analyze_block_style(&btn_snap, 118.0, 46.0, 202.0, 66.0, &[btn_line]).alignment,
            LensTextAlignment::Center
        );
    }

    #[test]
    fn split_translation_handles_proportional_explicit_cjk_emoji_and_short_text() {
        let lines3 = [
            LensLineRect {
                x0: 0.0,
                y0: 0.0,
                x1: 200.0,
                y1: 20.0,
            },
            LensLineRect {
                x0: 0.0,
                y0: 24.0,
                x1: 100.0,
                y1: 44.0,
            },
            LensLineRect {
                x0: 0.0,
                y0: 48.0,
                x1: 100.0,
                y1: 68.0,
            },
        ];

        // Explicit matching newlines preserved directly.
        let explicit = split_translation_across_lines("Line one\nLine two\nLine three", &lines3);
        assert_eq!(explicit, vec!["Line one", "Line two", "Line three"]);

        // Proportional Latin distribution: first line twice as wide gets more words.
        let prop = split_translation_across_lines(
            "alpha beta gamma delta epsilon zeta eta theta",
            &lines3,
        );
        assert_eq!(prop.len(), 3);
        assert!(prop[0].len() > prop[1].len());
        assert_eq!(
            prop.join(" "),
            "alpha beta gamma delta epsilon zeta eta theta"
        );

        // CJK without spaces splits cleanly on UTF-8 char boundaries.
        let cjk = split_translation_across_lines("这是一段用于测试多行比例分配的中文文本", &lines3);
        assert_eq!(cjk.len(), 3);
        assert_eq!(cjk.concat(), "这是一段用于测试多行比例分配的中文文本");
        assert!(cjk[0].chars().count() > cjk[1].chars().count());

        // Multibyte emoji without spaces.
        let emoji = split_translation_across_lines("🚀🔥✨🎉💡🛠️⚡🎯", &lines3);
        assert_eq!(emoji.len(), 3);
        assert_eq!(emoji.concat(), "🚀🔥✨🎉💡🛠️⚡🎯");

        // Short text with extra lines leaves trailing empty strings.
        let short = split_translation_across_lines("Hello world", &lines3);
        assert_eq!(short, vec!["Hello", "world", ""]);

        // Empty lines returns empty.
        assert!(split_translation_across_lines("Anything", &[]).is_empty());
    }

    #[test]
    fn obstacle_clearance_respects_neighbors_and_stops_at_dark_border() {
        // White card with a dark vertical divider at x = 180.
        let mut snap = make_snapshot(400, 220, |_, _| [245, 247, 250]);
        paint_rect(&mut snap, 180, 0, 183, 219, [20, 24, 30]);

        let orig = DipRect::new(100.0, 60.0, 150.0, 84.0);
        let left_neighbor = DipRect::new(20.0, 60.0, 88.0, 84.0);
        let below_neighbor = DipRect::new(100.0, 108.0, 170.0, 132.0);
        let right_neighbor = DipRect::new(230.0, 60.0, 300.0, 84.0);
        let all = [orig, left_neighbor, below_neighbor, right_neighbor];
        let monitor = DipRect::new(0.0, 0.0, 400.0, 220.0);

        let bounds = compute_obstacle_clearance(orig, 0, &all, &snap, monitor);
        assert!(bounds.left >= left_neighbor.right + CLEARANCE_MARGIN_PX - 1e-3);
        assert!(
            bounds.right <= 178.5,
            "expected rightward raycast to stop before dark border at x=180, got {}",
            bounds.right
        );
        assert!(bounds.right >= orig.right);
        assert!(bounds.bottom <= below_neighbor.top - CLEARANCE_MARGIN_PX + 1e-3);
        assert!(bounds.left <= bounds.right && bounds.top <= bounds.bottom);
    }

    #[test]
    fn tight_neighbor_lines_do_not_leak_ink_into_harmonic_inpaint() {
        let grad_rgb = |x: u32, _y: u32| -> [u8; 3] {
            let r = (180 + (x * 60) / 200).min(255) as u8;
            let g = (190 + (x * 50) / 200).min(255) as u8;
            let b = (210u32.saturating_sub((x * 50) / 200)) as u8;
            [r, g, b]
        };
        let clean = make_snapshot(200, 100, grad_rgb);
        let mut with_text = clean.clone();

        // Two tight lines separated by only 1 px (y = 39). Paint dense contrasting ink
        // right up to the facing edges so any neighbor leakage would corrupt the gradient.
        let line0 = LensLineRect {
            x0: 24.0,
            y0: 22.0,
            x1: 176.0,
            y1: 38.0,
        };
        let line1 = LensLineRect {
            x0: 24.0,
            y0: 40.0,
            x1: 176.0,
            y1: 56.0,
        };
        draw_synthetic_glyphs(&mut with_text, (26, 22, 174, 38), 2, 6, [15, 20, 30]);
        paint_rect(&mut with_text, 24, 40, 176, 44, [255, 0, 220]);
        draw_synthetic_glyphs(&mut with_text, (26, 42, 174, 56), 2, 6, [255, 0, 220]);

        let inpainted = inpaint_text_regions_bgra(&with_text, &[line0, line1]);
        let inpainted_snap = OverlaySnapshot {
            bgra: inpainted,
            ..with_text.clone()
        };

        let mut max_err_line0 = 0i32;
        for y in 22..=38 {
            for x in 24..=176 {
                let rec = sample_snapshot_rgb(&inpainted_snap, x, y).unwrap();
                let truth = sample_snapshot_rgb(&clean, x, y).unwrap();
                for c in 0..3 {
                    max_err_line0 =
                        max_err_line0.max((i32::from(rec[c]) - i32::from(truth[c])).abs());
                }
            }
        }
        assert!(
            max_err_line0 <= 12,
            "expected no magenta neighbor ink leakage into line0, got max RGB error {max_err_line0}"
        );
    }

    #[test]
    fn thin_1px_gray_and_cleartype_subpixel_fringes_are_completely_erased() {
        let bg = [250, 250, 250];
        let black = [10, 10, 10];
        let mut snap = make_snapshot(180, 80, |_, _| bg);
        let line = LensLineRect {
            x0: 20.0,
            y0: 24.0,
            x1: 160.0,
            y1: 44.0,
        };
        // Full black glyphs in the left half of the box (pushes Otsu threshold to ~127).
        draw_synthetic_glyphs(&mut snap, (22, 26, 96, 42), 2, 6, black);
        // Isolated 1 px gray thin stroke (residual ~ 46.8) and single-channel ClearType R/B
        // subpixel fringes (dr/db = 35 -> boosted residual ~ 50.75) in the right half.
        paint_rect(&mut snap, 112, 26, 112, 42, [223, 223, 223]);
        paint_rect(&mut snap, 126, 26, 126, 42, [215, 250, 250]);
        paint_rect(&mut snap, 140, 26, 140, 42, [250, 250, 215]);

        let inpainted = inpaint_text_regions_bgra(&snap, &[line]);
        let inpainted_snap = OverlaySnapshot {
            bgra: inpainted,
            ..snap.clone()
        };

        for &fx in &[112i32, 126, 140] {
            for fy in 26..=42 {
                let rgb = sample_snapshot_rgb(&inpainted_snap, fx, fy).unwrap();
                let err = (i32::from(rgb[0]) - i32::from(bg[0]))
                    .abs()
                    .max((i32::from(rgb[1]) - i32::from(bg[1])).abs())
                    .max((i32::from(rgb[2]) - i32::from(bg[2])).abs());
                assert!(
                    err <= 2,
                    "expected fringe at ({fx}, {fy}) to be erased to {bg:?}, got {rgb:?}"
                );
            }
        }
    }

    #[test]
    fn split_translation_keeps_single_latin_word_intact_splits_cjk_and_guards_f32_max() {
        let equal_lines = [
            LensLineRect {
                x0: 0.0,
                y0: 0.0,
                x1: 120.0,
                y1: 20.0,
            },
            LensLineRect {
                x0: 0.0,
                y0: 24.0,
                x1: 120.0,
                y1: 44.0,
            },
        ];
        assert_eq!(
            split_translation_across_lines("Settings", &equal_lines),
            vec!["Settings", ""]
        );

        let wider_second = [
            LensLineRect {
                x0: 0.0,
                y0: 0.0,
                x1: 80.0,
                y1: 20.0,
            },
            LensLineRect {
                x0: 0.0,
                y0: 24.0,
                x1: 200.0,
                y1: 44.0,
            },
        ];
        assert_eq!(
            split_translation_across_lines("Settings", &wider_second),
            vec!["", "Settings"]
        );

        // Unspaced CJK still distributes across lines.
        let cjk = split_translation_across_lines("日本語設定項目", &equal_lines);
        assert_eq!(cjk.len(), 2);
        assert!(!cjk[0].is_empty() && !cjk[1].is_empty());
        assert_eq!(cjk.concat(), "日本語設定項目");

        // Extreme f32::MAX spans must not overflow to Inf/NaN.
        let extreme_lines = [
            LensLineRect {
                x0: -f32::MAX,
                y0: 0.0,
                x1: f32::MAX,
                y1: 20.0,
            },
            LensLineRect {
                x0: -f32::MAX,
                y0: 24.0,
                x1: f32::MAX,
                y1: 44.0,
            },
        ];
        let extreme = split_translation_across_lines("one two three four", &extreme_lines);
        assert_eq!(extreme.len(), 2);
        assert!(!extreme[0].is_empty() && !extreme[1].is_empty());
        assert_eq!(extreme.join(" "), "one two three four");
    }

    #[test]
    fn obstacle_clearance_upward_raycast_stops_below_upper_dark_divider() {
        let mut snap = make_snapshot(320, 220, |_, _| [245, 247, 250]);
        // Horizontal dark divider bar above `orig` at y = 48..=51.
        paint_rect(&mut snap, 0, 48, 319, 51, [20, 24, 30]);

        let orig = DipRect::new(80.0, 60.0, 240.0, 140.0);
        let monitor = DipRect::new(0.0, 0.0, 320.0, 220.0);
        let bounds = compute_obstacle_clearance(orig, 0, &[orig], &snap, monitor);

        assert!(
            bounds.top >= 52.5,
            "expected upward raycast to clamp top below dark divider at y=51, got {}",
            bounds.top
        );
        assert!(bounds.top <= orig.top);
    }

    fn arb_extreme_f32() -> impl Strategy<Value = f32> {
        prop_oneof![
            Just(f32::NAN),
            Just(f32::INFINITY),
            Just(f32::NEG_INFINITY),
            Just(0.0_f32),
            Just(-0.0_f32),
            Just(f32::MAX),
            Just(f32::MIN),
            -500.0_f32..1500.0_f32,
        ]
    }

    fn arb_dip_rect() -> impl Strategy<Value = DipRect> {
        (
            arb_extreme_f32(),
            arb_extreme_f32(),
            arb_extreme_f32(),
            arb_extreme_f32(),
        )
            .prop_map(|(left, top, right, bottom)| DipRect {
                left,
                top,
                right,
                bottom,
            })
    }

    fn arb_line_rect() -> impl Strategy<Value = LensLineRect> {
        (
            arb_extreme_f32(),
            arb_extreme_f32(),
            arb_extreme_f32(),
            arb_extreme_f32(),
        )
            .prop_map(|(x0, y0, x1, y1)| LensLineRect { x0, y0, x1, y1 })
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            failure_persistence: None,
            cases: 256,
            ..ProptestConfig::default()
        })]

        #[test]
        fn split_translation_never_panics_and_preserves_all_non_whitespace_tokens(
            text in "[a-zA-Z0-9 \t\n\u{4E00}-\u{4E20}\u{1F600}-\u{1F610}]{0,80}",
            lines in prop::collection::vec(arb_line_rect(), 0..8),
        ) {
            let parts = split_translation_across_lines(&text, &lines);
            prop_assert_eq!(parts.len(), lines.len());
            if !lines.is_empty() {
                let expected_compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
                let actual_compact: String = parts
                    .iter()
                    .flat_map(|s| s.chars())
                    .filter(|c| !c.is_whitespace())
                    .collect();
                prop_assert_eq!(actual_compact, expected_compact);
            }
        }

        #[test]
        fn obstacle_clearance_always_finite_ordered_and_zero_overlap_on_disjoint_blocks(
            orig in arb_dip_rect(),
            others in prop::collection::vec(arb_dip_rect(), 0..6),
            monitor in arb_dip_rect(),
        ) {
            let snap = make_snapshot(64, 48, |_, _| [240, 242, 245]);
            let mut all = Vec::with_capacity(others.len() + 1);
            all.push(orig);
            all.extend_from_slice(&others);

            let bounds = compute_obstacle_clearance(orig, 0, &all, &snap, monitor);
            prop_assert!(bounds.left.is_finite());
            prop_assert!(bounds.top.is_finite());
            prop_assert!(bounds.right.is_finite());
            prop_assert!(bounds.bottom.is_finite());
            prop_assert!(bounds.left <= bounds.right);
            prop_assert!(bounds.top <= bounds.bottom);
        }

        #[test]
        fn obstacle_clearance_never_overlaps_disjoint_finite_neighbors(
            ox in 20.0_f32..240.0_f32,
            oy in 20.0_f32..160.0_f32,
            ow in 12.0_f32..60.0_f32,
            oh in 12.0_f32..36.0_f32,
            neighbors in prop::collection::vec(
                (10.0_f32..320.0_f32, 10.0_f32..200.0_f32, 10.0_f32..60.0_f32, 10.0_f32..36.0_f32),
                1..6,
            ),
        ) {
            let snap = make_snapshot(360, 240, |_, _| [240, 242, 245]);
            let monitor = DipRect::new(0.0, 0.0, 360.0, 240.0);
            let orig = DipRect::xywh(ox, oy, ow, oh);
            let mut all = vec![orig];
            for (nx, ny, nw, nh) in neighbors {
                let candidate = DipRect::xywh(nx, ny, nw, nh);
                if !orig.intersects(candidate) {
                    all.push(candidate);
                }
            }

            let bounds = compute_obstacle_clearance(orig, 0, &all, &snap, monitor);
            let clearance_rect = DipRect::new(bounds.left, bounds.top, bounds.right, bounds.bottom);
            prop_assert!(bounds.left >= 4.0 - 1e-4 && bounds.right <= 356.0 + 1e-4);
            prop_assert!(bounds.top >= 4.0 - 1e-4 && bounds.bottom <= 236.0 + 1e-4);
            for &other in all.iter().skip(1) {
                prop_assert!(
                    !clearance_rect.intersects(other),
                    "clearance {:?} overlapped disjoint neighbor {:?} (orig={:?})",
                    clearance_rect,
                    other,
                    orig
                );
            }
        }

        #[test]
        fn analyze_and_inpaint_never_panic_on_extreme_inputs(
            x0 in arb_extreme_f32(),
            y0 in arb_extreme_f32(),
            x1 in arb_extreme_f32(),
            y1 in arb_extreme_f32(),
            lines in prop::collection::vec(arb_line_rect(), 0..4),
        ) {
            let snap = make_snapshot(32, 24, |x, y| [(x * 7) as u8, (y * 9) as u8, 128]);
            let _style = analyze_block_style(&snap, x0, y0, x1, y1, &lines);
            let out = inpaint_text_regions_bgra(&snap, &lines);
            prop_assert_eq!(out.len(), snap.bgra.len());
        }
    }
}
