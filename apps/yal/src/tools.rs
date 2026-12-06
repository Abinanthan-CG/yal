//! Background orchestration for Screen OCR, Color Picker, and Clipboard Image OCR.
//!
//! All capture, overlay, and WinRT OCR work runs on dedicated worker threads so
//! the Direct2D palette message loop never blocks. Pending handoffs back to the
//! UI thread pass through [`ToolsBridge`] and custom palette command messages.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tc_clipboard::{
    color_from_rgb, decode_png_rgba, decode_qr_codes_rgba, format_ocr_lines, format_qr_hud_preview,
    prepare_ocr_rgba, OcrFormatMode, PickerColorFormat,
};
use tc_platform::{Clipboard, Settings};
use tc_platform_win::{
    available_ocr_languages, open_windows_language_settings, recognize_rgba, OcrError, OcrLanguage,
    OcrRecognition, ScreenSnapshot, WindowsClipboard, WindowsSettings,
};
use tc_ui::{
    run_lens_overlay, sample_block_colors, CaptureMode, CaptureResult, LensOverlayConfig,
    LensOverlayResult, LensRequest, LensTargetLang, LensTranslatedBlock, LensTranslationOutcome,
    OverlayColorFormat, OverlayOcrMode, OverlaySnapshot, PaletteHandle,
};

use crate::features::FeatureStores;
use crate::ocr_worker;
use crate::translate::{self, TranslateConfig};

/// Settings key for the OCR engine backend (`"neural"` for pure-Rust PP-OCRv6 Small or `"windows"` for WinRT).
pub const KEY_OCR_ENGINE: &str = "ocr.engine";
/// Settings key for the configured Windows OCR language tag (`"auto"` or BCP-47 tag).
pub const KEY_OCR_LANGUAGE: &str = "ocr.language";
/// Settings key for the default OCR formatting mode (`"smart"` or `"raw"`).
pub const KEY_OCR_MODE: &str = "ocr.mode";
/// Settings key for the default Color Picker copy format (`"hex"`, `"rgb"`, `"hsl"`, `"oklch"`).
pub const KEY_COLOR_PICKER_FORMAT: &str = "colorPicker.defaultFormat";

/// User-selectable OCR backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OcrEnginePreference {
    /// Local pure-Rust `PP-OCRv6 Small` (RTen ONNX in ephemeral `--ocr-worker`) with WinRT offline fallback.
    #[default]
    Neural,
    /// Built-in Windows WinRT `OcrEngine` (zero downloads).
    Windows,
}

impl OcrEnginePreference {
    /// Stable persisted key in `settings.json`.
    pub fn key(self) -> &'static str {
        match self {
            Self::Neural => "neural",
            Self::Windows => "windows",
        }
    }

    /// Parse a persisted setting key (case-insensitive).
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("neural") || trimmed.eq_ignore_ascii_case("pp-ocrv6") {
            Some(Self::Neural)
        } else if trimmed.eq_ignore_ascii_case("windows") || trimmed.eq_ignore_ascii_case("winrt") {
            Some(Self::Windows)
        } else {
            None
        }
    }

    /// Flip between Neural (`PP-OCRv6 Small`) and Windows (`WinRT`).
    pub fn toggle(self) -> Self {
        match self {
            Self::Neural => Self::Windows,
            Self::Windows => Self::Neural,
        }
    }

    /// Human-readable short label for settings & toasts.
    pub fn label(self) -> &'static str {
        match self {
            Self::Neural => "PP-OCRv6 (Neural)",
            Self::Windows => "Windows (WinRT)",
        }
    }
}

/// Palette command posted when a background Screen OCR capture opens the OCR Preview screen.
pub const COMMAND_OPEN_OCR_PREVIEW: u32 = 5;
/// Palette command posted when a background Color Picker pick opens the Color Inspector screen.
pub const COMMAND_OPEN_COLOR_INSPECTOR: u32 = 6;

static CAPTURE_OVERLAY_ACTIVE: AtomicBool = AtomicBool::new(false);

/// RAII guard ensuring only one full-desktop capture overlay runs at a time.
struct CaptureOverlayGuard;

impl CaptureOverlayGuard {
    fn try_acquire() -> Option<Self> {
        CAPTURE_OVERLAY_ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for CaptureOverlayGuard {
    fn drop(&mut self) {
        CAPTURE_OVERLAY_ACTIVE.store(false, Ordering::Release);
    }
}

fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.lines().count().max(1)
    }
}

/// Active OCR preview payload displayed in the OCR Preview screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrPreviewState {
    pub text: String,
    pub raw_text: String,
    pub smart_text: String,
    pub mode: OcrFormatMode,
    pub language_tag: String,
    pub line_count: usize,
    pub char_count: usize,
}

impl OcrPreviewState {
    /// Construct an [`OcrPreviewState`] from pre-formatted Smart and Raw OCR strings.
    pub fn from_texts(
        smart_text: String,
        raw_text: String,
        mode: OcrFormatMode,
        language_tag: String,
    ) -> Self {
        let text = match mode {
            OcrFormatMode::Smart => smart_text.clone(),
            OcrFormatMode::Raw => raw_text.clone(),
        };
        let line_count = count_lines(&text);
        let char_count = text.chars().count();
        Self {
            text,
            raw_text,
            smart_text,
            mode,
            language_tag,
            line_count,
            char_count,
        }
    }

    /// Flip between Smart and Raw OCR formatting modes and refresh derived counts.
    pub fn toggle_mode(&mut self) {
        self.mode = self.mode.toggle();
        self.text = match self.mode {
            OcrFormatMode::Smart => self.smart_text.clone(),
            OcrFormatMode::Raw => self.raw_text.clone(),
        };
        self.line_count = count_lines(&self.text);
        self.char_count = self.text.chars().count();
    }
}

