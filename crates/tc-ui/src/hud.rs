//! Floating translucent Raycast-style HUD pill (`"Copied to Clipboard"`,
//! `"Pinned"`, `"Left Half"`, etc.) rendered via pure Win32 + Direct2D.
//!
//! Uses a 32-bit premultiplied BGRA offscreen DIB painted once with Direct2D
//! (`ID2D1DCRenderTarget`) and presented atomically via `UpdateLayeredWindow`
//! before the window is ever revealed — eliminating first-frame flashes, DWM
//! layered-swapchain flicker, and overlapping-toast strobing while animating
//! opacity smoothly on the GPU compositor.

use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Instant;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Direct2D::{
    Common::{
        D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
        D2D_RECT_F,
    },
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1RadialGradientBrush,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_GAMMA_2_2,
    D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_METRICS, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetMonitorInfoW,
    MonitorFromPoint, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForSystem, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, IsWindow, KillTimer, PostMessageW, PostQuitMessage, RegisterClassExW,
    RemovePropW, SetPropW, SetTimer, SetWindowLongPtrW, ShowWindow, TranslateMessage,
    UpdateLayeredWindow, CREATESTRUCTW, GWLP_USERDATA, MSG, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_CLOSE,
    WM_DESTROY, WM_ERASEBKGND, WM_NCCREATE, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows_numerics::Vector2;

const HUD_TIMER_ANIM: usize = 1;
const HUD_ANIM_INTERVAL_MS: u32 = 16;

/// Smooth GPU-composited lifecycle (ms): fast crisp fade-in, readable hold, clean dissolve.
const HUD_FADE_IN_MS: u64 = 90;
const HUD_HOLD_MS: u64 = 1050;
const HUD_FADE_OUT_MS: u64 = 180;
const HUD_TOTAL_MS: u64 = HUD_FADE_IN_MS + HUD_HOLD_MS + HUD_FADE_OUT_MS;

/// Compact capsule geometry in DIPs (sleeker & smaller than legacy 44 DIP brick).
const HUD_HEIGHT_DIP: f32 = 32.0;
const HUD_MIN_WIDTH_DIP: f32 = 84.0;
const HUD_MAX_WIDTH_DIP: f32 = 290.0;
const HUD_HORIZONTAL_PAD_DIP: f32 = 14.0;
const HUD_FONT_SIZE_DIP: f32 = 12.0;
const HUD_BOTTOM_OFFSET_DIP: f32 = 62.0;

/// Transparent shadow halo margin around the capsule inside the layered DIB (in DIPs).
const SHADOW_PAD_X_DIP: f32 = 8.0;
const SHADOW_PAD_TOP_DIP: f32 = 6.0;
const SHADOW_PAD_BOTTOM_DIP: f32 = 12.0;

/// RAII guard for a Win32 memory `HDC` (`DeleteDC` on drop).
struct OwnedDc(HDC);

impl Drop for OwnedDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is a memory DC created by `CreateCompatibleDC` and owned exclusively here.
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

/// RAII guard for a Win32 `HBITMAP` (`DeleteObject` on drop).
struct OwnedBitmap(HBITMAP);

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is owned exclusively here and deselected before drop.
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }
}

/// RAII guard restoring the previous GDI object selected into a memory `HDC`
/// before the selected bitmap is destroyed.
struct SelectedGdiObject<'a> {
    dc: &'a OwnedDc,
    prev: HGDIOBJ,
}

impl Drop for SelectedGdiObject<'_> {
    fn drop(&mut self) {
        if !self.prev.is_invalid() {
            // SAFETY: `self.dc.0` outlives this guard (`'a`), and `self.prev` was returned by `SelectObject`.
            unsafe {
                let _ = SelectObject(self.dc.0, self.prev);
            }
        }
    }
}

