//! Standalone pure-Win32 + Direct2D + DirectWrite Settings window (`YalSettingsWindow`).
//!
//! Runs on the exact same Win32 UI thread and message loop as `Palette` and `OnboardingWindow`,
//! destroyed completely on close for **0 MiB idle RAM**.
//!
//! Safety invariants:
//! - Never holds `&SettingsWindowState` or `&mut SettingsWindowState` across any Win32 call
//!   that can synchronously re-enter `settings_wnd_proc` (`CreateWindowExW`, `SendMessageW`,
//!   `SetWindowPos`, `ShowWindow`, `SetWindowLongPtrW`, `DestroyWindow`, or host callbacks).
//! - Always re-fetches `get_state_ptr(hwnd)` after host callbacks in case the callback closed
//!   the window.
//! - Uses `CallWindowProcW` for all child `EDIT` subclasses (never `std::mem::transmute`).
//! - Wipes `api_key_edit` unconditionally whenever it leaves the viewport, changes provider,
//!   switches category, clears search, or destroys the window.

mod renderer;
mod state;
#[cfg(test)]
mod tests;

pub use state::{
    ActionHotkeyEntry, DipRect, InlineEditSlotKind, SettingsCallback, SettingsCategory,
    SettingsEvent, SettingsHitTarget, SettingsRecordingTarget, SettingsReply, SettingsSnapshot,
    SettingsViewState, SETTINGS_HEIGHT_DIP, SETTINGS_WIDTH_DIP,
};

use std::cell::Cell;
use std::ffi::c_void;
use std::rc::Rc;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, COLORREF, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT,
    RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, GetMonitorInfoW,
    InvalidateRect, MonitorFromPoint, ScreenToClient, SetBkColor, SetTextColor, FF_SWISS, HBRUSH,
    HDC, HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{SetWindowTheme, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForSystem, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE,
    TRACKMOUSEEVENT, VK_CONTROL, VK_ESCAPE, VK_F, VK_F4, VK_MENU, VK_RETURN, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetParent,
    GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, IsWindow, IsWindowVisible,
    LoadCursorW, RegisterClassExW, RemovePropW, SendMessageW, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, CREATESTRUCTW, EN_CHANGE, ES_AUTOHSCROLL, ES_LEFT, GWLP_USERDATA, GWLP_WNDPROC,
    HTCAPTION, HTCLIENT, IDC_ARROW, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_SHOW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_COMMAND, WM_CREATE,
    WM_CTLCOLOREDIT, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NCHITTEST, WM_PAINT, WM_SETFONT,
    WM_SETTEXT, WM_SIZE, WM_SYSKEYDOWN, WNDCLASSEXW, WNDPROC, WS_CHILD, WS_CLIPCHILDREN,
    WS_CLIPSIBLINGS, WS_EX_APPWINDOW, WS_POPUP, WS_TABSTOP, WS_VISIBLE,
};

use crate::model::ToastKind;
use crate::theme::{Appearance, Theme};
use crate::window::{apply_dwm_chrome, promote_popup_to_foreground, set_dpi_aware};

use renderer::{search_surface_color, SettingsRenderer};
use state::{ContentLayout, TITLEBAR_HEIGHT_DIP};

const EM_SETCUEBANNER: u32 = 0x1501;
const EM_SETPASSWORDCHAR: u32 = 0x00CC;

struct OwnedFont(HFONT);
impl Drop for OwnedFont {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }
}

struct OwnedBrush(HBRUSH);
impl Drop for OwnedBrush {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }
}

struct SettingsWindowState {
    hwnd: HWND,
    dpi: f32,
    theme: Theme,
    view: SettingsViewState,
    layout: ContentLayout,
    renderer: Option<SettingsRenderer>,
    search_edit: HWND,
    search_edit_proc: isize,
    api_key_edit: HWND,
    api_key_edit_proc: isize,
    openai_url_edit: HWND,
    openai_url_edit_proc: isize,
    openai_model_edit: HWND,
    openai_model_edit_proc: isize,
    edit_font: Option<OwnedFont>,
    search_brush: Option<OwnedBrush>,
    field_brush: Option<OwnedBrush>,
    suppress_en_change: bool,
    tracking_mouse_leave: bool,
    pressed_target: Option<SettingsHitTarget>,
    dragging_scrollbar: bool,
    closed_emitted: bool,
    freed_by_destroy: Rc<Cell<bool>>,
    callback: Rc<dyn Fn(SettingsEvent) -> SettingsReply>,
}

/// Owned handle to a live standalone Settings window on the Win32 UI thread.
pub struct SettingsWindow {
    hwnd: HWND,
    freed_by_destroy: Rc<Cell<bool>>,
}