/// Thread-safe handoff bridge carrying pending OCR Preview / Color Inspector payloads
/// from background capture worker threads onto the Direct2D palette message loop.
#[derive(Debug, Default)]
pub struct ToolsBridge {
    pending_ocr_preview: Mutex<Option<OcrPreviewState>>,
    pending_color_hex: Mutex<Option<String>>,
}

impl ToolsBridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_pending_ocr_preview(&self, state: OcrPreviewState) {
        *lock_or_recover(&self.pending_ocr_preview) = Some(state);
    }

    pub fn take_pending_ocr_preview(&self) -> Option<OcrPreviewState> {
        lock_or_recover(&self.pending_ocr_preview).take()
    }

    pub fn set_pending_color_hex(&self, hex: String) {
        *lock_or_recover(&self.pending_color_hex) = Some(hex);
    }

    pub fn take_pending_color_hex(&self) -> Option<String> {
        lock_or_recover(&self.pending_color_hex).take()
    }
}

/// Read the configured OCR engine preference, defaulting to [`OcrEnginePreference::Neural`].
pub fn configured_ocr_engine(settings: &impl Settings) -> OcrEnginePreference {
    settings
        .get(KEY_OCR_ENGINE)
        .and_then(|raw| OcrEnginePreference::parse(&raw))
        .unwrap_or(OcrEnginePreference::Neural)
}

/// Toggle the configured OCR engine between Neural (`PP-OCRv6 Small`) and Windows (`WinRT`).
pub fn toggle_ocr_engine(settings: &impl Settings) -> OcrEnginePreference {
    let next = configured_ocr_engine(settings).toggle();
    let _ = settings.set(KEY_OCR_ENGINE, next.key());
    if next == OcrEnginePreference::Windows {
        ocr_worker::shutdown_warm_worker();
    }
    next
}

/// Display label shown in Settings for the active OCR engine and model download state.
pub fn ocr_engine_display(engine: OcrEnginePreference) -> String {
    match engine {
        OcrEnginePreference::Neural => {
            if ocr_worker::neural_models_ready() {
                "PP-OCRv6 (Ready)".to_string()
            } else {
                "PP-OCRv6 (Auto-DL)".to_string()
            }
        }
        OcrEnginePreference::Windows => "Windows (WinRT)".to_string(),
    }
}

/// Read the configured OCR formatting mode, defaulting to [`OcrFormatMode::Smart`].
pub fn configured_ocr_mode(settings: &impl Settings) -> OcrFormatMode {
    settings
        .get(KEY_OCR_MODE)
        .and_then(|raw| OcrFormatMode::parse(&raw))
        .unwrap_or(OcrFormatMode::Smart)
}

/// Read the configured OCR language tag, defaulting to `"auto"`.
pub fn configured_ocr_language(settings: &impl Settings) -> String {
    settings
        .get(KEY_OCR_LANGUAGE)
        .map(|raw| raw.trim().to_string())
        .filter(|tag| !tag.is_empty())
        .unwrap_or_else(|| "auto".to_string())
}

/// Resolve a human-readable display label for an OCR language setting value.
pub fn ocr_language_display(tag: &str, langs: &[OcrLanguage]) -> String {
    let trimmed = tag.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return "Auto (System)".to_string();
    }
    langs
        .iter()
        .find(|lang| lang.tag.eq_ignore_ascii_case(trimmed))
        .map(|lang| lang.display_name.clone())
        .unwrap_or_else(|| trimmed.to_string())
}

/// Read the configured default Color Picker copy format, defaulting to [`PickerColorFormat::Hex`].
pub fn configured_color_format(settings: &impl Settings) -> PickerColorFormat {
    settings
        .get(KEY_COLOR_PICKER_FORMAT)
        .and_then(|raw| PickerColorFormat::parse(&raw))
        .unwrap_or(PickerColorFormat::Hex)
}

/// Resolve whether HUD toasts should render in dark mode based on YAL's theme preset & appearance.
pub fn settings_prefers_dark(settings: &impl Settings) -> bool {
    let sys_dark = tc_platform_win::apps_use_dark_theme();
    if let Some(raw_preset) = settings.get(tc_ui::ThemePreset::SETTING_KEY) {
        let preset = tc_ui::ThemePreset::parse(&raw_preset);
        if preset != tc_ui::ThemePreset::Auto {
            return preset.is_dark(sys_dark);
        }
    }
    match settings
        .get(tc_palette::KEY_APPEARANCE)
        .as_deref()
        .map(str::trim)
    {
        Some(v) if v.eq_ignore_ascii_case("light") => false,
        Some(v) if v.eq_ignore_ascii_case("dark") => true,
        _ => sys_dark,
    }
}

/// Cycle the configured Windows OCR language across `"auto"` and all installed OCR packs.
pub fn cycle_ocr_language(settings: &impl Settings) -> Result<String, &'static str> {
    let langs = available_ocr_languages();
    if langs.is_empty() {
        let _ = open_windows_language_settings();
        return Err("No Windows OCR language packs installed — opening Language Settings");
    }

    let mut cycle: Vec<&str> = Vec::with_capacity(langs.len() + 1);
    cycle.push("auto");
    for lang in &langs {
        cycle.push(lang.tag.as_str());
    }

    let current = configured_ocr_language(settings);
    let next_idx = cycle
        .iter()
        .position(|tag| tag.eq_ignore_ascii_case(&current))
        .map(|idx| (idx + 1) % cycle.len())
        .unwrap_or(0);
    let next_tag = cycle.get(next_idx).copied().unwrap_or("auto");
    let _ = settings.set(KEY_OCR_LANGUAGE, next_tag);
    Ok(ocr_language_display(next_tag, &langs))
}

/// Toggle the configured OCR formatting mode between Smart and Raw and persist it.
pub fn toggle_ocr_mode(settings: &impl Settings) -> OcrFormatMode {
    let next = configured_ocr_mode(settings).toggle();
    let _ = settings.set(KEY_OCR_MODE, next.key());
    next
}

