//! Full-desktop Google Lens–style in-place Direct2D translation overlay (`YalLensOverlay`).
//!
//! Operates in three zero-flicker phases on a single 1:1 physical-pixel topmost Direct2D window:
//! 1. **Selecting:** Frozen desktop screenshot where the user drags any region or presses
//!    `Enter`/`F` (or clicks the Full Monitor pill) to translate the active monitor.
//! 2. **Translating:** Highlights the selected region with a subtle animated pulse while an
//!    off-thread worker runs OCR + batched translation (`Esc` cancels immediately).
//! 3. **Translated:** Masks each detected paragraph block with its sampled background color,
//!    auto-fits DirectWrite translated text in high-contrast ink (gently expanding tight pills),
//!    and supports holding `Space` to reveal the original pixels, clicking any block to copy it,
//!    `C` to copy all, `O` to copy original OCR text, `Tab` to switch target language without
//!    re-running OCR, `R` to select a new region, and `Esc` to dismiss.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::{
    Common::D2D1_COLOR_F, ID2D1Bitmap, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_DRAW_TEXT_OPTIONS_CLIP,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout, DWRITE_FONT_STRETCH,
    DWRITE_FONT_STRETCH_CONDENSED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STRETCH_SEMI_CONDENSED,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_LINE_SPACING_METHOD_PROPORTIONAL, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, VIRTUAL_KEY, VK_C, VK_ESCAPE, VK_F, VK_O, VK_R, VK_RETURN,
    VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, IsWindow, KillTimer,
    LoadCursorW, PostMessageW, SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos,
    SystemParametersInfoW, GWLP_USERDATA, IDC_ARROW, IDC_CROSS, IDC_HAND,
    SPI_GETCLIENTAREAANIMATION, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY,
    WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NCCREATE, WM_NULL, WM_PAINT, WM_RBUTTONDOWN, WM_SETCURSOR, WM_SYSKEYDOWN, WM_TIMER,
    WNDCLASS_STYLES, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows_numerics::{Matrix3x2, Vector2};

use crate::capture_overlay::OverlaySnapshot;
use crate::d2d_shared::{
    apply_ellipsis_trimming, create_text_format as d2d_create_format, d2d_rect, d2d_rounded,
    end_draw_ok, measure_layout, resolve_font_family, rgba_f, DipRect, FONT_FAMILY,
};
use crate::lens_inpaint::{
    compute_obstacle_clearance, inpaint_text_regions_bgra, split_translation_across_lines,
    BackgroundRegime, ClearanceBounds, LensFontWeight, LensLineRect, LensTextAlignment,
};
use crate::theme::Color;
use crate::win32_host::{
    active_overlay_monitor_bounds, catch_wnd_proc, create_overlay_target_and_bitmap,
    extract_nccreate_userdata, initial_overlay_cursor, normalize_selection_rect,
    paint_dim_outside_selection, register_window_class, restore_previous_foreground,
    run_modal_overlay_loop, sample_snapshot_rgb, set_dpi_aware, unpack_lparam_xy,
    upload_overlay_bgra_bitmap, validate_overlay_snapshot, MonitorBounds, SelectionRect,
};

type RectF = DipRect;

const WM_APP_LENS_RESULT: u32 = 0x8051;
const TIMER_PULSE: usize = 1;
const TIMER_STATUS_CLEAR: usize = 2;
const TIMER_REVEAL: usize = 3;
const REVEAL_DURATION_MS: f32 = 180.0;
const MIN_SELECTION_PX: u32 = 8;
const MONITOR_MARGIN_PX: f32 = 14.0;
const MIN_FIT_FONT_PX: f32 = 10.0;
const MAX_FIT_FONT_PX: f32 = 56.0;

/// Target language option displayed in the Lens overlay toolbar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LensTargetLang {
    pub code: String,
    pub label: String,
}

/// One paragraph block rendered in place on the Lens overlay.
#[derive(Debug, Clone, PartialEq)]
pub struct LensTranslatedBlock {
    /// Physical pixel bounds relative to the frozen snapshot's `(0, 0)` origin.
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub lines: Vec<LensLineRect>,
    pub original: String,
    pub translated: String,
    pub line_count: usize,
    pub bg_rgb: [u8; 3],
    pub fg_rgb: [u8; 3],
    pub alignment: LensTextAlignment,
    pub font_weight: LensFontWeight,
    pub bg_regime: BackgroundRegime,
    pub angle_deg: f32,
}

/// Request dispatched to the background worker callback when capturing or changing target language.
#[derive(Debug, Clone)]
pub enum LensRequest {
    /// Run OCR on physical screen rectangle `(x, y, width, height)` and translate to `target_code`.
    CaptureAndTranslate {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        target_code: String,
    },
    /// Re-translate already-OCR'd blocks into a newly selected `target_code` without re-OCRing.
    Retranslate {
        blocks: Vec<LensTranslatedBlock>,
        target_code: String,
    },
}

/// Result returned by the background translation worker callback.
#[derive(Debug, Clone)]
pub struct LensTranslationOutcome {
    pub target_code: String,
    pub target_label: String,
    pub provider_label: String,
    pub blocks: Vec<LensTranslatedBlock>,
    pub error: Option<String>,
}

/// Final outcome returned when [`run_lens_overlay`] closes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LensOverlayResult {
    CopiedAll {
        block_count: usize,
        target_label: String,
    },
    Closed,
}

/// Configuration passed into [`run_lens_overlay`].
#[derive(Debug, Clone)]
pub struct LensOverlayConfig {
    pub target_languages: Vec<LensTargetLang>,
    pub initial_target_index: usize,
    pub provider_label: String,
    pub initial_selection: Option<(i32, i32, u32, u32)>,
}

struct FittedLineRun {
    rect: RectF,
    layout: IDWriteTextLayout,
    text_x: f32,
    text_y: f32,
    scale_x: f32,
    font_size: f32,
    angle_deg: f32,
    center_x: f32,
    center_y: f32,
}

struct FittedBlock {
    block: LensTranslatedBlock,
    paint_rect: RectF,
    runs: Vec<FittedLineRun>,
    truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolbarHit {
    FullMonitor,
    TargetLang,
    CopyAll,
    NewRegion,
    Close,
}

enum LensPhase {
    Selecting {
        drag_start: Option<(i32, i32)>,
        drag_current: (i32, i32),
    },
    Translating {
        selection: SelectionRect,
        started_at: Instant,
        request_id: u64,
    },
    Translated {
        selection: SelectionRect,
        blocks: Vec<FittedBlock>,
        hovered: Option<usize>,
        peeking_original: bool,
        revealed_at: Instant,
        animate_reveal: bool,
        error: Option<String>,
        provider_label: String,
    },
}

struct LensGraphics {
    target: ID2D1HwndRenderTarget,
    bitmap: ID2D1Bitmap,
    inpainted_bitmap: Option<ID2D1Bitmap>,
    dwrite: IDWriteFactory,
    ui_format: IDWriteTextFormat,
    ui_bold_format: IDWriteTextFormat,
    tooltip_format: IDWriteTextFormat,
    brush: ID2D1SolidColorBrush,
}

impl LensGraphics {
    fn new(hwnd: HWND, snapshot: &OverlaySnapshot) -> Result<Self, String> {
        let (_, dwrite, target, bitmap, brush) = create_overlay_target_and_bitmap(hwnd, snapshot)?;
        let ui_format = create_text_format(
            &dwrite,
            13.5,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            false,
        )?;
        let ui_bold_format = create_text_format(
            &dwrite,
            13.5,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            false,
        )?;
        let tooltip_format = create_text_format(
            &dwrite,
            14.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            true,
        )?;

        Ok(Self {
            target,
            bitmap,
            inpainted_bitmap: None,
            dwrite,
            ui_format,
            ui_bold_format,
            tooltip_format,
            brush,
        })
    }

    fn brush(&self, color: D2D1_COLOR_F) -> &ID2D1SolidColorBrush {
        unsafe {
            self.brush.SetColor(&color);
        }
        &self.brush
    }
}

type WorkerCallback = Arc<dyn Fn(LensRequest) -> LensTranslationOutcome + Send + Sync + 'static>;
type CopyCallback = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync + 'static>;

struct LensOverlayState {
    snapshot: *const OverlaySnapshot,
    hwnd: HWND,
    previous_foreground: Option<isize>,
    cursor: (i32, i32),
    target_languages: Vec<LensTargetLang>,
    target_index: usize,
    provider_label: String,
    phase: LensPhase,
    next_request_id: u64,
    pending_outcomes: Arc<Mutex<VecDeque<(u64, LensTranslationOutcome)>>>,
    live_hwnd: Arc<Mutex<Option<isize>>>,
    worker_cb: WorkerCallback,
    copy_cb: CopyCallback,
    status_flash: Option<String>,
    toolbar_buttons: Vec<(RectF, ToolbarHit, String)>,
    hovered_button: Option<ToolbarHit>,
    graphics: Option<LensGraphics>,
    result: Option<LensOverlayResult>,
    finished: bool,
    tearing_down: bool,
}

impl LensOverlayState {
    unsafe fn snapshot(&self) -> &OverlaySnapshot {
        &*self.snapshot
    }

    fn active_target(&self) -> &LensTargetLang {
        &self.target_languages[self.target_index % self.target_languages.len().max(1)]
    }
}

/// Sample the median perimeter background RGB and a WCAG-checked (>= 7:1 contrast) foreground
/// text RGB for a detected block `(x0, y0)..(x1, y1)` on `snapshot`.
pub fn sample_block_colors(
    snapshot: &OverlaySnapshot,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
) -> ([u8; 3], [u8; 3]) {
    let (Ok(w), Ok(h)) = (
        i32::try_from(snapshot.width),
        i32::try_from(snapshot.height),
    ) else {
        return ([24, 24, 28], [248, 250, 252]);
    };
    if w <= 0 || h <= 0 {
        return ([24, 24, 28], [248, 250, 252]);
    }

    let x0_i = if x0.is_nan() { 0 } else { x0.floor() as i32 };
    let y0_i = if y0.is_nan() { 0 } else { y0.floor() as i32 };
    let x1_i = if x1.is_nan() { 0 } else { x1.ceil() as i32 };
    let y1_i = if y1.is_nan() { 0 } else { y1.ceil() as i32 };

    let left = x0_i.saturating_sub(2).clamp(0, w - 1);
    let top = y0_i.saturating_sub(2).clamp(0, h - 1);
    let right = x1_i.saturating_add(2).clamp(left, w - 1);
    let bottom = y1_i.saturating_add(2).clamp(top, h - 1);

    let (mut rs, mut gs, mut bs) = (Vec::new(), Vec::new(), Vec::new());
    let step_x = ((right - left) / 40).max(1);
    let step_y = ((bottom - top) / 24).max(1);
    let mut sample_push = |px: i32, py: i32| {
        if let Some([r, g, b]) = sample_snapshot_rgb(snapshot, px, py) {
            rs.push(r);
            gs.push(g);
            bs.push(b);
        }
    };

    let mut x = left;
    while x <= right {
        sample_push(x, top);
        sample_push(x, bottom);
        let Some(next) = x.checked_add(step_x) else {
            break;
        };
        x = next;
    }
    let mut y = top.saturating_add(step_y);
    while y < bottom {
        sample_push(left, y);
        sample_push(right, y);
        let Some(next) = y.checked_add(step_y) else {
            break;
        };
        y = next;
    }

    let bg = [median_u8(&mut rs), median_u8(&mut gs), median_u8(&mut bs)];

    let in_l = x0_i.clamp(0, w - 1);
    let in_t = y0_i.clamp(0, h - 1);
    let in_r = x1_i.clamp(in_l, w - 1);
    let in_b = y1_i.clamp(in_t, h - 1);
    let ix_step = ((in_r - in_l) / 24).max(1);
    let iy_step = ((in_b - in_t) / 14).max(1);

    let mut best_fg: Option<[u8; 3]> = None;
    let mut best_ratio = 0.0f64;
    let mut iy = in_t;
    while iy <= in_b {
        let mut ix = in_l;
        while ix <= in_r {
            if let Some(rgb) = sample_snapshot_rgb(snapshot, ix, iy) {
                let ratio = wcag_contrast_ratio(bg, rgb);
                if ratio > best_ratio {
                    best_ratio = ratio;
                    best_fg = Some(rgb);
                }
            }
            let Some(next) = ix.checked_add(ix_step) else {
                break;
            };
            ix = next;
        }
        let Some(next) = iy.checked_add(iy_step) else {
            break;
        };
        iy = next;
    }

    let fg = match best_fg {
        Some(rgb) if best_ratio >= 7.0 => rgb,
        _ => {
            let dark_ink = [20u8, 20, 24];
            let light_ink = [248u8, 250, 252];
            if wcag_contrast_ratio(bg, dark_ink) >= wcag_contrast_ratio(bg, light_ink) {
                dark_ink
            } else {
                light_ink
            }
        }
    };

    (bg, fg)
}

/// Run the modal full-desktop Google Lens translation overlay on the calling thread.
pub fn run_lens_overlay(
    snapshot: &OverlaySnapshot,
    config: LensOverlayConfig,
    previous_foreground: Option<isize>,
    worker_cb: WorkerCallback,
    copy_cb: CopyCallback,
) -> Result<LensOverlayResult, String> {
    validate_snapshot(snapshot)?;

    let target_languages = if config.target_languages.is_empty() {
        vec![LensTargetLang {
            code: "en".to_string(),
            label: "English".to_string(),
        }]
    } else {
        config.target_languages
    };
    let target_index = config.initial_target_index % target_languages.len();

    unsafe { set_dpi_aware() };
    let instance = unsafe {
        register_window_class(
            w!("YalLensOverlay"),
            lens_wnd_proc,
            WNDCLASS_STYLES::default(),
            IDC_CROSS,
        )?
    };
    let initial_cursor = initial_overlay_cursor(snapshot);

    let state_ptr = Box::into_raw(Box::new(LensOverlayState {
        snapshot: snapshot as *const OverlaySnapshot,
        hwnd: HWND(std::ptr::null_mut()),
        previous_foreground,
        cursor: initial_cursor,
        target_languages,
        target_index,
        provider_label: config.provider_label,
        phase: LensPhase::Selecting {
            drag_start: None,
            drag_current: initial_cursor,
        },
        next_request_id: 1,
        pending_outcomes: Arc::new(Mutex::new(VecDeque::new())),
        live_hwnd: Arc::new(Mutex::new(None)),
        worker_cb,
        copy_cb,
        status_flash: None,
        toolbar_buttons: Vec::new(),
        hovered_button: None,
        graphics: None,
        result: None,
        finished: false,
        tearing_down: false,
    }));

    let (width_i32, height_i32) = (snapshot.width as i32, snapshot.height as i32);
    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("YalLensOverlay"),
            PCWSTR::null(),
            WS_POPUP | WS_VISIBLE,
            snapshot.origin_x,
            snapshot.origin_y,
            width_i32,
            height_i32,
            None,
            None,
            Some(instance),
            Some(state_ptr as *mut c_void),
        )
    } {
        Ok(hwnd) => hwnd,
        Err(err) => {
            unsafe {
                drop(Box::from_raw(state_ptr));
            }
            return Err(format!("failed to create lens overlay window: {err}"));
        }
    };

    unsafe {
        (*state_ptr).hwnd = hwnd;
        *(*state_ptr)
            .live_hwnd
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(hwnd.0 as isize);
    }

    match LensGraphics::new(hwnd, snapshot) {
        Ok(graphics) => unsafe {
            (*state_ptr).graphics = Some(graphics);
            if let Some(raw_sel) = config.initial_selection {
                if let Some(rect) = normalize_initial_selection(raw_sel, snapshot) {
                    start_capture_translate(state_ptr, rect);
                }
            }
            let needs_inval = paint_lens_overlay(&mut *state_ptr);
            if needs_inval && IsWindow(Some(hwnd)).as_bool() {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        },
        Err(err) => {
            unsafe {
                finish_lens_overlay(state_ptr, LensOverlayResult::Closed);
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(hwnd);
                }
                drop(Box::from_raw(state_ptr));
                crate::d2d_shared::release_thread_d2d_factories();
            }
            return Err(err);
        }
    }

    unsafe {
        run_modal_overlay_loop(hwnd, snapshot, std::ptr::addr_of!((*state_ptr).finished));

        if !(*state_ptr).finished {
            finish_lens_overlay(state_ptr, LensOverlayResult::Closed);
        }
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        let mut state = Box::from_raw(state_ptr);
        let result = state.result.take().unwrap_or(LensOverlayResult::Closed);
        drop(state);
        crate::d2d_shared::release_thread_d2d_factories();
        Ok(result)
    }
}

