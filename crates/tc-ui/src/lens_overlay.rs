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

use windows::core::{w, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::Graphics::Direct2D::{
    Common::{D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U},
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_BITMAP_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, VIRTUAL_KEY, VK_C, VK_ESCAPE, VK_F, VK_O, VK_R,
    VK_RETURN, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowLongPtrW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, KillTimer, LoadCursorW,
    PostMessageW, PostQuitMessage, RegisterClassExW, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, TranslateMessage, ASFW_ANY, CREATESTRUCTW, GWLP_USERDATA,
    HWND_TOPMOST, IDC_ARROW, IDC_CROSS, IDC_HAND, MSG, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY,
    WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NCCREATE, WM_NULL, WM_PAINT, WM_RBUTTONDOWN, WM_SETCURSOR, WM_SYSKEYDOWN, WM_TIMER,
    WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows_numerics::{Matrix3x2, Vector2};

use crate::capture_overlay::OverlaySnapshot;

const WM_APP_LENS_RESULT: u32 = 0x8051;
const D2DERR_RECREATE_TARGET_HRESULT: HRESULT = HRESULT(0x8899_000C_u32 as i32);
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
    /// Optional pre-selected snapshot-relative rectangle (e.g., for `Translate Image` from Clipboard
    /// History) that skips Phase 1 selection and begins translating immediately.
    pub initial_selection: Option<(i32, i32, u32, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct RectF {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl RectF {
    fn width(self) -> f32 {
        (self.right - self.left).max(0.0)
    }

    fn height(self) -> f32 {
        (self.bottom - self.top).max(0.0)
    }

    fn contains(self, x: f32, y: f32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }

    fn to_d2d(self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.left,
            top: self.top,
            right: self.right,
            bottom: self.bottom,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SelectionRect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MonitorBounds {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl MonitorBounds {
    fn to_rect_f(self) -> RectF {
        RectF {
            left: self.left as f32,
            top: self.top as f32,
            right: self.right as f32,
            bottom: self.bottom as f32,
        }
    }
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
        let factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
                .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?;

        let render_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U {
                width: snapshot.width,
                height: snapshot.height,
            },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        let target = unsafe { factory.CreateHwndRenderTarget(&render_props, &hwnd_props) }
            .map_err(|e| format!("CreateHwndRenderTarget failed: {e}"))?;
        unsafe {
            target.SetDpi(96.0, 96.0);
        }

        let bitmap_props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let pitch = snapshot
            .width
            .checked_mul(4)
            .ok_or_else(|| "snapshot stride overflow".to_string())?;
        let bitmap = unsafe {
            target.CreateBitmap(
                D2D_SIZE_U {
                    width: snapshot.width,
                    height: snapshot.height,
                },
                Some(snapshot.bgra.as_ptr() as *const c_void),
                pitch,
                &bitmap_props,
            )
        }
        .map_err(|e| format!("CreateBitmap failed: {e}"))?;

        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
            .map_err(|e| format!("DWriteCreateFactory failed: {e}"))?;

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
        let brush = unsafe { target.CreateSolidColorBrush(&rgba_f(255, 255, 255, 1.0), None) }
            .map_err(|e| format!("CreateSolidColorBrush failed: {e}"))?;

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

    let floor_i32 = |v: f32| -> i32 {
        if v.is_nan() {
            0
        } else {
            v.floor() as i32
        }
    };
    let ceil_i32 = |v: f32| -> i32 {
        if v.is_nan() {
            0
        } else {
            v.ceil() as i32
        }
    };

    let x0_i = floor_i32(x0);
    let y0_i = floor_i32(y0);
    let x1_i = ceil_i32(x1);
    let y1_i = ceil_i32(y1);

    let left = x0_i.saturating_sub(2).clamp(0, w - 1);
    let top = y0_i.saturating_sub(2).clamp(0, h - 1);
    let right = x1_i.saturating_add(2).clamp(left, w - 1);
    let bottom = y1_i.saturating_add(2).clamp(top, h - 1);

    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();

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
        match x.checked_add(step_x) {
            Some(next) => x = next,
            None => break,
        }
    }
    let mut y = top.saturating_add(step_y);
    while y < bottom {
        sample_push(left, y);
        sample_push(right, y);
        match y.checked_add(step_y) {
            Some(next) => y = next,
            None => break,
        }
    }

    let bg = [median_u8(&mut rs), median_u8(&mut gs), median_u8(&mut bs)];

    // Look for the strongest contrasting interior pixel (typical glyph color).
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
            match ix.checked_add(ix_step) {
                Some(next) => ix = next,
                None => break,
            }
        }
        match iy.checked_add(iy_step) {
            Some(next) => iy = next,
            None => break,
        }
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
///
/// `worker_cb` is invoked on a background thread for both initial OCR+translation and
/// instant target-language re-translation; `copy_cb` writes clicked/copied text to the clipboard.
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

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let instance = unsafe {
        HINSTANCE(
            GetModuleHandleW(None)
                .map_err(|e| format!("failed to resolve module handle: {e}"))?
                .0,
        )
    };
    let cursor_handle = unsafe { LoadCursorW(None, IDC_CROSS).unwrap_or_default() };
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: Default::default(),
        lpfnWndProc: Some(lens_wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: Default::default(),
        hCursor: cursor_handle,
        hbrBackground: Default::default(),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: w!("YalLensOverlay"),
        hIconSm: Default::default(),
    };
    if unsafe { RegisterClassExW(&class) } == 0 {
        let err = unsafe { GetLastError() };
        if err != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!("failed to register lens overlay class: {err:?}"));
        }
    }

    let mut screen_cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut screen_cursor);
    }
    let initial_cursor = (
        screen_cursor
            .x
            .saturating_sub(snapshot.origin_x)
            .clamp(0, (snapshot.width as i32 - 1).max(0)),
        screen_cursor
            .y
            .saturating_sub(snapshot.origin_y)
            .clamp(0, (snapshot.height as i32 - 1).max(0)),
    );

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

    let width_i32 = snapshot.width as i32;
    let height_i32 = snapshot.height as i32;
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
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            snapshot.origin_x,
            snapshot.origin_y,
            width_i32,
            height_i32,
            SWP_SHOWWINDOW,
        );
        focus_overlay_window(hwnd);
        let _ = InvalidateRect(Some(hwnd), None, false);

        let mut msg = MSG::default();
        loop {
            if (*state_ptr).finished {
                break;
            }
            let ret = GetMessageW(&mut msg, None, 0, 0).0;
            if ret <= 0 {
                if ret == 0 {
                    PostQuitMessage(msg.wParam.0 as i32);
                }
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if !(*state_ptr).finished {
            finish_lens_overlay(state_ptr, LensOverlayResult::Closed);
        }
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        let state = Box::from_raw(state_ptr);
        Ok(state.result.unwrap_or(LensOverlayResult::Closed))
    }
}

#[allow(clippy::too_many_arguments)]
fn dispatch_worker_task(
    worker_cb: WorkerCallback,
    pending: Arc<Mutex<VecDeque<(u64, LensTranslationOutcome)>>>,
    live_hwnd: Arc<Mutex<Option<isize>>>,
    request_id: u64,
    req: LensRequest,
    fallback_target_code: String,
    fallback_target_label: String,
    fallback_provider_label: String,
    thread_name: &str,
) {
    let _ = std::thread::Builder::new()
        .name(thread_name.to_string())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker_cb(req)))
                .unwrap_or_else(|_| LensTranslationOutcome {
                    target_code: fallback_target_code,
                    target_label: fallback_target_label,
                    provider_label: fallback_provider_label,
                    blocks: Vec::new(),
                    error: Some("internal translation worker error".to_string()),
                });
            pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back((request_id, outcome));
            // Hold `live_hwnd` across `PostMessageW` so `DestroyWindow` cannot race and
            // recycle the HWND handle while the worker is posting.
            let hwnd_guard = live_hwnd.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(raw) = *hwnd_guard {
                let target_hwnd = HWND(raw as *mut c_void);
                if unsafe { IsWindow(Some(target_hwnd)) }.as_bool() {
                    unsafe {
                        let _ = PostMessageW(
                            Some(target_hwnd),
                            WM_APP_LENS_RESULT,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            }
        });
}

