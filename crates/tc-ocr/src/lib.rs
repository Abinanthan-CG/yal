//! Pure-Rust neural OCR engine running Apache-2.0 **`PP-OCRv6 Small`** ONNX weights
//! directly on **`rten`** (zero OpenCV, zero Python, zero C++ DLLs).
//!
//! Designed to execute inside YAL's ephemeral `--ocr-worker` subprocess so inference
//! memory (~80 MiB peak) is reclaimed 100% by Windows when idle.

pub mod models;

use std::collections::VecDeque;

use rten::Model;
use rten_tensor::prelude::*;
use rten_tensor::NdTensor;

pub use models::{
    ensure_models_with, verify_file_sha256, ModelArtifact, ModelError, ModelPaths, DET_ARTIFACT,
    DICT_ARTIFACT, PP_OCRV6_SMALL_ARTIFACTS, REC_ARTIFACT,
};

/// Maximum image side fed into the DBNet detector (preserves sharp 150% DPI text).
const DET_MAX_SIDE: f32 = 1280.0;
/// Pixel probability threshold for DBNet connected components (official `det_inference.yml`).
const DET_THRESH: f32 = 0.2;
/// Minimum mean score inside a candidate text box (official `det_inference.yml`).
const DET_BOX_THRESH: f32 = 0.45;
/// Unclip expansion factor around detected text polygons (slightly generous for `_` & descenders).
const DET_UNCLIP_RATIO: f32 = 1.5;
/// Fixed input height expected by `PP-OCRv6 Small` recognition (`rec_inference.yml`).
const REC_INPUT_HEIGHT: u32 = 48;
/// Maximum recognition strip width (`rec_inference.yml`).
const REC_MAX_WIDTH: u32 = 3200;

/// Errors returned by [`NeuralOcrEngine`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NeuralOcrError {
    #[error("cannot run OCR on an empty or invalid RGBA image buffer")]
    InvalidImage,
    #[error("failed to load detection model: {0}")]
    LoadDet(String),
    #[error("failed to load recognition model: {0}")]
    LoadRec(String),
    #[error("failed to read character dictionary: {0}")]
    LoadDict(String),
    #[error("detection inference failed: {0}")]
    DetRun(String),
    #[error("recognition inference failed: {0}")]
    RecRun(String),
}

/// Detected axis-aligned text region in source image pixel coordinates.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TextBox {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub score: f32,
}

/// Recognized OCR text line together with its physical pixel bounding box in the source image.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrLineBox {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub text: String,
    pub score: f32,
}

/// A coherent paragraph or UI text block formed by grouping vertically adjacent [`OcrLineBox`]es.
#[derive(Debug, Clone, PartialEq)]
pub struct TextBlock {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub text: String,
    pub line_count: usize,
    pub lines: Vec<OcrLineBox>,
}

/// Loaded pure-Rust `PP-OCRv6 Small` detection + recognition engine.
pub struct NeuralOcrEngine {
    det: Model,
    rec: Model,
    dict: Vec<String>,
}

impl NeuralOcrEngine {
    /// Load the `PP-OCRv6 Small` detector, recognizer, and character dictionary from `paths`.
    pub fn load(paths: &ModelPaths) -> Result<Self, NeuralOcrError> {
        let det =
            Model::load_file(&paths.det).map_err(|err| NeuralOcrError::LoadDet(err.to_string()))?;
        let rec =
            Model::load_file(&paths.rec).map_err(|err| NeuralOcrError::LoadRec(err.to_string()))?;
        let dict_raw = std::fs::read_to_string(&paths.dict)
            .map_err(|err| NeuralOcrError::LoadDict(err.to_string()))?;
        let dict: Vec<String> = dict_raw
            .lines()
            .map(|line| line.trim_end_matches('\r').to_string())
            .collect();
        if dict.is_empty() {
            return Err(NeuralOcrError::LoadDict(
                "character dictionary is empty".to_string(),
            ));
        }
        Ok(Self { det, rec, dict })
    }

