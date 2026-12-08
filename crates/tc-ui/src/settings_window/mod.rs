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
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, InvalidateRect, SetBkColor, SetTextColor, HDC, HFONT, PAINTSTRUCT,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, ReleaseCapture, SetCapture, SetFocus, VK_ESCAPE, VK_F, VK_F4, VK_RETURN, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetParent, IsWindow, IsWindowVisible,
    SendMessageW, SetWindowLongPtrW, SetWindowPos, ShowWindow, EN_CHANGE, ES_AUTOHSCROLL, ES_LEFT,
    GWLP_USERDATA, GWLP_WNDPROC, HTCAPTION, HTCLIENT, IDC_ARROW, SWP_NOACTIVATE, SWP_NOZORDER,
    SW_HIDE, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE,
    WM_COMMAND, WM_CREATE, WM_CTLCOLOREDIT, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NCHITTEST, WM_PAINT,
    WM_SETFONT, WM_SIZE, WM_SYSKEYDOWN, WNDCLASS_STYLES, WS_CHILD, WS_CLIPCHILDREN,
    WS_CLIPSIBLINGS, WS_EX_APPWINDOW, WS_POPUP, WS_TABSTOP, WS_VISIBLE,
};

use crate::model::ToastKind;
use crate::theme::{Appearance, Theme};
use crate::win32_host::{
    active_cursor_monitor_and_dpi, apply_dwm_chrome, apply_edit_explorer_theme, call_prev_wndproc,
    catch_wnd_proc, compute_centered_rect_for_work_area_sized, create_ui_font,
    ensure_mouse_leave_tracking, extract_nccreate_userdata, get_window_state_ptr, key_modifiers,
    pack_colorref, promote_popup_to_foreground, read_edit_text, register_window_class,
    screen_lparam_to_client_dip, set_cue_banner, set_dpi_aware, set_edit_text, unpack_lparam_dip,
    untag_exclude_foreground, OwnedBrush, OwnedFont, EM_SETPASSWORDCHAR,
};

use renderer::{search_surface_color, SettingsRenderer};
use state::{ContentLayout, TITLEBAR_HEIGHT_DIP};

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
        let instance = unsafe {
            register_window_class(
                w!("YalSettingsWindow"),
                settings_wnd_proc,
                WNDCLASS_STYLES::default(),
                IDC_ARROW,
            )?
        };

        let (_, info, dpi) = active_cursor_monitor_and_dpi();
        let (x, y, px_w, px_h) = compute_centered_rect_for_work_area(info.rcWork, dpi);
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
                if !freed.get() {
                    unsafe {
                        drop(Box::from_raw(state_ptr));
                    }
                }
                return Err(format!("Settings window creation failed: {err}"));
            }
        };

        unsafe {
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
        if self.is_open() {
            unsafe {
                apply_snapshot_update(self.hwnd, snapshot, theme, toast, clear_recording);
            }
        }
    }
}

impl Drop for SettingsWindow {
    fn drop(&mut self) {
        self.close();
    }
}

#[inline]
unsafe fn get_state_ptr(hwnd: HWND) -> *mut SettingsWindowState {
    get_window_state_ptr::<SettingsWindowState>(hwnd)
}

unsafe fn apply_snapshot_update(
    hwnd: HWND,
    snapshot: SettingsSnapshot,
    theme: Option<Theme>,
    toast: Option<(ToastKind, String)>,
    clear_recording: bool,
) {
    let ptr = get_state_ptr(hwnd);
    if ptr.is_null() {
        return;
    }
    {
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
    }
    if let Some(new_theme) = theme {
        apply_theme_to_window(hwnd, new_theme);
    }
    sync_inline_edits(hwnd, false);
    let _ = InvalidateRect(Some(hwnd), None, false);
}