impl SettingsWindow {
    /// Create and show the standalone Settings window centered on the active monitor.
    pub fn open(
        snapshot: SettingsSnapshot,
        theme: Theme,
        callback: SettingsCallback,
    ) -> Result<Self, String> {
        unsafe { set_dpi_aware() };
        let instance = HINSTANCE(
            unsafe { GetModuleHandleW(None) }
                .map_err(|e| format!("GetModuleHandleW failed: {e}"))?
                .0,
        );

        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(settings_wnd_proc),
            hInstance: instance,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            lpszClassName: w!("YalSettingsWindow"),
            ..Default::default()
        };
        if unsafe { RegisterClassExW(&class) } == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_CLASS_ALREADY_EXISTS {
                return Err("YalSettingsWindow class registration failed".to_string());
            }
        }

        let (x, y, px_w, px_h, dpi) = compute_centered_rect();
        let view = SettingsViewState::new(snapshot);
        let layout = view.build_content_layout();
        let freed = Rc::new(Cell::new(false));

        let state_ptr = Box::into_raw(Box::new(SettingsWindowState {
            hwnd: HWND(std::ptr::null_mut()),
            dpi,
            theme,
            view,
            layout,
            renderer: None,
            search_edit: HWND(std::ptr::null_mut()),
            search_edit_proc: 0,
            api_key_edit: HWND(std::ptr::null_mut()),
            api_key_edit_proc: 0,
            openai_url_edit: HWND(std::ptr::null_mut()),
            openai_url_edit_proc: 0,
            openai_model_edit: HWND(std::ptr::null_mut()),
            openai_model_edit_proc: 0,
            edit_font: None,
            search_brush: None,
            field_brush: None,
            suppress_en_change: false,
            tracking_mouse_leave: false,
            pressed_target: None,
            dragging_scrollbar: false,
            closed_emitted: false,
            freed_by_destroy: Rc::clone(&freed),
            callback: Rc::from(callback),
        }));

        let hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW,
                w!("YalSettingsWindow"),
                w!("YAL Settings"),
                WS_POPUP | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                x,
                y,
                px_w,
                px_h,
                None,
                None,
                Some(instance),
                Some(state_ptr as *mut c_void),
            )
        } {
            Ok(h) => h,
            Err(err) => {
                // Guard against double-free if `WM_DESTROY` already ran after `WM_NCCREATE`.
                if !freed.get() {
                    unsafe {
                        drop(Box::from_raw(state_ptr));
                    }
                }
                return Err(format!("Settings window creation failed: {err}"));
            }
        };

        unsafe {
            // Paint the first frame BEFORE revealing the window so DWM never flashes blank.
            if let Some(st) = get_state_ptr(hwnd).as_mut() {
                if let Some(r) = st.renderer.as_mut() {
                    let _ = r.draw(&st.view, &st.layout, &st.theme);
                }
            }
            promote_popup_to_foreground(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }

        Ok(Self {
            hwnd,
            freed_by_destroy: freed,
        })
    }

    pub fn is_open(&self) -> bool {
        !self.freed_by_destroy.get()
            && !self.hwnd.0.is_null()
            && unsafe { IsWindow(Some(self.hwnd)).as_bool() }
    }

    pub fn focus(&self) {
        if self.is_open() {
            unsafe {
                promote_popup_to_foreground(self.hwnd);
            }
        }
    }

    pub fn close(&self) {
        if self.is_open() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }

    /// Push a refreshed snapshot + optional live theme / toast into the open Settings window.
    pub fn apply_update(
        &self,
        snapshot: SettingsSnapshot,
        theme: Option<Theme>,
        toast: Option<(ToastKind, String)>,
        clear_recording: bool,
    ) {
        if !self.is_open() {
            return;
        }
        unsafe {
            let ptr = get_state_ptr(self.hwnd);
            if ptr.is_null() {
                return;
            }
            let new_theme_opt = {
                let st = &mut *ptr;
                st.view.snapshot = snapshot;
                if clear_recording {
                    st.view.recording = None;
                }
                if let Some(t) = toast {
                    st.view.toast = Some(t);
                }
                st.layout = st.view.build_content_layout();
                st.view.clamp_scroll(&st.layout);
                theme
            };
            if let Some(new_theme) = new_theme_opt {
                apply_theme_to_window(self.hwnd, new_theme);
            }
            sync_inline_edits(self.hwnd, false);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }
}

impl Drop for SettingsWindow {
    fn drop(&mut self) {
        self.close();
    }
}

unsafe fn get_state_ptr(hwnd: HWND) -> *mut SettingsWindowState {
    if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
        return std::ptr::null_mut();
    }
    GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsWindowState
}

unsafe fn emit_settings_event(hwnd: HWND, event: SettingsEvent) {
    let cb = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            return;
        }
        Rc::clone(&(*ptr).callback)
    };
    let reply = cb(event);
    match reply {
        SettingsReply::None => {}
        SettingsReply::Close => {
            if IsWindow(Some(hwnd)).as_bool() {
                let _ = DestroyWindow(hwnd);
            }
        }
        SettingsReply::Update {
            snapshot,
            theme,
            toast,
            clear_recording,
        } => {
            let ptr = get_state_ptr(hwnd);
            if ptr.is_null() {
                return;
            }
            {
                let st = &mut *ptr;
                st.view.snapshot = *snapshot;
                if clear_recording {
                    st.view.recording = None;
                }
                if let Some(t) = toast {
                    st.view.toast = Some(t);
                }
                st.layout = st.view.build_content_layout();
                st.view.clamp_scroll(&st.layout);
            }
            if let Some(boxed_theme) = theme {
                apply_theme_to_window(hwnd, *boxed_theme);
            }
            sync_inline_edits(hwnd, false);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

unsafe fn apply_theme_to_window(hwnd: HWND, new_theme: Theme) {
    let children = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            return;
        }
        let st = &mut *ptr;
        st.theme = new_theme;
        let search_bg = search_surface_color(&st.theme);
        st.search_brush = Some(OwnedBrush(CreateSolidBrush(pack_colorref(search_bg))));
        st.field_brush = Some(OwnedBrush(CreateSolidBrush(pack_colorref(st.theme.field))));
        [
            st.search_edit,
            st.api_key_edit,
            st.openai_url_edit,
            st.openai_model_edit,
        ]
    };
    apply_dwm_chrome(hwnd, &new_theme);
    let theme_name = match new_theme.appearance {
        Appearance::Dark => w!("DarkMode_Explorer"),
        Appearance::Light => w!("Explorer"),
    };
    for child in children {
        if !child.0.is_null() && IsWindow(Some(child)).as_bool() {
            let _ = SetWindowTheme(child, theme_name, None);
            let _ = InvalidateRect(Some(child), None, true);
        }
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        settings_wnd_proc_inner(hwnd, msg, wparam, lparam)
    }))
    .unwrap_or_else(|_| DefWindowProcW(hwnd, msg, wparam, lparam))
}

