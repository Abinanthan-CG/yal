//! Native Win32 + Direct2D + DirectWrite 5-step onboarding wizard window (`YalOnboardingWizard`).
//!
//! Runs on the exact same Win32 UI thread and `GetMessageW` message loop as `Palette`
//! with zero WebView2, zero worker threads, and zero duplicated Launch Ring vector geometry.

mod confetti;
mod renderer;
mod state;
mod steps;
#[cfg(test)]
mod tests;

pub use confetti::{
    ConfettiBurst, ConfettiParticle, CONFETTI_COLORS, CONFETTI_DURATION_SECS, CONFETTI_MAX_DT_SECS,
    CONFETTI_PARTICLE_COUNT, REDUCED_MOTION_DURATION_SECS,
};
pub use state::{
    default_tour_items, DipRect, HitTarget, OnboardingAppearance, OnboardingCallback,
    OnboardingConfig, OnboardingEvent, OnboardingOutcome, OnboardingReply, OnboardingState,
    OnboardingStep, OnboardingWindowMode, TourFeatureItem, APPEARANCE_CARD_RECTS, BACK_BTN_RECT,
    DOCK_RECT, HOTKEY_BANNER_RECT, LAUNCH_AT_LOGIN_RECT, PRIMARY_BTN_RECT, READY_CARD_RECT,
    RECORDER_BOX_RECT, RESET_HOTKEY_RECT, SKIP_BTN_RECT, STEP_PILL_RECT, TOUR_GRID_RECTS,
    WINDOW_MODE_CARD_RECTS,
};

use std::cell::Cell;
use std::ffi::c_void;
use std::rc::Rc;
use std::time::Instant;

use windows::core::{w, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, ScreenToClient,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForSystem, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_BACK, VK_CONTROL,
    VK_ESCAPE, VK_F4, VK_LEFT, VK_MENU, VK_R, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, CreateWindowExW, DefWindowProcW, DestroyWindow,
    GetCursorPos, GetWindowLongPtrW, IsWindow, IsWindowVisible, KillTimer, LoadCursorW,
    RegisterClassExW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    ASFW_ANY, CREATESTRUCTW, GWLP_USERDATA, HTCAPTION, HTCLIENT, HWND_TOPMOST, IDC_ARROW,
    SWP_NOACTIVATE, SWP_NOZORDER, SW_SHOW, WM_CLOSE, WM_CREATE, WM_DESTROY, WM_DPICHANGED,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE,
    WM_NCHITTEST, WM_PAINT, WM_SIZE, WM_SYSCHAR, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSEXW,
    WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::theme::Theme;
use crate::window::{apply_dwm_chrome, set_dpi_aware};

use renderer::WizardRenderer;

/// Logical wizard width in device-independent pixels (DIPs) — wide 16:10 cinema stage.
pub const WIZARD_WIDTH_DIP: f32 = 1040.0;
/// Logical wizard height in device-independent pixels (DIPs).
pub const WIZARD_HEIGHT_DIP: f32 = 640.0;
/// Top drag zone height in DIPs (frameless chrome — empty canvas is draggable).
pub const TOP_BAR_HEIGHT_DIP: f32 = 44.0;
/// Floating translucent bottom glass dock top Y in DIPs (`588.0..632.0`).
pub const BOTTOM_BAR_TOP_DIP: f32 = 588.0;

const TIMER_CONFETTI: usize = 1;
const TIMER_INTERVAL_MS: u32 = 16;
const D2DERR_RECREATE_TARGET_HRESULT: HRESULT = HRESULT(0x8899_000Cu32 as i32);

// ============================================================================
// Win32 Single-UI-Thread Wizard Window (`OnboardingWindow`)
// ============================================================================

struct WizardState {
    hwnd: HWND,
    dpi: f32,
    theme: Theme,
    state: OnboardingState,
    renderer: Option<WizardRenderer>,
    confetti: Option<ConfettiBurst>,
    last_tick: Option<Instant>,
    timer_active: bool,
    tracking_mouse_leave: bool,
    pressed_target: Option<HitTarget>,
    finished_emitted: bool,
    destroying: bool,
    freed_by_destroy: Rc<Cell<bool>>,
    callback: Rc<dyn Fn(OnboardingEvent) -> OnboardingReply>,
}

/// Safely retrieves `*mut WizardState` from `GWLP_USERDATA` if `hwnd` is still a valid window.
unsafe fn get_state_ptr(hwnd: HWND) -> *mut WizardState {
    if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
        return std::ptr::null_mut();
    }
    GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WizardState
}