/// Advance the configured Color Picker copy format to the next notation and persist it.
pub fn cycle_color_format(settings: &impl Settings) -> PickerColorFormat {
    let next = configured_color_format(settings).next();
    let _ = settings.set(KEY_COLOR_PICKER_FORMAT, next.key());
    next
}

fn ocr_mode_to_overlay(mode: OcrFormatMode) -> OverlayOcrMode {
    match mode {
        OcrFormatMode::Smart => OverlayOcrMode::Smart,
        OcrFormatMode::Raw => OverlayOcrMode::Raw,
    }
}

fn overlay_to_ocr_mode(mode: OverlayOcrMode) -> OcrFormatMode {
    match mode {
        OverlayOcrMode::Smart => OcrFormatMode::Smart,
        OverlayOcrMode::Raw => OcrFormatMode::Raw,
    }
}

fn color_format_to_overlay(format: PickerColorFormat) -> OverlayColorFormat {
    match format {
        PickerColorFormat::Hex => OverlayColorFormat::Hex,
        PickerColorFormat::Rgb => OverlayColorFormat::Rgb,
        PickerColorFormat::Hsl => OverlayColorFormat::Hsl,
        PickerColorFormat::Oklch => OverlayColorFormat::Oklch,
    }
}

fn overlay_to_color_format(format: OverlayColorFormat) -> PickerColorFormat {
    match format {
        OverlayColorFormat::Hex => PickerColorFormat::Hex,
        OverlayColorFormat::Rgb => PickerColorFormat::Rgb,
        OverlayColorFormat::Hsl => PickerColorFormat::Hsl,
        OverlayColorFormat::Oklch => PickerColorFormat::Oklch,
    }
}

fn snapshot_to_overlay(snapshot: ScreenSnapshot) -> OverlaySnapshot {
    OverlaySnapshot {
        origin_x: snapshot.origin_x,
        origin_y: snapshot.origin_y,
        width: snapshot.width,
        height: snapshot.height,
        bgra: snapshot.bgra,
    }
}

fn overlay_to_snapshot(overlay: OverlaySnapshot) -> ScreenSnapshot {
    ScreenSnapshot {
        origin_x: overlay.origin_x,
        origin_y: overlay.origin_y,
        width: overlay.width,
        height: overlay.height,
        bgra: overlay.bgra,
    }
}

/// Execute OCR over a native tightly-packed RGBA capture using the user's configured
/// engine (`PP-OCRv6 Small` in ephemeral `--ocr-worker` by default, with automatic
/// fallback to built-in Windows WinRT OCR when offline or on worker failure).
fn run_ocr_pipeline(
    rgba: &[u8],
    width: u32,
    height: u32,
    settings: &WindowsSettings,
    dark: bool,
) -> Result<OcrRecognition, OcrError> {
    if configured_ocr_engine(settings) == OcrEnginePreference::Neural {
        let ready_paths = if ocr_worker::neural_models_ready() {
            Ok(ocr_worker::models_dir())
        } else {
            tc_ui::show_hud("Downloading PP-OCRv6 OCR models (30 MB)…", dark);
            ocr_worker::ensure_neural_models().map(|_| ocr_worker::models_dir())
        };

        match ready_paths {
            Ok(dir) => match ocr_worker::recognize_rgba_neural(&dir, rgba, width, height) {
                Ok(lines) => {
                    return Ok(OcrRecognition {
                        lines,
                        line_boxes: Vec::new(),
                        language_tag: "PP-OCRv6".to_string(),
                    });
                }
                Err(err) => {
                    eprintln!("yal: neural OCR worker fell back to Windows OCR: {err}");
                }
            },
            Err(err) => {
                eprintln!("yal: neural OCR download fell back to Windows OCR: {err}");
                tc_ui::show_hud("Using Windows OCR (model download unavailable)", dark);
            }
        }
    }

    let Some((prep_rgba, pw, ph)) = prepare_ocr_rgba(rgba, width, height) else {
        return Err(OcrError::EmptyImage);
    };
    let lang_tag = configured_ocr_language(settings);
    let lang_opt = if lang_tag.eq_ignore_ascii_case("auto") {
        None
    } else {
        Some(lang_tag.as_str())
    };
    recognize_rgba(&prep_rgba, pw, ph, lang_opt)
}