    /// Run full detection + recognition over a tightly-packed 32-bit RGBA (`[R, G, B, A]`) buffer
    /// and return recognized text lines in reading order.
    pub fn recognize_rgba(
        &self,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> Result<Vec<String>, NeuralOcrError> {
        Ok(self
            .recognize_rgba_boxes(rgba, width, height)?
            .into_iter()
            .map(|b| b.text)
            .collect())
    }

    /// Run full detection + recognition over a tightly-packed 32-bit RGBA (`[R, G, B, A]`) buffer
    /// and return each recognized text line together with its pixel bounding box in reading order.
    pub fn recognize_rgba_boxes(
        &self,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> Result<Vec<OcrLineBox>, NeuralOcrError> {
        if width == 0 || height == 0 {
            return Err(NeuralOcrError::InvalidImage);
        }
        let expected_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or(NeuralOcrError::InvalidImage)?;
        if rgba.len() != expected_len {
            return Err(NeuralOcrError::InvalidImage);
        }

        let boxes = self.detect_lines(rgba, width, height)?;
        let mut out = Vec::with_capacity(boxes.len());
        for text_box in &boxes {
            let text = self.recognize_box(rgba, width, height, text_box)?;
            if !text.trim().is_empty() {
                out.push(OcrLineBox {
                    x0: text_box.x0,
                    y0: text_box.y0,
                    x1: text_box.x1,
                    y1: text_box.y1,
                    text,
                    score: text_box.score,
                });
            }
        }
        Ok(out)
    }

    fn detect_lines(
        &self,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> Result<Vec<TextBox>, NeuralOcrError> {
        let max_side = width.max(height) as f32;
        let ratio = if max_side > DET_MAX_SIDE {
            DET_MAX_SIDE / max_side
        } else {
            1.0
        };
        let rw = (((width as f32 * ratio) / 32.0).round().max(1.0) as u32) * 32;
        let rh = (((height as f32 * ratio) / 32.0).round().max(1.0) as u32) * 32;

        // Official PP-OCRv6 det normalization: BGR channel order, scale 1/255, ImageNet mean/std.
        const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
        const STD: [f32; 3] = [0.229, 0.224, 0.225];
        let plane = (rh as usize) * (rw as usize);
        let mut data = vec![0.0f32; 3 * plane];
        let sx_scale = width as f32 / rw as f32;
        let sy_scale = height as f32 / rh as f32;

        for y in 0..rh {
            let sy = (y as f32 + 0.5) * sy_scale - 0.5;
            for x in 0..rw {
                let sx = (x as f32 + 0.5) * sx_scale - 0.5;
                let rgb = bilerp_rgba(rgba, width, height, sx, sy);
                let bgr = [rgb[2] / 255.0, rgb[1] / 255.0, rgb[0] / 255.0];
                let idx = (y as usize) * (rw as usize) + (x as usize);
                data[idx] = (bgr[0] - MEAN[0]) / STD[0];
                data[plane + idx] = (bgr[1] - MEAN[1]) / STD[1];
                data[2 * plane + idx] = (bgr[2] - MEAN[2]) / STD[2];
            }
        }

        let input = NdTensor::from_data([1, 3, rh as usize, rw as usize], data);
        let in_id =
            *self.det.input_ids().first().ok_or_else(|| {
                NeuralOcrError::DetRun("detector model has no inputs".to_string())
            })?;
        let out_id =
            *self.det.output_ids().first().ok_or_else(|| {
                NeuralOcrError::DetRun("detector model has no outputs".to_string())
            })?;

        let outputs = self
            .det
            .run(vec![(in_id, input.view().into())], &[out_id], None)
            .map_err(|err| NeuralOcrError::DetRun(err.to_string()))?;
        let prob: NdTensor<f32, 4> = outputs
            .into_iter()
            .next()
            .ok_or_else(|| NeuralOcrError::DetRun("detector returned no output".to_string()))?
            .try_into()
            .map_err(|err| NeuralOcrError::DetRun(format!("unexpected det tensor shape: {err}")))?;

        let map = prob
            .data()
            .ok_or_else(|| NeuralOcrError::DetRun("detector output not contiguous".to_string()))?;
        let mh = prob.size(2);
        let mw = prob.size(3);

        let boxes = extract_db_boxes(map, mw, mh, sx_scale, sy_scale, width as f32, height as f32);
        Ok(sort_and_merge_same_line_boxes_with_image(
            boxes, rgba, width, height,
        ))
    }

    fn recognize_box(
        &self,
        rgba: &[u8],
        width: u32,
        height: u32,
        text_box: &TextBox,
    ) -> Result<String, NeuralOcrError> {
        let bw = (text_box.x1 - text_box.x0).max(1.0);
        let bh = (text_box.y1 - text_box.y0).max(1.0);
        let rec_w = ((bw / bh * REC_INPUT_HEIGHT as f32).ceil() as u32).clamp(16, REC_MAX_WIDTH);

        // Official PP-OCRv6 rec normalization: BGR channel order mapped to [-1.0, 1.0].
        let plane = (REC_INPUT_HEIGHT as usize) * (rec_w as usize);
        let mut data = vec![0.0f32; 3 * plane];
        for y in 0..REC_INPUT_HEIGHT {
            let sy = text_box.y0 + (y as f32 + 0.5) * (bh / REC_INPUT_HEIGHT as f32) - 0.5;
            for x in 0..rec_w {
                let sx = text_box.x0 + (x as f32 + 0.5) * (bw / rec_w as f32) - 0.5;
                let rgb = bilerp_rgba(rgba, width, height, sx, sy);
                let idx = (y as usize) * (rec_w as usize) + (x as usize);
                data[idx] = (rgb[2] / 255.0 - 0.5) / 0.5;
                data[plane + idx] = (rgb[1] / 255.0 - 0.5) / 0.5;
                data[2 * plane + idx] = (rgb[0] / 255.0 - 0.5) / 0.5;
            }
        }

        let input = NdTensor::from_data([1, 3, REC_INPUT_HEIGHT as usize, rec_w as usize], data);
        let in_id =
            *self.rec.input_ids().first().ok_or_else(|| {
                NeuralOcrError::RecRun("recognizer model has no inputs".to_string())
            })?;
        let out_id =
            *self.rec.output_ids().first().ok_or_else(|| {
                NeuralOcrError::RecRun("recognizer model has no outputs".to_string())
            })?;

        let outputs = self
            .rec
            .run(vec![(in_id, input.view().into())], &[out_id], None)
            .map_err(|err| NeuralOcrError::RecRun(err.to_string()))?;
        let logits: NdTensor<f32, 3> = outputs
            .into_iter()
            .next()
            .ok_or_else(|| NeuralOcrError::RecRun("recognizer returned no output".to_string()))?
            .try_into()
            .map_err(|err| NeuralOcrError::RecRun(format!("unexpected rec tensor shape: {err}")))?;

        let steps = logits.size(1);
        let classes = logits.size(2);
        let raw = logits.data().ok_or_else(|| {
            NeuralOcrError::RecRun("recognizer output not contiguous".to_string())
        })?;

        Ok(ctc_greedy_decode(raw, steps, classes, &self.dict))
    }
}

fn bilerp_rgba(rgba: &[u8], w: u32, h: u32, sx: f32, sy: f32) -> [f32; 3] {
    if w == 0 || h == 0 {
        return [0.0; 3];
    }
    let Some(expected_len) = (w as usize)
        .checked_mul(h as usize)
        .and_then(|px| px.checked_mul(4))
    else {
        return [0.0; 3];
    };
    if rgba.len() < expected_len {
        return [0.0; 3];
    }
    let max_x = (w - 1) as f32;
    let max_y = (h - 1) as f32;
    let sx = if sx.is_nan() {
        0.0
    } else {
        sx.clamp(0.0, max_x)
    };
    let sy = if sy.is_nan() {
        0.0
    } else {
        sy.clamp(0.0, max_y)
    };
    let x0 = (sx.floor() as u32).min(w - 1);
    let y0 = (sy.floor() as u32).min(h - 1);
    let x1 = x0.saturating_add(1).min(w - 1);
    let y1 = y0.saturating_add(1).min(h - 1);
    let fx = (sx - x0 as f32).clamp(0.0, 1.0);
    let fy = (sy - y0 as f32).clamp(0.0, 1.0);

    let sample = |x: u32, y: u32| -> [f32; 3] {
        let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
        [rgba[idx] as f32, rgba[idx + 1] as f32, rgba[idx + 2] as f32]
    };

    let p00 = sample(x0, y0);
    let p10 = sample(x1, y0);
    let p01 = sample(x0, y1);
    let p11 = sample(x1, y1);
    let mut out = [0.0f32; 3];
    for c in 0..3 {
        let top = p00[c] * (1.0 - fx) + p10[c] * fx;
        let bot = p01[c] * (1.0 - fx) + p11[c] * fx;
        out[c] = top * (1.0 - fy) + bot * fy;
    }
    out
}

fn extract_db_boxes(
    map: &[f32],
    mw: usize,
    mh: usize,
    sx_scale: f32,
    sy_scale: f32,
    src_w: f32,
    src_h: f32,
) -> Vec<TextBox> {
    let Some(total) = mh.checked_mul(mw) else {
        return Vec::new();
    };
    if total == 0
        || map.len() < total
        || !sx_scale.is_finite()
        || !sy_scale.is_finite()
        || sx_scale <= 0.0
        || sy_scale <= 0.0
        || !src_w.is_finite()
        || !src_h.is_finite()
        || src_w <= 0.0
        || src_h <= 0.0
    {
        return Vec::new();
    }

    let mut visited = vec![false; total];
    let mut boxes = Vec::new();
    let mut queue = VecDeque::new();

    for sy in 0..mh {
        for sx in 0..mw {
            let start = sy * mw + sx;
            if visited[start] || !map[start].is_finite() || map[start] <= DET_THRESH {
                continue;
            }
            visited[start] = true;
            queue.push_back((sx, sy));
            let (mut min_x, mut max_x, mut min_y, mut max_y) = (sx, sx, sy, sy);
            let mut count = 0usize;

            while let Some((cx, cy)) = queue.pop_front() {
                count += 1;
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);

                for (nx, ny) in [
                    (cx.wrapping_sub(1), cy),
                    (cx + 1, cy),
                    (cx, cy.wrapping_sub(1)),
                    (cx, cy + 1),
                ] {
                    if nx < mw && ny < mh {
                        let nidx = ny * mw + nx;
                        if !visited[nidx] && map[nidx].is_finite() && map[nidx] > DET_THRESH {
                            visited[nidx] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }

            let bw = (max_x - min_x + 1) as f32;
            let bh = (max_y - min_y + 1) as f32;
            if bw < 2.0 || bh < 2.0 || count < 4 {
                continue;
            }

            let mut box_sum = 0.0f32;
            let mut box_cnt = 0usize;
            for yy in min_y..=max_y {
                for xx in min_x..=max_x {
                    box_sum += map[yy * mw + xx];
                    box_cnt += 1;
                }
            }
            let score = box_sum / box_cnt.max(1) as f32;
            if !score.is_finite() || score < DET_BOX_THRESH {
                continue;
            }

            // Axis-aligned DB unclip: distance = area * unclip_ratio / perimeter.
            // Extra horizontal + bottom margin ensures underscores `_`, quotes, and braces stay unclipped.
            let d = (bw * bh) * DET_UNCLIP_RATIO / (2.0 * (bw + bh));
            let x0 = ((min_x as f32 - d - 2.0).max(0.0) * sx_scale).clamp(0.0, src_w);
            let x1 = ((max_x as f32 + 1.0 + d + 2.0).min(mw as f32) * sx_scale).clamp(0.0, src_w);
            let y0 = ((min_y as f32 - d - 1.0).max(0.0) * sy_scale).clamp(0.0, src_h);
            let y1 = ((max_y as f32 + 1.0 + d + 1.5).min(mh as f32) * sy_scale).clamp(0.0, src_h);
            if x1 - x0 >= 4.0 && y1 - y0 >= 4.0 {
                boxes.push(TextBox {
                    x0,
                    y0,
                    x1,
                    y1,
                    score,
                });
            }
        }
    }

    boxes
}

fn is_valid_rgba(rgba: &[u8], width: u32, height: u32) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        == Some(rgba.len())
}

#[inline]
fn pixel_luma(rgba: &[u8], width: u32, x: u32, y: u32) -> f32 {
    let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
    0.299 * rgba[idx] as f32 + 0.587 * rgba[idx + 1] as f32 + 0.114 * rgba[idx + 2] as f32
}

fn median_f32(values: &mut [f32]) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f32::total_cmp);
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        Some(values[mid])
    } else {
        Some(0.5 * (values[mid - 1] + values[mid]))
    }
}

fn rgb_distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dr = a[0] - b[0];
    let dg = a[1] - b[1];
    let db = a[2] - b[2];
    (dr * dr + dg * dg + db * db).sqrt()
}

