//! Shared thread-local Direct2D / DirectWrite factories, geometry primitives,
//! typography helpers, and idle working-set reclamation.

use std::cell::RefCell;
use std::mem::ManuallyDrop;

use windows::core::{w, HRESULT, PCWSTR};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::{
    Common::{
        D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW,
        D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_F,
        D2D_SIZE_U,
    },
    D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1LinearGradientBrush,
    ID2D1PathGeometry, ID2D1RadialGradientBrush, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_CAP_STYLE_ROUND, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_GAMMA_2_2,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_LINE_JOIN_ROUND, D2D1_PRESENT_OPTIONS_IMMEDIATELY, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_METRICS, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
use windows::Win32::System::Memory::{GetProcessHeap, HeapCompact, HEAP_FLAGS};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows_numerics::Vector2;

use crate::theme::Color;

pub(crate) const FONT_FAMILY: &str = "Segoe UI Variable Text";
pub(crate) const DISPLAY_FONT_FAMILY: &str = "Segoe UI Variable Display";
pub(crate) const MONO_FONT_FAMILY: &str = "Cascadia Mono";
pub(crate) const EMOJI_FONT_FAMILY: &str = "Segoe UI Emoji";
pub(crate) const D2DERR_RECREATE_TARGET_HRESULT: HRESULT = HRESULT(0x8899_000C_u32 as i32);

// Store shared factories inside `ManuallyDrop` so Windows never invokes COM
// `IUnknown::Release()` inside `LdrShutdownProcess` TLS teardown (which raises
// `0x0000087a` in `KERNELBASE.dll` when `d2d1.dll`/`dwrite.dll` are detaching).
// Callers invoke `release_thread_d2d_factories()` explicitly before thread/app exit.
thread_local! {
    static D2D_FACTORY: RefCell<Option<ManuallyDrop<ID2D1Factory>>> = const { RefCell::new(None) };
    static DWRITE_FACTORY: RefCell<Option<ManuallyDrop<IDWriteFactory>>> = const { RefCell::new(None) };
}

/// Axis-aligned rectangle in device-independent pixels (DIPs) shared across
/// layout, Direct2D rendering, and mouse/keyboard hit-testing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DipRect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl DipRect {
    #[inline]
    pub const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    #[inline]
    pub const fn xywh(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self::new(x, y, x + w, y + h)
    }

    #[inline]
    pub fn width(self) -> f32 {
        (self.right - self.left).max(0.0)
    }

    #[inline]
    pub fn height(self) -> f32 {
        (self.bottom - self.top).max(0.0)
    }

    #[inline]
    pub fn center_x(self) -> f32 {
        (self.left + self.right) * 0.5
    }

    #[inline]
    pub fn center_y(self) -> f32 {
        (self.top + self.bottom) * 0.5
    }

    #[inline]
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }

    #[inline]
    pub fn intersects(self, other: Self) -> bool {
        self.left < other.right
            && self.right > other.left
            && self.top < other.bottom
            && self.bottom > other.top
    }

    #[inline]
    pub fn expand(self, delta: f32) -> Self {
        Self::new(
            self.left - delta,
            self.top - delta,
            self.right + delta,
            self.bottom + delta,
        )
    }

    #[inline]
    pub fn translated_y(self, dy: f32) -> Self {
        Self::new(self.left, self.top + dy, self.right, self.bottom + dy)
    }

    #[inline]
    pub const fn to_d2d(self) -> D2D_RECT_F {
        d2d_rect(self.left, self.top, self.right, self.bottom)
    }

    #[inline]
    pub const fn to_rounded(self, radius: f32) -> D2D1_ROUNDED_RECT {
        d2d_rounded(self.left, self.top, self.right, self.bottom, radius)
    }
}