/// Tracks the currently visible HUD window so rapid consecutive toasts replace
/// cleanly instead of overlapping and strobing at the same screen coordinates.
static ACTIVE_HUD_HWND: AtomicIsize = AtomicIsize::new(0);

struct HudState {
    started_at: Instant,
    last_alpha: u8,
}

/// Compute the compact capsule width in DIPs from the measured DirectWrite text width.
pub(crate) fn hud_pill_width_dip(measured_text_w: f32) -> f32 {
    (measured_text_w.ceil() + HUD_HORIZONTAL_PAD_DIP * 2.0)
        .clamp(HUD_MIN_WIDTH_DIP, HUD_MAX_WIDTH_DIP)
}

/// Compute global opacity (`0..=255`) for `elapsed_ms`, or `None` once the HUD should close.
pub(crate) fn hud_alpha_for_elapsed(elapsed_ms: u64) -> Option<u8> {
    if elapsed_ms >= HUD_TOTAL_MS {
        return None;
    }
    let opacity = if elapsed_ms < HUD_FADE_IN_MS {
        let t = (elapsed_ms as f32 / HUD_FADE_IN_MS as f32).clamp(0.0, 1.0);
        // Smooth ease-out cubic fade-in starting from subtle non-zero visibility.
        let eased = 1.0 - (1.0 - t).powi(3);
        0.15 + 0.85 * eased
    } else if elapsed_ms < HUD_FADE_IN_MS + HUD_HOLD_MS {
        1.0
    } else {
        let out_ms = elapsed_ms - (HUD_FADE_IN_MS + HUD_HOLD_MS);
        let t = (out_ms as f32 / HUD_FADE_OUT_MS as f32).clamp(0.0, 1.0);
        // Smooth ease-in-out dissolve.
        1.0 - t * t * (3.0 - 2.0 * t)
    };
    Some((opacity * 255.0).round().clamp(0.0, 255.0) as u8)
}

/// Show a brief floating HUD pill near the lower center of the active monitor.
///
/// Non-blocking, focus-safe, click-through, fullscreen-game-aware, and zero-flicker.
pub fn show_hud(message: impl Into<String>, dark: bool) {
    let text = message.into();
    if text.trim().is_empty() || is_fullscreen_busy() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("yal-hud".to_string())
        .spawn(move || {
            let _ = run_hud_window(&text, dark);
        });
}

/// Suppress floating HUD notifications while the user is in a D3D fullscreen game
/// or presentation mode (`SHQueryUserNotificationState`).
fn is_fullscreen_busy() -> bool {
    unsafe {
        SHQueryUserNotificationState().is_ok_and(|state| {
            state == QUNS_RUNNING_D3D_FULL_SCREEN
                || state == QUNS_BUSY
                || state == QUNS_PRESENTATION_MODE
        })
    }
}