fn sample_border_bg_rgb(
    rgba: &[u8],
    width: u32,
    height: u32,
    [x0, y0, x1, y1]: [f32; 4],
    include_sides: bool,
) -> Option<[f32; 3]> {
    if !is_valid_rgba(rgba, width, height)
        || !x0.is_finite()
        || !y0.is_finite()
        || !x1.is_finite()
        || !y1.is_finite()
    {
        return None;
    }
    let max_x = (width - 1) as i64;
    let max_y = (height - 1) as i64;
    let x_lo = (x0.floor() as i64).clamp(0, max_x) as u32;
    let x_hi = (x1.ceil() as i64)
        .saturating_sub(1)
        .clamp(x_lo as i64, max_x) as u32;
    let y_lo = (y0.floor() as i64).clamp(0, max_y) as u32;
    let y_hi = (y1.ceil() as i64)
        .saturating_sub(1)
        .clamp(y_lo as i64, max_y) as u32;

    let y_above = (y0.floor() as i64).saturating_sub(2).clamp(0, max_y) as u32;
    let y_below = (y1.ceil() as i64).saturating_add(1).clamp(0, max_y) as u32;

    let mut rs = Vec::with_capacity(48);
    let mut gs = Vec::with_capacity(48);
    let mut bs = Vec::with_capacity(48);

    let mut push_px = |x: u32, y: u32| {
        let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
        rs.push(rgba[idx] as f32);
        gs.push(rgba[idx + 1] as f32);
        bs.push(rgba[idx + 2] as f32);
    };

    let x_step = ((x_hi - x_lo).saturating_add(1) / 16).max(1);
    for y in [y_above, y_below] {
        let mut x = x_lo;
        loop {
            push_px(x, y);
            if x == x_hi {
                break;
            }
            x = x.saturating_add(x_step).min(x_hi);
        }
    }

    if include_sides {
        let x_left = (x0.floor() as i64).saturating_sub(2).clamp(0, max_x) as u32;
        let x_right = (x1.ceil() as i64).saturating_add(1).clamp(0, max_x) as u32;
        let y_step = ((y_hi - y_lo).saturating_add(1) / 8).max(1);
        for x in [x_left, x_right] {
            let mut y = y_lo;
            loop {
                push_px(x, y);
                if y == y_hi {
                    break;
                }
                y = y.saturating_add(y_step).min(y_hi);
            }
        }
    }

    Some([
        median_f32(&mut rs)?,
        median_f32(&mut gs)?,
        median_f32(&mut bs)?,
    ])
}

fn has_vertical_divider_barrier(
    rgba: &[u8],
    width: u32,
    height: u32,
    a: &TextBox,
    b: &TextBox,
) -> bool {
    if width < 3
        || height < 4
        || !is_valid_rgba(rgba, width, height)
        || !a.x1.is_finite()
        || !a.y0.is_finite()
        || !a.y1.is_finite()
        || !b.x0.is_finite()
        || !b.y0.is_finite()
        || !b.y1.is_finite()
    {
        return false;
    }
    let x_lo = (a.x1.ceil() as i64).saturating_add(1).max(1);
    let x_hi = (b.x0.floor() as i64)
        .saturating_sub(1)
        .min((width as i64).saturating_sub(2));
    if x_lo > x_hi {
        return false;
    }
    let y_top = a.y0.min(b.y0).floor().clamp(0.0, height as f32) as u32;
    let y_bot = a.y1.max(b.y1).ceil().clamp(0.0, height as f32) as u32;
    let rows = y_bot.saturating_sub(y_top);
    if rows < 4 {
        return false;
    }

    for x in (x_lo as u32)..=(x_hi as u32) {
        let mut edge_rows = 0u32;
        let mut grad_sum = 0.0f32;
        for y in y_top..y_bot {
            let g =
                (pixel_luma(rgba, width, x + 1, y) - pixel_luma(rgba, width, x - 1, y)).abs() * 0.5;
            grad_sum += g;
            if g >= 24.0 {
                edge_rows += 1;
            }
        }
        let coverage = edge_rows as f32 / rows as f32;
        let mean_grad = grad_sum / rows as f32;
        if coverage >= 0.75 && mean_grad >= 28.0 {
            return true;
        }
    }
    false
}

fn has_horizontal_divider_barrier(
    rgba: &[u8],
    width: u32,
    height: u32,
    x_ov_lo: f32,
    x_ov_hi: f32,
    upper_y1: f32,
    lower_y0: f32,
) -> bool {
    if width < 4
        || height < 3
        || !is_valid_rgba(rgba, width, height)
        || !x_ov_lo.is_finite()
        || !x_ov_hi.is_finite()
        || !upper_y1.is_finite()
        || !lower_y0.is_finite()
    {
        return false;
    }
    let y_lo = (upper_y1.ceil() as i64).saturating_add(1).max(1);
    let y_hi = (lower_y0.floor() as i64)
        .saturating_sub(1)
        .min((height as i64).saturating_sub(2));
    if y_lo > y_hi {
        return false;
    }
    let x_lo = x_ov_lo.floor().clamp(0.0, width as f32) as u32;
    let x_hi = x_ov_hi.ceil().clamp(0.0, width as f32) as u32;
    let cols = x_hi.saturating_sub(x_lo);
    if cols < 4 {
        return false;
    }

    for y in (y_lo as u32)..=(y_hi as u32) {
        let mut edge_cols = 0u32;
        let mut grad_sum = 0.0f32;
        for x in x_lo..x_hi {
            let g =
                (pixel_luma(rgba, width, x, y + 1) - pixel_luma(rgba, width, x, y - 1)).abs() * 0.5;
            grad_sum += g;
            if g >= 24.0 {
                edge_cols += 1;
            }
        }
        let coverage = edge_cols as f32 / cols as f32;
        let mean_grad = grad_sum / cols as f32;
        if coverage >= 0.70 && mean_grad >= 28.0 {
            return true;
        }
    }
    false
}

/// Sort detected boxes into top-to-bottom, left-to-right reading order using a strictly
/// transitive comparator (row-bucket clustering after total-order `y_center` sort so Rust's
/// `slice::sort_by` can never panic on staggered baselines), then merge horizontally adjacent
/// fragments on the same visual line.
#[cfg(test)]
pub(crate) fn sort_and_merge_same_line_boxes(boxes: Vec<TextBox>) -> Vec<TextBox> {
    sort_and_merge_same_line_boxes_with_image(boxes, &[], 0, 0)
}