/// Run OCR with bounding boxes over a native tightly-packed RGBA crop (`PP-OCRv6 Small`
/// in `--ocr-worker` by default, falling back to WinRT `line_boxes` if offline/unavailable).
fn run_ocr_boxes_pipeline(
    rgba: &[u8],
    width: u32,
    height: u32,
    settings: &WindowsSettings,
    dark: bool,
) -> Result<Vec<tc_ocr::OcrLineBox>, OcrError> {
    if configured_ocr_engine(settings) == OcrEnginePreference::Neural {
        let ready_dir = if ocr_worker::neural_models_ready() {
            Ok(ocr_worker::models_dir())
        } else {
            tc_ui::show_hud("Downloading PP-OCRv6 OCR models (30 MB)…", dark);
            ocr_worker::ensure_neural_models().map(|_| ocr_worker::models_dir())
        };

        if let Ok(dir) = ready_dir {
            if let Ok(raw_boxes) =
                ocr_worker::recognize_rgba_neural_boxes(&dir, rgba, width, height)
            {
                return Ok(raw_boxes
                    .into_iter()
                    .map(|b| tc_ocr::OcrLineBox {
                        x0: b.x0,
                        y0: b.y0,
                        x1: b.x1,
                        y1: b.y1,
                        text: b.text,
                        score: b.score,
                    })
                    .collect());
            }
        }
    }

    // Fallback: WinRT OCR. Downscale 4K/ultrawide captures exceeding Windows OCR's
    // safe dimension ceiling (~2400px) and map bounding boxes cleanly back to crop pixels.
    const WINRT_SAFE_MAX_DIM: u32 = 2400;
    let (ocr_rgba, ow, oh, inv_scale) = if width > WINRT_SAFE_MAX_DIM || height > WINRT_SAFE_MAX_DIM
    {
        let ratio = (WINRT_SAFE_MAX_DIM as f32 / width as f32)
            .min(WINRT_SAFE_MAX_DIM as f32 / height as f32);
        let tw = ((width as f32 * ratio).floor() as u32).clamp(1, WINRT_SAFE_MAX_DIM);
        let th = ((height as f32 * ratio).floor() as u32).clamp(1, WINRT_SAFE_MAX_DIM);
        let scaled = downscale_rgba_nn(rgba, width, height, tw, th);
        (scaled, tw, th, width as f32 / tw as f32)
    } else {
        (rgba.to_vec(), width, height, 1.0f32)
    };
    let lang_tag = configured_ocr_language(settings);
    let lang_opt = if lang_tag.eq_ignore_ascii_case("auto") {
        None
    } else {
        Some(lang_tag.as_str())
    };
    let rec = recognize_rgba(&ocr_rgba, ow, oh, lang_opt)?;
    Ok(rec
        .line_boxes
        .into_iter()
        .map(|b| tc_ocr::OcrLineBox {
            x0: b.x0 * inv_scale,
            y0: b.y0 * inv_scale,
            x1: b.x1 * inv_scale,
            y1: b.y1 * inv_scale,
            text: b.text,
            score: 1.0,
        })
        .collect())
}

fn downscale_rgba_nn(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let mut out = vec![0u8; (dw as usize) * (dh as usize) * 4];
    for y in 0..dh {
        let sy =
            ((y as f32 + 0.5) * (sh as f32 / dh as f32) - 0.5).clamp(0.0, (sh - 1) as f32) as u32;
        for x in 0..dw {
            let sx = ((x as f32 + 0.5) * (sw as f32 / dw as f32) - 0.5).clamp(0.0, (sw - 1) as f32)
                as u32;
            let sidx = ((sy as usize) * (sw as usize) + (sx as usize)) * 4;
            let didx = ((y as usize) * (dw as usize) + (x as usize)) * 4;
            if let (Some(s), Some(d)) = (src.get(sidx..sidx + 4), out.get_mut(didx..didx + 4)) {
                d.copy_from_slice(s);
            }
        }
    }
    out
}

fn lens_target_langs() -> Vec<LensTargetLang> {
    translate::TARGET_LANGUAGES
        .iter()
        .map(|t| LensTargetLang {
            code: t.code.to_string(),
            label: t.label.to_string(),
        })
        .collect()
}

fn run_lens_session(
    overlay_snap: OverlaySnapshot,
    settings: &Arc<WindowsSettings>,
    prev_hwnd: Option<isize>,
    initial_selection: Option<(i32, i32, u32, u32)>,
) {
    let dark = settings_prefers_dark(settings.as_ref());
    let cur_target = translate::configured_target_language(settings.as_ref());
    let initial_target_index = translate::target_language_index(cur_target.code);
    let provider = translate::configured_provider(settings.as_ref());

    let config = LensOverlayConfig {
        target_languages: lens_target_langs(),
        initial_target_index,
        provider_label: provider.short_label().to_string(),
        initial_selection,
    };

    let snap_arc = Arc::new(overlay_snap);
    let worker_snap = Arc::clone(&snap_arc);
    let worker_settings = Arc::clone(settings);

    let worker_cb = Arc::new(move |req: LensRequest| -> LensTranslationOutcome {
        let cfg = TranslateConfig::from_settings(worker_settings.as_ref());
        let provider_label = cfg.provider.short_label().to_string();

        match req {
            LensRequest::CaptureAndTranslate {
                x,
                y,
                width,
                height,
                target_code,
            } => {
                let target = translate::set_target_language(worker_settings.as_ref(), &target_code);
                let local_x = x.saturating_sub(worker_snap.origin_x);
                let local_y = y.saturating_sub(worker_snap.origin_y);
                let Some((rgba, cw, ch)) =
                    crop_overlay_rgba(&worker_snap, local_x, local_y, width, height)
                else {
                    return LensTranslationOutcome {
                        target_code: target.code.to_string(),
                        target_label: target.label.to_string(),
                        provider_label,
                        blocks: Vec::new(),
                        error: Some("Selected region was empty".to_string()),
                    };
                };

                let ocr_lines =
                    match run_ocr_boxes_pipeline(&rgba, cw, ch, worker_settings.as_ref(), dark) {
                        Ok(lines) => lines,
                        Err(err) => {
                            return LensTranslationOutcome {
                                target_code: target.code.to_string(),
                                target_label: target.label.to_string(),
                                provider_label,
                                blocks: Vec::new(),
                                error: Some(format!("OCR failed: {err}")),
                            };
                        }
                    };

                let grouped = tc_ocr::group_lines_into_blocks(&ocr_lines);
                if grouped.is_empty() {
                    return LensTranslationOutcome {
                        target_code: target.code.to_string(),
                        target_label: target.label.to_string(),
                        provider_label,
                        blocks: Vec::new(),
                        error: None,
                    };
                }

                let originals: Vec<String> = grouped.iter().map(|b| b.text.clone()).collect();
                let (translated_list, err_opt) =
                    match translate::translate_blocks(&originals, target, &cfg) {
                        Ok(list) => (list, None),
                        Err(err) => (originals.clone(), Some(err)),
                    };

                let mut blocks = Vec::with_capacity(grouped.len());
                for (block, translated) in grouped.into_iter().zip(translated_list) {
                    let gx0 = local_x as f32 + block.x0;
                    let gy0 = local_y as f32 + block.y0;
                    let gx1 = local_x as f32 + block.x1;
                    let gy1 = local_y as f32 + block.y1;
                    let (bg_rgb, fg_rgb) = sample_block_colors(&worker_snap, gx0, gy0, gx1, gy1);
                    blocks.push(LensTranslatedBlock {
                        x0: gx0,
                        y0: gy0,
                        x1: gx1,
                        y1: gy1,
                        original: block.text,
                        translated,
                        line_count: block.line_count,
                        bg_rgb,
                        fg_rgb,
                    });
                }

                LensTranslationOutcome {
                    target_code: target.code.to_string(),
                    target_label: target.label.to_string(),
                    provider_label,
                    blocks,
                    error: err_opt,
                }
            }
            LensRequest::Retranslate {
                mut blocks,
                target_code,
            } => {
                let target = translate::set_target_language(worker_settings.as_ref(), &target_code);
                let originals: Vec<String> = blocks.iter().map(|b| b.original.clone()).collect();
                let err_opt = match translate::translate_blocks(&originals, target, &cfg) {
                    Ok(list) => {
                        for (blk, tr) in blocks.iter_mut().zip(list) {
                            blk.translated = tr;
                        }
                        None
                    }
                    Err(err) => Some(err),
                };
                LensTranslationOutcome {
                    target_code: target.code.to_string(),
                    target_label: target.label.to_string(),
                    provider_label,
                    blocks,
                    error: err_opt,
                }
            }
        }
    });

    let copy_cb = Arc::new(|text: &str| WindowsClipboard::new().write_text(text));

    match run_lens_overlay(&snap_arc, config, prev_hwnd, worker_cb, copy_cb) {
        Ok(LensOverlayResult::CopiedAll {
            block_count,
            target_label,
        }) => {
            let msg = if block_count == 1 {
                format!("Copied {target_label} translation")
            } else {
                format!("Copied {block_count} {target_label} blocks")
            };
            tc_ui::show_hud(msg, dark);
        }
        Ok(LensOverlayResult::Closed) => {}
        Err(err) => {
            tc_ui::show_hud(format!("Lens translate failed: {err}"), dark);
        }
    }
}