unsafe fn emit_settings_event(hwnd: HWND, event: SettingsEvent) {
    let cb = {
        let ptr = get_state_ptr(hwnd);
        if ptr.is_null() {
            return;
        }
        Rc::clone(&(*ptr).callback)
    };
    match cb(event) {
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
            apply_snapshot_update(hwnd, *snapshot, theme.map(|t| *t), toast, clear_recording);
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
        st.search_brush = Some(OwnedBrush::solid(search_surface_color(&st.theme)));
        st.field_brush = Some(OwnedBrush::solid(st.theme.field));
        [
            st.search_edit,
            st.api_key_edit,
            st.openai_url_edit,
            st.openai_model_edit,
        ]
    };
    apply_dwm_chrome(hwnd, &new_theme);
    for child in children {
        if !child.0.is_null() && IsWindow(Some(child)).as_bool() {
            apply_edit_explorer_theme(child, new_theme.appearance);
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
    catch_wnd_proc(hwnd, msg, wparam, lparam, || {
        settings_wnd_proc_inner(hwnd, msg, wparam, lparam)
    })
}

unsafe fn settings_wnd_proc_inner(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        return extract_nccreate_userdata(hwnd, msg, wparam, lparam);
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
                st.search_brush = Some(OwnedBrush::solid(search_surface_color(&st.theme)));
                st.field_brush = Some(OwnedBrush::solid(st.theme.field));
                st.theme
            };
            apply_dwm_chrome(hwnd, &theme);

            let font = create_ui_font(dpi as u32, 13.0, 400);
            let font_raw = font.raw();
            let app = theme.appearance;

            let search_edit =
                create_child_edit(hwnd, true, font_raw, "Search settings…", false, app);
            let api_key_edit = create_child_edit(
                hwnd,
                false,
                font_raw,
                "Paste API key (stored encrypted)…",
                true,
                app,
            );
            let openai_url_edit = create_child_edit(
                hwnd,
                false,
                font_raw,
                "https://api.openai.com/v1",
                false,
                app,
            );
            let openai_model_edit =
                create_child_edit(hwnd, false, font_raw, "gpt-4o-mini", false, app);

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
            let new_font = create_ui_font(new_dpi as u32, 13.0, 400);
            let font_raw = new_font.raw();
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
                st.renderer
                    .as_mut()
                    .is_none_or(|r| r.draw(&st.view, &st.layout, &st.theme))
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
            let (bg, brush_opt) = if child == st.search_edit {
                (search_surface_color(&st.theme), st.search_brush.as_ref())
            } else {
                (st.theme.field, st.field_brush.as_ref())
            };
            let _ = SetBkColor(hdc, pack_colorref(bg));
            LRESULT(brush_opt.map(|b| b.raw().0 as isize).unwrap_or(0))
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
            let (x, y) = screen_lparam_to_client_dip(hwnd, lparam, (*ptr).dpi);
            if y <= TITLEBAR_HEIGHT_DIP && !SettingsViewState::close_btn_rect().contains(x, y) {
                LRESULT(HTCAPTION as isize)
            } else {
                LRESULT(HTCLIENT as isize)
            }
        }
        WM_MOUSEMOVE => {
            if !(*ptr).tracking_mouse_leave {
                let mut tracking = false;
                ensure_mouse_leave_tracking(hwnd, &mut tracking);
                if tracking {
                    if let Some(st) = get_state_ptr(hwnd).as_mut() {
                        st.tracking_mouse_leave = true;
                    }
                }
            }
            let (x, y) = unpack_lparam_dip(lparam, (*ptr).dpi);

            if (*ptr).dragging_scrollbar {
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
                let c = st.view.hovered != hit || st.view.scrollbar_hovered != over_sb;
                st.view.hovered = hit;
                st.view.scrollbar_hovered = over_sb;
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
            let (x, y) = unpack_lparam_dip(lparam, (*ptr).dpi);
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
            let (x, y) = unpack_lparam_dip(lparam, (*ptr).dpi);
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
            let (ctrl, alt, shift) = key_modifiers();
            let _ = handle_window_shortcut(hwnd, vk, ctrl, alt, shift);
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let mut state = Box::from_raw(ptr);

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
            untag_exclude_foreground(hwnd);

            let emit_closed = !state.closed_emitted;
            state.closed_emitted = true;
            let cb = Rc::clone(&state.callback);
            state.freed_by_destroy.set(true);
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
        if !ptr.is_null() && !(*ptr).search_edit.0.is_null() {
            let _ = SetFocus(Some((*ptr).search_edit));
        }
        return true;
    }
    if ctrl && !alt && (b'1' as u16..=b'6' as u16).contains(&vk) {
        if let Some(&cat) = SettingsCategory::ALL.get((vk - b'1' as u16) as usize) {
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

unsafe fn clear_search_edit_silently(hwnd: HWND, search_edit: HWND) {
    if let Some(st) = get_state_ptr(hwnd).as_mut() {
        st.suppress_en_change = true;
    }
    set_edit_text(search_edit, "");
    if let Some(st) = get_state_ptr(hwnd).as_mut() {
        st.suppress_en_change = false;
    }
}

unsafe fn handle_escape_key(hwnd: HWND) {
    let was_recording = get_state_ptr(hwnd)
        .as_mut()
        .is_some_and(|st| st.view.recording.take().is_some());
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
        clear_search_edit_silently(hwnd, search_edit);
        if let Some(st) = get_state_ptr(hwnd).as_mut() {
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
    if get_state_ptr(hwnd)
        .as_mut()
        .is_some_and(|st| st.view.recording.take().is_some())
    {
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
        clear_search_edit_silently(hwnd, search_edit);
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
        SettingsHitTarget::SidebarCategory(cat) => switch_category(hwnd, cat),
        SettingsHitTarget::ThemeCard(preset) => {
            emit_settings_event(hwnd, SettingsEvent::SetThemePreset(preset));
        }
        SettingsHitTarget::WindowModeCard(compact) => {
            emit_settings_event(hwnd, SettingsEvent::SetWindowModeCompact(compact));
        }
        SettingsHitTarget::SaveApiKeyButton => {
            let Some(api_edit) = get_state_ptr(hwnd).as_ref().map(|st| st.api_key_edit) else {
                return;
            };
            let raw = read_edit_text(api_edit);
            set_edit_text(api_edit, "");
            emit_settings_event(hwnd, SettingsEvent::SaveTranslateApiKey(raw));
        }
        SettingsHitTarget::SaveOpenAiButton => {
            let Some((url_edit, model_edit)) = get_state_ptr(hwnd)
                .as_ref()
                .map(|st| (st.openai_url_edit, st.openai_model_edit))
            else {
                return;
            };
            let url = read_edit_text(url_edit);
            let model = read_edit_text(model_edit);
            emit_settings_event(hwnd, SettingsEvent::SaveTranslateOpenAi { url, model });
        }
        SettingsHitTarget::Action(ev) => {
            if matches!(ev, SettingsEvent::SetTranslateProvider(_)) {
                let api_edit = get_state_ptr(hwnd)
                    .as_ref()
                    .map(|st| st.api_key_edit)
                    .unwrap_or_default();
                if !api_edit.0.is_null() && IsWindow(Some(api_edit)).as_bool() {
                    set_edit_text(api_edit, "");
                }
            }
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
        0
    } else {
        SetWindowLongPtrW(
            edit,
            GWLP_WNDPROC,
            settings_edit_subclass as *const () as isize,
        )
    }
}

unsafe extern "system" fn settings_edit_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    catch_wnd_proc(hwnd, msg, wparam, lparam, || {
        settings_edit_subclass_inner(hwnd, msg, wparam, lparam)
    })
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
        let (ctrl, alt, shift) = key_modifiers();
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

    call_prev_wndproc(orig, hwnd, msg, wparam, lparam)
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
        apply_edit_explorer_theme(edit, appearance);
        let _ = SendMessageW(
            edit,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
        set_cue_banner(edit, placeholder);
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
    let Some((edit, dpi)) = get_state_ptr(hwnd)
        .as_ref()
        .map(|st| (st.search_edit, st.dpi))
    else {
        return;
    };
    if edit.0.is_null() || !IsWindow(Some(edit)).as_bool() {
        return;
    }
    let scale = dpi / 96.0;
    let r = SettingsViewState::sidebar_search_rect();
    let _ = SetWindowPos(
        edit,
        None,
        ((r.left + 26.0) * scale).round() as i32,
        ((r.top + 6.0) * scale).round() as i32,
        ((r.width() - 34.0).max(40.0) * scale).round() as i32,
        (20.0 * scale).round() as i32,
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
        let (mut api, mut url, mut model) = (None, None, None);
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
                if r.top >= vp.top + 14.0 && r.bottom <= vp.bottom - 14.0 {
                    if reseed_values || !was_visible {
                        if let Some(val) = seed {
                            set_edit_text(edit, val);
                        }
                    }
                    let _ = SetWindowPos(
                        edit,
                        None,
                        ((r.left + 8.0) * scale).round() as i32,
                        ((r.top + 4.5) * scale).round() as i32,
                        ((r.width() - 16.0).max(40.0) * scale).round() as i32,
                        (19.0 * scale).round() as i32,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                    if !was_visible {
                        let _ = ShowWindow(edit, SW_SHOW);
                    }
                    return;
                }
            }
            if wipe_on_hide && rect.is_none() {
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

pub(crate) fn compute_centered_rect_for_work_area(work: RECT, dpi: f32) -> (i32, i32, i32, i32) {
    compute_centered_rect_for_work_area_sized(
        work,
        dpi,
        SETTINGS_WIDTH_DIP,
        SETTINGS_HEIGHT_DIP,
        24,
    )
}

#[cfg(test)]
mod secret_hygiene_tests {
    use crate::win32_host::zeroize_u16_slice;

    #[test]
    fn zeroize_u16_slice_wipes_utf16_secret_buffer_in_place() {
        let mut buf: Vec<u16> = "sk-proj-secret-api-key-12345".encode_utf16().collect();
        assert!(buf.iter().any(|&w| w != 0));
        zeroize_u16_slice(&mut buf);
        assert!(buf.iter().all(|&w| w == 0));
    }
}
