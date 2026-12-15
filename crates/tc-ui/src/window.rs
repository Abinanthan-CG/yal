//! The native Win32 palette window.
//!
//! Borderless, always-on-top, rounded Windows 11 DWM frame painted in 1:1 DIPs
//! by Direct2D, paired with a seamlessly styled native Win32 `EDIT` control
//! using `SetFocus` (instant typing on open) and `EM_SETCUEBANNER` (native
//! placeholder text with zero fake-text hacks).

use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, MonitorFromRect,
    ScreenToClient, SetBkColor, SetTextColor, UpdateWindow, HDC, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, PAINTSTRUCT,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForSystem, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, VK_A, VK_B, VK_BACK, VK_C, VK_D, VK_DOWN, VK_E,
    VK_ESCAPE, VK_F, VK_H, VK_I, VK_J, VK_K, VK_L, VK_LEFT, VK_N, VK_OEM_4, VK_OEM_COMMA, VK_P,
    VK_R, VK_RETURN, VK_RIGHT, VK_S, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GetClientRect, GetCursorPos, GetForegroundWindow, GetMessageW, GetParent,
    GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindow,
    IsWindowVisible, KillTimer, LoadCursorW, PeekMessageW, PostMessageW, PostQuitMessage,
    SendMessageW, SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowsHookExW,
    ShowWindow, TranslateMessage, UnhookWindowsHookEx, ASFW_ANY, CS_DBLCLKS, EN_CHANGE,
    ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_LEFT, ES_MULTILINE, ES_WANTRETURN, GWLP_USERDATA,
    GWLP_WNDPROC, HHOOK, HTCAPTION, HTCLIENT, HWND_TOPMOST, IDC_ARROW, IDC_IBEAM, MINMAXINFO, MSG,
    MSLLHOOKSTRUCT, PM_REMOVE, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, WA_INACTIVE, WH_MOUSE_LL, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_ACTIVATE, WM_ACTIVATEAPP, WM_CAPTURECHANGED, WM_CHAR, WM_COMMAND, WM_CREATE,
    WM_CTLCOLOREDIT, WM_DESTROY, WM_DPICHANGED, WM_ENTERSIZEMOVE, WM_ERASEBKGND, WM_EXITSIZEMOVE,
    WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCCREATE, WM_NCHITTEST,
    WM_NCLBUTTONDBLCLK, WM_NCPAINT, WM_PAINT, WM_RBUTTONDOWN, WM_SETCURSOR, WM_SETFOCUS,
    WM_SETFONT, WM_SETTEXT, WM_SIZE, WM_SYSCHAR, WM_SYSKEYDOWN, WM_TIMER, WS_CHILD,
    WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_TABSTOP,
    WS_VISIBLE, WS_VSCROLL,
};

use crate::event::{ActionKey, Handler, PaletteEvent, PaletteReply};
use crate::model::{Model, MASTER_SPLIT_RATIO};
use crate::paint::{
    detail_preview_text, detail_text_fingerprint, utf16_slice, word_bounds_utf16, DetailTextState,
    Renderer,
};
use crate::theme::{Appearance, Metrics, Theme};
pub(crate) use crate::win32_host::{
    apply_dwm_chrome, bring_to_foreground_and_focus, pack_colorref as colorref, set_dpi_aware,
};
use crate::win32_host::{
    apply_edit_explorer_theme, call_prev_wndproc, catch_wnd_proc, create_ui_font,
    ensure_mouse_leave_tracking, extract_nccreate_userdata, key_modifiers, read_edit_text,
    register_window_class, restore_previous_foreground, screen_lparam_to_client_dip,
    set_cue_banner, set_edit_text, to_wide_null, unpack_lparam_dip, untag_exclude_foreground,
    OwnedBrush, OwnedFont, EM_SETPASSWORDCHAR, EM_SETSEL,
};

const EM_GETSEL: u32 = 0x00B0;
const EM_SETLIMITTEXT: u32 = 0x00C5;

const WM_APP_UP: u32 = 0x8001;
const WM_APP_DOWN: u32 = 0x8002;
const WM_APP_ESCAPE: u32 = 0x8003;
const WM_APP_RETURN: u32 = 0x8004;
const WM_APP_SHOW: u32 = 0x8005;
const WM_APP_CLOSE: u32 = 0x8006;
const WM_APP_QUIT: u32 = 0x8007;
const WM_APP_COMMAND: u32 = 0x8008;
const WM_APP_TOGGLE_TRAY: u32 = 0x8009;
const WM_APP_SETTINGS: u32 = 0x800A;
const WM_APP_REFRESH: u32 = 0x800B;
const WM_APP_LEFT: u32 = 0x800C;
const WM_APP_RIGHT: u32 = 0x800D;
const WM_APP_CTRL_RETURN: u32 = 0x800E;
const WM_APP_ACTION: u32 = 0x800F;
const WM_APP_ALT_RETURN: u32 = 0x8010;
const WM_APP_SHIFT_RETURN: u32 = 0x8011;
const WM_APP_QUICK_SELECT: u32 = 0x8012;
const WM_APP_COPY_CHORD: u32 = 0x8013;
const WM_APP_MENU_CHAR: u32 = 0x8014;
const WM_APP_RESET_POSITION: u32 = 0x8015;
const WM_APP_OUTSIDE_CLICK: u32 = 0x8016;
const WM_APP_COPY_SELECTION: u32 = 0x8017;
const WM_APP_EDITOR_SUBMIT: u32 = 0x8018;
const WM_APP_NEXT_SECTION: u32 = 0x8019;
const WM_APP_PREV_SECTION: u32 = 0x801A;
const WM_APP_APPLY_THEME: u32 = 0x801B;
const WM_APP_PREWARM: u32 = 0x801C;
const WM_APP_PREWARM_EMOJIS: u32 = 0x801D;
const LOADER_TIMER_ID: usize = 2;
const LOADER_TIMER_MS: u32 = 33;
const EMOJI_PREWARM_TIMER_ID: usize = 3;
const EMOJI_PREWARM_TIMER_MS: u32 = 16;
const EMOJI_PREWARM_CHUNK: usize = 8;

thread_local! {
    static OUTSIDE_CLICK_HOOK: Cell<isize> = const { Cell::new(0) };
    static OUTSIDE_CLICK_HWND: Cell<isize> = const { Cell::new(0) };
}

unsafe fn install_outside_click_hook(hwnd: HWND) {
    OUTSIDE_CLICK_HWND.with(|slot| slot.set(hwnd.0 as isize));
    if OUTSIDE_CLICK_HOOK.with(Cell::get) != 0 {
        return;
    }
    if let Ok(hook) = SetWindowsHookExW(WH_MOUSE_LL, Some(outside_click_mouse_proc), None, 0) {
        OUTSIDE_CLICK_HOOK.with(|slot| slot.set(hook.0 as isize));
    }
}

unsafe fn uninstall_outside_click_hook() {
    let raw = OUTSIDE_CLICK_HOOK.with(|slot| slot.replace(0));
    OUTSIDE_CLICK_HWND.with(|slot| slot.set(0));
    if raw != 0 {
        let _ = UnhookWindowsHookEx(HHOOK(raw as *mut c_void));
    }
}

unsafe extern "system" fn outside_click_mouse_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if code >= 0
            && matches!(
                wparam.0 as u32,
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN
            )
        {
            let hwnd_raw = OUTSIDE_CLICK_HWND.with(Cell::get);
            if hwnd_raw != 0 {
                let hwnd = HWND(hwnd_raw as *mut c_void);
                if IsWindow(Some(hwnd)).as_bool() && IsWindowVisible(hwnd).as_bool() {
                    let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
                    let mut rect = RECT::default();
                    if GetWindowRect(hwnd, &mut rect).is_ok() {
                        let pt = info.pt;
                        let inside = pt.x >= rect.left
                            && pt.x < rect.right
                            && pt.y >= rect.top
                            && pt.y < rect.bottom;
                        if !inside {
                            let _ = PostMessageW(
                                Some(hwnd),
                                WM_APP_OUTSIDE_CLICK,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                }
            }
        }
    }));
    CallNextHookEx(None, code, wparam, lparam)
}

const ACTION_TAB: usize = 1;
const ACTION_CTRL_P: usize = 2;
const ACTION_CTRL_K: usize = 3;
const ACTION_CTRL_DELETE: usize = 4;
const ACTION_SHIFT_TAB: usize = 5;
const ACTION_CTRL_I: usize = 6;
const ACTION_CTRL_H: usize = 7;
const ACTION_CTRL_R: usize = 8;
const ACTION_BACK: usize = 9;
const ACTION_CTRL_E: usize = 10;

const TRAY_BLUR_DEBOUNCE: Duration = Duration::from_millis(250);
const SHOW_ACTIVATION_GRACE: Duration = Duration::from_millis(220);
const DEFAULT_PLACEHOLDER: &str = "Search for apps or commands…";

/// What the palette knows about the display it is on.
#[derive(Clone, Copy, Debug)]
pub struct Display {
    pub system_dpi: u32,
    pub window_dpi: u32,
    pub target_width: f32,
    pub target_height: f32,
}

/// Tracks row click / double-click sequencing for `click_selects_only` screens
/// (e.g. File Search, Clipboard History) so single-clicking selects & previews
/// while double-clicking the same row activates it cleanly on `WM_LBUTTONUP`.
#[derive(Default)]
struct RowClickTracker {
    last_clicked_row: Option<usize>,
    pending_dblclk_row: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowClickAction {
    SelectOnly(usize),
    Activate(usize),
}

impl RowClickTracker {
    fn reset(&mut self) {
        self.last_clicked_row = None;
        self.pending_dblclk_row = None;
    }

    fn on_lbutton_down(&mut self) {
        self.pending_dblclk_row = None;
    }

    fn on_lbutton_dblclk(&mut self, click_selects_only: bool, hit: Option<usize>) {
        self.pending_dblclk_row = if click_selects_only {
            hit.filter(|&idx| self.last_clicked_row == Some(idx))
        } else {
            None
        };
    }

    fn on_lbutton_up(
        &mut self,
        click_selects_only: bool,
        hit: Option<usize>,
    ) -> Option<RowClickAction> {
        let armed = self.pending_dblclk_row.take();
        let Some(index) = hit else {
            self.last_clicked_row = None;
            return None;
        };
        if !click_selects_only {
            self.last_clicked_row = None;
            return Some(RowClickAction::Activate(index));
        }
        if armed == Some(index) {
            self.last_clicked_row = None;
            Some(RowClickAction::Activate(index))
        } else {
            self.last_clicked_row = Some(index);
            Some(RowClickAction::SelectOnly(index))
        }
    }
}

/// Everything the palette's window procedure needs.
struct State {
    hwnd: HWND,
    renderer: Option<Renderer>,
    model: Model,
    theme: Theme,
    edit: HWND,
    edit_proc: isize,
    font: Option<OwnedFont>,
    editor_edit: HWND,
    editor_edit_proc: isize,
    editor_font: Option<OwnedFont>,
    detail_text: DetailTextState,
    row_click: RowClickTracker,
    editor_active: bool,
    editor_seed: Option<(String, String)>,
    edit_masked: bool,
    last_placeholder: String,
    last_edit_rect: Option<(i32, i32, i32, i32)>,
    last_editor_rect: Option<(i32, i32, i32, i32)>,
    field_brush: Option<OwnedBrush>,
    last_blur_dismiss: Option<Instant>,
    last_shown_at: Option<Instant>,
    previous_foreground: Option<HWND>,
    hiding: bool,
    custom_origin: Option<(i32, i32)>,
    in_size_move: bool,
    tracking_mouse_leave: bool,
    loader_timer_active: bool,
    emoji_prewarm_timer_active: bool,
    prewarm_emojis: VecDeque<String>,
    suppress_en_change: bool,
    handler: Handler,
}

/// The palette's window, in a form that can cross a thread boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaletteHandle(isize);

impl PaletteHandle {
    pub fn of(hwnd: HWND) -> PaletteHandle {
        PaletteHandle(hwnd.0 as isize)
    }