fn crop_overlay_rgba(
    snap: &OverlaySnapshot,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Option<(Vec<u8>, u32, u32)> {
    if width == 0 || height == 0 {
        return None;
    }
    let sx = x.clamp(0, snap.width as i32) as u32;
    let sy = y.clamp(0, snap.height as i32) as u32;
    let ex = x.saturating_add(width as i32).clamp(0, snap.width as i32) as u32;
    let ey = y.saturating_add(height as i32).clamp(0, snap.height as i32) as u32;
    if ex <= sx || ey <= sy {
        return None;
    }
    let cw = ex - sx;
    let ch = ey - sy;
    let mut out = Vec::with_capacity((cw as usize) * (ch as usize) * 4);
    for row in sy..ey {
        let row_start = ((row as usize) * (snap.width as usize) + (sx as usize)) * 4;
        let row_end = row_start + (cw as usize) * 4;
        let slice = snap.bgra.get(row_start..row_end)?;
        for px in slice.as_chunks::<4>().0 {
            out.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
    }
    Some((out, cw, ch))
}

/// Spawn the full-desktop Google Lens–style Screen Translate overlay off the UI thread.
pub fn launch_screen_translate(settings: Arc<WindowsSettings>, hide_delay_ms: u64) {
    let Some(guard) = CaptureOverlayGuard::try_acquire() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("yal-screen-translate".to_string())
        .spawn(move || {
            let _guard = guard;
            let dark = settings_prefers_dark(settings.as_ref());
            if hide_delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(hide_delay_ms));
            }
            let prev_hwnd = tc_platform_win::window_control::foreground_window();
            let snapshot = match ScreenSnapshot::capture_virtual_desktop() {
                Ok(snap) => snap,
                Err(err) => {
                    tc_ui::show_hud(format!("Screen capture failed: {err}"), dark);
                    return;
                }
            };
            run_lens_session(snapshot_to_overlay(snapshot), &settings, prev_hwnd, None);
        });
}