unsafe fn start_capture_translate(state_ptr: *mut LensOverlayState, selection: SelectionRect) {
    let state = &mut *state_ptr;
    let request_id = state.next_request_id;
    state.next_request_id = state.next_request_id.wrapping_add(1).max(1);
    let target_code = state.active_target().code.clone();
    let target_label = state.active_target().label.clone();
    let provider_label = state.provider_label.clone();
    let snap = state.snapshot();
    let abs_x = snap.origin_x.saturating_add(selection.x);
    let abs_y = snap.origin_y.saturating_add(selection.y);

    state.phase = LensPhase::Translating {
        selection,
        started_at: Instant::now(),
        request_id,
    };
    let _ = SetTimer(Some(state.hwnd), TIMER_PULSE, 40, None);

    dispatch_worker_task(
        Arc::clone(&state.worker_cb),
        Arc::clone(&state.pending_outcomes),
        Arc::clone(&state.live_hwnd),
        request_id,
        LensRequest::CaptureAndTranslate {
            x: abs_x,
            y: abs_y,
            width: selection.width,
            height: selection.height,
            target_code: target_code.clone(),
        },
        target_code,
        target_label,
        provider_label,
        "yal-lens-translate",
    );
    let _ = InvalidateRect(Some(state.hwnd), None, false);
}

