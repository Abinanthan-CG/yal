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

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::{
    Common::D2D1_COLOR_F, ID2D1Bitmap, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_DRAW_TEXT_OPTIONS_CLIP,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_LEADING,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, VIRTUAL_KEY, VK_C, VK_ESCAPE, VK_F, VK_O, VK_R, VK_RETURN,
    VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, IsWindow, KillTimer,
    LoadCursorW, PostMessageW, SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos, GWLP_USERDATA,
    IDC_ARROW, IDC_CROSS, IDC_HAND, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP,
    WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_NULL, WM_PAINT,
    WM_RBUTTONDOWN, WM_SETCURSOR, WM_SYSKEYDOWN, WM_TIMER, WNDCLASS_STYLES, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows_numerics::{Matrix3x2, Vector2};

use crate::capture_overlay::OverlaySnapshot;
use crate::d2d_shared::{
    create_text_format as d2d_create_format, d2d_rect, d2d_rounded, end_draw_ok, measure_layout,
    rgba_f, DipRect, FONT_FAMILY,
};
use crate::theme::Color;
use crate::win32_host::{
    active_overlay_monitor_bounds, catch_wnd_proc, create_overlay_target_and_bitmap,
    extract_nccreate_userdata, initial_overlay_cursor, normalize_selection_rect,
    paint_dim_outside_selection, register_window_class, restore_previous_foreground,
    run_modal_overlay_loop, sample_snapshot_rgb, set_dpi_aware, unpack_lparam_xy,
    validate_overlay_snapshot, MonitorBounds, SelectionRect,
};

type RectF = DipRect;

const WM_APP_LENS_RESULT: u32 = 0x8051;
const TIMER_PULSE: usize = 1;
const TIMER_STATUS_CLEAR: usize = 2;
const MIN_SELECTION_PX: u32 = 8;
const MONITOR_MARGIN_PX: f32 = 14.0;
const MIN_FIT_FONT_PX: f32 = 11.0;
const MAX_FIT_FONT_PX: f32 = 52.0;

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
    pub original: String,
    pub translated: String,
    pub line_count: usize,
    pub bg_rgb: [u8; 3],
    pub fg_rgb: [u8; 3],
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

struct FittedBlock {
    block: LensTranslatedBlock,
    paint_rect: RectF,
    tight: bool,
    layout: Option<IDWriteTextLayout>,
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
        error: Option<String>,
        provider_label: String,
    },
}

struct LensGraphics {
    target: ID2D1HwndRenderTarget,
    bitmap: ID2D1Bitmap,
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
            paint_lens_overlay(&mut *state_ptr);
        },
        Err(err) => {
            unsafe {
                finish_lens_overlay(state_ptr, LensOverlayResult::Closed);
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(hwnd);
                }
                drop(Box::from_raw(state_ptr));
            }
            return Err(err);
        }
    }

    unsafe {
        run_modal_overlay_loop(hwnd, snapshot, &(*state_ptr).finished);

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
    let _ = SetTimer(Some(state.hwnd), TIMER_PULSE, 40, None);

    let worker_cb = Arc::clone(&state.worker_cb);
    let pending = Arc::clone(&state.pending_outcomes);
    let live_hwnd = Arc::clone(&state.live_hwnd);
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
    let _ = InvalidateRect(Some(state.hwnd), None, false);
}