    pub fn hwnd(&self) -> HWND {
        HWND(self.0 as *mut c_void)
    }
}

#[inline]
fn post_msg(handle: PaletteHandle, msg: u32, wparam: usize) {
    unsafe {
        let _ = PostMessageW(Some(handle.hwnd()), msg, WPARAM(wparam), LPARAM(0));
    }
}

/// Whether the palette's window is on screen.
pub fn is_visible(handle: PaletteHandle) -> bool {
    unsafe { IsWindowVisible(handle.hwnd()).as_bool() }
}

/// Asks the palette with this window to show itself, from any thread.
pub fn post_show(handle: PaletteHandle) {
    post_msg(handle, WM_APP_SHOW, 0);
}

/// Asks the palette with this window to close (hide), from any thread.
pub fn post_close(handle: PaletteHandle) {
    post_msg(handle, WM_APP_CLOSE, 0);
}

/// Asks the palette to toggle in response to a tray click (debounced against blur).
pub fn post_toggle_from_tray(handle: PaletteHandle) {
    post_msg(handle, WM_APP_TOGGLE_TRAY, 0);
}

/// Asks the palette's window thread to exit its message loop cleanly.
pub fn post_quit(handle: PaletteHandle) {
    post_msg(handle, WM_APP_QUIT, 0);
}

/// Shows the palette and delivers an application-defined command code on the
/// palette's own thread.
pub fn post_command(handle: PaletteHandle, code: u32) {
    post_msg(handle, WM_APP_COMMAND, code as usize);
}

/// Silently asks the palette to refresh its current model in-place.
pub fn post_refresh(handle: PaletteHandle) {
    post_msg(handle, WM_APP_REFRESH, 0);
}

/// Clears any dragged custom position and snaps the palette back to center.
pub fn post_reset_position(handle: PaletteHandle) {
    post_msg(handle, WM_APP_RESET_POSITION, 0);
}

/// Silently updates the palette's live `Theme` without showing or focusing the window.
pub fn post_apply_theme(handle: PaletteHandle, theme: Theme) {
    let boxed = Box::into_raw(Box::new(theme));
    unsafe {
        if PostMessageW(
            Some(handle.hwnd()),
            WM_APP_APPLY_THEME,
            WPARAM(0),
            LPARAM(boxed as isize),
        )
        .is_err()
        {
            drop(Box::from_raw(boxed));
        }
    }
}

/// Queues initial emoji glyphs to be pre-rasterized into the GPU sprite atlas in
/// small background timer chunks while the palette is hidden.
pub fn post_prewarm_emojis(handle: PaletteHandle, glyphs: Vec<String>) {
    if glyphs.is_empty() {
        return;
    }
    let boxed = Box::into_raw(Box::new(glyphs));
    unsafe {
        if PostMessageW(
            Some(handle.hwnd()),
            WM_APP_PREWARM_EMOJIS,
            WPARAM(0),
            LPARAM(boxed as isize),
        )
        .is_err()
        {
            drop(Box::from_raw(boxed));
        }
    }
}

/// The palette's window.
pub struct Palette {
    hwnd: HWND,
    state: *mut State,
}

impl Palette {
    /// Builds a palette window that answers to nobody.
    pub fn new(theme: Theme, model: Model) -> Result<Self, String> {
        Self::with_handler(theme, model, Box::new(crate::event::ignore))
    }

    /// Builds a palette window that tells the app what happens.
    pub fn with_handler(theme: Theme, model: Model, handler: Handler) -> Result<Self, String> {
        unsafe { set_dpi_aware() };
        unsafe { init_common_controls() };
        let instance = unsafe {
            register_window_class(
                w!("YalPaletteWindow"),
                window_procedure,
                CS_DBLCLKS,
                IDC_ARROW,
            )?
        };

        let metrics = theme.metrics;
        let initial_height = model.layout(metrics).window_height;

        let state_ptr = Box::into_raw(Box::new(State {
            hwnd: HWND(std::ptr::null_mut()),
            renderer: None,
            model,
            theme,
            edit: HWND(std::ptr::null_mut()),
            edit_proc: 0,
            font: None,
            editor_edit: HWND(std::ptr::null_mut()),
            editor_edit_proc: 0,
            editor_font: None,
            detail_text: DetailTextState::default(),
            row_click: RowClickTracker::default(),
            editor_active: false,
            editor_seed: None,
            edit_masked: false,
            last_placeholder: String::new(),
            last_edit_rect: None,
            last_editor_rect: None,
            field_brush: None,
            last_blur_dismiss: None,
            last_shown_at: None,
            previous_foreground: None,
            hiding: false,
            custom_origin: None,
            in_size_move: false,
            tracking_mouse_leave: false,
            loader_timer_active: false,
            emoji_prewarm_timer_active: false,
            prewarm_emojis: VecDeque::new(),
            suppress_en_change: false,
            handler,
        }));

        let hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                w!("YalPaletteWindow"),
                w!("YAL"),
                WS_POPUP | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                100,
                100,
                metrics.width as i32,
                initial_height as i32,
                None,
                None,
                Some(instance),
                Some(state_ptr as *mut c_void),
            )
        } {
            Ok(hwnd) => hwnd,
            Err(error) => {
                unsafe {
                    drop(Box::from_raw(state_ptr));
                }
                return Err(format!("the palette window could not be created: {error}"));
            }
        };