fn dismiss_previous_hud(except_raw: isize) {
    let prev = ACTIVE_HUD_HWND.load(Ordering::SeqCst);
    if prev != 0 && prev != except_raw {
        let prev_hwnd = HWND(prev as *mut c_void);
        unsafe {
            if IsWindow(Some(prev_hwnd)).as_bool() {
                let _ = PostMessageW(Some(prev_hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn run_hud_window(text: &str, dark: bool) -> Result<(), String> {
    let instance = unsafe { HINSTANCE(GetModuleHandleW(None).map_err(|e| e.to_string())?.0) };
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: Default::default(),
        lpfnWndProc: Some(hud_wnd_proc),
        hInstance: instance,
        lpszClassName: w!("YalHudPill"),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassExW(&class);
    }

    let mut cursor = POINT::default();
    let _ = unsafe { GetCursorPos(&mut cursor) };
    let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
    let mut dpi_x = 0u32;
    let mut dpi_y = 0u32;
    let dpi = unsafe {
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
            && dpi_x >= 96
        {
            dpi_x
        } else {
            GetDpiForSystem().max(96)
        }
    } as f32;
    let scale = dpi / 96.0;

    let d2d_factory: ID2D1Factory = unsafe {
        D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
            .map_err(|e| format!("D2D factory failed: {e}"))?
    };
    let dwrite: IDWriteFactory = unsafe {
        DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
            .map_err(|e| format!("DWrite factory failed: {e}"))?
    };

    let ui_family =
        crate::paint::resolve_font_family(&dwrite, &[crate::paint::FONT_FAMILY, "Segoe UI"]);
    let ui_family_wide: Vec<u16> = ui_family.encode_utf16().chain(std::iter::once(0)).collect();
    let fmt = unsafe {
        dwrite
            .CreateTextFormat(
                PCWSTR(ui_family_wide.as_ptr()),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                HUD_FONT_SIZE_DIP,
                w!("en-us"),
            )
            .map_err(|e| format!("DWrite format failed: {e}"))?
    };
    unsafe {
        let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
        let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        if let Ok(sign) = dwrite.CreateEllipsisTrimmingSign(&fmt) {
            let _ = fmt.SetTrimming(&trimming, &sign);
        }
    }

    let wide: Vec<u16> = text.encode_utf16().collect();
    let measured_w = unsafe {
        dwrite
            .CreateTextLayout(&wide, &fmt, HUD_MAX_WIDTH_DIP * 2.0, HUD_HEIGHT_DIP)
            .ok()
            .and_then(|layout| {
                let mut m = DWRITE_TEXT_METRICS::default();
                layout
                    .GetMetrics(&mut m)
                    .ok()
                    .map(|()| m.widthIncludingTrailingWhitespace)
            })
            .unwrap_or_else(|| text.chars().count() as f32 * 6.8)
    };

    let pill_w_dip = hud_pill_width_dip(measured_w);
    let pill_h_dip = HUD_HEIGHT_DIP;
    let total_w_dip = pill_w_dip + SHADOW_PAD_X_DIP * 2.0;
    let total_h_dip = pill_h_dip + SHADOW_PAD_TOP_DIP + SHADOW_PAD_BOTTOM_DIP;

    let total_w_px = (total_w_dip * scale).round().max(1.0) as i32;
    let total_h_px = (total_h_dip * scale).round().max(1.0) as i32;

    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let _ = unsafe { GetMonitorInfoW(monitor, &mut info) };
    let x = info.rcWork.left + (info.rcWork.right - info.rcWork.left - total_w_px) / 2;
    let pill_bottom_y = info.rcWork.bottom - (HUD_BOTTOM_OFFSET_DIP * scale).round() as i32;
    let y = pill_bottom_y - ((pill_h_dip + SHADOW_PAD_TOP_DIP) * scale).round() as i32;

    // Render the entire capsule + soft shadow + crisp grayscale text into an
    // offscreen 32-bit premultiplied BGRA DIB BEFORE creating or showing the window.
    // Drop order (reverse declaration): `_selected` -> `_dib` -> `mem_dc`.
    let raw_dc = unsafe { CreateCompatibleDC(None) };
    if raw_dc.is_invalid() {
        return Err("CreateCompatibleDC failed".to_string());
    }
    let mem_dc = OwnedDc(raw_dc);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: total_w_px,
            biHeight: -total_h_px, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let dib = OwnedBitmap(
        unsafe { CreateDIBSection(Some(mem_dc.0), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }
            .map_err(|err| format!("CreateDIBSection failed: {err}"))?,
    );
    let selected = SelectedGdiObject {
        dc: &mem_dc,
        prev: unsafe { SelectObject(mem_dc.0, dib.0.into()) },
    };

    unsafe {
        render_hud_to_dc(
            &d2d_factory,
            &dwrite,
            &fmt,
            &wide,
            mem_dc.0,
            total_w_px,
            total_h_px,
            dpi,
            pill_w_dip,
            pill_h_dip,
            dark,
        )?;
    }

    // Close any previous HUD before presenting the new one so toasts never stack.
    dismiss_previous_hud(0);

    let initial_alpha = hud_alpha_for_elapsed(0).unwrap_or(255);
    let state_ptr = Box::into_raw(Box::new(HudState {
        started_at: Instant::now(),
        last_alpha: initial_alpha,
    }));

    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED,
            w!("YalHudPill"),
            PCWSTR::null(),
            WS_POPUP,
            x,
            y,
            total_w_px,
            total_h_px,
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
            return Err(err.to_string());
        }
    };

    let prev = ACTIVE_HUD_HWND.swap(hwnd.0 as isize, Ordering::SeqCst);
    unsafe {
        let _ = SetPropW(
            hwnd,
            w!("YalExcludeFg"),
            Some(HANDLE(std::ptr::dangling_mut::<c_void>())),
        );
    }
    if prev != 0 && prev != hwnd.0 as isize {
        let prev_hwnd = HWND(prev as *mut c_void);
        unsafe {
            if IsWindow(Some(prev_hwnd)).as_bool() {
                let _ = PostMessageW(Some(prev_hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }

    unsafe {
        let pt_dst = POINT { x, y };
        let size = SIZE {
            cx: total_w_px,
            cy: total_h_px,
        };
        let pt_src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: initial_alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            None,
            Some(&pt_dst),
            Some(&size),
            Some(mem_dc.0),
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );

        // Bitmap is now committed to DWM; release GDI resources cleanly via RAII before the message loop.
        drop(selected);
        drop(dib);
        drop(mem_dc);

        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetTimer(Some(hwnd), HUD_TIMER_ANIM, HUD_ANIM_INTERVAL_MS, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = KillTimer(Some(hwnd), HUD_TIMER_ANIM);
            let _ = RemovePropW(hwnd, w!("YalExcludeFg"));
            let _ = ACTIVE_HUD_HWND.compare_exchange(
                hwnd.0 as isize,
                0,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        drop(Box::from_raw(state_ptr));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
unsafe fn render_hud_to_dc(
    factory: &ID2D1Factory,
    dwrite: &IDWriteFactory,
    fmt: &windows::Win32::Graphics::DirectWrite::IDWriteTextFormat,
    wide_text: &[u16],
    mem_dc: windows::Win32::Graphics::Gdi::HDC,
    total_w_px: i32,
    total_h_px: i32,
    dpi: f32,
    pill_w_dip: f32,
    pill_h_dip: f32,
    dark: bool,
) -> Result<(), String> {
    let props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: dpi,
        dpiY: dpi,
        usage: D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE,
        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
    };
    let target: ID2D1DCRenderTarget = factory
        .CreateDCRenderTarget(&props)
        .map_err(|e| format!("CreateDCRenderTarget failed: {e}"))?;
    let bind_rc = RECT {
        left: 0,
        top: 0,
        right: total_w_px,
        bottom: total_h_px,
    };
    target
        .BindDC(mem_dc, &bind_rc)
        .map_err(|e| format!("BindDC failed: {e}"))?;

    target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    // Grayscale antialiasing guarantees crisp, halo-free alpha on premultiplied layered windows.
    target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

    let left = SHADOW_PAD_X_DIP;
    let top = SHADOW_PAD_TOP_DIP;
    let right = left + pill_w_dip;
    let bottom = top + pill_h_dip;
    let radius = pill_h_dip * 0.5;

    let clear = D2D1_COLOR_F {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };
    let bg = if dark {
        D2D1_COLOR_F {
            r: 0.11,
            g: 0.11,
            b: 0.125,
            a: 0.94,
        }
    } else {
        D2D1_COLOR_F {
            r: 0.985,
            g: 0.985,
            b: 0.99,
            a: 0.96,
        }
    };
    let border_col = if dark {
        D2D1_COLOR_F {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.15,
        }
    } else {
        D2D1_COLOR_F {
            r: 0.06,
            g: 0.08,
            b: 0.12,
            a: 0.12,
        }
    };
    let fg_col = if dark {
        D2D1_COLOR_F {
            r: 0.96,
            g: 0.965,
            b: 0.985,
            a: 1.0,
        }
    } else {
        D2D1_COLOR_F {
            r: 0.09,
            g: 0.10,
            b: 0.13,
            a: 1.0,
        }
    };

    target.BeginDraw();
    target.Clear(Some(&clear));

    // Soft 3-layer feathered drop shadow under the capsule.
    let shadow_layers: [(f32, f32, f32); 3] = if dark {
        [(5.0, 4.0, 0.06), (3.0, 2.5, 0.10), (1.2, 1.0, 0.16)]
    } else {
        [(5.0, 4.0, 0.03), (3.0, 2.5, 0.055), (1.2, 1.0, 0.09)]
    };
    for (spread, dy, alpha) in shadow_layers {
        let shadow_col = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: alpha,
        };
        if let Ok(brush) = target.CreateSolidColorBrush(&shadow_col, None) {
            let rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: left - spread * 0.45,
                    top: top + dy - spread * 0.25,
                    right: right + spread * 0.45,
                    bottom: bottom + dy + spread * 0.55,
                },
                radiusX: radius + spread * 0.45,
                radiusY: radius + spread * 0.45,
            };
            target.FillRoundedRectangle(&rr, &brush);
        }
    }

    // Crisp translucent capsule fill + subtle top-center ambient glow + double-bevel rim.
    let pill_rr = D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left,
            top,
            right,
            bottom,
        },
        radiusX: radius,
        radiusY: radius,
    };
    if let Ok(bg_brush) = target.CreateSolidColorBrush(&bg, None) {
        target.FillRoundedRectangle(&pill_rr, &bg_brush);
    }
    // Soft top-center ambient specular sheen (`opacity: 0.14` dark / `0.24` light).
    let glow_stops = [
        D2D1_GRADIENT_STOP {
            position: 0.0,
            color: D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: if dark { 0.10 } else { 0.35 },
            },
        },
        D2D1_GRADIENT_STOP {
            position: 1.0,
            color: D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.0,
            },
        },
    ];
    let glow_props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
        center: Vector2 {
            X: left + pill_w_dip * 0.5,
            Y: top,
        },
        gradientOriginOffset: Vector2 { X: 0.0, Y: 0.0 },
        radiusX: pill_w_dip * 0.55,
        radiusY: pill_h_dip * 0.85,
    };
    if let Ok(collection) =
        target.CreateGradientStopCollection(&glow_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
    {
        if let Ok(glow_brush) = target.CreateRadialGradientBrush(&glow_props, None, &collection) {
            let _: &ID2D1RadialGradientBrush = &glow_brush;
            target.FillRoundedRectangle(&pill_rr, &glow_brush);
        }
    }
    // Outer subtle dark keyline on Dark mode + crisp inner hairline rim.
    if dark {
        let outer_dark = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.65,
        };
        if let Ok(ob) = target.CreateSolidColorBrush(&outer_dark, None) {
            target.DrawRoundedRectangle(&pill_rr, &ob, 1.0, None);
        }
    }
    if let Ok(border_brush) = target.CreateSolidColorBrush(&border_col, None) {
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: left + 0.75,
                top: top + 0.75,
                right: right - 0.75,
                bottom: bottom - 0.75,
            },
            radiusX: (radius - 0.75).max(1.0),
            radiusY: (radius - 0.75).max(1.0),
        };
        target.DrawRoundedRectangle(
            &rr,
            &border_brush,
            if dpi >= 192.0 { 0.5 } else { 1.0 },
            None,
        );
    }

    // Centered crisp text.
    let text_box_w = (pill_w_dip - HUD_HORIZONTAL_PAD_DIP * 1.4).max(20.0);
    if let (Ok(layout), Ok(fg_brush)) = (
        dwrite.CreateTextLayout(wide_text, fmt, text_box_w, pill_h_dip),
        target.CreateSolidColorBrush(&fg_col, None),
    ) {
        let mut metrics = DWRITE_TEXT_METRICS::default();
        let text_h = if layout.GetMetrics(&mut metrics).is_ok() {
            metrics.height
        } else {
            16.0
        };
        let text_x = left + (pill_w_dip - text_box_w) * 0.5;
        let text_y = top + (pill_h_dip - text_h) * 0.5 - 0.5;
        target.DrawTextLayout(
            Vector2 {
                X: text_x,
                Y: text_y,
            },
            &layout,
            &fg_brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
        );
    }

    target
        .EndDraw(None, None)
        .map_err(|e| format!("HUD EndDraw failed: {e}"))?;
    Ok(())
}