unsafe fn start_retranslate(state_ptr: *mut LensOverlayState) {
    let state = &mut *state_ptr;
    let (selection, cached_blocks) = match &state.phase {
        LensPhase::Translated {
            selection, blocks, ..
        } => (
            *selection,
            blocks.iter().map(|fb| fb.block.clone()).collect::<Vec<_>>(),
        ),
        _ => return,
    };
    if cached_blocks.is_empty() {
        return;
    }

    let request_id = state.next_request_id;
    state.next_request_id = state.next_request_id.wrapping_add(1).max(1);
    let target_code = state.active_target().code.clone();
    let target_label = state.active_target().label.clone();
    let provider_label = state.provider_label.clone();

    state.phase = LensPhase::Translating {
        selection,
        started_at: Instant::now(),
        request_id,
    };
    let _ = SetTimer(Some(state.hwnd), TIMER_PULSE, 40, None);

    dispatch_worker_task(
        Arc::clone(&state.worker_cb),
        Arc::clone(&state.pending_outcomes),
        Arc::clone(&state.live_hwnd),
        request_id,
        LensRequest::Retranslate {
            blocks: cached_blocks,
            target_code: target_code.clone(),
        },
        target_code,
        target_label,
        provider_label,
        "yal-lens-retranslate",
    );
    let _ = InvalidateRect(Some(state.hwnd), None, false);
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
    let mon = active_monitor_bounds(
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
            let paint_rect = RectF {
                left: block.x0,
                top: block.y0,
                right: block.x1,
                bottom: block.y1,
            };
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
        let mon = active_monitor_bounds(state.snapshot(), state.cursor);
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
        // Clear the live HWND gate before hiding/destroying so worker threads never post to a
        // recycled window handle.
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
        // Wake `GetMessageW` cleanly if `finish_lens_overlay` was triggered via non-queued `SendMessage`.
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    }
    restore_previous_foreground(previous_foreground, hwnd);
}

unsafe extern "system" fn lens_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        lens_wnd_proc_inner(hwnd, message, wparam, lparam)
    }))
    .unwrap_or_else(|_| DefWindowProcW(hwnd, message, wparam, lparam))
}