/// Open the in-place Lens translation overlay centered on a captured Clipboard History image.
pub fn run_clipboard_image_translate(png_bytes: Vec<u8>, settings: Arc<WindowsSettings>) {
    let Some(guard) = CaptureOverlayGuard::try_acquire() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("yal-clip-image-translate".to_string())
        .spawn(move || {
            let _guard = guard;
            let dark = settings_prefers_dark(settings.as_ref());
            let Some((img_w, img_h, img_rgba)) = decode_png_rgba(&png_bytes) else {
                tc_ui::show_hud("Unable to decode clipboard image", dark);
                return;
            };
            // Wait briefly for the palette window to finish hiding so the captured backdrop
            // and restored foreground HWND are never YAL itself.
            std::thread::sleep(Duration::from_millis(110));
            let prev_hwnd = tc_platform_win::window_control::foreground_window();
            let desktop = match ScreenSnapshot::capture_virtual_desktop() {
                Ok(snap) => snap,
                Err(err) => {
                    tc_ui::show_hud(format!("Screen capture failed: {err}"), dark);
                    return;
                }
            };
            let mut overlay = snapshot_to_overlay(desktop);
            // Darken backdrop so the centered clipboard image pops cleanly.
            for px in overlay.bgra.as_chunks_mut::<4>().0 {
                px[0] = (u16::from(px[0]) / 4) as u8;
                px[1] = (u16::from(px[1]) / 4) as u8;
                px[2] = (u16::from(px[2]) / 4) as u8;
            }
            // Composite strictly inside the active display (never straddling a multi-monitor bezel).
            let (mon_x, mon_y, mon_w, mon_h) = active_display_local_rect(&overlay);
            let top_pad = 96u32.min(mon_h / 4);
            let max_w = mon_w.saturating_sub(96).max(64);
            let max_h = mon_h.saturating_sub(top_pad + 48).max(64);
            let scale = if img_w > max_w || img_h > max_h {
                (max_w as f32 / img_w as f32).min(max_h as f32 / img_h as f32)
            } else {
                1.0
            };
            let dst_w = ((img_w as f32 * scale).round() as u32).clamp(1, max_w);
            let dst_h = ((img_h as f32 * scale).round() as u32).clamp(1, max_h);
            let dst_x = mon_x + (mon_w.saturating_sub(dst_w)) / 2;
            let avail_h = mon_h.saturating_sub(top_pad);
            let dst_y = mon_y + top_pad + (avail_h.saturating_sub(dst_h)) / 2;

            for y in 0..dst_h {
                let sy = ((y as f32 + 0.5) * (img_h as f32 / dst_h as f32) - 0.5)
                    .clamp(0.0, (img_h - 1) as f32) as u32;
                for x in 0..dst_w {
                    let sx = ((x as f32 + 0.5) * (img_w as f32 / dst_w as f32) - 0.5)
                        .clamp(0.0, (img_w - 1) as f32) as u32;
                    let sidx = ((sy as usize) * (img_w as usize) + (sx as usize)) * 4;
                    let didx = (((dst_y + y) as usize) * (overlay.width as usize)
                        + (dst_x + x) as usize)
                        * 4;
                    if let (Some(src), Some(dst)) = (
                        img_rgba.get(sidx..sidx + 4),
                        overlay.bgra.get_mut(didx..didx + 4),
                    ) {
                        dst[0] = src[2];
                        dst[1] = src[1];
                        dst[2] = src[0];
                        dst[3] = 255;
                    }
                }
            }
            run_lens_session(
                overlay,
                &settings,
                prev_hwnd,
                Some((dst_x as i32, dst_y as i32, dst_w, dst_h)),
            );
        });
}

fn active_display_local_rect(overlay: &OverlaySnapshot) -> (u32, u32, u32, u32) {
    let displays = tc_platform_win::screens();
    let chosen = displays
        .iter()
        .find(|d| {
            d.frame.x <= 0.0
                && d.frame.x + d.frame.width > 0.0
                && d.frame.y <= 0.0
                && d.frame.y + d.frame.height > 0.0
        })
        .or_else(|| displays.first());
    if let Some(d) = chosen {
        let lx = (d.frame.x.round() as i32)
            .saturating_sub(overlay.origin_x)
            .clamp(0, overlay.width.saturating_sub(1) as i32) as u32;
        let ly = (d.frame.y.round() as i32)
            .saturating_sub(overlay.origin_y)
            .clamp(0, overlay.height.saturating_sub(1) as i32) as u32;
        let lw = (d.frame.width.round() as u32).clamp(1, overlay.width.saturating_sub(lx).max(1));
        let lh = (d.frame.height.round() as u32).clamp(1, overlay.height.saturating_sub(ly).max(1));
        return (lx, ly, lw, lh);
    }
    (0, 0, overlay.width, overlay.height)
}

