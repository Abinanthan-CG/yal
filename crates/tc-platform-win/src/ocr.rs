//! Native Windows WinRT OCR (`Windows.Media.Ocr.OcrEngine`) wrapper.
//!
//! All WinRT calls execute inside a freshly spawned worker thread initialized with
//! `RoInitialize(RO_INIT_MULTITHREADED)` and an RAII drop guard that calls
//! `RoUninitialize()` strictly after every WinRT reference has been released, so
//! callers on STA UI threads never fail with `RPC_E_CHANGED_MODE`.

use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;

use crate::win_helpers::RoMtaGuard;

/// An installed Windows OCR recognizer language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrLanguage {
    pub tag: String,
    pub display_name: String,
}

/// One recognized WinRT OCR line with its union pixel bounding box in the input image.
#[derive(Debug, Clone, PartialEq)]
pub struct WinRtLineBox {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub text: String,
}

/// Recognized text lines and the resolved BCP-47 language tag used by Windows OCR.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrRecognition {
    pub lines: Vec<String>,
    pub line_boxes: Vec<WinRtLineBox>,
    pub language_tag: String,
    pub text_angle_deg: Option<f32>,
}

/// Errors returned by native Windows OCR operations.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OcrError {
    #[error("no Windows OCR language packs are installed")]
    NoLanguagePacks,
    #[error("Windows OCR language `{0}` is not installed")]
    LanguageNotAvailable(String),
    #[error("cannot run OCR on an empty or invalid image buffer")]
    EmptyImage,
    #[error("failed to initialize Windows OCR engine: {0}")]
    EngineInit(String),
    #[error("Windows OCR recognition failed: {0}")]
    RecognitionFailed(String),
}

/// Enumerate all OCR recognizer languages currently installed on Windows.
pub fn available_ocr_languages() -> Vec<OcrLanguage> {
    let Ok(handle) = std::thread::Builder::new()
        .name("yal-winrt-ocr-langs".to_string())
        .spawn(|| {
            let _ro_guard = RoMtaGuard::init();
            {
                let Ok(view) = OcrEngine::AvailableRecognizerLanguages() else {
                    return Vec::new();
                };
                let mut out = Vec::new();
                for lang in view {
                    let Ok(tag) = lang.LanguageTag() else {
                        continue;
                    };
                    let display_name = lang
                        .DisplayName()
                        .map(|name| name.to_string())
                        .unwrap_or_else(|_| tag.to_string());
                    out.push(OcrLanguage {
                        tag: tag.to_string(),
                        display_name,
                    });
                }
                out
            }
        })
    else {
        return Vec::new();
    };

    handle.join().unwrap_or_default()
}

/// Recognize text inside a top-down 32-bit RGBA (`[R, G, B, A]`) pixel buffer.
pub fn recognize_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    language_tag: Option<&str>,
) -> Result<OcrRecognition, OcrError> {
    if width == 0 || height == 0 {
        return Err(OcrError::EmptyImage);
    }
    let expected_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(OcrError::EmptyImage)?;
    if rgba.len() != expected_len {
        return Err(OcrError::EmptyImage);
    }
    let bmp_width = i32::try_from(width).map_err(|_| {
        OcrError::RecognitionFailed(format!("image width {width} exceeds i32::MAX"))
    })?;
    let bmp_height = i32::try_from(height).map_err(|_| {
        OcrError::RecognitionFailed(format!("image height {height} exceeds i32::MAX"))
    })?;

    let rgba_owned = rgba.to_vec();
    let lang_owned = language_tag.map(str::to_owned);

    let handle = std::thread::Builder::new()
        .name("yal-winrt-ocr".to_string())
        .spawn(move || -> Result<OcrRecognition, OcrError> {
            let _ro_guard = RoMtaGuard::init();
            recognize_in_mta(
                &rgba_owned,
                width,
                height,
                bmp_width,
                bmp_height,
                lang_owned.as_deref(),
            )
        })
        .map_err(|e| OcrError::EngineInit(format!("failed to spawn OCR worker thread: {e}")))?;

    handle.join().map_err(|_| {
        OcrError::RecognitionFailed("WinRT OCR worker thread panicked unexpectedly".to_string())
    })?
}

/// Open Windows Settings -> Time & language -> Language & region.
pub fn open_windows_language_settings() -> Result<(), String> {
    crate::launch::open("ms-settings:regionlanguage")
}

fn rec_err(ctx: &str, err: impl std::fmt::Display) -> OcrError {
    OcrError::RecognitionFailed(format!("{ctx} failed: {err}"))
}