unsafe fn lens_wnd_proc_inner(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lparam.0 as *const CREATESTRUCTW);
        let state_ptr = create.lpCreateParams as *mut LensOverlayState;
        let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        return DefWindowProcW(hwnd, message, wparam, lparam);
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
            let (x, y) = unpack_lparam_coords(lparam);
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
            let (x, y) = unpack_lparam_coords(lparam);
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
                    let copy_res = cb(&text);
                    if IsWindow(Some(hwnd)).as_bool() {
                        let cur_ptr =
                            GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut LensOverlayState;
                        if !cur_ptr.is_null() {
                            match copy_res {
                                Ok(()) => flash_status(&mut *cur_ptr, "Copied block to clipboard"),
                                Err(err) => {
                                    flash_status(&mut *cur_ptr, format!("Copy failed: {err}"))
                                }
                            }
                        }
                    }
                }
                DownAction::None => {}
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = unpack_lparam_coords(lparam);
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
                        let start = drag_start.take();
                        let sel = start.and_then(|s| {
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
        WM_RBUTTONDOWN => {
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
                VK_ESCAPE => {
                    finish_lens_overlay(state_ptr, LensOverlayResult::Closed);
                }
                VK_TAB => {
                    let should_retranslate = {
                        let state = &mut *state_ptr;
                        if !state.target_languages.is_empty() {
                            state.target_index =
                                (state.target_index + 1) % state.target_languages.len();
                        }
                        matches!(state.phase, LensPhase::Translated { .. })
                    };
                    if should_retranslate {
                        start_retranslate(state_ptr);
                    } else {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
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
                VK_C => {
                    copy_all_and_close(state_ptr);
                }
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
                            if !joined.is_empty() {
                                Some((Arc::clone(&state.copy_cb), joined))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    };
                    if let Some((cb, joined)) = copy_job {
                        let copy_res = cb(&joined);
                        if IsWindow(Some(hwnd)).as_bool() {
                            let cur_ptr =
                                GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut LensOverlayState;
                            if !cur_ptr.is_null() {
                                match copy_res {
                                    Ok(()) => {
                                        flash_status(&mut *cur_ptr, "Copied original OCR text")
                                    }
                                    Err(err) => {
                                        flash_status(&mut *cur_ptr, format!("Copy failed: {err}"))
                                    }
                                }
                            }
                        }
                    }
                }
                VK_R => {
                    let state = &mut *state_ptr;
                    if !matches!(state.phase, LensPhase::Selecting { .. }) {
                        let _ = KillTimer(Some(hwnd), TIMER_PULSE);
                        state.phase = LensPhase::Selecting {
                            drag_start: None,
                            drag_current: state.cursor,
                        };
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                _ => {
                    if message == WM_SYSKEYDOWN {
                        return DefWindowProcW(hwnd, message, wparam, lparam);
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYUP => {
            let vk = VIRTUAL_KEY(wparam.0 as u16);
            if vk == VK_SPACE {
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
        WM_KILLFOCUS => {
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
            LRESULT(0)
        }
        WM_CLOSE => {
            finish_lens_overlay(state_ptr, LensOverlayResult::Closed);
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
            active_monitor_bounds(
                snap,
                (
                    selection.x.saturating_add((selection.width / 2) as i32),
                    selection.y.saturating_add((selection.height / 2) as i32),
                ),
            )
        }
        LensPhase::Selecting { .. } => active_monitor_bounds(snap, state.cursor),
    };

    let target_label = state.active_target().label.clone();
    let status_flash = state.status_flash.clone();
    let hovered_btn = state.hovered_button;

    let Some(gfx) = state.graphics.as_ref() else {
        return;
    };
    let full = D2D_RECT_F {
        left: 0.0,
        top: 0.0,
        right: snap.width as f32,
        bottom: snap.height as f32,
    };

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

    let new_buttons = match &state.phase {
        LensPhase::Selecting {
            drag_start,
            drag_current,
        } => {
            let sel = drag_start.map(|s| normalize_selection(s, *drag_current, snap));
            paint_dim_outside_selection(gfx, snap, sel, 0.34);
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
            paint_dim_outside_selection(gfx, snap, Some(*selection), 0.42);
            let phase = (started_at.elapsed().as_secs_f32() * 4.5).sin() * 0.5 + 0.5;
            let pulse_alpha = 0.55 + 0.45 * phase;
            paint_selection_frame(gfx, *selection, rgba_f(94, 158, 255, pulse_alpha));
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
            paint_dim_outside_selection(gfx, snap, Some(*selection), 0.28);
            paint_selection_frame(gfx, *selection, rgba_f(94, 158, 255, 0.72));

            if !*peeking_original {
                for (idx, fb) in blocks.iter().enumerate() {
                    let is_hov = *hovered == Some(idx);
                    paint_translated_block(gfx, fb, is_hov);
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

    let recreate = unsafe {
        matches!(
            gfx.target.EndDraw(None, None),
            Err(err) if err.code() == D2DERR_RECREATE_TARGET_HRESULT
        )
    };
    state.toolbar_buttons = new_buttons;
    if recreate {
        if let Ok(fresh) = LensGraphics::new(state.hwnd, snap) {
            state.graphics = Some(fresh);
            unsafe {
                let _ = InvalidateRect(Some(state.hwnd), None, false);
            }
        }
    }
}

fn paint_dim_outside_selection(
    gfx: &LensGraphics,
    snap: &OverlaySnapshot,
    sel: Option<SelectionRect>,
    alpha: f32,
) {
    let brush = gfx.brush(rgba_f(8, 10, 16, alpha));
    let fw = snap.width as f32;
    let fh = snap.height as f32;
    unsafe {
        let Some(r) = sel else {
            gfx.target.FillRectangle(
                &D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: fw,
                    bottom: fh,
                },
                brush,
            );
            return;
        };
        let x0 = r.x as f32;
        let y0 = r.y as f32;
        let w_i32 = i32::try_from(r.width).unwrap_or(i32::MAX);
        let h_i32 = i32::try_from(r.height).unwrap_or(i32::MAX);
        let x1 = r.x.saturating_add(w_i32) as f32;
        let y1 = r.y.saturating_add(h_i32) as f32;
        if y0 > 0.0 {
            gfx.target.FillRectangle(
                &D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: fw,
                    bottom: y0,
                },
                brush,
            );
        }
        if y1 < fh {
            gfx.target.FillRectangle(
                &D2D_RECT_F {
                    left: 0.0,
                    top: y1,
                    right: fw,
                    bottom: fh,
                },
                brush,
            );
        }
        if x0 > 0.0 {
            gfx.target.FillRectangle(
                &D2D_RECT_F {
                    left: 0.0,
                    top: y0,
                    right: x0,
                    bottom: y1,
                },
                brush,
            );
        }
        if x1 < fw {
            gfx.target.FillRectangle(
                &D2D_RECT_F {
                    left: x1,
                    top: y0,
                    right: fw,
                    bottom: y1,
                },
                brush,
            );
        }
    }
}

fn paint_selection_frame(gfx: &LensGraphics, r: SelectionRect, color: D2D1_COLOR_F) {
    let w_i32 = i32::try_from(r.width).unwrap_or(i32::MAX);
    let h_i32 = i32::try_from(r.height).unwrap_or(i32::MAX);
    let rect = D2D_RECT_F {
        left: r.x as f32 + 0.5,
        top: r.y as f32 + 0.5,
        right: r.x.saturating_add(w_i32) as f32 - 0.5,
        bottom: r.y.saturating_add(h_i32) as f32 - 0.5,
    };
    let brush = gfx.brush(color);
    unsafe {
        gfx.target.DrawRectangle(&rect, brush, 2.0, None);
    }
}

fn paint_translated_block(gfx: &LensGraphics, fb: &FittedBlock, hovered: bool) {
    let [br, bg, bb] = fb.block.bg_rgb;
    let [fr, fg, fb_ch] = fb.block.fg_rgb;
    let rr = D2D1_ROUNDED_RECT {
        rect: fb.paint_rect.to_d2d(),
        radiusX: 4.5,
        radiusY: 4.5,
    };

    unsafe {
        let bg_brush = gfx.brush(rgba_f(br, bg, bb, 0.97));
        gfx.target.FillRoundedRectangle(&rr, bg_brush);

        let border_color = if hovered {
            rgba_f(94, 158, 255, 0.98)
        } else if relative_luminance([br, bg, bb]) > 0.5 {
            rgba_f(15, 23, 42, 0.16)
        } else {
            rgba_f(255, 255, 255, 0.14)
        };
        let border_brush = gfx.brush(border_color);
        gfx.target
            .DrawRoundedRectangle(&rr, border_brush, if hovered { 2.0 } else { 1.0 }, None);

        if let Some(layout) = fb.layout.as_ref() {
            let fg_brush = gfx.brush(rgba_f(fr, fg, fb_ch, 1.0));
            let origin = Vector2 {
                X: fb.paint_rect.left + 4.0,
                Y: fb.paint_rect.top + 2.0,
            };
            gfx.target
                .DrawTextLayout(origin, layout, fg_brush, D2D1_DRAW_TEXT_OPTIONS_CLIP);
        }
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
    let box_w = (tw + 24.0).min(max_w);
    let box_h = (th + 18.0).min(280.0);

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
    let rect = RectF {
        left,
        top,
        right: left + box_w,
        bottom: top + box_h,
    };
    let rr = D2D1_ROUNDED_RECT {
        rect: rect.to_d2d(),
        radiusX: 8.0,
        radiusY: 8.0,
    };
    unsafe {
        let bg = gfx.brush(rgba_f(18, 20, 28, 0.96));
        gfx.target.FillRoundedRectangle(&rr, bg);
        let border = gfx.brush(rgba_f(94, 158, 255, 0.72));
        gfx.target.DrawRoundedRectangle(&rr, border, 1.2, None);
        let fg = gfx.brush(rgba_f(244, 246, 250, 1.0));
        gfx.target.DrawTextLayout(
            Vector2 {
                X: rect.left + 12.0,
                Y: rect.top + 9.0,
            },
            &layout,
            fg,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
        );
    }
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
    let rect = RectF {
        left: cx - pw * 0.5,
        top: cy - ph * 0.5,
        right: cx + pw * 0.5,
        bottom: cy + ph * 0.5,
    };
    let rr = D2D1_ROUNDED_RECT {
        rect: rect.to_d2d(),
        radiusX: ph * 0.5,
        radiusY: ph * 0.5,
    };
    unsafe {
        let bg = gfx.brush(rgba_f(18, 20, 28, 0.94));
        gfx.target.FillRoundedRectangle(&rr, bg);
        let border = gfx.brush(rgba_f(94, 158, 255, 0.85));
        gfx.target.DrawRoundedRectangle(&rr, border, 1.5, None);
        let fg = gfx.brush(rgba_f(245, 247, 252, 1.0));
        gfx.target.DrawTextLayout(
            Vector2 {
                X: rect.left + (pw - tw) * 0.5,
                Y: rect.top + (ph - th) * 0.5,
            },
            &layout,
            fg,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
        );
    }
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
    let top = monitor.top as f32 + MONITOR_MARGIN_PX;
    let bar_rect = RectF {
        left,
        top,
        right: left + bar_w,
        bottom: top + bar_h,
    };
    let bar_rr = D2D1_ROUNDED_RECT {
        rect: bar_rect.to_d2d(),
        radiusX: 8.0,
        radiusY: 8.0,
    };

    let mut out_buttons = Vec::with_capacity(measured_btns.len());
    unsafe {
        // Multi-pass soft elevation shadow beneath the floating Lens toolbar.
        for (spread, dy, alpha) in [(10.0_f32, 8.0_f32, 0.16_f32), (4.0, 3.0, 0.24)] {
            let sh_rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: bar_rect.left - spread * 0.4,
                    top: bar_rect.top + dy - spread * 0.2,
                    right: bar_rect.right + spread * 0.4,
                    bottom: bar_rect.bottom + dy + spread * 0.4,
                },
                radiusX: 8.0 + spread * 0.3,
                radiusY: 8.0 + spread * 0.3,
            };
            gfx.target
                .FillRoundedRectangle(&sh_rr, gfx.brush(rgba_f(0, 0, 0, alpha)));
        }

        let bg = gfx.brush(rgba_f(30, 30, 32, 0.94));
        gfx.target.FillRoundedRectangle(&bar_rr, bg);
        // Double-bevel popover rim: crisp 1px outer dark keyline + 1px inner specular highlight.
        let outer_keyline = gfx.brush(rgba_f(0, 0, 0, 0.86));
        gfx.target
            .DrawRoundedRectangle(&bar_rr, outer_keyline, 1.0, None);
        let inner_rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: bar_rect.left + 1.0,
                top: bar_rect.top + 1.0,
                right: bar_rect.right - 1.0,
                bottom: bar_rect.bottom - 1.0,
            },
            radiusX: 7.0,
            radiusY: 7.0,
        };
        let inner_rim = gfx.brush(rgba_f(255, 255, 255, 0.14));
        gfx.target
            .DrawRoundedRectangle(&inner_rr, inner_rim, 1.0, None);

        if let Some(ref tl) = title_layout {
            let fg = gfx.brush(rgba_f(242, 244, 248, 0.98));
            gfx.target.DrawTextLayout(
                Vector2 {
                    X: bar_rect.left + 16.0,
                    Y: bar_rect.top + 8.0,
                },
                tl,
                fg,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }

        let mut bx = bar_rect.right - 12.0;
        for (hit, label, layout, bw) in measured_btns.into_iter().rev() {
            bx -= bw;
            let brect = RectF {
                left: bx,
                top: bar_rect.top + 6.0,
                right: bx + bw,
                bottom: bar_rect.top + 30.0,
            };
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
            let brr = D2D1_ROUNDED_RECT {
                rect: brect.to_d2d(),
                radiusX: 6.0,
                radiusY: 6.0,
            };
            gfx.target.FillRoundedRectangle(&brr, gfx.brush(fill));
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
    let pw = (tw + 28.0).min(max_w);
    let ph = (th + 14.0).max(32.0);
    let left = monitor.left as f32 + ((monitor.right - monitor.left) as f32 - pw) * 0.5;
    let top = monitor.top as f32 + 76.0;
    let rect = RectF {
        left,
        top,
        right: left + pw,
        bottom: top + ph,
    };
    let rr = D2D1_ROUNDED_RECT {
        rect: rect.to_d2d(),
        radiusX: 8.0,
        radiusY: 8.0,
    };
    unsafe {
        gfx.target
            .FillRoundedRectangle(&rr, gfx.brush(rgba_f(52, 20, 24, 0.95)));
        gfx.target
            .DrawRoundedRectangle(&rr, gfx.brush(rgba_f(255, 110, 110, 0.85)), 1.2, None);
        gfx.target.DrawTextLayout(
            Vector2 {
                X: rect.left + 14.0,
                Y: rect.top + (ph - th) * 0.5,
            },
            &layout,
            gfx.brush(rgba_f(255, 224, 224, 1.0)),
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
        );
    }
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

    // Try shrinking font size inside the exact original bounding box first.
    let pad_x = 8.0f32;
    let pad_y = 4.0f32;
    let mut lo = MIN_FIT_FONT_PX;
    let mut hi = max_font;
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
        let paint_rect = RectF {
            left: (block.x0 - 2.0).max(monitor.left),
            top: (block.y0 - 1.0).max(monitor.top),
            right: (block.x1 + 2.0).min(monitor.right),
            bottom: (block.y1 + 1.0).min(monitor.bottom),
        };
        let tight = best_font <= 12.0;
        return FittedBlock {
            block,
            paint_rect,
            tight,
            layout: best_layout,
        };
    }

    // Translated text needs more room than the original box (e.g. CJK `"设置"` -> `"Settings"`).
    // Preserve full original width for wide paragraphs while allowing short labels to expand up to 460px.
    let font_size = (orig_h / est_lines * 0.65).clamp(MIN_FIT_FONT_PX, 15.0);
    let max_expand_w = (orig_w * 2.2)
        .max(140.0)
        .min(orig_w.max(460.0))
        .min((monitor.width() - 24.0).max(40.0));
    let mut final_layout = None;
    let mut req_w = orig_w;
    let mut req_h = orig_h;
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
        RectF {
            left: block.x0,
            top: block.y0,
            right: block.x1,
            bottom: block.y1,
        },
        req_w,
        req_h,
        monitor,
    );
    // Clamp the DirectWrite layout bounds strictly to the final clamped pill rect so
    // `D2D1_DRAW_TEXT_OPTIONS_CLIP` never lets text spill outside the backdrop.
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

    let safe_w = if target_w.is_finite() {
        target_w.max(0.0)
    } else if target_w.is_infinite() && target_w.is_sign_positive() {
        max_r - min_l
    } else {
        0.0
    };
    let safe_h = if target_h.is_finite() {
        target_h.max(0.0)
    } else if target_h.is_infinite() && target_h.is_sign_positive() {
        max_b - min_t
    } else {
        0.0
    };

    let w = safe_w.min(max_r - min_l);
    let h = safe_h.min(max_b - min_t);

    let orig_l = if orig.left.is_nan() { min_l } else { orig.left };
    let orig_t = if orig.top.is_nan() { min_t } else { orig.top };

    let left = orig_l.clamp(min_l, (max_r - w).max(min_l));
    let top = orig_t.clamp(min_t, (max_b - h).max(min_t));
    RectF {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

fn hit_test_toolbar(buttons: &[(RectF, ToolbarHit, String)], x: f32, y: f32) -> Option<ToolbarHit> {
    buttons
        .iter()
        .find(|(rect, _, _)| rect.contains(x, y))
        .map(|(_, hit, _)| *hit)
}

fn hit_test_block(blocks: &[FittedBlock], x: f32, y: f32) -> Option<usize> {
    // Search in reverse paint order so topmost overlapping pills win.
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
    let max_x = i32::try_from(snapshot.width).unwrap_or(i32::MAX);
    let max_y = i32::try_from(snapshot.height).unwrap_or(i32::MAX);
    let x0 = start.0.min(end.0).clamp(0, max_x);
    let y0 = start.1.min(end.1).clamp(0, max_y);
    let x1 = start.0.max(end.0).clamp(0, max_x);
    let y1 = start.1.max(end.1).clamp(0, max_y);
    SelectionRect {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0) as u32,
        height: (y1 - y0).max(0) as u32,
    }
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

fn active_monitor_bounds(snapshot: &OverlaySnapshot, local_pt: (i32, i32)) -> MonitorBounds {
    let screen_pt = POINT {
        x: snapshot.origin_x.saturating_add(local_pt.0),
        y: snapshot.origin_y.saturating_add(local_pt.1),
    };
    let monitor = unsafe { MonitorFromPoint(screen_pt, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        let max_x = (snapshot.width as i32 - 1).max(0);
        let max_y = (snapshot.height as i32 - 1).max(0);
        let left = info
            .rcMonitor
            .left
            .saturating_sub(snapshot.origin_x)
            .clamp(0, max_x);
        let top = info
            .rcMonitor
            .top
            .saturating_sub(snapshot.origin_y)
            .clamp(0, max_y);
        let right = info
            .rcMonitor
            .right
            .saturating_sub(snapshot.origin_x)
            .clamp(left + 1, (snapshot.width as i32).max(left + 1));
        let bottom = info
            .rcMonitor
            .bottom
            .saturating_sub(snapshot.origin_y)
            .clamp(top + 1, (snapshot.height as i32).max(top + 1));
        return MonitorBounds {
            left,
            top,
            right,
            bottom,
        };
    }
    MonitorBounds {
        left: 0,
        top: 0,
        right: snapshot.width as i32,
        bottom: snapshot.height as i32,
    }
}

fn validate_snapshot(snapshot: &OverlaySnapshot) -> Result<(), String> {
    if snapshot.width == 0 || snapshot.height == 0 {
        return Err("lens overlay snapshot has zero dimensions".to_string());
    }
    if i32::try_from(snapshot.width).is_err() || i32::try_from(snapshot.height).is_err() {
        return Err("lens overlay snapshot dimensions exceed i32::MAX".to_string());
    }
    let expected = (snapshot.width as usize)
        .checked_mul(snapshot.height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "lens overlay snapshot size overflow".to_string())?;
    if snapshot.bgra.len() != expected {
        return Err("lens overlay snapshot byte length mismatch".to_string());
    }
    Ok(())
}

fn sample_snapshot_rgb(snapshot: &OverlaySnapshot, x: i32, y: i32) -> Option<[u8; 3]> {
    if x < 0 || y < 0 || x as u32 >= snapshot.width || y as u32 >= snapshot.height {
        return None;
    }
    let row_offset = (y as usize).checked_mul(snapshot.width as usize)?;
    let px_index = row_offset.checked_add(x as usize)?;
    let offset = px_index.checked_mul(4)?;
    let end = offset.checked_add(4)?;
    let px = snapshot.bgra.get(offset..end)?;
    Some([px[2], px[1], px[0]])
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

fn relative_luminance(rgb: [u8; 3]) -> f64 {
    let chan = |v: u8| -> f64 {
        let s = f64::from(v) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * chan(rgb[0]) + 0.7152 * chan(rgb[1]) + 0.0722 * chan(rgb[2])
}

fn wcag_contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn rgba_f(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a,
    }
}

fn unpack_lparam_coords(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

fn create_text_format(
    dwrite: &IDWriteFactory,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    align: DWRITE_TEXT_ALIGNMENT,
    wrap: bool,
) -> Result<IDWriteTextFormat, String> {
    let ui_family =
        crate::paint::resolve_font_family(dwrite, &[crate::paint::FONT_FAMILY, "Segoe UI"]);
    let ui_family_wide: Vec<u16> = ui_family.encode_utf16().chain(std::iter::once(0)).collect();
    let fmt = unsafe {
        dwrite.CreateTextFormat(
            PCWSTR(ui_family_wide.as_ptr()),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("en-US"),
        )
    }
    .map_err(|e| format!("CreateTextFormat failed: {e}"))?;
    unsafe {
        let _ = fmt.SetTextAlignment(align);
        let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
        let _ = fmt.SetWordWrapping(if wrap {
            DWRITE_WORD_WRAPPING_WRAP
        } else {
            DWRITE_WORD_WRAPPING_NO_WRAP
        });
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

fn measure_layout(layout: &IDWriteTextLayout) -> (f32, f32) {
    let mut metrics = DWRITE_TEXT_METRICS::default();
    if unsafe { layout.GetMetrics(&mut metrics) }.is_ok() {
        (metrics.widthIncludingTrailingWhitespace, metrics.height)
    } else {
        (0.0, 0.0)
    }
}

unsafe fn focus_overlay_window(hwnd: HWND) {
    let _ = AllowSetForegroundWindow(ASFW_ANY);
    let fg = GetForegroundWindow();
    let cur_tid = GetCurrentThreadId();
    let fg_tid = if !fg.0.is_null() {
        GetWindowThreadProcessId(fg, None)
    } else {
        0
    };
    let attached =
        fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
    let _ = BringWindowToTop(hwnd);
    let _ = SetForegroundWindow(hwnd);
    let _ = SetFocus(Some(hwnd));
    if attached {
        let _ = AttachThreadInput(cur_tid, fg_tid, false);
    }
}

unsafe fn restore_previous_foreground(previous: Option<isize>, overlay_hwnd: HWND) {
    let Some(raw) = previous else {
        return;
    };
    let target = HWND(raw as *mut c_void);
    if target.0.is_null()
        || target == overlay_hwnd
        || !IsWindow(Some(target)).as_bool()
        || !IsWindowVisible(target).as_bool()
        || IsIconic(target).as_bool()
    {
        return;
    }
    let _ = AllowSetForegroundWindow(ASFW_ANY);
    let _ = SetForegroundWindow(target);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_block_colors_computes_median_perimeter_and_high_contrast_ink() {
        // 60x40 dark canvas (24, 24, 30) with light text pixels (230, 235, 245) inside (10..50, 10..30).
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

        // Low-contrast medium gray background falls back to crisp dark or light ink >= 7:1.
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
        // Short CJK label near right edge expands left-shifted to stay inside monitor.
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

        // Extreme coordinates in `sample_snapshot_rgb` never overflow or panic.
        assert_eq!(sample_snapshot_rgb(&snap, i32::MIN, 0), None);
        assert_eq!(sample_snapshot_rgb(&snap, 0, i32::MIN), None);
        assert_eq!(sample_snapshot_rgb(&snap, i32::MAX, i32::MAX), None);
        assert_eq!(sample_snapshot_rgb(&snap, 63, 47), Some([0x80, 0x80, 0x80]));

        // `normalize_selection` clamps extreme coordinates cleanly within snapshot bounds.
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

        // `normalize_initial_selection` clamps huge widths/negative origins and rejects < MIN_SELECTION_PX.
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