/// Invokes the host callback without holding `&WizardState` or `&mut WizardState` across the call.
/// Cloning the `Rc` callback preserves full re-entrant event delivery if the host calls
/// `deliver_captured_hotkey`, `trigger_confetti`, or `close` from inside the callback.
unsafe fn emit_event(hwnd: HWND, event: OnboardingEvent) -> OnboardingReply {
    let cb = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            return OnboardingReply::None;
        }
        Rc::clone(&(*ptr).callback)
    };

    let reply = cb(event);

    let new_theme = {
        let ptr = get_state_ptr(hwnd);
        if !ptr.is_null() {
            let ws = &mut *ptr;
            if let OnboardingReply::ApplyTheme(ref boxed_theme) = reply {
                ws.theme = **boxed_theme;
                Some(ws.theme)
            } else {
                None
            }
        } else {
            None
        }
    };

    if let Some(theme) = new_theme {
        apply_dwm_chrome(hwnd, &theme);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }

    reply
}

unsafe fn stop_confetti_timer(hwnd: HWND) {
    let should_kill = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            false
        } else {
            let ws = &mut *ptr;
            let active = ws.timer_active;
            ws.timer_active = false;
            ws.last_tick = None;
            active
        }
    };
    if should_kill {
        let _ = KillTimer(Some(hwnd), TIMER_CONFETTI);
    }
}

unsafe fn start_recording_hotkey(hwnd: HWND) {
    let service_available = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            return;
        }
        let ws = &mut *ptr;
        if ws.state.step != OnboardingStep::Hotkey || ws.state.recording || ws.state.celebrating {
            return;
        }
        let avail = ws.state.config.hotkey_service_available;
        if avail {
            ws.state.recording = true;
            ws.state.hotkey_error = None;
            ws.state.hotkey_warning = None;
        }
        avail
    };

    let reply = emit_event(hwnd, OnboardingEvent::StartHotkeyCapture);

    {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            return;
        }
        let ws = &mut *ptr;
        match reply {
            OnboardingReply::CaptureUnavailable(reason) => {
                ws.state.recording = false;
                ws.state.hotkey_error = Some(reason);
                ws.state.hotkey_warning = None;
            }
            _ => {
                if !service_available {
                    ws.state.recording = false;
                    ws.state.hotkey_error =
                        Some("Global hotkey service is currently unavailable.".to_string());
                    ws.state.hotkey_warning = None;
                }
            }
        }
    }
    let _ = InvalidateRect(Some(hwnd), None, false);
}

unsafe fn cancel_recording_if_active(hwnd: HWND) -> bool {
    let was_recording = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            false
        } else {
            let ws = &mut *ptr;
            if ws.state.recording {
                ws.state.recording = false;
                true
            } else {
                false
            }
        }
    };
    if was_recording {
        let _ = emit_event(hwnd, OnboardingEvent::CancelHotkeyCapture);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    was_recording
}

unsafe fn reset_hotkey_action(hwnd: HWND) {
    let _ = cancel_recording_if_active(hwnd);
    let did_reset = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            false
        } else {
            (*ptr).state.reset_hotkey_to_default()
        }
    };
    if did_reset {
        let _ = emit_event(hwnd, OnboardingEvent::ResetHotkey);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe fn select_appearance_action(hwnd: HWND, appearance: OnboardingAppearance) {
    {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            return;
        }
        let ws = &mut *ptr;
        let _ = ws.state.select_appearance(appearance);
    }
    let _ = emit_event(hwnd, OnboardingEvent::PreviewAppearance(appearance));
    let _ = InvalidateRect(Some(hwnd), None, false);
}