/// Lazily creates or clones the current thread's shared single-threaded Direct2D factory.
pub(crate) fn shared_d2d_factory() -> Result<ID2D1Factory, String> {
    D2D_FACTORY.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(existing) = guard.as_ref() {
            return Ok((**existing).clone());
        }
        // SAFETY: Valid Direct2D factory creation with no external pointers.
        let factory: ID2D1Factory = unsafe {
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|error| format!("Direct2D could not start: {error}"))?
        };
        *guard = Some(ManuallyDrop::new(factory.clone()));
        Ok(factory)
    })
}

/// Lazily creates or clones the current thread's shared DirectWrite factory.
pub(crate) fn shared_dwrite_factory() -> Result<IDWriteFactory, String> {
    DWRITE_FACTORY.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(existing) = guard.as_ref() {
            return Ok((**existing).clone());
        }
        // SAFETY: DirectWrite shared factory creation is self-contained.
        let dwrite: IDWriteFactory = unsafe {
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|error| format!("DirectWrite could not start: {error}"))?
        };
        *guard = Some(ManuallyDrop::new(dwrite.clone()));
        Ok(dwrite)
    })
}

/// Explicitly releases this thread's cached Direct2D and DirectWrite factories
/// before thread or process shutdown so COM `Release()` runs safely outside
/// Windows' `LdrShutdownProcess` TLS destructor phase.
pub(crate) fn release_thread_d2d_factories() {
    let _ = D2D_FACTORY.try_with(|slot| {
        if let Some(factory) = slot.borrow_mut().take() {
            drop(ManuallyDrop::into_inner(factory));
        }
    });
    let _ = DWRITE_FACTORY.try_with(|slot| {
        if let Some(dwrite) = slot.borrow_mut().take() {
            drop(ManuallyDrop::into_inner(dwrite));
        }
    });
}

/// Compacts the process heap so freed blocks return to the OS without calling
/// `SetProcessWorkingSetSizeEx(-1, -1)` / `EmptyWorkingSet`.
///
/// Forcibly emptying the working set on hide strips hot code, Direct2D/DirectWrite,
/// and hotkey-hook pages down to `< 1 MiB` without reducing private commit, causing
/// thousands of hard page faults when reopening the launcher after an idle period.
pub(crate) fn trim_idle_working_set() {
    // SAFETY: Standard Win32 process heap compaction on the current process's default heap.
    unsafe {
        if let Ok(heap) = GetProcessHeap() {
            let _ = HeapCompact(heap, HEAP_FLAGS(0));
        }
    }
}

#[inline]
pub(crate) const fn to_d2d(color: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: color.red,
        g: color.green,
        b: color.blue,
        a: color.alpha,
    }
}

#[inline]
pub(crate) fn rgba_f(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a,
    }
}

#[inline]
pub(crate) const fn d2d_rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

#[inline]
pub(crate) const fn d2d_rounded(
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    radius: f32,
) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: d2d_rect(left, top, right, bottom),
        radiusX: radius,
        radiusY: radius,
    }
}

pub(crate) fn create_hwnd_render_target(
    factory: &ID2D1Factory,
    hwnd: HWND,
    dpi: f32,
    use_client_rect: bool,
) -> Result<(ID2D1HwndRenderTarget, ID2D1SolidColorBrush, (u32, u32)), String> {
    let dpi = dpi.max(96.0);
    let (px_w, px_h) = if use_client_rect {
        let mut client = RECT::default();
        // SAFETY: `GetClientRect` writes to a stack `RECT`.
        let _ = unsafe { GetClientRect(hwnd, &mut client) };
        (
            (client.right - client.left).max(1) as u32,
            (client.bottom - client.top).max(1) as u32,
        )
    } else {
        (1, 1)
    };
    let props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_R8G8B8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: dpi,
        dpiY: dpi,
        usage: D2D1_RENDER_TARGET_USAGE_NONE,
        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
    };
    let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
        hwnd,
        pixelSize: D2D_SIZE_U {
            width: px_w,
            height: px_h,
        },
        // DWM composes every top-level window tear-free on Windows 10/11;
        // skipping VSync inside `EndDraw` removes up to 16.6 ms of reveal and
        // keystroke latency.
        presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
    };
    // SAFETY: `hwnd` and properties are valid for Direct2D render target creation.
    let target = unsafe {
        factory
            .CreateHwndRenderTarget(&props, &hwnd_props)
            .map_err(|e| format!("render target creation failed: {e}"))?
    };
    // SAFETY: Creating a reusable solid-color brush on `target`.
    let brush = unsafe {
        target
            .CreateSolidColorBrush(&to_d2d(Color::rgba(0, 0, 0, 0)), None)
            .map_err(|e| format!("solid brush creation failed: {e}"))?
    };
    Ok((target, brush, (px_w, px_h)))
}