unsafe fn begin_translate_request(
    state_ptr: *mut LensOverlayState,
    selection: SelectionRect,
    make_req: impl FnOnce(&str) -> LensRequest,
    thread_name: &str,
) {
    let (
        hwnd,
        request_id,
        target_code,
        target_label,
        provider_label,
        req,
        worker_cb,
        pending,
        live_hwnd,
    ) = {
        let state = &mut *state_ptr;
        let request_id = state.next_request_id;
        state.next_request_id = state.next_request_id.wrapping_add(1).max(1);
        let target_code = state.active_target().code.clone();
        let target_label = state.active_target().label.clone();
        let provider_label = state.provider_label.clone();
        let req = make_req(&target_code);

        state.phase = LensPhase::Translating {
            selection,
            started_at: Instant::now(),
            request_id,
        };
        (
            state.hwnd,
            request_id,
            target_code,
            target_label,
            provider_label,
            req,
            Arc::clone(&state.worker_cb),
            Arc::clone(&state.pending_outcomes),
            Arc::clone(&state.live_hwnd),
        )
    };
    let _ = KillTimer(Some(hwnd), TIMER_REVEAL);
    let _ = SetTimer(Some(hwnd), TIMER_PULSE, 40, None);

    let _ = std::thread::Builder::new()
        .name(thread_name.to_string())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker_cb(req)))
                .unwrap_or_else(|_| LensTranslationOutcome {
                    target_code,
                    target_label,
                    provider_label,
                    blocks: Vec::new(),
                    error: Some("internal translation worker error".to_string()),
                });
            pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back((request_id, outcome));
            let hwnd_guard = live_hwnd.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(raw) = *hwnd_guard {
                let target_hwnd = HWND(raw as *mut c_void);
                if IsWindow(Some(target_hwnd)).as_bool() {
                    let _ =
                        PostMessageW(Some(target_hwnd), WM_APP_LENS_RESULT, WPARAM(0), LPARAM(0));
                }
            }
        });
    let _ = InvalidateRect(Some(hwnd), None, false);
}

unsafe fn start_capture_translate(state_ptr: *mut LensOverlayState, selection: SelectionRect) {
    let (abs_x, abs_y) = {
        let state = &mut *state_ptr;
        if let Some(gfx) = state.graphics.as_mut() {
            gfx.inpainted_bitmap = None;
        }
        let snap = state.snapshot();
        (
            snap.origin_x.saturating_add(selection.x),
            snap.origin_y.saturating_add(selection.y),
        )
    };
    begin_translate_request(
        state_ptr,
        selection,
        |code| LensRequest::CaptureAndTranslate {
            x: abs_x,
            y: abs_y,
            width: selection.width,
            height: selection.height,
            target_code: code.to_string(),
        },
        "yal-lens-translate",
    );
}

unsafe fn start_retranslate(state_ptr: *mut LensOverlayState) {
    let (selection, cached_blocks) = match &(*state_ptr).phase {
        LensPhase::Translated {
            selection, blocks, ..
        } if !blocks.is_empty() => (
            *selection,
            blocks.iter().map(|fb| fb.block.clone()).collect::<Vec<_>>(),
        ),
        _ => return,
    };
    begin_translate_request(
        state_ptr,
        selection,
        move |code| LensRequest::Retranslate {
            blocks: cached_blocks,
            target_code: code.to_string(),
        },
        "yal-lens-retranslate",
    );
}

fn normalize_for_noop_compare(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_ws = false;
    for ch in text.trim().chars() {
        let mapped = match ch {
            '\u{2018}' | '\u{2019}' | '\u{02BC}' => '\'',
            '\u{201C}' | '\u{201D}' => '"',
            c if c.is_whitespace() => ' ',
            c => c,
        };
        if mapped == ' ' {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            for lc in mapped.to_lowercase() {
                out.push(lc);
            }
            prev_ws = false;
        }
    }
    out
}

fn is_noop_translation(original: &str, translated: &str) -> bool {
    let tr = translated.trim();
    if tr.is_empty() {
        return true;
    }
    let orig = original.trim();
    if orig.is_empty() {
        return false;
    }
    normalize_for_noop_compare(orig) == normalize_for_noop_compare(tr)
}

fn collect_block_erase_rects(blocks: &[LensTranslatedBlock]) -> Vec<LensLineRect> {
    let mut out = Vec::new();
    for block in blocks {
        if is_noop_translation(&block.original, &block.translated) {
            continue;
        }
        if block.lines.is_empty() {
            out.push(LensLineRect {
                x0: block.x0,
                y0: block.y0,
                x1: block.x1,
                y1: block.y1,
            });
        } else {
            out.extend_from_slice(&block.lines);
        }
    }
    out
}

fn collect_fitted_erase_rects(blocks: &[FittedBlock]) -> Vec<LensLineRect> {
    let mut out = Vec::new();
    for fb in blocks {
        if fb.runs.is_empty() || is_noop_translation(&fb.block.original, &fb.block.translated) {
            continue;
        }
        if fb.block.lines.is_empty() {
            out.push(LensLineRect {
                x0: fb.block.x0,
                y0: fb.block.y0,
                x1: fb.block.x1,
                y1: fb.block.y1,
            });
        } else {
            out.extend_from_slice(&fb.block.lines);
        }
    }
    out
}

fn reveal_animations_enabled() -> bool {
    let mut enabled = BOOL(1);
    // SAFETY: `SPI_GETCLIENTAREAANIMATION` writes a `BOOL` into `enabled`.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut enabled as *mut BOOL as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    if ok {
        enabled.as_bool()
    } else {
        true
    }
}

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let c = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let inv = 1.0 - c;
    1.0 - inv * inv * inv
}

unsafe fn handle_worker_result(state_ptr: *mut LensOverlayState) {
    let (hwnd, matched) = {
        let state = &mut *state_ptr;
        let expected = match state.phase {
            LensPhase::Translating {
                selection,
                request_id,
                ..
            } => Some((selection, request_id)),
            _ => None,
        };
        let mut matched: Option<(SelectionRect, LensTranslationOutcome)> = None;
        {
            let mut queue = state
                .pending_outcomes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            while let Some((req_id, outcome)) = queue.pop_front() {
                if let Some((sel, want_id)) = expected {
                    if req_id == want_id {
                        matched = Some((sel, outcome));
                    }
                }
            }
        }
        (state.hwnd, matched)
    };
    let Some((selection, outcome)) = matched else {
        return;
    };

    let _ = KillTimer(Some(hwnd), TIMER_PULSE);
    let _ = KillTimer(Some(hwnd), TIMER_REVEAL);
    if !IsWindow(Some(hwnd)).as_bool() {
        return;
    }
    let cur_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut LensOverlayState;
    if cur_ptr.is_null() {
        return;
    }

    let animate_reveal = reveal_animations_enabled();
    let (need_status_timer, start_reveal_timer) = {
        let state = &mut *cur_ptr;
        let snap = &*state.snapshot;
        let mon = active_overlay_monitor_bounds(
            snap,
            (
                selection.x.saturating_add((selection.width / 2) as i32),
                selection.y.saturating_add((selection.height / 2) as i32),
            ),
        )
        .to_rect_f();

        let erase_rects = collect_block_erase_rects(&outcome.blocks);
        let fitted = if let Some(gfx) = state.graphics.as_mut() {
            if erase_rects.is_empty() {
                gfx.inpainted_bitmap = None;
            } else {
                let inpainted_bgra = inpaint_text_regions_bgra(snap, &erase_rects);
                gfx.inpainted_bitmap = upload_overlay_bgra_bitmap(
                    &gfx.target,
                    snap.width,
                    snap.height,
                    &inpainted_bgra,
                )
                .ok();
                drop(inpainted_bgra);
            }
            fit_all_blocks(&gfx.dwrite, outcome.blocks, snap, mon)
        } else {
            outcome
                .blocks
                .into_iter()
                .map(|block| {
                    let paint_rect = sanitize_block_rect(&block);
                    FittedBlock {
                        block,
                        paint_rect,
                        runs: Vec::new(),
                        truncated: false,
                    }
                })
                .collect()
        };

        state.provider_label = outcome.provider_label;
        if let Some(idx) = state
            .target_languages
            .iter()
            .position(|t| t.code.eq_ignore_ascii_case(&outcome.target_code))
        {
            state.target_index = idx;
        }

        let need_status = fitted.is_empty() && outcome.error.is_none();
        if need_status {
            state.status_flash =
                Some("No text detected in region — press R to try again".to_string());
        }
        let start_reveal = animate_reveal && !fitted.is_empty();

        state.phase = LensPhase::Translated {
            selection,
            blocks: fitted,
            hovered: None,
            peeking_original: false,
            revealed_at: Instant::now(),
            animate_reveal: start_reveal,
            error: outcome.error,
            provider_label: state.provider_label.clone(),
        };
        (need_status, start_reveal)
    };

    if need_status_timer {
        let _ = SetTimer(Some(hwnd), TIMER_STATUS_CLEAR, 1600, None);
    }
    if start_reveal_timer {
        let _ = SetTimer(Some(hwnd), TIMER_REVEAL, 16, None);
    }
    let _ = InvalidateRect(Some(hwnd), None, false);
}

unsafe fn flash_status(state_ptr: *mut LensOverlayState, msg: impl Into<String>) {
    let hwnd = {
        let state = &mut *state_ptr;
        state.status_flash = Some(msg.into());
        state.hwnd
    };
    let _ = SetTimer(Some(hwnd), TIMER_STATUS_CLEAR, 1600, None);
    let _ = InvalidateRect(Some(hwnd), None, false);
}

unsafe fn trigger_full_monitor(state_ptr: *mut LensOverlayState) {
    let sel = {
        let state = &*state_ptr;
        let mon = active_overlay_monitor_bounds(state.snapshot(), state.cursor);
        SelectionRect {
            x: mon.left,
            y: mon.top,
            width: (mon.right - mon.left).max(1) as u32,
            height: (mon.bottom - mon.top).max(1) as u32,
        }
    };
    start_capture_translate(state_ptr, sel);
}

unsafe fn finish_lens_overlay(state_ptr: *mut LensOverlayState, result: LensOverlayResult) {
    let (hwnd, previous_foreground) = {
        let state = &mut *state_ptr;
        if state.finished {
            return;
        }
        state.tearing_down = true;
        state.finished = true;
        state.result = Some(result);
        if let Some(gfx) = state.graphics.as_mut() {
            gfx.inpainted_bitmap = None;
        }
        *state.live_hwnd.lock().unwrap_or_else(|e| e.into_inner()) = None;
        (state.hwnd, state.previous_foreground)
    };
    let _ = KillTimer(Some(hwnd), TIMER_PULSE);
    let _ = KillTimer(Some(hwnd), TIMER_STATUS_CLEAR);
    let _ = KillTimer(Some(hwnd), TIMER_REVEAL);
    let _ = ReleaseCapture();
    if IsWindow(Some(hwnd)).as_bool() {
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    }
    restore_previous_foreground(hwnd, previous_foreground);
}

unsafe extern "system" fn lens_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    catch_wnd_proc(hwnd, message, wparam, lparam, || {
        lens_wnd_proc_inner(hwnd, message, wparam, lparam)
    })
}

