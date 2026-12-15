//! Shared Win32 windowing, GDI RAII guards, child `EDIT` helpers (with volatile UTF-16 wipe),
//! DWM chrome, foreground focus handoff, monitor DPI geometry, and frozen-screen overlay helpers.

use std::ffi::c_void;

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, COLORREF, ERROR_CLASS_ALREADY_EXISTS, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT,
    POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Direct2D::{
    Common::{D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_SIZE_U},
    ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1SolidColorBrush, D2D1_BITMAP_PROPERTIES,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_IMMEDIATELY, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
};
use windows::Win32::Graphics::DirectWrite::IDWriteFactory;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMNCRP_ENABLED, DWMWA_BORDER_COLOR, DWMWA_NCRENDERING_POLICY,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteDC, DeleteObject, GetMonitorInfoW, InvalidateRect,
    MonitorFromPoint, ScreenToClient, SelectObject, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, FF_SWISS, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, OUT_TT_PRECIS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::SetWindowTheme;
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForSystem, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, SendInput, SetFocus, TrackMouseEvent, INPUT, INPUT_0,
    INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, TME_LEAVE, TRACKMOUSEEVENT,
    VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, CallWindowProcW, DefWindowProcW, DispatchMessageW,
    GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, LoadCursorW,
    PostQuitMessage, RegisterClassExW, RemovePropW, SendMessageW, SetForegroundWindow, SetPropW,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW, TranslateMessage, ASFW_ANY,
    CREATESTRUCTW, GWLP_USERDATA, HWND_NOTOPMOST, HWND_TOPMOST, MSG, SPI_GETHIGHCONTRAST,
    SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_SHOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    WM_SETTEXT, WNDCLASSEXW, WNDCLASS_STYLES, WNDPROC,
};

use crate::capture_overlay::OverlaySnapshot;
use crate::d2d_shared::{d2d_rect, rgba_f, shared_d2d_factory, shared_dwrite_factory, DipRect};
use crate::theme::{Appearance, Color, Theme};

pub(crate) const EM_SETCUEBANNER: u32 = 0x1501;
pub(crate) const EM_SETSEL: u32 = 0x00B1;
pub(crate) const EM_SETPASSWORDCHAR: u32 = 0x00CC;

/// RAII wrapper for a Win32 `HFONT` (`DeleteObject` on drop).
pub(crate) struct OwnedFont(pub(crate) HFONT);

impl OwnedFont {
    #[inline]
    pub(crate) fn raw(&self) -> HFONT {
        self.0
    }
}

impl Drop for OwnedFont {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an owned GDI font handle created by `CreateFontW`.
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }
}

/// RAII wrapper for a Win32 `HBRUSH` (`DeleteObject` on drop).
pub(crate) struct OwnedBrush(pub(crate) HBRUSH);

impl OwnedBrush {
    pub(crate) fn solid(color: Color) -> Self {
        // SAFETY: `CreateSolidBrush` creates an owned GDI brush from a packed `COLORREF`.
        Self(unsafe { CreateSolidBrush(pack_colorref(color)) })
    }

    #[inline]
    pub(crate) fn raw(&self) -> HBRUSH {
        self.0
    }
}

impl Drop for OwnedBrush {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an owned GDI brush handle created by `CreateSolidBrush`.
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }
}

/// RAII guard for a Win32 memory `HDC` (`DeleteDC` on drop).
pub(crate) struct OwnedDc(pub(crate) HDC);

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
pub(crate) struct OwnedBitmap(pub(crate) HBITMAP);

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
pub(crate) struct SelectedGdiObject<'a> {
    pub(crate) dc: &'a OwnedDc,
    pub(crate) prev: HGDIOBJ,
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

pub(crate) fn create_ui_font(dpi: u32, size_dip: f32, var_weight: i32) -> OwnedFont {
    let (face, weight) = if crate::d2d_shared::system_has_segoe_ui_variable() {
        (w!("Segoe UI Variable Text"), var_weight)
    } else {
        (w!("Segoe UI"), 400)
    };
    let height = -((size_dip * (dpi.max(96) as f32 / 96.0)).round() as i32);
    // SAFETY: `CreateFontW` with valid static UTF-16 typeface name.
    OwnedFont(unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_TT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            FF_SWISS.0 as u32,
            face,
        )
    })
}