unsafe fn select_window_mode_action(hwnd: HWND, mode: OnboardingWindowMode) {
    {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            return;
        }
        let ws = &mut *ptr;
        let _ = ws.state.select_window_mode(mode);
    }
    let _ = InvalidateRect(Some(hwnd), None, false);
}

unsafe fn toggle_autostart_action(hwnd: HWND) {
    let toggled = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            false
        } else {
            (*ptr).state.toggle_launch_at_login()
        }
    };
    if toggled {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe fn advance_step_action(hwnd: HWND) {
    let _ = cancel_recording_if_active(hwnd);
    let next_step = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            None
        } else {
            (*ptr).state.advance_step()
        }
    };
    if let Some(step) = next_step {
        let _ = emit_event(hwnd, OnboardingEvent::StepChanged(step));
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe fn previous_step_action(hwnd: HWND) {
    let _ = cancel_recording_if_active(hwnd);
    let prev_step = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            None
        } else {
            (*ptr).state.previous_step()
        }
    };
    if let Some(step) = prev_step {
        let _ = emit_event(hwnd, OnboardingEvent::StepChanged(step));
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe fn start_celebration_action(hwnd: HWND) {
    let _ = cancel_recording_if_active(hwnd);
    let started = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            false
        } else {
            let ws = &mut *ptr;
            if ws.finished_emitted || ws.destroying || ws.state.celebrating {
                false
            } else {
                ws.state.step = OnboardingStep::Ready;
                ws.state.celebrating = true;
                ws.state.hovered = None;
                ws.confetti = Some(ConfettiBurst::new(ws.state.config.animations_enabled));
                ws.last_tick = Some(Instant::now());
                ws.timer_active = true;
                true
            }
        }
    };
    if started {
        let _ = SetTimer(Some(hwnd), TIMER_CONFETTI, TIMER_INTERVAL_MS, None);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe fn finish_and_close(hwnd: HWND, completed: bool) {
    stop_confetti_timer(hwnd);
    let _ = cancel_recording_if_active(hwnd);

    let outcome = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            None
        } else {
            let ws = &mut *ptr;
            if ws.finished_emitted {
                None
            } else {
                ws.finished_emitted = true;
                ws.state.celebrating = false;
                Some(if completed {
                    ws.state.completed_outcome()
                } else {
                    ws.state.skipped_outcome()
                })
            }
        }
    };

    if let Some(outcome) = outcome {
        let _ = emit_event(hwnd, OnboardingEvent::Finished(outcome));
    }

    let should_destroy = {
        let ptr = get_state_ptr(hwnd);
        !ptr.is_null() && !(*ptr).destroying
    };
    if should_destroy && IsWindow(Some(hwnd)).as_bool() {
        let _ = DestroyWindow(hwnd);
    }
}

unsafe fn activate_target(hwnd: HWND, target: HitTarget) {
    match target {
        HitTarget::Skip => finish_and_close(hwnd, false),
        HitTarget::Back => previous_step_action(hwnd),
        HitTarget::PrimaryCta => {
            let (step, celebrating) = {
                let ptr = get_state_ptr(hwnd);
                if ptr.is_null() {
                    return;
                }
                let ws = &*ptr;
                (ws.state.step, ws.state.celebrating)
            };
            if step == OnboardingStep::Ready {
                if celebrating {
                    finish_and_close(hwnd, true);
                } else {
                    start_celebration_action(hwnd);
                }
            } else {
                advance_step_action(hwnd);
            }
        }
        HitTarget::RecorderBox => {
            let is_rec = {
                let ptr = get_state_ptr(hwnd);
                !ptr.is_null() && (*ptr).state.recording
            };
            if is_rec {
                let _ = cancel_recording_if_active(hwnd);
            } else {
                start_recording_hotkey(hwnd);
            }
        }
        HitTarget::ResetHotkey => reset_hotkey_action(hwnd),
        HitTarget::AppearanceCard(app) => select_appearance_action(hwnd, app),
        HitTarget::WindowModeCard(mode) => select_window_mode_action(hwnd, mode),
        HitTarget::LaunchAtLogin => toggle_autostart_action(hwnd),
    }
}