unsafe fn settings_wnd_proc_inner(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = get_state_ptr(hwnd);
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    match msg {
        WM_CREATE => {
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let theme = {
                let st = &mut *ptr;
                st.hwnd = hwnd;
                st.dpi = dpi;
                let search_bg = search_surface_color(&st.theme);
                st.search_brush = Some(OwnedBrush(CreateSolidBrush(pack_colorref(search_bg))));
                st.field_brush = Some(OwnedBrush(CreateSolidBrush(pack_colorref(st.theme.field))));
                st.theme
            };
            apply_dwm_chrome(hwnd, &theme);

            // Create child controls WITHOUT holding `&mut SettingsWindowState` across Win32 calls.
            let font = OwnedFont(create_settings_edit_font(dpi as u32));
            let font_raw = font.0;
            let appearance = theme.appearance;

            let search_edit =
                create_child_edit(hwnd, true, font_raw, "Search settings…", false, appearance);
            let api_key_edit = create_child_edit(
                hwnd,
                false,
                font_raw,
                "Paste API key (stored encrypted)…",
                true,
                appearance,
            );
            let openai_url_edit = create_child_edit(
                hwnd,
                false,
                font_raw,
                "https://api.openai.com/v1",
                false,
                appearance,
            );
            let openai_model_edit =
                create_child_edit(hwnd, false, font_raw, "gpt-4o-mini", false, appearance);

            let search_proc = subclass_edit(search_edit);
            let api_proc = subclass_edit(api_key_edit);
            let url_proc = subclass_edit(openai_url_edit);
            let model_proc = subclass_edit(openai_model_edit);
            let renderer = SettingsRenderer::new(hwnd, dpi).ok();

            if let Some(st) = get_state_ptr(hwnd).as_mut() {
                st.search_edit = search_edit;
                st.search_edit_proc = search_proc;
                st.api_key_edit = api_key_edit;
                st.api_key_edit_proc = api_proc;
                st.openai_url_edit = openai_url_edit;
                st.openai_url_edit_proc = url_proc;
                st.openai_model_edit = openai_model_edit;
                st.openai_model_edit_proc = model_proc;
                st.edit_font = Some(font);
                st.renderer = renderer;
            }
            position_search_edit(hwnd);
            sync_inline_edits(hwnd, true);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = ((wparam.0 & 0xffff) as u32).max(96) as f32;
            let new_font = OwnedFont(create_settings_edit_font(new_dpi as u32));
            let font_raw = new_font.0;
            let (children, _old_font) = {
                let st = &mut *ptr;
                st.dpi = new_dpi;
                if let Some(r) = st.renderer.as_mut() {
                    r.set_dpi(new_dpi);
                }
                let old = st.edit_font.replace(new_font);
                (
                    [
                        st.search_edit,
                        st.api_key_edit,
                        st.openai_url_edit,
                        st.openai_model_edit,
                    ],
                    old,
                )
            };
            for child in children {
                if !child.0.is_null() && IsWindow(Some(child)).as_bool() {
                    let _ = SendMessageW(
                        child,
                        WM_SETFONT,
                        Some(WPARAM(font_raw.0 as usize)),
                        Some(LPARAM(1)),
                    );
                }
            }
            drop(_old_font);

            let scale = new_dpi / 96.0;
            let px_w = (SETTINGS_WIDTH_DIP * scale).round() as i32;
            let px_h = (SETTINGS_HEIGHT_DIP * scale).round() as i32;
            let suggested = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                suggested.left,
                suggested.top,
                px_w,
                px_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            position_search_edit(hwnd);
            sync_inline_edits(hwnd, false);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_SIZE => {
            let w = (lparam.0 & 0xffff) as u32;
            let h = ((lparam.0 >> 16) & 0xffff) as u32;
            if let Some(r) = (*ptr).renderer.as_mut() {
                r.resize(w, h);
            }
            position_search_edit(hwnd);
            sync_inline_edits(hwnd, false);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let ok = {
                let st = &mut *ptr;
                if st.renderer.is_none() {
                    st.renderer = SettingsRenderer::new(hwnd, st.dpi).ok();
                }
                if let Some(r) = st.renderer.as_mut() {
                    r.draw(&st.view, &st.layout, &st.theme)
                } else {
                    true
                }
            };
            if !ok {
                if let Some(st) = get_state_ptr(hwnd).as_mut() {
                    st.renderer = SettingsRenderer::new(hwnd, st.dpi).ok();
                    if let Some(r) = st.renderer.as_mut() {
                        let _ = r.draw(&st.view, &st.layout, &st.theme);
                    }
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut c_void);
            let child = HWND(lparam.0 as *mut c_void);
            let st = &*ptr;
            let _ = SetTextColor(hdc, pack_colorref(st.theme.text));
            if child == st.search_edit {
                let bg = search_surface_color(&st.theme);
                let _ = SetBkColor(hdc, pack_colorref(bg));
                let brush = st.search_brush.as_ref().map(|b| b.0 .0).unwrap_or_default();
                LRESULT(brush as isize)
            } else {
                let _ = SetBkColor(hdc, pack_colorref(st.theme.field));
                let brush = st.field_brush.as_ref().map(|b| b.0 .0).unwrap_or_default();
                LRESULT(brush as isize)
            }
        }
        WM_COMMAND => {
            let code = ((wparam.0 >> 16) & 0xffff) as u32;
            let source = HWND(lparam.0 as *mut c_void);
            let is_search_change = {
                let st = &*ptr;
                code == EN_CHANGE && source == st.search_edit && !st.suppress_en_change
            };
            if is_search_change {
                let query = read_edit_text(source);
                if let Some(st) = get_state_ptr(hwnd).as_mut() {
                    st.view.search_query = query;
                    st.view.scroll_offset = 0.0;
                    st.layout = st.view.build_content_layout();
                    st.view.clamp_scroll(&st.layout);
                }
                sync_inline_edits(hwnd, false);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let mut pt = POINT {
                x: (lparam.0 & 0xffff) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xffff) as i16 as i32,
            };
            let _ = ScreenToClient(hwnd, &mut pt);
            let scale = (*ptr).dpi / 96.0;
            let x = pt.x as f32 / scale;
            let y = pt.y as f32 / scale;
            if y <= TITLEBAR_HEIGHT_DIP && !SettingsViewState::close_btn_rect().contains(x, y) {
                return LRESULT(HTCAPTION as isize);
            }
            LRESULT(HTCLIENT as isize)
        }
        WM_MOUSEMOVE => {
            let need_track = !(*ptr).tracking_mouse_leave;
            if need_track {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if TrackMouseEvent(&mut tme).is_ok() {
                    if let Some(st) = get_state_ptr(hwnd).as_mut() {
                        st.tracking_mouse_leave = true;
                    }
                }
            }
            let scale = (*ptr).dpi / 96.0;
            let x = ((lparam.0 & 0xffff) as i16 as f32) / scale;
            let y = (((lparam.0 >> 16) & 0xffff) as i16 as f32) / scale;

            let dragging_sb = (*ptr).dragging_scrollbar;
            if dragging_sb {
                if scroll_to_scrollbar_y(hwnd, y) {
                    sync_inline_edits(hwnd, false);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }

            let changed = {
                let st = &mut *ptr;
                let hit = st.view.hit_test(x, y, &st.layout);
                let vp = SettingsViewState::viewport_rect();
                let over_sb = st.view.max_scroll(&st.layout) > 1.0
                    && y >= vp.top
                    && y <= vp.bottom
                    && x >= vp.right - 14.0
                    && x <= vp.right;
                let mut c = false;
                if st.view.hovered != hit {
                    st.view.hovered = hit;
                    c = true;
                }
                if st.view.scrollbar_hovered != over_sb {
                    st.view.scrollbar_hovered = over_sb;
                    c = true;
                }
                c
            };
            if changed {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let st = &mut *ptr;
            st.tracking_mouse_leave = false;
            if st.view.hovered.take().is_some() || st.view.scrollbar_hovered {
                st.view.scrollbar_hovered = false;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as f32;
            let moved = {
                let st = &mut *ptr;
                let prev = st.view.scroll_offset;
                st.view.scroll_offset -= (delta / 120.0) * 52.0;
                st.view.clamp_scroll(&st.layout);
                (st.view.scroll_offset - prev).abs() > 0.01
            };
            if moved {
                sync_inline_edits(hwnd, false);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let scale = (*ptr).dpi / 96.0;
            let x = ((lparam.0 & 0xffff) as i16 as f32) / scale;
            let y = (((lparam.0 >> 16) & 0xffff) as i16 as f32) / scale;
            let vp = SettingsViewState::viewport_rect();
            let over_sb = {
                let st = &*ptr;
                st.view.max_scroll(&st.layout) > 1.0
                    && y >= vp.top
                    && y <= vp.bottom
                    && x >= vp.right - 14.0
                    && x <= vp.right
            };
            if over_sb {
                (*ptr).dragging_scrollbar = true;
                (*ptr).pressed_target = None;
                let _ = SetCapture(hwnd);
                if scroll_to_scrollbar_y(hwnd, y) {
                    sync_inline_edits(hwnd, false);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }

            let target = (*ptr).view.hit_test(x, y, &(*ptr).layout);
            (*ptr).pressed_target = target.clone();
            if target.is_some() {
                let _ = SetCapture(hwnd);
            } else {
                // Clicking empty canvas returns keyboard focus to the Settings window.
                let _ = SetFocus(Some(hwnd));
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let was_sb = (*ptr).dragging_scrollbar;
            let pressed = (*ptr).pressed_target.take();
            if was_sb {
                (*ptr).dragging_scrollbar = false;
                let _ = ReleaseCapture();
                return LRESULT(0);
            }
            if pressed.is_some() {
                let _ = ReleaseCapture();
            }
            let ptr = get_state_ptr(hwnd);
            if ptr.is_null() {
                return LRESULT(0);
            }
            let scale = (*ptr).dpi / 96.0;
            let x = ((lparam.0 & 0xffff) as i16 as f32) / scale;
            let y = (((lparam.0 >> 16) & 0xffff) as i16 as f32) / scale;
            let released = (*ptr).view.hit_test(x, y, &(*ptr).layout);
            if let (Some(p), Some(r)) = (pressed, released) {
                if p == r {
                    handle_hit(hwnd, r);
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let st = &mut *ptr;
            st.dragging_scrollbar = false;
            st.pressed_target = None;
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            let alt = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
            let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
            if handle_window_shortcut(hwnd, vk, ctrl, alt, shift) {
                return LRESULT(0);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            // Detach `GWLP_USERDATA` FIRST so no re-entrant Win32 notification from child
            // controls can ever dereference `ptr` while we tear down.
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let mut state = Box::from_raw(ptr);

            // Wipe any typed DPAPI API key and restore original subclass procs safely.
            if !state.api_key_edit.0.is_null() && IsWindow(Some(state.api_key_edit)).as_bool() {
                set_edit_text(state.api_key_edit, "");
            }
            for (child, orig) in [
                (state.search_edit, state.search_edit_proc),
                (state.api_key_edit, state.api_key_edit_proc),
                (state.openai_url_edit, state.openai_url_edit_proc),
                (state.openai_model_edit, state.openai_model_edit_proc),
            ] {
                if orig != 0 && !child.0.is_null() && IsWindow(Some(child)).as_bool() {
                    let _ = SetWindowLongPtrW(child, GWLP_WNDPROC, orig);
                }
            }
            let _ = RemovePropW(hwnd, w!("YalExcludeFg"));

            let emit_closed = !state.closed_emitted;
            state.closed_emitted = true;
            let cb = Rc::clone(&state.callback);
            let freed = Rc::clone(&state.freed_by_destroy);
            freed.set(true);
            drop(state);
            if emit_closed {
                let _ = cb(SettingsEvent::Closed);
            }
            crate::d2d_shared::trim_idle_working_set();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn scroll_to_scrollbar_y(hwnd: HWND, y_dip: f32) -> bool {
    let ptr = get_state_ptr(hwnd);
    if ptr.is_null() {
        return false;
    }
    let st = &mut *ptr;
    let vp = SettingsViewState::viewport_rect();
    let max_scroll = st.view.max_scroll(&st.layout);
    if max_scroll <= 1.0 {
        return false;
    }
    let track_top = vp.top + 6.0;
    let track_h = (vp.height() - 12.0).max(1.0);
    let progress = ((y_dip - track_top) / track_h).clamp(0.0, 1.0);
    let prev = st.view.scroll_offset;
    st.view.scroll_offset = (progress * max_scroll).clamp(0.0, max_scroll);
    (st.view.scroll_offset - prev).abs() > 0.01
}

unsafe fn handle_window_shortcut(hwnd: HWND, vk: u16, ctrl: bool, alt: bool, shift: bool) -> bool {
    if alt && vk == VK_F4.0 {
        let _ = DestroyWindow(hwnd);
        return true;
    }
    if vk == VK_ESCAPE.0 {
        handle_escape_key(hwnd);
        return true;
    }
    if ctrl && !alt && vk == VK_F.0 {
        let ptr = get_state_ptr(hwnd);
        if !ptr.is_null() {
            let edit = (*ptr).search_edit;
            if !edit.0.is_null() {
                let _ = SetFocus(Some(edit));
            }
        }
        return true;
    }
    if ctrl && !alt && (b'1' as u16..=b'6' as u16).contains(&vk) {
        let idx = (vk - b'1' as u16) as usize;
        if let Some(&cat) = SettingsCategory::ALL.get(idx) {
            switch_category(hwnd, cat);
        }
        return true;
    }
    if vk == VK_TAB.0 && !ctrl && !alt {
        cycle_visible_edit_focus(hwnd, shift);
        return true;
    }
    false
}

unsafe fn cycle_visible_edit_focus(hwnd: HWND, backwards: bool) {
    let edits = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            return;
        }
        let st = &*ptr;
        [
            st.search_edit,
            st.api_key_edit,
            st.openai_url_edit,
            st.openai_model_edit,
        ]
    };
    let visible: Vec<HWND> = edits
        .into_iter()
        .filter(|&e| !e.0.is_null() && IsWindow(Some(e)).as_bool() && IsWindowVisible(e).as_bool())
        .collect();
    if visible.is_empty() {
        return;
    }
    let focused = GetFocus();
    let cur = visible.iter().position(|&e| e == focused);
    let next = match cur {
        Some(i) if backwards => visible[(i + visible.len() - 1) % visible.len()],
        Some(i) => visible[(i + 1) % visible.len()],
        None => visible[0],
    };
    let _ = SetFocus(Some(next));
}

unsafe fn handle_escape_key(hwnd: HWND) {
    let was_recording = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            return;
        }
        (*ptr).view.recording.take().is_some()
    };
    if was_recording {
        emit_settings_event(hwnd, SettingsEvent::CancelHotkeyCapture);
        if let Some(st) = get_state_ptr(hwnd).as_mut() {
            st.layout = st.view.build_content_layout();
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
        return;
    }
    let (search_edit, has_search) = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            return;
        }
        let st = &*ptr;
        (st.search_edit, !st.view.search_query.is_empty())
    };
    if has_search {
        if let Some(st) = get_state_ptr(hwnd).as_mut() {
            st.suppress_en_change = true;
        }
        set_edit_text(search_edit, "");
        if let Some(st) = get_state_ptr(hwnd).as_mut() {
            st.suppress_en_change = false;
            st.view.search_query.clear();
            st.view.scroll_offset = 0.0;
            st.layout = st.view.build_content_layout();
            st.view.clamp_scroll(&st.layout);
        }
        sync_inline_edits(hwnd, false);
        let _ = InvalidateRect(Some(hwnd), None, false);
        return;
    }
    let _ = DestroyWindow(hwnd);
}

unsafe fn switch_category(hwnd: HWND, cat: SettingsCategory) {
    let was_recording = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            return;
        }
        (*ptr).view.recording.take().is_some()
    };
    if was_recording {
        emit_settings_event(hwnd, SettingsEvent::CancelHotkeyCapture);
    }
    let (api_edit, search_edit, has_search, should_wipe_api) = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            return;
        }
        let st = &*ptr;
        let has_s = !st.view.search_query.is_empty();
        (
            st.api_key_edit,
            st.search_edit,
            has_s,
            cat != SettingsCategory::Translate || has_s,
        )
    };
    if should_wipe_api && !api_edit.0.is_null() && IsWindow(Some(api_edit)).as_bool() {
        set_edit_text(api_edit, "");
    }
    if has_search {
        if let Some(st) = get_state_ptr(hwnd).as_mut() {
            st.suppress_en_change = true;
        }
        set_edit_text(search_edit, "");
        if let Some(st) = get_state_ptr(hwnd).as_mut() {
            st.suppress_en_change = false;
        }
    }
    if let Some(st) = get_state_ptr(hwnd).as_mut() {
        st.view.search_query.clear();
        st.view.category = cat;
        st.view.scroll_offset = 0.0;
        st.view.toast = None;
        st.layout = st.view.build_content_layout();
        st.view.clamp_scroll(&st.layout);
    }
    sync_inline_edits(hwnd, true);
    let _ = InvalidateRect(Some(hwnd), None, false);
}

unsafe fn handle_hit(hwnd: HWND, hit: SettingsHitTarget) {
    match hit {
        SettingsHitTarget::CloseWindow => {
            let _ = DestroyWindow(hwnd);
        }
        SettingsHitTarget::SidebarSearchFocus => {
            let ptr = get_state_ptr(hwnd);
            if !ptr.is_null() && !(*ptr).search_edit.0.is_null() {
                let _ = SetFocus(Some((*ptr).search_edit));
            }
        }
        SettingsHitTarget::InlineEditFocus(kind) => {
            let ptr = get_state_ptr(hwnd);
            if !ptr.is_null() {
                let target = match kind {
                    InlineEditSlotKind::TranslateApiKey => (*ptr).api_key_edit,
                    InlineEditSlotKind::OpenAiUrl => (*ptr).openai_url_edit,
                    InlineEditSlotKind::OpenAiModel => (*ptr).openai_model_edit,
                };
                if !target.0.is_null() && IsWindowVisible(target).as_bool() {
                    let _ = SetFocus(Some(target));
                }
            }
        }
        SettingsHitTarget::SidebarCategory(cat) => {
            switch_category(hwnd, cat);
        }
        SettingsHitTarget::ThemeCard(preset) => {
            emit_settings_event(hwnd, SettingsEvent::SetThemePreset(preset));
        }
        SettingsHitTarget::WindowModeCard(compact) => {
            emit_settings_event(hwnd, SettingsEvent::SetWindowModeCompact(compact));
        }
        SettingsHitTarget::SaveApiKeyButton => {
            let api_edit = {
                let ptr = get_state_ptr(hwnd);
                if ptr.is_null() {
                    return;
                }
                (*ptr).api_key_edit
            };
            let raw = read_edit_text(api_edit);
            set_edit_text(api_edit, "");
            emit_settings_event(hwnd, SettingsEvent::SaveTranslateApiKey(raw));
        }
        SettingsHitTarget::SaveOpenAiButton => {
            let (url_edit, model_edit) = {
                let ptr = get_state_ptr(hwnd);
                if ptr.is_null() {
                    return;
                }
                ((*ptr).openai_url_edit, (*ptr).openai_model_edit)
            };
            let url = read_edit_text(url_edit);
            let model = read_edit_text(model_edit);
            emit_settings_event(hwnd, SettingsEvent::SaveTranslateOpenAi { url, model });
        }
        SettingsHitTarget::Action(ev) => {
            // Wipe unsaved DPAPI API key whenever provider changes so keys can never cross providers.
            if matches!(ev, SettingsEvent::SetTranslateProvider(_)) {
                let api_edit = get_state_ptr(hwnd)
                    .as_ref()
                    .map(|st| st.api_key_edit)
                    .unwrap_or_default();
                if !api_edit.0.is_null() && IsWindow(Some(api_edit)).as_bool() {
                    set_edit_text(api_edit, "");
                }
            }

            // Cancel any in-flight hotkey capture before non-recording hotkey actions.
            match &ev {
                SettingsEvent::StartHotkeyCapture(target) => {
                    if let Some(st) = get_state_ptr(hwnd).as_mut() {
                        st.view.recording = Some(target.clone());
                        st.layout = st.view.build_content_layout();
                    }
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                SettingsEvent::CancelHotkeyCapture => {
                    if let Some(st) = get_state_ptr(hwnd).as_mut() {
                        st.view.recording = None;
                        st.layout = st.view.build_content_layout();
                    }
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                SettingsEvent::SetLauncherPreset(_)
                | SettingsEvent::ClearCommandHotkey(_)
                | SettingsEvent::ToggleHyperkey => {
                    if let Some(st) = get_state_ptr(hwnd).as_mut() {
                        st.view.recording = None;
                    }
                }
                _ => {}
            }
            emit_settings_event(hwnd, ev);
        }
    }
}

unsafe fn subclass_edit(edit: HWND) -> isize {
    if edit.0.is_null() {
        return 0;
    }
    SetWindowLongPtrW(
        edit,
        GWLP_WNDPROC,
        settings_edit_subclass as *const () as isize,
    )
}

unsafe extern "system" fn settings_edit_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        settings_edit_subclass_inner(hwnd, msg, wparam, lparam)
    }))
    .unwrap_or_else(|_| DefWindowProcW(hwnd, msg, wparam, lparam))
}

unsafe fn settings_edit_subclass_inner(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let parent = GetParent(hwnd).unwrap_or_default();
    let (orig, role) = {
        let ptr = get_state_ptr(parent);
        if ptr.is_null() {
            (0, 0u8)
        } else {
            let st = &*ptr;
            if hwnd == st.search_edit {
                (st.search_edit_proc, 1)
            } else if hwnd == st.api_key_edit {
                (st.api_key_edit_proc, 2)
            } else if hwnd == st.openai_url_edit {
                (st.openai_url_edit_proc, 3)
            } else if hwnd == st.openai_model_edit {
                (st.openai_model_edit_proc, 4)
            } else {
                (0, 0)
            }
        }
    };

    if msg == WM_CHAR && matches!(wparam.0 as u32, 0x09 | 0x0D | 0x1B) {
        return LRESULT(0);
    }
    if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
        let vk = wparam.0 as u16;
        let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
        let alt = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
        let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;

        if handle_window_shortcut(parent, vk, ctrl, alt, shift) {
            return LRESULT(0);
        }
        if vk == VK_RETURN.0 && !ctrl && !alt {
            match role {
                2 => handle_hit(parent, SettingsHitTarget::SaveApiKeyButton),
                3 | 4 => handle_hit(parent, SettingsHitTarget::SaveOpenAiButton),
                _ => {}
            }
            return LRESULT(0);
        }
    }

    if orig != 0 {
        let prev_proc: WNDPROC = Some(std::mem::transmute::<
            isize,
            unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        >(orig));
        return CallWindowProcW(prev_proc, hwnd, msg, wparam, lparam);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn create_child_edit(
    parent: HWND,
    visible: bool,
    font: HFONT,
    placeholder: &str,
    masked: bool,
    appearance: Appearance,
) -> HWND {
    let mut style = WS_CHILD
        | WS_TABSTOP
        | WS_CLIPSIBLINGS
        | WINDOW_STYLE(ES_AUTOHSCROLL as u32)
        | WINDOW_STYLE(ES_LEFT as u32);
    if visible {
        style |= WS_VISIBLE;
    }
    let edit = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        w!("EDIT"),
        PCWSTR::null(),
        style,
        0,
        0,
        10,
        10,
        Some(parent),
        None,
        None,
        None,
    )
    .unwrap_or_default();
    if !edit.0.is_null() {
        let theme_name = match appearance {
            Appearance::Dark => w!("DarkMode_Explorer"),
            Appearance::Light => w!("Explorer"),
        };
        let _ = SetWindowTheme(edit, theme_name, None);
        let _ = SendMessageW(
            edit,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
        let wide: Vec<u16> = placeholder
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let _ = SendMessageW(
            edit,
            EM_SETCUEBANNER,
            Some(WPARAM(1)),
            Some(LPARAM(wide.as_ptr() as isize)),
        );
        if masked {
            let _ = SendMessageW(
                edit,
                EM_SETPASSWORDCHAR,
                Some(WPARAM('•' as usize)),
                Some(LPARAM(0)),
            );
        }
    }
    edit
}

unsafe fn position_search_edit(hwnd: HWND) {
    let (edit, dpi) = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            return;
        }
        let st = &*ptr;
        (st.search_edit, st.dpi)
    };
    if edit.0.is_null() || !IsWindow(Some(edit)).as_bool() {
        return;
    }
    let scale = dpi / 96.0;
    let r = SettingsViewState::sidebar_search_rect();
    let left = ((r.left + 26.0) * scale).round() as i32;
    let top = ((r.top + 6.0) * scale).round() as i32;
    let width = ((r.width() - 34.0).max(40.0) * scale).round() as i32;
    let height = (20.0 * scale).round() as i32;
    let _ = SetWindowPos(
        edit,
        None,
        left,
        top,
        width,
        height,
        SWP_NOZORDER | SWP_NOACTIVATE,
    );
}

unsafe fn sync_inline_edits(hwnd: HWND, reseed_values: bool) {
    let (dpi, api_edit, url_edit, model_edit, url_seed, model_seed, api_slot, url_slot, model_slot) = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            return;
        }
        let st = &*ptr;
        let vp = SettingsViewState::viewport_rect();
        let dy = vp.top - st.view.scroll_offset;
        let mut api = None;
        let mut url = None;
        let mut model = None;
        for slot in &st.layout.edit_slots {
            match slot.kind {
                InlineEditSlotKind::TranslateApiKey => api = Some(slot.rect.translated_y(dy)),
                InlineEditSlotKind::OpenAiUrl => url = Some(slot.rect.translated_y(dy)),
                InlineEditSlotKind::OpenAiModel => model = Some(slot.rect.translated_y(dy)),
            }
        }
        (
            st.dpi,
            st.api_key_edit,
            st.openai_url_edit,
            st.openai_model_edit,
            st.view.snapshot.translate_openai_url.clone(),
            st.view.snapshot.translate_openai_model.clone(),
            api,
            url,
            model,
        )
    };

    let scale = dpi / 96.0;
    let vp = SettingsViewState::viewport_rect();

    let place_or_hide =
        |edit: HWND, rect: Option<DipRect>, seed: Option<&str>, wipe_on_hide: bool| {
            if edit.0.is_null() || !IsWindow(Some(edit)).as_bool() {
                return;
            }
            let was_visible = IsWindowVisible(edit).as_bool();
            if let Some(r) = rect {
                // Keep inline controls clear of the 16 DIP scroll-edge fade bands.
                let visible_in_vp = r.top >= vp.top + 14.0 && r.bottom <= vp.bottom - 14.0;
                if visible_in_vp {
                    if reseed_values || !was_visible {
                        if let Some(val) = seed {
                            set_edit_text(edit, val);
                        }
                    }
                    let left = ((r.left + 8.0) * scale).round() as i32;
                    let top = ((r.top + 4.5) * scale).round() as i32;
                    let width = ((r.width() - 16.0).max(40.0) * scale).round() as i32;
                    let height = (19.0 * scale).round() as i32;
                    let _ = SetWindowPos(
                        edit,
                        None,
                        left,
                        top,
                        width,
                        height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                    if !was_visible {
                        let _ = ShowWindow(edit, SW_SHOW);
                    }
                    return;
                }
            }
            if wipe_on_hide && rect.is_none() {
                // Always wipe unsaved DPAPI secrets whenever the API key field leaves the active layout.
                set_edit_text(edit, "");
            }
            if was_visible {
                if GetFocus() == edit {
                    let _ = SetFocus(Some(hwnd));
                }
                let _ = ShowWindow(edit, SW_HIDE);
            }
        };

    place_or_hide(api_edit, api_slot, None, true);
    place_or_hide(url_edit, url_slot, Some(&url_seed), false);
    place_or_hide(model_edit, model_slot, Some(&model_seed), false);
}

pub(crate) fn zeroize_u16_slice(buf: &mut [u16]) {
    for word in buf {
        // SAFETY: `word` is a valid mutable reference inside `buf`; volatile write
        // prevents the compiler from eliding the wipe before heap deallocation.
        unsafe {
            std::ptr::write_volatile(word, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

unsafe fn set_edit_text(edit: HWND, text: &str) {
    if edit.0.is_null() {
        return;
    }
    let mut wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let _ = SendMessageW(
        edit,
        WM_SETTEXT,
        Some(WPARAM(0)),
        Some(LPARAM(wide.as_ptr() as isize)),
    );
    zeroize_u16_slice(&mut wide);
}

unsafe fn read_edit_text(edit: HWND) -> String {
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

fn create_settings_edit_font(dpi: u32) -> HFONT {
    let face = if crate::paint::system_has_segoe_ui_variable() {
        w!("Segoe UI Variable Text")
    } else {
        w!("Segoe UI")
    };
    let height = -((13.0 * (dpi.max(96) as f32 / 96.0)).round() as i32);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            windows::Win32::Graphics::Gdi::DEFAULT_CHARSET,
            windows::Win32::Graphics::Gdi::OUT_TT_PRECIS,
            windows::Win32::Graphics::Gdi::CLIP_DEFAULT_PRECIS,
            windows::Win32::Graphics::Gdi::CLEARTYPE_QUALITY,
            FF_SWISS.0 as u32,
            face,
        )
    }
}

pub(crate) fn compute_centered_rect_for_work_area(work: RECT, dpi: f32) -> (i32, i32, i32, i32) {
    let scale = dpi.max(96.0) / 96.0;
    let work_w = (work.right - work.left).max(320);
    let work_h = (work.bottom - work.top).max(240);
    // Clamp window physical pixels cleanly inside the monitor work area on high-DPI small screens.
    let px_w = ((SETTINGS_WIDTH_DIP * scale).round() as i32).min((work_w - 24).max(320));
    let px_h = ((SETTINGS_HEIGHT_DIP * scale).round() as i32).min((work_h - 24).max(240));
    let x = work.left + (work_w - px_w) / 2;
    let y = work.top + (work_h - px_h) / 2;
    (x.max(work.left), y.max(work.top), px_w, px_h)
}

fn compute_centered_rect() -> (i32, i32, i32, i32, f32) {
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
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let _ = unsafe { GetMonitorInfoW(monitor, &mut info) };
    let (x, y, px_w, px_h) = compute_centered_rect_for_work_area(info.rcWork, dpi);
    (x, y, px_w, px_h, dpi)
}

fn pack_colorref(c: crate::theme::Color) -> COLORREF {
    let r = (c.red.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (c.green.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (c.blue.clamp(0.0, 1.0) * 255.0).round() as u32;
    COLORREF(r | (g << 8) | (b << 16))
}

#[cfg(test)]
mod secret_hygiene_tests {
    use super::*;

    #[test]
    fn zeroize_u16_slice_wipes_utf16_secret_buffer_in_place() {
        let mut buf: Vec<u16> = "sk-proj-secret-api-key-12345".encode_utf16().collect();
        assert!(buf.iter().any(|&w| w != 0));
        zeroize_u16_slice(&mut buf);
        assert!(buf.iter().all(|&w| w == 0));
    }
}