#[inline]
pub(crate) fn pack_colorref(c: Color) -> COLORREF {
    let r = (c.red.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (c.green.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (c.blue.clamp(0.0, 1.0) * 255.0).round() as u32;
    COLORREF(r | (g << 8) | (b << 16))
}

pub(crate) fn zeroize_u16_slice(buf: &mut [u16]) {
    for word in buf {
        // SAFETY: `word` is a valid mutable reference inside `buf`; volatile write prevents elision.
        unsafe {
            std::ptr::write_volatile(word, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

#[inline]
pub(crate) fn to_wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) unsafe fn set_edit_text(edit: HWND, text: &str) {
    if edit.0.is_null() {
        return;
    }
    let mut wide = to_wide_null(text);
    let _ = SendMessageW(
        edit,
        WM_SETTEXT,
        Some(WPARAM(0)),
        Some(LPARAM(wide.as_ptr() as isize)),
    );
    zeroize_u16_slice(&mut wide);
}

pub(crate) unsafe fn read_edit_text(edit: HWND) -> String {
    if edit.0.is_null() {
        return String::new();
    }
    let len = GetWindowTextLengthW(edit).max(0) as usize;
    if len == 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len + 1];
    let n = (GetWindowTextW(edit, &mut buf).max(0) as usize).min(buf.len());
    let text = String::from_utf16_lossy(&buf[..n]);
    zeroize_u16_slice(&mut buf);
    text
}

pub(crate) unsafe fn set_cue_banner(edit: HWND, text: &str) {
    if !edit.0.is_null() {
        let wide = to_wide_null(text);
        let _ = SendMessageW(
            edit,
            EM_SETCUEBANNER,
            Some(WPARAM(1)),
            Some(LPARAM(wide.as_ptr() as isize)),
        );
    }
}

pub(crate) unsafe fn apply_edit_explorer_theme(edit: HWND, appearance: Appearance) {
    if !edit.0.is_null() {
        let theme_name = match appearance {
            Appearance::Dark => w!("DarkMode_Explorer"),
            Appearance::Light => w!("Explorer"),
        };
        let _ = SetWindowTheme(edit, theme_name, None);
    }
}

pub(crate) unsafe fn call_prev_wndproc(
    orig: isize,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if orig != 0 {
        let prev_proc: WNDPROC = Some(std::mem::transmute::<
            isize,
            unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        >(orig));
        CallWindowProcW(prev_proc, hwnd, msg, wparam, lparam)
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

#[inline]
pub(crate) unsafe fn set_dpi_aware() {
    let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
}

pub(crate) unsafe fn register_window_class(
    class_name: PCWSTR,
    wnd_proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    style: WNDCLASS_STYLES,
    cursor_id: PCWSTR,
) -> Result<HINSTANCE, String> {
    let instance = HINSTANCE(
        GetModuleHandleW(None)
            .map_err(|e| format!("failed to resolve module handle: {e}"))?
            .0,
    );
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style,
        lpfnWndProc: Some(wnd_proc),
        hInstance: instance,
        hCursor: LoadCursorW(None, cursor_id).unwrap_or_default(),
        lpszClassName: class_name,
        ..Default::default()
    };
    if RegisterClassExW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err(format!(
            "window class registration failed: {:?}",
            GetLastError()
        ));
    }
    Ok(instance)
}

#[inline]
pub(crate) unsafe fn catch_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    f: impl FnOnce() -> LRESULT,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| DefWindowProcW(hwnd, msg, wparam, lparam))
}

#[inline]
pub(crate) unsafe fn extract_nccreate_userdata(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let create = &*(lparam.0 as *const CREATESTRUCTW);
    let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[inline]
pub(crate) unsafe fn get_window_state_ptr<T>(hwnd: HWND) -> *mut T {
    if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
        std::ptr::null_mut()
    } else {
        GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut T
    }
}

#[inline]
pub(crate) const fn unpack_lparam_xy(lparam: LPARAM) -> (i32, i32) {
    (
        (lparam.0 & 0xFFFF) as i16 as i32,
        ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    )
}

#[inline]
pub(crate) fn unpack_lparam_dip(lparam: LPARAM, dpi: f32) -> (f32, f32) {
    let scale = dpi.max(96.0) / 96.0;
    let (x, y) = unpack_lparam_xy(lparam);
    (x as f32 / scale, y as f32 / scale)
}

#[inline]
pub(crate) unsafe fn screen_lparam_to_client_dip(
    hwnd: HWND,
    lparam: LPARAM,
    dpi: f32,
) -> (f32, f32) {
    let (x, y) = unpack_lparam_xy(lparam);
    let mut pt = POINT { x, y };
    let _ = ScreenToClient(hwnd, &mut pt);
    let scale = dpi.max(96.0) / 96.0;
    (pt.x as f32 / scale, pt.y as f32 / scale)
}

pub(crate) unsafe fn ensure_mouse_leave_tracking(hwnd: HWND, tracking: &mut bool) {
    if !*tracking {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        if TrackMouseEvent(&mut tme).is_ok() {
            *tracking = true;
        }
    }
}

#[inline]
pub(crate) unsafe fn key_modifiers() -> (bool, bool, bool) {
    (
        (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0,
        (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0,
        (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0,
    )
}

#[inline]
pub(crate) fn shift_is_down() -> bool {
    // SAFETY: `GetKeyState` queries the current thread's virtual key state with no pointers.
    unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 }
}

#[inline]
pub(crate) unsafe fn tag_exclude_foreground(hwnd: HWND) {
    let _ = SetPropW(
        hwnd,
        w!("YalExcludeFg"),
        Some(HANDLE(std::ptr::dangling_mut::<c_void>())),
    );
}

#[inline]
pub(crate) unsafe fn untag_exclude_foreground(hwnd: HWND) {
    let _ = RemovePropW(hwnd, w!("YalExcludeFg"));
}

pub(crate) unsafe fn apply_dwm_chrome(hwnd: HWND, theme: &Theme) {
    tag_exclude_foreground(hwnd);
    let set_attr = |attr, ptr: *const c_void, size: usize| {
        let _ = DwmSetWindowAttribute(hwnd, attr, ptr, size as u32);
    };
    let nc_policy = DWMNCRP_ENABLED;
    set_attr(
        DWMWA_NCRENDERING_POLICY,
        &nc_policy as *const _ as *const c_void,
        std::mem::size_of_val(&nc_policy),
    );
    let corner = if is_high_contrast_enabled() {
        DWMWCP_DONOTROUND
    } else {
        DWMWCP_ROUND
    };
    set_attr(
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &corner as *const _ as *const c_void,
        std::mem::size_of_val(&corner),
    );
    let dark = BOOL::from(theme.appearance == Appearance::Dark);
    set_attr(
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        &dark as *const _ as *const c_void,
        std::mem::size_of_val(&dark),
    );
    let border_rgb = pack_colorref(theme.window_border_rgb());
    set_attr(
        DWMWA_BORDER_COLOR,
        &border_rgb as *const _ as *const c_void,
        std::mem::size_of_val(&border_rgb),
    );
}

unsafe fn is_high_contrast_enabled() -> bool {
    let mut hc = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    SystemParametersInfoW(
        SPI_GETHIGHCONTRAST,
        hc.cbSize,
        Some(&mut hc as *mut _ as *mut c_void),
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    )
    .is_ok()
        && (hc.dwFlags & HCF_HIGHCONTRASTON) != Default::default()
}

pub(crate) fn active_cursor_monitor_and_dpi() -> (HMONITOR, MONITORINFO, f32) {
    // SAFETY: Queries current cursor point, nearest monitor, effective DPI, and `MONITORINFO`.
    unsafe {
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
        let dpi = if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
            && dpi_x >= 96
        {
            dpi_x
        } else {
            GetDpiForSystem().max(96)
        } as f32;
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(monitor, &mut info);
        (monitor, info, dpi)
    }
}

pub(crate) fn compute_centered_rect_for_work_area_sized(
    work: RECT,
    dpi: f32,
    width_dip: f32,
    height_dip: f32,
    margin_px: i32,
) -> (i32, i32, i32, i32) {
    let scale = dpi.max(96.0) / 96.0;
    let work_w = (work.right - work.left).max(320);
    let work_h = (work.bottom - work.top).max(240);
    let px_w = ((width_dip * scale).round() as i32).min((work_w - margin_px).max(320));
    let px_h = ((height_dip * scale).round() as i32).min((work_h - margin_px).max(240));
    let x = (work.left + (work.right - work.left - px_w) / 2)
        .clamp(work.left, (work.right - px_w).max(work.left));
    let y = (work.top + (work.bottom - work.top - px_h) / 2)
        .clamp(work.top, (work.bottom - px_h).max(work.top));
    (x, y, px_w, px_h)
}

pub(crate) unsafe fn promote_popup_to_foreground(hwnd: HWND) {
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetWindowPos(
        hwnd,
        Some(HWND_TOPMOST),
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE,
    );
    let _ = SetWindowPos(
        hwnd,
        Some(HWND_NOTOPMOST),
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE,
    );
    let _ = BringWindowToTop(hwnd);
    bring_to_foreground_and_focus(hwnd, HWND(std::ptr::null_mut()), false);
    let _ = SetFocus(Some(hwnd));
}

pub(crate) unsafe fn bring_to_foreground_and_focus(hwnd: HWND, edit: HWND, reset_caret: bool) {
    if GetForegroundWindow() != hwnd {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let _ = SetForegroundWindow(hwnd);
    }

    if GetForegroundWindow() != hwnd {
        let foreground = GetForegroundWindow();
        let our_thread = GetCurrentThreadId();
        let fg_thread = if !foreground.0.is_null() {
            GetWindowThreadProcessId(foreground, None)
        } else {
            0
        };
        let attached = fg_thread != 0
            && fg_thread != our_thread
            && AttachThreadInput(our_thread, fg_thread, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        if GetForegroundWindow() != hwnd {
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
        }
        if attached {
            let _ = AttachThreadInput(our_thread, fg_thread, false);
        }
    }

    if GetForegroundWindow() != hwnd {
        let alt_physically_down = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
        let mk_input = |flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_MENU,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        if !alt_physically_down {
            let pulse = [
                mk_input(KEYEVENTF_EXTENDEDKEY),
                mk_input(KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
            ];
            let _ = SendInput(&pulse, std::mem::size_of::<INPUT>() as i32);
        } else {
            let dummy = [mk_input(KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP)];
            let _ = SendInput(&dummy, std::mem::size_of::<INPUT>() as i32);
        }
        let _ = SetForegroundWindow(hwnd);
    }

    if !edit.0.is_null() && IsWindow(Some(edit)).as_bool() {
        let _ = SetFocus(Some(edit));
        if reset_caret {
            let _ = SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(0)));
        }
    }
}

#[inline]
pub(crate) unsafe fn focus_overlay_window(hwnd: HWND) {
    bring_to_foreground_and_focus(hwnd, hwnd, false);
}

pub(crate) unsafe fn run_modal_overlay_loop(
    hwnd: HWND,
    snapshot: &OverlaySnapshot,
    finished: *const bool,
) {
    let _ = SetWindowPos(
        hwnd,
        Some(HWND_TOPMOST),
        snapshot.origin_x,
        snapshot.origin_y,
        snapshot.width as i32,
        snapshot.height as i32,
        SWP_SHOWWINDOW,
    );
    focus_overlay_window(hwnd);
    let _ = InvalidateRect(Some(hwnd), None, false);

    let mut msg = MSG::default();
    loop {
        if *finished {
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
}

pub(crate) unsafe fn restore_previous_foreground(hwnd: HWND, previous_foreground: Option<isize>) {
    let Some(raw) = previous_foreground.filter(|&raw| raw != 0) else {
        return;
    };
    let target = HWND(raw as *mut c_void);
    if target.0.is_null()
        || target == hwnd
        || !IsWindow(Some(target)).as_bool()
        || !IsWindowVisible(target).as_bool()
        || IsIconic(target).as_bool()
    {
        return;
    }
    let mut target_pid = 0u32;
    let target_thread = GetWindowThreadProcessId(target, Some(&mut target_pid));
    if target_pid != 0 {
        let _ = AllowSetForegroundWindow(target_pid);
    }
    let _ = SetForegroundWindow(target);
    if GetForegroundWindow() != target {
        let our_thread = GetCurrentThreadId();
        let attached = target_thread != 0
            && target_thread != our_thread
            && AttachThreadInput(our_thread, target_thread, true).as_bool();
        let _ = SetForegroundWindow(target);
        if attached {
            let _ = AttachThreadInput(our_thread, target_thread, false);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SelectionRect {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MonitorBounds {
    pub(crate) left: i32,
    pub(crate) top: i32,
    pub(crate) right: i32,
    pub(crate) bottom: i32,
}

impl MonitorBounds {
    #[inline]
    pub(crate) fn to_rect_f(self) -> DipRect {
        DipRect::new(
            self.left as f32,
            self.top as f32,
            self.right as f32,
            self.bottom as f32,
        )
    }
}

pub(crate) fn validate_overlay_snapshot(
    snapshot: &OverlaySnapshot,
    label: &str,
) -> Result<(), String> {
    if snapshot.width == 0 || snapshot.height == 0 {
        return Err(format!("{label} snapshot has zero dimensions"));
    }
    if i32::try_from(snapshot.width).is_err() || i32::try_from(snapshot.height).is_err() {
        return Err(format!("{label} snapshot dimensions exceed Win32 bounds"));
    }
    let expected = (snapshot.width as usize)
        .checked_mul(snapshot.height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| format!("{label} snapshot byte size overflowed"))?;
    if snapshot.bgra.len() != expected {
        return Err(format!(
            "{label} snapshot buffer length {} did not match expected {}",
            snapshot.bgra.len(),
            expected
        ));
    }
    Ok(())
}

pub(crate) fn sample_snapshot_rgb(snapshot: &OverlaySnapshot, x: i32, y: i32) -> Option<[u8; 3]> {
    if x < 0 || y < 0 || (x as u32) >= snapshot.width || (y as u32) >= snapshot.height {
        return None;
    }
    let offset = (y as usize)
        .checked_mul(snapshot.width as usize)?
        .checked_add(x as usize)?
        .checked_mul(4)?;
    let px = snapshot.bgra.get(offset..offset.checked_add(4)?)?;
    Some([px[2], px[1], px[0]])
}

pub(crate) fn normalize_selection_rect(
    start: (i32, i32),
    end: (i32, i32),
    max_w: u32,
    max_h: u32,
) -> SelectionRect {
    let max_x = i32::try_from(max_w).unwrap_or(i32::MAX);
    let max_y = i32::try_from(max_h).unwrap_or(i32::MAX);
    let sx = start.0.clamp(0, max_x);
    let sy = start.1.clamp(0, max_y);
    let ex = end.0.clamp(0, max_x);
    let ey = end.1.clamp(0, max_y);
    let (x0, y0) = (sx.min(ex), sy.min(ey));
    let (x1, y1) = (sx.max(ex), sy.max(ey));
    SelectionRect {
        x: x0,
        y: y0,
        width: x1.saturating_sub(x0) as u32,
        height: y1.saturating_sub(y0) as u32,
    }
}

pub(crate) fn active_overlay_monitor_bounds(
    snapshot: &OverlaySnapshot,
    local_pt: (i32, i32),
) -> MonitorBounds {
    let fallback = MonitorBounds {
        left: 0,
        top: 0,
        right: snapshot.width as i32,
        bottom: snapshot.height as i32,
    };
    let pt = POINT {
        x: snapshot.origin_x.saturating_add(local_pt.0),
        y: snapshot.origin_y.saturating_add(local_pt.1),
    };
    // SAFETY: `MonitorFromPoint` and `GetMonitorInfoW` take valid stack structs.
    let monitor = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return fallback;
    }
    let left = info
        .rcMonitor
        .left
        .saturating_sub(snapshot.origin_x)
        .clamp(0, fallback.right);
    let top = info
        .rcMonitor
        .top
        .saturating_sub(snapshot.origin_y)
        .clamp(0, fallback.bottom);
    let right = info
        .rcMonitor
        .right
        .saturating_sub(snapshot.origin_x)
        .clamp(0, fallback.right);
    let bottom = info
        .rcMonitor
        .bottom
        .saturating_sub(snapshot.origin_y)
        .clamp(0, fallback.bottom);
    if right > left && bottom > top {
        MonitorBounds {
            left,
            top,
            right,
            bottom,
        }
    } else {
        fallback
    }
}

pub(crate) fn initial_overlay_cursor(snapshot: &OverlaySnapshot) -> (i32, i32) {
    let mut screen_cursor = POINT::default();
    // SAFETY: `screen_cursor` is a valid mutable stack `POINT`.
    let _ = unsafe { GetCursorPos(&mut screen_cursor) };
    let max_x = i32::try_from(snapshot.width.saturating_sub(1)).unwrap_or(i32::MAX);
    let max_y = i32::try_from(snapshot.height.saturating_sub(1)).unwrap_or(i32::MAX);
    (
        screen_cursor
            .x
            .saturating_sub(snapshot.origin_x)
            .clamp(0, max_x),
        screen_cursor
            .y
            .saturating_sub(snapshot.origin_y)
            .clamp(0, max_y),
    )
}

pub(crate) fn upload_overlay_bgra_bitmap(
    target: &ID2D1HwndRenderTarget,
    width: u32,
    height: u32,
    bgra: &[u8],
) -> Result<ID2D1Bitmap, String> {
    if width == 0 || height == 0 {
        return Err("overlay bitmap has zero dimensions".to_string());
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "overlay bitmap byte size overflowed".to_string())?;
    if bgra.len() != expected {
        return Err(format!(
            "overlay bitmap buffer length {} did not match expected {}",
            bgra.len(),
            expected
        ));
    }
    let pitch = width
        .checked_mul(4)
        .ok_or_else(|| "snapshot stride overflowed".to_string())?;
    let bmp_props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_IGNORE,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    let size = D2D_SIZE_U { width, height };
    // SAFETY: `bgra` was validated to contain exactly `width * height * 4` bytes.
    unsafe {
        target
            .CreateBitmap(
                size,
                Some(bgra.as_ptr() as *const c_void),
                pitch,
                &bmp_props,
            )
            .map_err(|e| format!("failed to upload overlay bitmap: {e}"))
    }
}

#[allow(clippy::type_complexity)]
pub(crate) fn create_overlay_target_and_bitmap(
    hwnd: HWND,
    snapshot: &OverlaySnapshot,
) -> Result<
    (
        ID2D1Factory,
        IDWriteFactory,
        ID2D1HwndRenderTarget,
        ID2D1Bitmap,
        ID2D1SolidColorBrush,
    ),
    String,
> {
    let factory = shared_d2d_factory()?;
    let dwrite = shared_dwrite_factory()?;
    let px_format = D2D1_PIXEL_FORMAT {
        format: DXGI_FORMAT_B8G8R8A8_UNORM,
        alphaMode: D2D1_ALPHA_MODE_IGNORE,
    };
    let size = D2D_SIZE_U {
        width: snapshot.width,
        height: snapshot.height,
    };
    let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
        pixelFormat: px_format,
        dpiX: 96.0,
        dpiY: 96.0,
        usage: D2D1_RENDER_TARGET_USAGE_NONE,
        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
    };
    let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
        hwnd,
        pixelSize: size,
        presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
    };
    // SAFETY: `hwnd` is a valid live window handle and descriptor structs are initialized.
    let target = unsafe {
        let rt = factory
            .CreateHwndRenderTarget(&rt_props, &hwnd_props)
            .map_err(|e| format!("failed to create overlay render target: {e}"))?;
        rt.SetDpi(96.0, 96.0);
        rt
    };
    let bitmap =
        upload_overlay_bgra_bitmap(&target, snapshot.width, snapshot.height, &snapshot.bgra)?;
    // SAFETY: Creating a reusable solid-color brush on a live render target.
    let brush = unsafe {
        target
            .CreateSolidColorBrush(&rgba_f(255, 255, 255, 1.0), None)
            .map_err(|e| format!("failed to create overlay brush: {e}"))?
    };
    Ok((factory, dwrite, target, bitmap, brush))
}

pub(crate) fn paint_dim_outside_selection(
    target: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    full_w: f32,
    full_h: f32,
    sel: Option<SelectionRect>,
    scrim: D2D1_COLOR_F,
) {
    // SAFETY: `target` is inside `BeginDraw` and `brush` is bound to `target`.
    unsafe {
        brush.SetColor(&scrim);
        let Some(r) = sel else {
            target.FillRectangle(&d2d_rect(0.0, 0.0, full_w, full_h), brush);
            return;
        };
        let (x0, y0) = (r.x as f32, r.y as f32);
        let w_i32 = i32::try_from(r.width).unwrap_or(i32::MAX);
        let h_i32 = i32::try_from(r.height).unwrap_or(i32::MAX);
        let (x1, y1) = (
            r.x.saturating_add(w_i32) as f32,
            r.y.saturating_add(h_i32) as f32,
        );
        for band in [
            d2d_rect(0.0, 0.0, full_w, y0),
            d2d_rect(0.0, y1, full_w, full_h),
            d2d_rect(0.0, y0, x0, y1),
            d2d_rect(x1, y0, full_w, y1),
        ] {
            if band.right > band.left && band.bottom > band.top {
                target.FillRectangle(&band, brush);
            }
        }
    }
}