fn recognize_in_mta(
    rgba: &[u8],
    width: u32,
    height: u32,
    bmp_width: i32,
    bmp_height: i32,
    language_tag: Option<&str>,
) -> Result<OcrRecognition, OcrError> {
    let max_dim = OcrEngine::MaxImageDimension()
        .map_err(|e| OcrError::EngineInit(format!("MaxImageDimension failed: {e}")))?;
    if width > max_dim || height > max_dim {
        return Err(OcrError::RecognitionFailed(format!(
            "image dimensions ({width}x{height}) exceed Windows OCR maximum ({max_dim}px)"
        )));
    }

    let engine = create_ocr_engine(language_tag)?;
    let resolved_tag = engine
        .RecognizerLanguage()
        .and_then(|lang| lang.LanguageTag())
        .map(|tag| tag.to_string())
        .unwrap_or_else(|_| {
            language_tag
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
                .unwrap_or("und")
                .to_string()
        });

    let writer = DataWriter::new().map_err(|e| rec_err("DataWriter::new", e))?;
    writer
        .WriteBytes(rgba)
        .map_err(|e| rec_err("DataWriter::WriteBytes", e))?;
    let buffer = writer
        .DetachBuffer()
        .map_err(|e| rec_err("DataWriter::DetachBuffer", e))?;
    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Rgba8,
        bmp_width,
        bmp_height,
        BitmapAlphaMode::Premultiplied,
    )
    .map_err(|e| rec_err("SoftwareBitmap::CreateCopyWithAlphaFromBuffer", e))?;
    let result = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| rec_err("RecognizeAsync", e))?
        .join()
        .map_err(|e| rec_err("RecognizeAsync::join", e))?;
    let ocr_lines = result.Lines().map_err(|e| rec_err("OcrResult::Lines", e))?;
    let text_angle_deg = result
        .TextAngle()
        .ok()
        .and_then(|angle_ref| angle_ref.Value().ok())
        .map(|deg| deg as f32)
        .filter(|deg| deg.is_finite());

    let mut lines = Vec::new();
    let mut line_boxes = Vec::new();
    for line in ocr_lines {
        let Ok(words) = line.Words() else {
            continue;
        };
        let mut word_strings = Vec::new();
        let mut word_boxes = Vec::new();
        for word in words {
            if let Ok(text) = word.Text() {
                let s = text.to_string();
                if !s.is_empty() {
                    if let Ok(rect) = word.BoundingRect() {
                        let x0 = rect.X;
                        let y0 = rect.Y;
                        let x1 = rect.X + rect.Width;
                        let y1 = rect.Y + rect.Height;
                        if x0.is_finite()
                            && y0.is_finite()
                            && x1.is_finite()
                            && y1.is_finite()
                            && x1 > x0
                            && y1 > y0
                        {
                            word_boxes.push(WordBox {
                                x0,
                                y0,
                                x1,
                                y1,
                                text: s.clone(),
                            });
                        }
                    }
                    word_strings.push(s);
                }
            }
        }
        let joined = join_ocr_words(&word_strings);
        if !joined.is_empty() {
            let runs = split_line_words_into_runs(&word_boxes, rgba, width, height, text_angle_deg);
            line_boxes.extend(runs);
            lines.push(joined);
        }
    }

    Ok(OcrRecognition {
        lines,
        line_boxes,
        language_tag: resolved_tag,
        text_angle_deg,
    })
}

fn create_ocr_engine(language_tag: Option<&str>) -> Result<OcrEngine, OcrError> {
    if let Some(trimmed) = language_tag
        .map(str::trim)
        .filter(|tag| !tag.is_empty() && !tag.eq_ignore_ascii_case("auto"))
    {
        let lang = Language::CreateLanguage(&HSTRING::from(trimmed))
            .map_err(|_| OcrError::LanguageNotAvailable(trimmed.to_string()))?;
        let supported = OcrEngine::IsLanguageSupported(&lang).unwrap_or(false);
        if !supported {
            return Err(OcrError::LanguageNotAvailable(trimmed.to_string()));
        }
        return OcrEngine::TryCreateFromLanguage(&lang)
            .map_err(|e| OcrError::EngineInit(e.to_string()));
    }

    if let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages() {
        return Ok(engine);
    }

    let languages = OcrEngine::AvailableRecognizerLanguages()
        .map_err(|e| OcrError::EngineInit(e.to_string()))?;
    let Some(first_lang) = languages.into_iter().next() else {
        return Err(OcrError::NoLanguagePacks);
    };
    OcrEngine::TryCreateFromLanguage(&first_lang).map_err(|e| OcrError::EngineInit(e.to_string()))
}

#[derive(Debug, Clone, PartialEq)]
struct WordBox {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    text: String,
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
        Some(0.5 * values[mid - 1] + 0.5 * values[mid])
    }
}