pub(crate) fn sort_and_merge_same_line_boxes_with_image(
    mut boxes: Vec<TextBox>,
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Vec<TextBox> {
    if boxes.is_empty() {
        return boxes;
    }

    // Step 1: Strict total order by `(y_center, x0)` — guaranteed transitive.
    boxes.sort_by(|a, b| {
        let ay = 0.5 * a.y0 + 0.5 * a.y1;
        let by = 0.5 * b.y0 + 0.5 * b.y1;
        ay.total_cmp(&by).then_with(|| a.x0.total_cmp(&b.x0))
    });

    // Step 2: Cluster into visual rows, then sort each row left-to-right by `x0`.
    let mut rows: Vec<(f32, f32, Vec<TextBox>)> = Vec::new();
    for b in boxes {
        let by = 0.5 * b.y0 + 0.5 * b.y1;
        let bh = (b.y1 - b.y0).max(1.0);
        if let Some((row_y, row_h, items)) = rows.last_mut() {
            let tol = 0.5 * (*row_h).min(bh);
            if by.is_finite()
                && bh.is_finite()
                && row_y.is_finite()
                && row_h.is_finite()
                && (by - *row_y).abs() < tol
            {
                let n = items.len() as f32;
                *row_y = (*row_y * n + by) / (n + 1.0);
                *row_h = (*row_h * n + bh) / (n + 1.0);
                items.push(b);
                continue;
            }
        }
        rows.push((by, bh, vec![b]));
    }

    let mut ordered = Vec::new();
    for (_, _, mut row) in rows {
        row.sort_by(|a, b| a.x0.total_cmp(&b.x0));
        ordered.extend(row);
    }

    let valid_rgba = is_valid_rgba(rgba, width, height);
    let mut merged: Vec<TextBox> = Vec::with_capacity(ordered.len());
    for b in ordered {
        if let Some(prev) = merged.last_mut() {
            let coords_finite = prev.x0.is_finite()
                && prev.y0.is_finite()
                && prev.x1.is_finite()
                && prev.y1.is_finite()
                && b.x0.is_finite()
                && b.y0.is_finite()
                && b.x1.is_finite()
                && b.y1.is_finite();
            if coords_finite {
                let prev_h = prev.y1 - prev.y0;
                let b_h = b.y1 - b.y0;
                let min_h = prev_h.min(b_h).max(1.0);
                let max_h = prev_h.max(b_h);
                let v_overlap = prev.y1.min(b.y1) - prev.y0.max(b.y0);
                let overlap_ratio = v_overlap / min_h;
                let height_ratio = max_h / min_h;
                let gap = b.x0 - prev.x1;
                let geom_ok = prev_h > 0.0
                    && b_h > 0.0
                    && overlap_ratio.is_finite()
                    && height_ratio.is_finite()
                    && gap.is_finite()
                    && overlap_ratio >= 0.60
                    && height_ratio <= 1.30
                    && gap >= -0.5 * min_h
                    && gap <= 1.45 * min_h;

                let barrier = geom_ok
                    && valid_rgba
                    && ((gap >= 3.0
                        && has_vertical_divider_barrier(rgba, width, height, prev, &b))
                        || match (
                            sample_border_bg_rgb(
                                rgba,
                                width,
                                height,
                                [prev.x0, prev.y0, prev.x1, prev.y1],
                                false,
                            ),
                            sample_border_bg_rgb(
                                rgba,
                                width,
                                height,
                                [b.x0, b.y0, b.x1, b.y1],
                                false,
                            ),
                        ) {
                            (Some(bg_a), Some(bg_b)) => rgb_distance(bg_a, bg_b) >= 36.0,
                            _ => false,
                        });

                if geom_ok && !barrier {
                    prev.x0 = prev.x0.min(b.x0);
                    prev.y0 = prev.y0.min(b.y0);
                    prev.x1 = prev.x1.max(b.x1);
                    prev.y1 = prev.y1.max(b.y1);
                    prev.score = prev.score.max(b.score);
                    continue;
                }
            }
        }
        merged.push(b);
    }

    merged
}

/// Greedy CTC decoder for `PP-OCRv6` logits (`0` = blank, `1..=dict.len()` = dictionary glyphs,
/// `dict.len() + 1` = trailing space token).
pub(crate) fn ctc_greedy_decode(
    raw: &[f32],
    steps: usize,
    classes: usize,
    dict: &[String],
) -> String {
    if steps == 0 || classes == 0 {
        return String::new();
    }
    let mut text = String::new();
    let mut prev_idx = 0usize;

    for t in 0..steps {
        let Some(start) = t.checked_mul(classes) else {
            break;
        };
        let Some(end) = start.checked_add(classes) else {
            break;
        };
        let Some(row) = raw.get(start..end) else {
            break;
        };
        let mut best_i = 0usize;
        let mut best_v = f32::NEG_INFINITY;
        for (i, &v) in row.iter().enumerate() {
            if v > best_v {
                best_v = v;
                best_i = i;
            }
        }
        if best_i != 0 && best_i != prev_idx {
            if let Some(ch) = dict.get(best_i - 1) {
                text.push_str(ch);
            } else if best_i == dict.len() + 1 {
                text.push(' ');
            }
        }
        prev_idx = best_i;
    }

    text
}

fn is_cjk_scalar(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x11FF
            | 0x2E80..=0x2FDF
            | 0x3000..=0x30FF
            | 0x3100..=0x31FF
            | 0x3200..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7FF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
    )
}

fn join_block_text(dst: &mut String, next: &str) {
    let trimmed = next.trim();
    if trimmed.is_empty() {
        return;
    }
    if dst.is_empty() {
        dst.push_str(trimmed);
        return;
    }
    if let (Some(prev_ch), Some(next_ch)) = (dst.chars().last(), trimmed.chars().next()) {
        if !(is_cjk_scalar(prev_ch) && is_cjk_scalar(next_ch)) {
            dst.push(' ');
        }
    }
    dst.push_str(trimmed);
}

fn starts_with_list_marker(text: &str) -> bool {
    let t = text.trim_start();
    let Some(first) = t.chars().next() else {
        return false;
    };
    if matches!(
        first,
        '>' | '•' | '·' | '▪' | '▫' | '▸' | '▹' | '►' | '–' | '—' | '\u{2460}'..='\u{2473}'
    ) {
        return true;
    }
    if matches!(first, '-' | '*' | '+') {
        return t[first.len_utf8()..].starts_with(char::is_whitespace);
    }
    // Numbered list markers: `1. `, `2) `, `(1) `
    let rest = t.strip_prefix('(').unwrap_or(t);
    let digit_bytes = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if (1..=3).contains(&digit_bytes) {
        let after = &rest[digit_bytes..];
        if after.starts_with(". ") || after.starts_with(") ") || after.starts_with(".\t") {
            return true;
        }
    }
    false
}

/// Group vertically adjacent, same-column [`OcrLineBox`]es into coherent paragraph [`TextBlock`]s
/// for fluent full-sentence translation while keeping distinct headings, buttons, and columns apart.
pub fn group_lines_into_blocks(lines: &[OcrLineBox]) -> Vec<TextBlock> {
    group_lines_into_blocks_with_image(lines, &[], 0, 0)
}