unsafe extern "system" fn hud_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        hud_wnd_proc_inner(hwnd, message, wparam, lparam)
    }))
    .unwrap_or_else(|_| DefWindowProcW(hwnd, message, wparam, lparam))
}

unsafe fn hud_wnd_proc_inner(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lparam.0 as *const CREATESTRUCTW);
        let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HudState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    match message {
        WM_ERASEBKGND => LRESULT(1),
        WM_CLOSE => {
            let _ = KillTimer(Some(hwnd), HUD_TIMER_ANIM);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == HUD_TIMER_ANIM {
                let state = &mut *ptr;
                let elapsed = state.started_at.elapsed().as_millis() as u64;
                match hud_alpha_for_elapsed(elapsed) {
                    Some(alpha) => {
                        if alpha != state.last_alpha {
                            state.last_alpha = alpha;
                            let blend = BLENDFUNCTION {
                                BlendOp: AC_SRC_OVER as u8,
                                BlendFlags: 0,
                                SourceConstantAlpha: alpha,
                                AlphaFormat: AC_SRC_ALPHA as u8,
                            };
                            let _ = UpdateLayeredWindow(
                                hwnd,
                                None,
                                None,
                                None,
                                None,
                                None,
                                COLORREF(0),
                                Some(&blend),
                                ULW_ALPHA,
                            );
                        }
                    }
                    None => {
                        let _ = KillTimer(Some(hwnd), HUD_TIMER_ANIM);
                        let _ = DestroyWindow(hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(Some(hwnd), HUD_TIMER_ANIM);
            let _ = RemovePropW(hwnd, w!("YalExcludeFg"));
            let _ = ACTIVE_HUD_HWND.compare_exchange(
                hwnd.0 as isize,
                0,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hud_pill_width_clamps_to_compact_bounds() {
        assert_eq!(hud_pill_width_dip(20.0), HUD_MIN_WIDTH_DIP);
        assert_eq!(hud_pill_width_dip(100.0), 128.0);
        assert_eq!(hud_pill_width_dip(500.0), HUD_MAX_WIDTH_DIP);
    }

    #[test]
    fn hud_alpha_fades_in_holds_and_fades_out_cleanly() {
        let a0 = hud_alpha_for_elapsed(0).expect("initial alpha");
        let a_mid_in = hud_alpha_for_elapsed(HUD_FADE_IN_MS / 2).expect("fade-in alpha");
        let a_hold = hud_alpha_for_elapsed(HUD_FADE_IN_MS + 100).expect("hold alpha");
        let a_mid_out = hud_alpha_for_elapsed(HUD_FADE_IN_MS + HUD_HOLD_MS + HUD_FADE_OUT_MS / 2)
            .expect("fade-out alpha");
        assert!(a0 > 0 && a0 < a_mid_in);
        assert!(a_mid_in < a_hold);
        assert_eq!(a_hold, 255);
        assert!(a_mid_out > 0 && a_mid_out < 255);
        assert_eq!(hud_alpha_for_elapsed(HUD_TOTAL_MS), None);
    }
}