unsafe fn lens_wnd_proc_inner(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        return extract_nccreate_userdata(hwnd, message, wparam, lparam);
    }

    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut LensOverlayState;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }

    match message {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let needs_inval = paint_lens_overlay(&mut *state_ptr);
            let _ = EndPaint(hwnd, &ps);
            if needs_inval && IsWindow(Some(hwnd)).as_bool() {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let cursor_id = {
                let state = &*state_ptr;
                if state.hovered_button.is_some() {
                    IDC_HAND
                } else {
                    match &state.phase {
                        LensPhase::Selecting { .. } => IDC_CROSS,
                        LensPhase::Translating { .. } => IDC_ARROW,
                        LensPhase::Translated { hovered, .. } => {
                            if hovered.is_some() {
                                IDC_HAND
                            } else {
                                IDC_ARROW
                            }
                        }
                    }
                }
            };
            if let Ok(cur) = LoadCursorW(None, cursor_id) {
                SetCursor(Some(cur));
            }
            LRESULT(1)
        }
        WM_APP_LENS_RESULT => {
            handle_worker_result(state_ptr);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_PULSE {
                let _ = InvalidateRect(Some(hwnd), None, false);
            } else if wparam.0 == TIMER_STATUS_CLEAR {
                {
                    (*state_ptr).status_flash = None;
                }
                let _ = KillTimer(Some(hwnd), TIMER_STATUS_CLEAR);
                let _ = InvalidateRect(Some(hwnd), None, false);
            } else if wparam.0 == TIMER_REVEAL {
                let done = {
                    let state = &mut *state_ptr;
                    match &mut state.phase {
                        LensPhase::Translated {
                            revealed_at,
                            animate_reveal,
                            ..
                        } => {
                            if !*animate_reveal
                                || revealed_at.elapsed().as_secs_f32() * 1000.0
                                    >= REVEAL_DURATION_MS
                            {
                                *animate_reveal = false;
                                true
                            } else {
                                false
                            }
                        }
                        _ => true,
                    }
                };
                if done {
                    let _ = KillTimer(Some(hwnd), TIMER_REVEAL);
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = unpack_lparam_xy(lparam);
            let dirty = {
                let state = &mut *state_ptr;
                state.cursor = (x, y);
                let prev_btn = state.hovered_button;
                state.hovered_button = hit_test_toolbar(&state.toolbar_buttons, x as f32, y as f32);
                let mut dirty = state.hovered_button != prev_btn;

                match &mut state.phase {
                    LensPhase::Selecting {
                        drag_start,
                        drag_current,
                    } => {
                        *drag_current = (x, y);
                        if drag_start.is_some() {
                            dirty = true;
                        }
                    }
                    LensPhase::Translated {
                        blocks,
                        hovered,
                        peeking_original,
                        ..
                    } => {
                        let next_hover = if *peeking_original || state.hovered_button.is_some() {
                            None
                        } else {
                            hit_test_block(blocks, x as f32, y as f32)
                        };
                        if next_hover != *hovered {
                            *hovered = next_hover;
                            dirty = true;
                        }
                    }
                    LensPhase::Translating { .. } => {}
                }
                dirty
            };
            if dirty {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = unpack_lparam_xy(lparam);
            let toolbar_hit = {
                let state = &mut *state_ptr;
                state.cursor = (x, y);
                hit_test_toolbar(&state.toolbar_buttons, x as f32, y as f32)
            };
            if let Some(btn) = toolbar_hit {
                handle_toolbar_click(state_ptr, btn);
                return LRESULT(0);
            }

            enum DownAction {
                StartDrag,
                CopyBlock(CopyCallback, String),
                None,
            }
            let action = {
                let state = &mut *state_ptr;
                match &mut state.phase {
                    LensPhase::Selecting {
                        drag_start,
                        drag_current,
                    } => {
                        *drag_start = Some((x, y));
                        *drag_current = (x, y);
                        DownAction::StartDrag
                    }
                    LensPhase::Translated {
                        blocks,
                        peeking_original,
                        ..
                    } => {
                        if !*peeking_original {
                            if let Some(idx) = hit_test_block(blocks, x as f32, y as f32) {
                                let text = if blocks[idx].block.translated.trim().is_empty() {
                                    blocks[idx].block.original.clone()
                                } else {
                                    blocks[idx].block.translated.clone()
                                };
                                DownAction::CopyBlock(Arc::clone(&state.copy_cb), text)
                            } else {
                                DownAction::None
                            }
                        } else {
                            DownAction::None
                        }
                    }
                    LensPhase::Translating { .. } => DownAction::None,
                }
            };
            match action {
                DownAction::StartDrag => {
                    SetCapture(hwnd);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                DownAction::CopyBlock(cb, text) => {
                    run_copy_and_flash(hwnd, &cb, &text, "Copied block to clipboard");
                }
                DownAction::None => {}
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = unpack_lparam_xy(lparam);
            let (had_drag, maybe_sel) = {
                let state = &mut *state_ptr;
                state.cursor = (x, y);
                let snap = &*state.snapshot;
                match &mut state.phase {
                    LensPhase::Selecting {
                        drag_start,
                        drag_current,
                    } => {
                        *drag_current = (x, y);
                        let sel = drag_start.take().and_then(|s| {
                            let rect = normalize_selection(s, (x, y), snap);
                            (rect.width >= MIN_SELECTION_PX && rect.height >= MIN_SELECTION_PX)
                                .then_some(rect)
                        });
                        (true, sel)
                    }
                    _ => (false, None),
                }
            };
            if had_drag {
                let _ = ReleaseCapture();
            }
            if let Some(sel) = maybe_sel {
                start_capture_translate(state_ptr, sel);
            } else {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN | WM_CLOSE => {
            finish_lens_overlay(state_ptr, LensOverlayResult::Closed);
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let had_drag = {
                let state = &mut *state_ptr;
                if let LensPhase::Selecting { drag_start, .. } = &mut state.phase {
                    drag_start.take().is_some()
                } else {
                    false
                }
            };
            if had_drag {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = VIRTUAL_KEY(wparam.0 as u16);
            match vk {
                VK_ESCAPE => finish_lens_overlay(state_ptr, LensOverlayResult::Closed),
                VK_TAB => handle_toolbar_click(state_ptr, ToolbarHit::TargetLang),
                VK_RETURN | VK_F => {
                    if matches!((*state_ptr).phase, LensPhase::Selecting { .. }) {
                        trigger_full_monitor(state_ptr);
                    }
                }
                VK_SPACE => {
                    let changed = {
                        let state = &mut *state_ptr;
                        if let LensPhase::Translated {
                            peeking_original, ..
                        } = &mut state.phase
                        {
                            if !*peeking_original {
                                *peeking_original = true;
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    };
                    if changed {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                VK_C => copy_all_and_close(state_ptr),
                VK_O => {
                    let copy_job = {
                        let state = &*state_ptr;
                        if let LensPhase::Translated { blocks, .. } = &state.phase {
                            let joined: String = blocks
                                .iter()
                                .map(|b| b.block.original.as_str())
                                .filter(|s| !s.trim().is_empty())
                                .collect::<Vec<_>>()
                                .join("\n\n");
                            (!joined.is_empty()).then(|| (Arc::clone(&state.copy_cb), joined))
                        } else {
                            None
                        }
                    };
                    if let Some((cb, joined)) = copy_job {
                        run_copy_and_flash(hwnd, &cb, &joined, "Copied original OCR text");
                    }
                }
                VK_R => {
                    if !matches!((*state_ptr).phase, LensPhase::Selecting { .. }) {
                        handle_toolbar_click(state_ptr, ToolbarHit::NewRegion);
                    }
                }
                _ if message == WM_SYSKEYDOWN => {
                    return DefWindowProcW(hwnd, message, wparam, lparam);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_KEYUP | WM_KILLFOCUS => {
            if message == WM_KILLFOCUS || VIRTUAL_KEY(wparam.0 as u16) == VK_SPACE {
                let changed = {
                    let state = &mut *state_ptr;
                    if let LensPhase::Translated {
                        peeking_original, ..
                    } = &mut state.phase
                    {
                        if *peeking_original {
                            *peeking_original = false;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if changed {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if !(*state_ptr).tearing_down {
                finish_lens_overlay(state_ptr, LensOverlayResult::Closed);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

unsafe fn run_copy_and_flash(hwnd: HWND, cb: &CopyCallback, text: &str, ok_msg: &str) {
    let copy_res = cb(text);
    if IsWindow(Some(hwnd)).as_bool() {
        let cur_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut LensOverlayState;
        if !cur_ptr.is_null() {
            match copy_res {
                Ok(()) => flash_status(cur_ptr, ok_msg),
                Err(err) => flash_status(cur_ptr, format!("Copy failed: {err}")),
            }
        }
    }
}

unsafe fn handle_toolbar_click(state_ptr: *mut LensOverlayState, btn: ToolbarHit) {
    match btn {
        ToolbarHit::FullMonitor => trigger_full_monitor(state_ptr),
        ToolbarHit::TargetLang => {
            let (hwnd, should_retranslate) = {
                let state = &mut *state_ptr;
                if !state.target_languages.is_empty() {
                    state.target_index = (state.target_index + 1) % state.target_languages.len();
                }
                (
                    state.hwnd,
                    matches!(state.phase, LensPhase::Translated { .. }),
                )
            };
            if should_retranslate {
                start_retranslate(state_ptr);
            } else {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        ToolbarHit::CopyAll => copy_all_and_close(state_ptr),
        ToolbarHit::NewRegion => {
            let hwnd = {
                let state = &mut *state_ptr;
                if let Some(gfx) = state.graphics.as_mut() {
                    gfx.inpainted_bitmap = None;
                }
                state.phase = LensPhase::Selecting {
                    drag_start: None,
                    drag_current: state.cursor,
                };
                state.hwnd
            };
            let _ = KillTimer(Some(hwnd), TIMER_PULSE);
            let _ = KillTimer(Some(hwnd), TIMER_REVEAL);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        ToolbarHit::Close => finish_lens_overlay(state_ptr, LensOverlayResult::Closed),
    }
}

unsafe fn copy_all_and_close(state_ptr: *mut LensOverlayState) {
    let copy_job = {
        let state = &*state_ptr;
        let LensPhase::Translated { blocks, .. } = &state.phase else {
            return;
        };
        let joined: String = blocks
            .iter()
            .map(|b| {
                if b.block.translated.trim().is_empty() {
                    b.block.original.as_str()
                } else {
                    b.block.translated.as_str()
                }
            })
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        if joined.is_empty() {
            None
        } else {
            Some((
                state.hwnd,
                blocks.len(),
                state.active_target().label.clone(),
                Arc::clone(&state.copy_cb),
                joined,
            ))
        }
    };
    let Some((hwnd, count, target_label, cb, joined)) = copy_job else {
        flash_status(state_ptr, "Nothing to copy");
        return;
    };
    let copy_res = cb(&joined);
    if !IsWindow(Some(hwnd)).as_bool() {
        return;
    }
    let cur_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut LensOverlayState;
    if cur_ptr.is_null() {
        return;
    }
    match copy_res {
        Ok(()) => finish_lens_overlay(
            cur_ptr,
            LensOverlayResult::CopiedAll {
                block_count: count,
                target_label,
            },
        ),
        Err(err) => flash_status(cur_ptr, format!("Copy failed: {err}")),
    }
}

fn paint_lens_overlay(state: &mut LensOverlayState) -> bool {
    let snap = unsafe { &*state.snapshot };
    let monitor = match &state.phase {
        LensPhase::Translating { selection, .. } | LensPhase::Translated { selection, .. } => {
            active_overlay_monitor_bounds(
                snap,
                (
                    selection.x.saturating_add((selection.width / 2) as i32),
                    selection.y.saturating_add((selection.height / 2) as i32),
                ),
            )
        }
        LensPhase::Selecting { .. } => active_overlay_monitor_bounds(snap, state.cursor),
    };

    let target_label = state.active_target().label.clone();
    let status_flash = state.status_flash.clone();
    let hovered_btn = state.hovered_button;

    let Some(gfx) = state.graphics.as_ref() else {
        return false;
    };
    let full = d2d_rect(0.0, 0.0, snap.width as f32, snap.height as f32);

    unsafe {
        gfx.target.BeginDraw();
        gfx.target.SetTransform(&Matrix3x2::identity());
        gfx.target
            .SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    }

    let (fw, fh) = (snap.width as f32, snap.height as f32);
    let new_buttons = match &state.phase {
        LensPhase::Selecting {
            drag_start,
            drag_current,
        } => {
            unsafe {
                gfx.target.DrawBitmap(
                    &gfx.bitmap,
                    Some(&full),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    None,
                );
            }
            let sel = drag_start.map(|s| normalize_selection(s, *drag_current, snap));
            paint_dim_outside_selection(
                &gfx.target,
                &gfx.brush,
                fw,
                fh,
                sel,
                rgba_f(8, 10, 16, 0.34),
            );
            if let Some(r) = sel {
                if r.width >= 2 && r.height >= 2 {
                    paint_selection_frame(gfx, r, rgba_f(94, 158, 255, 1.0), 2.0);
                }
            }
            paint_toolbar(
                gfx,
                monitor,
                hovered_btn,
                &format!("Lens Translate  ·  Target: {target_label}"),
                &[
                    (ToolbarHit::FullMonitor, "Full Monitor (F)".to_string()),
                    (
                        ToolbarHit::TargetLang,
                        format!("Lang: {target_label} (Tab)"),
                    ),
                    (ToolbarHit::Close, "Esc".to_string()),
                ],
                status_flash.as_deref(),
            )
        }
        LensPhase::Translating {
            selection,
            started_at,
            ..
        } => {
            unsafe {
                gfx.target.DrawBitmap(
                    &gfx.bitmap,
                    Some(&full),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    None,
                );
            }
            paint_dim_outside_selection(
                &gfx.target,
                &gfx.brush,
                fw,
                fh,
                Some(*selection),
                rgba_f(8, 10, 16, 0.42),
            );
            let phase = (started_at.elapsed().as_secs_f32() * 4.5).sin() * 0.5 + 0.5;
            paint_selection_frame(
                gfx,
                *selection,
                rgba_f(94, 158, 255, 0.55 + 0.45 * phase),
                2.0,
            );
            paint_center_status_pill(
                gfx,
                *selection,
                monitor,
                &format!("Translating to {target_label}…"),
            );
            paint_toolbar(
                gfx,
                monitor,
                hovered_btn,
                &format!("Translating to {target_label}…"),
                &[(ToolbarHit::Close, "Cancel (Esc)".to_string())],
                None,
            )
        }
        LensPhase::Translated {
            selection,
            blocks,
            hovered,
            peeking_original,
            revealed_at,
            animate_reveal,
            error,
            provider_label,
        } => {
            let reveal_alpha = if *peeking_original {
                0.0
            } else if !*animate_reveal {
                1.0
            } else {
                let t = (revealed_at.elapsed().as_secs_f32() * 1000.0 / REVEAL_DURATION_MS)
                    .clamp(0.0, 1.0);
                ease_out_cubic(t)
            };
            let has_inpainted = gfx.inpainted_bitmap.is_some();
            unsafe {
                if reveal_alpha < 1.0 || !has_inpainted {
                    gfx.target.DrawBitmap(
                        &gfx.bitmap,
                        Some(&full),
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                        None,
                    );
                }
                if reveal_alpha > 0.0 {
                    if let Some(ref inpainted) = gfx.inpainted_bitmap {
                        gfx.target.DrawBitmap(
                            inpainted,
                            Some(&full),
                            reveal_alpha,
                            D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                            None,
                        );
                    }
                }
            }
            paint_dim_outside_selection(
                &gfx.target,
                &gfx.brush,
                fw,
                fh,
                Some(*selection),
                rgba_f(8, 10, 16, 0.28),
            );
            paint_selection_frame(gfx, *selection, rgba_f(94, 158, 255, 0.42), 1.5);

            if reveal_alpha > 0.0 {
                for (idx, fb) in blocks.iter().enumerate() {
                    paint_translated_block(
                        gfx,
                        fb,
                        *hovered == Some(idx),
                        reveal_alpha,
                        has_inpainted,
                    );
                }
                if let Some(hov_idx) = *hovered {
                    if let Some(fb) = blocks.get(hov_idx) {
                        if fb.truncated
                            || (!fb.block.original.trim().is_empty()
                                && fb.block.original != fb.block.translated)
                        {
                            paint_hover_tooltip(gfx, fb, monitor);
                        }
                    }
                }
            }

            let title = if *peeking_original {
                "Showing Original (release Space)".to_string()
            } else {
                format!(
                    "Lens · {} block{} → {} ({})",
                    blocks.len(),
                    if blocks.len() == 1 { "" } else { "s" },
                    target_label,
                    provider_label
                )
            };
            let btns = paint_toolbar(
                gfx,
                monitor,
                hovered_btn,
                &title,
                &[
                    (
                        ToolbarHit::TargetLang,
                        format!("Target: {target_label} (Tab)"),
                    ),
                    (ToolbarHit::CopyAll, "Copy All (C)".to_string()),
                    (ToolbarHit::NewRegion, "New (R)".to_string()),
                    (ToolbarHit::Close, "Esc".to_string()),
                ],
                status_flash
                    .as_deref()
                    .or(Some("Click block to copy · Hold Space: Original · O: OCR")),
            );
            if let Some(err_msg) = error.as_deref() {
                let hint = if blocks.is_empty() {
                    "Press R for new region · Esc to close"
                } else {
                    "Press O for OCR text · R for new region · Esc to close"
                };
                paint_error_banner(
                    gfx,
                    monitor,
                    &format!("Translation failed: {err_msg}  ·  {hint}"),
                );
            }
            btns
        }
    };

    state.toolbar_buttons = new_buttons;
    if !end_draw_ok(&gfx.target) {
        if let Ok(mut fresh) = LensGraphics::new(state.hwnd, snap) {
            if let LensPhase::Translated { blocks, .. } = &state.phase {
                let erase_rects = collect_fitted_erase_rects(blocks);
                if !erase_rects.is_empty() {
                    let inpainted_bgra = inpaint_text_regions_bgra(snap, &erase_rects);
                    fresh.inpainted_bitmap = upload_overlay_bgra_bitmap(
                        &fresh.target,
                        snap.width,
                        snap.height,
                        &inpainted_bgra,
                    )
                    .ok();
                    drop(inpainted_bgra);
                }
            }
            state.graphics = Some(fresh);
            return true;
        }
    }
    false
}

fn paint_selection_frame(gfx: &LensGraphics, r: SelectionRect, color: D2D1_COLOR_F, stroke_w: f32) {
    let w_i32 = i32::try_from(r.width).unwrap_or(i32::MAX);
    let h_i32 = i32::try_from(r.height).unwrap_or(i32::MAX);
    let rect = d2d_rect(
        r.x as f32 + 0.5,
        r.y as f32 + 0.5,
        r.x.saturating_add(w_i32) as f32 - 0.5,
        r.y.saturating_add(h_i32) as f32 - 0.5,
    );
    unsafe {
        gfx.target
            .DrawRectangle(&rect, gfx.brush(color), stroke_w, None);
    }
}

fn compose_run_transform(scale_x: f32, angle_deg: f32, pivot_x: f32, pivot_y: f32) -> Matrix3x2 {
    if !pivot_x.is_finite() || !pivot_y.is_finite() {
        return Matrix3x2::identity();
    }
    let sx = if scale_x.is_finite() && scale_x > 0.0 {
        scale_x.clamp(0.5, 1.0)
    } else {
        1.0
    };
    let rad = if angle_deg.is_finite() && angle_deg.abs() >= 1.2 {
        angle_deg.clamp(-45.0, 45.0).to_radians()
    } else {
        0.0
    };
    let (s, c) = rad.sin_cos();
    let m11 = sx * c;
    let m12 = sx * s;
    let m21 = -s;
    let m22 = c;
    let m31 = pivot_x - pivot_x * m11 + pivot_y * s;
    let m32 = pivot_y - pivot_x * m12 - pivot_y * c;
    if m11.is_finite()
        && m12.is_finite()
        && m21.is_finite()
        && m22.is_finite()
        && m31.is_finite()
        && m32.is_finite()
    {
        Matrix3x2 {
            M11: m11,
            M12: m12,
            M21: m21,
            M22: m22,
            M31: m31,
            M32: m32,
        }
    } else {
        Matrix3x2::identity()
    }
}

fn paint_translated_block(
    gfx: &LensGraphics,
    fb: &FittedBlock,
    hovered: bool,
    reveal_alpha: f32,
    has_inpainted: bool,
) {
    let [br, bg, bb] = fb.block.bg_rgb;
    let [fr, fg, fb_ch] = fb.block.fg_rgb;
    let alpha = if reveal_alpha.is_finite() {
        reveal_alpha.clamp(0.0, 1.0)
    } else {
        1.0
    };

    unsafe {
        if !has_inpainted && !fb.runs.is_empty() {
            let rr = fb.paint_rect.to_rounded(3.0);
            gfx.target
                .FillRoundedRectangle(&rr, gfx.brush(rgba_f(br, bg, bb, 0.97 * alpha)));
        }

        if hovered {
            let rr = fb.paint_rect.to_rounded(4.0);
            gfx.target
                .FillRoundedRectangle(&rr, gfx.brush(rgba_f(94, 158, 255, 0.14 * alpha)));
            gfx.target.DrawRoundedRectangle(
                &rr,
                gfx.brush(rgba_f(94, 158, 255, 0.78 * alpha)),
                1.5,
                None,
            );
        }

        let is_complex = fb.block.bg_regime == BackgroundRegime::Complex;
        for run in &fb.runs {
            let needs_xform = run.scale_x < 0.999 || run.angle_deg.abs() >= 1.2;
            if needs_xform {
                let xform =
                    compose_run_transform(run.scale_x, run.angle_deg, run.center_x, run.center_y);
                gfx.target.SetTransform(&xform);
            }

            if is_complex {
                let d = (run.font_size * 0.045).clamp(0.8, 1.6);
                let halo = rgba_f(br, bg, bb, 0.85 * alpha);
                for (ox, oy) in [(-d, -d), (d, -d), (-d, d), (d, d)] {
                    gfx.target.DrawTextLayout(
                        Vector2 {
                            X: run.text_x + ox,
                            Y: run.text_y + oy,
                        },
                        &run.layout,
                        gfx.brush(halo),
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
            }

            gfx.target.DrawTextLayout(
                Vector2 {
                    X: run.text_x,
                    Y: run.text_y,
                },
                &run.layout,
                gfx.brush(rgba_f(fr, fg, fb_ch, alpha)),
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );

            if needs_xform {
                gfx.target.SetTransform(&Matrix3x2::identity());
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_lens_pill(
    gfx: &LensGraphics,
    rect: RectF,
    radius: f32,
    bg: D2D1_COLOR_F,
    border: D2D1_COLOR_F,
    border_w: f32,
    layout: &IDWriteTextLayout,
    text_pos: (f32, f32),
    fg: D2D1_COLOR_F,
) {
    let rr = rect.to_rounded(radius);
    unsafe {
        gfx.target.FillRoundedRectangle(&rr, gfx.brush(bg));
        gfx.target
            .DrawRoundedRectangle(&rr, gfx.brush(border), border_w, None);
        gfx.target.DrawTextLayout(
            Vector2 {
                X: text_pos.0,
                Y: text_pos.1,
            },
            layout,
            gfx.brush(fg),
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
        );
    }
}

fn paint_hover_tooltip(gfx: &LensGraphics, fb: &FittedBlock, monitor: MonitorBounds) {
    let text = if fb.block.translated.trim().is_empty() {
        fb.block.original.clone()
    } else if fb.block.original.trim().is_empty() || fb.block.original == fb.block.translated {
        fb.block.translated.clone()
    } else {
        format!("{}\n{}", fb.block.translated, fb.block.original)
    };
    let max_w = ((monitor.right - monitor.left) as f32 * 0.42).clamp(240.0, 520.0);
    let Ok(layout) =
        create_text_layout(&gfx.dwrite, &gfx.tooltip_format, &text, max_w - 24.0, 260.0)
    else {
        return;
    };
    let (tw, th) = measure_layout(&layout);
    let (box_w, box_h) = ((tw + 24.0).min(max_w), (th + 18.0).min(280.0));

    let mon_l = monitor.left as f32 + MONITOR_MARGIN_PX;
    let mon_r = monitor.right as f32 - MONITOR_MARGIN_PX;
    let mon_t = monitor.top as f32 + 76.0;
    let mon_b = monitor.bottom as f32 - MONITOR_MARGIN_PX;

    let left = fb.paint_rect.left.clamp(mon_l, (mon_r - box_w).max(mon_l));
    let top = if fb.paint_rect.bottom + 8.0 + box_h <= mon_b {
        fb.paint_rect.bottom + 8.0
    } else {
        (fb.paint_rect.top - 8.0 - box_h).max(mon_t)
    };
    let rect = RectF::xywh(left, top, box_w, box_h);
    draw_lens_pill(
        gfx,
        rect,
        8.0,
        rgba_f(18, 20, 28, 0.96),
        rgba_f(94, 158, 255, 0.72),
        1.2,
        &layout,
        (rect.left + 12.0, rect.top + 9.0),
        rgba_f(244, 246, 250, 1.0),
    );
}

fn paint_center_status_pill(
    gfx: &LensGraphics,
    sel: SelectionRect,
    monitor: MonitorBounds,
    text: &str,
) {
    let Ok(layout) = create_text_layout(&gfx.dwrite, &gfx.ui_bold_format, text, 420.0, 40.0) else {
        return;
    };
    let (tw, th) = measure_layout(&layout);
    let pw = tw + 36.0;
    let ph = (th + 18.0).max(38.0);
    let min_cx = monitor.left as f32 + pw * 0.5 + 12.0;
    let max_cx = (monitor.right as f32 - pw * 0.5 - 12.0).max(min_cx);
    let cx = (sel.x as f32 + sel.width as f32 * 0.5).clamp(min_cx, max_cx);
    let min_cy = monitor.top as f32 + 90.0;
    let max_cy = (monitor.bottom as f32 - ph - 12.0).max(min_cy);
    let cy = (sel.y as f32 + sel.height as f32 * 0.5).clamp(min_cy, max_cy);
    let rect = RectF::new(cx - pw * 0.5, cy - ph * 0.5, cx + pw * 0.5, cy + ph * 0.5);
    draw_lens_pill(
        gfx,
        rect,
        ph * 0.5,
        rgba_f(18, 20, 28, 0.94),
        rgba_f(94, 158, 255, 0.85),
        1.5,
        &layout,
        (rect.left + (pw - tw) * 0.5, rect.top + (ph - th) * 0.5),
        rgba_f(245, 247, 252, 1.0),
    );
}

fn paint_toolbar(
    gfx: &LensGraphics,
    monitor: MonitorBounds,
    hovered_btn: Option<ToolbarHit>,
    title: &str,
    buttons: &[(ToolbarHit, String)],
    subtitle: Option<&str>,
) -> Vec<(RectF, ToolbarHit, String)> {
    let title_layout = create_text_layout(&gfx.dwrite, &gfx.ui_format, title, 560.0, 28.0).ok();
    let title_w = title_layout
        .as_ref()
        .map(|l| measure_layout(l).0)
        .unwrap_or(140.0);

    let mut measured_btns = Vec::with_capacity(buttons.len());
    let mut btns_total_w = 0.0f32;
    for (hit, label) in buttons {
        let l = create_text_layout(&gfx.dwrite, &gfx.ui_bold_format, label, 240.0, 26.0).ok();
        let w = l.as_ref().map(|x| measure_layout(x).0).unwrap_or(64.0) + 20.0;
        btns_total_w += w + 6.0;
        measured_btns.push((*hit, label.clone(), l, w));
    }

    let bar_h = if subtitle.is_some() { 54.0 } else { 38.0 };
    let bar_w = (title_w + btns_total_w + 42.0).min((monitor.right - monitor.left) as f32 - 28.0);
    let left = monitor.left as f32 + ((monitor.right - monitor.left) as f32 - bar_w) * 0.5;
    let bar_rect = RectF::xywh(left, monitor.top as f32 + MONITOR_MARGIN_PX, bar_w, bar_h);
    let bar_rr = bar_rect.to_rounded(8.0);

    let mut out_buttons = Vec::with_capacity(measured_btns.len());
    unsafe {
        for (spread, dy, alpha) in [(10.0_f32, 8.0_f32, 0.16_f32), (4.0, 3.0, 0.24)] {
            let sh_rr = d2d_rounded(
                bar_rect.left - spread * 0.4,
                bar_rect.top + dy - spread * 0.2,
                bar_rect.right + spread * 0.4,
                bar_rect.bottom + dy + spread * 0.4,
                8.0 + spread * 0.3,
            );
            gfx.target
                .FillRoundedRectangle(&sh_rr, gfx.brush(rgba_f(0, 0, 0, alpha)));
        }

        gfx.target
            .FillRoundedRectangle(&bar_rr, gfx.brush(rgba_f(30, 30, 32, 0.94)));
        gfx.target
            .DrawRoundedRectangle(&bar_rr, gfx.brush(rgba_f(0, 0, 0, 0.86)), 1.0, None);
        let inner_rr = bar_rect.expand(-1.0).to_rounded(7.0);
        gfx.target.DrawRoundedRectangle(
            &inner_rr,
            gfx.brush(rgba_f(255, 255, 255, 0.14)),
            1.0,
            None,
        );

        if let Some(ref tl) = title_layout {
            gfx.target.DrawTextLayout(
                Vector2 {
                    X: bar_rect.left + 16.0,
                    Y: bar_rect.top + 8.0,
                },
                tl,
                gfx.brush(rgba_f(242, 244, 248, 0.98)),
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }

        let mut bx = bar_rect.right - 12.0;
        for (hit, label, layout, bw) in measured_btns.into_iter().rev() {
            bx -= bw;
            let brect = RectF::new(bx, bar_rect.top + 6.0, bx + bw, bar_rect.top + 30.0);
            let is_hov = hovered_btn == Some(hit);
            let is_primary = hit == ToolbarHit::CopyAll || hit == ToolbarHit::FullMonitor;
            let fill = if is_primary {
                if is_hov {
                    rgba_f(112, 170, 255, 0.95)
                } else {
                    rgba_f(94, 158, 255, 0.88)
                }
            } else if is_hov {
                rgba_f(255, 255, 255, 0.20)
            } else {
                rgba_f(255, 255, 255, 0.10)
            };
            gfx.target
                .FillRoundedRectangle(&brect.to_rounded(6.0), gfx.brush(fill));
            if let Some(ref bl) = layout {
                let (tw, bh) = measure_layout(bl);
                let txt_col = if is_primary {
                    rgba_f(12, 16, 24, 1.0)
                } else {
                    rgba_f(240, 244, 250, 0.96)
                };
                gfx.target.DrawTextLayout(
                    Vector2 {
                        X: brect.left + (brect.width() - tw) * 0.5,
                        Y: brect.top + (brect.height() - bh) * 0.5,
                    },
                    bl,
                    gfx.brush(txt_col),
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }
            out_buttons.push((brect, hit, label));
            bx -= 6.0;
        }

        if let Some(sub) = subtitle {
            if let Ok(sl) = create_text_layout(&gfx.dwrite, &gfx.ui_format, sub, bar_w - 32.0, 22.0)
            {
                let col = if sub.starts_with("Copied") {
                    rgba_f(89, 212, 153, 0.98)
                } else {
                    rgba_f(166, 174, 190, 0.92)
                };
                gfx.target.DrawTextLayout(
                    Vector2 {
                        X: bar_rect.left + 16.0,
                        Y: bar_rect.top + 32.0,
                    },
                    &sl,
                    gfx.brush(col),
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }
        }
    }

    out_buttons
}

fn paint_error_banner(gfx: &LensGraphics, monitor: MonitorBounds, text: &str) {
    let max_w = ((monitor.right - monitor.left) as f32 - 48.0).min(780.0);
    let Ok(layout) = create_text_layout(&gfx.dwrite, &gfx.ui_format, text, max_w - 28.0, 36.0)
    else {
        return;
    };
    let (tw, th) = measure_layout(&layout);
    let (pw, ph) = ((tw + 28.0).min(max_w), (th + 14.0).max(32.0));
    let left = monitor.left as f32 + ((monitor.right - monitor.left) as f32 - pw) * 0.5;
    let rect = RectF::xywh(left, monitor.top as f32 + 76.0, pw, ph);
    draw_lens_pill(
        gfx,
        rect,
        8.0,
        rgba_f(52, 20, 24, 0.95),
        rgba_f(255, 110, 110, 0.85),
        1.2,
        &layout,
        (rect.left + 14.0, rect.top + (ph - th) * 0.5),
        rgba_f(255, 224, 224, 1.0),
    );
}

#[inline]
fn sanitize_rect_f(x0: f32, y0: f32, x1: f32, y1: f32) -> RectF {
    let sx0 = if x0.is_finite() {
        x0.clamp(-1e7, 1e7)
    } else {
        0.0
    };
    let sy0 = if y0.is_finite() {
        y0.clamp(-1e7, 1e7)
    } else {
        0.0
    };
    let sx1 = if x1.is_finite() {
        x1.clamp(-1e7, 1e7)
    } else {
        sx0
    };
    let sy1 = if y1.is_finite() {
        y1.clamp(-1e7, 1e7)
    } else {
        sy0
    };
    RectF::new(sx0.min(sx1), sy0.min(sy1), sx0.max(sx1), sy0.max(sy1))
}

#[inline]
fn sanitize_block_rect(block: &LensTranslatedBlock) -> RectF {
    sanitize_rect_f(block.x0, block.y0, block.x1, block.y1)
}

#[inline]
fn map_font_weight(weight: LensFontWeight) -> DWRITE_FONT_WEIGHT {
    match weight {
        LensFontWeight::Normal => DWRITE_FONT_WEIGHT_NORMAL,
        LensFontWeight::SemiBold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
        LensFontWeight::Bold => DWRITE_FONT_WEIGHT_BOLD,
    }
}

#[inline]
fn map_text_alignment(alignment: LensTextAlignment) -> DWRITE_TEXT_ALIGNMENT {
    match alignment {
        LensTextAlignment::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
        LensTextAlignment::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
        LensTextAlignment::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
    }
}

#[inline]
fn alignment_pivot_and_text_x(
    rect: RectF,
    layout_w: f32,
    _alignment: LensTextAlignment,
) -> (f32, f32) {
    // Always pivot at geometric center so rotation never swings line ends out of the box,
    // while `[text_x, text_x + layout_w]` maps identically onto `[rect.left, rect.right]`
    // under horizontal `scale_x` for Leading, Center, and Trailing DirectWrite alignments.
    let pivot_x = rect.center_x();
    (pivot_x, pivot_x - 0.5 * layout_w)
}

fn is_uniform_paragraph(lines: &[LensLineRect], angle_deg: f32) -> bool {
    if lines.len() < 2 || !angle_deg.is_finite() || angle_deg.abs() >= 1.2 {
        return false;
    }
    let mut max_w = 0.0_f32;
    let mut min_left = f32::INFINITY;
    let mut max_left = f32::NEG_INFINITY;
    for line in lines {
        if !line.x0.is_finite()
            || !line.y0.is_finite()
            || !line.x1.is_finite()
            || !line.y1.is_finite()
        {
            return false;
        }
        let lx0 = line.x0.min(line.x1);
        let lx1 = line.x0.max(line.x1);
        max_w = max_w.max(lx1 - lx0);
        min_left = min_left.min(lx0);
        max_left = max_left.max(lx0);
    }
    if max_w <= 1.0 || (max_left - min_left) > 16.0 {
        return false;
    }
    for line in &lines[..lines.len() - 1] {
        if (line.x1 - line.x0).abs() < 0.65 * max_w {
            return false;
        }
    }
    true
}

fn expand_rect_horizontally_in_clearance(
    orig: RectF,
    needed_w: f32,
    alignment: LensTextAlignment,
    clearance: ClearanceBounds,
) -> RectF {
    let cl = if clearance.left.is_finite() {
        clearance.left
    } else {
        orig.left
    };
    let cr = if clearance.right.is_finite() {
        clearance.right.max(cl)
    } else {
        orig.right.max(cl)
    };
    let ol = orig.left.clamp(cl, cr);
    let or = orig.right.clamp(ol, cr);
    let orig_w = (or - ol).max(0.0);
    let target_w = if needed_w.is_finite() {
        needed_w.max(orig_w).min(cr - cl)
    } else {
        orig_w
    };
    let extra = (target_w - orig_w).max(0.0);
    if extra <= 0.0 {
        return RectF::new(ol, orig.top, or, orig.bottom);
    }
    let (new_l, new_r) = match alignment {
        LensTextAlignment::Left => {
            let grow_r = extra.min((cr - or).max(0.0));
            let rem = (extra - grow_r).max(0.0);
            let grow_l = rem.min((ol - cl).max(0.0));
            (ol - grow_l, or + grow_r)
        }
        LensTextAlignment::Right => {
            let grow_l = extra.min((ol - cl).max(0.0));
            let rem = (extra - grow_l).max(0.0);
            let grow_r = rem.min((cr - or).max(0.0));
            (ol - grow_l, or + grow_r)
        }
        LensTextAlignment::Center => {
            let half = extra * 0.5;
            let mut grow_l = half.min((ol - cl).max(0.0));
            let mut grow_r = half.min((cr - or).max(0.0));
            let rem = (extra - grow_l - grow_r).max(0.0);
            if rem > 0.0 {
                let add_r = rem.min((cr - (or + grow_r)).max(0.0));
                grow_r += add_r;
                let rem2 = (rem - add_r).max(0.0);
                let add_l = rem2.min(((ol - grow_l) - cl).max(0.0));
                grow_l += add_l;
            }
            (ol - grow_l, or + grow_r)
        }
    };
    RectF::new(
        new_l.clamp(cl, cr),
        orig.top,
        new_r.clamp(cl, cr),
        orig.bottom,
    )
}

fn expand_rect_in_clearance(
    orig: RectF,
    needed_w: f32,
    needed_h: f32,
    alignment: LensTextAlignment,
    clearance: ClearanceBounds,
) -> RectF {
    let h_rect = expand_rect_horizontally_in_clearance(orig, needed_w, alignment, clearance);
    let ct = if clearance.top.is_finite() {
        clearance.top
    } else {
        orig.top
    };
    let cb = if clearance.bottom.is_finite() {
        clearance.bottom.max(ct)
    } else {
        orig.bottom.max(ct)
    };
    let ot = orig.top.clamp(ct, cb);
    let ob = orig.bottom.clamp(ot, cb);
    let orig_h = (ob - ot).max(0.0);
    let target_h = if needed_h.is_finite() {
        needed_h.max(orig_h).min(cb - ct)
    } else {
        orig_h
    };
    let extra_h = (target_h - orig_h).max(0.0);
    let grow_b = extra_h.min((cb - ob).max(0.0));
    let rem = (extra_h - grow_b).max(0.0);
    let grow_t = rem.min((ot - ct).max(0.0));
    RectF::new(
        h_rect.left,
        (ot - grow_t).clamp(ct, cb),
        h_rect.right,
        (ob + grow_b).clamp(ct, cb),
    )
}

#[inline]
fn rect_union(a: RectF, b: RectF) -> RectF {
    RectF::new(
        a.left.min(b.left),
        a.top.min(b.top),
        a.right.max(b.right),
        a.bottom.max(b.bottom),
    )
}

#[allow(clippy::too_many_arguments)]
fn make_fitted_line_run(
    rect: RectF,
    layout: IDWriteTextLayout,
    layout_w: f32,
    th: f32,
    scale_x: f32,
    font_size: f32,
    alignment: LensTextAlignment,
    angle_deg: f32,
) -> FittedLineRun {
    let safe_scale = scale_x.clamp(0.82, 1.0);
    let safe_layout_w = if layout_w.is_finite() {
        layout_w.max(1.0)
    } else {
        (rect.width() / safe_scale).max(1.0)
    };
    let (pivot_x, text_x) = alignment_pivot_and_text_x(rect, safe_layout_w, alignment);
    let text_y = rect.top + (rect.height() - th) * 0.5;
    FittedLineRun {
        rect,
        layout,
        text_x,
        text_y,
        scale_x: safe_scale,
        font_size,
        angle_deg,
        center_x: pivot_x,
        center_y: rect.center_y(),
    }
}

#[allow(clippy::too_many_arguments)]
fn try_binary_search_line(
    dwrite: &IDWriteFactory,
    text: &str,
    rect: RectF,
    max_font: f32,
    weight: DWRITE_FONT_WEIGHT,
    stretch: DWRITE_FONT_STRETCH,
    align: DWRITE_TEXT_ALIGNMENT,
    alignment: LensTextAlignment,
    scale_x: f32,
    angle_deg: f32,
) -> Option<FittedLineRun> {
    let avail_w = rect.width().max(4.0);
    let avail_h = rect.height().max(MIN_FIT_FONT_PX);
    let safe_scale = scale_x.clamp(0.82, 1.0);
    let layout_w = (avail_w / safe_scale).max(4.0);
    let max_h_allow = (avail_h * 1.28 + 2.0).max(MIN_FIT_FONT_PX * 1.45);
    let hi_bound = max_font.clamp(MIN_FIT_FONT_PX, MAX_FIT_FONT_PX);

    let try_size = |sz: f32| -> Option<(IDWriteTextLayout, f32, f32)> {
        let fmt = create_lens_text_format(dwrite, sz, weight, stretch, align, false).ok()?;
        let layout =
            create_text_layout(dwrite, &fmt, text, layout_w, max_h_allow.max(sz * 1.6)).ok()?;
        let (tw, th) = measure_layout(&layout);
        if tw.is_finite() && th.is_finite() && tw * safe_scale <= avail_w && th <= max_h_allow {
            let final_w = layout_w.max(tw).max(1.0);
            let final_h = th.max(rect.height()).max(1.0);
            unsafe {
                let _ = layout.SetMaxWidth(final_w);
                let _ = layout.SetMaxHeight(final_h);
            }
            Some((layout, final_w, th))
        } else {
            None
        }
    };

    if let Some((layout, final_w, th)) = try_size(hi_bound) {
        return Some(make_fitted_line_run(
            rect, layout, final_w, th, safe_scale, hi_bound, alignment, angle_deg,
        ));
    }

    let (mut best_layout, mut best_w, mut best_th) = try_size(MIN_FIT_FONT_PX)?;
    let mut best_font = MIN_FIT_FONT_PX;
    let mut lo = MIN_FIT_FONT_PX;
    let mut hi = hi_bound;

    for _ in 0..8 {
        let mid = 0.5 * (lo + hi);
        if (hi - lo) < 0.25 {
            break;
        }
        if let Some((layout, final_w, th)) = try_size(mid) {
            best_font = mid;
            best_layout = layout;
            best_w = final_w;
            best_th = th;
            lo = mid;
        } else {
            hi = mid;
        }
    }

    Some(make_fitted_line_run(
        rect,
        best_layout,
        best_w,
        best_th,
        safe_scale,
        best_font,
        alignment,
        angle_deg,
    ))
}

#[allow(clippy::too_many_arguments)]
fn try_condensed_line_candidates(
    dwrite: &IDWriteFactory,
    text: &str,
    rect: RectF,
    max_font: f32,
    weight: DWRITE_FONT_WEIGHT,
    align: DWRITE_TEXT_ALIGNMENT,
    alignment: LensTextAlignment,
    angle_deg: f32,
    initial: Option<FittedLineRun>,
) -> Option<FittedLineRun> {
    let mut best = initial;
    let candidates = [
        (DWRITE_FONT_STRETCH_SEMI_CONDENSED, 1.0_f32),
        (DWRITE_FONT_STRETCH_CONDENSED, 1.0),
        (DWRITE_FONT_STRETCH_SEMI_CONDENSED, 0.92),
        (DWRITE_FONT_STRETCH_SEMI_CONDENSED, 0.86),
        (DWRITE_FONT_STRETCH_SEMI_CONDENSED, 0.82),
        (DWRITE_FONT_STRETCH_NORMAL, 0.82),
    ];
    for (stretch, sx) in candidates {
        if let Some(cand) = try_binary_search_line(
            dwrite, text, rect, max_font, weight, stretch, align, alignment, sx, angle_deg,
        ) {
            let better = match &best {
                None => true,
                Some(cur) => {
                    cand.font_size > cur.font_size + 0.35
                        || ((cand.font_size - cur.font_size).abs() <= 0.35
                            && cand.scale_x > cur.scale_x + 0.01)
                }
            };
            if better {
                best = Some(cand);
                if best
                    .as_ref()
                    .is_some_and(|b| b.font_size >= max_font - 0.35 && b.scale_x >= 0.99)
                {
                    break;
                }
            }
        }
    }
    best
}

#[allow(clippy::too_many_arguments)]
fn fit_single_line_run(
    dwrite: &IDWriteFactory,
    text: &str,
    line_rect: RectF,
    weight: DWRITE_FONT_WEIGHT,
    alignment: LensTextAlignment,
    align: DWRITE_TEXT_ALIGNMENT,
    angle_deg: f32,
    block_idx: usize,
    all_block_rects: &[RectF],
    snap: &OverlaySnapshot,
    monitor: RectF,
) -> (Option<FittedLineRun>, bool) {
    let line_h = line_rect.height().max(MIN_FIT_FONT_PX);
    let max_font = (line_h * 0.86).clamp(MIN_FIT_FONT_PX, MAX_FIT_FONT_PX);

    // Step 1: Natural fit inside exact line rect.
    let natural = try_binary_search_line(
        dwrite,
        text,
        line_rect,
        max_font,
        weight,
        DWRITE_FONT_STRETCH_NORMAL,
        align,
        alignment,
        1.0,
        angle_deg,
    );
    let in_box_best = match natural {
        Some(run) if run.font_size >= 0.78 * max_font => return (Some(run), false),
        other => try_condensed_line_candidates(
            dwrite, text, line_rect, max_font, weight, align, alignment, angle_deg, other,
        ),
    };
    if let Some(ref best) = in_box_best {
        if best.font_size >= 0.78 * max_font && best.scale_x >= 0.99 {
            return (in_box_best, false);
        }
    }

    // Step 3: Obstacle-aware horizontal clearance expansion (also evaluated when Step 1/2 only
    // succeeded by shrinking below `0.78 * max_font` or condensing below `0.99`).
    let clearance =
        compute_obstacle_clearance(line_rect, block_idx, all_block_rects, snap, monitor);
    let needed_w = create_lens_text_format(
        dwrite,
        max_font,
        weight,
        DWRITE_FONT_STRETCH_NORMAL,
        align,
        false,
    )
    .ok()
    .and_then(|fmt| create_text_layout(dwrite, &fmt, text, 10_000.0, 200.0).ok())
    .map(|l| measure_layout(&l).0 + 2.0)
    .unwrap_or_else(|| clearance.right - clearance.left);

    let expanded_rect =
        expand_rect_horizontally_in_clearance(line_rect, needed_w, alignment, clearance);
    let expanded_best = if expanded_rect.width() > line_rect.width() + 0.5 {
        let exp_nat = try_binary_search_line(
            dwrite,
            text,
            expanded_rect,
            max_font,
            weight,
            DWRITE_FONT_STRETCH_NORMAL,
            align,
            alignment,
            1.0,
            angle_deg,
        );
        match exp_nat {
            Some(run) if run.font_size >= 0.78 * max_font => Some(run),
            other => try_condensed_line_candidates(
                dwrite,
                text,
                expanded_rect,
                max_font,
                weight,
                align,
                alignment,
                angle_deg,
                other,
            ),
        }
    } else {
        None
    };

    match (in_box_best, expanded_best) {
        (Some(in_box), Some(exp)) => {
            if exp.font_size > in_box.font_size {
                return (Some(exp), false);
            }
            return (Some(in_box), false);
        }
        (None, Some(exp)) => return (Some(exp), false),
        (Some(in_box), None) => return (Some(in_box), false),
        (None, None) => {}
    }

    // Step 4: Strictly clamp inside clearance and apply DirectWrite ellipsis trimming.
    let clamp_rect = expand_rect_horizontally_in_clearance(
        line_rect,
        (clearance.right - clearance.left).max(line_rect.width()),
        alignment,
        clearance,
    );
    let scale_x = 0.85_f32;
    let layout_w = (clamp_rect.width() / scale_x).max(4.0);
    let layout_h = (clamp_rect.height() * 1.28 + 2.0).max(MIN_FIT_FONT_PX * 1.5);
    if let Ok(fmt) = create_lens_text_format(
        dwrite,
        MIN_FIT_FONT_PX,
        weight,
        DWRITE_FONT_STRETCH_SEMI_CONDENSED,
        align,
        false,
    ) {
        let _ = apply_ellipsis_trimming(dwrite, &[&fmt]);
        if let Ok(layout) = create_text_layout(dwrite, &fmt, text, layout_w, layout_h) {
            let (_, th) = measure_layout(&layout);
            unsafe {
                let _ = layout.SetMaxHeight(layout_h.max(th).max(clamp_rect.height()).max(1.0));
            }
            return (
                Some(make_fitted_line_run(
                    clamp_rect,
                    layout,
                    layout_w,
                    th,
                    scale_x,
                    MIN_FIT_FONT_PX,
                    alignment,
                    angle_deg,
                )),
                true,
            );
        }
    }
    (None, true)
}

#[allow(clippy::too_many_arguments)]
fn try_binary_search_paragraph(
    dwrite: &IDWriteFactory,
    text: &str,
    rect: RectF,
    max_font: f32,
    weight: DWRITE_FONT_WEIGHT,
    stretch: DWRITE_FONT_STRETCH,
    align: DWRITE_TEXT_ALIGNMENT,
    alignment: LensTextAlignment,
    line_spacing: f32,
    baseline: f32,
) -> Option<FittedLineRun> {
    let avail_w = rect.width().max(8.0);
    let avail_h = rect.height().max(MIN_FIT_FONT_PX);
    let hi_bound = max_font.clamp(MIN_FIT_FONT_PX, MAX_FIT_FONT_PX);

    let try_size = |sz: f32| -> Option<(IDWriteTextLayout, f32, f32)> {
        let fmt = create_lens_text_format(dwrite, sz, weight, stretch, align, true).ok()?;
        let layout = create_text_layout(dwrite, &fmt, text, avail_w, 4000.0).ok()?;
        unsafe {
            let _ = layout.SetLineSpacing(
                DWRITE_LINE_SPACING_METHOD_PROPORTIONAL,
                line_spacing,
                baseline,
            );
        }
        let (tw, th) = measure_layout(&layout);
        if tw.is_finite() && th.is_finite() && tw <= avail_w && th <= avail_h + 2.0 {
            let final_w = avail_w.max(tw).max(1.0);
            let final_h = avail_h.max(th).max(rect.height()).max(1.0);
            unsafe {
                let _ = layout.SetMaxWidth(final_w);
                let _ = layout.SetMaxHeight(final_h);
            }
            Some((layout, final_w, th))
        } else {
            None
        }
    };

    if let Some((layout, final_w, th)) = try_size(hi_bound) {
        return Some(make_fitted_line_run(
            rect, layout, final_w, th, 1.0, hi_bound, alignment, 0.0,
        ));
    }

    let (mut best_layout, mut best_w, mut best_th) = try_size(MIN_FIT_FONT_PX)?;
    let mut best_font = MIN_FIT_FONT_PX;
    let mut lo = MIN_FIT_FONT_PX;
    let mut hi = hi_bound;
    for _ in 0..8 {
        let mid = 0.5 * (lo + hi);
        if (hi - lo) < 0.25 {
            break;
        }
        if let Some((layout, final_w, th)) = try_size(mid) {
            best_font = mid;
            best_layout = layout;
            best_w = final_w;
            best_th = th;
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Some(make_fitted_line_run(
        rect,
        best_layout,
        best_w,
        best_th,
        1.0,
        best_font,
        alignment,
        0.0,
    ))
}

#[allow(clippy::too_many_arguments)]
fn fit_paragraph_reflow(
    dwrite: &IDWriteFactory,
    text: &str,
    para_rect: RectF,
    max_font: f32,
    weight: DWRITE_FONT_WEIGHT,
    alignment: LensTextAlignment,
    align: DWRITE_TEXT_ALIGNMENT,
    block_idx: usize,
    all_block_rects: &[RectF],
    snap: &OverlaySnapshot,
    monitor: RectF,
) -> (Option<FittedLineRun>, bool) {
    let try_in_rect = |r: RectF| -> Option<FittedLineRun> {
        let mut best: Option<FittedLineRun> = None;
        let configs = [
            (DWRITE_FONT_STRETCH_NORMAL, 1.02_f32, 0.82_f32),
            (DWRITE_FONT_STRETCH_NORMAL, 0.96, 0.78),
            (DWRITE_FONT_STRETCH_SEMI_CONDENSED, 0.96, 0.78),
        ];
        for (stretch, ls, bl) in configs {
            if let Some(cand) = try_binary_search_paragraph(
                dwrite, text, r, max_font, weight, stretch, align, alignment, ls, bl,
            ) {
                if best
                    .as_ref()
                    .is_none_or(|cur| cand.font_size > cur.font_size + 0.3)
                {
                    best = Some(cand);
                }
            }
        }
        best
    };

    let in_box_best = try_in_rect(para_rect);
    if let Some(ref run) = in_box_best {
        if run.font_size >= 0.78 * max_font && run.scale_x >= 0.99 {
            return (in_box_best, false);
        }
    }

    let clearance =
        compute_obstacle_clearance(para_rect, block_idx, all_block_rects, snap, monitor);
    let max_clear_w = (clearance.right - clearance.left).max(para_rect.width());
    let target_font = max_font.clamp(MIN_FIT_FONT_PX, MAX_FIT_FONT_PX);
    let (need_w, need_h) = create_lens_text_format(
        dwrite,
        target_font,
        weight,
        DWRITE_FONT_STRETCH_NORMAL,
        align,
        true,
    )
    .ok()
    .and_then(|fmt| {
        let layout = create_text_layout(dwrite, &fmt, text, max_clear_w, 4000.0).ok()?;
        unsafe {
            let _ = layout.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_PROPORTIONAL, 1.02, 0.82);
        }
        let (tw, th) = measure_layout(&layout);
        Some((tw + 2.0, th + 2.0))
    })
    .unwrap_or((max_clear_w, clearance.bottom - clearance.top));

    let expanded = expand_rect_in_clearance(para_rect, need_w, need_h, alignment, clearance);
    let expanded_best = if expanded.width() > para_rect.width() + 0.5
        || expanded.height() > para_rect.height() + 0.5
    {
        try_in_rect(expanded)
    } else {
        None
    };

    match (in_box_best, expanded_best) {
        (Some(in_box), Some(exp)) => {
            if exp.font_size > in_box.font_size {
                return (Some(exp), false);
            }
            return (Some(in_box), false);
        }
        (None, Some(exp)) => return (Some(exp), false),
        (Some(in_box), None) => return (Some(in_box), false),
        (None, None) => {}
    }

    let clamp_rect = expand_rect_in_clearance(
        para_rect,
        max_clear_w,
        (clearance.bottom - clearance.top).max(para_rect.height()),
        alignment,
        clearance,
    );
    let layout_w = clamp_rect.width().max(8.0);
    let layout_h = clamp_rect.height().max(MIN_FIT_FONT_PX);
    if let Ok(fmt) = create_lens_text_format(
        dwrite,
        MIN_FIT_FONT_PX,
        weight,
        DWRITE_FONT_STRETCH_SEMI_CONDENSED,
        align,
        true,
    ) {
        let _ = apply_ellipsis_trimming(dwrite, &[&fmt]);
        if let Ok(layout) = create_text_layout(dwrite, &fmt, text, layout_w, layout_h) {
            unsafe {
                let _ = layout.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_PROPORTIONAL, 0.96, 0.78);
            }
            let (_, th) = measure_layout(&layout);
            return (
                Some(make_fitted_line_run(
                    clamp_rect,
                    layout,
                    layout_w,
                    th.min(layout_h),
                    1.0,
                    MIN_FIT_FONT_PX,
                    alignment,
                    0.0,
                )),
                true,
            );
        }
    }
    (None, true)
}

fn fit_all_blocks(
    dwrite: &IDWriteFactory,
    blocks: Vec<LensTranslatedBlock>,
    snap: &OverlaySnapshot,
    monitor: RectF,
) -> Vec<FittedBlock> {
    let mut all_block_rects: Vec<RectF> = blocks.iter().map(sanitize_block_rect).collect();
    let mut out = Vec::with_capacity(blocks.len());

    for (block_idx, block) in blocks.into_iter().enumerate() {
        let block_rect = all_block_rects[block_idx];
        let display_text = if block.translated.trim().is_empty() {
            block.original.as_str()
        } else {
            block.translated.as_str()
        };
        if display_text.trim().is_empty() || is_noop_translation(&block.original, &block.translated)
        {
            out.push(FittedBlock {
                block,
                paint_rect: block_rect,
                runs: Vec::new(),
                truncated: false,
            });
            continue;
        }

        let weight = map_font_weight(block.font_weight);
        let align = map_text_alignment(block.alignment);
        let angle_deg = if block.angle_deg.is_finite() && block.angle_deg.abs() >= 1.2 {
            block.angle_deg.clamp(-45.0, 45.0)
        } else {
            0.0
        };
        let fallback_line = [LensLineRect {
            x0: block_rect.left,
            y0: block_rect.top,
            x1: block_rect.right,
            y1: block_rect.bottom,
        }];
        let effective_lines: &[LensLineRect] = if block.lines.is_empty() {
            &fallback_line
        } else {
            &block.lines
        };

        let segments = split_translation_across_lines(display_text, effective_lines);
        let mut per_line_runs = Vec::with_capacity(segments.len());
        let mut per_line_truncated = false;
        let mut per_line_min_font = f32::INFINITY;
        let mut nat_font_sum = 0.0_f32;
        let mut nat_font_cnt = 0usize;

        for (line_raw, seg) in effective_lines.iter().zip(segments.iter()) {
            if seg.trim().is_empty() {
                continue;
            }
            let line_rect = sanitize_rect_f(line_raw.x0, line_raw.y0, line_raw.x1, line_raw.y1);
            let line_nat_font = (line_rect.height().max(MIN_FIT_FONT_PX) * 0.86)
                .clamp(MIN_FIT_FONT_PX, MAX_FIT_FONT_PX);
            nat_font_sum += line_nat_font;
            nat_font_cnt += 1;
            let (run_opt, trunc) = fit_single_line_run(
                dwrite,
                seg,
                line_rect,
                weight,
                block.alignment,
                align,
                angle_deg,
                block_idx,
                &all_block_rects,
                snap,
                monitor,
            );
            per_line_truncated |= trunc;
            if let Some(run) = run_opt {
                per_line_min_font = per_line_min_font.min(run.font_size);
                per_line_runs.push(run);
            }
        }

        let natural_line_font = if nat_font_cnt > 0 {
            nat_font_sum / nat_font_cnt as f32
        } else {
            (block_rect.height() / block.line_count.max(1) as f32 * 0.86)
                .clamp(MIN_FIT_FONT_PX, MAX_FIT_FONT_PX)
        };
        let min_font_seen = if per_line_min_font.is_finite() {
            per_line_min_font
        } else {
            0.0
        };

        let (final_runs, final_truncated) = if is_uniform_paragraph(effective_lines, angle_deg)
            && (per_line_truncated || min_font_seen < 0.72 * natural_line_font)
        {
            let (para_run, para_trunc) = fit_paragraph_reflow(
                dwrite,
                display_text,
                block_rect,
                natural_line_font,
                weight,
                block.alignment,
                align,
                block_idx,
                &all_block_rects,
                snap,
                monitor,
            );
            let use_para = match &para_run {
                Some(pr) => {
                    (per_line_truncated && !para_trunc)
                        || (!para_trunc && pr.font_size > min_font_seen + 0.25)
                }
                None => false,
            };
            if use_para {
                (para_run.into_iter().collect(), para_trunc)
            } else {
                (per_line_runs, per_line_truncated)
            }
        } else {
            (per_line_runs, per_line_truncated)
        };

        let paint_rect = final_runs
            .iter()
            .fold(block_rect, |acc, r| rect_union(acc, r.rect));
        all_block_rects[block_idx] = paint_rect;
        out.push(FittedBlock {
            block,
            paint_rect,
            runs: final_runs,
            truncated: final_truncated,
        });
    }

    out
}

#[cfg(test)]
fn expand_pill_rect(orig: RectF, target_w: f32, target_h: f32, monitor: RectF) -> RectF {
    let safe_coord = |v: f32, fallback: f32| -> f32 {
        if v.is_finite() {
            v.clamp(-1e7, 1e7)
        } else {
            fallback
        }
    };
    let mon_l = safe_coord(monitor.left, 0.0);
    let mon_t = safe_coord(monitor.top, 0.0);
    let mon_r = safe_coord(monitor.right, mon_l + 28.0);
    let mon_b = safe_coord(monitor.bottom, mon_t + 24.0);

    let min_l = mon_l + 4.0;
    let max_r = (mon_r - 4.0).max(min_l + 20.0);
    let min_t = mon_t + 4.0;
    let max_b = (mon_b - 4.0).max(min_t + 16.0);

    let sanitize_dim = |v: f32, max_span: f32| {
        if v.is_finite() {
            v.max(0.0).min(max_span)
        } else if v.is_infinite() && v.is_sign_positive() {
            max_span
        } else {
            0.0
        }
    };
    let w = sanitize_dim(target_w, max_r - min_l);
    let h = sanitize_dim(target_h, max_b - min_t);

    let orig_l = if orig.left.is_nan() { min_l } else { orig.left };
    let orig_t = if orig.top.is_nan() { min_t } else { orig.top };

    let left = orig_l.clamp(min_l, (max_r - w).max(min_l));
    let top = orig_t.clamp(min_t, (max_b - h).max(min_t));
    RectF::xywh(left, top, w, h)
}

fn hit_test_toolbar(buttons: &[(RectF, ToolbarHit, String)], x: f32, y: f32) -> Option<ToolbarHit> {
    buttons
        .iter()
        .find(|(rect, _, _)| rect.contains(x, y))
        .map(|(_, hit, _)| *hit)
}

fn hit_test_block(blocks: &[FittedBlock], x: f32, y: f32) -> Option<usize> {
    blocks
        .iter()
        .enumerate()
        .rev()
        .find(|(_, fb)| {
            fb.paint_rect.contains(x, y) || fb.runs.iter().any(|r| r.rect.contains(x, y))
        })
        .map(|(idx, _)| idx)
}

fn normalize_selection(
    start: (i32, i32),
    end: (i32, i32),
    snapshot: &OverlaySnapshot,
) -> SelectionRect {
    normalize_selection_rect(start, end, snapshot.width, snapshot.height)
}

fn normalize_initial_selection(
    (sx, sy, sw, sh): (i32, i32, u32, u32),
    snapshot: &OverlaySnapshot,
) -> Option<SelectionRect> {
    let end_x = sx.saturating_add(i32::try_from(sw).unwrap_or(i32::MAX));
    let end_y = sy.saturating_add(i32::try_from(sh).unwrap_or(i32::MAX));
    let rect = normalize_selection((sx, sy), (end_x, end_y), snapshot);
    (rect.width >= MIN_SELECTION_PX && rect.height >= MIN_SELECTION_PX).then_some(rect)
}

fn validate_snapshot(snapshot: &OverlaySnapshot) -> Result<(), String> {
    validate_overlay_snapshot(snapshot, "lens overlay")
}

fn median_u8(values: &mut [u8]) -> u8 {
    if values.is_empty() {
        return 24;
    }
    values.sort_unstable();
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        ((u16::from(values[mid - 1]) + u16::from(values[mid])) / 2) as u8
    }
}

#[inline]
fn wcag_contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f64 {
    f64::from(Color::rgb(a[0], a[1], a[2]).contrast_ratio(Color::rgb(b[0], b[1], b[2])))
}

fn create_text_format(
    dwrite: &IDWriteFactory,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    align: DWRITE_TEXT_ALIGNMENT,
    wrap: bool,
) -> Result<IDWriteTextFormat, String> {
    let fmt = d2d_create_format(dwrite, FONT_FAMILY, weight, size, align, wrap)?;
    unsafe {
        let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
    }
    Ok(fmt)
}

fn create_lens_text_format(
    dwrite: &IDWriteFactory,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    stretch: DWRITE_FONT_STRETCH,
    align: DWRITE_TEXT_ALIGNMENT,
    wrap: bool,
) -> Result<IDWriteTextFormat, String> {
    let safe_size = if size.is_finite() {
        size.clamp(1.0, 256.0)
    } else {
        MIN_FIT_FONT_PX
    };
    let resolved = resolve_font_family(dwrite, &[FONT_FAMILY, "Segoe UI"]);
    let wide_family: Vec<u16> = resolved.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide_family` and `w!("en-us")` are valid null-terminated UTF-16 strings.
    unsafe {
        let fmt = dwrite
            .CreateTextFormat(
                PCWSTR(wide_family.as_ptr()),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                stretch,
                safe_size,
                w!("en-us"),
            )
            .map_err(|e| format!("CreateTextFormat failed: {e}"))?;
        let _ = fmt.SetWordWrapping(if wrap {
            DWRITE_WORD_WRAPPING_WRAP
        } else {
            DWRITE_WORD_WRAPPING_NO_WRAP
        });
        let _ = fmt.SetTextAlignment(align);
        let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
        Ok(fmt)
    }
}

fn create_text_layout(
    dwrite: &IDWriteFactory,
    format: &IDWriteTextFormat,
    text: &str,
    max_w: f32,
    max_h: f32,
) -> Result<IDWriteTextLayout, String> {
    let safe_w = if max_w.is_finite() {
        max_w.clamp(1.0, 1e6)
    } else {
        1.0
    };
    let safe_h = if max_h.is_finite() {
        max_h.clamp(1.0, 1e6)
    } else {
        1.0
    };
    let wide: Vec<u16> = text.encode_utf16().collect();
    unsafe { dwrite.CreateTextLayout(&wide, format, safe_w, safe_h) }
        .map_err(|e| format!("CreateTextLayout failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_block_colors_computes_median_perimeter_and_high_contrast_ink() {
        let (w, h) = (60u32, 40u32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let inside = (16..44).contains(&x) && (16..24).contains(&y);
                let [r, g, b] = if inside {
                    [230, 235, 245]
                } else {
                    [24, 24, 30]
                };
                bgra[idx..idx + 4].copy_from_slice(&[b, g, r, 255]);
            }
        }
        let snap = OverlaySnapshot {
            origin_x: 0,
            origin_y: 0,
            width: w,
            height: h,
            bgra,
        };
        let (bg, fg) = sample_block_colors(&snap, 10.0, 10.0, 50.0, 30.0);
        assert_eq!(bg, [24, 24, 30]);
        assert!(wcag_contrast_ratio(bg, fg) >= 7.0);

        let mut gray = vec![0u8; (w * h * 4) as usize];
        for px in gray.as_chunks_mut::<4>().0 {
            *px = [140, 140, 140, 255];
        }
        let gray_snap = OverlaySnapshot {
            origin_x: 0,
            origin_y: 0,
            width: w,
            height: h,
            bgra: gray,
        };
        let (gbg, gfg) = sample_block_colors(&gray_snap, 10.0, 10.0, 50.0, 30.0);
        assert_eq!(gbg, [140, 140, 140]);
        assert!(wcag_contrast_ratio(gbg, gfg) >= 4.5);
    }

    #[test]
    fn expand_pill_rect_clamps_within_monitor_bounds() {
        let mon = RectF {
            left: 0.0,
            top: 0.0,
            right: 1920.0,
            bottom: 1080.0,
        };
        let expanded = expand_pill_rect(
            RectF {
                left: 1850.0,
                top: 1050.0,
                right: 1900.0,
                bottom: 1072.0,
            },
            200.0,
            40.0,
            mon,
        );
        assert!(expanded.left >= 4.0);
        assert!(expanded.right <= 1916.0);
        assert!(expanded.bottom <= 1076.0);
        assert!((expanded.width() - 200.0).abs() < 1e-3);
    }

    #[test]
    fn hit_test_block_prefers_topmost_overlapping_block() {
        let mk = |x0, y0, x1, y1| FittedBlock {
            block: LensTranslatedBlock {
                x0,
                y0,
                x1,
                y1,
                lines: vec![LensLineRect { x0, y0, x1, y1 }],
                original: "a".to_string(),
                translated: "b".to_string(),
                line_count: 1,
                bg_rgb: [0, 0, 0],
                fg_rgb: [255, 255, 255],
                alignment: LensTextAlignment::Left,
                font_weight: LensFontWeight::Normal,
                bg_regime: BackgroundRegime::Flat,
                angle_deg: 0.0,
            },
            paint_rect: RectF {
                left: x0,
                top: y0,
                right: x1,
                bottom: y1,
            },
            runs: Vec::new(),
            truncated: false,
        };
        let blocks = vec![mk(10.0, 10.0, 120.0, 50.0), mk(80.0, 20.0, 200.0, 60.0)];
        assert_eq!(hit_test_block(&blocks, 30.0, 30.0), Some(0));
        assert_eq!(hit_test_block(&blocks, 100.0, 35.0), Some(1));
        assert_eq!(hit_test_block(&blocks, 5.0, 5.0), None);
    }

    #[test]
    fn is_uniform_paragraph_distinguishes_uniform_irregular_and_rotated_blocks() {
        let uniform = [
            LensLineRect {
                x0: 40.0,
                y0: 20.0,
                x1: 340.0,
                y1: 40.0,
            },
            LensLineRect {
                x0: 42.0,
                y0: 44.0,
                x1: 330.0,
                y1: 64.0,
            },
            LensLineRect {
                x0: 40.0,
                y0: 68.0,
                x1: 180.0,
                y1: 88.0,
            },
        ];
        assert!(is_uniform_paragraph(&uniform, 0.0));
        assert!(is_uniform_paragraph(&uniform, 0.8));
        assert!(!is_uniform_paragraph(&uniform, 1.5));
        assert!(!is_uniform_paragraph(&uniform, -3.0));
        assert!(!is_uniform_paragraph(&uniform, f32::NAN));
        assert!(!is_uniform_paragraph(&uniform[..1], 0.0));

        // Staggered left edges (> 16 px apart) should not be treated as a uniform paragraph.
        let staggered = [
            LensLineRect {
                x0: 40.0,
                y0: 20.0,
                x1: 340.0,
                y1: 40.0,
            },
            LensLineRect {
                x0: 90.0,
                y0: 44.0,
                x1: 340.0,
                y1: 64.0,
            },
            LensLineRect {
                x0: 40.0,
                y0: 68.0,
                x1: 240.0,
                y1: 88.0,
            },
        ];
        assert!(!is_uniform_paragraph(&staggered, 0.0));

        // Short non-last line (< 0.65 * max_w) should stay in per-line mode.
        let irregular = [
            LensLineRect {
                x0: 40.0,
                y0: 20.0,
                x1: 340.0,
                y1: 40.0,
            },
            LensLineRect {
                x0: 40.0,
                y0: 44.0,
                x1: 160.0,
                y1: 64.0,
            },
            LensLineRect {
                x0: 40.0,
                y0: 68.0,
                x1: 300.0,
                y1: 88.0,
            },
        ];
        assert!(!is_uniform_paragraph(&irregular, 0.0));
    }

    #[test]
    fn compose_run_transform_preserves_pivots_alignment_and_finite_safety() {
        let apply = |m: Matrix3x2, x: f32, y: f32| -> (f32, f32) {
            (x * m.M11 + y * m.M21 + m.M31, x * m.M12 + y * m.M22 + m.M32)
        };
        let rect = RectF::new(100.0, 50.0, 200.0, 70.0);
        let sx = 0.85_f32;
        let layout_w = rect.width() / sx;

        // Left, Center, and Right alignments must ALWAYS pivot at `rect.center_x()` and map
        // `[text_x, text_x + layout_w]` identically onto `[rect.left, rect.right]` under both
        // horizontal condensation (`scale_x < 1.0`) and combined rotation (`angle_deg != 0.0`).
        for align in [
            LensTextAlignment::Left,
            LensTextAlignment::Center,
            LensTextAlignment::Right,
        ] {
            let (pivot_x, text_x) = alignment_pivot_and_text_x(rect, layout_w, align);
            assert!((pivot_x - rect.center_x()).abs() < 1e-4);
            assert!((text_x - (rect.center_x() - 0.5 * layout_w)).abs() < 1e-4);

            let m = compose_run_transform(sx, 0.0, pivot_x, rect.center_y());
            let (px, py) = apply(m, pivot_x, rect.center_y());
            assert!((px - rect.center_x()).abs() < 1e-4);
            assert!((py - rect.center_y()).abs() < 1e-4);
            let (l_mapped, _) = apply(m, text_x, rect.center_y());
            let (r_mapped, _) = apply(m, text_x + layout_w, rect.center_y());
            assert!((l_mapped - rect.left).abs() < 1e-3);
            assert!((r_mapped - rect.right).abs() < 1e-3);

            let angle = 15.0_f32;
            let (sin_a, cos_a) = angle.to_radians().sin_cos();
            let half_w = 0.5 * rect.width();
            let m_rot = compose_run_transform(sx, angle, pivot_x, rect.center_y());
            let (rpx, rpy) = apply(m_rot, pivot_x, rect.center_y());
            assert!((rpx - rect.center_x()).abs() < 1e-4);
            assert!((rpy - rect.center_y()).abs() < 1e-4);
            let (rlx, rly) = apply(m_rot, text_x, rect.center_y());
            let (rrx, rry) = apply(m_rot, text_x + layout_w, rect.center_y());
            assert!((rlx - (rect.center_x() - half_w * cos_a)).abs() < 1e-3);
            assert!((rly - (rect.center_y() - half_w * sin_a)).abs() < 1e-3);
            assert!((rrx - (rect.center_x() + half_w * cos_a)).abs() < 1e-3);
            assert!((rry - (rect.center_y() + half_w * sin_a)).abs() < 1e-3);
        }

        // Combined condensation + rotation preserves the pivot point exactly.
        let rot_m = compose_run_transform(0.88, 12.5, 150.0, 60.0);
        let (rx, ry) = apply(rot_m, 150.0, 60.0);
        assert!((rx - 150.0).abs() < 1e-4);
        assert!((ry - 60.0).abs() < 1e-4);

        // Non-finite inputs and zero scale produce finite identity-safe matrices.
        for m in [
            compose_run_transform(f32::NAN, f32::INFINITY, f32::NAN, 10.0),
            compose_run_transform(0.0, 0.0, 100.0, 100.0),
            compose_run_transform(-2.0, f32::NEG_INFINITY, 50.0, 50.0),
        ] {
            assert!(m.M11.is_finite() && m.M12.is_finite());
            assert!(m.M21.is_finite() && m.M22.is_finite());
            assert!(m.M31.is_finite() && m.M32.is_finite());
        }
    }

    #[test]
    fn clearance_expansion_respects_alignment_anchor_and_zero_overlap() {
        let snap = OverlaySnapshot {
            origin_x: 0,
            origin_y: 0,
            width: 600,
            height: 200,
            bgra: vec![240u8; 600 * 200 * 4],
        };
        let monitor = RectF::new(0.0, 0.0, 600.0, 200.0);
        let left_blk = RectF::new(20.0, 50.0, 100.0, 74.0);
        let mid_blk = RectF::new(150.0, 50.0, 250.0, 74.0);
        let right_blk = RectF::new(300.0, 50.0, 420.0, 74.0);
        let all = [left_blk, mid_blk, right_blk];

        let clearance = compute_obstacle_clearance(mid_blk, 1, &all, &snap, monitor);
        assert!(clearance.left >= left_blk.right + 3.9);
        assert!(clearance.right <= right_blk.left - 3.9);

        // Left alignment grows right first while keeping left anchored.
        let exp_left = expand_rect_horizontally_in_clearance(
            mid_blk,
            130.0,
            LensTextAlignment::Left,
            clearance,
        );
        assert!((exp_left.left - mid_blk.left).abs() < 1e-3);
        assert!(exp_left.right <= clearance.right + 1e-3);
        assert!(!exp_left.intersects(left_blk) && !exp_left.intersects(right_blk));

        // Right alignment grows left first while keeping right anchored.
        let exp_right = expand_rect_horizontally_in_clearance(
            mid_blk,
            130.0,
            LensTextAlignment::Right,
            clearance,
        );
        assert!((exp_right.right - mid_blk.right).abs() < 1e-3);
        assert!(exp_right.left >= clearance.left - 1e-3);
        assert!(!exp_right.intersects(left_blk) && !exp_right.intersects(right_blk));

        // Center alignment grows symmetrically around the original center.
        let exp_center = expand_rect_horizontally_in_clearance(
            mid_blk,
            140.0,
            LensTextAlignment::Center,
            clearance,
        );
        assert!((exp_center.center_x() - mid_blk.center_x()).abs() < 1e-3);
        assert!(!exp_center.intersects(left_blk) && !exp_center.intersects(right_blk));
    }

    #[test]
    fn fit_all_blocks_tracks_incremental_expansion_and_improves_shrunk_fonts() {
        let dwrite = crate::d2d_shared::shared_dwrite_factory().expect("DirectWrite factory");
        let snap = OverlaySnapshot {
            origin_x: 0,
            origin_y: 0,
            width: 800,
            height: 240,
            bgra: vec![245u8; 800 * 240 * 4],
        };
        let monitor = RectF::new(0.0, 0.0, 800.0, 240.0);

        // Two adjacent blocks with a 60 px gap between them: both want to expand into the gap.
        // Incremental collision tracking must guarantee their final paint_rects never overlap.
        let block_a = LensTranslatedBlock {
            x0: 40.0,
            y0: 40.0,
            x1: 140.0,
            y1: 64.0,
            lines: vec![LensLineRect {
                x0: 40.0,
                y0: 40.0,
                x1: 140.0,
                y1: 64.0,
            }],
            original: "Save".to_string(),
            translated: "Save all changes now".to_string(),
            line_count: 1,
            bg_rgb: [245, 245, 245],
            fg_rgb: [20, 20, 24],
            alignment: LensTextAlignment::Left,
            font_weight: LensFontWeight::Normal,
            bg_regime: BackgroundRegime::Flat,
            angle_deg: 0.0,
        };
        let block_b = LensTranslatedBlock {
            x0: 200.0,
            y0: 40.0,
            x1: 300.0,
            y1: 64.0,
            lines: vec![LensLineRect {
                x0: 200.0,
                y0: 40.0,
                x1: 300.0,
                y1: 64.0,
            }],
            original: "Cancel".to_string(),
            translated: "Discard every change".to_string(),
            line_count: 1,
            bg_rgb: [245, 245, 245],
            fg_rgb: [20, 20, 24],
            alignment: LensTextAlignment::Right,
            font_weight: LensFontWeight::Normal,
            bg_regime: BackgroundRegime::Flat,
            angle_deg: 0.0,
        };
        let fitted = fit_all_blocks(&dwrite, vec![block_a, block_b], &snap, monitor);
        assert_eq!(fitted.len(), 2);
        // No-op translations must skip erasure and leave original pixels untouched.
        assert!(is_noop_translation("it’s live", "it's live"));
        assert!(is_noop_translation("  @notjazii  ", "@notjazii"));
        assert!(!is_noop_translation("Hola mundo", "Hello world"));
        assert!(
            !fitted[0].paint_rect.intersects(fitted[1].paint_rect),
            "adjacent expanded blocks must never overlap: {:?} vs {:?}",
            fitted[0].paint_rect,
            fitted[1].paint_rect
        );

        // Finding #10: when Step 1/2 shrinks below 0.78 * max_font inside a narrow box with
        // generous free clearance, Step 3 expansion should produce a strictly larger font.
        let narrow = LensTranslatedBlock {
            x0: 40.0,
            y0: 120.0,
            x1: 120.0,
            y1: 152.0,
            lines: vec![LensLineRect {
                x0: 40.0,
                y0: 120.0,
                x1: 120.0,
                y1: 152.0,
            }],
            original: "Edit".to_string(),
            translated: "Configuration".to_string(),
            line_count: 1,
            bg_rgb: [245, 245, 245],
            fg_rgb: [20, 20, 24],
            alignment: LensTextAlignment::Left,
            font_weight: LensFontWeight::Normal,
            bg_regime: BackgroundRegime::Flat,
            angle_deg: 0.0,
        };
        let narrow_fitted = fit_all_blocks(&dwrite, vec![narrow], &snap, monitor);
        let run = &narrow_fitted[0].runs[0];
        assert!(
            narrow_fitted[0].paint_rect.width() > 80.5,
            "expected clearance expansion for shrunk label, got width {}",
            narrow_fitted[0].paint_rect.width()
        );
        assert!(
            run.font_size >= 18.0,
            "expected expanded font_size >= 18.0, got {}",
            run.font_size
        );
        // Verify symmetric vertical centering & non-clipping maxHeight.
        let (tw, th) = measure_layout(&run.layout);
        let max_w = unsafe { run.layout.GetMaxWidth() };
        let max_h = unsafe { run.layout.GetMaxHeight() };
        assert!(max_w >= tw - 1e-3, "max_w {max_w} < tw {tw}");
        assert!(max_h >= th - 1e-3, "max_h {max_h} < th {th}");
        assert!((run.text_y - (run.rect.top + (run.rect.height() - th) * 0.5)).abs() < 1e-3);

        drop(fitted);
        drop(narrow_fitted);
        drop(dwrite);
        crate::d2d_shared::release_thread_d2d_factories();
    }

    #[test]
    fn snapshot_validation_sampling_and_selection_normalization_guard_overflows() {
        let too_wide = OverlaySnapshot {
            origin_x: 0,
            origin_y: 0,
            width: (i32::MAX as u32) + 1,
            height: 1,
            bgra: Vec::new(),
        };
        assert!(validate_snapshot(&too_wide).is_err());

        let too_tall = OverlaySnapshot {
            origin_x: 0,
            origin_y: 0,
            width: 1,
            height: u32::MAX,
            bgra: Vec::new(),
        };
        assert!(validate_snapshot(&too_tall).is_err());

        let snap = OverlaySnapshot {
            origin_x: -500,
            origin_y: -300,
            width: 64,
            height: 48,
            bgra: vec![0x80; 64 * 48 * 4],
        };
        assert!(validate_snapshot(&snap).is_ok());

        assert_eq!(sample_snapshot_rgb(&snap, i32::MIN, 0), None);
        assert_eq!(sample_snapshot_rgb(&snap, 0, i32::MIN), None);
        assert_eq!(sample_snapshot_rgb(&snap, i32::MAX, i32::MAX), None);
        assert_eq!(sample_snapshot_rgb(&snap, 63, 47), Some([0x80, 0x80, 0x80]));

        let extreme = normalize_selection((i32::MIN, i32::MIN), (i32::MAX, i32::MAX), &snap);
        assert_eq!(
            extreme,
            SelectionRect {
                x: 0,
                y: 0,
                width: 64,
                height: 48,
            }
        );

        let clamped_init =
            normalize_initial_selection((-100, -50, u32::MAX, u32::MAX), &snap).unwrap();
        assert_eq!(
            clamped_init,
            SelectionRect {
                x: 0,
                y: 0,
                width: 64,
                height: 48,
            }
        );
        assert!(normalize_initial_selection((10, 10, 4, 20), &snap).is_none());
        assert!(normalize_initial_selection((1000, 1000, 50, 50), &snap).is_none());
    }
}

#[cfg(test)]
mod prop_tests {
    use super::*;
    use proptest::prelude::*;

    fn arb_extreme_i32() -> impl Strategy<Value = i32> {
        prop_oneof![
            4 => -4_000i32..=4_000i32,
            1 => Just(0i32),
            1 => Just(i32::MIN),
            1 => Just(i32::MAX),
            2 => any::<i32>(),
        ]
    }

    fn arb_extreme_u32() -> impl Strategy<Value = u32> {
        prop_oneof![
            4 => 0u32..=2_000u32,
            1 => Just(0u32),
            1 => Just(MIN_SELECTION_PX.saturating_sub(1)),
            1 => Just(MIN_SELECTION_PX),
            1 => Just(i32::MAX as u32),
            1 => Just(u32::MAX),
            2 => any::<u32>(),
        ]
    }

    fn arb_extreme_f32() -> impl Strategy<Value = f32> {
        prop_oneof![
            4 => -4_000.0f32..=4_000.0f32,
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

    fn arb_rect_f() -> impl Strategy<Value = RectF> {
        (
            arb_extreme_f32(),
            arb_extreme_f32(),
            arb_extreme_f32(),
            arb_extreme_f32(),
        )
            .prop_map(|(left, top, right, bottom)| RectF {
                left,
                top,
                right,
                bottom,
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            failure_persistence: None,
            cases: 512,
            ..ProptestConfig::default()
        })]

        #[test]
        fn normalize_selection_clamps_within_snapshot_bounds(
            origin_x in arb_extreme_i32(),
            origin_y in arb_extreme_i32(),
            snap_w in arb_extreme_u32(),
            snap_h in arb_extreme_u32(),
            sx in arb_extreme_i32(),
            sy in arb_extreme_i32(),
            ex in arb_extreme_i32(),
            ey in arb_extreme_i32(),
        ) {
            let snap = OverlaySnapshot {
                origin_x,
                origin_y,
                width: snap_w,
                height: snap_h,
                bgra: Vec::new(),
            };
            let fwd = normalize_selection((sx, sy), (ex, ey), &snap);
            let rev = normalize_selection((ex, ey), (sx, sy), &snap);
            prop_assert_eq!(fwd, rev);
            prop_assert!(fwd.x >= 0);
            prop_assert!(fwd.y >= 0);
            prop_assert!(u64::from(fwd.x as u32) + u64::from(fwd.width) <= u64::from(snap_w));
            prop_assert!(u64::from(fwd.y as u32) + u64::from(fwd.height) <= u64::from(snap_h));
        }

        #[test]
        fn normalize_initial_selection_respects_min_size_and_bounds(
            origin_x in arb_extreme_i32(),
            origin_y in arb_extreme_i32(),
            snap_w in arb_extreme_u32(),
            snap_h in arb_extreme_u32(),
            sx in arb_extreme_i32(),
            sy in arb_extreme_i32(),
            sw in arb_extreme_u32(),
            sh in arb_extreme_u32(),
        ) {
            let snap = OverlaySnapshot {
                origin_x,
                origin_y,
                width: snap_w,
                height: snap_h,
                bgra: Vec::new(),
            };
            let res = normalize_initial_selection((sx, sy, sw, sh), &snap);
            if snap_w < MIN_SELECTION_PX || snap_h < MIN_SELECTION_PX {
                prop_assert!(res.is_none());
            }
            if let Some(rect) = res {
                prop_assert!(rect.width >= MIN_SELECTION_PX);
                prop_assert!(rect.height >= MIN_SELECTION_PX);
                prop_assert!(rect.x >= 0);
                prop_assert!(rect.y >= 0);
                prop_assert!(u64::from(rect.x as u32) + u64::from(rect.width) <= u64::from(snap_w));
                prop_assert!(u64::from(rect.y as u32) + u64::from(rect.height) <= u64::from(snap_h));
            }
        }

        #[test]
        fn expand_pill_rect_is_always_finite_and_ordered(
            orig in arb_rect_f(),
            target_w in arb_extreme_f32(),
            target_h in arb_extreme_f32(),
            monitor in arb_rect_f(),
        ) {
            let out = expand_pill_rect(orig, target_w, target_h, monitor);
            prop_assert!(out.left.is_finite());
            prop_assert!(out.top.is_finite());
            prop_assert!(out.right.is_finite());
            prop_assert!(out.bottom.is_finite());
            prop_assert!(out.left <= out.right);
            prop_assert!(out.top <= out.bottom);
        }

        #[test]
        fn expand_pill_rect_stays_within_valid_monitor(
            mon_l in -10_000.0f32..=10_000.0f32,
            mon_t in -10_000.0f32..=10_000.0f32,
            mon_w in 40.0f32..=4_000.0f32,
            mon_h in 40.0f32..=4_000.0f32,
            orig in arb_rect_f(),
            target_w in arb_extreme_f32(),
            target_h in arb_extreme_f32(),
        ) {
            let monitor = RectF {
                left: mon_l,
                top: mon_t,
                right: mon_l + mon_w,
                bottom: mon_t + mon_h,
            };
            let out = expand_pill_rect(orig, target_w, target_h, monitor);
            prop_assert!(out.left >= monitor.left + 4.0 - 1e-2);
            prop_assert!(out.right <= monitor.right - 4.0 + 1e-2);
            prop_assert!(out.top >= monitor.top + 4.0 - 1e-2);
            prop_assert!(out.bottom <= monitor.bottom - 4.0 + 1e-2);
            prop_assert!(out.left <= out.right);
            prop_assert!(out.top <= out.bottom);
        }

        #[test]
        fn sample_block_colors_never_panics_on_extreme_coords_and_dims(
            origin_x in arb_extreme_i32(),
            origin_y in arb_extreme_i32(),
            snap_w in prop_oneof![
                5 => 0u32..=32u32,
                1 => Just(i32::MAX as u32),
                1 => Just(u32::MAX),
            ],
            snap_h in prop_oneof![
                5 => 0u32..=32u32,
                1 => Just(i32::MAX as u32),
                1 => Just(u32::MAX),
            ],
            fill_byte in any::<u8>(),
            x0 in arb_extreme_f32(),
            y0 in arb_extreme_f32(),
            x1 in arb_extreme_f32(),
            y1 in arb_extreme_f32(),
        ) {
            let bgra = if snap_w <= 32 && snap_h <= 32 {
                vec![fill_byte; (snap_w as usize) * (snap_h as usize) * 4]
            } else {
                Vec::new()
            };
            let snap = OverlaySnapshot {
                origin_x,
                origin_y,
                width: snap_w,
                height: snap_h,
                bgra,
            };
            let (bg, fg) = sample_block_colors(&snap, x0, y0, x1, y1);
            prop_assert!(wcag_contrast_ratio(bg, fg) >= 4.0);
        }
    }
}