pub(crate) fn create_round_stroke_style(factory: &ID2D1Factory) -> Option<ID2D1StrokeStyle> {
    let props = D2D1_STROKE_STYLE_PROPERTIES {
        startCap: D2D1_CAP_STYLE_ROUND,
        endCap: D2D1_CAP_STYLE_ROUND,
        dashCap: D2D1_CAP_STYLE_ROUND,
        lineJoin: D2D1_LINE_JOIN_ROUND,
        miterLimit: 10.0,
        ..Default::default()
    };
    // SAFETY: Self-contained stroke style creation on `factory`.
    unsafe { factory.CreateStrokeStyle(&props, None).ok() }
}

pub(crate) fn end_draw_ok(target: &ID2D1HwndRenderTarget) -> bool {
    // SAFETY: Caller has an active `BeginDraw` session on `target`.
    unsafe {
        !matches!(
            target.EndDraw(None, None),
            Err(err) if err.code() == D2DERR_RECREATE_TARGET_HRESULT
        )
    }
}

pub(crate) fn resolve_font_family<'a>(dwrite: &IDWriteFactory, candidates: &[&'a str]) -> &'a str {
    let mut collection = None;
    // SAFETY: Queries the shared system font collection from `dwrite`.
    if unsafe { dwrite.GetSystemFontCollection(&mut collection, false) }.is_ok() {
        if let Some(col) = collection {
            for &family in candidates {
                let wide: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
                let mut idx = 0u32;
                let mut exists = windows::core::BOOL(0);
                // SAFETY: `wide` is null-terminated UTF-16.
                if unsafe { col.FindFamilyName(PCWSTR(wide.as_ptr()), &mut idx, &mut exists) }
                    .is_ok()
                    && exists.as_bool()
                {
                    return family;
                }
            }
        }
    }
    candidates.last().copied().unwrap_or("Segoe UI")
}

pub(crate) fn resolved_ui_font_family(dwrite: &IDWriteFactory) -> &'static str {
    static UI_FAMILY: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    UI_FAMILY.get_or_init(|| resolve_font_family(dwrite, &[FONT_FAMILY, "Segoe UI"]))
}

pub(crate) fn resolved_display_font_family(dwrite: &IDWriteFactory) -> &'static str {
    static DISPLAY_FAMILY: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    DISPLAY_FAMILY.get_or_init(|| {
        resolve_font_family(dwrite, &[DISPLAY_FONT_FAMILY, FONT_FAMILY, "Segoe UI"])
    })
}

pub(crate) fn resolved_mono_font_family(dwrite: &IDWriteFactory) -> &'static str {
    static MONO_FAMILY: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    MONO_FAMILY
        .get_or_init(|| resolve_font_family(dwrite, &[MONO_FONT_FAMILY, "Consolas", "Courier New"]))
}

pub(crate) fn system_has_segoe_ui_variable() -> bool {
    shared_dwrite_factory()
        .ok()
        .is_some_and(|dwrite| resolved_ui_font_family(&dwrite) == FONT_FAMILY)
}

