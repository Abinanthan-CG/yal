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
        let mut lines = Vec::with_capacity(boxes.len());
        for text_box in &boxes {
            let text = self.recognize_box(rgba, width, height, text_box)?;
            if !text.trim().is_empty() {
                lines.push(text);
            }
        }
        Ok(lines)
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

/// Sort detected boxes into top-to-bottom, left-to-right reading order and merge
/// horizontally adjacent fragments on the same baseline (e.g. spaced code symbols
/// like `symbols: _ - + =` or a trailing `{`).
pub(crate) fn sort_and_merge_same_line_boxes(mut boxes: Vec<TextBox>) -> Vec<TextBox> {
    boxes.sort_by(|a, b| {
        let ay = 0.5 * (a.y0 + a.y1);
        let by = 0.5 * (b.y0 + b.y1);
        let tol = 0.5 * (a.y1 - a.y0).min(b.y1 - b.y0);
        if (ay - by).abs() < tol {
            a.x0.total_cmp(&b.x0)
        } else {
            ay.total_cmp(&by)
        }
    });

    let mut merged: Vec<TextBox> = Vec::with_capacity(boxes.len());
    for b in boxes {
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
}