/// Map a WinRT OCR bounding rect from the deskewed frame back into original image pixel space.
///
/// When WinRT reports a significant `text_angle_deg` (`|deg| >= 1.2`), `OcrWord::BoundingRect()`
/// coordinates live in the deskewed frame rotated by `-deg` around the image center.
/// Rotating the 4 corners by `+deg` around `(width * 0.5, height * 0.5)` and taking their clamped
/// enclosing AABB aligns both pixel sampling probes and returned `WinRtLineBox` bounds with the
/// original image pixels.
fn map_deskewed_rect_to_image(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    width: u32,
    height: u32,
    text_angle_deg: Option<f32>,
) -> (f32, f32, f32, f32) {
    let Some(deg) = text_angle_deg.filter(|d| d.is_finite() && d.abs() >= 1.2) else {
        return (x0, y0, x1, y1);
    };
    if width == 0
        || height == 0
        || !x0.is_finite()
        || !y0.is_finite()
        || !x1.is_finite()
        || !y1.is_finite()
    {
        return (x0, y0, x1, y1);
    }
    let cx = width as f64 * 0.5;
    let cy = height as f64 * 0.5;
    let (sin_a, cos_a) = (deg as f64).to_radians().sin_cos();
    let corners = [
        (x0 as f64, y0 as f64),
        (x1 as f64, y0 as f64),
        (x1 as f64, y1 as f64),
        (x0 as f64, y1 as f64),
    ];
    let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for (px, py) in corners {
        let dx = px - cx;
        let dy = py - cy;
        let rx = cx + dx * cos_a - dy * sin_a;
        let ry = cy + dx * sin_a + dy * cos_a;
        min_x = min_x.min(rx);
        min_y = min_y.min(ry);
        max_x = max_x.max(rx);
        max_y = max_y.max(ry);
    }
    let w_f = width as f64;
    let h_f = height as f64;
    let out_x0 = min_x.clamp(0.0, w_f) as f32;
    let out_y0 = min_y.clamp(0.0, h_f) as f32;
    let out_x1 = max_x.clamp(out_x0 as f64, w_f) as f32;
    let out_y1 = max_y.clamp(out_y0 as f64, h_f) as f32;
    (out_x0, out_y0, out_x1, out_y1)
}

fn sample_border_bg_rgb(
    rgba: &[u8],
    width: u32,
    height: u32,
    [x0, y0, x1, y1]: [f32; 4],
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
    let y_above = (y0.floor() as i64).saturating_sub(2).clamp(0, max_y) as u32;
    let y_below = (y1.ceil() as i64).saturating_add(1).clamp(0, max_y) as u32;

    let span = (x_hi - x_lo).saturating_add(1);
    let step = (span / 16).max(1);
    let cap = ((span / step) as usize + 2) * 2;
    let mut rs = Vec::with_capacity(cap);
    let mut gs = Vec::with_capacity(cap);
    let mut bs = Vec::with_capacity(cap);

    let mut sample_row = |y: u32| {
        let mut x = x_lo;
        loop {
            let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
            rs.push(rgba[idx] as f32);
            gs.push(rgba[idx + 1] as f32);
            bs.push(rgba[idx + 2] as f32);
            if x == x_hi {
                break;
            }
            x = x.saturating_add(step).min(x_hi);
        }
    };
    sample_row(y_above);
    sample_row(y_below);

    Some([
        median_f32(&mut rs)?,
        median_f32(&mut gs)?,
        median_f32(&mut bs)?,
    ])
}

fn rgb_distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dr = a[0] - b[0];
    let dg = a[1] - b[1];
    let db = a[2] - b[2];
    (dr * dr + dg * dg + db * db).sqrt()
}