pub struct OnboardingWindow {
    hwnd: HWND,
}

impl OnboardingWindow {
    pub fn open(
        config: OnboardingConfig,
        theme: Theme,
        callback: OnboardingCallback,
    ) -> Result<Self, String> {
        unsafe { set_dpi_aware() };

        let instance: HINSTANCE = unsafe {
            HINSTANCE(
                GetModuleHandleW(None)
                    .map_err(|error| format!("module handle failed: {error}"))?
                    .0,
            )
        };

        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: Default::default(),
            lpfnWndProc: Some(wizard_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: Default::default(),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            hbrBackground: Default::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: w!("YalOnboardingWizard"),
            hIconSm: Default::default(),
        };
        if unsafe { RegisterClassExW(&class) } == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_CLASS_ALREADY_EXISTS {
                return Err("onboarding window class could not be registered".to_string());
            }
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
                dpi_x as f32
            } else {
                GetDpiForSystem().max(96) as f32
            }
        };
        let scale = dpi / 96.0;
        let width_px = (WIZARD_WIDTH_DIP * scale).round() as i32;
        let height_px = (WIZARD_HEIGHT_DIP * scale).round() as i32;

        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = unsafe { GetMonitorInfoW(monitor, &mut info) };
        let work = info.rcWork;
        let x = (work.left + (work.right - work.left - width_px) / 2)
            .clamp(work.left, (work.right - width_px).max(work.left));
        let y = (work.top + (work.bottom - work.top - height_px) / 2)
            .clamp(work.top, (work.bottom - height_px).max(work.top));

        let freed_by_destroy = Rc::new(Cell::new(false));
        let state_ptr = Box::into_raw(Box::new(WizardState {
            hwnd: HWND(std::ptr::null_mut()),
            dpi,
            theme,
            state: OnboardingState::new(config),
            renderer: None,
            confetti: None,
            last_tick: None,
            timer_active: false,
            tracking_mouse_leave: false,
            pressed_target: None,
            finished_emitted: false,
            destroying: false,
            freed_by_destroy: Rc::clone(&freed_by_destroy),
            callback: Rc::from(callback),
        }));

        let hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW | WS_EX_TOPMOST,
                w!("YalOnboardingWizard"),
                w!("Welcome to YAL"),
                WS_POPUP | WS_CLIPCHILDREN,
                x,
                y,
                width_px,
                height_px,
                None,
                None,
                Some(instance),
                Some(state_ptr as *mut c_void),
            )
        } {
            Ok(hwnd) => hwnd,
            Err(error) => {
                if !freed_by_destroy.get() {
                    unsafe {
                        drop(Box::from_raw(state_ptr));
                    }
                }
                return Err(format!("onboarding window could not be created: {error}"));
            }
        };

        unsafe {
            (*state_ptr).hwnd = hwnd;
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                width_px,
                height_px,
                SWP_NOACTIVATE,
            );
            // Paint the first frame BEFORE revealing the wizard so DWM never flashes blank.
            {
                let host = &mut *state_ptr;
                if let Some(renderer) = host.renderer.as_mut() {
                    let _ = renderer.draw(&host.state, &host.theme, host.confetti.as_ref());
                }
            }
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
        }

        Ok(Self { hwnd })
    }

    pub fn focus(&self) {
        if !self.is_open() {
            return;
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = BringWindowToTop(self.hwnd);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.hwnd));
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn is_open(&self) -> bool {
        unsafe {
            let ptr = get_state_ptr(self.hwnd);
            !ptr.is_null()
                && !(*ptr).destroying
                && !(*ptr).finished_emitted
                && IsWindowVisible(self.hwnd).as_bool()
        }
    }

    pub fn deliver_captured_hotkey(&self, result: Result<String, String>, warning: Option<String>) {
        unsafe {
            let updated_label = {
                let ptr = get_state_ptr(self.hwnd);
                if ptr.is_null() || (*ptr).destroying || (*ptr).finished_emitted {
                    return;
                }
                (*ptr).state.apply_captured_hotkey(result, warning)
            };
            if let Some(new_label) = updated_label {
                let _ = emit_event(self.hwnd, OnboardingEvent::HotkeyUpdated(new_label));
            }
            let ptr = get_state_ptr(self.hwnd);
            if !ptr.is_null() && !(*ptr).destroying {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    pub fn trigger_confetti(&self) {
        unsafe {
            start_celebration_action(self.hwnd);
        }
    }

    pub fn close(&self) {
        unsafe {
            let ptr = get_state_ptr(self.hwnd);
            if ptr.is_null() {
                return;
            }
            if (*ptr).destroying {
                return;
            }
            stop_confetti_timer(self.hwnd);
            let _ = cancel_recording_if_active(self.hwnd);
            if !get_state_ptr(self.hwnd).is_null() && IsWindow(Some(self.hwnd)).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

impl Drop for OnboardingWindow {
    fn drop(&mut self) {
        self.close();
    }
}

unsafe extern "system" fn wizard_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lparam.0 as *const CREATESTRUCTW);
        let state_ptr = create.lpCreateParams as *mut WizardState;
        let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }

    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WizardState;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }

    match message {
        WM_CREATE => {
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let theme = {
                let ws = &mut *state_ptr;
                ws.hwnd = hwnd;
                ws.dpi = dpi;
                ws.theme
            };
            apply_dwm_chrome(hwnd, &theme);
            if let Ok(renderer) = WizardRenderer::new(hwnd, dpi) {
                (*state_ptr).renderer = Some(renderer);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_DPICHANGED => {
            let new_dpi = ((wparam.0 & 0xffff) as u32).max(96) as f32;
            let suggested = if lparam.0 != 0 {
                Some(*(lparam.0 as *const RECT))
            } else {
                None
            };
            {
                let ptr = get_state_ptr(hwnd);
                if !ptr.is_null() {
                    let ws = &mut *ptr;
                    ws.dpi = new_dpi;
                    if let Some(renderer) = ws.renderer.as_ref() {
                        renderer.set_dpi(new_dpi);
                    }
                }
            }
            if let Some(rc) = suggested {
                let w = (rc.right - rc.left).max(1);
                let h = (rc.bottom - rc.top).max(1);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    rc.left,
                    rc.top,
                    w,
                    h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let ptr = get_state_ptr(hwnd);
                if !ptr.is_null() {
                    if let Some(renderer) = (*ptr).renderer.as_ref() {
                        renderer.resize(w as u32, h as u32);
                    }
                }
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_SIZE => {
            let width = (lparam.0 & 0xffff) as u32;
            let height = ((lparam.0 >> 16) & 0xffff) as u32;
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let ptr = get_state_ptr(hwnd);
            if !ptr.is_null() {
                let ws = &mut *ptr;
                ws.dpi = dpi;
                if let Some(renderer) = ws.renderer.as_ref() {
                    renderer.set_dpi(dpi);
                    renderer.resize(width, height);
                }
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let mut pt = POINT {
                x: (lparam.0 & 0xffff) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xffff) as i16 as i32,
            };
            let _ = ScreenToClient(hwnd, &mut pt);
            let dpi_scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            let x_dip = pt.x as f32 / dpi_scale;
            let y_dip = pt.y as f32 / dpi_scale;

            let is_interactive = {
                let ws = &*state_ptr;
                ws.state.hit_test(x_dip, y_dip).is_some()
                    || (ws.state.step == OnboardingStep::Ready && ws.state.celebrating)
            };
            // Frameless drag anywhere outside interactive controls and floating dock.
            if !is_interactive && !DOCK_RECT.contains(x_dip, y_dip) {
                LRESULT(HTCAPTION as isize)
            } else {
                LRESULT(HTCLIENT as isize)
            }
        }
        WM_MOUSEMOVE => {
            let x_phys = (lparam.0 & 0xffff) as i16 as f32;
            let y_phys = ((lparam.0 >> 16) & 0xffff) as i16 as f32;
            if !(*state_ptr).tracking_mouse_leave {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if TrackMouseEvent(&mut tme).is_ok() {
                    (*state_ptr).tracking_mouse_leave = true;
                }
            }
            let dpi_scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            let x_dip = x_phys / dpi_scale;
            let y_dip = y_phys / dpi_scale;

            let changed = {
                let ws = &mut *state_ptr;
                let hit = ws.state.hit_test(x_dip, y_dip);
                if ws.state.hovered != hit {
                    ws.state.hovered = hit;
                    true
                } else {
                    false
                }
            };
            if changed {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let ws = &mut *state_ptr;
            ws.tracking_mouse_leave = false;
            ws.pressed_target = None;
            if ws.state.hovered.take().is_some() {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x_phys = (lparam.0 & 0xffff) as i16 as f32;
            let y_phys = ((lparam.0 >> 16) & 0xffff) as i16 as f32;
            let dpi_scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            let x_dip = x_phys / dpi_scale;
            let y_dip = y_phys / dpi_scale;

            let celebrating = {
                let ws = &mut *state_ptr;
                if ws.state.step == OnboardingStep::Ready && ws.state.celebrating {
                    true
                } else {
                    let hit = ws.state.hit_test(x_dip, y_dip);
                    ws.pressed_target = hit;
                    if let Some(target) = hit {
                        ws.state.focused = target;
                        ws.state.keyboard_focus_visible = false;
                    }
                    false
                }
            };
            if celebrating {
                finish_and_close(hwnd, true);
            } else {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x_phys = (lparam.0 & 0xffff) as i16 as f32;
            let y_phys = ((lparam.0 >> 16) & 0xffff) as i16 as f32;
            let dpi_scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            let x_dip = x_phys / dpi_scale;
            let y_dip = y_phys / dpi_scale;

            let activated = {
                let ws = &mut *state_ptr;
                let pressed = ws.pressed_target.take();
                let released = ws.state.hit_test(x_dip, y_dip);
                match (pressed, released) {
                    (Some(a), Some(b)) if a == b => Some(a),
                    _ => None,
                }
            };
            if let Some(target) = activated {
                activate_target(hwnd, target);
            }
            LRESULT(0)
        }
        WM_SYSCHAR => LRESULT(0),
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let key = wparam.0 as u16;
            let shift_down = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
            let alt_down = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
            let ctrl_down = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;

            let (step, recording, celebrating, focused) = {
                let ws = &*state_ptr;
                (
                    ws.state.step,
                    ws.state.recording,
                    ws.state.celebrating,
                    ws.state.focused,
                )
            };

            if alt_down && key == VK_F4.0 {
                finish_and_close(hwnd, false);
                return LRESULT(0);
            }

            if key == VK_ESCAPE.0 {
                if step == OnboardingStep::Hotkey && recording {
                    let _ = cancel_recording_if_active(hwnd);
                } else {
                    finish_and_close(hwnd, false);
                }
                return LRESULT(0);
            }

            if step == OnboardingStep::Hotkey && recording {
                return LRESULT(0);
            }

            if celebrating {
                if key == VK_RETURN.0 || key == VK_SPACE.0 {
                    finish_and_close(hwnd, true);
                }
                return LRESULT(0);
            }

            if key == VK_RETURN.0 && !alt_down && !ctrl_down {
                if step == OnboardingStep::Ready {
                    start_celebration_action(hwnd);
                } else {
                    advance_step_action(hwnd);
                }
                return LRESULT(0);
            }

            if (key == VK_BACK.0 && !ctrl_down && !alt_down)
                || (alt_down && !ctrl_down && key == VK_LEFT.0)
            {
                previous_step_action(hwnd);
                return LRESULT(0);
            }

            if key == VK_TAB.0 && !alt_down && !ctrl_down {
                {
                    let ws = &mut *state_ptr;
                    ws.state.cycle_focus(!shift_down);
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }

            if step == OnboardingStep::Hotkey
                && key == VK_R.0
                && !ctrl_down
                && !alt_down
                && !shift_down
            {
                start_recording_hotkey(hwnd);
                return LRESULT(0);
            }

            if step == OnboardingStep::Appearance && !ctrl_down && !alt_down {
                if key == b'1' as u16 {
                    select_appearance_action(hwnd, OnboardingAppearance::System);
                    return LRESULT(0);
                } else if key == b'2' as u16 {
                    select_appearance_action(hwnd, OnboardingAppearance::Dark);
                    return LRESULT(0);
                } else if key == b'3' as u16 {
                    select_appearance_action(hwnd, OnboardingAppearance::Light);
                    return LRESULT(0);
                } else if key == VK_LEFT.0 || key == VK_RIGHT.0 {
                    let forward = key == VK_RIGHT.0;
                    {
                        let ws = &mut *state_ptr;
                        ws.state.keyboard_focus_visible = true;
                    }
                    match focused {
                        HitTarget::WindowModeCard(mode) => {
                            select_window_mode_action(hwnd, mode.toggle());
                        }
                        _ => {
                            let cur = (*state_ptr).state.appearance;
                            let next_app = if forward { cur.next() } else { cur.prev() };
                            select_appearance_action(hwnd, next_app);
                        }
                    }
                    return LRESULT(0);
                }
            }

            if (key == VK_LEFT.0 || key == VK_RIGHT.0) && !alt_down && !ctrl_down {
                let forward = key == VK_RIGHT.0;
                {
                    let ws = &mut *state_ptr;
                    ws.state.cycle_focus(forward);
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }

            if key == VK_SPACE.0 && !alt_down && !ctrl_down {
                if step == OnboardingStep::Tour {
                    toggle_autostart_action(hwnd);
                } else {
                    activate_target(hwnd, focused);
                }
                return LRESULT(0);
            }

            if message == WM_SYSKEYDOWN {
                return DefWindowProcW(hwnd, message, wparam, lparam);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_CONFETTI {
                let done = {
                    let ptr = get_state_ptr(hwnd);
                    if ptr.is_null() {
                        false
                    } else {
                        let ws = &mut *ptr;
                        let now = Instant::now();
                        let raw_dt = ws
                            .last_tick
                            .map(|prev| now.saturating_duration_since(prev).as_secs_f32())
                            .unwrap_or(0.016);
                        ws.last_tick = Some(now);
                        if let Some(burst) = ws.confetti.as_mut() {
                            burst.step(raw_dt)
                        } else {
                            true
                        }
                    }
                };
                if done {
                    finish_and_close(hwnd, true);
                } else {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let recreate = {
                let ws = &mut *state_ptr;
                if ws.renderer.is_none() {
                    ws.renderer = WizardRenderer::new(hwnd, ws.dpi).ok();
                }
                let ok = if let Some(renderer) = ws.renderer.as_mut() {
                    renderer.draw(&ws.state, &ws.theme, ws.confetti.as_ref())
                } else {
                    true
                };
                if !ok {
                    // D2DERR_RECREATE_TARGET: drop cached render target and schedule recovery paint.
                    ws.renderer = None;
                    true
                } else {
                    false
                }
            };
            let _ = EndPaint(hwnd, &ps);
            if recreate {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            finish_and_close(hwnd, false);
            LRESULT(0)
        }
        WM_DESTROY => {
            {
                let ws = &mut *state_ptr;
                ws.destroying = true;
            }
            stop_confetti_timer(hwnd);
            let _ = cancel_recording_if_active(hwnd);

            let needs_skip_event = {
                let ptr = get_state_ptr(hwnd);
                if ptr.is_null() {
                    false
                } else {
                    let ws = &mut *ptr;
                    if !ws.finished_emitted {
                        ws.finished_emitted = true;
                        true
                    } else {
                        false
                    }
                }
            };
            if needs_skip_event {
                let _ = emit_event(hwnd, OnboardingEvent::Finished(OnboardingOutcome::Skipped));
            }

            let raw = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut WizardState;
            if !raw.is_null() {
                (*raw).freed_by_destroy.set(true);
                drop(Box::from_raw(raw));
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}
