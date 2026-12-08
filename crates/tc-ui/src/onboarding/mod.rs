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

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_ESCAPE, VK_F4, VK_LEFT, VK_R, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, IsWindow, IsWindowVisible,
    KillTimer, SetTimer, SetWindowLongPtrW, SetWindowPos, GWLP_USERDATA, HTCAPTION, HTCLIENT,
    HWND_TOPMOST, IDC_ARROW, SWP_NOACTIVATE, SWP_NOZORDER, WM_CLOSE, WM_CREATE, WM_DESTROY,
    WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NCCREATE, WM_NCHITTEST, WM_PAINT, WM_SIZE, WM_SYSCHAR, WM_SYSKEYDOWN, WM_TIMER,
    WNDCLASS_STYLES, WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::theme::Theme;
use crate::win32_host::{
    active_cursor_monitor_and_dpi, apply_dwm_chrome, catch_wnd_proc, ensure_mouse_leave_tracking,
    extract_nccreate_userdata, get_window_state_ptr, key_modifiers, promote_popup_to_foreground,
    register_window_class, screen_lparam_to_client_dip, set_dpi_aware, unpack_lparam_dip,
    untag_exclude_foreground,
};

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

#[inline]
unsafe fn get_state_ptr(hwnd: HWND) -> *mut WizardState {
    get_window_state_ptr::<WizardState>(hwnd)
}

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
    let should_kill = get_state_ptr(hwnd).as_mut().is_some_and(|ws| {
        let active = ws.timer_active;
        ws.timer_active = false;
        ws.last_tick = None;
        active
    });
    if should_kill {
        let _ = KillTimer(Some(hwnd), TIMER_CONFETTI);
    }
}