fn has_vertical_divider_barrier(
    rgba: &[u8],
    width: u32,
    height: u32,
    a: [f32; 4],
    b: [f32; 4],
) -> bool {
    if width < 3
        || height < 4
        || !is_valid_rgba(rgba, width, height)
        || !a[1].is_finite()
        || !a[2].is_finite()
        || !a[3].is_finite()
        || !b[0].is_finite()
        || !b[1].is_finite()
        || !b[3].is_finite()
    {
        return false;
    }
    let x_lo = (a[2].ceil() as i64).saturating_add(1).max(1);
    let x_hi = (b[0].floor() as i64)
        .saturating_sub(1)
        .min((width as i64).saturating_sub(2));
    if x_lo > x_hi {
        return false;
    }
    let y_top = a[1].min(b[1]).floor().clamp(0.0, height as f32) as u32;
    let y_bot = a[3].max(b[3]).ceil().clamp(0.0, height as f32) as u32;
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

fn split_line_words_into_runs(
    words: &[WordBox],
    rgba: &[u8],
    width: u32,
    height: u32,
    text_angle_deg: Option<f32>,
) -> Vec<WinRtLineBox> {
    let mut sorted: Vec<(usize, &WordBox)> = words
        .iter()
        .enumerate()
        .filter(|(_, w)| {
            !w.text.is_empty()
                && w.x0.is_finite()
                && w.y0.is_finite()
                && w.x1.is_finite()
                && w.y1.is_finite()
                && w.x1 > w.x0
                && w.y1 > w.y0
        })
        .collect();
    if sorted.is_empty() {
        return Vec::new();
    }
    if sorted.len() > 1 {
        sorted.sort_by(|(_, a), (_, b)| a.x0.total_cmp(&b.x0));
    }

    let mut heights: Vec<f32> = sorted
        .iter()
        .map(|(_, w)| (w.y1 - w.y0).max(1.0))
        .filter(|h| h.is_finite())
        .collect();
    let ref_h = median_f32(&mut heights)
        .filter(|v| v.is_finite())
        .unwrap_or(1.0)
        .max(1.0);
    let mut pos_gaps: Vec<f32> = sorted
        .windows(2)
        .map(|pair| pair[1].1.x0 - pair[0].1.x1)
        .filter(|g| g.is_finite() && *g > 0.0)
        .collect();
    let min_gap_clamp = (0.20 * ref_h).min(f32::MAX);
    let max_gap_clamp = (0.55 * ref_h).max(min_gap_clamp);
    let median_gap = if min_gap_clamp.is_finite() && max_gap_clamp.is_finite() {
        median_f32(&mut pos_gaps)
            .filter(|v| v.is_finite())
            .unwrap_or(min_gap_clamp)
            .clamp(min_gap_clamp, max_gap_clamp)
    } else {
        1.0
    };

    let valid_rgba = is_valid_rgba(rgba, width, height);
    let mut runs = Vec::new();
    let mut run_start = 0usize;

    for idx in 0..sorted.len() {
        let is_last = idx + 1 == sorted.len();
        let should_split = if is_last {
            true
        } else {
            let a = sorted[idx].1;
            let b = sorted[idx + 1].1;
            let gap = b.x0 - a.x1;
            let min_h = (a.y1 - a.y0).min(b.y1 - b.y0).max(1.0);
            let both_cjk = a.text.chars().last().is_some_and(is_cjk_scalar)
                && b.text.chars().next().is_some_and(is_cjk_scalar);
            let gap_threshold = if both_cjk {
                0.90 * min_h
            } else {
                (1.35 * min_h).max(2.6 * median_gap)
            };

            let gap_split = gap.is_finite() && gap > gap_threshold;
            let (img_a, img_b) = if !gap_split && valid_rgba {
                let (ax0, ay0, ax1, ay1) = map_deskewed_rect_to_image(
                    a.x0,
                    a.y0,
                    a.x1,
                    a.y1,
                    width,
                    height,
                    text_angle_deg,
                );
                let (bx0, by0, bx1, by1) = map_deskewed_rect_to_image(
                    b.x0,
                    b.y0,
                    b.x1,
                    b.y1,
                    width,
                    height,
                    text_angle_deg,
                );
                ([ax0, ay0, ax1, ay1], [bx0, by0, bx1, by1])
            } else {
                ([a.x0, a.y0, a.x1, a.y1], [b.x0, b.y0, b.x1, b.y1])
            };
            let divider_split = !gap_split
                && valid_rgba
                && gap.is_finite()
                && gap >= 3.0
                && has_vertical_divider_barrier(rgba, width, height, img_a, img_b);
            let bg_split = !gap_split
                && !divider_split
                && valid_rgba
                && match (
                    sample_border_bg_rgb(rgba, width, height, img_a),
                    sample_border_bg_rgb(rgba, width, height, img_b),
                ) {
                    (Some(bg_a), Some(bg_b)) => rgb_distance(bg_a, bg_b) >= 36.0,
                    _ => false,
                };
            gap_split || divider_split || bg_split
        };

        if should_split {
            let slice = &sorted[run_start..=idx];
            let mut run_words: Vec<(usize, &WordBox)> = slice.to_vec();
            run_words.sort_by_key(|(orig_idx, _)| *orig_idx);
            let run_texts: Vec<String> = run_words.iter().map(|(_, w)| w.text.clone()).collect();
            let text = join_ocr_words(&run_texts);
            if !text.is_empty() {
                let (mut x0, mut y0) = (f32::INFINITY, f32::INFINITY);
                let (mut x1, mut y1) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
                for (_, w) in slice {
                    x0 = x0.min(w.x0);
                    y0 = y0.min(w.y0);
                    x1 = x1.max(w.x1);
                    y1 = y1.max(w.y1);
                }
                let (x0, y0, x1, y1) =
                    map_deskewed_rect_to_image(x0, y0, x1, y1, width, height, text_angle_deg);
                if x0.is_finite()
                    && y0.is_finite()
                    && x1.is_finite()
                    && y1.is_finite()
                    && x1 > x0
                    && y1 > y0
                {
                    runs.push(WinRtLineBox {
                        x0,
                        y0,
                        x1,
                        y1,
                        text,
                    });
                }
            }
            run_start = idx + 1;
        }
    }

    runs
}

fn join_ocr_words(words: &[String]) -> String {
    let mut out = String::new();
    for word in words {
        if word.is_empty() {
            continue;
        }
        if let (Some(prev_last), Some(next_first)) = (out.chars().last(), word.chars().next()) {
            if !(is_cjk_scalar(prev_last) && is_cjk_scalar(next_first)) {
                out.push(' ');
            }
        }
        out.push_str(word);
    }
    out
}

fn is_cjk_scalar(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x11FF
            | 0x2E80..=0x2EFF
            | 0x2F00..=0x2FDF
            | 0x3000..=0x303F
            | 0x3040..=0x309F
            | 0x30A0..=0x30FF
            | 0x3100..=0x312F
            | 0x3130..=0x318F
            | 0x3190..=0x319F
            | 0x31A0..=0x31BF
            | 0x31C0..=0x31EF
            | 0x31F0..=0x31FF
            | 0x3200..=0x32FF
            | 0x3300..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7AF
            | 0xD7B0..=0xD7FF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B73F
            | 0x2B740..=0x2B81F
            | 0x2B820..=0x2CEAF
            | 0x2CEB0..=0x2EBEF
            | 0x30000..=0x3134F
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use windows::core::w;
    use windows::Win32::Foundation::{COLORREF, RECT};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
        GdiFlush, SelectObject, SetBkColor, SetBkMode, SetTextColor, ANTIALIASED_QUALITY,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DIB_RGB_COLORS,
        DT_CENTER, DT_SINGLELINE, DT_VCENTER, HBITMAP, HDC, HFONT, HGDIOBJ, OPAQUE, OUT_TT_PRECIS,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

    struct TestDcGuard(HDC);
    impl Drop for TestDcGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: Created by `CreateCompatibleDC` in this test helper.
                unsafe {
                    let _ = DeleteDC(self.0);
                }
            }
        }
    }

    struct TestBitmapGuard(HBITMAP);
    impl Drop for TestBitmapGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: Created by `CreateDIBSection` and deselected before drop.
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(self.0 .0));
                }
            }
        }
    }

    struct TestFontGuard(HFONT);
    impl Drop for TestFontGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: Created by `CreateFontW` and deselected before drop.
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(self.0 .0));
                }
            }
        }
    }

    struct TestSelectGuard {
        hdc: HDC,
        previous: HGDIOBJ,
    }
    impl Drop for TestSelectGuard {
        fn drop(&mut self) {
            if !self.hdc.is_invalid() && !self.previous.is_invalid() {
                // SAFETY: Restores previous GDI object into `self.hdc` before deletion.
                unsafe {
                    let _ = SelectObject(self.hdc, self.previous);
                }
            }
        }
    }

    struct StaComGuard(bool);
    impl Drop for StaComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: Balances `CoInitializeEx(COINIT_APARTMENTTHREADED)` on this test thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn render_text_rgba(text: &str, width: u32, height: u32) -> Vec<u8> {
        // SAFETY: Passing `None` creates a memory DC compatible with the current screen.
        let raw_dc = unsafe { CreateCompatibleDC(None) };
        assert!(!raw_dc.is_invalid(), "CreateCompatibleDC failed");
        let mem_dc = TestDcGuard(raw_dc);

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        // SAFETY: `mem_dc.0` and `bmi` are valid; `bits_ptr` receives the DIB pixel buffer.
        let raw_hbmp = unsafe {
            CreateDIBSection(Some(mem_dc.0), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
        }
        .expect("CreateDIBSection should succeed");
        assert!(!raw_hbmp.is_invalid() && !bits_ptr.is_null());
        let dib = TestBitmapGuard(raw_hbmp);

        let byte_len = (width as usize) * (height as usize) * 4;
        // SAFETY: Fill top-down 32-bit DIB with opaque white (`0xFF` in all channels).
        unsafe {
            std::slice::from_raw_parts_mut(bits_ptr.cast::<u8>(), byte_len).fill(0xFF);
        }

        // SAFETY: `w!("Segoe UI")` is a static null-terminated UTF-16 face name.
        let raw_font = unsafe {
            CreateFontW(
                -56,
                0,
                0,
                0,
                700,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_TT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                w!("Segoe UI"),
            )
        };
        assert!(!raw_font.is_invalid(), "CreateFontW failed");
        let font = TestFontGuard(raw_font);

        {
            // SAFETY: Both `mem_dc.0` and `dib.0` are valid handles.
            let prev_bmp = unsafe { SelectObject(mem_dc.0, HGDIOBJ(dib.0 .0)) };
            assert!(!prev_bmp.is_invalid());
            let _bmp_sel = TestSelectGuard {
                hdc: mem_dc.0,
                previous: prev_bmp,
            };

            // SAFETY: Both `mem_dc.0` and `font.0` are valid handles.
            let prev_font = unsafe { SelectObject(mem_dc.0, HGDIOBJ(font.0 .0)) };
            assert!(!prev_font.is_invalid());
            let _font_sel = TestSelectGuard {
                hdc: mem_dc.0,
                previous: prev_font,
            };

            // SAFETY: `mem_dc.0` is a valid memory DC with the DIB and font selected.
            unsafe {
                SetBkMode(mem_dc.0, OPAQUE);
                SetBkColor(mem_dc.0, COLORREF(0x00FF_FFFF));
                SetTextColor(mem_dc.0, COLORREF(0x0000_0000));
            }

            let mut wide: Vec<u16> = text.encode_utf16().collect();
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: height as i32,
            };
            // SAFETY: `wide` and `rect` are valid mutable buffers for the selected DIB DC.
            let drawn = unsafe {
                DrawTextW(
                    mem_dc.0,
                    &mut wide,
                    &mut rect,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                )
            };
            assert!(drawn > 0, "DrawTextW should draw text");
            // SAFETY: Flush GDI drawing commands before reading DIB pixels on CPU.
            unsafe {
                let _ = GdiFlush();
            }
        }

        // SAFETY: `dib` is still alive and deselected, containing `byte_len` BGRA bytes.
        let bgra = unsafe { std::slice::from_raw_parts(bits_ptr.cast::<u8>(), byte_len) };
        let mut rgba = Vec::with_capacity(byte_len);
        for px in bgra.as_chunks::<4>().0 {
            rgba.extend_from_slice(&[px[2], px[1], px[0], 0xFF]);
        }
        rgba
    }

    #[test]
    fn available_ocr_languages_runs_without_panicking() {
        let _langs = available_ocr_languages();
    }

    #[test]
    fn recognize_rgba_rejects_empty_or_mismatched_buffers() {
        assert_eq!(recognize_rgba(&[], 0, 10, None), Err(OcrError::EmptyImage));
        assert_eq!(recognize_rgba(&[], 10, 0, None), Err(OcrError::EmptyImage));
        assert_eq!(
            recognize_rgba(&[255u8; 12], 2, 2, None),
            Err(OcrError::EmptyImage)
        );
    }

    #[test]
    fn join_ocr_words_handles_latin_and_cjk_spacing() {
        assert_eq!(
            join_ocr_words(&["YAL".to_string(), "OCR".to_string(), "2026".to_string()]),
            "YAL OCR 2026"
        );
        assert_eq!(
            join_ocr_words(&["東京".to_string(), "タワー".to_string()]),
            "東京タワー"
        );
        assert_eq!(
            join_ocr_words(&["YAL".to_string(), "日本語".to_string(), "2026".to_string()]),
            "YAL 日本語 2026"
        );
    }

    #[test]
    fn split_line_words_separates_wide_columns_and_keeps_normal_words() {
        let words = vec![
            WordBox {
                x0: 10.0,
                y0: 20.0,
                x1: 50.0,
                y1: 40.0,
                text: "Hello".to_string(),
            },
            WordBox {
                x0: 56.0,
                y0: 20.0,
                x1: 100.0,
                y1: 40.0,
                text: "world".to_string(),
            },
            WordBox {
                x0: 210.0,
                y0: 20.0,
                x1: 260.0,
                y1: 40.0,
                text: "Column".to_string(),
            },
            WordBox {
                x0: 266.0,
                y0: 20.0,
                x1: 280.0,
                y1: 40.0,
                text: "2".to_string(),
            },
        ];
        let runs = split_line_words_into_runs(&words, &[], 0, 0, None);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].text, "Hello world");
        assert!((runs[0].x0 - 10.0).abs() < 1e-3 && (runs[0].x1 - 100.0).abs() < 1e-3);
        assert_eq!(runs[1].text, "Column 2");
        assert!((runs[1].x0 - 210.0).abs() < 1e-3 && (runs[1].x1 - 280.0).abs() < 1e-3);
    }

    #[test]
    fn split_line_words_preserves_rtl_logical_order_after_column_split() {
        // WinRT emits RTL words in logical reading order (right-to-left on screen).
        let words = vec![
            WordBox {
                x0: 260.0,
                y0: 20.0,
                x1: 310.0,
                y1: 40.0,
                text: "مرحبا".to_string(),
            },
            WordBox {
                x0: 204.0,
                y0: 20.0,
                x1: 254.0,
                y1: 40.0,
                text: "بالعالم".to_string(),
            },
            WordBox {
                x0: 76.0,
                y0: 20.0,
                x1: 120.0,
                y1: 40.0,
                text: "عمود".to_string(),
            },
            WordBox {
                x0: 20.0,
                y0: 20.0,
                x1: 70.0,
                y1: 40.0,
                text: "ثاني".to_string(),
            },
        ];
        let runs = split_line_words_into_runs(&words, &[], 0, 0, None);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].text, "عمود ثاني");
        assert_eq!(runs[1].text, "مرحبا بالعالم");
    }

    #[test]
    fn map_deskewed_rect_to_image_round_trips_and_clamps() {
        let (w, h) = (400u32, 200u32);
        // Small angle (< 1.2 deg) or None leaves coordinates untouched.
        assert_eq!(
            map_deskewed_rect_to_image(10.0, 20.0, 50.0, 40.0, w, h, None),
            (10.0, 20.0, 50.0, 40.0)
        );
        assert_eq!(
            map_deskewed_rect_to_image(10.0, 20.0, 50.0, 40.0, w, h, Some(1.1)),
            (10.0, 20.0, 50.0, 40.0)
        );

        // Exact 90-degree clockwise rotation around center (200, 100) and inverse round-trip.
        let rot90 = map_deskewed_rect_to_image(240.0, 90.0, 260.0, 110.0, w, h, Some(90.0));
        assert!((rot90.0 - 190.0).abs() < 1e-3);
        assert!((rot90.1 - 140.0).abs() < 1e-3);
        assert!((rot90.2 - 210.0).abs() < 1e-3);
        assert!((rot90.3 - 160.0).abs() < 1e-3);

        let back =
            map_deskewed_rect_to_image(rot90.0, rot90.1, rot90.2, rot90.3, w, h, Some(-90.0));
        assert!((back.0 - 240.0).abs() < 1e-3);
        assert!((back.1 - 90.0).abs() < 1e-3);
        assert!((back.2 - 260.0).abs() < 1e-3);
        assert!((back.3 - 110.0).abs() < 1e-3);

        // Arbitrary angle (+15 deg) moves rect center by +15 deg around image center.
        let (rx0, ry0, rx1, ry1) =
            map_deskewed_rect_to_image(240.0, 90.0, 260.0, 110.0, w, h, Some(15.0));
        let (cx, cy) = (200.0f32, 100.0f32);
        let (s, c) = 15.0f32.to_radians().sin_cos();
        let exp_cx = cx + 50.0 * c;
        let exp_cy = cy + 50.0 * s;
        assert!(((rx0 + rx1) * 0.5 - exp_cx).abs() < 1e-2);
        assert!(((ry0 + ry1) * 0.5 - exp_cy).abs() < 1e-2);
        assert!(rx0 >= 0.0 && ry0 >= 0.0 && rx1 <= w as f32 && ry1 <= h as f32);

        // Out-of-bounds rotated corners clamp safely inside [0, w] x [0, h].
        let clamped = map_deskewed_rect_to_image(-500.0, -500.0, 900.0, 900.0, w, h, Some(30.0));
        assert_eq!(clamped, (0.0, 0.0, w as f32, h as f32));
    }

    #[test]
    fn split_line_words_extreme_f32_coords_never_panic() {
        let (w, h) = (32u32, 32u32);
        let rgba = vec![200u8; (w as usize) * (h as usize) * 4];
        let extreme = vec![
            WordBox {
                x0: f32::MIN,
                y0: f32::MIN,
                x1: -1.0,
                y1: 0.0,
                text: "Left".to_string(),
            },
            WordBox {
                x0: 0.0,
                y0: -10.0,
                x1: f32::MAX,
                y1: f32::MAX,
                text: "Right".to_string(),
            },
            WordBox {
                x0: f32::MIN,
                y0: f32::MIN,
                x1: f32::MAX,
                y1: f32::MAX,
                text: "Span".to_string(),
            },
        ];
        let runs_plain = split_line_words_into_runs(&extreme, &rgba, w, h, None);
        assert!(!runs_plain.is_empty());
        let runs_tilted = split_line_words_into_runs(&extreme, &rgba, w, h, Some(15.0));
        for r in &runs_tilted {
            assert!(r.x0.is_finite() && r.y0.is_finite() && r.x1.is_finite() && r.y1.is_finite());
            assert!(r.x0 >= 0.0 && r.x1 <= w as f32 && r.y0 >= 0.0 && r.y1 <= h as f32);
        }
    }

    #[test]
    fn split_line_words_splits_on_vertical_divider_line() {
        let (w, h) = (200u32, 60u32);
        let mut rgba = vec![255u8; (w as usize) * (h as usize) * 4];
        // Draw a 1px dark vertical divider at x = 90 spanning full height.
        for y in 0..h {
            let idx = ((y as usize) * (w as usize) + 90) * 4;
            rgba[idx] = 40;
            rgba[idx + 1] = 40;
            rgba[idx + 2] = 40;
        }
        // Narrow gap (10px < 1.35 * 20 = 27px), but separated by the vertical divider.
        let words = vec![
            WordBox {
                x0: 20.0,
                y0: 20.0,
                x1: 85.0,
                y1: 40.0,
                text: "Sidebar".to_string(),
            },
            WordBox {
                x0: 95.0,
                y0: 20.0,
                x1: 170.0,
                y1: 40.0,
                text: "Content".to_string(),
            },
        ];
        let runs = split_line_words_into_runs(&words, &rgba, w, h, None);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].text, "Sidebar");
        assert_eq!(runs[1].text, "Content");
    }

    #[test]
    fn split_line_words_splits_on_background_color_jump() {
        let (w, h) = (200u32, 60u32);
        let mut rgba = vec![255u8; (w as usize) * (h as usize) * 4];
        // Dark sidebar on x < 90, white pane on x >= 90.
        for y in 0..h {
            for x in 0..90u32 {
                let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
                rgba[idx] = 30;
                rgba[idx + 1] = 32;
                rgba[idx + 2] = 38;
            }
        }
        // Narrow gap (2px, below divider gap threshold >= 3.0) so ONLY background jump triggers.
        let words = vec![
            WordBox {
                x0: 20.0,
                y0: 20.0,
                x1: 89.0,
                y1: 40.0,
                text: "Inbox".to_string(),
            },
            WordBox {
                x0: 91.0,
                y0: 20.0,
                x1: 165.0,
                y1: 40.0,
                text: "Subject".to_string(),
            },
        ];
        let runs = split_line_words_into_runs(&words, &rgba, w, h, None);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].text, "Inbox");
        assert_eq!(runs[1].text, "Subject");
    }

    #[test]
    fn split_line_words_handles_empty_single_nan_and_truncated_buffers() {
        assert!(split_line_words_into_runs(&[], &[], 0, 0, None).is_empty());

        let single = vec![WordBox {
            x0: 5.0,
            y0: 10.0,
            x1: 45.0,
            y1: 30.0,
            text: "Solo".to_string(),
        }];
        let runs = split_line_words_into_runs(&single, &[0u8; 7], 100, 100, None);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text, "Solo");

        let dirty = vec![
            WordBox {
                x0: f32::NAN,
                y0: 10.0,
                x1: 40.0,
                y1: 30.0,
                text: "Bad".to_string(),
            },
            WordBox {
                x0: 10.0,
                y0: f32::INFINITY,
                x1: 50.0,
                y1: 30.0,
                text: "Inf".to_string(),
            },
            WordBox {
                x0: 60.0,
                y0: 10.0,
                x1: 50.0,
                y1: 30.0,
                text: "Inverted".to_string(),
            },
            WordBox {
                x0: 20.0,
                y0: 10.0,
                x1: 60.0,
                y1: 30.0,
                text: "Valid".to_string(),
            },
        ];
        let clean_runs = split_line_words_into_runs(&dirty, &[128u8; 12], 50, 50, None);
        assert_eq!(clean_runs.len(), 1);
        assert_eq!(clean_runs[0].text, "Valid");
    }

    #[test]
    fn live_winrt_ocr_recognizes_rendered_text_even_from_sta_thread() {
        let langs = available_ocr_languages();
        if langs.is_empty() {
            return;
        }

        let (w, h) = (640u32, 160u32);
        let rgba = render_text_rgba("YAL OCR 2026", w, h);

        let rec = recognize_rgba(&rgba, w, h, None)
            .expect("WinRT OCR should recognize crisp GDI-rendered text");
        let joined = rec.lines.join(" ");
        eprintln!(
            "WinRT OCR recognized ({}): {:?}",
            rec.language_tag, rec.lines
        );
        assert!(
            joined.contains("YAL") && joined.contains("OCR") && joined.contains("2026"),
            "unexpected OCR output ({}): `{joined}`",
            rec.language_tag
        );

        // Verify STA thread callers never hit RPC_E_CHANGED_MODE.
        let sta_handle = std::thread::spawn(move || {
            // SAFETY: Initializes COM as STA on a dedicated test thread.
            let sta_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
            let _sta_guard = StaComGuard(sta_ok);
            recognize_rgba(&rgba, w, h, None)
        });
        let sta_rec = sta_handle
            .join()
            .expect("STA test thread should not panic")
            .expect("WinRT OCR must succeed when invoked from an STA thread");
        let sta_joined = sta_rec.lines.join(" ");
        assert!(
            sta_joined.contains("YAL") && sta_joined.contains("OCR") && sta_joined.contains("2026"),
            "unexpected STA OCR output ({}): `{sta_joined}`",
            sta_rec.language_tag
        );
    }
}