pub(crate) fn create_text_format(
    dwrite: &IDWriteFactory,
    family: &str,
    weight: DWRITE_FONT_WEIGHT,
    size: f32,
    alignment: DWRITE_TEXT_ALIGNMENT,
    wrap: bool,
) -> Result<IDWriteTextFormat, String> {
    let resolved = if family == FONT_FAMILY {
        resolved_ui_font_family(dwrite)
    } else if family == DISPLAY_FONT_FAMILY {
        resolved_display_font_family(dwrite)
    } else if family == MONO_FONT_FAMILY {
        resolved_mono_font_family(dwrite)
    } else {
        family
    };
    let wide_family: Vec<u16> = resolved.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide_family` and `w!("en-us")` are valid null-terminated UTF-16 strings.
    unsafe {
        let format = dwrite
            .CreateTextFormat(
                PCWSTR(wide_family.as_ptr()),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("en-us"),
            )
            .map_err(|error| format!("the font {family} could not be prepared: {error}"))?;
        let _ = format.SetWordWrapping(if wrap {
            DWRITE_WORD_WRAPPING_WRAP
        } else {
            DWRITE_WORD_WRAPPING_NO_WRAP
        });
        let _ = format.SetTextAlignment(alignment);
        Ok(format)
    }
}

pub(crate) fn dwrite_format(
    dwrite: &IDWriteFactory,
    family: &str,
    weight: DWRITE_FONT_WEIGHT,
    size: f32,
    alignment: DWRITE_TEXT_ALIGNMENT,
) -> Result<IDWriteTextFormat, String> {
    create_text_format(dwrite, family, weight, size, alignment, false)
}

pub(crate) fn dwrite_format_wrapped(
    dwrite: &IDWriteFactory,
    family: &str,
    weight: DWRITE_FONT_WEIGHT,
    size: f32,
    alignment: DWRITE_TEXT_ALIGNMENT,
) -> Result<IDWriteTextFormat, String> {
    create_text_format(dwrite, family, weight, size, alignment, true)
}

pub(crate) fn apply_ellipsis_trimming(
    dwrite: &IDWriteFactory,
    formats: &[&IDWriteTextFormat],
) -> Result<(), String> {
    let trimming = DWRITE_TRIMMING {
        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
        delimiter: 0,
        delimiterCount: 0,
    };
    for &fmt in formats {
        // SAFETY: `fmt` is a live `IDWriteTextFormat` created by `dwrite`.
        unsafe {
            let sign = dwrite
                .CreateEllipsisTrimmingSign(fmt)
                .map_err(|e| format!("the ellipsis could not be prepared: {e}"))?;
            fmt.SetTrimming(&trimming, &sign)
                .map_err(|e| format!("the text could not be trimmed: {e}"))?;
        }
    }
    Ok(())
}

pub(crate) fn create_text_layout(
    dwrite: &IDWriteFactory,
    format: &IDWriteTextFormat,
    text: &str,
    max_w: f32,
    max_h: f32,
) -> Option<IDWriteTextLayout> {
    if text.is_empty() || max_w <= 0.0 || max_h <= 0.0 {
        return None;
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: `wide` is valid UTF-16 and `format` is a live `IDWriteTextFormat`.
    unsafe { dwrite.CreateTextLayout(&wide, format, max_w, max_h).ok() }
}

pub(crate) fn measure_layout(layout: &IDWriteTextLayout) -> (f32, f32) {
    let mut metrics = DWRITE_TEXT_METRICS::default();
    // SAFETY: `metrics` is a valid mutable stack struct.
    if unsafe { layout.GetMetrics(&mut metrics) }.is_ok() {
        (metrics.widthIncludingTrailingWhitespace, metrics.height)
    } else {
        (0.0, 0.0)
    }
}

pub(crate) fn measure_width(layout: &IDWriteTextLayout) -> f32 {
    measure_layout(layout).0
}

pub(crate) fn measure_height(layout: &IDWriteTextLayout) -> f32 {
    measure_layout(layout).1
}

pub(crate) fn shortcut_keycap_tokens(shortcut: &str) -> Vec<String> {
    let trimmed = shortcut.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.contains('+') {
        let tokens: Vec<String> = trimmed
            .split('+')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if !tokens.is_empty() {
            return tokens;
        }
    }
    vec![trimmed.to_string()]
}

pub(crate) fn build_launch_ring_geometry_scaled(
    factory: &ID2D1Factory,
    scale: f32,
) -> (Option<ID2D1PathGeometry>, Option<ID2D1PathGeometry>) {
    let r = 7.2 * scale;
    let (a_start, a_end) = (10.0_f32.to_radians(), (-100.0_f32).to_radians());
    let start = Vector2 {
        X: r * a_start.cos(),
        Y: r * a_start.sin(),
    };
    let end = Vector2 {
        X: r * a_end.cos(),
        Y: r * a_end.sin(),
    };

    // SAFETY: Building immutable `ID2D1PathGeometry` figures on `factory`.
    let ring = unsafe {
        factory.CreatePathGeometry().ok().and_then(|geo| {
            let sink = geo.Open().ok()?;
            sink.BeginFigure(start, D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: end,
                size: D2D_SIZE_F {
                    width: r,
                    height: r,
                },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_LARGE,
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close().ok()?;
            Some(geo)
        })
    };

    // SAFETY: Building immutable `ID2D1PathGeometry` figures on `factory`.
    let arrow = unsafe {
        factory.CreatePathGeometry().ok().and_then(|geo| {
            let sink = geo.Open().ok()?;
            let pt = |x: f32, y: f32| Vector2 {
                X: x * scale,
                Y: y * scale,
            };
            sink.BeginFigure(pt(-1.6, 1.6), D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddLine(pt(6.4, -6.4));
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.BeginFigure(pt(1.8, -6.4), D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddLine(pt(6.4, -6.4));
            sink.AddLine(pt(6.4, -1.8));
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close().ok()?;
            Some(geo)
        })
    };

    (ring, arrow)
}

#[inline]
pub(crate) fn set_brush(brush: &ID2D1SolidColorBrush, color: Color) -> &ID2D1SolidColorBrush {
    // SAFETY: `brush` is a valid COM solid-color brush.
    unsafe {
        brush.SetColor(&to_d2d(color));
    }
    brush
}

#[inline]
pub(crate) fn fill_rect_d2d(
    target: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    rect: DipRect,
    color: Color,
) {
    // SAFETY: `target` is inside `BeginDraw` and `brush` is bound to `target`.
    unsafe {
        target.FillRectangle(&rect.to_d2d(), set_brush(brush, color));
    }
}

#[inline]
pub(crate) fn fill_rounded_d2d(
    target: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    rect: DipRect,
    radius: f32,
    color: Color,
) {
    // SAFETY: `target` is inside `BeginDraw` and `brush` is bound to `target`.
    unsafe {
        target.FillRoundedRectangle(&rect.to_rounded(radius), set_brush(brush, color));
    }
}

#[inline]
pub(crate) fn stroke_rounded_d2d(
    target: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    rect: DipRect,
    radius: f32,
    width: f32,
    color: Color,
    stroke: Option<&ID2D1StrokeStyle>,
) {
    // SAFETY: `target` is inside `BeginDraw` and `brush` is bound to `target`.
    unsafe {
        target.DrawRoundedRectangle(
            &rect.to_rounded(radius),
            set_brush(brush, color),
            width,
            stroke,
        );
    }
}

#[inline]
pub(crate) fn fill_ellipse_d2d(
    target: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    center: (f32, f32),
    radius: (f32, f32),
    color: Color,
) {
    let ell = D2D1_ELLIPSE {
        point: Vector2 {
            X: center.0,
            Y: center.1,
        },
        radiusX: radius.0,
        radiusY: radius.1,
    };
    // SAFETY: `target` is inside `BeginDraw` and `brush` is bound to `target`.
    unsafe {
        target.FillEllipse(&ell, set_brush(brush, color));
    }
}

#[inline]
pub(crate) fn stroke_ellipse_d2d(
    target: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    center: (f32, f32),
    radius: (f32, f32),
    width: f32,
    color: Color,
    stroke: Option<&ID2D1StrokeStyle>,
) {
    let ell = D2D1_ELLIPSE {
        point: Vector2 {
            X: center.0,
            Y: center.1,
        },
        radiusX: radius.0,
        radiusY: radius.1,
    };
    // SAFETY: `target` is inside `BeginDraw` and `brush` is bound to `target`.
    unsafe {
        target.DrawEllipse(&ell, set_brush(brush, color), width, stroke);
    }
}

#[inline]
pub(crate) fn draw_line_d2d(
    target: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    p0: (f32, f32),
    p1: (f32, f32),
    width: f32,
    color: Color,
    stroke: Option<&ID2D1StrokeStyle>,
) {
    // SAFETY: `target` is inside `BeginDraw` and `brush` is bound to `target`.
    unsafe {
        target.DrawLine(
            Vector2 { X: p0.0, Y: p0.1 },
            Vector2 { X: p1.0, Y: p1.1 },
            set_brush(brush, color),
            width,
            stroke,
        );
    }
}

#[inline]
pub(crate) fn draw_text_d2d(
    target: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    layout: &IDWriteTextLayout,
    origin: (f32, f32),
    color: Color,
    color_font: bool,
) {
    let opts = if color_font {
        D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT
    } else {
        D2D1_DRAW_TEXT_OPTIONS_CLIP
    };
    // SAFETY: `target` is inside `BeginDraw`, `layout` and `brush` are valid COM objects.
    unsafe {
        target.DrawTextLayout(
            Vector2 {
                X: origin.0,
                Y: origin.1,
            },
            layout,
            set_brush(brush, color),
            opts,
        );
    }
}

pub(crate) fn linear_gradient_brush(
    target: &ID2D1HwndRenderTarget,
    start: (f32, f32),
    end: (f32, f32),
    stops: &[(f32, Color)],
) -> Option<ID2D1LinearGradientBrush> {
    let d2d_stops: Vec<D2D1_GRADIENT_STOP> = stops
        .iter()
        .map(|&(pos, col)| D2D1_GRADIENT_STOP {
            position: pos,
            color: to_d2d(col),
        })
        .collect();
    // SAFETY: Creating a gradient stop collection and linear gradient brush on `target`.
    unsafe {
        let collection = target
            .CreateGradientStopCollection(&d2d_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            .ok()?;
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: Vector2 {
                X: start.0,
                Y: start.1,
            },
            endPoint: Vector2 { X: end.0, Y: end.1 },
        };
        target
            .CreateLinearGradientBrush(&props, None, &collection)
            .ok()
    }
}

pub(crate) fn radial_gradient_brush(
    target: &ID2D1HwndRenderTarget,
    center: (f32, f32),
    radius: (f32, f32),
    stops: &[(f32, Color)],
) -> Option<ID2D1RadialGradientBrush> {
    let d2d_stops: Vec<D2D1_GRADIENT_STOP> = stops
        .iter()
        .map(|&(pos, col)| D2D1_GRADIENT_STOP {
            position: pos,
            color: to_d2d(col),
        })
        .collect();
    // SAFETY: Creating a gradient stop collection and radial gradient brush on `target`.
    unsafe {
        let collection = target
            .CreateGradientStopCollection(&d2d_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            .ok()?;
        let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
            center: Vector2 {
                X: center.0,
                Y: center.1,
            },
            gradientOriginOffset: Vector2 { X: 0.0, Y: 0.0 },
            radiusX: radius.0,
            radiusY: radius.1,
        };
        target
            .CreateRadialGradientBrush(&props, None, &collection)
            .ok()
    }
}

pub(crate) fn draw_vertical_fade_d2d(
    target: &ID2D1HwndRenderTarget,
    rect: DipRect,
    top_color: Color,
    bottom_color: Color,
) {
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    if let Some(grad) = linear_gradient_brush(
        target,
        (rect.left, rect.top),
        (rect.left, rect.bottom),
        &[(0.0, top_color), (1.0, bottom_color)],
    ) {
        // SAFETY: `target` is inside `BeginDraw` and `grad` is bound to `target`.
        unsafe {
            target.FillRectangle(&rect.to_d2d(), &grad);
        }
    }
}