unsafe fn start_recording_hotkey(hwnd: HWND) {
    let service_available = {
        let Some(ws) = get_state_ptr(hwnd).as_mut() else {
            return;
        };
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
    if let Some(ws) = get_state_ptr(hwnd).as_mut() {
        match reply {
            OnboardingReply::CaptureUnavailable(reason) => {
                ws.state.recording = false;
                ws.state.hotkey_error = Some(reason);
                ws.state.hotkey_warning = None;
            }
            _ if !service_available => {
                ws.state.recording = false;
                ws.state.hotkey_error =
                    Some("Global hotkey service is currently unavailable.".to_string());
                ws.state.hotkey_warning = None;
            }
            _ => {}
        }
    }
    let _ = InvalidateRect(Some(hwnd), None, false);
}

unsafe fn cancel_recording_if_active(hwnd: HWND) -> bool {
    let was_recording = get_state_ptr(hwnd).as_mut().is_some_and(|ws| {
        let rec = ws.state.recording;
        ws.state.recording = false;
        rec
    });
    if was_recording {
        let _ = emit_event(hwnd, OnboardingEvent::CancelHotkeyCapture);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    was_recording
}

unsafe fn reset_hotkey_action(hwnd: HWND) {
    let _ = cancel_recording_if_active(hwnd);
    if get_state_ptr(hwnd)
        .as_mut()
        .is_some_and(|ws| ws.state.reset_hotkey_to_default())
    {
        let _ = emit_event(hwnd, OnboardingEvent::ResetHotkey);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe fn select_appearance_action(hwnd: HWND, appearance: OnboardingAppearance) {
    let Some(ws) = get_state_ptr(hwnd).as_mut() else {
        return;
    };
    let _ = ws.state.select_appearance(appearance);
    let _ = emit_event(hwnd, OnboardingEvent::PreviewAppearance(appearance));
    let _ = InvalidateRect(Some(hwnd), None, false);
}

unsafe fn select_window_mode_action(hwnd: HWND, mode: OnboardingWindowMode) {
    if let Some(ws) = get_state_ptr(hwnd).as_mut() {
        let _ = ws.state.select_window_mode(mode);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe fn toggle_autostart_action(hwnd: HWND) {
    if get_state_ptr(hwnd)
        .as_mut()
        .is_some_and(|ws| ws.state.toggle_launch_at_login())
    {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe fn step_navigation_action(hwnd: HWND, forward: bool) {
    let _ = cancel_recording_if_active(hwnd);
    let changed = get_state_ptr(hwnd).as_mut().and_then(|ws| {
        if forward {
            ws.state.advance_step()
        } else {
            ws.state.previous_step()
        }
    });
    if let Some(step) = changed {
        let _ = emit_event(hwnd, OnboardingEvent::StepChanged(step));
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe fn start_celebration_action(hwnd: HWND) {
    let _ = cancel_recording_if_active(hwnd);
    let started = get_state_ptr(hwnd).as_mut().is_some_and(|ws| {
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
    });
    if started {
        let _ = SetTimer(Some(hwnd), TIMER_CONFETTI, TIMER_INTERVAL_MS, None);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe fn finish_and_close(hwnd: HWND, completed: bool) {
    stop_confetti_timer(hwnd);
    let _ = cancel_recording_if_active(hwnd);

    let outcome = get_state_ptr(hwnd).as_mut().and_then(|ws| {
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
    });

    if let Some(outcome) = outcome {
        let _ = emit_event(hwnd, OnboardingEvent::Finished(outcome));
    }
    if get_state_ptr(hwnd)
        .as_ref()
        .is_some_and(|ws| !ws.destroying)
        && IsWindow(Some(hwnd)).as_bool()
    {
        let _ = DestroyWindow(hwnd);
    }
}

unsafe fn activate_target(hwnd: HWND, target: HitTarget) {
    match target {
        HitTarget::Skip => finish_and_close(hwnd, false),
        HitTarget::Back => step_navigation_action(hwnd, false),
        HitTarget::PrimaryCta => {
            let Some((step, celebrating)) = get_state_ptr(hwnd)
                .as_ref()
                .map(|ws| (ws.state.step, ws.state.celebrating))
            else {
                return;
            };
            if step == OnboardingStep::Ready {
                if celebrating {
                    finish_and_close(hwnd, true);
                } else {
                    start_celebration_action(hwnd);
                }
            } else {
                step_navigation_action(hwnd, true);
            }
        }
        HitTarget::RecorderBox => {
            if get_state_ptr(hwnd)
                .as_ref()
                .is_some_and(|ws| ws.state.recording)
            {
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
        let instance = unsafe {
            register_window_class(
                w!("YalOnboardingWizard"),
                wizard_wnd_proc,
                WNDCLASS_STYLES::default(),
                IDC_ARROW,
            )?
        };

        let (_, info, dpi) = active_cursor_monitor_and_dpi();
        let scale = dpi / 96.0;
        let width_px = (WIZARD_WIDTH_DIP * scale).round() as i32;
        let height_px = (WIZARD_HEIGHT_DIP * scale).round() as i32;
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
            {
                let host = &mut *state_ptr;
                if let Some(renderer) = host.renderer.as_mut() {
                    let _ = renderer.draw(&host.state, &host.theme, host.confetti.as_ref());
                }
            }
            promote_popup_to_foreground(hwnd);
        }

        Ok(Self { hwnd })
    }

    pub fn focus(&self) {
        if self.is_open() {
            unsafe {
                promote_popup_to_foreground(self.hwnd);
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    pub fn is_open(&self) -> bool {
        unsafe {
            get_state_ptr(self.hwnd).as_ref().is_some_and(|ws| {
                !ws.destroying && !ws.finished_emitted && IsWindowVisible(self.hwnd).as_bool()
            })
        }
    }

    pub fn deliver_captured_hotkey(&self, result: Result<String, String>, warning: Option<String>) {
        unsafe {
            let updated_label = get_state_ptr(self.hwnd).as_mut().and_then(|ws| {
                if ws.destroying || ws.finished_emitted {
                    None
                } else {
                    ws.state.apply_captured_hotkey(result, warning)
                }
            });
            if let Some(new_label) = updated_label {
                let _ = emit_event(self.hwnd, OnboardingEvent::HotkeyUpdated(new_label));
            }
            if get_state_ptr(self.hwnd)
                .as_ref()
                .is_some_and(|ws| !ws.destroying)
            {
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
            if get_state_ptr(self.hwnd)
                .as_ref()
                .is_none_or(|ws| ws.destroying)
            {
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
    catch_wnd_proc(hwnd, message, wparam, lparam, || {
        wizard_wnd_proc_inner(hwnd, message, wparam, lparam)
    })
}

unsafe fn wizard_wnd_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        return extract_nccreate_userdata(hwnd, message, wparam, lparam);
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
        WM_ERASEBKGND | WM_SYSCHAR => LRESULT(if message == WM_ERASEBKGND { 1 } else { 0 }),
        WM_DPICHANGED => {
            let new_dpi = ((wparam.0 & 0xffff) as u32).max(96) as f32;
            let suggested = (lparam.0 != 0).then(|| *(lparam.0 as *const RECT));
            if let Some(ws) = get_state_ptr(hwnd).as_mut() {
                ws.dpi = new_dpi;
                if let Some(renderer) = ws.renderer.as_ref() {
                    renderer.set_dpi(new_dpi);
                }
            }
            if let Some(rc) = suggested {
                let (w, h) = ((rc.right - rc.left).max(1), (rc.bottom - rc.top).max(1));
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    rc.left,
                    rc.top,
                    w,
                    h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                if let Some(ws) = get_state_ptr(hwnd).as_ref() {
                    if let Some(renderer) = ws.renderer.as_ref() {
                        renderer.resize(w as u32, h as u32);
                    }
                }
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_SIZE => {
            let (width, height) = (
                (lparam.0 & 0xffff) as u32,
                ((lparam.0 >> 16) & 0xffff) as u32,
            );
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            if let Some(ws) = get_state_ptr(hwnd).as_mut() {
                ws.dpi = dpi;
                if let Some(renderer) = ws.renderer.as_ref() {
                    renderer.set_dpi(dpi);
                    renderer.resize(width, height);
                }
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let (x_dip, y_dip) = screen_lparam_to_client_dip(hwnd, lparam, dpi);
            let ws = &*state_ptr;
            let is_interactive = ws.state.hit_test(x_dip, y_dip).is_some()
                || (ws.state.step == OnboardingStep::Ready && ws.state.celebrating);
            if !is_interactive && !DOCK_RECT.contains(x_dip, y_dip) {
                LRESULT(HTCAPTION as isize)
            } else {
                LRESULT(HTCLIENT as isize)
            }
        }
        WM_MOUSEMOVE => {
            ensure_mouse_leave_tracking(hwnd, &mut (*state_ptr).tracking_mouse_leave);
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let (x_dip, y_dip) = unpack_lparam_dip(lparam, dpi);
            let changed = {
                let ws = &mut *state_ptr;
                let hit = ws.state.hit_test(x_dip, y_dip);
                let c = ws.state.hovered != hit;
                ws.state.hovered = hit;
                c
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
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let (x_dip, y_dip) = unpack_lparam_dip(lparam, dpi);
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
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let (x_dip, y_dip) = unpack_lparam_dip(lparam, dpi);
            let activated = {
                let ws = &mut *state_ptr;
                let pressed = ws.pressed_target.take();
                let released = ws.state.hit_test(x_dip, y_dip);
                pressed.filter(|&a| Some(a) == released)
            };
            if let Some(target) = activated {
                activate_target(hwnd, target);
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let key = wparam.0 as u16;
            let (ctrl_down, alt_down, shift_down) = key_modifiers();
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
                    step_navigation_action(hwnd, true);
                }
                return LRESULT(0);
            }
            if (key == VK_BACK.0 && !ctrl_down && !alt_down)
                || (alt_down && !ctrl_down && key == VK_LEFT.0)
            {
                step_navigation_action(hwnd, false);
                return LRESULT(0);
            }
            if key == VK_TAB.0 && !alt_down && !ctrl_down {
                (*state_ptr).state.cycle_focus(!shift_down);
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
                match key {
                    k if k == b'1' as u16 => {
                        select_appearance_action(hwnd, OnboardingAppearance::System);
                        return LRESULT(0);
                    }
                    k if k == b'2' as u16 => {
                        select_appearance_action(hwnd, OnboardingAppearance::Dark);
                        return LRESULT(0);
                    }
                    k if k == b'3' as u16 => {
                        select_appearance_action(hwnd, OnboardingAppearance::Light);
                        return LRESULT(0);
                    }
                    k if k == VK_LEFT.0 || k == VK_RIGHT.0 => {
                        let forward = key == VK_RIGHT.0;
                        (*state_ptr).state.keyboard_focus_visible = true;
                        match focused {
                            HitTarget::WindowModeCard(mode) => {
                                select_window_mode_action(hwnd, mode.toggle());
                            }
                            _ => {
                                let cur = (*state_ptr).state.appearance;
                                select_appearance_action(
                                    hwnd,
                                    if forward { cur.next() } else { cur.prev() },
                                );
                            }
                        }
                        return LRESULT(0);
                    }
                    _ => {}
                }
            }
            if (key == VK_LEFT.0 || key == VK_RIGHT.0) && !alt_down && !ctrl_down {
                (*state_ptr).state.cycle_focus(key == VK_RIGHT.0);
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
                let done = get_state_ptr(hwnd).as_mut().is_some_and(|ws| {
                    let now = Instant::now();
                    let raw_dt = ws
                        .last_tick
                        .map(|prev| now.saturating_duration_since(prev).as_secs_f32())
                        .unwrap_or(0.016);
                    ws.last_tick = Some(now);
                    ws.confetti.as_mut().is_none_or(|b| b.step(raw_dt))
                });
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
                let ok = ws
                    .renderer
                    .as_mut()
                    .is_none_or(|r| r.draw(&ws.state, &ws.theme, ws.confetti.as_ref()));
                if !ok {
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
            (*state_ptr).destroying = true;
            stop_confetti_timer(hwnd);
            let _ = cancel_recording_if_active(hwnd);

            let needs_skip_event = get_state_ptr(hwnd).as_mut().is_some_and(|ws| {
                if !ws.finished_emitted {
                    ws.finished_emitted = true;
                    true
                } else {
                    false
                }
            });
            if needs_skip_event {
                let _ = emit_event(hwnd, OnboardingEvent::Finished(OnboardingOutcome::Skipped));
            }

            untag_exclude_foreground(hwnd);
            let raw = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut WizardState;
            if !raw.is_null() {
                (*raw).freed_by_destroy.set(true);
                drop(Box::from_raw(raw));
            }
            crate::d2d_shared::trim_idle_working_set();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}