/// Spawn the Screen OCR capture overlay and recognition pipeline off the UI thread.
pub fn launch_screen_ocr(
    handle: PaletteHandle,
    settings: Arc<WindowsSettings>,
    bridge: Arc<ToolsBridge>,
    hide_delay_ms: u64,
) {
    let Some(guard) = CaptureOverlayGuard::try_acquire() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("yal-screen-ocr".to_string())
        .spawn(move || {
            let _guard = guard;
            let dark = settings_prefers_dark(settings.as_ref());
            if hide_delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(hide_delay_ms));
            }
            let prev_hwnd = tc_platform_win::window_control::foreground_window();
            let snapshot = match ScreenSnapshot::capture_virtual_desktop() {
                Ok(snap) => snap,
                Err(err) => {
                    tc_ui::show_hud(format!("Screen capture failed: {err}"), dark);
                    return;
                }
            };
            let initial_mode = ocr_mode_to_overlay(configured_ocr_mode(settings.as_ref()));
            let language_label = match configured_ocr_engine(settings.as_ref()) {
                OcrEnginePreference::Neural => "PP-OCRv6".to_string(),
                OcrEnginePreference::Windows => {
                    let lang_tag = configured_ocr_language(settings.as_ref());
                    ocr_language_display(&lang_tag, &[])
                }
            };
            let overlay_snap = snapshot_to_overlay(snapshot);

            match tc_ui::run_capture_overlay(
                &overlay_snap,
                CaptureMode::Ocr {
                    initial_mode,
                    language_label,
                },
                prev_hwnd,
            ) {
                Ok(CaptureResult::OcrRegion {
                    x,
                    y,
                    width,
                    height,
                    mode,
                    open_preview,
                }) => {
                    let snapshot = overlay_to_snapshot(overlay_snap);
                    let Some((rgba, cw, ch)) = snapshot.crop_rgba(x, y, width, height) else {
                        tc_ui::show_hud("Selected region was empty", dark);
                        return;
                    };

                    // Fast pure-Rust QR pass first (works offline with zero OCR language packs).
                    let qr_codes = decode_qr_codes_rgba(&rgba, cw, ch);
                    if !qr_codes.is_empty() {
                        let joined = qr_codes.join("\n");
                        if open_preview {
                            let state = OcrPreviewState::from_texts(
                                joined.clone(),
                                joined,
                                OcrFormatMode::Raw,
                                "QR Code".to_string(),
                            );
                            bridge.set_pending_ocr_preview(state);
                            tc_ui::post_command(handle, COMMAND_OPEN_OCR_PREVIEW);
                        } else {
                            match WindowsClipboard::new().write_text(&joined) {
                                Ok(()) => {
                                    tc_ui::show_hud(format_qr_hud_preview(&qr_codes), dark);
                                }
                                Err(err) => {
                                    tc_ui::show_hud(format!("Clipboard copy failed: {err}"), dark);
                                }
                            }
                        }
                        return;
                    }

                    match run_ocr_pipeline(&rgba, cw, ch, settings.as_ref(), dark) {
                        Err(OcrError::NoLanguagePacks) => {
                            tc_ui::show_hud(
                                "No Windows OCR language pack — opening Language Settings",
                                dark,
                            );
                            let _ = open_windows_language_settings();
                        }
                        Err(err) => {
                            tc_ui::show_hud(format!("OCR failed: {err}"), dark);
                        }
                        Ok(rec) => {
                            let smart_text = format_ocr_lines(&rec.lines, OcrFormatMode::Smart);
                            let raw_text = format_ocr_lines(&rec.lines, OcrFormatMode::Raw);
                            let active_mode = overlay_to_ocr_mode(mode);
                            let state = OcrPreviewState::from_texts(
                                smart_text,
                                raw_text,
                                active_mode,
                                rec.language_tag,
                            );
                            if state.text.trim().is_empty() {
                                tc_ui::show_hud("No text or QR code detected", dark);
                                return;
                            }
                            if open_preview {
                                bridge.set_pending_ocr_preview(state);
                                tc_ui::post_command(handle, COMMAND_OPEN_OCR_PREVIEW);
                            } else {
                                match WindowsClipboard::new().write_text(&state.text) {
                                    Ok(()) => {
                                        let msg = if state.line_count > 1 {
                                            format!(
                                                "Copied {} lines ({})",
                                                state.line_count,
                                                state.mode.label()
                                            )
                                        } else {
                                            format!(
                                                "Copied {} chars ({})",
                                                state.char_count,
                                                state.mode.label()
                                            )
                                        };
                                        tc_ui::show_hud(msg, dark);
                                    }
                                    Err(err) => {
                                        tc_ui::show_hud(
                                            format!("Clipboard copy failed: {err}"),
                                            dark,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(CaptureResult::Cancelled | CaptureResult::ColorPicked { .. }) => {}
                Err(err) => {
                    tc_ui::show_hud(format!("OCR overlay failed: {err}"), dark);
                }
            }
        });
}

/// Spawn the full-desktop Color Picker loupe overlay off the UI thread.
pub fn launch_color_picker(
    handle: PaletteHandle,
    features: Arc<FeatureStores>,
    settings: Arc<WindowsSettings>,
    bridge: Arc<ToolsBridge>,
    hide_delay_ms: u64,
) {
    let Some(guard) = CaptureOverlayGuard::try_acquire() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("yal-color-picker".to_string())
        .spawn(move || {
            let _guard = guard;
            let dark = settings_prefers_dark(settings.as_ref());
            if hide_delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(hide_delay_ms));
            }
            let prev_hwnd = tc_platform_win::window_control::foreground_window();
            let snapshot = match ScreenSnapshot::capture_virtual_desktop() {
                Ok(snap) => snap,
                Err(err) => {
                    tc_ui::show_hud(format!("Screen capture failed: {err}"), dark);
                    return;
                }
            };
            let initial_format =
                color_format_to_overlay(configured_color_format(settings.as_ref()));
            let overlay_snap = snapshot_to_overlay(snapshot);

            match tc_ui::run_capture_overlay(
                &overlay_snap,
                CaptureMode::ColorPicker { initial_format },
                prev_hwnd,
            ) {
                Ok(CaptureResult::ColorPicked {
                    rgb: [r, g, b],
                    format,
                    open_inspector,
                }) => {
                    let entry = features.record_picked_color(r, g, b);
                    let picker_format = overlay_to_color_format(format);
                    let formatted = picker_format.format(color_from_rgb(r, g, b));
                    let copy_res = WindowsClipboard::new().write_text(&formatted);
                    if open_inspector {
                        bridge.set_pending_color_hex(entry.hex);
                        tc_ui::post_command(handle, COMMAND_OPEN_COLOR_INSPECTOR);
                    } else if let Err(err) = copy_res {
                        tc_ui::show_hud(format!("Clipboard copy failed: {err}"), dark);
                    } else {
                        tc_ui::show_hud(format!("Copied {formatted}"), dark);
                    }
                }
                Ok(CaptureResult::Cancelled | CaptureResult::OcrRegion { .. }) => {}
                Err(err) => {
                    tc_ui::show_hud(format!("Color picker failed: {err}"), dark);
                }
            }
        });
}

/// Run Windows OCR on a clipboard image PNG blob on a background worker thread.
pub fn run_clipboard_image_ocr(png_bytes: Vec<u8>, settings: Arc<WindowsSettings>) {
    let _ = std::thread::Builder::new()
        .name("yal-clip-image-ocr".to_string())
        .spawn(move || {
            let dark = settings_prefers_dark(settings.as_ref());
            let Some((width, height, rgba)) = decode_png_rgba(&png_bytes) else {
                tc_ui::show_hud("Unable to decode clipboard image", dark);
                return;
            };
            let qr_codes = decode_qr_codes_rgba(&rgba, width, height);
            if !qr_codes.is_empty() {
                let joined = qr_codes.join("\n");
                match WindowsClipboard::new().write_text(&joined) {
                    Ok(()) => {
                        tc_ui::show_hud(format_qr_hud_preview(&qr_codes), dark);
                    }
                    Err(err) => {
                        tc_ui::show_hud(format!("Clipboard copy failed: {err}"), dark);
                    }
                }
                return;
            }
            match run_ocr_pipeline(&rgba, width, height, settings.as_ref(), dark) {
                Err(OcrError::NoLanguagePacks) => {
                    tc_ui::show_hud(
                        "No Windows OCR language pack — opening Language Settings",
                        dark,
                    );
                    let _ = open_windows_language_settings();
                }
                Err(err) => {
                    tc_ui::show_hud(format!("OCR failed: {err}"), dark);
                }
                Ok(rec) => {
                    let mode = configured_ocr_mode(settings.as_ref());
                    let text = format_ocr_lines(&rec.lines, mode);
                    if text.trim().is_empty() {
                        tc_ui::show_hud("No text or QR code detected in image", dark);
                        return;
                    }
                    match WindowsClipboard::new().write_text(&text) {
                        Ok(()) => {
                            tc_ui::show_hud(
                                format!("Copied {} chars from image", text.chars().count()),
                                dark,
                            );
                        }
                        Err(err) => {
                            tc_ui::show_hud(format!("Clipboard copy failed: {err}"), dark);
                        }
                    }
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tc_platform::fakes::FakeSettings;

    #[test]
    fn ocr_preview_state_toggle_mode_updates_text_and_counts() {
        let mut state = OcrPreviewState::from_texts(
            "Hello world from OCR.".to_string(),
            "Hello world\nfrom OCR.".to_string(),
            OcrFormatMode::Smart,
            "en-US".to_string(),
        );
        assert_eq!(state.mode, OcrFormatMode::Smart);
        assert_eq!(state.text, "Hello world from OCR.");
        assert_eq!(state.line_count, 1);
        assert_eq!(state.char_count, 21);

        state.toggle_mode();
        assert_eq!(state.mode, OcrFormatMode::Raw);
        assert_eq!(state.text, "Hello world\nfrom OCR.");
        assert_eq!(state.line_count, 2);
        assert_eq!(state.char_count, 21);

        state.toggle_mode();
        assert_eq!(state.mode, OcrFormatMode::Smart);
        assert_eq!(state.text, "Hello world from OCR.");
        assert_eq!(state.line_count, 1);
    }

    #[test]
    fn tools_bridge_sets_and_takes_pending_payloads_once() {
        let bridge = ToolsBridge::new();
        assert!(bridge.take_pending_ocr_preview().is_none());
        assert!(bridge.take_pending_color_hex().is_none());

        let preview = OcrPreviewState::from_texts(
            "Smart".to_string(),
            "Raw".to_string(),
            OcrFormatMode::Smart,
            "en-US".to_string(),
        );
        bridge.set_pending_ocr_preview(preview.clone());
        assert_eq!(bridge.take_pending_ocr_preview(), Some(preview));
        assert!(bridge.take_pending_ocr_preview().is_none());

        bridge.set_pending_color_hex("#3B82F6".to_string());
        assert_eq!(bridge.take_pending_color_hex().as_deref(), Some("#3B82F6"));
        assert!(bridge.take_pending_color_hex().is_none());
    }

    #[test]
    fn configured_and_toggled_ocr_engine_persists_in_settings() {
        let settings = FakeSettings::new();
        assert_eq!(
            configured_ocr_engine(&settings),
            OcrEnginePreference::Neural
        );

        let next = toggle_ocr_engine(&settings);
        assert_eq!(next, OcrEnginePreference::Windows);
        assert_eq!(
            configured_ocr_engine(&settings),
            OcrEnginePreference::Windows
        );
        assert_eq!(settings.get(KEY_OCR_ENGINE).as_deref(), Some("windows"));

        let back = toggle_ocr_engine(&settings);
        assert_eq!(back, OcrEnginePreference::Neural);
        assert_eq!(
            configured_ocr_engine(&settings),
            OcrEnginePreference::Neural
        );
        assert_eq!(settings.get(KEY_OCR_ENGINE).as_deref(), Some("neural"));
    }

    #[test]
    fn configured_and_toggled_ocr_mode_persists_in_settings() {
        let settings = FakeSettings::new();
        assert_eq!(configured_ocr_mode(&settings), OcrFormatMode::Smart);

        let next = toggle_ocr_mode(&settings);
        assert_eq!(next, OcrFormatMode::Raw);
        assert_eq!(configured_ocr_mode(&settings), OcrFormatMode::Raw);
        assert_eq!(settings.get(KEY_OCR_MODE).as_deref(), Some("raw"));

        let back = toggle_ocr_mode(&settings);
        assert_eq!(back, OcrFormatMode::Smart);
        assert_eq!(configured_ocr_mode(&settings), OcrFormatMode::Smart);
    }

    #[test]
    fn configured_and_cycled_color_format_persists_in_settings() {
        let settings = FakeSettings::new();
        assert_eq!(configured_color_format(&settings), PickerColorFormat::Hex);

        assert_eq!(cycle_color_format(&settings), PickerColorFormat::Rgb);
        assert_eq!(
            settings.get(KEY_COLOR_PICKER_FORMAT).as_deref(),
            Some("rgb")
        );
        assert_eq!(cycle_color_format(&settings), PickerColorFormat::Hsl);
        assert_eq!(cycle_color_format(&settings), PickerColorFormat::Oklch);
        assert_eq!(cycle_color_format(&settings), PickerColorFormat::Hex);
    }

    #[test]
    fn ocr_language_display_resolves_auto_known_and_fallback_tags() {
        let langs = vec![
            OcrLanguage {
                tag: "en-US".to_string(),
                display_name: "English (United States)".to_string(),
            },
            OcrLanguage {
                tag: "ja".to_string(),
                display_name: "Japanese".to_string(),
            },
        ];
        assert_eq!(ocr_language_display("auto", &langs), "Auto (System)");
        assert_eq!(ocr_language_display("", &langs), "Auto (System)");
        assert_eq!(ocr_language_display("AUTO", &langs), "Auto (System)");
        assert_eq!(
            ocr_language_display("en-us", &langs),
            "English (United States)"
        );
        assert_eq!(ocr_language_display("ja", &langs), "Japanese");
        assert_eq!(ocr_language_display("fr-FR", &langs), "fr-FR");
    }
}
