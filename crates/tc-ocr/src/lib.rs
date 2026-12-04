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
        Ok(sort_and_merge_same_line_boxes(boxes))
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
    let sx = sx.clamp(0.0, (w - 1) as f32);
    let sy = sy.clamp(0.0, (h - 1) as f32);
    let x0 = sx.floor() as u32;
    let y0 = sy.floor() as u32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let fx = sx - x0 as f32;
    let fy = sy - y0 as f32;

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
    let mut visited = vec![false; mh * mw];
    let mut boxes = Vec::new();
    let mut queue = VecDeque::new();

    for sy in 0..mh {
        for sx in 0..mw {
            let start = sy * mw + sx;
            if visited[start] || map[start] <= DET_THRESH {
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
                        if !visited[nidx] && map[nidx] > DET_THRESH {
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
            if score < DET_BOX_THRESH {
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

/// Sort detected boxes into top-to-bottom, left-to-right reading order using a strictly
/// transitive comparator (row-bucket clustering after total-order `y_center` sort so Rust's
/// `slice::sort_by` can never panic on staggered baselines), then merge horizontally adjacent
/// fragments on the same visual line.
pub(crate) fn sort_and_merge_same_line_boxes(mut boxes: Vec<TextBox>) -> Vec<TextBox> {
    if boxes.is_empty() {
        return boxes;
    }

    // Step 1: Strict total order by `(y_center, x0)` — guaranteed transitive.
    boxes.sort_by(|a, b| {
        let ay = 0.5 * (a.y0 + a.y1);
        let by = 0.5 * (b.y0 + b.y1);
        ay.total_cmp(&by).then_with(|| a.x0.total_cmp(&b.x0))
    });

    // Step 2: Cluster into visual rows, then sort each row left-to-right by `x0`.
    let mut rows: Vec<(f32, f32, Vec<TextBox>)> = Vec::new();
    for b in boxes {
        let by = 0.5 * (b.y0 + b.y1);
        let bh = (b.y1 - b.y0).max(1.0);
        if let Some((row_y, row_h, items)) = rows.last_mut() {
            let tol = 0.5 * (*row_h).min(bh);
            if (by - *row_y).abs() < tol {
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

    let mut merged: Vec<TextBox> = Vec::with_capacity(ordered.len());
    for b in ordered {
        if let Some(prev) = merged.last_mut() {
            let ph = prev.y1 - prev.y0;
            let bh = b.y1 - b.y0;
            let py = 0.5 * (prev.y0 + prev.y1);
            let by = 0.5 * (b.y0 + b.y1);
            let gap = b.x0 - prev.x1;
            let line_h = ph.max(bh);
            if (py - by).abs() < 0.45 * line_h && gap >= -line_h && gap <= 3.0 * line_h {
                prev.x0 = prev.x0.min(b.x0);
                prev.y0 = prev.y0.min(b.y0);
                prev.x1 = prev.x1.max(b.x1);
                prev.y1 = prev.y1.max(b.y1);
                prev.score = prev.score.max(b.score);
                continue;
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
        let Some(row) = raw.get(t * classes..(t + 1) * classes) else {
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

/// Group vertically adjacent, same-column [`OcrLineBox`]es into coherent paragraph [`TextBlock`]s
/// for fluent full-sentence translation while keeping distinct headings, buttons, and columns apart.
pub fn group_lines_into_blocks(lines: &[OcrLineBox]) -> Vec<TextBlock> {
    if lines.is_empty() {
        return Vec::new();
    }

    let mut sorted: Vec<&OcrLineBox> = lines.iter().filter(|l| !l.text.trim().is_empty()).collect();
    // Strict total order by `(y_center, x0)` — guaranteed transitive for driftsort.
    sorted.sort_by(|a, b| {
        let ay = 0.5 * (a.y0 + a.y1);
        let by = 0.5 * (b.y0 + b.y1);
        ay.total_cmp(&by).then_with(|| a.x0.total_cmp(&b.x0))
    });

    struct ActiveBlock {
        block: TextBlock,
        last_line_y0: f32,
        last_line_y1: f32,
        last_line_h: f32,
        last_line_x0: f32,
        last_line_x1: f32,
    }

    let mut active: Vec<ActiveBlock> = Vec::with_capacity(sorted.len());

    for line in sorted {
        let lh = (line.y1 - line.y0).max(1.0);
        let lw = (line.x1 - line.x0).max(1.0);

        // Find the closest preceding open block that aligns vertically & horizontally with `line`.
        let mut best_idx: Option<usize> = None;
        let mut best_gap = f32::INFINITY;

        for (idx, cand) in active.iter().enumerate() {
            let avg_h = 0.5 * (cand.last_line_h + lh);
            let height_ratio = cand.last_line_h.max(lh) / cand.last_line_h.min(lh).max(1.0);
            if height_ratio > 1.55 {
                continue;
            }
            // Must sit below the previous line (not on the exact same horizontal row as a second column).
            let v_gap = line.y0 - cand.last_line_y1;
            if v_gap < -0.25 * avg_h || v_gap > 0.85 * avg_h {
                continue;
            }
            // Reject lines that are vertically centered on the same row.
            let prev_cy = 0.5 * (cand.last_line_y0 + cand.last_line_y1);
            let line_cy = 0.5 * (line.y0 + line.y1);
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
                (cand.last_line_x1.min(line.x1) - cand.last_line_x0.max(line.x0)).max(0.0) > 0.0;

            if has_any_overlap && (left_aligned && last_x_overlap || right_or_center_overlap) {
                let score_gap = v_gap.abs();
                if score_gap < best_gap {
                    best_gap = score_gap;
                    best_idx = Some(idx);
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
            entry.last_line_y0 = line.y0;
            entry.last_line_y1 = line.y1;
            entry.last_line_h = lh;
            entry.last_line_x0 = line.x0;
            entry.last_line_x1 = line.x1;
        } else {
            active.push(ActiveBlock {
                block: TextBlock {
                    x0: line.x0,
                    y0: line.y0,
                    x1: line.x1,
                    y1: line.y1,
                    text: line.text.trim().to_string(),
                    line_count: 1,
                },
                last_line_y0: line.y0,
                last_line_y1: line.y1,
                last_line_h: lh,
                last_line_x0: line.x0,
                last_line_x1: line.x1,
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
                x0: 195.0,
                y0: 80.0,
                x1: 520.0,
                y1: 109.0,
                score: 0.7,
            },
            // Separate far-right column (> 3 * line_h away)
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
        // Line 2 merged `symbols:` + right symbols across the 70px gap (< 3 * 29 = 87px)
        assert!((merged[1].x0 - 14.0).abs() < 1e-3);
        assert!((merged[1].x1 - 520.0).abs() < 1e-3);
        // Far column stayed distinct
        assert!((merged[2].x0 - 700.0).abs() < 1e-3);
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
        assert_eq!(blocks[1].text, "First line of the paragraph.");
        assert_eq!(blocks[1].line_count, 2);
        assert_eq!(blocks[2].text, "日本語の文章です。");
        assert_eq!(blocks[2].line_count, 2);
    }
}