unsafe fn start_capture_translate(state_ptr: *mut LensOverlayState, selection: SelectionRect) {
    let (abs_x, abs_y) = {
        let snap = (*state_ptr).snapshot();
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

unsafe fn handle_worker_result(state_ptr: *mut LensOverlayState) {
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
    let Some((selection, outcome)) = matched else {
        return;
    };

    let _ = KillTimer(Some(state.hwnd), TIMER_PULSE);

    let snap = state.snapshot();
    let mon = active_overlay_monitor_bounds(
        snap,
        (
            selection.x.saturating_add((selection.width / 2) as i32),
            selection.y.saturating_add((selection.height / 2) as i32),
        ),
    )
    .to_rect_f();

    let mut fitted = Vec::with_capacity(outcome.blocks.len());
    if let Some(gfx) = state.graphics.as_ref() {
        for block in outcome.blocks {
            fitted.push(fit_block_layout(&gfx.dwrite, block, mon));
        }
    } else {
        for block in outcome.blocks {
            let paint_rect = RectF::new(block.x0, block.y0, block.x1, block.y1);
            fitted.push(FittedBlock {
                block,
                paint_rect,
                tight: false,
                layout: None,
            });
        }
    }

    state.provider_label = outcome.provider_label;
    if let Some(idx) = state
        .target_languages
        .iter()
        .position(|t| t.code.eq_ignore_ascii_case(&outcome.target_code))
    {
        state.target_index = idx;
    }

    if fitted.is_empty() && outcome.error.is_none() {
        flash_status(state, "No text detected in region — press R to try again");
    }

    state.phase = LensPhase::Translated {
        selection,
        blocks: fitted,
        hovered: None,
        peeking_original: false,
        error: outcome.error,
        provider_label: state.provider_label.clone(),
    };
    let _ = InvalidateRect(Some(state.hwnd), None, false);
}

unsafe fn flash_status(state: &mut LensOverlayState, msg: impl Into<String>) {
    state.status_flash = Some(msg.into());
    let _ = SetTimer(Some(state.hwnd), TIMER_STATUS_CLEAR, 1600, None);
    let _ = InvalidateRect(Some(state.hwnd), None, false);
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
        *state.live_hwnd.lock().unwrap_or_else(|e| e.into_inner()) = None;
        (state.hwnd, state.previous_foreground)
    };
    let _ = KillTimer(Some(hwnd), TIMER_PULSE);
    let _ = KillTimer(Some(hwnd), TIMER_STATUS_CLEAR);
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
            paint_lens_overlay(&mut *state_ptr);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let state = &*state_ptr;
            let cursor_id = if state.hovered_button.is_some() {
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
            let state = &mut *state_ptr;
            if wparam.0 == TIMER_PULSE {
                let _ = InvalidateRect(Some(hwnd), None, false);
            } else if wparam.0 == TIMER_STATUS_CLEAR {
                let _ = KillTimer(Some(hwnd), TIMER_STATUS_CLEAR);
                state.status_flash = None;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = unpack_lparam_xy(lparam);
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
            let state = &mut *state_ptr;
            if let LensPhase::Selecting { drag_start, .. } = &mut state.phase {
                if drag_start.take().is_some() {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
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
                    let state = &mut *state_ptr;
                    if let LensPhase::Translated {
                        peeking_original, ..
                    } = &mut state.phase
                    {
                        if !*peeking_original {
                            *peeking_original = true;
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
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
                let state = &mut *state_ptr;
                if let LensPhase::Translated {
                    peeking_original, ..
                } = &mut state.phase
                {
                    if *peeking_original {
                        *peeking_original = false;
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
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
                Ok(()) => flash_status(&mut *cur_ptr, ok_msg),
                Err(err) => flash_status(&mut *cur_ptr, format!("Copy failed: {err}")),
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
            let state = &mut *state_ptr;
            let _ = KillTimer(Some(state.hwnd), TIMER_PULSE);
            state.phase = LensPhase::Selecting {
                drag_start: None,
                drag_current: state.cursor,
            };
            let _ = InvalidateRect(Some(state.hwnd), None, false);
        }
        ToolbarHit::Close => finish_lens_overlay(state_ptr, LensOverlayResult::Closed),
    }
}

unsafe fn copy_all_and_close(state_ptr: *mut LensOverlayState) {
    let copy_job = {
        let state = &mut *state_ptr;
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
            flash_status(state, "Nothing to copy");
            return;
        }
        (
            state.hwnd,
            blocks.len(),
            state.active_target().label.clone(),
            Arc::clone(&state.copy_cb),
            joined,
        )
    };
    let (hwnd, count, target_label, cb, joined) = copy_job;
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
        Err(err) => flash_status(&mut *cur_ptr, format!("Copy failed: {err}")),
    }
}

fn paint_lens_overlay(state: &mut LensOverlayState) {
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
        return;
    };
    let full = d2d_rect(0.0, 0.0, snap.width as f32, snap.height as f32);

    unsafe {
        gfx.target.BeginDraw();
        gfx.target.SetTransform(&Matrix3x2::identity());
        gfx.target
            .SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        gfx.target.DrawBitmap(
            &gfx.bitmap,
            Some(&full),
            1.0,
            D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            None,
        );
    }

    let (fw, fh) = (snap.width as f32, snap.height as f32);
    let new_buttons = match &state.phase {
        LensPhase::Selecting {
            drag_start,
            drag_current,
        } => {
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
                    paint_selection_frame(gfx, r, rgba_f(94, 158, 255, 1.0));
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
            paint_dim_outside_selection(
                &gfx.target,
                &gfx.brush,
                fw,
                fh,
                Some(*selection),
                rgba_f(8, 10, 16, 0.42),
            );
            let phase = (started_at.elapsed().as_secs_f32() * 4.5).sin() * 0.5 + 0.5;
            paint_selection_frame(gfx, *selection, rgba_f(94, 158, 255, 0.55 + 0.45 * phase));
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
            error,
            provider_label,
        } => {
            paint_dim_outside_selection(
                &gfx.target,
                &gfx.brush,
                fw,
                fh,
                Some(*selection),
                rgba_f(8, 10, 16, 0.28),
            );
            paint_selection_frame(gfx, *selection, rgba_f(94, 158, 255, 0.72));

            if !*peeking_original {
                for (idx, fb) in blocks.iter().enumerate() {
                    paint_translated_block(gfx, fb, *hovered == Some(idx));
                }
                if let Some(hov_idx) = *hovered {
                    if let Some(fb) = blocks.get(hov_idx) {
                        if fb.tight {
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
        if let Ok(fresh) = LensGraphics::new(state.hwnd, snap) {
            state.graphics = Some(fresh);
            unsafe {
                let _ = InvalidateRect(Some(state.hwnd), None, false);
            }
        }
    }
}

fn paint_selection_frame(gfx: &LensGraphics, r: SelectionRect, color: D2D1_COLOR_F) {
    let w_i32 = i32::try_from(r.width).unwrap_or(i32::MAX);
    let h_i32 = i32::try_from(r.height).unwrap_or(i32::MAX);
    let rect = d2d_rect(
        r.x as f32 + 0.5,
        r.y as f32 + 0.5,
        r.x.saturating_add(w_i32) as f32 - 0.5,
        r.y.saturating_add(h_i32) as f32 - 0.5,
    );
    unsafe {
        gfx.target.DrawRectangle(&rect, gfx.brush(color), 2.0, None);
    }
}

fn paint_translated_block(gfx: &LensGraphics, fb: &FittedBlock, hovered: bool) {
    let [br, bg, bb] = fb.block.bg_rgb;
    let [fr, fg, fb_ch] = fb.block.fg_rgb;
    let rr = fb.paint_rect.to_rounded(4.5);

    unsafe {
        gfx.target
            .FillRoundedRectangle(&rr, gfx.brush(rgba_f(br, bg, bb, 0.97)));

        let border_color = if hovered {
            rgba_f(94, 158, 255, 0.98)
        } else if Color::rgb(br, bg, bb).relative_luminance() > 0.5 {
            rgba_f(15, 23, 42, 0.16)
        } else {
            rgba_f(255, 255, 255, 0.14)
        };
        gfx.target.DrawRoundedRectangle(
            &rr,
            gfx.brush(border_color),
            if hovered { 2.0 } else { 1.0 },
            None,
        );

        if let Some(layout) = fb.layout.as_ref() {
            gfx.target.DrawTextLayout(
                Vector2 {
                    X: fb.paint_rect.left + 4.0,
                    Y: fb.paint_rect.top + 2.0,
                },
                layout,
                gfx.brush(rgba_f(fr, fg, fb_ch, 1.0)),
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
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

fn fit_block_layout(
    dwrite: &IDWriteFactory,
    block: LensTranslatedBlock,
    monitor: RectF,
) -> FittedBlock {
    let display_text = if block.translated.trim().is_empty() {
        block.original.as_str()
    } else {
        block.translated.as_str()
    };
    let orig_w = (block.x1 - block.x0).max(20.0);
    let orig_h = (block.y1 - block.y0).max(16.0);
    let est_lines = block.line_count.max(1) as f32;
    let max_font = ((orig_h / est_lines) * 0.84).clamp(MIN_FIT_FONT_PX, MAX_FIT_FONT_PX);

    let (pad_x, pad_y) = (8.0f32, 4.0f32);
    let (mut lo, mut hi) = (MIN_FIT_FONT_PX, max_font);
    let mut best_font = MIN_FIT_FONT_PX;
    let mut best_layout: Option<IDWriteTextLayout> = None;
    let mut fits_original = false;

    for _ in 0..8 {
        let mid = 0.5 * (lo + hi);
        if let Ok(fmt) = create_text_format(
            dwrite,
            mid,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            true,
        ) {
            if let Ok(layout) = create_text_layout(
                dwrite,
                &fmt,
                display_text,
                (orig_w - pad_x).max(12.0),
                2000.0,
            ) {
                let (tw, th) = measure_layout(&layout);
                if tw <= orig_w - pad_x + 1.0 && th <= orig_h - pad_y + 2.0 {
                    fits_original = true;
                    best_font = mid;
                    best_layout = Some(layout);
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
        }
    }

    if fits_original {
        let paint_rect = RectF::new(
            (block.x0 - 2.0).max(monitor.left),
            (block.y0 - 1.0).max(monitor.top),
            (block.x1 + 2.0).min(monitor.right),
            (block.y1 + 1.0).min(monitor.bottom),
        );
        return FittedBlock {
            block,
            paint_rect,
            tight: best_font <= 12.0,
            layout: best_layout,
        };
    }

    let font_size = (orig_h / est_lines * 0.65).clamp(MIN_FIT_FONT_PX, 15.0);
    let max_expand_w = (orig_w * 2.2)
        .max(140.0)
        .min(orig_w.max(460.0))
        .min((monitor.width() - 24.0).max(40.0));
    let mut final_layout = None;
    let (mut req_w, mut req_h) = (orig_w, orig_h);
    if let Ok(fmt) = create_text_format(
        dwrite,
        font_size,
        DWRITE_FONT_WEIGHT_MEDIUM,
        DWRITE_TEXT_ALIGNMENT_LEADING,
        true,
    ) {
        if let Ok(layout) = create_text_layout(
            dwrite,
            &fmt,
            display_text,
            (max_expand_w - pad_x).max(24.0),
            600.0,
        ) {
            let (tw, th) = measure_layout(&layout);
            req_w = (tw + pad_x + 2.0).max(orig_w);
            req_h = (th + pad_y + 2.0).max(orig_h);
            final_layout = Some(layout);
        }
    }

    let paint_rect = expand_pill_rect(
        RectF::new(block.x0, block.y0, block.x1, block.y1),
        req_w,
        req_h,
        monitor,
    );
    if let Some(ref layout) = final_layout {
        unsafe {
            let _ = layout.SetMaxWidth((paint_rect.width() - pad_x).max(1.0));
            let _ = layout.SetMaxHeight((paint_rect.height() - pad_y).max(1.0));
        }
    }
    FittedBlock {
        block,
        paint_rect,
        tight: true,
        layout: final_layout,
    }
}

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
        .find(|(_, fb)| fb.paint_rect.contains(x, y))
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

fn create_text_layout(
    dwrite: &IDWriteFactory,
    format: &IDWriteTextFormat,
    text: &str,
    max_w: f32,
    max_h: f32,
) -> Result<IDWriteTextLayout, String> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    unsafe { dwrite.CreateTextLayout(&wide, format, max_w.max(1.0), max_h.max(1.0)) }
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
                original: "a".to_string(),
                translated: "b".to_string(),
                line_count: 1,
                bg_rgb: [0, 0, 0],
                fg_rgb: [255, 255, 255],
            },
            paint_rect: RectF {
                left: x0,
                top: y0,
                right: x1,
                bottom: y1,
            },
            tight: false,
            layout: None,
        };
        let blocks = vec![mk(10.0, 10.0, 120.0, 50.0), mk(80.0, 20.0, 200.0, 60.0)];
        assert_eq!(hit_test_block(&blocks, 30.0, 30.0), Some(0));
        assert_eq!(hit_test_block(&blocks, 100.0, 35.0), Some(1));
        assert_eq!(hit_test_block(&blocks, 5.0, 5.0), None);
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