        unsafe {
            (*state_ptr).hwnd = hwnd;
        }
        place_window_rect(hwnd, metrics, initial_height, None);
        // Pre-warm the Direct2D/DirectWrite renderer asynchronously once the message
        // loop starts so even the first reveal after `--autostart` opens immediately.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_PREWARM, WPARAM(0), LPARAM(0));
        }

        Ok(Self {
            hwnd,
            state: state_ptr,
        })
    }

    /// Seed a persisted custom window position (loaded from settings on startup).
    pub fn set_saved_position(&self, origin: Option<(i32, i32)>) {
        let (hwnd, metrics, target_h) = unsafe {
            let state = &mut *self.state;
            state.custom_origin = origin;
            let m = state.theme.metrics;
            (state.hwnd, m, state.model.layout(m).window_height)
        };
        place_window_rect(hwnd, metrics, target_h, origin);
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn display(&self) -> Display {
        unsafe {
            let state = &*self.state;
            let (width, height) = state
                .renderer
                .as_ref()
                .map(|renderer| renderer.size())
                .unwrap_or((0.0, 0.0));
            Display {
                system_dpi: GetDpiForSystem(),
                window_dpi: GetDpiForWindow(self.hwnd),
                target_width: width,
                target_height: height,
            }
        }
    }

    pub fn model(&self) -> &Model {
        unsafe { &(*self.state).model }
    }

    pub fn repaint(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn show(&self) {
        unsafe {
            show_window(self.state);
        }
    }

    pub fn hide(&self) {
        unsafe {
            hide_palette_window(self.state, false);
        }
    }

    pub fn run(&self) {
        unsafe {
            let mut message = std::mem::zeroed::<MSG>();
            while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    pub fn pump(&self) {
        unsafe {
            let mut message = std::mem::zeroed::<MSG>();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    pub fn post_show(&self) {
        post_show(self.handle());
    }

    pub fn post_close(&self) {
        post_close(self.handle());
    }

    pub fn handle(&self) -> PaletteHandle {
        PaletteHandle::of(self.hwnd)
    }
}

impl Drop for Palette {
    fn drop(&mut self) {
        unsafe {
            uninstall_outside_click_hook();
            if !self.state.is_null() {
                for (child, orig) in [
                    ((*self.state).edit, (*self.state).edit_proc),
                    ((*self.state).editor_edit, (*self.state).editor_edit_proc),
                ] {
                    if orig != 0 && !child.0.is_null() && IsWindow(Some(child)).as_bool() {
                        let _ = SetWindowLongPtrW(child, GWLP_WNDPROC, orig);
                    }
                }
                if !self.hwnd.0.is_null() && IsWindow(Some(self.hwnd)).as_bool() {
                    if (*self.state).loader_timer_active {
                        let _ = KillTimer(Some(self.hwnd), LOADER_TIMER_ID);
                        (*self.state).loader_timer_active = false;
                    }
                    if (*self.state).emoji_prewarm_timer_active {
                        let _ = KillTimer(Some(self.hwnd), EMOJI_PREWARM_TIMER_ID);
                        (*self.state).emoji_prewarm_timer_active = false;
                    }
                    untag_exclude_foreground(self.hwnd);
                    let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(self.hwnd);
                }
                let state = Box::from_raw(self.state);
                self.state = std::ptr::null_mut();
                drop(state);
            }
            crate::d2d_shared::release_thread_d2d_factories();
        }
    }
}

#[derive(Clone, Copy)]
enum NavDir {
    Up,
    Down,
    NextSection,
    PrevSection,
    Left,
    Right,
}

unsafe fn navigate_selection(state_ptr: *mut State, hwnd: HWND, dir: NavDir) {
    let state = &*state_ptr;
    let is_compact =
        state.model.compact && state.model.action_menu.is_none() && state.model.grid.is_none();
    if is_compact {
        if matches!(dir, NavDir::Down | NavDir::NextSection) {
            let _ = dispatch(state_ptr, PaletteEvent::Action(ActionKey::Expand, 0));
        }
        return;
    }

    let (changed, notify_sel, new_sel) = {
        let state = &mut *state_ptr;
        state.row_click.reset();
        if let Some(menu) = state.model.action_menu.as_mut() {
            let prev = menu.selected;
            match dir {
                NavDir::Up => menu.select_previous(),
                NavDir::Down => menu.select_next(),
                _ => {}
            }
            (menu.selected != prev, false, 0)
        } else {
            let prev = active_selected_index(&state.model);
            let prev_scroll = state.model.scroll_offset;
            let cleared_hover = if let Some(grid) = state.model.grid.as_mut() {
                match dir {
                    NavDir::Up => grid.select_up(),
                    NavDir::Down => grid.select_down(),
                    NavDir::Left => grid.select_left(),
                    NavDir::Right => grid.select_right(),
                    NavDir::NextSection | NavDir::PrevSection => return,
                }
                grid.hovered.take().is_some()
            } else {
                match dir {
                    NavDir::Up => state.model.select_previous(),
                    NavDir::Down => state.model.select_next(),
                    NavDir::NextSection => state.model.select_next_section(),
                    NavDir::PrevSection => state.model.select_previous_section(),
                    NavDir::Left | NavDir::Right => return,
                }
                false
            };
            let metrics = state.theme.metrics;
            state.model.ensure_selected_visible(metrics);
            let next = active_selected_index(&state.model);
            if next != prev && !matches!(dir, NavDir::Left | NavDir::Right) {
                state.detail_text.selection = None;
            }
            let changed = next != prev
                || (state.model.scroll_offset - prev_scroll).abs() > f32::EPSILON
                || cleared_hover;
            let want_notify = !matches!(dir, NavDir::Left | NavDir::Right)
                && state.model.detail.is_some()
                && next != prev;
            (changed, want_notify, next)
        }
    };
    if notify_sel {
        if !dispatch(state_ptr, PaletteEvent::SelectionChanged(new_sel)) && changed {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    } else if changed {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe extern "system" fn window_procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    catch_wnd_proc(hwnd, message, wparam, lparam, || {
        window_procedure_inner(hwnd, message, wparam, lparam)
    })
}

unsafe fn window_procedure_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        return extract_nccreate_userdata(hwnd, message, wparam, lparam);
    }

    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }

    match message {
        WM_CREATE => {
            let (theme, placeholder) = {
                let state = &*state_ptr;
                let placeholder = if state.model.placeholder.is_empty() {
                    DEFAULT_PLACEHOLDER.to_string()
                } else {
                    state.model.placeholder.clone()
                };
                (state.theme, placeholder)
            };
            let dpi = GetDpiForWindow(hwnd).max(96);
            apply_dwm_chrome(hwnd, &theme);
            (*state_ptr).field_brush = Some(OwnedBrush::solid(theme.field));

            let edit = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                PCWSTR::null(),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | WS_CLIPSIBLINGS
                    | WINDOW_STYLE(ES_AUTOHSCROLL as u32)
                    | WINDOW_STYLE(ES_LEFT as u32),
                0,
                0,
                10,
                10,
                Some(hwnd),
                None,
                None,
                None,
            )
            .unwrap_or_default();

            let font = create_ui_font(dpi, 17.5, 350);
            let _ = SendMessageW(
                edit,
                WM_SETFONT,
                Some(WPARAM(font.raw().0 as usize)),
                Some(LPARAM(1)),
            );
            set_cue_banner(edit, &placeholder);
            let previous =
                SetWindowLongPtrW(edit, GWLP_WNDPROC, edit_procedure as *const () as isize);
            {
                let state = &mut *state_ptr;
                state.edit = edit;
                state.font = Some(font);
                state.edit_proc = previous;
                state.last_placeholder = placeholder;
            }

            let editor_edit = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                PCWSTR::null(),
                WS_CHILD
                    | WS_TABSTOP
                    | WS_CLIPSIBLINGS
                    | WS_VSCROLL
                    | WINDOW_STYLE(ES_MULTILINE as u32)
                    | WINDOW_STYLE(ES_WANTRETURN as u32)
                    | WINDOW_STYLE(ES_AUTOVSCROLL as u32)
                    | WINDOW_STYLE(ES_LEFT as u32),
                0,
                0,
                10,
                10,
                Some(hwnd),
                None,
                None,
                None,
            )
            .unwrap_or_default();

            let editor_font = create_ui_font(dpi, 14.0, 400);
            let mut prev_editor = 0isize;
            if !editor_edit.0.is_null() {
                let _ = SendMessageW(
                    editor_edit,
                    EM_SETLIMITTEXT,
                    Some(WPARAM(32_000)),
                    Some(LPARAM(0)),
                );
                let _ = SendMessageW(
                    editor_edit,
                    WM_SETFONT,
                    Some(WPARAM(editor_font.raw().0 as usize)),
                    Some(LPARAM(1)),
                );
                apply_edit_explorer_theme(editor_edit, theme.appearance);
                prev_editor = SetWindowLongPtrW(
                    editor_edit,
                    GWLP_WNDPROC,
                    editor_edit_procedure as *const () as isize,
                );
            }
            {
                let state = &mut *state_ptr;
                state.editor_edit = editor_edit;
                state.editor_font = Some(editor_font);
                state.editor_edit_proc = prev_editor;
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = ((wparam.0 & 0xffff) as u32).max(96);
            let new_font = create_ui_font(dpi, 17.5, 350);
            let new_editor_font = create_ui_font(dpi, 14.0, 400);
            let new_font_raw = new_font.raw();
            let new_editor_font_raw = new_editor_font.raw();
            let (edit, editor_edit, _old_font, _old_editor_font, metrics, win_h) = {
                let state = &mut *state_ptr;
                if let Some(renderer) = state.renderer.as_mut() {
                    renderer.set_dpi(dpi as f32);
                }
                let old_font = state.font.replace(new_font);
                let old_editor_font = state.editor_font.replace(new_editor_font);
                let m = state.theme.metrics;
                (
                    state.edit,
                    state.editor_edit,
                    old_font,
                    old_editor_font,
                    m,
                    state.model.layout(m).window_height,
                )
            };
            let _ = SendMessageW(
                edit,
                WM_SETFONT,
                Some(WPARAM(new_font_raw.0 as usize)),
                Some(LPARAM(1)),
            );
            if !editor_edit.0.is_null() {
                let _ = SendMessageW(
                    editor_edit,
                    WM_SETFONT,
                    Some(WPARAM(new_editor_font_raw.0 as usize)),
                    Some(LPARAM(1)),
                );
            }
            drop(_old_font);
            drop(_old_editor_font);
            (*state_ptr).last_edit_rect = None;
            (*state_ptr).last_editor_rect = None;
            let _ = resize_window_rect_for_dpi(hwnd, metrics, win_h, dpi as f32);
            let width_px = (metrics.width * (dpi as f32 / 96.0)).round() as i32;
            sync_edit_positions(state_ptr, hwnd, width_px);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_SIZE => {
            let (width, height) = (
                (lparam.0 & 0xffff) as u32,
                ((lparam.0 >> 16) & 0xffff) as u32,
            );
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            if let Some(renderer) = (*state_ptr).renderer.as_mut() {
                renderer.set_dpi(dpi);
                let _ = renderer.resize(width, height);
            }
            sync_edit_positions(state_ptr, hwnd, width as i32);
            LRESULT(0)
        }
        WM_SETFOCUS => {
            let target = if (*state_ptr).model.editor.is_some() {
                (*state_ptr).editor_edit
            } else {
                (*state_ptr).edit
            };
            if !target.0.is_null() && IsWindow(Some(target)).as_bool() {
                let _ = SetFocus(Some(target));
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut paint = std::mem::zeroed::<PAINTSTRUCT>();
            let _ = BeginPaint(hwnd, &mut paint);
            paint_palette_now(state_ptr);
            let _ = EndPaint(hwnd, &paint);
            LRESULT(0)
        }
        WM_ERASEBKGND | WM_NCCALCSIZE | WM_NCACTIVATE | WM_NCPAINT => {
            LRESULT(if matches!(message, WM_ERASEBKGND | WM_NCACTIVATE) {
                1
            } else {
                0
            })
        }
        WM_COMMAND => {
            let code = (wparam.0 >> 16) & 0xffff;
            let source = HWND(lparam.0 as *mut c_void);
            if code as u32 == EN_CHANGE
                && source == (*state_ptr).edit
                && !(*state_ptr).suppress_en_change
            {
                let text = read_edit_text((*state_ptr).edit);
                (*state_ptr).model.query = text.clone();
                (*state_ptr).detail_text.selection = None;
                dispatch(state_ptr, PaletteEvent::QueryChanged(text));
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let control = HDC(wparam.0 as *mut c_void);
            let state = &*state_ptr;
            let _ = SetTextColor(control, colorref(state.theme.text));
            let _ = SetBkColor(control, colorref(state.theme.field));
            let brush = state
                .field_brush
                .as_ref()
                .map(|b| b.raw().0)
                .unwrap_or_default();
            LRESULT(brush as isize)
        }
        WM_NCHITTEST => {
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let (x_dip, y_dip) = screen_lparam_to_client_dip(hwnd, lparam, dpi);
            let state = &*state_ptr;
            let metrics = state.theme.metrics;
            let layout = state.model.layout(metrics);
            let win_h = layout.window_height;

            if state.model.action_menu.is_some() {
                return LRESULT(HTCLIENT as isize);
            }
            if (state.model.back_button || state.model.editor.is_some())
                && x_dip <= 44.0
                && y_dip <= metrics.field_height
            {
                return LRESULT(HTCLIENT as isize);
            }
            if state.model.editor.is_none() && layout.max_scroll() > 1.0 {
                let scroll_edge_x = if state.model.detail.is_some() && state.model.grid.is_none() {
                    (metrics.width * MASTER_SPLIT_RATIO).round()
                } else {
                    metrics.width
                };
                if y_dip >= layout.list_top
                    && y_dip <= layout.list_bottom
                    && x_dip >= scroll_edge_x - 14.0
                    && x_dip <= scroll_edge_x
                {
                    return LRESULT(HTCLIENT as isize);
                }
            }
            if y_dip >= win_h - metrics.footer_height
                && state
                    .renderer
                    .as_ref()
                    .is_some_and(|r| r.footer_hit_at(x_dip).is_some())
            {
                return LRESULT(HTCLIENT as isize);
            }

            let in_header = y_dip <= metrics.field_height;
            let in_footer = y_dip >= win_h - metrics.footer_height;
            let in_edge = x_dip <= metrics.padding || x_dip >= metrics.width - metrics.padding;
            LRESULT(if in_header || in_footer || in_edge {
                HTCAPTION as isize
            } else {
                HTCLIENT as isize
            })
        }
        WM_NCLBUTTONDBLCLK => {
            if wparam.0 as u32 == HTCAPTION {
                reset_custom_position(state_ptr, hwnd);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_ENTERSIZEMOVE => {
            (*state_ptr).in_size_move = true;
            LRESULT(0)
        }
        WM_EXITSIZEMOVE => {
            (*state_ptr).in_size_move = false;
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok() {
                let origin = (rect.left, rect.top);
                (*state_ptr).custom_origin = Some(origin);
                dispatch(state_ptr, PaletteEvent::WindowMoved(Some(origin)));
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xffff) as u32 == HTCLIENT {
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt).is_ok() {
                    let _ = ScreenToClient(hwnd, &mut pt);
                    let dpi_scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
                    let state = &*state_ptr;
                    if state.model.action_menu.is_none()
                        && state.model.editor.is_none()
                        && state
                            .detail_text
                            .contains_point(pt.x as f32 / dpi_scale, pt.y as f32 / dpi_scale)
                    {
                        if let Ok(ibeam) = LoadCursorW(None, IDC_IBEAM) {
                            let _ = SetCursor(Some(ibeam));
                            return LRESULT(1);
                        }
                    }
                }
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            ensure_mouse_leave_tracking(hwnd, &mut (*state_ptr).tracking_mouse_leave);
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let (x_dip, y_dip) = unpack_lparam_dip(lparam, dpi);

            if (*state_ptr).detail_text.dragging {
                let aborted = {
                    let state = &mut *state_ptr;
                    if let (Some(detail), Some(renderer), Some((_, vp_t, _, vp_b))) = (
                        state.model.detail.as_ref(),
                        state.renderer.as_ref(),
                        state.detail_text.viewport_rect,
                    ) {
                        if y_dip < vp_t {
                            state
                                .detail_text
                                .scroll_by(-((vp_t - y_dip).min(24.0) * 0.45 + 4.0));
                        } else if y_dip > vp_b {
                            state
                                .detail_text
                                .scroll_by((y_dip - vp_b).min(24.0) * 0.45 + 4.0);
                        }
                        let (text_x, text_y) = state.detail_text.text_origin;
                        let text_w = state.detail_text.text_width;
                        let scroll = state.detail_text.scroll_offset;
                        if let Some(pos) = renderer.hit_test_detail_text(
                            detail_preview_text(detail),
                            text_w,
                            x_dip - text_x,
                            (y_dip - text_y) + scroll,
                        ) {
                            let anchor = state.detail_text.selection.map(|(a, _)| a).unwrap_or(pos);
                            state.detail_text.selection = Some((anchor, pos));
                        }
                        false
                    } else {
                        state.detail_text.dragging = false;
                        true
                    }
                };
                if aborted {
                    let _ = ReleaseCapture();
                } else {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }

            let needs_repaint = {
                let state = &mut *state_ptr;
                let metrics = state.theme.metrics;
                let layout = state.model.layout(metrics);
                let win_h = layout.window_height;

                if let Some(menu) = state.model.action_menu.as_mut() {
                    let hovered = menu.hit_test_dip(x_dip, y_dip, metrics, win_h);
                    let mut changed = menu.hovered != hovered;
                    menu.hovered = hovered;
                    if state.model.scrollbar_hovered {
                        state.model.scrollbar_hovered = false;
                        changed = true;
                    }
                    if state.model.footer_hovered.take().is_some() {
                        changed = true;
                    }
                    changed
                } else {
                    let hovered = state.model.hit_test_dip(x_dip, y_dip, metrics);
                    let mut changed = if let Some(grid) = state.model.grid.as_mut() {
                        let c = grid.hovered != hovered;
                        grid.hovered = hovered;
                        c
                    } else {
                        let c = state.model.hovered != hovered;
                        state.model.hovered = hovered;
                        c
                    };

                    let scroll_edge_x =
                        if state.model.detail.is_some() && state.model.grid.is_none() {
                            (metrics.width * MASTER_SPLIT_RATIO).round()
                        } else {
                            metrics.width
                        };
                    let over_scrollbar = layout.max_scroll() > 1.0
                        && y_dip >= layout.list_top
                        && y_dip <= layout.list_bottom
                        && x_dip >= scroll_edge_x - 14.0
                        && x_dip <= scroll_edge_x;
                    if state.model.scrollbar_hovered != over_scrollbar {
                        state.model.scrollbar_hovered = over_scrollbar;
                        changed = true;
                    }

                    let footer_hovered = (y_dip >= win_h - metrics.footer_height)
                        .then(|| {
                            state
                                .renderer
                                .as_ref()
                                .and_then(|r| r.footer_hit_at(x_dip))
                                .map(|(idx, _)| idx)
                        })
                        .flatten();
                    if state.model.footer_hovered != footer_hovered {
                        state.model.footer_hovered = footer_hovered;
                        changed = true;
                    }
                    changed
                }
            };
            if needs_repaint {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let state = &mut *state_ptr;
            state.tracking_mouse_leave = false;
            let mut cleared = if let Some(menu) = state.model.action_menu.as_mut() {
                menu.hovered.take().is_some()
            } else if let Some(grid) = state.model.grid.as_mut() {
                grid.hovered.take().is_some()
            } else {
                state.model.hovered.take().is_some()
            };
            if state.model.scrollbar_hovered {
                state.model.scrollbar_hovered = false;
                cleared = true;
            }
            if state.model.footer_hovered.take().is_some() {
                cleared = true;
            }
            if cleared {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let wheel_delta = ((wparam.0 >> 16) as i16) as f32;
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let (x_dip, y_dip) = screen_lparam_to_client_dip(hwnd, lparam, dpi);

            let state = &mut *state_ptr;
            let metrics = state.theme.metrics;
            if state.model.action_menu.is_none()
                && state.model.editor.is_none()
                && state.model.detail.is_some()
                && (state.detail_text.contains_point(x_dip, y_dip)
                    || x_dip >= (metrics.width * MASTER_SPLIT_RATIO).round())
            {
                state.detail_text.scroll_by(-(wheel_delta / 120.0) * 44.0);
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }
            if state.model.editor.is_none() {
                state.row_click.reset();
                state
                    .model
                    .scroll_by(-(wheel_delta / 120.0) * (metrics.row_height * 1.5), metrics);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let (x_dip, y_dip) = unpack_lparam_dip(lparam, dpi);

            let (started_drag, needs_repaint) = {
                let state = &mut *state_ptr;
                state.row_click.on_lbutton_down();
                if state.model.action_menu.is_none() && state.model.editor.is_none() {
                    if state.detail_text.contains_point(x_dip, y_dip) {
                        state.row_click.reset();
                        if let (Some(detail), Some(renderer)) =
                            (state.model.detail.as_ref(), state.renderer.as_ref())
                        {
                            let (text_x, text_y) = state.detail_text.text_origin;
                            if let Some(pos) = renderer.hit_test_detail_text(
                                detail_preview_text(detail),
                                state.detail_text.text_width,
                                x_dip - text_x,
                                (y_dip - text_y) + state.detail_text.scroll_offset,
                            ) {
                                state.detail_text.selection = Some((pos, pos));
                                state.detail_text.dragging = true;
                                (true, true)
                            } else {
                                (false, false)
                            }
                        } else {
                            (false, false)
                        }
                    } else {
                        (false, state.detail_text.selection.take().is_some())
                    }
                } else {
                    (false, false)
                }
            };
            if started_drag {
                let _ = SetCapture(hwnd);
            }
            if needs_repaint {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let (x_dip, y_dip) = unpack_lparam_dip(lparam, dpi);

            let needs_repaint = {
                let state = &mut *state_ptr;
                if state.model.action_menu.is_none() && state.model.editor.is_none() {
                    if state.detail_text.contains_point(x_dip, y_dip) {
                        state.row_click.reset();
                        if let (Some(detail), Some(renderer)) =
                            (state.model.detail.as_ref(), state.renderer.as_ref())
                        {
                            let (text_x, text_y) = state.detail_text.text_origin;
                            let text = detail_preview_text(detail);
                            if let Some(pos) = renderer.hit_test_detail_text(
                                text,
                                state.detail_text.text_width,
                                x_dip - text_x,
                                (y_dip - text_y) + state.detail_text.scroll_offset,
                            ) {
                                state.detail_text.selection = Some(word_bounds_utf16(text, pos));
                                state.detail_text.dragging = false;
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    } else if state.model.click_selects_only {
                        let hit = state.model.hit_test_dip(x_dip, y_dip, state.theme.metrics);
                        state.row_click.on_lbutton_dblclk(true, hit);
                        false
                    } else {
                        state.row_click.reset();
                        false
                    }
                } else {
                    state.row_click.reset();
                    false
                }
            };
            if needs_repaint {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if (*state_ptr).detail_text.dragging {
                (*state_ptr).detail_text.dragging = false;
                (*state_ptr).row_click.reset();
                let _ = ReleaseCapture();
                let _ = InvalidateRect(Some(hwnd), None, false);
                return LRESULT(0);
            }

            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let (x_dip, y_dip) = unpack_lparam_dip(lparam, dpi);

            let (metrics, win_h, has_menu, has_back) = {
                let state = &*state_ptr;
                let m = state.theme.metrics;
                (
                    m,
                    state.model.layout(m).window_height,
                    state.model.action_menu.is_some(),
                    state.model.back_button || state.model.editor.is_some(),
                )
            };

            if has_menu {
                (*state_ptr).row_click.reset();
                let (action_id, inside_card) = {
                    let state = &mut *state_ptr;
                    if let Some(menu) = state.model.action_menu.as_mut() {
                        let (ml, mt, mr, mb) = menu.rect(metrics, win_h);
                        let in_card = x_dip >= ml && x_dip <= mr && y_dip >= mt && y_dip <= mb;
                        let hit = menu.hit_test_dip(x_dip, y_dip, metrics, win_h).and_then(
                            |filtered_idx| {
                                menu.selected = filtered_idx;
                                menu.selected_item().map(|i| i.id.clone())
                            },
                        );
                        (hit, in_card)
                    } else {
                        (None, false)
                    }
                };
                if let Some(id) = action_id {
                    let _ = dispatch(state_ptr, PaletteEvent::ActionMenuActivated(id));
                } else if !inside_card {
                    let target_h = {
                        let state = &mut *state_ptr;
                        let _ = state.model.action_menu.take();
                        state.model.layout(metrics).window_height
                    };
                    let resized = resize_window_rect(hwnd, metrics, target_h);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    if resized && IsWindowVisible(hwnd).as_bool() {
                        let _ = UpdateWindow(hwnd);
                    }
                    let _ = dispatch(state_ptr, PaletteEvent::ActionMenuDismissed);
                }
                return LRESULT(0);
            }

            if has_back && x_dip <= 44.0 && y_dip <= metrics.field_height {
                (*state_ptr).row_click.reset();
                dispatch(state_ptr, PaletteEvent::Escape);
                return LRESULT(0);
            }

            if y_dip >= win_h - metrics.footer_height {
                let hit_keycap = (*state_ptr)
                    .renderer
                    .as_ref()
                    .and_then(|r| r.footer_hit_at(x_dip))
                    .map(|(_, k)| k.to_string());
                if let Some(keycap) = hit_keycap {
                    (*state_ptr).row_click.reset();
                    let selected = active_selected_index(&(*state_ptr).model);
                    dispatch_footer_keycap(state_ptr, &keycap, selected);
                    return LRESULT(0);
                }
            }

            let click_action = {
                let state = &mut *state_ptr;
                let hit = state.model.hit_test_dip(x_dip, y_dip, metrics);
                if let Some(index) = hit {
                    state.detail_text.selection = None;
                    if let Some(grid) = state.model.grid.as_mut() {
                        grid.selected = index;
                    } else {
                        state.model.selected = index;
                    }
                }
                state
                    .row_click
                    .on_lbutton_up(state.model.click_selects_only, hit)
            };
            match click_action {
                Some(RowClickAction::SelectOnly(index)) => {
                    if !dispatch(state_ptr, PaletteEvent::SelectionChanged(index)) {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                Some(RowClickAction::Activate(index)) => {
                    let _ = dispatch(state_ptr, PaletteEvent::Activated(index));
                }
                None => {}
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            (*state_ptr).detail_text.dragging = false;
            (*state_ptr).row_click.on_lbutton_down();
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let (x_dip, y_dip) = unpack_lparam_dip(lparam, dpi);
            let selected = {
                let state = &*state_ptr;
                (state.model.action_menu.is_none()
                    && state.model.editor.is_none()
                    && state.detail_text.contains_point(x_dip, y_dip))
                .then(|| extract_selected_detail_text(state))
                .flatten()
            };
            if let Some(text) = selected {
                dispatch(state_ptr, PaletteEvent::CopySelection(text));
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xffff) == WA_INACTIVE as usize
                && IsWindowVisible(hwnd).as_bool()
                && !(*state_ptr).in_size_move
                && !(*state_ptr).hiding
            {
                let activating = HWND(lparam.0 as *mut c_void);
                let same_process = if !activating.0.is_null() {
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(activating, Some(&mut pid));
                    pid != 0 && pid == GetCurrentProcessId()
                } else {
                    false
                };
                let in_grace = !same_process
                    && (*state_ptr)
                        .last_shown_at
                        .is_some_and(|at| at.elapsed() < SHOW_ACTIVATION_GRACE);
                if in_grace {
                    let active_edit = if (*state_ptr).model.editor.is_some() {
                        (*state_ptr).editor_edit
                    } else {
                        (*state_ptr).edit
                    };
                    bring_to_foreground_and_focus(hwnd, active_edit, false);
                } else {
                    (*state_ptr).last_blur_dismiss = Some(Instant::now());
                    dismiss(state_ptr, false);
                }
            }
            LRESULT(0)
        }
        WM_ACTIVATEAPP | WM_APP_OUTSIDE_CLICK => {
            if (message == WM_APP_OUTSIDE_CLICK || wparam.0 == 0)
                && IsWindowVisible(hwnd).as_bool()
                && !(*state_ptr).in_size_move
                && !(*state_ptr).hiding
            {
                let in_grace = (*state_ptr)
                    .last_shown_at
                    .is_some_and(|at| at.elapsed() < SHOW_ACTIVATION_GRACE);
                if !in_grace {
                    (*state_ptr).last_blur_dismiss = Some(Instant::now());
                    dismiss(state_ptr, false);
                }
            }
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let info = &mut *(lparam.0 as *mut MINMAXINFO);
            info.ptMaxSize = POINT {
                x: i32::MAX,
                y: i32::MAX,
            };
            info.ptMaxPosition = POINT { x: 0, y: 0 };
            info.ptMinTrackSize = POINT { x: 320, y: 48 };
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let key = wparam.0 as u16;
            let (ctrl_down, alt_down, shift_down) = key_modifiers();
            if key == VK_ESCAPE.0 {
                let _ = SendMessageW(hwnd, WM_APP_ESCAPE, Some(WPARAM(0)), Some(LPARAM(0)));
            } else if ctrl_down
                && !alt_down
                && !shift_down
                && key == VK_C.0
                && (*state_ptr).model.action_menu.is_none()
                && (*state_ptr).model.editor.is_none()
                && (*state_ptr).detail_text.selected_range().is_some()
            {
                let _ = SendMessageW(
                    hwnd,
                    WM_APP_COPY_SELECTION,
                    Some(WPARAM(0)),
                    Some(LPARAM(0)),
                );
            }
            LRESULT(0)
        }
        WM_APP_UP => {
            navigate_selection(state_ptr, hwnd, NavDir::Up);
            LRESULT(0)
        }
        WM_APP_DOWN => {
            navigate_selection(state_ptr, hwnd, NavDir::Down);
            LRESULT(0)
        }
        WM_APP_NEXT_SECTION => {
            navigate_selection(state_ptr, hwnd, NavDir::NextSection);
            LRESULT(0)
        }
        WM_APP_PREV_SECTION => {
            navigate_selection(state_ptr, hwnd, NavDir::PrevSection);
            LRESULT(0)
        }
        WM_APP_LEFT => {
            navigate_selection(state_ptr, hwnd, NavDir::Left);
            LRESULT(0)
        }
        WM_APP_RIGHT => {
            navigate_selection(state_ptr, hwnd, NavDir::Right);
            LRESULT(0)
        }
        WM_APP_MENU_CHAR => {
            let ch = wparam.0 as u32;
            let resize_target = {
                let state = &mut *state_ptr;
                if let Some(menu) = state.model.action_menu.as_mut() {
                    if ch == 0x08 {
                        menu.query.pop();
                        menu.selected = 0;
                    } else if let Some(c) = char::from_u32(ch) {
                        if !c.is_control() {
                            menu.query.push(c);
                            menu.selected = 0;
                        }
                    }
                    let m = state.theme.metrics;
                    Some((m, state.model.layout(m).window_height))
                } else {
                    None
                }
            };
            if let Some((metrics, target_h)) = resize_target {
                let resized = resize_window_rect(hwnd, metrics, target_h);
                let _ = InvalidateRect(Some(hwnd), None, false);
                if resized && IsWindowVisible(hwnd).as_bool() {
                    let _ = UpdateWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_APP_ESCAPE => {
            let dismissed_menu = {
                let state = &mut *state_ptr;
                state.model.action_menu.take().map(|_| {
                    let m = state.theme.metrics;
                    (m, state.model.layout(m).window_height)
                })
            };
            if let Some((metrics, target_h)) = dismissed_menu {
                let resized = resize_window_rect(hwnd, metrics, target_h);
                let _ = InvalidateRect(Some(hwnd), None, false);
                if resized && IsWindowVisible(hwnd).as_bool() {
                    let _ = UpdateWindow(hwnd);
                }
                let _ = dispatch(state_ptr, PaletteEvent::ActionMenuDismissed);
            } else if (*state_ptr).model.editor.is_some() {
                let _ = dispatch(state_ptr, PaletteEvent::Escape);
            } else {
                handle_escape(state_ptr);
            }
            LRESULT(0)
        }
        WM_APP_RETURN => {
            let menu_choice = (*state_ptr)
                .model
                .action_menu
                .as_ref()
                .and_then(|m| m.selected_item().map(|i| i.id.clone()));
            if let Some(action_id) = menu_choice {
                dispatch(state_ptr, PaletteEvent::ActionMenuActivated(action_id));
            } else if (*state_ptr).model.action_menu.is_none() {
                let selected = active_selected_index(&(*state_ptr).model);
                dispatch(state_ptr, PaletteEvent::Activated(selected));
            }
            LRESULT(0)
        }
        WM_APP_CTRL_RETURN | WM_APP_ALT_RETURN | WM_APP_SHIFT_RETURN | WM_APP_COPY_CHORD => {
            let selected = active_selected_index(&(*state_ptr).model);
            let ev = match message {
                WM_APP_CTRL_RETURN => PaletteEvent::SecondaryActivated(selected),
                WM_APP_ALT_RETURN => PaletteEvent::TertiaryActivated(selected),
                WM_APP_SHIFT_RETURN => PaletteEvent::QuaternaryActivated(selected),
                _ => PaletteEvent::CopyChord(selected),
            };
            dispatch(state_ptr, ev);
            LRESULT(0)
        }
        WM_APP_QUICK_SELECT => {
            dispatch(state_ptr, PaletteEvent::QuickSelect(wparam.0));
            LRESULT(0)
        }
        WM_APP_ACTION => {
            let action = match wparam.0 {
                ACTION_TAB => Some(ActionKey::Tab),
                ACTION_SHIFT_TAB => Some(ActionKey::ShiftTab),
                ACTION_CTRL_P => Some(ActionKey::CtrlP),
                ACTION_CTRL_K => Some(ActionKey::CtrlK),
                ACTION_CTRL_I => Some(ActionKey::CtrlI),
                ACTION_CTRL_H => Some(ActionKey::CtrlH),
                ACTION_CTRL_R => Some(ActionKey::CtrlR),
                ACTION_BACK => Some(ActionKey::Back),
                ACTION_CTRL_DELETE => Some(ActionKey::CtrlDelete),
                ACTION_CTRL_E => Some(ActionKey::CtrlE),
                _ => None,
            };
            if let Some(key) = action {
                let selected = active_selected_index(&(*state_ptr).model);
                dispatch(state_ptr, PaletteEvent::Action(key, selected));
            }
            LRESULT(0)
        }
        WM_APP_COPY_SELECTION => {
            if let Some(text) = extract_selected_detail_text(&*state_ptr) {
                dispatch(state_ptr, PaletteEvent::CopySelection(text));
            }
            LRESULT(0)
        }
        WM_APP_EDITOR_SUBMIT => {
            let editor_edit = (*state_ptr).editor_edit;
            if !editor_edit.0.is_null() && IsWindow(Some(editor_edit)).as_bool() {
                let text = read_edit_text(editor_edit).replace("\r\n", "\n");
                dispatch(
                    state_ptr,
                    PaletteEvent::EditorSubmit {
                        text,
                        as_new: wparam.0 != 0,
                    },
                );
            }
            LRESULT(0)
        }
        WM_APP_SETTINGS => {
            clear_edit_silently(state_ptr);
            hide_palette_window(state_ptr, false);
            dispatch(state_ptr, PaletteEvent::OpenSettings);
            LRESULT(0)
        }
        WM_APP_SHOW => {
            show_window(state_ptr);
            LRESULT(0)
        }
        WM_APP_CLOSE => {
            if IsWindowVisible(hwnd).as_bool() {
                dismiss(state_ptr, true);
            }
            LRESULT(0)
        }
        WM_APP_TOGGLE_TRAY => {
            if IsWindowVisible(hwnd).as_bool() {
                dismiss(state_ptr, true);
            } else if (*state_ptr)
                .last_blur_dismiss
                .is_some_and(|at| at.elapsed() < TRAY_BLUR_DEBOUNCE)
            {
                (*state_ptr).last_blur_dismiss = None;
            } else {
                show_window(state_ptr);
            }
            LRESULT(0)
        }
        WM_APP_QUIT => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_APP_COMMAND => {
            dispatch_command(state_ptr, wparam.0 as u32);
            LRESULT(0)
        }
        WM_APP_RESET_POSITION => {
            reset_custom_position(state_ptr, hwnd);
            LRESULT(0)
        }
        WM_APP_REFRESH => {
            if IsWindowVisible(hwnd).as_bool() {
                dispatch_refresh(state_ptr);
            }
            LRESULT(0)
        }
        WM_APP_APPLY_THEME => {
            if lparam.0 != 0 {
                let new_theme = *Box::from_raw(lparam.0 as *mut Theme);
                apply_theme_live(state_ptr, new_theme);
                if IsWindowVisible(hwnd).as_bool() {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_APP_PREWARM => {
            if IsWindow(Some(hwnd)).as_bool() && (*state_ptr).renderer.is_none() {
                // Prime the D2D render target, GPU shaders, and DirectWrite glyph atlas once
                // while hidden so the very first reveal after `--autostart` is instant.
                paint_palette_now(state_ptr);
                let state = &mut *state_ptr;
                if let Some(renderer) = state.renderer.as_mut() {
                    renderer.prewarm_emoji_batch(&["😀"], &state.theme);
                }
            }
            LRESULT(0)
        }
        WM_APP_PREWARM_EMOJIS => {
            if lparam.0 != 0 {
                let glyphs = *Box::from_raw(lparam.0 as *mut Vec<String>);
                if !glyphs.is_empty() && IsWindow(Some(hwnd)).as_bool() {
                    let should_arm = {
                        let state = &mut *state_ptr;
                        state.prewarm_emojis.extend(glyphs);
                        !state.emoji_prewarm_timer_active
                    };
                    if should_arm
                        && SetTimer(
                            Some(hwnd),
                            EMOJI_PREWARM_TIMER_ID,
                            EMOJI_PREWARM_TIMER_MS,
                            None,
                        ) != 0
                    {
                        (*state_ptr).emoji_prewarm_timer_active = true;
                    }
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == LOADER_TIMER_ID {
                if IsWindowVisible(hwnd).as_bool() && (*state_ptr).model.loading {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                } else {
                    sync_loader_timer(state_ptr);
                }
            } else if wparam.0 == EMOJI_PREWARM_TIMER_ID && !IsWindowVisible(hwnd).as_bool() {
                let batch: Vec<String> = {
                    let state = &mut *state_ptr;
                    let mut chunk = Vec::with_capacity(EMOJI_PREWARM_CHUNK);
                    for _ in 0..EMOJI_PREWARM_CHUNK {
                        let Some(g) = state.prewarm_emojis.pop_front() else {
                            break;
                        };
                        chunk.push(g);
                    }
                    chunk
                };
                if !batch.is_empty() {
                    ensure_renderer(state_ptr);
                    let refs: Vec<&str> = batch.iter().map(String::as_str).collect();
                    let state = &mut *state_ptr;
                    if let Some(renderer) = state.renderer.as_mut() {
                        renderer.prewarm_emoji_batch(&refs, &state.theme);
                    }
                }
                if (*state_ptr).prewarm_emojis.is_empty() && (*state_ptr).emoji_prewarm_timer_active
                {
                    let _ = KillTimer(Some(hwnd), EMOJI_PREWARM_TIMER_ID);
                    (*state_ptr).emoji_prewarm_timer_active = false;
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if (*state_ptr).loader_timer_active {
                let _ = KillTimer(Some(hwnd), LOADER_TIMER_ID);
                (*state_ptr).loader_timer_active = false;
            }
            if (*state_ptr).emoji_prewarm_timer_active {
                let _ = KillTimer(Some(hwnd), EMOJI_PREWARM_TIMER_ID);
                (*state_ptr).emoji_prewarm_timer_active = false;
            }
            (*state_ptr).prewarm_emojis.clear();
            untag_exclude_foreground(hwnd);
            uninstall_outside_click_hook();
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

unsafe fn reset_custom_position(state_ptr: *mut State, hwnd: HWND) {
    let (metrics, target_h) = {
        let state = &mut *state_ptr;
        state.custom_origin = None;
        let m = state.theme.metrics;
        (m, state.model.layout(m).window_height)
    };
    place_window_rect(hwnd, metrics, target_h, None);
    dispatch(state_ptr, PaletteEvent::WindowMoved(None));
}

fn extract_selected_detail_text(state: &State) -> Option<String> {
    let (detail, (a, b)) = (
        state.model.detail.as_ref()?,
        state.detail_text.selected_range()?,
    );
    let slice = utf16_slice(detail_preview_text(detail), a, b);
    (!slice.is_empty()).then_some(slice)
}

fn active_selected_index(model: &Model) -> usize {
    model.grid.as_ref().map_or(model.selected, |g| g.selected)
}

fn inline_arg_pill_width(model: &Model) -> f32 {
    model.inline_arg.as_ref().map_or(0.0, |arg| {
        ((arg.command_name.chars().count() as f32 + 2.0) * 6.8 + 26.0).clamp(52.0, 218.0)
    })
}

unsafe fn edit_has_selection(hwnd: HWND) -> bool {
    let (mut sel_start, mut sel_end) = (0u32, 0u32);
    let _ = SendMessageW(
        hwnd,
        EM_GETSEL,
        Some(WPARAM(&mut sel_start as *mut u32 as usize)),
        Some(LPARAM(&mut sel_end as *mut u32 as isize)),
    );
    sel_start != sel_end
}

pub(crate) fn should_forward_grid_horizontal(
    in_grid: bool,
    ctrl_down: bool,
    shift_down: bool,
    alt_down: bool,
) -> bool {
    in_grid && !ctrl_down && !shift_down && !alt_down
}

unsafe extern "system" fn edit_procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    catch_wnd_proc(hwnd, message, wparam, lparam, || {
        edit_procedure_inner(hwnd, message, wparam, lparam)
    })
}

unsafe fn edit_procedure_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let parent = GetParent(hwnd).unwrap_or_default();
    let pointer = GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut State;

    let (edit_proc, in_grid, menu_open, in_editor, detail_has_selection) = if !pointer.is_null() {
        let st = &*pointer;
        (
            st.edit_proc,
            st.model.grid.is_some(),
            st.model.action_menu.is_some(),
            st.model.editor.is_some(),
            st.detail_text.selected_range().is_some(),
        )
    } else {
        (0, false, false, false, false)
    };

    if message == WM_SYSCHAR {
        return LRESULT(0);
    }

    if message == WM_CHAR {
        let ch = wparam.0 as u32;
        if menu_open {
            if ch == 0x08 || (ch >= 0x20 && ch != 0x7F) {
                let _ = SendMessageW(
                    parent,
                    WM_APP_MENU_CHAR,
                    Some(WPARAM(ch as usize)),
                    Some(LPARAM(0)),
                );
            }
            return LRESULT(0);
        }
        if ch == 0x03 && !in_editor && detail_has_selection && !edit_has_selection(hwnd) {
            return LRESULT(0);
        }
        let (ctrl_down, _, _) = key_modifiers();
        if (ch == 0x08 && ctrl_down)
            || matches!(
                ch,
                0x04 | 0x05 | 0x09 | 0x0A | 0x0B | 0x0D | 0x10 | 0x12 | 0x1B | 0x7F
            )
        {
            return LRESULT(0);
        }
    }

    if message == WM_KEYDOWN || message == WM_SYSKEYDOWN {
        let key = wparam.0 as u16;
        let (ctrl_down, alt_down, shift_down) = key_modifiers();

        if menu_open {
            let menu_fwd: Option<(u32, usize)> =
                if (ctrl_down && key == VK_K.0) || key == VK_ESCAPE.0 {
                    Some((WM_APP_ESCAPE, 0))
                } else if key == VK_RETURN.0 {
                    Some((WM_APP_RETURN, 0))
                } else if key == VK_UP.0 || (alt_down && (key == VK_K.0 || key == VK_P.0)) {
                    Some((WM_APP_UP, 0))
                } else if key == VK_DOWN.0 || (alt_down && (key == VK_J.0 || key == VK_N.0)) {
                    Some((WM_APP_DOWN, 0))
                } else if key == VK_BACK.0 {
                    Some((WM_APP_MENU_CHAR, 0x08))
                } else {
                    None
                };
            if let Some((custom, arg)) = menu_fwd {
                let _ = SendMessageW(parent, custom, Some(WPARAM(arg)), Some(LPARAM(0)));
                return LRESULT(0);
            }
            if !ctrl_down && !alt_down {
                return LRESULT(0);
            }
        }

        if ctrl_down
            && !alt_down
            && !shift_down
            && key == VK_C.0
            && !in_editor
            && detail_has_selection
            && !edit_has_selection(hwnd)
        {
            let _ = SendMessageW(
                parent,
                WM_APP_COPY_SELECTION,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
            return LRESULT(0);
        }

        let forwarded: Option<(u32, usize)> = if ctrl_down && !alt_down {
            if key == VK_OEM_COMMA.0 {
                Some((WM_APP_SETTINGS, 0))
            } else if key == VK_RETURN.0 {
                Some((WM_APP_CTRL_RETURN, 0))
            } else if !shift_down && (b'1' as u16..=b'9' as u16).contains(&key) {
                Some((WM_APP_QUICK_SELECT, (key - b'1' as u16) as usize))
            } else if key == VK_P.0 {
                Some((WM_APP_ACTION, ACTION_CTRL_P))
            } else if key == VK_K.0 {
                Some((WM_APP_ACTION, ACTION_CTRL_K))
            } else if key == VK_I.0 {
                Some((WM_APP_ACTION, ACTION_CTRL_I))
            } else if key == VK_H.0 {
                Some((WM_APP_ACTION, ACTION_CTRL_H))
            } else if key == VK_R.0 {
                Some((WM_APP_ACTION, ACTION_CTRL_R))
            } else if !shift_down && key == VK_E.0 {
                Some((WM_APP_ACTION, ACTION_CTRL_E))
            } else if key == VK_OEM_4.0 {
                Some((WM_APP_ACTION, ACTION_BACK))
            } else if (!shift_down && key == VK_D.0) || (shift_down && key == VK_BACK.0) {
                Some((WM_APP_ACTION, ACTION_CTRL_DELETE))
            } else if !shift_down && !in_grid && key == VK_DOWN.0 {
                Some((WM_APP_NEXT_SECTION, 0))
            } else if !shift_down && !in_grid && key == VK_UP.0 {
                Some((WM_APP_PREV_SECTION, 0))
            } else {
                None
            }
        } else if alt_down && !ctrl_down {
            if key == VK_RETURN.0 {
                Some((WM_APP_ALT_RETURN, 0))
            } else if key == VK_C.0 {
                Some((WM_APP_COPY_CHORD, 0))
            } else if key == VK_LEFT.0 {
                Some((WM_APP_ACTION, ACTION_BACK))
            } else if key == VK_J.0 || key == VK_N.0 {
                Some((WM_APP_DOWN, 0))
            } else if key == VK_K.0 || key == VK_P.0 {
                Some((WM_APP_UP, 0))
            } else if in_grid && (key == VK_H.0 || key == VK_B.0) {
                Some((WM_APP_LEFT, 0))
            } else if in_grid && (key == VK_L.0 || key == VK_F.0) {
                Some((WM_APP_RIGHT, 0))
            } else {
                None
            }
        } else if shift_down && key == VK_RETURN.0 {
            Some((WM_APP_SHIFT_RETURN, 0))
        } else if key == VK_TAB.0 {
            Some((
                WM_APP_ACTION,
                if shift_down {
                    ACTION_SHIFT_TAB
                } else {
                    ACTION_TAB
                },
            ))
        } else if should_forward_grid_horizontal(in_grid, ctrl_down, shift_down, alt_down)
            && key == VK_LEFT.0
        {
            Some((WM_APP_LEFT, 0))
        } else if should_forward_grid_horizontal(in_grid, ctrl_down, shift_down, alt_down)
            && key == VK_RIGHT.0
        {
            Some((WM_APP_RIGHT, 0))
        } else {
            match key {
                v if v == VK_UP.0 => Some((WM_APP_UP, 0)),
                v if v == VK_DOWN.0 => Some((WM_APP_DOWN, 0)),
                v if v == VK_ESCAPE.0 => Some((WM_APP_ESCAPE, 0)),
                v if v == VK_RETURN.0 => Some((WM_APP_RETURN, 0)),
                _ => None,
            }
        };

        if let Some((custom, arg)) = forwarded {
            let _ = SendMessageW(parent, custom, Some(WPARAM(arg)), Some(LPARAM(0)));
            return LRESULT(0);
        }
    }

    call_prev_wndproc(edit_proc, hwnd, message, wparam, lparam)
}

unsafe extern "system" fn editor_edit_procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    catch_wnd_proc(hwnd, message, wparam, lparam, || {
        editor_edit_procedure_inner(hwnd, message, wparam, lparam)
    })
}

unsafe fn editor_edit_procedure_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let parent = GetParent(hwnd).unwrap_or_default();
    let pointer = GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut State;
    let editor_proc = if !pointer.is_null() {
        (*pointer).editor_edit_proc
    } else {
        0
    };

    if message == WM_CHAR && matches!(wparam.0 as u32, 0x01 | 0x0A | 0x13 | 0x1B) {
        return LRESULT(0);
    }

    if message == WM_KEYDOWN {
        let key = wparam.0 as u16;
        let (ctrl_down, alt_down, shift_down) = key_modifiers();

        if ctrl_down && !alt_down && (key == VK_RETURN.0 || key == VK_S.0) {
            let _ = SendMessageW(
                parent,
                WM_APP_EDITOR_SUBMIT,
                Some(WPARAM(usize::from(shift_down))),
                Some(LPARAM(0)),
            );
            return LRESULT(0);
        }
        if ctrl_down && !alt_down && !shift_down && key == VK_A.0 {
            let _ = SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            return LRESULT(0);
        }
        if key == VK_ESCAPE.0 {
            let _ = SendMessageW(parent, WM_APP_ESCAPE, Some(WPARAM(0)), Some(LPARAM(0)));
            return LRESULT(0);
        }
    }

    call_prev_wndproc(editor_proc, hwnd, message, wparam, lparam)
}

unsafe fn handle_escape(state_ptr: *mut State) {
    let edit = (*state_ptr).edit;
    if GetWindowTextLengthW(edit) > 0 {
        clear_edit_silently(state_ptr);
        (*state_ptr).model.query = String::new();
        dispatch(state_ptr, PaletteEvent::QueryChanged(String::new()));
    } else {
        let hwnd = (*state_ptr).hwnd;
        dispatch(state_ptr, PaletteEvent::Escape);
        if IsWindow(Some(hwnd)).as_bool()
            && !IsWindowVisible(hwnd).as_bool()
            && (*state_ptr).custom_origin.take().is_some()
        {
            dispatch(state_ptr, PaletteEvent::WindowMoved(None));
        }
    }
}

unsafe fn set_edit_text_silently(state_ptr: *mut State, text: &str) {
    let edit = (*state_ptr).edit;
    (*state_ptr).suppress_en_change = true;
    set_edit_text(edit, text);
    let end = text.encode_utf16().count();
    let _ = SendMessageW(
        edit,
        EM_SETSEL,
        Some(WPARAM(end)),
        Some(LPARAM(end as isize)),
    );
    (*state_ptr).suppress_en_change = false;
}

unsafe fn clear_edit_silently(state_ptr: *mut State) {
    set_edit_text_silently(state_ptr, "");
}

unsafe fn capture_previous_foreground(state_ptr: *mut State) {
    let fg = GetForegroundWindow();
    if fg.0.is_null() || !IsWindow(Some(fg)).as_bool() {
        return;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(fg, Some(&mut pid));
    if pid != 0 && pid != GetCurrentProcessId() {
        (*state_ptr).previous_foreground = Some(fg);
    }
}

unsafe fn present_palette_window(state_ptr: *mut State, reset_caret: bool) {
    let (hwnd, edit, metrics, target_h, custom_origin) = {
        let state = &mut *state_ptr;
        state.last_blur_dismiss = None;
        state.last_shown_at = Some(Instant::now());
        let m = state.theme.metrics;
        (
            state.hwnd,
            state.edit,
            m,
            state.model.layout(m).window_height,
            state.custom_origin,
        )
    };

    place_window_rect(hwnd, metrics, target_h, custom_origin);
    let dpi = GetDpiForWindow(hwnd).max(96) as f32;
    let width_px = (metrics.width * (dpi / 96.0)).round() as i32;
    sync_edit_positions(state_ptr, hwnd, width_px);
    sync_editor_control(state_ptr, hwnd, metrics, true);
    ensure_renderer(state_ptr);
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    let _ = InvalidateRect(Some(hwnd), None, false);
    let _ = UpdateWindow(hwnd);
    let in_editor = (*state_ptr).model.editor.is_some();
    let active_focus_hwnd = if in_editor {
        (*state_ptr).editor_edit
    } else {
        edit
    };
    bring_to_foreground_and_focus(hwnd, active_focus_hwnd, reset_caret && !in_editor);
    install_outside_click_hook(hwnd);
    sync_loader_timer(state_ptr);
}

unsafe fn sync_loader_timer(state_ptr: *mut State) {
    let hwnd = (*state_ptr).hwnd;
    let want = !hwnd.0.is_null()
        && IsWindow(Some(hwnd)).as_bool()
        && IsWindowVisible(hwnd).as_bool()
        && (*state_ptr).model.loading;
    let active = (*state_ptr).loader_timer_active;
    if want && !active {
        if SetTimer(Some(hwnd), LOADER_TIMER_ID, LOADER_TIMER_MS, None) != 0 {
            (*state_ptr).loader_timer_active = true;
        }
    } else if !want && active {
        let _ = KillTimer(Some(hwnd), LOADER_TIMER_ID);
        (*state_ptr).loader_timer_active = false;
    }
}

unsafe fn dispatch_footer_keycap(state_ptr: *mut State, keycap: &str, selected: usize) {
    let ev = match keycap.trim().to_ascii_lowercase().as_str() {
        "↵" | "enter" => Some(PaletteEvent::Activated(selected)),
        "ctrl+k" => Some(PaletteEvent::Action(ActionKey::CtrlK, selected)),
        "esc" => Some(PaletteEvent::Escape),
        "tab" => Some(PaletteEvent::Action(ActionKey::Tab, selected)),
        "ctrl+i" => Some(PaletteEvent::Action(ActionKey::CtrlI, selected)),
        "ctrl+p" => Some(PaletteEvent::Action(ActionKey::CtrlP, selected)),
        "ctrl+e" => Some(PaletteEvent::Action(ActionKey::CtrlE, selected)),
        "ctrl+d" => Some(PaletteEvent::Action(ActionKey::CtrlDelete, selected)),
        "ctrl+r" => Some(PaletteEvent::Action(ActionKey::CtrlR, selected)),
        "ctrl+h" => Some(PaletteEvent::Action(ActionKey::CtrlH, selected)),
        "ctrl+↵" => Some(PaletteEvent::SecondaryActivated(selected)),
        "alt+↵" => Some(PaletteEvent::TertiaryActivated(selected)),
        _ => None,
    };
    if let Some(event) = ev {
        let _ = dispatch(state_ptr, event);
    }
}

unsafe fn hide_palette_window(state_ptr: *mut State, restore_previous: bool) {
    let hwnd = (*state_ptr).hwnd;
    if (*state_ptr).detail_text.dragging {
        (*state_ptr).detail_text.dragging = false;
        let _ = ReleaseCapture();
    }
    {
        let state = &mut *state_ptr;
        state.row_click.reset();
        state.tracking_mouse_leave = false;
        state.model.hovered = None;
        state.model.scrollbar_hovered = false;
        state.model.footer_hovered = None;
        if let Some(grid) = state.model.grid.as_mut() {
            grid.hovered = None;
        }
        if let Some(menu) = state.model.action_menu.as_mut() {
            menu.hovered = None;
        }
    }
    if (*state_ptr).loader_timer_active {
        let _ = KillTimer(Some(hwnd), LOADER_TIMER_ID);
        (*state_ptr).loader_timer_active = false;
    }
    uninstall_outside_click_hook();
    let prev = (*state_ptr).previous_foreground.take();
    (*state_ptr).hiding = true;
    if restore_previous && IsWindow(Some(hwnd)).as_bool() && GetForegroundWindow() == hwnd {
        restore_previous_foreground(hwnd, prev.map(|h| h.0 as isize));
    }

    if IsWindow(Some(hwnd)).as_bool() && IsWindowVisible(hwnd).as_bool() {
        if GetForegroundWindow() == hwnd {
            let _ = ShowWindow(hwnd, SW_HIDE);
        } else {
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
    }
    (*state_ptr).hiding = false;
    let _ = AllowSetForegroundWindow(ASFW_ANY);
    if let Some(renderer) = (*state_ptr).renderer.as_mut() {
        renderer.trim_for_hide();
    }
}

enum ReplyOutcome {
    Kept,
    Updated { reset_caret: bool },
    ClosedOrQuit,
}

unsafe fn apply_palette_reply(
    state_ptr: *mut State,
    reply: PaletteReply,
    restore_on_close: bool,
    layout_now: bool,
) -> ReplyOutcome {
    let (hwnd, edit) = ((*state_ptr).hwnd, (*state_ptr).edit);
    match reply {
        PaletteReply::Keep => ReplyOutcome::Kept,
        PaletteReply::Update(model) => {
            apply_model_update(state_ptr, hwnd, edit, model, layout_now);
            ReplyOutcome::Updated { reset_caret: true }
        }
        PaletteReply::UpdateWithEdit(text, model) => {
            (*state_ptr).row_click.reset();
            set_edit_text_silently(state_ptr, &text);
            apply_model_update(state_ptr, hwnd, edit, model, layout_now);
            ReplyOutcome::Updated { reset_caret: false }
        }
        PaletteReply::Navigate(model) => {
            (*state_ptr).row_click.reset();
            clear_edit_silently(state_ptr);
            apply_model_update(state_ptr, hwnd, edit, model, layout_now);
            ReplyOutcome::Updated { reset_caret: true }
        }
        PaletteReply::UpdateTheme(new_theme, model) => {
            apply_theme_live(state_ptr, *new_theme);
            apply_model_update(state_ptr, hwnd, edit, model, layout_now);
            ReplyOutcome::Updated { reset_caret: true }
        }
        PaletteReply::Close => {
            hide_palette_window(state_ptr, restore_on_close);
            ReplyOutcome::ClosedOrQuit
        }
        PaletteReply::CloseNoRestore => {
            hide_palette_window(state_ptr, false);
            ReplyOutcome::ClosedOrQuit
        }
        PaletteReply::CloseWithHud(message) => {
            let dark = (*state_ptr).theme.appearance == Appearance::Dark;
            hide_palette_window(state_ptr, restore_on_close);
            crate::hud::show_hud(message, dark);
            ReplyOutcome::ClosedOrQuit
        }
        PaletteReply::Quit => {
            uninstall_outside_click_hook();
            (*state_ptr).previous_foreground = None;
            let _ = DestroyWindow(hwnd);
            ReplyOutcome::ClosedOrQuit
        }
    }
}

unsafe fn show_window(state_ptr: *mut State) {
    let hwnd = (*state_ptr).hwnd;
    let was_visible = IsWindowVisible(hwnd).as_bool();
    if !was_visible {
        capture_previous_foreground(state_ptr);
    }
    clear_edit_silently(state_ptr);
    {
        let state = &mut *state_ptr;
        state.model.query = String::new();
        state.model.scroll_offset = 0.0;
    }

    let reply = invoke_handler(state_ptr, PaletteEvent::Shown);
    let reset_caret = match apply_palette_reply(state_ptr, reply, was_visible, was_visible) {
        ReplyOutcome::Kept => true,
        ReplyOutcome::Updated { reset_caret } => reset_caret,
        ReplyOutcome::ClosedOrQuit => return,
    };
    present_palette_window(state_ptr, reset_caret);
}

unsafe fn dispatch_command(state_ptr: *mut State, code: u32) {
    let hwnd = (*state_ptr).hwnd;
    let was_visible = IsWindowVisible(hwnd).as_bool();
    if !was_visible {
        capture_previous_foreground(state_ptr);
    }

    let reply = invoke_handler(state_ptr, PaletteEvent::Command(code));
    let reset_caret = match apply_palette_reply(state_ptr, reply, was_visible, was_visible) {
        ReplyOutcome::Kept => {
            if !was_visible {
                (*state_ptr).previous_foreground = None;
            }
            return;
        }
        ReplyOutcome::Updated { reset_caret } => reset_caret,
        ReplyOutcome::ClosedOrQuit => return,
    };

    if !was_visible {
        present_palette_window(state_ptr, reset_caret);
    } else {
        let metrics = (*state_ptr).theme.metrics;
        sync_editor_control(state_ptr, hwnd, metrics, false);
        (*state_ptr).last_shown_at = Some(Instant::now());
        let in_editor = (*state_ptr).model.editor.is_some();
        let active_focus_hwnd = if in_editor {
            (*state_ptr).editor_edit
        } else {
            (*state_ptr).edit
        };
        bring_to_foreground_and_focus(hwnd, active_focus_hwnd, reset_caret && !in_editor);
    }
}

unsafe fn invoke_handler(state_ptr: *mut State, event: PaletteEvent) -> PaletteReply {
    let handler = {
        let state = &mut *state_ptr;
        let placeholder: Handler = Box::new(crate::event::ignore);
        std::mem::replace(&mut state.handler, placeholder)
    };
    let reply = handler(event);
    (*state_ptr).handler = handler;
    reply
}

unsafe fn apply_theme_live(state_ptr: *mut State, new_theme: Theme) {
    let (hwnd, edit, editor_edit) = (
        (*state_ptr).hwnd,
        (*state_ptr).edit,
        (*state_ptr).editor_edit,
    );
    let _ = (*state_ptr)
        .field_brush
        .replace(OwnedBrush::solid(new_theme.field));
    (*state_ptr).theme = new_theme;
    apply_dwm_chrome(hwnd, &new_theme);
    apply_edit_explorer_theme(editor_edit, new_theme.appearance);
    let _ = InvalidateRect(Some(edit), None, true);
    if !editor_edit.0.is_null() {
        let _ = InvalidateRect(Some(editor_edit), None, true);
    }
}

unsafe fn ensure_renderer(state_ptr: *mut State) {
    let hwnd = (*state_ptr).hwnd;
    let dpi = GetDpiForWindow(hwnd).max(96) as f32;
    let mut client = RECT::default();
    let client_size = GetClientRect(hwnd, &mut client).ok().map(|()| {
        (
            (client.right - client.left).max(1) as u32,
            (client.bottom - client.top).max(1) as u32,
        )
    });
    if let Some(renderer) = (*state_ptr).renderer.as_mut() {
        renderer.set_dpi(dpi);
        if let Some((w, h)) = client_size {
            let _ = renderer.resize(w, h);
        }
        return;
    }
    if let Ok(mut renderer) = Renderer::new(hwnd, dpi) {
        if let Some((w, h)) = client_size {
            let _ = renderer.resize(w, h);
        }
        (*state_ptr).renderer = Some(renderer);
    }
}

unsafe fn paint_palette_now(state_ptr: *mut State) {
    ensure_renderer(state_ptr);
    let hwnd = (*state_ptr).hwnd;
    let (ok, release_capture) = {
        let state = &mut *state_ptr;
        let was_dragging = state.detail_text.dragging;
        let ok = state
            .renderer
            .as_mut()
            .is_none_or(|r| r.draw(&state.model, &state.theme, &mut state.detail_text));
        (ok, was_dragging && !state.detail_text.dragging)
    };
    if !ok {
        (*state_ptr).renderer = None;
        ensure_renderer(state_ptr);
        let state = &mut *state_ptr;
        if let Some(fresh) = state.renderer.as_mut() {
            let _ = fresh.draw(&state.model, &state.theme, &mut state.detail_text);
        }
    }
    if release_capture {
        let _ = ReleaseCapture();
        let _ = hwnd;
    }
}

unsafe fn dispatch(state_ptr: *mut State, event: PaletteEvent) -> bool {
    let reply = invoke_handler(state_ptr, event);
    !matches!(
        apply_palette_reply(state_ptr, reply, true, true),
        ReplyOutcome::Kept
    )
}

unsafe fn cancel_detail_drag_if_needed(state_ptr: *mut State) {
    let release_capture = {
        let state = &mut *state_ptr;
        let detail_invalidated = state.model.action_menu.is_some()
            || state.model.editor.is_some()
            || state.model.grid.is_some()
            || state.model.detail.as_ref().is_none_or(|d| {
                detail_text_fingerprint(detail_preview_text(d)) != state.detail_text.last_body_hash
            });
        if detail_invalidated {
            state.detail_text.selection = None;
            let was_dragging = state.detail_text.dragging;
            state.detail_text.dragging = false;
            was_dragging
        } else {
            false
        }
    };
    if release_capture {
        let _ = ReleaseCapture();
    }
}

unsafe fn dispatch_refresh(state_ptr: *mut State) {
    let reply = invoke_handler(state_ptr, PaletteEvent::Refresh);
    let hwnd = (*state_ptr).hwnd;
    if let PaletteReply::Update(mut model) = reply {
        let (metrics, target_h) = {
            let state = &mut *state_ptr;
            let same_list = model.query == state.model.query
                && model.rows.len() == state.model.rows.len()
                && model.click_selects_only == state.model.click_selects_only;
            if !same_list {
                state.row_click.reset();
            }
            let metrics = state.theme.metrics;
            let max_idx = model.rows.len().saturating_sub(1);
            model.selected = state.model.selected.min(max_idx);
            model.hovered = state.model.hovered.filter(|&i| i < model.rows.len());
            model.scrollbar_hovered = state.model.scrollbar_hovered;
            model.footer_hovered = state
                .model
                .footer_hovered
                .filter(|&i| i < model.footer_hints.len());
            model.scroll_offset = state.model.scroll_offset;
            model.ensure_selected_visible(metrics);
            let target_h = model.layout(metrics).window_height;
            state.model = model;
            (metrics, target_h)
        };
        cancel_detail_drag_if_needed(state_ptr);
        sync_editor_control(state_ptr, hwnd, metrics, false);
        let resized = resize_window_rect(hwnd, metrics, target_h);
        let _ = InvalidateRect(Some(hwnd), None, false);
        if resized && IsWindowVisible(hwnd).as_bool() {
            let _ = UpdateWindow(hwnd);
        }
    }
}

unsafe fn apply_model_update(
    state_ptr: *mut State,
    hwnd: HWND,
    edit: HWND,
    mut model: Model,
    layout_now: bool,
) {
    let (metrics, placeholder_changed, placeholder, target_h) = {
        let state = &mut *state_ptr;
        let metrics = state.theme.metrics;
        let same_list = model.query == state.model.query
            && model.rows.len() == state.model.rows.len()
            && model.click_selects_only == state.model.click_selects_only;
        if !same_list {
            state.row_click.reset();
        }
        if model.scroll_offset == 0.0
            && model.query == state.model.query
            && model.rows.len() == state.model.rows.len()
        {
            model.scroll_offset = state.model.scroll_offset;
        }
        model.ensure_selected_visible(metrics);
        let placeholder = if model.placeholder.is_empty() {
            DEFAULT_PLACEHOLDER.to_string()
        } else {
            model.placeholder.clone()
        };
        let placeholder_changed = state.last_placeholder != placeholder;
        if placeholder_changed {
            state.last_placeholder = placeholder.clone();
        }
        let target_h = model.layout(metrics).window_height;
        state.model = model;
        (metrics, placeholder_changed, placeholder, target_h)
    };
    cancel_detail_drag_if_needed(state_ptr);
    if placeholder_changed {
        set_cue_banner(edit, &placeholder);
    }
    if !layout_now {
        return;
    }
    let dpi = GetDpiForWindow(hwnd).max(96) as f32;
    let width_px = (metrics.width * (dpi / 96.0)).round() as i32;
    sync_edit_positions(state_ptr, hwnd, width_px);
    sync_editor_control(state_ptr, hwnd, metrics, false);
    sync_loader_timer(state_ptr);
    let resized = resize_window_rect(hwnd, metrics, target_h);
    let _ = InvalidateRect(Some(hwnd), None, false);
    if resized && IsWindowVisible(hwnd).as_bool() {
        let _ = UpdateWindow(hwnd);
    }
}

unsafe fn sync_editor_control(
    state_ptr: *mut State,
    hwnd: HWND,
    metrics: Metrics,
    reposition_only_if_active: bool,
) {
    let (edit, editor_edit, layout, editor_spec, was_active, seed_changed, want_masked, was_masked) = {
        let state = &*state_ptr;
        let layout = state.model.layout(metrics);
        let spec = state
            .model
            .editor
            .as_ref()
            .map(|ed| (ed.title.clone(), ed.text.clone()));
        let seed_changed = spec.is_some() && state.editor_seed != spec;
        (
            state.edit,
            state.editor_edit,
            layout,
            spec,
            state.editor_active,
            seed_changed,
            state.model.masked_input,
            state.edit_masked,
        )
    };

    if want_masked != was_masked {
        (*state_ptr).edit_masked = want_masked;
        let mask_char = if want_masked { '•' as usize } else { 0usize };
        let _ = SendMessageW(
            edit,
            EM_SETPASSWORDCHAR,
            Some(WPARAM(mask_char)),
            Some(LPARAM(0)),
        );
        let _ = InvalidateRect(Some(edit), None, true);
    }

    if let Some((title, text)) = editor_spec {
        let dpi = GetDpiForWindow(hwnd).max(96) as f32;
        let width_px = (metrics.width * (dpi / 96.0)).round() as i32;
        place_editor_rect(
            state_ptr,
            hwnd,
            editor_edit,
            metrics,
            width_px,
            layout.list_top,
            layout.list_bottom,
        );
        if !edit.0.is_null() && IsWindow(Some(edit)).as_bool() {
            let _ = ShowWindow(edit, SW_HIDE);
        }
        if !editor_edit.0.is_null() && IsWindow(Some(editor_edit)).as_bool() {
            if !was_active || seed_changed {
                let crlf = normalize_to_crlf(&text);
                let wide = to_wide_null(&crlf);
                let _ = SendMessageW(
                    editor_edit,
                    WM_SETTEXT,
                    Some(WPARAM(0)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
                let end = wide.len().saturating_sub(1);
                let _ = SendMessageW(
                    editor_edit,
                    EM_SETSEL,
                    Some(WPARAM(end)),
                    Some(LPARAM(end as isize)),
                );
                (*state_ptr).editor_seed = Some((title, text));
            }
            let _ = ShowWindow(editor_edit, SW_SHOW);
            if !reposition_only_if_active && (!was_active || seed_changed) {
                let _ = SetFocus(Some(editor_edit));
            }
        }
        (*state_ptr).editor_active = true;
    } else if was_active {
        (*state_ptr).editor_active = false;
        (*state_ptr).editor_seed = None;
        if !editor_edit.0.is_null() && IsWindow(Some(editor_edit)).as_bool() {
            let _ = ShowWindow(editor_edit, SW_HIDE);
        }
        if !edit.0.is_null() && IsWindow(Some(edit)).as_bool() {
            let _ = ShowWindow(edit, SW_SHOW);
            if !reposition_only_if_active {
                let _ = SetFocus(Some(edit));
            }
        }
    }
}

unsafe fn dismiss(state_ptr: *mut State, restore_previous: bool) {
    uninstall_outside_click_hook();
    dispatch(state_ptr, PaletteEvent::Dismissed);
    hide_palette_window(state_ptr, restore_previous);
}

fn normalize_to_crlf(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut prev_cr = false;
    for ch in text.chars() {
        if ch == '\n' {
            if !prev_cr {
                out.push('\r');
            }
            out.push('\n');
            prev_cr = false;
        } else {
            out.push(ch);
            prev_cr = ch == '\r';
        }
    }
    out
}

fn place_window_rect(
    hwnd: HWND,
    metrics: Metrics,
    window_height_dip: f32,
    custom_origin: Option<(i32, i32)>,
) {
    let sys_dpi = unsafe { GetDpiForSystem().max(96) };
    let (monitor, use_custom) = if let Some((cx, cy)) = custom_origin {
        let probe = RECT {
            left: cx,
            top: cy,
            right: cx + 120,
            bottom: cy + 60,
        };
        let mon = unsafe { MonitorFromRect(&probe, MONITOR_DEFAULTTONULL) };
        if !mon.0.is_null() {
            (mon, Some((cx, cy)))
        } else {
            let mut cursor = POINT::default();
            let _ = unsafe { GetCursorPos(&mut cursor) };
            (
                unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) },
                None,
            )
        }
    } else {
        let mut cursor = POINT::default();
        let _ = unsafe { GetCursorPos(&mut cursor) };
        (
            unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) },
            None,
        )
    };

    let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
    let monitor_dpi = unsafe {
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
            && dpi_x >= 96
        {
            dpi_x
        } else {
            sys_dpi
        }
    };
    let scale = monitor_dpi as f32 / 96.0;
    let width = (metrics.width * scale).round() as i32;
    let height = (window_height_dip * scale).round() as i32;
    let anchor_height = (metrics.height * scale).round() as i32;

    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let _ = unsafe { GetMonitorInfoW(monitor, &mut info) };
    let work = info.rcWork;
    let max_x = (work.right - width).max(work.left);
    let max_y = (work.bottom - height).max(work.top);

    let (x, y) = if let Some((cx, cy)) = use_custom {
        (cx.clamp(work.left, max_x), cy.clamp(work.top, max_y))
    } else {
        let centered_x = work.left + (work.right - work.left - width) / 2;
        let centered_y = work.top + (work.bottom - work.top - anchor_height) / 2;
        (
            centered_x.clamp(work.left, max_x),
            centered_y.clamp(work.top, max_y),
        )
    };

    unsafe {
        let mut current = RECT::default();
        if GetWindowRect(hwnd, &mut current).is_ok()
            && current.left == x
            && current.top == y
            && (current.right - current.left) == width
            && (current.bottom - current.top) == height
            && IsWindowVisible(hwnd).as_bool()
        {
            return;
        }
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE,
        );
    }
}

fn resize_window_rect(hwnd: HWND, metrics: Metrics, window_height_dip: f32) -> bool {
    let dpi = unsafe { GetDpiForWindow(hwnd).max(96) } as f32;
    resize_window_rect_for_dpi(hwnd, metrics, window_height_dip, dpi)
}

fn resize_window_rect_for_dpi(
    hwnd: HWND,
    metrics: Metrics,
    window_height_dip: f32,
    dpi: f32,
) -> bool {
    let scale = dpi.max(96.0) / 96.0;
    let width = (metrics.width * scale).round() as i32;
    let height = (window_height_dip * scale).round() as i32;
    unsafe {
        let mut current = RECT::default();
        if GetWindowRect(hwnd, &mut current).is_ok()
            && (current.right - current.left) == width
            && (current.bottom - current.top) == height
        {
            return false;
        }
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            width,
            height,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        true
    }
}

unsafe fn sync_edit_positions(state_ptr: *mut State, hwnd: HWND, window_width_px: i32) {
    let (edit, editor_edit, metrics, has_badge, inline_pill_w, list_top, list_bottom) = {
        let state = &*state_ptr;
        let m = state.theme.metrics;
        let layout = state.model.layout(m);
        (
            state.edit,
            state.editor_edit,
            m,
            state.model.header_badge.is_some(),
            inline_arg_pill_width(&state.model),
            layout.list_top,
            layout.list_bottom,
        )
    };
    place_field_rect(
        state_ptr,
        hwnd,
        edit,
        metrics,
        window_width_px,
        has_badge,
        inline_pill_w,
    );
    place_editor_rect(
        state_ptr,
        hwnd,
        editor_edit,
        metrics,
        window_width_px,
        list_top,
        list_bottom,
    );
}

unsafe fn place_field_rect(
    state_ptr: *mut State,
    hwnd: HWND,
    edit: HWND,
    metrics: Metrics,
    window_width_px: i32,
    has_badge: bool,
    inline_pill_w: f32,
) {
    if edit.0.is_null() {
        return;
    }
    let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
    let left_dip = metrics.field_inset
        + if inline_pill_w > 0.0 {
            inline_pill_w + 10.0
        } else {
            0.0
        };
    let left = (left_dip * scale).round() as i32;
    let right_reserve = if has_badge { 132.0 } else { 18.0 };
    let width = (window_width_px - left - (right_reserve * scale).round() as i32).max(60);
    let edit_h_dip = 28.0_f32;
    let top = (((metrics.field_height - edit_h_dip) / 2.0).max(4.0) * scale).round() as i32;
    let height = (edit_h_dip * scale).round() as i32;
    let rect = (left, top, width, height);
    if (*state_ptr).last_edit_rect == Some(rect) {
        return;
    }
    (*state_ptr).last_edit_rect = Some(rect);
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

unsafe fn place_editor_rect(
    state_ptr: *mut State,
    hwnd: HWND,
    editor_edit: HWND,
    metrics: Metrics,
    window_width_px: i32,
    list_top: f32,
    list_bottom: f32,
) {
    if editor_edit.0.is_null() {
        return;
    }
    let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
    let side_pad = ((metrics.padding + 12.0) * scale).round() as i32;
    let width = (window_width_px - side_pad * 2).max(60);
    let top = ((list_top + 12.0) * scale).round() as i32;
    let bottom = ((list_bottom - 12.0) * scale).round() as i32;
    let height = (bottom - top).max(40);
    let rect = (side_pad, top, width, height);
    if (*state_ptr).last_editor_rect == Some(rect) {
        return;
    }
    (*state_ptr).last_editor_rect = Some(rect);
    let _ = SetWindowPos(
        editor_edit,
        None,
        side_pad,
        top,
        width,
        height,
        SWP_NOZORDER | SWP_NOACTIVATE,
    );
}

unsafe fn init_common_controls() {
    let controls = INITCOMMONCONTROLSEX {
        dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_STANDARD_CLASSES,
    };
    let _ = InitCommonControlsEx(&controls);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Color;

    #[test]
    fn colorref_packs_rgb_into_windows_bbggrr_order() {
        let color = Color::rgb(0x12, 0x34, 0x56);
        assert_eq!(colorref(color).0, 0x0056_3412);
    }

    #[test]
    fn normalize_to_crlf_converts_lf_without_doubling_existing_crlf() {
        assert_eq!(normalize_to_crlf(""), "");
        assert_eq!(normalize_to_crlf("hello"), "hello");
        assert_eq!(normalize_to_crlf("a\nb\nc"), "a\r\nb\r\nc");
        assert_eq!(normalize_to_crlf("a\r\nb\r\nc"), "a\r\nb\r\nc");
        assert_eq!(normalize_to_crlf("a\r\nb\nc\n"), "a\r\nb\r\nc\r\n");
        assert_eq!(normalize_to_crlf("\n\n"), "\r\n\r\n");
    }

    #[test]
    fn grid_horizontal_arrows_navigate_even_when_searching_unless_modified() {
        assert!(should_forward_grid_horizontal(true, false, false, false));
        assert!(!should_forward_grid_horizontal(false, false, false, false));
        assert!(!should_forward_grid_horizontal(true, false, true, false));
        assert!(!should_forward_grid_horizontal(true, true, false, false));
        assert!(!should_forward_grid_horizontal(true, false, false, true));
    }

    #[test]
    fn click_selects_only_previews_on_single_click_and_activates_on_double_click() {
        let mut tracker = RowClickTracker::default();

        // Single click selects & previews only.
        tracker.on_lbutton_down();
        assert_eq!(
            tracker.on_lbutton_up(true, Some(2)),
            Some(RowClickAction::SelectOnly(2))
        );

        // Two slow single clicks (WM_LBUTTONDOWN, not WM_LBUTTONDBLCLK) never activate.
        tracker.on_lbutton_down();
        assert_eq!(
            tracker.on_lbutton_up(true, Some(2)),
            Some(RowClickAction::SelectOnly(2))
        );

        // Double click on the same row activates on the second WM_LBUTTONUP.
        tracker.on_lbutton_dblclk(true, Some(2));
        assert_eq!(
            tracker.on_lbutton_up(true, Some(2)),
            Some(RowClickAction::Activate(2))
        );

        // Subsequent single click after activation only selects again.
        tracker.on_lbutton_down();
        assert_eq!(
            tracker.on_lbutton_up(true, Some(2)),
            Some(RowClickAction::SelectOnly(2))
        );
    }

    #[test]
    fn double_click_guards_against_row_shift_drag_off_and_non_preview_screens() {
        let mut tracker = RowClickTracker::default();

        // Click row 1, then list shifts so dblclk lands on row 2 -> must NOT activate row 2.
        tracker.on_lbutton_down();
        assert_eq!(
            tracker.on_lbutton_up(true, Some(1)),
            Some(RowClickAction::SelectOnly(1))
        );
        tracker.on_lbutton_dblclk(true, Some(2));
        assert_eq!(
            tracker.on_lbutton_up(true, Some(2)),
            Some(RowClickAction::SelectOnly(2))
        );

        // Double-click armed on row 2, user drags off to row 3 before release -> select row 3 only.
        tracker.on_lbutton_dblclk(true, Some(2));
        assert_eq!(
            tracker.on_lbutton_up(true, Some(3)),
            Some(RowClickAction::SelectOnly(3))
        );

        // Double-click armed on row 3, reset (e.g. scroll/nav/hide) -> next click selects only.
        tracker.on_lbutton_dblclk(true, Some(3));
        tracker.reset();
        assert_eq!(
            tracker.on_lbutton_up(true, Some(3)),
            Some(RowClickAction::SelectOnly(3))
        );

        // Non-click_selects_only screens (root launcher) still activate on single click.
        tracker.on_lbutton_down();
        assert_eq!(
            tracker.on_lbutton_up(false, Some(0)),
            Some(RowClickAction::Activate(0))
        );
        assert_eq!(tracker.on_lbutton_up(true, None), None);
    }
}