/// Layout-aware paragraph grouping that additionally inspects the source RGBA image to prevent
/// merging lines separated by a horizontal UI divider or a background color jump.
pub fn group_lines_into_blocks_with_image(
    lines: &[OcrLineBox],
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Vec<TextBlock> {
    if lines.is_empty() {
        return Vec::new();
    }

    let mut sorted: Vec<&OcrLineBox> = lines.iter().filter(|l| !l.text.trim().is_empty()).collect();
    // Strict total order by `(y_center, x0)` — guaranteed transitive for driftsort.
    sorted.sort_by(|a, b| {
        let ay = 0.5 * a.y0 + 0.5 * a.y1;
        let by = 0.5 * b.y0 + 0.5 * b.y1;
        ay.total_cmp(&by).then_with(|| a.x0.total_cmp(&b.x0))
    });

    struct ActiveBlock {
        block: TextBlock,
        last_line_y0: f32,
        last_line_y1: f32,
        last_line_h: f32,
        last_line_x0: f32,
        last_line_x1: f32,
        last_bg_rgb: Option<[f32; 3]>,
    }

    let valid_rgba = is_valid_rgba(rgba, width, height);
    let mut active: Vec<ActiveBlock> = Vec::with_capacity(sorted.len());

    for line in sorted {
        let line_coords_finite = line.x0.is_finite()
            && line.y0.is_finite()
            && line.x1.is_finite()
            && line.y1.is_finite();
        let lh = (line.y1 - line.y0).max(1.0);
        let lw = (line.x1 - line.x0).max(1.0);
        let line_bg_rgb = if valid_rgba && line_coords_finite {
            sample_border_bg_rgb(
                rgba,
                width,
                height,
                [line.x0, line.y0, line.x1, line.y1],
                true,
            )
        } else {
            None
        };

        // Find the closest preceding open block that aligns vertically & horizontally with `line`.
        // Bullet/numbered list items always start a fresh block so list items never fuse together.
        let mut best_idx: Option<usize> = None;
        let mut best_gap = f32::INFINITY;

        if !starts_with_list_marker(&line.text)
            && line_coords_finite
            && lh.is_finite()
            && lw.is_finite()
        {
            for (idx, cand) in active.iter().enumerate() {
                if !cand.block.x0.is_finite()
                    || !cand.block.x1.is_finite()
                    || !cand.last_line_y0.is_finite()
                    || !cand.last_line_y1.is_finite()
                    || !cand.last_line_h.is_finite()
                    || !cand.last_line_x0.is_finite()
                    || !cand.last_line_x1.is_finite()
                {
                    continue;
                }
                let avg_h = 0.5 * cand.last_line_h + 0.5 * lh;
                let height_ratio = cand.last_line_h.max(lh) / cand.last_line_h.min(lh).max(1.0);
                if !avg_h.is_finite() || !height_ratio.is_finite() || height_ratio > 1.22 {
                    continue;
                }
                // Must sit below the previous line (not on the exact same horizontal row as a second column).
                let v_gap = line.y0 - cand.last_line_y1;
                if !v_gap.is_finite() || v_gap < -0.25 * avg_h || v_gap > 0.78 * avg_h {
                    continue;
                }
                // Reject lines that are vertically centered on the same row.
                let prev_cy = 0.5 * cand.last_line_y0 + 0.5 * cand.last_line_y1;
                let line_cy = 0.5 * line.y0 + 0.5 * line.y1;
                if (line_cy - prev_cy).abs() < 0.55 * avg_h {
                    continue;
                }

                let overlap = (cand.block.x1.min(line.x1) - cand.block.x0.max(line.x0)).max(0.0);
                let min_w = (cand.block.x1 - cand.block.x0).max(1.0).min(lw);
                let overlap_ratio = overlap / min_w;
                let left_aligned = (cand.last_line_x0 - line.x0).abs() <= 1.8 * avg_h
                    && (cand.block.x0 - line.x0).abs() <= 2.2 * avg_h;
                let right_or_center_overlap = overlap_ratio >= 0.50;
                // Guard against bridging two side-by-side columns when horizontal ranges don't overlap.
                let has_any_overlap = overlap > 0.0;
                let last_x_overlap =
                    (cand.last_line_x1.min(line.x1) - cand.last_line_x0.max(line.x0)).max(0.0)
                        > 0.0;

                if has_any_overlap && (left_aligned && last_x_overlap || right_or_center_overlap) {
                    if valid_rgba {
                        if let (Some(prev_bg), Some(cur_bg)) = (cand.last_bg_rgb, line_bg_rgb) {
                            if rgb_distance(prev_bg, cur_bg) >= 36.0 {
                                continue;
                            }
                        }
                        let (ov_lo, ov_hi) = if last_x_overlap {
                            (
                                cand.last_line_x0.max(line.x0),
                                cand.last_line_x1.min(line.x1),
                            )
                        } else {
                            (cand.block.x0.max(line.x0), cand.block.x1.min(line.x1))
                        };
                        if v_gap >= 2.0
                            && has_horizontal_divider_barrier(
                                rgba,
                                width,
                                height,
                                ov_lo,
                                ov_hi,
                                cand.last_line_y1,
                                line.y0,
                            )
                        {
                            continue;
                        }
                    }
                    let score_gap = v_gap.abs();
                    if score_gap < best_gap {
                        best_gap = score_gap;
                        best_idx = Some(idx);
                    }
                }
            }
        }

        if let Some(idx) = best_idx {
            let entry = &mut active[idx];
            entry.block.x0 = entry.block.x0.min(line.x0);
            entry.block.y0 = entry.block.y0.min(line.y0);
            entry.block.x1 = entry.block.x1.max(line.x1);
            entry.block.y1 = entry.block.y1.max(line.y1);
            join_block_text(&mut entry.block.text, &line.text);
            entry.block.line_count += 1;
            entry.block.lines.push(line.clone());
            entry.last_line_y0 = line.y0;
            entry.last_line_y1 = line.y1;
            entry.last_line_h = lh;
            entry.last_line_x0 = line.x0;
            entry.last_line_x1 = line.x1;
            entry.last_bg_rgb = line_bg_rgb;
        } else {
            active.push(ActiveBlock {
                block: TextBlock {
                    x0: line.x0,
                    y0: line.y0,
                    x1: line.x1,
                    y1: line.y1,
                    text: line.text.trim().to_string(),
                    line_count: 1,
                    lines: vec![line.clone()],
                },
                last_line_y0: line.y0,
                last_line_y1: line.y1,
                last_line_h: lh,
                last_line_x0: line.x0,
                last_line_x1: line.x1,
                last_bg_rgb: line_bg_rgb,
            });
        }
    }

    active.into_iter().map(|a| a.block).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn ctc_greedy_decode_collapses_repeats_blanks_and_space_token() {
        let dict: Vec<String> = ["a", "_", "b"].into_iter().map(str::to_string).collect();
        // classes: 0=blank, 1='a', 2='_', 3='b', 4=' '
        let classes = 5;
        let seq = [1usize, 1, 0, 2, 3, 4, 1];
        let mut raw = vec![-10.0f32; seq.len() * classes];
        for (t, &cls) in seq.iter().enumerate() {
            raw[t * classes + cls] = 5.0;
        }
        assert_eq!(ctc_greedy_decode(&raw, seq.len(), classes, &dict), "a_b a");
    }

    #[test]
    fn sort_and_merge_same_line_boxes_merges_close_symbols_and_keeps_columns_separate() {
        let boxes = vec![
            TextBox {
                x0: 14.0,
                y0: 82.0,
                x1: 125.0,
                y1: 108.0,
                score: 0.8,
            },
            TextBox {
                x0: 14.0,
                y0: 12.0,
                x1: 400.0,
                y1: 40.0,
                score: 0.9,
            },
            TextBox {
                x0: 155.0,
                y0: 80.0,
                x1: 520.0,
                y1: 109.0,
                score: 0.7,
            },
            // Separate far-right column (> 1.45 * min_h away)
            TextBox {
                x0: 700.0,
                y0: 82.0,
                x1: 820.0,
                y1: 108.0,
                score: 0.85,
            },
        ];

        let merged = sort_and_merge_same_line_boxes(boxes);
        assert_eq!(merged.len(), 3);
        // Line 1 first
        assert!((merged[0].y0 - 12.0).abs() < 1e-3);
        // Line 2 merged close fragments across the 30px gap (<= 1.45 * 26 = 37.7px)
        assert!((merged[1].x0 - 14.0).abs() < 1e-3);
        assert!((merged[1].x1 - 520.0).abs() < 1e-3);
        // Far column stayed distinct
        assert!((merged[2].x0 - 700.0).abs() < 1e-3);
    }

    #[test]
    fn sort_and_merge_same_line_boxes_does_not_merge_2_5x_height_gap() {
        let boxes = vec![
            TextBox {
                x0: 10.0,
                y0: 20.0,
                x1: 100.0,
                y1: 40.0,
                score: 0.9,
            },
            // 2.5 * 20 = 50px horizontal gap -> must stay separate
            TextBox {
                x0: 150.0,
                y0: 20.0,
                x1: 240.0,
                y1: 40.0,
                score: 0.9,
            },
        ];
        let merged = sort_and_merge_same_line_boxes(boxes);
        assert_eq!(merged.len(), 2);
        assert!((merged[0].x1 - 100.0).abs() < 1e-3);
        assert!((merged[1].x0 - 150.0).abs() < 1e-3);
    }

    #[test]
    fn sort_and_merge_same_line_boxes_with_image_respects_vertical_divider_and_bg_jump() {
        let (w, h) = (200u32, 60u32);
        let mut rgba_div = vec![255u8; (w as usize) * (h as usize) * 4];
        for y in 0..h {
            let idx = ((y as usize) * (w as usize) + 90) * 4;
            rgba_div[idx] = 40;
            rgba_div[idx + 1] = 40;
            rgba_div[idx + 2] = 40;
        }
        let boxes = vec![
            TextBox {
                x0: 20.0,
                y0: 20.0,
                x1: 85.0,
                y1: 40.0,
                score: 0.9,
            },
            TextBox {
                x0: 95.0,
                y0: 20.0,
                x1: 170.0,
                y1: 40.0,
                score: 0.9,
            },
        ];
        // Without image, 10px <= 1.45 * 20 merges; with divider image, stays separate.
        assert_eq!(sort_and_merge_same_line_boxes(boxes.clone()).len(), 1);
        assert_eq!(
            sort_and_merge_same_line_boxes_with_image(boxes.clone(), &rgba_div, w, h).len(),
            2
        );

        // Background color jump (dark left half, white right half) prevents merge too.
        let mut rgba_bg = vec![255u8; (w as usize) * (h as usize) * 4];
        for y in 0..h {
            for x in 0..90u32 {
                let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
                rgba_bg[idx] = 28;
                rgba_bg[idx + 1] = 30;
                rgba_bg[idx + 2] = 36;
            }
        }
        assert_eq!(
            sort_and_merge_same_line_boxes_with_image(boxes, &rgba_bg, w, h).len(),
            2
        );
    }

    #[test]
    fn group_lines_into_blocks_keeps_bullet_and_numbered_list_items_separate() {
        let lines = vec![
            OcrLineBox {
                x0: 40.0,
                y0: 20.0,
                x1: 320.0,
                y1: 40.0,
                text: "> edit one part without changing the rest".to_string(),
                score: 0.99,
            },
            OcrLineBox {
                x0: 40.0,
                y0: 46.0,
                x1: 260.0,
                y1: 66.0,
                text: "> transparent backgrounds".to_string(),
                score: 0.99,
            },
            OcrLineBox {
                x0: 40.0,
                y0: 72.0,
                x1: 300.0,
                y1: 92.0,
                text: "> split images into separate layers".to_string(),
                score: 0.99,
            },
            OcrLineBox {
                x0: 40.0,
                y0: 98.0,
                x1: 240.0,
                y1: 118.0,
                text: "1. first numbered step".to_string(),
                score: 0.99,
            },
            OcrLineBox {
                x0: 40.0,
                y0: 124.0,
                x1: 260.0,
                y1: 144.0,
                text: "2. second numbered step".to_string(),
                score: 0.99,
            },
        ];
        let blocks = group_lines_into_blocks(&lines);
        assert_eq!(
            blocks.len(),
            5,
            "each bullet/numbered item must stay separate"
        );
        assert_eq!(blocks[0].text, "> edit one part without changing the rest");
        assert_eq!(blocks[1].text, "> transparent backgrounds");
        assert_eq!(blocks[4].text, "2. second numbered step");
    }

    #[test]
    fn verify_file_sha256_validates_exact_size_and_digest() {
        let dir = std::env::temp_dir().join(format!("yal-ocr-verify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.bin");
        std::fs::write(&file, b"hello yal").unwrap();

        let digest = hex::encode(sha2::Sha256::digest(b"hello yal"));
        assert!(verify_file_sha256(&file, 9, &digest).is_ok());
        assert!(matches!(
            verify_file_sha256(&file, 10, &digest),
            Err(ModelError::SizeMismatch { .. })
        ));
        assert!(matches!(
            verify_file_sha256(&file, 9, &"0".repeat(64)),
            Err(ModelError::DigestMismatch { .. })
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_models_retries_fallback_and_cleans_corrupt_downloads() {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "yal-ocr-dl-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let mut seen_urls = Vec::new();
        let err = ensure_models_with(&dir, |url, tmp, _max| {
            seen_urls.push(url.to_string());
            std::fs::write(tmp, b"corrupt").map_err(|e| e.to_string())
        })
        .unwrap_err();
        assert!(matches!(err, ModelError::SizeMismatch { .. }));
        // Tried both primary Hugging Face URL and GitHub Release mirror for DET_ARTIFACT.
        assert_eq!(seen_urls.len(), DET_ARTIFACT.urls.len());
        // Left no stray `.download` temp file behind.
        assert!(!dir
            .join(format!("{}.download", DET_ARTIFACT.file_name))
            .exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn group_lines_into_blocks_merges_paragraphs_and_separates_columns_and_headings() {
        let lines = vec![
            // Large heading (height 40)
            OcrLineBox {
                x0: 20.0,
                y0: 10.0,
                x1: 300.0,
                y1: 50.0,
                text: "Title Heading".to_string(),
                score: 0.9,
            },
            // Left-column 2-line paragraph (height 20, gap 6)
            OcrLineBox {
                x0: 20.0,
                y0: 62.0,
                x1: 280.0,
                y1: 82.0,
                text: "First line of".to_string(),
                score: 0.9,
            },
            OcrLineBox {
                x0: 20.0,
                y0: 88.0,
                x1: 240.0,
                y1: 108.0,
                text: "the paragraph.".to_string(),
                score: 0.9,
            },
            // Right-column 2-line CJK paragraph (separate x range 360..540)
            OcrLineBox {
                x0: 360.0,
                y0: 62.0,
                x1: 540.0,
                y1: 82.0,
                text: "日本語の".to_string(),
                score: 0.9,
            },
            OcrLineBox {
                x0: 360.0,
                y0: 88.0,
                x1: 520.0,
                y1: 108.0,
                text: "文章です。".to_string(),
                score: 0.9,
            },
        ];

        let blocks = group_lines_into_blocks(&lines);
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].text, "Title Heading");
        assert_eq!(blocks[0].line_count, 1);
        assert_eq!(blocks[0].lines.len(), 1);
        assert_eq!(blocks[1].text, "First line of the paragraph.");
        assert_eq!(blocks[1].line_count, 2);
        assert_eq!(blocks[1].lines.len(), 2);
        assert_eq!(blocks[2].text, "日本語の文章です。");
        assert_eq!(blocks[2].line_count, 2);
        assert_eq!(blocks[2].lines.len(), 2);
    }

    #[test]
    fn group_lines_into_blocks_with_image_splits_on_horizontal_divider() {
        let (w, h) = (320u32, 120u32);
        let mut rgba = vec![255u8; (w as usize) * (h as usize) * 4];
        // Draw a 1px horizontal divider at y = 50 across full width.
        for x in 0..w {
            let idx = (50 * (w as usize) + (x as usize)) * 4;
            rgba[idx] = 50;
            rgba[idx + 1] = 50;
            rgba[idx + 2] = 50;
        }
        let lines = vec![
            OcrLineBox {
                x0: 20.0,
                y0: 24.0,
                x1: 260.0,
                y1: 44.0,
                text: "Section One".to_string(),
                score: 0.9,
            },
            OcrLineBox {
                x0: 20.0,
                y0: 56.0,
                x1: 260.0,
                y1: 76.0,
                text: "Section Two".to_string(),
                score: 0.9,
            },
        ];
        // Without image, gap = 12 <= 0.78 * 20 = 15.6 merges into 1 block.
        assert_eq!(group_lines_into_blocks(&lines).len(), 1);
        // With horizontal divider in image, must stay 2 separate blocks.
        let blocks = group_lines_into_blocks_with_image(&lines, &rgba, w, h);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].text, "Section One");
        assert_eq!(blocks[0].lines.len(), 1);
        assert_eq!(blocks[1].text, "Section Two");
        assert_eq!(blocks[1].lines.len(), 1);
    }

    #[test]
    fn group_lines_into_blocks_with_image_splits_on_background_color_jump() {
        let (w, h) = (320u32, 120u32);
        let mut rgba = vec![255u8; (w as usize) * (h as usize) * 4];
        // Colored header bar on y < 48, white body on y >= 48.
        for y in 0..48u32 {
            for x in 0..w {
                let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
                rgba[idx] = 28;
                rgba[idx + 1] = 72;
                rgba[idx + 2] = 148;
            }
        }
        let lines = vec![
            OcrLineBox {
                x0: 20.0,
                y0: 20.0,
                x1: 240.0,
                y1: 40.0,
                text: "Header Title".to_string(),
                score: 0.95,
            },
            OcrLineBox {
                x0: 20.0,
                y0: 52.0,
                x1: 240.0,
                y1: 72.0,
                text: "Body content line".to_string(),
                score: 0.95,
            },
        ];
        assert_eq!(group_lines_into_blocks(&lines).len(), 1);
        let blocks = group_lines_into_blocks_with_image(&lines, &rgba, w, h);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].text, "Header Title");
        assert_eq!(blocks[1].text, "Body content line");
    }
}

#[cfg(test)]
mod proptest_tests {
    use super::*;
    use proptest::prelude::*;

    fn arb_wild_f32() -> impl Strategy<Value = f32> {
        prop_oneof![
            4 => -1_000.0f32..=1_000.0f32,
            2 => any::<f32>(),
            1 => Just(0.0f32),
            1 => Just(-0.0f32),
            1 => Just(f32::NAN),
            1 => Just(f32::INFINITY),
            1 => Just(f32::NEG_INFINITY),
            1 => Just(f32::MAX),
            1 => Just(f32::MIN),
            1 => Just(f32::MIN_POSITIVE),
        ]
    }

    fn arb_finite_coord() -> impl Strategy<Value = f32> {
        prop_oneof![
            6 => -10_000.0f32..=10_000.0f32,
            1 => Just(0.0f32),
            1 => Just(1.0e-6f32),
            1 => Just(-1.0e-6f32),
            1 => Just(f32::MAX),
            1 => Just(f32::MIN),
        ]
    }

    fn arb_wild_text_box() -> impl Strategy<Value = TextBox> {
        (
            arb_wild_f32(),
            arb_wild_f32(),
            arb_wild_f32(),
            arb_wild_f32(),
            arb_wild_f32(),
        )
            .prop_map(|(x0, y0, x1, y1, score)| TextBox {
                x0,
                y0,
                x1,
                y1,
                score,
            })
    }

    fn arb_norm_text_box() -> impl Strategy<Value = TextBox> {
        (
            arb_finite_coord(),
            arb_finite_coord(),
            arb_finite_coord(),
            arb_finite_coord(),
            0.0f32..=1.0f32,
        )
            .prop_map(|(ax, ay, bx, by, score)| TextBox {
                x0: ax.min(bx),
                y0: ay.min(by),
                x1: ax.max(bx),
                y1: ay.max(by),
                score,
            })
    }

    fn arb_ocr_text() -> impl Strategy<Value = String> {
        prop_oneof![
            2 => Just(String::new()),
            2 => Just("   \t\n ".to_string()),
            3 => proptest::collection::vec(any::<char>(), 0..=24)
                .prop_map(|cs| cs.into_iter().collect::<String>()),
            2 => prop::sample::select(vec![
                "Hello".to_string(),
                "world!".to_string(),
                "日本語の".to_string(),
                "文章です。".to_string(),
                "中文测试".to_string(),
                "한국어".to_string(),
                "🔥🦀✨".to_string(),
                "  padded text  ".to_string(),
            ]),
        ]
    }

    fn arb_wild_line_box() -> impl Strategy<Value = OcrLineBox> {
        (arb_wild_text_box(), arb_ocr_text()).prop_map(|(b, text)| OcrLineBox {
            x0: b.x0,
            y0: b.y0,
            x1: b.x1,
            y1: b.y1,
            text,
            score: b.score,
        })
    }

    fn arb_norm_line_box() -> impl Strategy<Value = OcrLineBox> {
        (arb_norm_text_box(), arb_ocr_text()).prop_map(|(b, text)| OcrLineBox {
            x0: b.x0,
            y0: b.y0,
            x1: b.x1,
            y1: b.y1,
            text,
            score: b.score,
        })
    }

    fn arb_prob_cell() -> impl Strategy<Value = f32> {
        prop_oneof![
            5 => 0.0f32..=1.0f32,
            2 => 0.5f32..=1.0f32,
            1 => arb_wild_f32(),
        ]
    }

    fn arb_prob_map() -> impl Strategy<Value = (usize, usize, Vec<f32>)> {
        (0usize..=24, 0usize..=24).prop_flat_map(|(mw, mh)| {
            prop::collection::vec(arb_prob_cell(), mw * mh).prop_map(move |map| (mw, mh, map))
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            failure_persistence: None,
            cases: 256,
            ..ProptestConfig::default()
        })]

        #[test]
        fn sort_and_merge_same_line_boxes_invariants(
            wild_boxes in prop::collection::vec(arb_wild_text_box(), 0..=40),
            norm_boxes in prop::collection::vec(arb_norm_text_box(), 0..=40),
        ) {
            let wild_in_len = wild_boxes.len();
            let wild_out = sort_and_merge_same_line_boxes(wild_boxes);
            prop_assert!(wild_out.len() <= wild_in_len);

            let norm_in_len = norm_boxes.len();
            let norm_out = sort_and_merge_same_line_boxes(norm_boxes);
            prop_assert!(norm_out.len() <= norm_in_len);
            for b in &norm_out {
                prop_assert!(b.x0.is_finite() && b.y0.is_finite() && b.x1.is_finite() && b.y1.is_finite());
                prop_assert!(b.x0 <= b.x1 && b.y0 <= b.y1);
            }
        }

        #[test]
        fn group_lines_into_blocks_with_image_extreme_coords_invariants(
            wild_lines in prop::collection::vec(arb_wild_line_box(), 0..=40),
            norm_lines in prop::collection::vec(arb_norm_line_box(), 0..=40),
            wild_boxes in prop::collection::vec(arb_wild_text_box(), 0..=32),
            img_w in 1u32..=32,
            img_h in 1u32..=32,
            fill_r in any::<u8>(),
            fill_g in any::<u8>(),
            fill_b in any::<u8>(),
        ) {
            let mut rgba = vec![255u8; (img_w as usize) * (img_h as usize) * 4];
            for (i, px) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let alt = ((i % 7) == 0) as u8;
                px[0] = fill_r.wrapping_add(alt.wrapping_mul(90));
                px[1] = fill_g.wrapping_add(alt.wrapping_mul(90));
                px[2] = fill_b.wrapping_add(alt.wrapping_mul(90));
                px[3] = 255;
            }

            // Wild lines (NaN, Inf, MIN, MAX, negative) with a real non-empty RGBA buffer.
            let wild_expected = wild_lines.iter().filter(|l| !l.text.trim().is_empty()).count();
            let wild_blocks = group_lines_into_blocks_with_image(&wild_lines, &rgba, img_w, img_h);
            let wild_sum: usize = wild_blocks.iter().map(|b| b.line_count).sum();
            prop_assert_eq!(wild_sum, wild_expected);
            for block in &wild_blocks {
                prop_assert!(block.line_count >= 1);
                prop_assert_eq!(block.lines.len(), block.line_count);
                prop_assert!(!block.text.trim().is_empty());
            }

            // Normalized finite lines (including f32::MIN / f32::MAX) preserve exact union invariants.
            let norm_expected = norm_lines.iter().filter(|l| !l.text.trim().is_empty()).count();
            let norm_blocks = group_lines_into_blocks_with_image(&norm_lines, &rgba, img_w, img_h);
            let norm_sum: usize = norm_blocks.iter().map(|b| b.line_count).sum();
            prop_assert_eq!(norm_sum, norm_expected);
            for block in &norm_blocks {
                prop_assert!(block.line_count >= 1);
                prop_assert_eq!(block.lines.len(), block.line_count);
                prop_assert!(!block.text.trim().is_empty());
                prop_assert!(block.x0.is_finite() && block.y0.is_finite() && block.x1.is_finite() && block.y1.is_finite());
                prop_assert!(block.x0 <= block.x1 && block.y0 <= block.y1);
                let ux0 = block.lines.iter().map(|l| l.x0).fold(f32::INFINITY, f32::min);
                let uy0 = block.lines.iter().map(|l| l.y0).fold(f32::INFINITY, f32::min);
                let ux1 = block.lines.iter().map(|l| l.x1).fold(f32::NEG_INFINITY, f32::max);
                let uy1 = block.lines.iter().map(|l| l.y1).fold(f32::NEG_INFINITY, f32::max);
                prop_assert_eq!(block.x0.to_bits(), ux0.to_bits());
                prop_assert_eq!(block.y0.to_bits(), uy0.to_bits());
                prop_assert_eq!(block.x1.to_bits(), ux1.to_bits());
                prop_assert_eq!(block.y1.to_bits(), uy1.to_bits());
            }

            // Also exercise same-line merge pixel sampling against the same real RGBA buffer.
            let box_in_len = wild_boxes.len();
            let merged = sort_and_merge_same_line_boxes_with_image(wild_boxes, &rgba, img_w, img_h);
            prop_assert!(merged.len() <= box_in_len);
        }

        #[test]
        fn group_lines_into_blocks_invariants(
            wild_lines in prop::collection::vec(arb_wild_line_box(), 0..=40),
            norm_lines in prop::collection::vec(arb_norm_line_box(), 0..=40),
        ) {
            let wild_expected = wild_lines.iter().filter(|l| !l.text.trim().is_empty()).count();
            let wild_blocks = group_lines_into_blocks(&wild_lines);
            let wild_sum: usize = wild_blocks.iter().map(|b| b.line_count).sum();
            prop_assert_eq!(wild_sum, wild_expected);
            for block in &wild_blocks {
                prop_assert!(block.line_count >= 1);
                prop_assert_eq!(block.lines.len(), block.line_count);
                prop_assert!(!block.text.trim().is_empty());
            }

            let norm_expected = norm_lines.iter().filter(|l| !l.text.trim().is_empty()).count();
            let norm_blocks = group_lines_into_blocks(&norm_lines);
            let norm_sum: usize = norm_blocks.iter().map(|b| b.line_count).sum();
            prop_assert_eq!(norm_sum, norm_expected);
            for block in &norm_blocks {
                prop_assert!(block.line_count >= 1);
                prop_assert_eq!(block.lines.len(), block.line_count);
                prop_assert!(!block.text.trim().is_empty());
                prop_assert!(block.x0.is_finite() && block.y0.is_finite() && block.x1.is_finite() && block.y1.is_finite());
                prop_assert!(block.x0 <= block.x1 && block.y0 <= block.y1);
                let ux0 = block.lines.iter().map(|l| l.x0).fold(f32::INFINITY, f32::min);
                let uy0 = block.lines.iter().map(|l| l.y0).fold(f32::INFINITY, f32::min);
                let ux1 = block.lines.iter().map(|l| l.x1).fold(f32::NEG_INFINITY, f32::max);
                let uy1 = block.lines.iter().map(|l| l.y1).fold(f32::NEG_INFINITY, f32::max);
                prop_assert_eq!(block.x0.to_bits(), ux0.to_bits());
                prop_assert_eq!(block.y0.to_bits(), uy0.to_bits());
                prop_assert_eq!(block.x1.to_bits(), ux1.to_bits());
                prop_assert_eq!(block.y1.to_bits(), uy1.to_bits());
            }
        }

        #[test]
        fn ctc_greedy_decode_logit_fuzz(
            raw in prop::collection::vec(arb_wild_f32(), 0..=128),
            steps in prop_oneof![
                4 => 0usize..=32,
                1 => Just(usize::MAX),
                1 => Just(usize::MAX / 2),
                1 => Just(1usize << 30),
            ],
            classes in prop_oneof![
                4 => 0usize..=32,
                1 => Just(usize::MAX),
                1 => Just(usize::MAX / 2),
                1 => Just(1usize << 30),
            ],
            dict in prop::collection::vec(
                proptest::collection::vec(any::<char>(), 0..=8)
                    .prop_map(|cs| cs.into_iter().collect::<String>()),
                0..=16,
            ),
        ) {
            let decoded = ctc_greedy_decode(&raw, steps, classes, &dict);
            if steps == 0 || classes == 0 {
                prop_assert!(decoded.is_empty());
            }
            if classes > 0 && raw.len() < classes {
                prop_assert!(decoded.is_empty());
            }

            // All-NaN and all-NEG_INFINITY rows must never emit tokens.
            let small_steps = steps.min(8);
            let small_classes = classes.min(8);
            let nan_logits = vec![f32::NAN; small_steps * small_classes];
            prop_assert!(ctc_greedy_decode(&nan_logits, small_steps, small_classes, &dict).is_empty());
            let neg_inf_logits = vec![f32::NEG_INFINITY; small_steps * small_classes];
            prop_assert!(
                ctc_greedy_decode(&neg_inf_logits, small_steps, small_classes, &dict).is_empty()
            );

            // Controlled deterministic logit sequence must collapse repeats/blanks and decode
            // dictionary glyphs + trailing space token cleanly.
            if !dict.is_empty() {
                let c = dict.len() + 2;
                let last = dict.len();
                let peaks = [1usize, 1, 0, last, dict.len() + 1, dict.len() + 1];
                let mut seq = vec![-1.0f32; peaks.len() * c];
                for (t, &peak) in peaks.iter().enumerate() {
                    seq[t * c + peak] = 5.0;
                }
                let expected = format!("{}{} ", dict[0], dict[last - 1]);
                prop_assert_eq!(ctc_greedy_decode(&seq, peaks.len(), c, &dict), expected);
            }
        }

        #[test]
        fn extract_db_boxes_and_bilerp_rgba_fuzz(
            (mw, mh, map) in arb_prob_map(),
            short_len in 0usize..=64,
            wild_sx_scale in arb_wild_f32(),
            wild_sy_scale in arb_wild_f32(),
            wild_src_w in arb_wild_f32(),
            wild_src_h in arb_wild_f32(),
            pos_sx_scale in 0.1f32..=16.0f32,
            pos_sy_scale in 0.1f32..=16.0f32,
            pos_src_w in 1.0f32..=4096.0f32,
            pos_src_h in 1.0f32..=4096.0f32,
            img_w in 0u32..=16,
            img_h in 0u32..=16,
            rgba_len in 0usize..=256,
            sample_x in arb_wild_f32(),
            sample_y in arb_wild_f32(),
        ) {
            // Valid positive dimensions & full map must satisfy all geometric/score invariants.
            let valid_boxes = extract_db_boxes(
                &map,
                mw,
                mh,
                pos_sx_scale,
                pos_sy_scale,
                pos_src_w,
                pos_src_h,
            );
            for b in &valid_boxes {
                prop_assert!(0.0 <= b.x0 && b.x0 < b.x1 && b.x1 <= pos_src_w);
                prop_assert!(0.0 <= b.y0 && b.y0 < b.y1 && b.y1 <= pos_src_h);
                prop_assert!(b.x1 - b.x0 >= 4.0 && b.y1 - b.y0 >= 4.0);
                prop_assert!(b.score.is_finite());
                prop_assert!(b.score >= DET_BOX_THRESH);
            }

            // Wild scales / src bounds / truncated map must never panic and must keep finite scores.
            let truncated = &map[..short_len.min(map.len())];
            let wild_boxes = extract_db_boxes(
                truncated,
                mw,
                mh,
                wild_sx_scale,
                wild_sy_scale,
                wild_src_w,
                wild_src_h,
            );
            for b in &wild_boxes {
                prop_assert!(b.score.is_finite());
            }

            // bilerp_rgba with arbitrary dimensions (including 0), short buffer, and wild coords.
            let rgba = vec![128u8; rgba_len];
            let sampled = bilerp_rgba(&rgba, img_w, img_h, sample_x, sample_y);
            for ch in sampled {
                prop_assert!(ch.is_finite() && (0.0..=255.0).contains(&ch));
            }
            if img_w > 0 && img_h > 0 {
                let exact_rgba = vec![200u8; (img_w as usize) * (img_h as usize) * 4];
                let exact_sampled = bilerp_rgba(&exact_rgba, img_w, img_h, sample_x, sample_y);
                for ch in exact_sampled {
                    prop_assert!(ch.is_finite() && (ch - 200.0).abs() <= 1e-3);
                }
            }
        }
    }
}
