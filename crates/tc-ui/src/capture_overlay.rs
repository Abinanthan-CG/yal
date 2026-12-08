//! Full-desktop frozen screenshot capture overlay for Screen OCR and Color Picker.
//!
//! Renders a 1:1 physical-pixel borderless topmost Direct2D surface across the
//! virtual desktop so per-monitor DPI scaling never blurs or shifts sampled
//! coordinates.

use std::ffi::c_void;
use std::mem::ManuallyDrop;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::{
    Common::D2D1_COLOR_F, ID2D1Bitmap, ID2D1Factory, ID2D1Geometry, ID2D1HwndRenderTarget,
    ID2D1Layer, ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_ALIASED,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_LAYER_OPTIONS_NONE, D2D1_LAYER_PARAMETERS,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteTextFormat, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, VIRTUAL_KEY, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT,
    VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW,
    IsWindow, SetCursorPos, SetWindowLongPtrW, SetWindowPos, ASFW_ANY, GWLP_USERDATA, IDC_CROSS,
    SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WM_CAPTURECHANGED,
    WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCCREATE, WM_PAINT, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WNDCLASS_STYLES,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows_numerics::{Matrix3x2, Vector2};

use crate::d2d_shared::{
    create_text_format as d2d_create_format, create_text_layout, d2d_rect, d2d_rounded,
    end_draw_ok, measure_width, rgba_f, DipRect,
};
use crate::win32_host::{
    active_overlay_monitor_bounds, catch_wnd_proc, create_overlay_target_and_bitmap,
    extract_nccreate_userdata, initial_overlay_cursor, normalize_selection_rect,
    paint_dim_outside_selection, register_window_class, restore_previous_foreground,
    run_modal_overlay_loop, sample_snapshot_rgb, set_dpi_aware, shift_is_down, unpack_lparam_xy,
    validate_overlay_snapshot, MonitorBounds, SelectionRect,
};

type RectF = DipRect;

#[derive(Debug, Clone)]
pub struct OverlaySnapshot {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
    /// Top-down 32-bit BGRA physical pixels covering the virtual desktop.
    pub bgra: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayOcrMode {
    Smart,
    Raw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayColorFormat {
    Hex,
    Rgb,
    Hsl,
    Oklch,
}

#[derive(Debug, Clone)]
pub enum CaptureMode {
    Ocr {
        initial_mode: OverlayOcrMode,
        language_label: String,
    },
    ColorPicker {
        initial_format: OverlayColorFormat,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureResult {
    OcrRegion {
        /// Screen-space physical coordinates.
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        mode: OverlayOcrMode,
        open_preview: bool,
    },
    ColorPicked {
        rgb: [u8; 3],
        format: OverlayColorFormat,
        open_inspector: bool,
    },
    Cancelled,
}

const MIN_SELECTION_PX: u32 = 6;
const LOUPE_RADIUS: f32 = 74.0;
const LOUPE_OFFSET: f32 = 24.0;
const LOUPE_PILL_GAP: f32 = 10.0;
const MONITOR_EDGE_MARGIN: f32 = 12.0;
const ZOOM_STEPS: [i32; 4] = [7, 11, 15, 21];
const DEFAULT_ZOOM_CELLS: i32 = 11;

#[derive(Debug, Clone, Copy, PartialEq)]
struct LoupePlacement {
    loupe_center: (f32, f32),
    loupe_radius: f32,
    pill_rect: RectF,
}

fn validate_snapshot(snapshot: &OverlaySnapshot) -> Result<(), String> {
    validate_overlay_snapshot(snapshot, "capture overlay")
}

fn next_color_format(format: OverlayColorFormat) -> OverlayColorFormat {
    match format {
        OverlayColorFormat::Hex => OverlayColorFormat::Rgb,
        OverlayColorFormat::Rgb => OverlayColorFormat::Hsl,
        OverlayColorFormat::Hsl => OverlayColorFormat::Oklch,
        OverlayColorFormat::Oklch => OverlayColorFormat::Hex,
    }
}

fn format_overlay_color(rgb: [u8; 3], format: OverlayColorFormat) -> String {
    match format {
        OverlayColorFormat::Hex => format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]),
        OverlayColorFormat::Rgb => format!("rgb({}, {}, {})", rgb[0], rgb[1], rgb[2]),
        OverlayColorFormat::Hsl => {
            let (h, s, l) = crate::theme::rgb_to_hsl(
                f32::from(rgb[0]) / 255.0,
                f32::from(rgb[1]) / 255.0,
                f32::from(rgb[2]) / 255.0,
            );
            format!(
                "hsl({}, {}, {})",
                fmt_angle(f64::from(h) * 360.0),
                fmt_percent(f64::from(s)),
                fmt_percent(f64::from(l))
            )
        }
        OverlayColorFormat::Oklch => {
            let (l, c, h) = rgb_to_oklch(rgb);
            format!(
                "oklch({} {} {})",
                fmt_percent(l),
                fmt_decimal(c),
                fmt_angle(h)
            )
        }
    }
}

fn rgb_to_oklch(rgb: [u8; 3]) -> (f64, f64, f64) {
    let srgb_lin = |c: u8| {
        let v = f64::from(c) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let cbrt = |v: f64| {
        if v < 0.0 {
            -(-v).powf(1.0 / 3.0)
        } else {
            v.powf(1.0 / 3.0)
        }
    };
    let (r, g, b) = (srgb_lin(rgb[0]), srgb_lin(rgb[1]), srgb_lin(rgb[2]));
    let l_ = cbrt(0.4122215 * r + 0.5363325 * g + 0.0514460 * b);
    let m_ = cbrt(0.2119035 * r + 0.6806995 * g + 0.1073970 * b);
    let s_ = cbrt(0.0883025 * r + 0.2817188 * g + 0.6299787 * b);
    let l = 0.2104543 * l_ + 0.7936178 * m_ - 0.0040720 * s_;
    let a = 1.9779985 * l_ - 2.4285922 * m_ + 0.4505937 * s_;
    let b_ok = 0.0259040 * l_ + 0.7827718 * m_ - 0.8086758 * s_;
    let c = (a * a + b_ok * b_ok).sqrt();
    let h = if a.abs() <= 1e-6 && b_ok.abs() <= 1e-6 {
        0.0
    } else {
        let deg = b_ok.atan2(a).to_degrees();
        if deg < 0.0 {
            deg + 360.0
        } else {
            deg
        }
    };
    (l, c, h)
}

fn fmt_number(value: f64) -> String {
    if !value.is_finite() {
        return "0".to_string();
    }
    let tenths = (value * 10.0).round() / 10.0;
    if tenths == tenths.round() {
        format!("{}", tenths.round() as i64)
    } else {
        format!("{tenths:.1}")
    }
}

fn fmt_percent(value: f64) -> String {
    format!("{}%", fmt_number(value * 100.0))
}

fn fmt_angle(value: f64) -> String {
    format!("{}deg", fmt_number(value))
}

fn fmt_decimal(value: f64) -> String {
    if !value.is_finite() {
        return "0".to_string();
    }
    let rounded = (value * 1000.0).round() / 1000.0;
    if rounded == rounded.round() {
        return format!("{}", rounded.round() as i64);
    }
    let exponent = if rounded == 0.0 {
        0i32
    } else {
        rounded.abs().log10().floor() as i32
    };
    let trim_zeros = |text: &str| -> String {
        if !text.contains('.') {
            return text.to_string();
        }
        let t = text.trim_end_matches('0');
        t.strip_suffix('.').unwrap_or(t).to_string()
    };
    if !(-4..6).contains(&exponent) {
        let scientific = format!("{rounded:.5e}");
        let (mantissa, exp_txt) = scientific.split_once('e').unwrap_or((&scientific, "0"));
        let exp: i32 = exp_txt.parse().unwrap_or(0);
        return format!(
            "{}e{}{:02}",
            trim_zeros(mantissa),
            if exp < 0 { '-' } else { '+' },
            exp.abs()
        );
    }
    let decimals = (5 - exponent).max(0) as usize;
    trim_zeros(&format!("{rounded:.decimals$}"))
}

fn clamp_range(value: f32, lo: f32, hi: f32) -> f32 {
    if !lo.is_finite() {
        return if hi.is_finite() { hi } else { 0.0 };
    }
    if !hi.is_finite() || hi <= lo {
        return lo;
    }
    if !value.is_finite() {
        return if value.is_infinite() && value.is_sign_positive() {
            hi
        } else {
            lo
        };
    }
    value.clamp(lo, hi)
}

fn is_valid_ocr_selection(rect: SelectionRect) -> bool {
    rect.width >= MIN_SELECTION_PX && rect.height >= MIN_SELECTION_PX
}

fn selection_to_screen_region(
    origin_x: i32,
    origin_y: i32,
    rect: SelectionRect,
) -> (i32, i32, u32, u32) {
    (
        origin_x.saturating_add(rect.x),
        origin_y.saturating_add(rect.y),
        rect.width,
        rect.height,
    )
}

fn nudge_pixel(pos: (i32, i32), dx: i32, dy: i32, width: u32, height: u32) -> (i32, i32) {
    let max_x = i32::try_from(width.saturating_sub(1)).unwrap_or(i32::MAX);
    let max_y = i32::try_from(height.saturating_sub(1)).unwrap_or(i32::MAX);
    (
        pos.0.saturating_add(dx).clamp(0, max_x),
        pos.1.saturating_add(dy).clamp(0, max_y),
    )
}

fn step_zoom_cells(current: i32, wheel_delta: i16) -> i32 {
    let idx = ZOOM_STEPS.iter().position(|&s| s == current).unwrap_or(1);
    if wheel_delta > 0 {
        ZOOM_STEPS[idx.saturating_sub(1)]
    } else if wheel_delta < 0 {
        ZOOM_STEPS[(idx + 1).min(ZOOM_STEPS.len() - 1)]
    } else {
        ZOOM_STEPS[idx]
    }
}

fn sanitize_extent(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(1.0, 1e7)
    } else {
        1.0
    }
}

fn place_loupe_and_pill(
    cursor: (i32, i32),
    monitor: MonitorBounds,
    pill_size: (f32, f32),
) -> LoupePlacement {
    let r = LOUPE_RADIUS;
    let diam = r * 2.0;
    let pill_w = sanitize_extent(pill_size.0);
    let pill_h = sanitize_extent(pill_size.1);
    let total_h = diam + LOUPE_PILL_GAP + pill_h;
    let (ml, mt, mr, mb) = (
        monitor.left as f32,
        monitor.top as f32,
        monitor.right as f32,
        monitor.bottom as f32,
    );
    let m = MONITOR_EDGE_MARGIN;
    let (cur_x, cur_y) = (cursor.0 as f32, cursor.1 as f32);

    let right_cx = cur_x + LOUPE_OFFSET + r;
    let left_cx = cur_x - LOUPE_OFFSET - r;
    let raw_cx = if (right_cx + r).max(right_cx + pill_w * 0.5) <= mr - m {
        right_cx
    } else {
        left_cx
    };
    let cx = clamp_range(raw_cx, ml + m + r, mr - m - r);

    let down_top = cur_y + LOUPE_OFFSET;
    let raw_top = if down_top + total_h <= mb - m {
        down_top
    } else {
        cur_y - LOUPE_OFFSET - total_h
    };
    let group_top = clamp_range(raw_top, mt + m, mb - m - total_h);
    let pill_left = clamp_range(cx - pill_w * 0.5, ml + m, mr - m - pill_w);
    let pill_top = group_top + diam + LOUPE_PILL_GAP;

    LoupePlacement {
        loupe_center: (cx, group_top + r),
        loupe_radius: r,
        pill_rect: RectF::xywh(pill_left, pill_top, pill_w, pill_h),
    }
}

fn place_selection_badge(
    sel: SelectionRect,
    monitor: MonitorBounds,
    badge_size: (f32, f32),
) -> RectF {
    let (bw, bh) = (sanitize_extent(badge_size.0), sanitize_extent(badge_size.1));
    let (gap, margin) = (8.0_f32, 8.0_f32);
    let (ml, mt, mr, mb) = (
        monitor.left as f32,
        monitor.top as f32,
        monitor.right as f32,
        monitor.bottom as f32,
    );
    let above_top = sel.y as f32 - bh - gap;
    let raw_top = if above_top >= mt + margin {
        above_top
    } else {
        (sel.y as f32 + sel.height as f32) + gap
    };
    let left = clamp_range(sel.x as f32, ml + margin, mr - margin - bw);
    let top = clamp_range(raw_top, mt + margin, mb - margin - bh);
    RectF::xywh(left, top, bw, bh)
}

struct OverlayGraphics {
    factory: ID2D1Factory,
    dwrite: IDWriteFactory,
    target: ID2D1HwndRenderTarget,
    bitmap: ID2D1Bitmap,
    layer: ID2D1Layer,
    brush: ID2D1SolidColorBrush,
    ui_format: IDWriteTextFormat,
    caption_format: IDWriteTextFormat,
    mono_format: IDWriteTextFormat,
}

impl OverlayGraphics {
    fn new(hwnd: HWND, snapshot: &OverlaySnapshot) -> Result<Self, String> {
        let (factory, dwrite, target, bitmap, brush) =
            create_overlay_target_and_bitmap(hwnd, snapshot)?;
        // SAFETY: Creating a reusable Direct2D layer with `None` size is valid on `target`.
        let layer = unsafe {
            target
                .CreateLayer(None)
                .map_err(|e| format!("failed to create overlay clip layer: {e}"))?
        };
        let mk_fmt = |family: &str, weight: DWRITE_FONT_WEIGHT, size: f32| {
            let fmt = d2d_create_format(
                &dwrite,
                family,
                weight,
                size,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                false,
            )?;
            unsafe {
                let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            }
            Ok::<_, String>(fmt)
        };
        Ok(Self {
            factory,
            ui_format: mk_fmt("Segoe UI", DWRITE_FONT_WEIGHT_SEMI_BOLD, 13.0)?,
            caption_format: mk_fmt("Segoe UI", DWRITE_FONT_WEIGHT_NORMAL, 10.5)?,
            mono_format: mk_fmt("Consolas", DWRITE_FONT_WEIGHT_SEMI_BOLD, 13.5)?,
            dwrite,
            target,
            bitmap,
            layer,
            brush,
        })
    }

    fn set_brush_color(&self, color: D2D1_COLOR_F) -> &ID2D1SolidColorBrush {
        // SAFETY: `self.brush` is a valid COM solid-color brush bound to `self.target`.
        unsafe {
            self.brush.SetColor(&color);
        }
        &self.brush
    }
}

enum OverlayModeState {
    Ocr {
        mode: OverlayOcrMode,
        language_label: String,
        drag_start: Option<(i32, i32)>,
        drag_current: (i32, i32),
    },
    ColorPicker {
        format: OverlayColorFormat,
        zoom_cells: i32,
    },
}

struct OverlayState {
    snapshot: *const OverlaySnapshot,
    hwnd: HWND,
    previous_foreground: Option<isize>,
    cursor: (i32, i32),
    mode: OverlayModeState,
    graphics: Option<OverlayGraphics>,
    result: Option<CaptureResult>,
    finished: bool,
    tearing_down: bool,
}

impl OverlayState {
    unsafe fn snapshot(&self) -> &OverlaySnapshot {
        &*self.snapshot
    }
}

pub fn run_capture_overlay(
    snapshot: &OverlaySnapshot,
    mode: CaptureMode,
    previous_foreground: Option<isize>,
) -> Result<CaptureResult, String> {
    validate_snapshot(snapshot)?;
    unsafe { set_dpi_aware() };
    let instance = unsafe {
        register_window_class(
            w!("YalCaptureOverlay"),
            overlay_wnd_proc,
            WNDCLASS_STYLES::default(),
            IDC_CROSS,
        )?
    };
    let initial_cursor = initial_overlay_cursor(snapshot);

    let mode_state = match mode {
        CaptureMode::Ocr {
            initial_mode,
            language_label,
        } => OverlayModeState::Ocr {
            mode: initial_mode,
            language_label,
            drag_start: None,
            drag_current: initial_cursor,
        },
        CaptureMode::ColorPicker { initial_format } => OverlayModeState::ColorPicker {
            format: initial_format,
            zoom_cells: DEFAULT_ZOOM_CELLS,
        },
    };

    let state_ptr = Box::into_raw(Box::new(OverlayState {
        snapshot: snapshot as *const OverlaySnapshot,
        hwnd: HWND(std::ptr::null_mut()),
        previous_foreground,
        cursor: initial_cursor,
        mode: mode_state,
        graphics: None,
        result: None,
        finished: false,
        tearing_down: false,
    }));

    let (width_i32, height_i32) = (snapshot.width as i32, snapshot.height as i32);
    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("YalCaptureOverlay"),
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
            return Err(format!("failed to create capture overlay window: {err}"));
        }
    };

    unsafe {
        (*state_ptr).hwnd = hwnd;
    }

    match OverlayGraphics::new(hwnd, snapshot) {
        Ok(graphics) => unsafe {
            (*state_ptr).graphics = Some(graphics);
            paint_overlay(&mut *state_ptr);
        },
        Err(err) => {
            unsafe {
                finish_overlay(state_ptr, CaptureResult::Cancelled);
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
            finish_overlay(state_ptr, CaptureResult::Cancelled);
        }
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        let mut state = Box::from_raw(state_ptr);
        let result = state.result.take().unwrap_or(CaptureResult::Cancelled);
        drop(state);
        crate::d2d_shared::release_thread_d2d_factories();
        Ok(result)
    }
}

unsafe fn finish_overlay(state_ptr: *mut OverlayState, result: CaptureResult) {
    if state_ptr.is_null() {
        return;
    }
    let (hwnd, prev, graphics) = {
        let state = &mut *state_ptr;
        if state.tearing_down {
            return;
        }
        state.tearing_down = true;
        if state.result.is_none() {
            state.result = Some(result);
        }
        (
            state.hwnd,
            state.previous_foreground.take(),
            state.graphics.take(),
        )
    };
    let _ = ReleaseCapture();
    restore_previous_foreground(hwnd, prev);
    if !hwnd.0.is_null() && IsWindow(Some(hwnd)).as_bool() {
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_HIDEWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        );
    }
    let _ = AllowSetForegroundWindow(ASFW_ANY);
    drop(graphics);
    if !hwnd.0.is_null() && IsWindow(Some(hwnd)).as_bool() {
        let _ = DestroyWindow(hwnd);
    } else {
        (*state_ptr).finished = true;
    }
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    catch_wnd_proc(hwnd, message, wparam, lparam, || {
        overlay_wnd_proc_inner(hwnd, message, wparam, lparam)
    })
}

unsafe fn overlay_wnd_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        return extract_nccreate_userdata(hwnd, message, wparam, lparam);
    }
    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OverlayState;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }

    match message {
        WM_ERASEBKGND => LRESULT(1),
        WM_CLOSE | WM_RBUTTONDOWN => {
            finish_overlay(state_ptr, CaptureResult::Cancelled);
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let state = &mut *state_ptr;
            if let OverlayModeState::Ocr { drag_start, .. } = &mut state.mode {
                if drag_start.take().is_some() {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let raw = unpack_lparam_xy(lparam);
            let state = &mut *state_ptr;
            let snap = state.snapshot();
            state.cursor = nudge_pixel(raw, 0, 0, snap.width, snap.height);
            if let OverlayModeState::Ocr {
                drag_start: Some(_),
                drag_current,
                ..
            } = &mut state.mode
            {
                *drag_current = raw;
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let raw = unpack_lparam_xy(lparam);
            let (start_capture, picked) = {
                let state = &mut *state_ptr;
                let snap = &*state.snapshot;
                let clamped = nudge_pixel(raw, 0, 0, snap.width, snap.height);
                state.cursor = clamped;
                match &mut state.mode {
                    OverlayModeState::Ocr {
                        drag_start,
                        drag_current,
                        ..
                    } => {
                        *drag_start = Some(clamped);
                        *drag_current = clamped;
                        (true, None)
                    }
                    OverlayModeState::ColorPicker { format, .. } => {
                        let rgb =
                            sample_snapshot_rgb(snap, clamped.0, clamped.1).unwrap_or([0, 0, 0]);
                        (
                            false,
                            Some(CaptureResult::ColorPicked {
                                rgb,
                                format: *format,
                                open_inspector: shift_is_down(),
                            }),
                        )
                    }
                }
            };
            if start_capture {
                let _ = SetCapture(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            if let Some(result) = picked {
                finish_overlay(state_ptr, result);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let raw = unpack_lparam_xy(lparam);
            let (had_drag, completed) = {
                let state = &mut *state_ptr;
                let snap = &*state.snapshot;
                if let OverlayModeState::Ocr {
                    mode,
                    drag_start,
                    drag_current,
                    ..
                } = &mut state.mode
                {
                    if let Some(start) = drag_start.take() {
                        *drag_current = raw;
                        let sel = normalize_selection_rect(start, raw, snap.width, snap.height);
                        let res = is_valid_ocr_selection(sel).then(|| {
                            let (x, y, width, height) =
                                selection_to_screen_region(snap.origin_x, snap.origin_y, sel);
                            CaptureResult::OcrRegion {
                                x,
                                y,
                                width,
                                height,
                                mode: *mode,
                                open_preview: shift_is_down(),
                            }
                        });
                        (true, res)
                    } else {
                        (false, None)
                    }
                } else {
                    (false, None)
                }
            };
            if had_drag {
                let _ = ReleaseCapture();
            }
            if let Some(result) = completed {
                finish_overlay(state_ptr, result);
            } else if had_drag {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let wheel_delta = (wparam.0 >> 16) as i16;
            let state = &mut *state_ptr;
            if let OverlayModeState::ColorPicker { zoom_cells, .. } = &mut state.mode {
                *zoom_cells = step_zoom_cells(*zoom_cells, wheel_delta);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            handle_keydown(state_ptr, hwnd, VIRTUAL_KEY(wparam.0 as u16));
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            paint_overlay(&mut *state_ptr);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            (*state_ptr).finished = true;
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

unsafe fn handle_keydown(state_ptr: *mut OverlayState, hwnd: HWND, vk: VIRTUAL_KEY) {
    if vk == VK_ESCAPE {
        finish_overlay(state_ptr, CaptureResult::Cancelled);
        return;
    }
    if vk == VK_TAB {
        {
            let state = &mut *state_ptr;
            match &mut state.mode {
                OverlayModeState::Ocr { mode, .. } => {
                    *mode = match *mode {
                        OverlayOcrMode::Smart => OverlayOcrMode::Raw,
                        OverlayOcrMode::Raw => OverlayOcrMode::Smart,
                    };
                }
                OverlayModeState::ColorPicker { format, .. } => {
                    *format = next_color_format(*format);
                }
            }
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
        return;
    }

    let (nudged_screen, picked) = {
        let state = &mut *state_ptr;
        let snap = &*state.snapshot;
        match &mut state.mode {
            OverlayModeState::ColorPicker { format, .. } => {
                if vk == VK_RETURN {
                    let rgb = sample_snapshot_rgb(snap, state.cursor.0, state.cursor.1)
                        .unwrap_or([0, 0, 0]);
                    (
                        None,
                        Some(CaptureResult::ColorPicked {
                            rgb,
                            format: *format,
                            open_inspector: shift_is_down(),
                        }),
                    )
                } else {
                    let delta = match vk {
                        k if k == VK_LEFT => Some((-1, 0)),
                        k if k == VK_RIGHT => Some((1, 0)),
                        k if k == VK_UP => Some((0, -1)),
                        k if k == VK_DOWN => Some((0, 1)),
                        _ => None,
                    };
                    if let Some((dx, dy)) = delta {
                        let next = nudge_pixel(state.cursor, dx, dy, snap.width, snap.height);
                        state.cursor = next;
                        (
                            Some((
                                snap.origin_x.saturating_add(next.0),
                                snap.origin_y.saturating_add(next.1),
                            )),
                            None,
                        )
                    } else {
                        (None, None)
                    }
                }
            }
            OverlayModeState::Ocr { .. } => (None, None),
        }
    };
    if let Some((sx, sy)) = nudged_screen {
        let _ = SetCursorPos(sx, sy);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    if let Some(result) = picked {
        finish_overlay(state_ptr, result);
    }
}

fn paint_overlay(state: &mut OverlayState) {
    let Some(gfx) = state.graphics.as_ref() else {
        return;
    };
    let snap = unsafe { &*state.snapshot };
    let full_rect = d2d_rect(0.0, 0.0, snap.width as f32, snap.height as f32);
    let monitor = active_overlay_monitor_bounds(snap, state.cursor);

    unsafe {
        gfx.target.BeginDraw();
        gfx.target.DrawBitmap(
            &gfx.bitmap,
            Some(&full_rect),
            1.0,
            D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            None,
        );
    }

    match &state.mode {
        OverlayModeState::Ocr {
            mode,
            language_label,
            drag_start,
            drag_current,
        } => {
            paint_ocr_overlay(
                gfx,
                snap,
                monitor,
                state.cursor,
                *mode,
                language_label,
                *drag_start,
                *drag_current,
            );
        }
        OverlayModeState::ColorPicker { format, zoom_cells } => {
            paint_color_picker_overlay(gfx, snap, monitor, state.cursor, *format, *zoom_cells);
        }
    }

    if !end_draw_ok(&gfx.target) {
        state.graphics = None;
        if let Ok(fresh) = OverlayGraphics::new(state.hwnd, snap) {
            state.graphics = Some(fresh);
            unsafe {
                let _ = InvalidateRect(Some(state.hwnd), None, false);
            }
        }
    }
}

fn ocr_mode_accent(mode: OverlayOcrMode) -> D2D1_COLOR_F {
    match mode {
        OverlayOcrMode::Smart => rgba_f(0x5E, 0x9E, 0xFF, 1.0),
        OverlayOcrMode::Raw => rgba_f(0xF5, 0x9E, 0x0B, 1.0),
    }
}

fn ocr_mode_label(mode: OverlayOcrMode) -> &'static str {
    match mode {
        OverlayOcrMode::Smart => "Smart",
        OverlayOcrMode::Raw => "Raw",
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_ocr_overlay(
    gfx: &OverlayGraphics,
    snap: &OverlaySnapshot,
    monitor: MonitorBounds,
    cursor: (i32, i32),
    mode: OverlayOcrMode,
    language_label: &str,
    drag_start: Option<(i32, i32)>,
    drag_current: (i32, i32),
) {
    let (full_w, full_h) = (snap.width as f32, snap.height as f32);
    let scrim = rgba_f(10, 12, 16, 0.44);
    let accent = ocr_mode_accent(mode);

    let active_sel = drag_start
        .map(|start| normalize_selection_rect(start, drag_current, snap.width, snap.height))
        .filter(|sel| sel.width >= 1 && sel.height >= 1);

    paint_dim_outside_selection(&gfx.target, &gfx.brush, full_w, full_h, active_sel, scrim);

    if let Some(sel) = active_sel {
        let (x0, y0) = (sel.x as f32, sel.y as f32);
        let (x1, y1) = (x0 + sel.width as f32, y0 + sel.height as f32);

        unsafe {
            gfx.target.DrawRectangle(
                &d2d_rect(x0, y0, x1, y1),
                gfx.set_brush_color(accent),
                2.0,
                None,
            );
        }

        let tick = 10.0_f32
            .min((sel.width as f32) * 0.45)
            .min((sel.height as f32) * 0.45);
        if tick >= 3.0 {
            let bracket_brush = gfx.set_brush_color(rgba_f(255, 255, 255, 0.92));
            unsafe {
                for (cx, cy, dx, dy) in [
                    (x0, y0, tick, tick),
                    (x1, y0, -tick, tick),
                    (x0, y1, tick, -tick),
                    (x1, y1, -tick, -tick),
                ] {
                    let c = Vector2 { X: cx, Y: cy };
                    gfx.target
                        .DrawLine(c, Vector2 { X: cx + dx, Y: cy }, bracket_brush, 2.0, None);
                    gfx.target
                        .DrawLine(c, Vector2 { X: cx, Y: cy + dy }, bracket_brush, 2.0, None);
                }
            }
        }

        let badge_text = format!(
            "{} × {} px  ·  {}",
            sel.width,
            sel.height,
            ocr_mode_label(mode)
        );
        let text_w = create_text_layout(&gfx.dwrite, &gfx.ui_format, &badge_text, 640.0, 28.0)
            .map(|l| measure_width(&l))
            .unwrap_or(140.0);
        let badge_w = (text_w + 24.0).clamp(110.0, 420.0);
        let badge_h = 28.0_f32;
        let badge_rect = place_selection_badge(sel, monitor, (badge_w, badge_h));
        draw_dark_pill(
            gfx,
            badge_rect,
            7.0,
            rgba_f(20, 22, 26, 0.90),
            rgba_f(255, 255, 255, 0.16),
        );
        draw_overlay_text(
            gfx,
            &gfx.ui_format,
            &badge_text,
            badge_rect.left + 12.0,
            badge_rect.top,
            badge_w - 20.0,
            badge_h,
            rgba_f(245, 247, 250, 0.96),
        );
    } else {
        let (cx, cy) = (cursor.0 as f32 + 0.5, cursor.1 as f32 + 0.5);
        unsafe {
            for (off, col) in [
                (1.0_f32, rgba_f(0, 0, 0, 0.34)),
                (0.0, rgba_f(255, 255, 255, 0.42)),
            ] {
                let b = gfx.set_brush_color(col);
                gfx.target.DrawLine(
                    Vector2 {
                        X: cx + off,
                        Y: 0.0,
                    },
                    Vector2 {
                        X: cx + off,
                        Y: full_h,
                    },
                    b,
                    1.0,
                    None,
                );
                gfx.target.DrawLine(
                    Vector2 {
                        X: 0.0,
                        Y: cy + off,
                    },
                    Vector2 {
                        X: full_w,
                        Y: cy + off,
                    },
                    b,
                    1.0,
                    None,
                );
            }
        }
    }

    paint_ocr_instruction_pill(gfx, monitor, mode, language_label);
}

fn draw_dark_pill(
    gfx: &OverlayGraphics,
    rect: RectF,
    radius: f32,
    fill: D2D1_COLOR_F,
    border: D2D1_COLOR_F,
) {
    let rr = rect.to_rounded(radius);
    unsafe {
        gfx.target
            .FillRoundedRectangle(&rr, gfx.set_brush_color(fill));
        gfx.target
            .DrawRoundedRectangle(&rr, gfx.set_brush_color(border), 1.0, None);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_overlay_text(
    gfx: &OverlayGraphics,
    fmt: &IDWriteTextFormat,
    text: &str,
    x: f32,
    y: f32,
    max_w: f32,
    max_h: f32,
    color: D2D1_COLOR_F,
) {
    if let Some(layout) = create_text_layout(&gfx.dwrite, fmt, text, max_w, max_h) {
        let fg = gfx.set_brush_color(color);
        unsafe {
            gfx.target.DrawTextLayout(
                Vector2 { X: x, Y: y },
                &layout,
                fg,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
    }
}

fn paint_ocr_instruction_pill(
    gfx: &OverlayGraphics,
    monitor: MonitorBounds,
    mode: OverlayOcrMode,
    language_label: &str,
) {
    let text = format!(
        "Screen OCR & QR ({language_label})  ·  Mode: {}  ·  Tab: Toggle  ·  Shift: Preview  ·  Esc: Cancel",
        ocr_mode_label(mode)
    );
    let mon_w = (monitor.right - monitor.left).max(1) as f32;
    let max_pill_w = (mon_w - 32.0).max(200.0);
    let text_w = create_text_layout(&gfx.dwrite, &gfx.ui_format, &text, max_pill_w, 34.0)
        .map(|l| measure_width(&l))
        .unwrap_or(460.0);
    let pill_w = (text_w + 46.0).clamp(200.0, max_pill_w);
    let pill_h = 34.0_f32;
    let left = clamp_range(
        monitor.left as f32 + (mon_w - pill_w) * 0.5,
        monitor.left as f32 + 12.0,
        monitor.right as f32 - 12.0 - pill_w,
    );
    let pill_rect = RectF::xywh(left, monitor.top as f32 + 18.0, pill_w, pill_h);

    draw_dark_pill(
        gfx,
        pill_rect,
        10.0,
        rgba_f(20, 22, 26, 0.90),
        rgba_f(255, 255, 255, 0.16),
    );

    let dot = D2D1_ELLIPSE {
        point: Vector2 {
            X: pill_rect.left + 16.0,
            Y: pill_rect.top + pill_h * 0.5,
        },
        radiusX: 4.5,
        radiusY: 4.5,
    };
    unsafe {
        gfx.target
            .FillEllipse(&dot, gfx.set_brush_color(ocr_mode_accent(mode)));
    }
    draw_overlay_text(
        gfx,
        &gfx.ui_format,
        &text,
        pill_rect.left + 28.0,
        pill_rect.top,
        pill_w - 38.0,
        pill_h,
        rgba_f(244, 246, 250, 0.96),
    );
}

fn paint_color_picker_overlay(
    gfx: &OverlayGraphics,
    snap: &OverlaySnapshot,
    monitor: MonitorBounds,
    cursor: (i32, i32),
    format: OverlayColorFormat,
    zoom_cells: i32,
) {
    let sampled = sample_snapshot_rgb(snap, cursor.0, cursor.1).unwrap_or([0, 0, 0]);
    let color_text = format_overlay_color(sampled, format);
    let caption_text = "Tab: Format · Scroll: Zoom · Arrows: 1px · Shift+Click: Inspect";

    let color_w = create_text_layout(&gfx.dwrite, &gfx.mono_format, &color_text, 480.0, 22.0)
        .map(|l| measure_width(&l))
        .unwrap_or(140.0);
    let caption_w = create_text_layout(&gfx.dwrite, &gfx.caption_format, caption_text, 480.0, 16.0)
        .map(|l| measure_width(&l))
        .unwrap_or(280.0);
    let pill_w = (color_w + 54.0).max(caption_w + 26.0).clamp(240.0, 440.0);
    let pill_h = 52.0_f32;

    let placement = place_loupe_and_pill(cursor, monitor, (pill_w, pill_h));
    let (lcx, lcy) = placement.loupe_center;
    let radius = placement.loupe_radius;
    let cells = zoom_cells.max(3);
    let half_cells = cells / 2;
    let cell_size = (radius * 2.0) / (cells as f32);
    let grid_origin_x = lcx - (cells as f32) * 0.5 * cell_size;
    let grid_origin_y = lcy - (cells as f32) * 0.5 * cell_size;

    let loupe_ellipse = D2D1_ELLIPSE {
        point: Vector2 { X: lcx, Y: lcy },
        radiusX: radius,
        radiusY: radius,
    };

    if let Ok(ellipse_geom) = unsafe { gfx.factory.CreateEllipseGeometry(&loupe_ellipse) } {
        let geom: ID2D1Geometry = ellipse_geom.into();
        let mut params = D2D1_LAYER_PARAMETERS {
            contentBounds: d2d_rect(
                lcx - radius - 1.0,
                lcy - radius - 1.0,
                lcx + radius + 1.0,
                lcy + radius + 1.0,
            ),
            geometricMask: ManuallyDrop::new(Some(geom)),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity: 1.0,
            opacityBrush: ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS_NONE,
        };
        unsafe {
            gfx.target.PushLayer(&params, &gfx.layer);
            ManuallyDrop::drop(&mut params.geometricMask);
            ManuallyDrop::drop(&mut params.opacityBrush);
            gfx.target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
        }

        let oob_color = rgba_f(0x14, 0x16, 0x1A, 1.0);
        for dy in -half_cells..=half_cells {
            let py = cursor.1.saturating_add(dy);
            let top = grid_origin_y + ((dy + half_cells) as f32) * cell_size;
            let bottom = top + cell_size;
            for dx in -half_cells..=half_cells {
                let px = cursor.0.saturating_add(dx);
                let left = grid_origin_x + ((dx + half_cells) as f32) * cell_size;
                let col = match sample_snapshot_rgb(snap, px, py) {
                    Some([r, g, b]) => rgba_f(r, g, b, 1.0),
                    None => oob_color,
                };
                unsafe {
                    gfx.target.FillRectangle(
                        &d2d_rect(left, top, left + cell_size, bottom),
                        gfx.set_brush_color(col),
                    );
                }
            }
        }

        for (off, col) in [
            (0.5_f32, rgba_f(0, 0, 0, 0.18)),
            (0.0, rgba_f(255, 255, 255, 0.14)),
        ] {
            let brush = gfx.set_brush_color(col);
            for i in 1..cells {
                let x = grid_origin_x + (i as f32) * cell_size + off;
                let y = grid_origin_y + (i as f32) * cell_size + off;
                unsafe {
                    gfx.target.DrawLine(
                        Vector2 {
                            X: x,
                            Y: lcy - radius,
                        },
                        Vector2 {
                            X: x,
                            Y: lcy + radius,
                        },
                        brush,
                        1.0,
                        None,
                    );
                    gfx.target.DrawLine(
                        Vector2 {
                            X: lcx - radius,
                            Y: y,
                        },
                        Vector2 {
                            X: lcx + radius,
                            Y: y,
                        },
                        brush,
                        1.0,
                        None,
                    );
                }
            }
        }

        let cl = grid_origin_x + (half_cells as f32) * cell_size;
        let ct = grid_origin_y + (half_cells as f32) * cell_size;
        unsafe {
            gfx.target.DrawRectangle(
                &d2d_rect(
                    cl - 0.5,
                    ct - 0.5,
                    cl + cell_size + 0.5,
                    ct + cell_size + 0.5,
                ),
                gfx.set_brush_color(rgba_f(0, 0, 0, 0.92)),
                1.5,
                None,
            );
            gfx.target.DrawRectangle(
                &d2d_rect(
                    cl + 1.0,
                    ct + 1.0,
                    cl + cell_size - 1.0,
                    ct + cell_size - 1.0,
                ),
                gfx.set_brush_color(rgba_f(255, 255, 255, 0.96)),
                1.5,
                None,
            );
            gfx.target
                .SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            gfx.target.PopLayer();
        }
    }

    unsafe {
        for (dr, sw, col) in [
            (2.5_f32, 3.0_f32, rgba_f(14, 16, 20, 0.92)),
            (0.5, 3.0, rgba_f(sampled[0], sampled[1], sampled[2], 1.0)),
            (-1.5, 1.0, rgba_f(255, 255, 255, 0.45)),
        ] {
            let ring = D2D1_ELLIPSE {
                point: Vector2 { X: lcx, Y: lcy },
                radiusX: radius + dr,
                radiusY: radius + dr,
            };
            gfx.target
                .DrawEllipse(&ring, gfx.set_brush_color(col), sw, None);
        }
    }

    let pr = placement.pill_rect;
    draw_dark_pill(
        gfx,
        pr,
        10.0,
        rgba_f(20, 22, 26, 0.92),
        rgba_f(255, 255, 255, 0.16),
    );

    let swatch = d2d_rounded(
        pr.left + 12.0,
        pr.top + 8.0,
        pr.left + 30.0,
        pr.top + 26.0,
        4.0,
    );
    unsafe {
        gfx.target.FillRoundedRectangle(
            &swatch,
            gfx.set_brush_color(rgba_f(sampled[0], sampled[1], sampled[2], 1.0)),
        );
        gfx.target.DrawRoundedRectangle(
            &swatch,
            gfx.set_brush_color(rgba_f(255, 255, 255, 0.36)),
            1.0,
            None,
        );
    }

    draw_overlay_text(
        gfx,
        &gfx.mono_format,
        &color_text,
        pr.left + 38.0,
        pr.top + 6.0,
        pill_w - 48.0,
        22.0,
        rgba_f(248, 250, 252, 0.98),
    );
    draw_overlay_text(
        gfx,
        &gfx.caption_format,
        caption_text,
        pr.left + 12.0,
        pr.top + 30.0,
        pill_w - 24.0,
        16.0,
        rgba_f(176, 184, 198, 0.82),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_placement_in_monitor(placement: LoupePlacement, monitor: MonitorBounds) {
        let (cx, cy) = placement.loupe_center;
        let r = placement.loupe_radius;
        let ml = monitor.left as f32 + MONITOR_EDGE_MARGIN;
        let mt = monitor.top as f32 + MONITOR_EDGE_MARGIN;
        let mr = monitor.right as f32 - MONITOR_EDGE_MARGIN;
        let mb = monitor.bottom as f32 - MONITOR_EDGE_MARGIN;

        assert!(cx - r >= ml - 0.01, "loupe left {} < {}", cx - r, ml);
        assert!(cx + r <= mr + 0.01, "loupe right {} > {}", cx + r, mr);
        assert!(cy - r >= mt - 0.01, "loupe top {} < {}", cy - r, mt);
        assert!(cy + r <= mb + 0.01, "loupe bottom {} > {}", cy + r, mb);
        assert!(
            placement.pill_rect.left >= ml - 0.01,
            "pill left {} < {}",
            placement.pill_rect.left,
            ml
        );
        assert!(
            placement.pill_rect.right <= mr + 0.01,
            "pill right {} > {}",
            placement.pill_rect.right,
            mr
        );
        assert!(
            placement.pill_rect.top >= mt - 0.01,
            "pill top {} < {}",
            placement.pill_rect.top,
            mt
        );
        assert!(
            placement.pill_rect.bottom <= mb + 0.01,
            "pill bottom {} > {}",
            placement.pill_rect.bottom,
            mb
        );
    }

    #[test]
    fn format_overlay_color_matches_clipboard_oracle() {
        let coral = [0xFF, 0x57, 0x33];
        assert_eq!(
            format_overlay_color(coral, OverlayColorFormat::Hex),
            "#FF5733"
        );
        assert_eq!(
            format_overlay_color(coral, OverlayColorFormat::Rgb),
            "rgb(255, 87, 51)"
        );
        assert_eq!(
            format_overlay_color(coral, OverlayColorFormat::Hsl),
            "hsl(10.6deg, 100%, 60%)"
        );
        assert_eq!(
            format_overlay_color(coral, OverlayColorFormat::Oklch),
            "oklch(68% 0.21 33.7deg)"
        );

        let black = [0, 0, 0];
        assert_eq!(
            format_overlay_color(black, OverlayColorFormat::Hex),
            "#000000"
        );
        assert_eq!(
            format_overlay_color(black, OverlayColorFormat::Rgb),
            "rgb(0, 0, 0)"
        );
        assert_eq!(
            format_overlay_color(black, OverlayColorFormat::Hsl),
            "hsl(0deg, 0%, 0%)"
        );
        assert_eq!(
            format_overlay_color(black, OverlayColorFormat::Oklch),
            "oklch(0% 0 0deg)"
        );

        let white = [255, 255, 255];
        assert_eq!(
            format_overlay_color(white, OverlayColorFormat::Hex),
            "#FFFFFF"
        );
        assert_eq!(
            format_overlay_color(white, OverlayColorFormat::Rgb),
            "rgb(255, 255, 255)"
        );
        assert_eq!(
            format_overlay_color(white, OverlayColorFormat::Hsl),
            "hsl(0deg, 0%, 100%)"
        );
        assert_eq!(
            format_overlay_color(white, OverlayColorFormat::Oklch),
            "oklch(100% 0 0deg)"
        );

        let green = [0, 255, 0];
        assert_eq!(
            format_overlay_color(green, OverlayColorFormat::Hex),
            "#00FF00"
        );
        assert_eq!(
            format_overlay_color(green, OverlayColorFormat::Rgb),
            "rgb(0, 255, 0)"
        );
        assert_eq!(
            format_overlay_color(green, OverlayColorFormat::Hsl),
            "hsl(120deg, 100%, 50%)"
        );
        assert_eq!(
            format_overlay_color(green, OverlayColorFormat::Oklch),
            "oklch(86.6% 0.295 142.5deg)"
        );
    }

    #[test]
    fn color_format_cycles_in_order() {
        assert_eq!(
            next_color_format(OverlayColorFormat::Hex),
            OverlayColorFormat::Rgb
        );
        assert_eq!(
            next_color_format(OverlayColorFormat::Rgb),
            OverlayColorFormat::Hsl
        );
        assert_eq!(
            next_color_format(OverlayColorFormat::Hsl),
            OverlayColorFormat::Oklch
        );
        assert_eq!(
            next_color_format(OverlayColorFormat::Oklch),
            OverlayColorFormat::Hex
        );
    }

    #[test]
    fn loupe_placement_flips_quadrants_near_all_edges_and_negative_monitor() {
        let pill = (280.0, 52.0);
        let primary = MonitorBounds {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };

        let center = place_loupe_and_pill((500, 400), primary, pill);
        assert!(center.loupe_center.0 > 500.0);
        assert!(center.loupe_center.1 > 400.0);
        assert_placement_in_monitor(center, primary);

        let near_right = place_loupe_and_pill((1890, 400), primary, pill);
        assert!(near_right.loupe_center.0 < 1890.0);
        assert!(near_right.loupe_center.1 > 400.0);
        assert_placement_in_monitor(near_right, primary);

        let near_bottom = place_loupe_and_pill((500, 1050), primary, pill);
        assert!(near_bottom.loupe_center.0 > 500.0);
        assert!(near_bottom.loupe_center.1 < 1050.0);
        assert_placement_in_monitor(near_bottom, primary);

        let near_br = place_loupe_and_pill((1900, 1060), primary, pill);
        assert!(near_br.loupe_center.0 < 1900.0);
        assert!(near_br.loupe_center.1 < 1060.0);
        assert_placement_in_monitor(near_br, primary);

        let near_tl = place_loupe_and_pill((5, 5), primary, pill);
        assert!(near_tl.loupe_center.0 > 5.0);
        assert!(near_tl.loupe_center.1 > 5.0);
        assert_placement_in_monitor(near_tl, primary);

        let neg = MonitorBounds {
            left: -1920,
            top: -1080,
            right: 0,
            bottom: 0,
        };
        for cursor in [
            (-1000, -500),
            (-20, -20),
            (-1900, -1060),
            (-20, -1060),
            (-1900, -20),
        ] {
            let placed = place_loupe_and_pill(cursor, neg, pill);
            assert_placement_in_monitor(placed, neg);
        }
        let neg_br = place_loupe_and_pill((-20, -20), neg, pill);
        assert!(neg_br.loupe_center.0 < -20.0);
        assert!(neg_br.loupe_center.1 < -20.0);
    }

    #[test]
    fn selection_rect_normalization_and_validation() {
        let fwd = normalize_selection_rect((100, 200), (260, 320), 1920, 1080);
        assert_eq!(
            fwd,
            SelectionRect {
                x: 100,
                y: 200,
                width: 160,
                height: 120,
            }
        );
        assert!(is_valid_ocr_selection(fwd));

        let rev = normalize_selection_rect((260, 320), (100, 200), 1920, 1080);
        assert_eq!(rev, fwd);

        let clamped = normalize_selection_rect((-50, -10), (2000, 1200), 1920, 1080);
        assert_eq!(
            clamped,
            SelectionRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            }
        );

        let too_narrow = normalize_selection_rect((10, 10), (15, 30), 100, 100);
        assert!(!is_valid_ocr_selection(too_narrow));
        let too_short = normalize_selection_rect((10, 10), (30, 15), 100, 100);
        assert!(!is_valid_ocr_selection(too_short));
        let exact_min = normalize_selection_rect((10, 10), (16, 16), 100, 100);
        assert!(is_valid_ocr_selection(exact_min));

        let mapped = selection_to_screen_region(-1920, -1080, fwd);
        assert_eq!(mapped, (-1820, -880, 160, 120));
    }

    #[test]
    fn selection_badge_flips_below_near_top_edge() {
        let monitor = MonitorBounds {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let near_top = SelectionRect {
            x: 100,
            y: 10,
            width: 200,
            height: 80,
        };
        let badge = place_selection_badge(near_top, monitor, (160.0, 28.0));
        assert!(badge.top >= (near_top.y as f32 + near_top.height as f32));

        let mid = SelectionRect {
            x: 100,
            y: 300,
            width: 200,
            height: 80,
        };
        let badge_above = place_selection_badge(mid, monitor, (160.0, 28.0));
        assert!(badge_above.bottom <= mid.y as f32);
    }

    #[test]
    fn nudge_pixel_clamps_to_snapshot_bounds() {
        assert_eq!(nudge_pixel((0, 0), -1, -1, 100, 50), (0, 0));
        assert_eq!(nudge_pixel((99, 49), 1, 1, 100, 50), (99, 49));
        assert_eq!(nudge_pixel((10, 20), 1, 0, 100, 50), (11, 20));
        assert_eq!(nudge_pixel((10, 20), 0, -1, 100, 50), (10, 19));
    }

    #[test]
    fn step_zoom_cells_cycles_and_clamps() {
        assert_eq!(step_zoom_cells(11, 120), 7);
        assert_eq!(step_zoom_cells(7, 120), 7);
        assert_eq!(step_zoom_cells(7, -120), 11);
        assert_eq!(step_zoom_cells(11, -120), 15);
        assert_eq!(step_zoom_cells(15, -120), 21);
        assert_eq!(step_zoom_cells(21, -120), 21);
        assert_eq!(step_zoom_cells(21, 120), 15);
        assert_eq!(step_zoom_cells(11, 0), 11);
    }

    #[test]
    fn snapshot_validation_and_bgra_sampling() {
        let snap = OverlaySnapshot {
            origin_x: -100,
            origin_y: -50,
            width: 2,
            height: 2,
            bgra: vec![
                0x33, 0x57, 0xFF, 0xFF, 0x00, 0xFF, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0xFF, 0x10, 0x20,
                0x30, 0xFF,
            ],
        };
        assert!(validate_snapshot(&snap).is_ok());
        assert_eq!(sample_snapshot_rgb(&snap, 0, 0), Some([0xFF, 0x57, 0x33]));
        assert_eq!(sample_snapshot_rgb(&snap, 1, 0), Some([0x00, 0xFF, 0x00]));
        assert_eq!(sample_snapshot_rgb(&snap, 0, 1), Some([0x00, 0x00, 0xFF]));
        assert_eq!(sample_snapshot_rgb(&snap, 1, 1), Some([0x30, 0x20, 0x10]));
        assert_eq!(sample_snapshot_rgb(&snap, -1, 0), None);
        assert_eq!(sample_snapshot_rgb(&snap, 2, 0), None);
        assert_eq!(sample_snapshot_rgb(&snap, 0, 2), None);

        let zero_dim = OverlaySnapshot {
            origin_x: 0,
            origin_y: 0,
            width: 0,
            height: 10,
            bgra: vec![],
        };
        assert!(validate_snapshot(&zero_dim).is_err());

        let bad_len = OverlaySnapshot {
            origin_x: 0,
            origin_y: 0,
            width: 2,
            height: 2,
            bgra: vec![0; 12],
        };
        assert!(validate_snapshot(&bad_len).is_err());

        let overflow_end = OverlaySnapshot {
            origin_x: 0,
            origin_y: 0,
            width: u32::MAX,
            height: 0x4000_0001,
            bgra: Vec::new(),
        };
        assert_eq!(
            sample_snapshot_rgb(&overflow_end, 0x3FFF_FFFF, 0x4000_0000),
            None
        );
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
            4 => 0u32..=4_000u32,
            1 => Just(0u32),
            1 => Just(MIN_SELECTION_PX.saturating_sub(1)),
            1 => Just(MIN_SELECTION_PX),
            1 => Just(i32::MAX as u32),
            1 => Just(u32::MAX),
            2 => any::<u32>(),
        ]
    }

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

    fn arb_monitor_bounds() -> impl Strategy<Value = MonitorBounds> {
        (
            arb_extreme_i32(),
            arb_extreme_i32(),
            arb_extreme_i32(),
            arb_extreme_i32(),
        )
            .prop_map(|(left, top, right, bottom)| MonitorBounds {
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
        fn normalize_selection_rect_and_ocr_validity_hold_for_extreme_inputs(
            sx in arb_extreme_i32(),
            sy in arb_extreme_i32(),
            ex in arb_extreme_i32(),
            ey in arb_extreme_i32(),
            max_w in arb_extreme_u32(),
            max_h in arb_extreme_u32(),
        ) {
            let fwd = normalize_selection_rect((sx, sy), (ex, ey), max_w, max_h);
            let rev = normalize_selection_rect((ex, ey), (sx, sy), max_w, max_h);
            prop_assert_eq!(fwd, rev);
            prop_assert!(fwd.x >= 0);
            prop_assert!(fwd.y >= 0);
            prop_assert!(u64::from(fwd.x as u32) + u64::from(fwd.width) <= u64::from(max_w));
            prop_assert!(u64::from(fwd.y as u32) + u64::from(fwd.height) <= u64::from(max_h));
            prop_assert_eq!(
                is_valid_ocr_selection(fwd),
                fwd.width >= MIN_SELECTION_PX && fwd.height >= MIN_SELECTION_PX
            );
            if max_w < MIN_SELECTION_PX || max_h < MIN_SELECTION_PX {
                prop_assert!(!is_valid_ocr_selection(fwd));
            }
        }

        #[test]
        fn nudge_pixel_always_stays_in_bounds(
            px in arb_extreme_i32(),
            py in arb_extreme_i32(),
            dx in arb_extreme_i32(),
            dy in arb_extreme_i32(),
            width in arb_extreme_u32(),
            height in arb_extreme_u32(),
        ) {
            let (nx, ny) = nudge_pixel((px, py), dx, dy, width, height);
            prop_assert!(nx >= 0);
            prop_assert!(ny >= 0);
            if width > 0 {
                prop_assert!((nx as u32) < width);
            } else {
                prop_assert_eq!(nx, 0);
            }
            if height > 0 {
                prop_assert!((ny as u32) < height);
            } else {
                prop_assert_eq!(ny, 0);
            }
        }

        #[test]
        fn place_loupe_and_pill_never_panics_and_produces_finite_geometry(
            cx in arb_extreme_i32(),
            cy in arb_extreme_i32(),
            monitor in arb_monitor_bounds(),
            pill_w in arb_wild_f32(),
            pill_h in arb_wild_f32(),
        ) {
            let placed = place_loupe_and_pill((cx, cy), monitor, (pill_w, pill_h));
            prop_assert!(placed.loupe_center.0.is_finite());
            prop_assert!(placed.loupe_center.1.is_finite());
            prop_assert!(placed.loupe_radius.is_finite() && placed.loupe_radius > 0.0);
            prop_assert!(placed.pill_rect.left.is_finite());
            prop_assert!(placed.pill_rect.top.is_finite());
            prop_assert!(placed.pill_rect.right.is_finite());
            prop_assert!(placed.pill_rect.bottom.is_finite());
            prop_assert!(placed.pill_rect.left <= placed.pill_rect.right);
            prop_assert!(placed.pill_rect.top <= placed.pill_rect.bottom);
        }

        #[test]
        fn place_loupe_and_pill_stays_inside_fitting_monitor(
            mon_l in -10_000i32..=10_000i32,
            mon_t in -10_000i32..=10_000i32,
            mon_w in 400i32..=4_000i32,
            mon_h in 400i32..=4_000i32,
            cur_x in -15_000i32..=15_000i32,
            cur_y in -15_000i32..=15_000i32,
            pill_w in 1.0f32..=360.0f32,
            pill_h in 1.0f32..=180.0f32,
        ) {
            let monitor = MonitorBounds {
                left: mon_l,
                top: mon_t,
                right: mon_l + mon_w,
                bottom: mon_t + mon_h,
            };
            let diam = LOUPE_RADIUS * 2.0;
            let m = MONITOR_EDGE_MARGIN;
            let placed = place_loupe_and_pill((cur_x, cur_y), monitor, (pill_w, pill_h));
            let (lx, ly) = placed.loupe_center;
            let r = placed.loupe_radius;
            let ml = monitor.left as f32 + m;
            let mt = monitor.top as f32 + m;
            let mr = monitor.right as f32 - m;
            let mb = monitor.bottom as f32 - m;

            if (mon_w as f32) >= diam.max(pill_w) + 2.0 * m
                && (mon_h as f32) >= diam + LOUPE_PILL_GAP + pill_h + 2.0 * m
            {
                prop_assert!(lx - r >= ml - 0.01);
                prop_assert!(lx + r <= mr + 0.01);
                prop_assert!(ly - r >= mt - 0.01);
                prop_assert!(ly + r <= mb + 0.01);
                prop_assert!(placed.pill_rect.left >= ml - 0.01);
                prop_assert!(placed.pill_rect.right <= mr + 0.01);
                prop_assert!(placed.pill_rect.top >= mt - 0.01);
                prop_assert!(placed.pill_rect.bottom <= mb + 0.01);
            }
        }

        #[test]
        fn place_selection_badge_is_finite_and_clamped_within_fitting_monitor(
            sel_x in arb_extreme_i32(),
            sel_y in arb_extreme_i32(),
            sel_w in arb_extreme_u32(),
            sel_h in arb_extreme_u32(),
            monitor in arb_monitor_bounds(),
            badge_w in arb_wild_f32(),
            badge_h in arb_wild_f32(),
        ) {
            let sel = SelectionRect {
                x: sel_x,
                y: sel_y,
                width: sel_w,
                height: sel_h,
            };
            let rect = place_selection_badge(sel, monitor, (badge_w, badge_h));
            prop_assert!(rect.left.is_finite());
            prop_assert!(rect.top.is_finite());
            prop_assert!(rect.right.is_finite());
            prop_assert!(rect.bottom.is_finite());
            prop_assert!(rect.left <= rect.right);
            prop_assert!(rect.top <= rect.bottom);
        }

        #[test]
        fn place_selection_badge_stays_inside_fitting_monitor(
            mon_l in -10_000i32..=10_000i32,
            mon_t in -10_000i32..=10_000i32,
            mon_w in 250i32..=4_000i32,
            mon_h in 100i32..=4_000i32,
            sel_x in -15_000i32..=15_000i32,
            sel_y in -15_000i32..=15_000i32,
            sel_w in 0u32..=4_000u32,
            sel_h in 0u32..=4_000u32,
            badge_w in 1.0f32..=220.0f32,
            badge_h in 1.0f32..=80.0f32,
        ) {
            let monitor = MonitorBounds {
                left: mon_l,
                top: mon_t,
                right: mon_l + mon_w,
                bottom: mon_t + mon_h,
            };
            let sel = SelectionRect {
                x: sel_x,
                y: sel_y,
                width: sel_w,
                height: sel_h,
            };
            let rect = place_selection_badge(sel, monitor, (badge_w, badge_h));
            let margin = 8.0f32;
            prop_assert!(rect.left >= monitor.left as f32 + margin - 0.01);
            prop_assert!(rect.right <= monitor.right as f32 - margin + 0.01);
            prop_assert!(rect.top >= monitor.top as f32 + margin - 0.01);
            prop_assert!(rect.bottom <= monitor.bottom as f32 - margin + 0.01);
        }
    }
}
