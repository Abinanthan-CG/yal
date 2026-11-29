//! Native Win32 + Direct2D + DirectWrite 5-step onboarding wizard window (`YalOnboardingWizard`).
//!
//! Runs on the exact same Win32 UI thread and `GetMessageW` message loop as `Palette`
//! with zero WebView2, zero worker threads, and zero duplicated Launch Ring vector geometry.

use std::cell::Cell;
use std::ffi::c_void;
use std::rc::Rc;
use std::time::Instant;

use windows::core::{w, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Direct2D::{
    Common::{
        D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_RECT_F,
        D2D_SIZE_U,
    },
    D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1LinearGradientBrush,
    ID2D1PathGeometry, ID2D1RadialGradientBrush, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_CAP_STYLE_ROUND, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_GAMMA_2_2,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_LINE_JOIN_ROUND, D2D1_PRESENT_OPTIONS_NONE, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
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
    GetClientRect, GetCursorPos, GetWindowLongPtrW, IsWindow, IsWindowVisible, KillTimer,
    LoadCursorW, RegisterClassExW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, ASFW_ANY, CREATESTRUCTW, GWLP_USERDATA, HTCAPTION, HTCLIENT, HWND_TOPMOST,
    IDC_ARROW, SWP_NOACTIVATE, SWP_NOZORDER, SW_SHOW, WM_CLOSE, WM_CREATE, WM_DESTROY,
    WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NCCREATE, WM_NCHITTEST, WM_PAINT, WM_SIZE, WM_SYSCHAR, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSEXW,
    WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows_numerics::{Matrix3x2, Vector2};

use crate::paint::{
    build_launch_ring_geometry_scaled, dwrite_format, dwrite_format_wrapped, measure_height,
    measure_width, shortcut_keycap_tokens, to_d2d, FONT_FAMILY,
};
use crate::theme::{Appearance, Color, Theme};
use crate::window::{apply_dwm_chrome, set_dpi_aware};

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

/// Deterministic particle count spawned on Step 5 full-canvas confetti celebration.
pub const CONFETTI_PARTICLE_COUNT: usize = 140;
/// Full animated confetti celebration duration in seconds.
pub const CONFETTI_DURATION_SECS: f32 = 1.35;
/// Reduced-motion static celebration duration in seconds (`animations_enabled == false`).
pub const REDUCED_MOTION_DURATION_SECS: f32 = 0.60;
/// Maximum physics step delta-time in seconds.
pub const CONFETTI_MAX_DT_SECS: f32 = 0.05;

// ============================================================================
// Frozen Public Contract
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingStep {
    Welcome = 0,
    Hotkey = 1,
    Appearance = 2,
    Tour = 3,
    Ready = 4,
}

impl OnboardingStep {
    pub const ALL: [Self; 5] = [
        Self::Welcome,
        Self::Hotkey,
        Self::Appearance,
        Self::Tour,
        Self::Ready,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn number(self) -> usize {
        (self as usize) + 1
    }

    pub const fn next(self) -> Option<Self> {
        match self {
            Self::Welcome => Some(Self::Hotkey),
            Self::Hotkey => Some(Self::Appearance),
            Self::Appearance => Some(Self::Tour),
            Self::Tour => Some(Self::Ready),
            Self::Ready => None,
        }
    }

    pub const fn prev(self) -> Option<Self> {
        match self {
            Self::Welcome => None,
            Self::Hotkey => Some(Self::Welcome),
            Self::Appearance => Some(Self::Hotkey),
            Self::Tour => Some(Self::Appearance),
            Self::Ready => Some(Self::Tour),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingAppearance {
    System,
    Dark,
    Light,
}

impl OnboardingAppearance {
    pub const ALL: [Self; 3] = [Self::System, Self::Dark, Self::Light];

    pub const fn next(self) -> Self {
        match self {
            Self::System => Self::Dark,
            Self::Dark => Self::Light,
            Self::Light => Self::System,
        }
    }

    pub const fn prev(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Dark => Self::System,
            Self::Light => Self::Dark,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingWindowMode {
    Compact,
    Expanded,
}

impl OnboardingWindowMode {
    pub const fn toggle(self) -> Self {
        match self {
            Self::Compact => Self::Expanded,
            Self::Expanded => Self::Compact,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TourFeatureItem {
    pub title: String,
    pub subtitle: String,
    pub shortcut: String,
    pub accent: Color,
    pub glyph: String,
}

#[derive(Debug, Clone)]
pub struct OnboardingConfig {
    pub hotkey_label: String,
    pub appearance: OnboardingAppearance,
    pub window_mode: OnboardingWindowMode,
    pub launch_at_login: bool,
    pub portable_mode: bool,
    pub animations_enabled: bool,
    pub hotkey_service_available: bool,
    pub tour_items: Vec<TourFeatureItem>,
    pub is_replay: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnboardingOutcome {
    Completed {
        hotkey_label: String,
        hotkey_changed: bool,
        appearance: OnboardingAppearance,
        appearance_changed: bool,
        window_mode: OnboardingWindowMode,
        window_mode_changed: bool,
        launch_at_login: bool,
        autostart_changed: bool,
    },
    Skipped,
}

#[derive(Debug, Clone)]
pub enum OnboardingEvent {
    StartHotkeyCapture,
    CancelHotkeyCapture,
    ResetHotkey,
    HotkeyUpdated(String),
    PreviewAppearance(OnboardingAppearance),
    StepChanged(OnboardingStep),
    Finished(OnboardingOutcome),
}

#[derive(Debug, Clone, Default)]
pub enum OnboardingReply {
    #[default]
    None,
    ApplyTheme(Box<Theme>),
    CaptureUnavailable(String),
}

pub type OnboardingCallback = Box<dyn Fn(OnboardingEvent) -> OnboardingReply>;

// ============================================================================
// Pure Layout Geometry & Hit-Test Targets (700.0 × 520.0 DIPs)
// ============================================================================

/// Axis-aligned rectangle in device-independent pixels (DIPs).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DipRect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl DipRect {
    pub const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn width(self) -> f32 {
        (self.right - self.left).max(0.0)
    }

    pub fn height(self) -> f32 {
        (self.bottom - self.top).max(0.0)
    }

    pub fn center_x(self) -> f32 {
        (self.left + self.right) * 0.5
    }

    pub fn center_y(self) -> f32 {
        (self.top + self.bottom) * 0.5
    }

    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }

    pub fn intersects(self, other: Self) -> bool {
        self.left < other.right
            && self.right > other.left
            && self.top < other.bottom
            && self.bottom > other.top
    }

    pub fn expand(self, delta: f32) -> Self {
        Self {
            left: self.left - delta,
            top: self.top - delta,
            right: self.right + delta,
            bottom: self.bottom + delta,
        }
    }

    pub fn to_d2d(self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.left,
            top: self.top,
            right: self.right,
            bottom: self.bottom,
        }
    }

    pub fn to_rounded(self, radius: f32) -> D2D1_ROUNDED_RECT {
        D2D1_ROUNDED_RECT {
            rect: self.to_d2d(),
            radiusX: radius,
            radiusY: radius,
        }
    }
}

/// Floating bottom glass navigation dock (`44 DIP` tall, inset `8 DIP` from window edges).
pub const DOCK_RECT: DipRect = DipRect::new(8.0, 588.0, 1032.0, 632.0);
/// Left segmented step progress strip inside the floating dock.
pub const STEP_PILL_RECT: DipRect = DipRect::new(20.0, 598.0, 210.0, 622.0);
/// Subtle ghost Skip action centered inside the floating dock.
pub const SKIP_BTN_RECT: DipRect = DipRect::new(474.0, 594.0, 566.0, 626.0);
/// Ghost Back button on the right cluster of the floating dock.
pub const BACK_BTN_RECT: DipRect = DipRect::new(792.0, 594.0, 878.0, 626.0);
/// Tactile primary CTA button anchored right inside the floating dock.
pub const PRIMARY_BTN_RECT: DipRect = DipRect::new(890.0, 594.0, 1022.0, 626.0);

/// Compact glass control pill under Step 2's floating monumental hardware keys.
pub const RECORDER_BOX_RECT: DipRect = DipRect::new(260.0, 444.0, 780.0, 504.0);
pub const HOTKEY_BANNER_RECT: DipRect = DipRect::new(260.0, 514.0, 780.0, 544.0);
pub const RESET_HOTKEY_RECT: DipRect = DipRect::new(445.0, 548.0, 595.0, 574.0);

/// Step 3 Right 60% Studio Panel — top row: 3 tall desktop-preview Appearance cards.
pub const APPEARANCE_CARD_RECTS: [DipRect; 3] = [
    DipRect::new(424.0, 52.0, 608.0, 268.0),
    DipRect::new(622.0, 52.0, 806.0, 268.0),
    DipRect::new(820.0, 52.0, 1004.0, 268.0),
];

/// Step 3 Right 60% Studio Panel — bottom row: 2 wide Window Mode showcase cards.
pub const WINDOW_MODE_CARD_RECTS: [DipRect; 2] = [
    DipRect::new(424.0, 286.0, 706.0, 546.0),
    DipRect::new(722.0, 286.0, 1004.0, 546.0),
];

/// Step 4 Right 60% Studio Panel — 2-column × 3-row Bento Feature Showcase Grid with live vignettes.
pub const TOUR_GRID_RECTS: [DipRect; 6] = [
    DipRect::new(420.0, 32.0, 706.0, 198.0),
    DipRect::new(722.0, 32.0, 1008.0, 198.0),
    DipRect::new(420.0, 213.0, 706.0, 379.0),
    DipRect::new(722.0, 213.0, 1008.0, 379.0),
    DipRect::new(420.0, 394.0, 706.0, 560.0),
    DipRect::new(722.0, 394.0, 1008.0, 560.0),
];

/// Step 4 Left 40% Editorial Column — spacious Launch-at-Login switch card beneath editorial copy.
pub const LAUNCH_AT_LOGIN_RECT: DipRect = DipRect::new(56.0, 396.0, 384.0, 464.0);
/// Step 5 Frameless Monumental Launch Stage bounds.
pub const READY_CARD_RECT: DipRect = DipRect::new(220.0, 180.0, 820.0, 400.0);

/// Interactive hit-test control and keyboard focus target in the onboarding wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitTarget {
    Skip,
    Back,
    PrimaryCta,
    RecorderBox,
    ResetHotkey,
    AppearanceCard(OnboardingAppearance),
    WindowModeCard(OnboardingWindowMode),
    LaunchAtLogin,
}

// ============================================================================
// Pure Onboarding State Machine
// ============================================================================

#[derive(Debug, Clone)]
pub struct OnboardingState {
    pub config: OnboardingConfig,
    pub step: OnboardingStep,
    pub hotkey_label: String,
    pub appearance: OnboardingAppearance,
    pub window_mode: OnboardingWindowMode,
    pub launch_at_login: bool,
    pub recording: bool,
    pub hotkey_error: Option<String>,
    pub hotkey_warning: Option<String>,
    pub celebrating: bool,
    pub hovered: Option<HitTarget>,
    pub focused: HitTarget,
    pub keyboard_focus_visible: bool,
}

impl OnboardingState {
    pub fn new(config: OnboardingConfig) -> Self {
        let hotkey_label = if config.hotkey_label.trim().is_empty() {
            "Alt+Space".to_string()
        } else {
            config.hotkey_label.trim().to_string()
        };
        let appearance = config.appearance;
        let window_mode = config.window_mode;
        let launch_at_login = if config.portable_mode {
            false
        } else {
            config.launch_at_login
        };
        Self {
            config,
            step: OnboardingStep::Welcome,
            hotkey_label,
            appearance,
            window_mode,
            launch_at_login,
            recording: false,
            hotkey_error: None,
            hotkey_warning: None,
            celebrating: false,
            hovered: None,
            focused: HitTarget::PrimaryCta,
            keyboard_focus_visible: false,
        }
    }

    pub fn default_focus_for_step(&self, step: OnboardingStep) -> HitTarget {
        match step {
            OnboardingStep::Welcome => HitTarget::PrimaryCta,
            OnboardingStep::Hotkey => HitTarget::RecorderBox,
            OnboardingStep::Appearance => HitTarget::AppearanceCard(self.appearance),
            OnboardingStep::Tour => {
                if self.config.portable_mode {
                    HitTarget::PrimaryCta
                } else {
                    HitTarget::LaunchAtLogin
                }
            }
            OnboardingStep::Ready => HitTarget::PrimaryCta,
        }
    }

    pub fn can_reset_hotkey(&self) -> bool {
        !self.hotkey_label.eq_ignore_ascii_case("Alt+Space")
    }

    pub fn hotkey_changed(&self) -> bool {
        let initial = if self.config.hotkey_label.trim().is_empty() {
            "Alt+Space"
        } else {
            self.config.hotkey_label.trim()
        };
        self.hotkey_label != initial
    }

    pub fn appearance_changed(&self) -> bool {
        self.appearance != self.config.appearance
    }

    pub fn window_mode_changed(&self) -> bool {
        self.window_mode != self.config.window_mode
    }

    pub fn autostart_changed(&self) -> bool {
        !self.config.portable_mode && (self.launch_at_login != self.config.launch_at_login)
    }

    pub fn completed_outcome(&self) -> OnboardingOutcome {
        OnboardingOutcome::Completed {
            hotkey_label: self.hotkey_label.clone(),
            hotkey_changed: self.hotkey_changed(),
            appearance: self.appearance,
            appearance_changed: self.appearance_changed(),
            window_mode: self.window_mode,
            window_mode_changed: self.window_mode_changed(),
            launch_at_login: if self.config.portable_mode {
                false
            } else {
                self.launch_at_login
            },
            autostart_changed: self.autostart_changed(),
        }
    }

    pub fn skipped_outcome(&self) -> OnboardingOutcome {
        OnboardingOutcome::Skipped
    }

    pub fn advance_step(&mut self) -> Option<OnboardingStep> {
        if self.celebrating || (self.step == OnboardingStep::Hotkey && self.recording) {
            return None;
        }
        let next = self.step.next()?;
        self.step = next;
        self.recording = false;
        self.hovered = None;
        self.focused = self.default_focus_for_step(next);
        Some(next)
    }

    pub fn previous_step(&mut self) -> Option<OnboardingStep> {
        if self.celebrating {
            return None;
        }
        let prev = self.step.prev()?;
        self.step = prev;
        self.recording = false;
        self.hovered = None;
        self.focused = self.default_focus_for_step(prev);
        Some(prev)
    }

    pub fn apply_captured_hotkey(
        &mut self,
        result: Result<String, String>,
        warning: Option<String>,
    ) -> Option<String> {
        self.recording = false;
        match result {
            Ok(label) => {
                let clean = label.trim().to_string();
                if clean.is_empty() {
                    self.hotkey_error = Some("Captured shortcut cannot be empty.".to_string());
                    self.hotkey_warning = warning;
                    None
                } else {
                    self.hotkey_label = clean.clone();
                    self.hotkey_error = None;
                    self.hotkey_warning = warning;
                    Some(clean)
                }
            }
            Err(err) => {
                self.hotkey_error = Some(err);
                self.hotkey_warning = warning;
                None
            }
        }
    }

    pub fn reset_hotkey_to_default(&mut self) -> bool {
        self.recording = false;
        self.hotkey_error = None;
        self.hotkey_warning = None;
        if self.hotkey_label == "Alt+Space" {
            false
        } else {
            self.hotkey_label = "Alt+Space".to_string();
            if self.focused == HitTarget::ResetHotkey {
                self.focused = HitTarget::RecorderBox;
            }
            true
        }
    }

    pub fn select_appearance(&mut self, appearance: OnboardingAppearance) -> bool {
        let changed = self.appearance != appearance;
        self.appearance = appearance;
        self.focused = HitTarget::AppearanceCard(appearance);
        changed
    }

    pub fn select_window_mode(&mut self, mode: OnboardingWindowMode) -> bool {
        let changed = self.window_mode != mode;
        self.window_mode = mode;
        self.focused = HitTarget::WindowModeCard(mode);
        changed
    }

    pub fn toggle_launch_at_login(&mut self) -> bool {
        if self.config.portable_mode {
            return false;
        }
        self.launch_at_login = !self.launch_at_login;
        true
    }

    /// Returns all interactive hit-test targets and their bounding DIP rectangles
    /// for the current wizard step.
    pub fn interactive_targets(&self) -> Vec<(HitTarget, DipRect)> {
        if self.step == OnboardingStep::Ready && self.celebrating {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(8);
        match self.step {
            OnboardingStep::Welcome => {}
            OnboardingStep::Hotkey => {
                out.push((HitTarget::RecorderBox, RECORDER_BOX_RECT));
                if self.can_reset_hotkey() {
                    out.push((HitTarget::ResetHotkey, RESET_HOTKEY_RECT));
                }
            }
            OnboardingStep::Appearance => {
                out.push((
                    HitTarget::AppearanceCard(OnboardingAppearance::System),
                    APPEARANCE_CARD_RECTS[0],
                ));
                out.push((
                    HitTarget::AppearanceCard(OnboardingAppearance::Dark),
                    APPEARANCE_CARD_RECTS[1],
                ));
                out.push((
                    HitTarget::AppearanceCard(OnboardingAppearance::Light),
                    APPEARANCE_CARD_RECTS[2],
                ));
                out.push((
                    HitTarget::WindowModeCard(OnboardingWindowMode::Compact),
                    WINDOW_MODE_CARD_RECTS[0],
                ));
                out.push((
                    HitTarget::WindowModeCard(OnboardingWindowMode::Expanded),
                    WINDOW_MODE_CARD_RECTS[1],
                ));
            }
            OnboardingStep::Tour => {
                if !self.config.portable_mode {
                    out.push((HitTarget::LaunchAtLogin, LAUNCH_AT_LOGIN_RECT));
                }
            }
            OnboardingStep::Ready => {}
        }

        if self.step != OnboardingStep::Welcome {
            out.push((HitTarget::Back, BACK_BTN_RECT));
        }
        out.push((HitTarget::PrimaryCta, PRIMARY_BTN_RECT));
        out.push((HitTarget::Skip, SKIP_BTN_RECT));
        out
    }

    pub fn hit_test(&self, x_dip: f32, y_dip: f32) -> Option<HitTarget> {
        self.interactive_targets()
            .into_iter()
            .find_map(|(target, rect)| rect.contains(x_dip, y_dip).then_some(target))
    }

    pub fn rect_for_target(&self, target: HitTarget) -> Option<DipRect> {
        self.interactive_targets()
            .into_iter()
            .find_map(|(t, r)| (t == target).then_some(r))
    }

    pub fn cycle_focus(&mut self, forward: bool) {
        let targets: Vec<HitTarget> = self
            .interactive_targets()
            .into_iter()
            .map(|(t, _)| t)
            .collect();
        if targets.is_empty() {
            return;
        }
        self.keyboard_focus_visible = true;
        let current_idx = targets.iter().position(|&t| t == self.focused).unwrap_or(0);
        let next_idx = if forward {
            (current_idx + 1) % targets.len()
        } else if current_idx == 0 {
            targets.len() - 1
        } else {
            current_idx - 1
        };
        self.focused = targets[next_idx];
    }

    pub fn primary_cta_label(&self) -> &'static str {
        match self.step {
            OnboardingStep::Welcome => "Get Started →",
            OnboardingStep::Hotkey | OnboardingStep::Appearance | OnboardingStep::Tour => {
                "Continue →"
            }
            OnboardingStep::Ready => "Open YAL →",
        }
    }
}

// ============================================================================
// Deterministic Direct2D Confetti Particle Engine (`ConfettiBurst`)
// ============================================================================

/// Vibrant 6-color YAL celebration palette (`#5E9EFF`, `#FF6B6B`, `#F59E0B`,
/// `#10B981`, `#A78BFA`, `#38BDF8`).
pub const CONFETTI_COLORS: [Color; 6] = [
    Color::rgb(0x5E, 0x9E, 0xFF),
    Color::rgb(0xFF, 0x6B, 0x6B),
    Color::rgb(0xF5, 0x9E, 0x0B),
    Color::rgb(0x10, 0xB9, 0x81),
    Color::rgb(0xA7, 0x8B, 0xFA),
    Color::rgb(0x38, 0xBD, 0xF8),
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConfettiParticle {
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub angle: f32,
    pub angular_vel: f32,
    pub width: f32,
    pub height: f32,
    pub color: Color,
    pub alpha: f32,
    pub is_circle: bool,
}

#[derive(Debug, Clone)]
pub struct ConfettiBurst {
    pub particles: Vec<ConfettiParticle>,
    pub elapsed: f32,
    pub duration: f32,
    pub animations_enabled: bool,
}

struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    const fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as u32 as f32) / ((1u32 << 24) as f32)
    }

    fn range(&mut self, min: f32, max: f32) -> f32 {
        min + (max - min) * self.next_f32()
    }
}

impl ConfettiBurst {
    pub fn new(animations_enabled: bool) -> Self {
        Self::with_seed(0x5941_4C5F_434F_4E46, animations_enabled)
    }

    pub fn with_seed(seed: u64, animations_enabled: bool) -> Self {
        if !animations_enabled {
            return Self {
                particles: Vec::new(),
                elapsed: 0.0,
                duration: REDUCED_MOTION_DURATION_SECS,
                animations_enabled: false,
            };
        }

        let mut rng = XorShift64::new(seed);
        let mut particles = Vec::with_capacity(CONFETTI_PARTICLE_COUNT);

        for i in 0..CONFETTI_PARTICLE_COUNT {
            let left_cannon = i % 2 == 0;
            let origin_x = if left_cannon {
                260.0 + rng.range(-48.0, 48.0)
            } else {
                780.0 + rng.range(-48.0, 48.0)
            };
            let origin_y = 370.0 + rng.range(-28.0, 28.0);

            let launch_deg = if left_cannon {
                rng.range(-108.0, -28.0)
            } else {
                rng.range(-152.0, -72.0)
            };
            let launch_rad = launch_deg.to_radians();
            let speed = rng.range(320.0, 820.0);

            let vx = speed * launch_rad.cos();
            let vy = speed * launch_rad.sin();
            let angle = rng.range(0.0, std::f32::consts::TAU);
            let angular_vel = rng.range(-9.5, 9.5);
            let is_circle = (i % 4) == 0;
            let width = if is_circle {
                rng.range(5.5, 8.5)
            } else {
                rng.range(7.5, 12.5)
            };
            let height = if is_circle {
                width
            } else {
                rng.range(4.0, 7.0)
            };
            let color = CONFETTI_COLORS[i % CONFETTI_COLORS.len()];

            particles.push(ConfettiParticle {
                x: origin_x,
                y: origin_y,
                vx,
                vy,
                angle,
                angular_vel,
                width,
                height,
                color,
                alpha: 1.0,
                is_circle,
            });
        }

        Self {
            particles,
            elapsed: 0.0,
            duration: CONFETTI_DURATION_SECS,
            animations_enabled: true,
        }
    }

    /// Advances confetti physics by `raw_dt` seconds (clamped to `[0.0, 0.05]`).
    /// Returns `true` when the celebration has completed its duration.
    pub fn step(&mut self, raw_dt: f32) -> bool {
        let dt = if raw_dt.is_finite() {
            raw_dt.clamp(0.0, CONFETTI_MAX_DT_SECS)
        } else {
            0.0
        };
        self.elapsed += dt;

        if self.animations_enabled && dt > 0.0 {
            let gravity = 760.0_f32;
            let drag_factor = (1.0 - 1.75 * dt).clamp(0.0, 1.0);
            let progress = (self.elapsed / self.duration.max(0.001)).clamp(0.0, 1.0);
            let fade = if progress < 0.58 {
                1.0
            } else {
                (1.0 - (progress - 0.58) / 0.42).clamp(0.0, 1.0)
            };

            for p in &mut self.particles {
                p.vx *= drag_factor;
                p.vy = p.vy * drag_factor + gravity * dt;
                p.x += p.vx * dt;
                p.y += p.vy * dt;
                p.angle += p.angular_vel * dt;
                p.alpha = fade;
            }
        }

        self.is_finished()
    }

    pub fn is_finished(&self) -> bool {
        self.elapsed >= self.duration
    }

    /// Opacity `[0.0..=1.0]` for the `"You're all set!"` celebratory checkmark badge,
    /// which fades in smoothly after `0.30 s` (or immediately when reduced motion is active).
    pub fn badge_opacity(&self) -> f32 {
        if !self.animations_enabled {
            1.0
        } else if self.elapsed <= 0.30 {
            0.0
        } else {
            ((self.elapsed - 0.30) / 0.22).clamp(0.0, 1.0)
        }
    }
}

// ============================================================================
// Direct2D + DirectWrite Wizard Renderer
// ============================================================================

struct WizardRenderer {
    target: ID2D1HwndRenderTarget,
    dwrite: IDWriteFactory,
    hero_title_format: IDWriteTextFormat,
    step_title_format: IDWriteTextFormat,
    editorial_title_format: IDWriteTextFormat,
    editorial_body_format: IDWriteTextFormat,
    subtitle_format: IDWriteTextFormat,
    section_format: IDWriteTextFormat,
    card_title_format: IDWriteTextFormat,
    card_sub_format: IDWriteTextFormat,
    card_sub_wrap_format: IDWriteTextFormat,
    button_format: IDWriteTextFormat,
    pill_format: IDWriteTextFormat,
    keycap_sm_format: IDWriteTextFormat,
    hw_key_legend_format: IDWriteTextFormat,
    hw_key_symbol_format: IDWriteTextFormat,
    caption_center_format: IDWriteTextFormat,
    round_stroke: Option<ID2D1StrokeStyle>,
    hero_ring: Option<ID2D1PathGeometry>,
    hero_arrow: Option<ID2D1PathGeometry>,
    solid_brush: ID2D1SolidColorBrush,
}

impl WizardRenderer {
    fn new(hwnd: HWND, dpi: f32) -> Result<Self, String> {
        let factory: ID2D1Factory = unsafe {
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|error| format!("Direct2D could not start: {error}"))?
        };
        let dwrite: IDWriteFactory = unsafe {
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|error| format!("DirectWrite could not start: {error}"))?
        };

        let dpi = dpi.max(96.0);
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(hwnd, &mut client) };
        let px_w = (client.right - client.left).max(1) as u32;
        let px_h = (client.bottom - client.top).max(1) as u32;

        let properties = D2D1_RENDER_TARGET_PROPERTIES {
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
        let hwnd_properties = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U {
                width: px_w,
                height: px_h,
            },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        let target = unsafe {
            factory
                .CreateHwndRenderTarget(&properties, &hwnd_properties)
                .map_err(|error| format!("onboarding render target failed: {error}"))?
        };

        let hero_title_format = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_BOLD,
            38.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let step_title_format = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            32.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let editorial_title_format = dwrite_format_wrapped(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_BOLD,
            32.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let editorial_body_format = dwrite_format_wrapped(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            14.5,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let subtitle_format = dwrite_format_wrapped(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            15.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let section_format = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            11.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let card_title_format = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            14.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let card_sub_format = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            11.5,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let card_sub_wrap_format = dwrite_format_wrapped(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            12.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let button_format = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            13.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let pill_format = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_MEDIUM,
            12.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let keycap_sm_format = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_MEDIUM,
            10.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let hw_key_legend_format = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            18.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let hw_key_symbol_format = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            16.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let caption_center_format = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            13.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;

        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        for fmt in [&card_title_format, &card_sub_format] {
            unsafe {
                if let Ok(sign) = dwrite.CreateEllipsisTrimmingSign(fmt) {
                    let _ = fmt.SetTrimming(&trimming, &sign);
                }
            }
        }

        let round_stroke = unsafe {
            let props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                ..Default::default()
            };
            factory.CreateStrokeStyle(&props, None).ok()
        };

        let (hero_ring, hero_arrow) = build_launch_ring_geometry_scaled(&factory, 4.2);

        let transparent = to_d2d(Color::rgba(0, 0, 0, 0));
        let solid_brush = unsafe {
            target
                .CreateSolidColorBrush(&transparent, None)
                .map_err(|error| format!("onboarding solid brush failed: {error}"))?
        };

        Ok(Self {
            target,
            dwrite,
            hero_title_format,
            step_title_format,
            editorial_title_format,
            editorial_body_format,
            subtitle_format,
            section_format,
            card_title_format,
            card_sub_format,
            card_sub_wrap_format,
            button_format,
            pill_format,
            keycap_sm_format,
            hw_key_legend_format,
            hw_key_symbol_format,
            caption_center_format,
            round_stroke,
            hero_ring,
            hero_arrow,
            solid_brush,
        })
    }

    fn set_dpi(&self, dpi: f32) {
        let dpi = dpi.max(96.0);
        unsafe {
            self.target.SetDpi(dpi, dpi);
        }
    }

    fn resize(&self, width: u32, height: u32) {
        let size = D2D_SIZE_U {
            width: width.max(1),
            height: height.max(1),
        };
        unsafe {
            let _ = self.target.Resize(&size);
        }
    }

    /// O(1) reusable solid color brush (updates color in place, zero heap/GPU churn).
    fn brush(&mut self, color: Color) -> Option<ID2D1SolidColorBrush> {
        unsafe {
            self.solid_brush.SetColor(&to_d2d(color));
        }
        Some(self.solid_brush.clone())
    }

    fn layout(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        width: f32,
        height: f32,
    ) -> Option<IDWriteTextLayout> {
        if text.is_empty() || width <= 0.0 || height <= 0.0 {
            return None;
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            self.dwrite
                .CreateTextLayout(&wide, format, width, height)
                .ok()
        }
    }

    fn draw_text_in_rect(
        &mut self,
        text: &str,
        format: &IDWriteTextFormat,
        rect: DipRect,
        color: Color,
        vertical_center: bool,
    ) {
        let Some(layout) = self.layout(text, format, rect.width(), rect.height()) else {
            return;
        };
        let y = if vertical_center {
            let text_h = measure_height(&layout);
            rect.top + ((rect.height() - text_h) * 0.5).max(0.0)
        } else {
            rect.top
        };
        let Some(brush) = self.brush(color) else {
            return;
        };
        unsafe {
            self.target.DrawTextLayout(
                Vector2 { X: rect.left, Y: y },
                &layout,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
        }
    }

    fn fill_rounded(&mut self, rect: DipRect, radius: f32, color: Color) {
        let Some(brush) = self.brush(color) else {
            return;
        };
        let rr = rect.to_rounded(radius);
        unsafe {
            self.target.FillRoundedRectangle(&rr, &brush);
        }
    }

    fn stroke_rounded(&mut self, rect: DipRect, radius: f32, stroke_width: f32, color: Color) {
        let Some(brush) = self.brush(color) else {
            return;
        };
        let rr = rect.to_rounded(radius);
        let stroke = self.round_stroke.clone();
        unsafe {
            self.target
                .DrawRoundedRectangle(&rr, &brush, stroke_width, stroke.as_ref());
        }
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: Color) {
        let Some(brush) = self.brush(color) else {
            return;
        };
        let ellipse = D2D1_ELLIPSE {
            point: Vector2 { X: cx, Y: cy },
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.target.FillEllipse(&ellipse, &brush);
        }
    }

    fn stroke_circle(&mut self, cx: f32, cy: f32, radius: f32, stroke_width: f32, color: Color) {
        let Some(brush) = self.brush(color) else {
            return;
        };
        let ellipse = D2D1_ELLIPSE {
            point: Vector2 { X: cx, Y: cy },
            radiusX: radius,
            radiusY: radius,
        };
        let stroke = self.round_stroke.clone();
        unsafe {
            self.target
                .DrawEllipse(&ellipse, &brush, stroke_width, stroke.as_ref());
        }
    }

    fn draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, stroke_width: f32, color: Color) {
        let Some(brush) = self.brush(color) else {
            return;
        };
        let stroke = self.round_stroke.clone();
        unsafe {
            self.target.DrawLine(
                Vector2 { X: x0, Y: y0 },
                Vector2 { X: x1, Y: y1 },
                &brush,
                stroke_width,
                stroke.as_ref(),
            );
        }
    }

    // ------------------------------------------------------------------------
    // Brand Palette & Direct2D Gradient Helpers (Raycast-meets-YAL Obsidian)
    // ------------------------------------------------------------------------

    fn brand_indigo() -> Color {
        Color::rgb(0x63, 0x66, 0xF1)
    }

    fn brand_periwinkle() -> Color {
        Color::rgb(0x81, 0x8C, 0xF8)
    }

    fn brand_cyan() -> Color {
        Color::rgb(0x38, 0xBD, 0xF8)
    }

    fn canvas_bg(theme: &Theme) -> Color {
        match theme.appearance {
            Appearance::Dark => Color::rgb(0x05, 0x05, 0x05),
            Appearance::Light => Color::rgb(0xF5, 0xF6, 0xFA),
        }
    }

    fn primary_text(theme: &Theme) -> Color {
        match theme.appearance {
            Appearance::Dark => Color::rgb(0xF2, 0xF4, 0xF8),
            Appearance::Light => Color::rgb(0x11, 0x13, 0x1A),
        }
    }

    fn muted_text(theme: &Theme) -> Color {
        match theme.appearance {
            Appearance::Dark => Color::rgb(0x8E, 0x93, 0xA4),
            Appearance::Light => Color::rgb(0x5A, 0x61, 0x73),
        }
    }

    fn hairline_border(theme: &Theme) -> Color {
        match theme.appearance {
            Appearance::Dark => Color::rgba(0xFF, 0xFF, 0xFF, 0x16),
            Appearance::Light => Color::rgba(0x0F, 0x17, 0x2A, 0x16),
        }
    }

    fn linear_gradient(
        &self,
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
        unsafe {
            let collection = self
                .target
                .CreateGradientStopCollection(&d2d_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
                .ok()?;
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: Vector2 {
                    X: start.0,
                    Y: start.1,
                },
                endPoint: Vector2 { X: end.0, Y: end.1 },
            };
            self.target
                .CreateLinearGradientBrush(&props, None, &collection)
                .ok()
        }
    }

    fn radial_gradient(
        &self,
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
        unsafe {
            let collection = self
                .target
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
            self.target
                .CreateRadialGradientBrush(&props, None, &collection)
                .ok()
        }
    }

    fn fill_rounded_linear(
        &self,
        rect: DipRect,
        radius: f32,
        start: (f32, f32),
        end: (f32, f32),
        stops: &[(f32, Color)],
    ) {
        if let Some(brush) = self.linear_gradient(start, end, stops) {
            let rr = rect.to_rounded(radius);
            unsafe {
                self.target.FillRoundedRectangle(&rr, &brush);
            }
        }
    }

    fn stroke_rounded_linear(
        &self,
        rect: DipRect,
        radius: f32,
        stroke_width: f32,
        start: (f32, f32),
        end: (f32, f32),
        stops: &[(f32, Color)],
    ) {
        if let Some(brush) = self.linear_gradient(start, end, stops) {
            let rr = rect.to_rounded(radius);
            let stroke = self.round_stroke.clone();
            unsafe {
                self.target
                    .DrawRoundedRectangle(&rr, &brush, stroke_width, stroke.as_ref());
            }
        }
    }

    fn fill_radial_glow(
        &self,
        center: (f32, f32),
        radius: (f32, f32),
        inner: Color,
        mid: Color,
        outer: Color,
    ) {
        if let Some(brush) =
            self.radial_gradient(center, radius, &[(0.0, inner), (0.52, mid), (1.0, outer)])
        {
            let ellipse = D2D1_ELLIPSE {
                point: Vector2 {
                    X: center.0,
                    Y: center.1,
                },
                radiusX: radius.0,
                radiusY: radius.1,
            };
            unsafe {
                self.target.FillEllipse(&ellipse, &brush);
            }
        }
    }

    fn draw_top_specular_line(&self, rect: DipRect, inset: f32, alpha: f32) {
        let x0 = rect.left + inset;
        let x1 = rect.right - inset;
        let y = rect.top + 0.75;
        if x1 <= x0 {
            return;
        }
        if let Some(brush) = self.linear_gradient(
            (x0, y),
            (x1, y),
            &[
                (0.0, Color::rgba(0xFF, 0xFF, 0xFF, 0x00)),
                (0.25, Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(alpha)),
                (0.75, Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(alpha)),
                (1.0, Color::rgba(0xFF, 0xFF, 0xFF, 0x00)),
            ],
        ) {
            unsafe {
                self.target.DrawLine(
                    Vector2 { X: x0, Y: y },
                    Vector2 { X: x1, Y: y },
                    &brush,
                    1.0,
                    None,
                );
            }
        }
    }

    fn draw_backdrop(&mut self, state: &OnboardingState, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;
        let bg = Self::canvas_bg(theme);
        unsafe {
            self.target.Clear(Some(&to_d2d(bg)));
        }

        // Raycast-style cinema studio lighting: soft neutral volumetric key light positioned
        // per-composition (top-center on Welcome, dead-center on Hotkey/Ready, right-stage on Split views).
        match state.step {
            OnboardingStep::Welcome => {
                // Soft silver-white volumetric top-stage glow (`top: 33%, left: 50%`) + subtle YAL indigo core.
                self.fill_radial_glow(
                    (520.0, 215.0),
                    (520.0, 340.0),
                    Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(if is_dark { 0.11 } else { 0.55 }),
                    Self::brand_indigo().with_alpha(if is_dark { 0.08 } else { 0.06 }),
                    Color::rgb(0x00, 0x00, 0x00).with_alpha(0.0),
                );
            }
            OnboardingStep::Hotkey => {
                let studio_col = if state.recording {
                    Color::rgb(0xF5, 0x9E, 0x0B)
                } else {
                    Color::rgb(0x6E, 0x72, 0x80)
                };
                self.fill_radial_glow(
                    (520.0, 290.0),
                    (490.0, 280.0),
                    studio_col.with_alpha(if state.recording {
                        if is_dark {
                            0.22
                        } else {
                            0.14
                        }
                    } else if is_dark {
                        0.20
                    } else {
                        0.09
                    }),
                    studio_col.with_alpha(if is_dark { 0.06 } else { 0.03 }),
                    studio_col.with_alpha(0.0),
                );
            }
            OnboardingStep::Appearance | OnboardingStep::Tour => {
                // Asymmetric split glow centered over the right 60% visual stage (`left: 62%, top: 50%`).
                self.fill_radial_glow(
                    (660.0, 310.0),
                    (520.0, 390.0),
                    Color::rgb(0x52, 0x56, 0x66).with_alpha(if is_dark { 0.22 } else { 0.08 }),
                    Self::brand_indigo().with_alpha(if is_dark { 0.06 } else { 0.04 }),
                    Color::rgb(0x00, 0x00, 0x00).with_alpha(0.0),
                );
            }
            OnboardingStep::Ready => {
                let (glow_c, glow_a) = if state.celebrating {
                    (
                        Color::rgb(0x10, 0xB9, 0x81),
                        if is_dark { 0.24 } else { 0.12 },
                    )
                } else {
                    (
                        Color::rgb(0x6E, 0x72, 0x80),
                        if is_dark { 0.22 } else { 0.09 },
                    )
                };
                self.fill_radial_glow(
                    (520.0, 300.0),
                    (520.0, 310.0),
                    glow_c.with_alpha(glow_a),
                    Self::brand_cyan().with_alpha(if is_dark { 0.07 } else { 0.03 }),
                    glow_c.with_alpha(0.0),
                );
            }
        }

        // Whisper-thin outer window frame specular catch at the top edge.
        let full = DipRect::new(0.0, 0.0, WIZARD_WIDTH_DIP, WIZARD_HEIGHT_DIP);
        self.draw_top_specular_line(full, 28.0, if is_dark { 0.13 } else { 0.70 });
    }

    fn card_border_color(theme: &Theme, selected: bool, hovered: bool) -> Color {
        if selected {
            Self::brand_periwinkle()
        } else if hovered {
            match theme.appearance {
                Appearance::Dark => Color::rgba(0xFF, 0xFF, 0xFF, 0x2B),
                Appearance::Light => Color::rgba(0x1E, 0x29, 0x3B, 0x26),
            }
        } else {
            Self::hairline_border(theme)
        }
    }

    fn draw_glass_card(
        &mut self,
        rect: DipRect,
        radius: f32,
        selected: bool,
        hovered: bool,
        theme: &Theme,
    ) {
        let is_dark = theme.appearance == Appearance::Dark;
        if is_dark {
            let shadow = DipRect::new(rect.left, rect.top + 2.0, rect.right, rect.bottom + 3.0);
            self.fill_rounded(shadow, radius, Color::rgba(0x00, 0x00, 0x00, 0x45));
        } else {
            let shadow = DipRect::new(rect.left, rect.top + 1.5, rect.right, rect.bottom + 2.5);
            self.fill_rounded(shadow, radius, Color::rgba(0x0F, 0x17, 0x2A, 0x0C));
        }

        let (top_col, bot_col) = if selected {
            if is_dark {
                (Color::rgb(0x1C, 0x20, 0x34), Color::rgb(0x13, 0x16, 0x24))
            } else {
                (Color::rgb(0xF3, 0xF6, 0xFF), Color::rgb(0xE8, 0xEE, 0xFF))
            }
        } else if hovered {
            if is_dark {
                (Color::rgb(0x19, 0x1B, 0x24), Color::rgb(0x13, 0x15, 0x1C))
            } else {
                (Color::rgb(0xFF, 0xFF, 0xFF), Color::rgb(0xF8, 0xFA, 0xFC))
            }
        } else if is_dark {
            (Color::rgb(0x14, 0x16, 0x1E), Color::rgb(0x10, 0x12, 0x18))
        } else {
            (Color::rgb(0xFF, 0xFF, 0xFF), Color::rgb(0xFA, 0xFB, 0xFE))
        };

        self.fill_rounded_linear(
            rect,
            radius,
            (rect.left, rect.top),
            (rect.left, rect.bottom),
            &[(0.0, top_col), (1.0, bot_col)],
        );

        if selected {
            self.stroke_rounded_linear(
                rect,
                radius,
                1.6,
                (rect.left, rect.top),
                (rect.right, rect.bottom),
                &[(0.0, Self::brand_periwinkle()), (1.0, Self::brand_cyan())],
            );
        } else {
            self.stroke_rounded(
                rect,
                radius,
                1.0,
                Self::card_border_color(theme, false, hovered),
            );
            if is_dark {
                self.draw_top_specular_line(
                    rect,
                    radius.max(10.0),
                    if hovered { 0.14 } else { 0.08 },
                );
            }
        }
    }

    fn draw_focus_ring_if_focused(
        &mut self,
        state: &OnboardingState,
        target: HitTarget,
        rect: DipRect,
        radius: f32,
        _theme: &Theme,
    ) {
        if state.keyboard_focus_visible && state.focused == target {
            let ring_rect = rect.expand(3.0);
            self.stroke_rounded(
                ring_rect,
                radius + 3.0,
                1.6,
                Self::brand_cyan().with_alpha(0.85),
            );
        }
    }

    fn draw_check_badge(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        _accent: Color,
        on_accent: Color,
    ) {
        if let Some(brush) = self.linear_gradient(
            (cx - radius, cy - radius),
            (cx + radius, cy + radius),
            &[(0.0, Self::brand_periwinkle()), (1.0, Self::brand_cyan())],
        ) {
            let ellipse = D2D1_ELLIPSE {
                point: Vector2 { X: cx, Y: cy },
                radiusX: radius,
                radiusY: radius,
            };
            unsafe {
                self.target.FillEllipse(&ellipse, &brush);
            }
        }
        let r = radius * 0.44;
        self.draw_line(
            cx - r * 0.85,
            cy + r * 0.05,
            cx - r * 0.15,
            cy + r * 0.75,
            1.8,
            on_accent,
        );
        self.draw_line(
            cx - r * 0.15,
            cy + r * 0.75,
            cx + r * 0.95,
            cy - r * 0.65,
            1.8,
            on_accent,
        );
    }

    /// Renders a single machined anodized-aluminum hardware keycap (`96×96` standard key
    /// or `360×96` physical Spacebar) with bottom-up concave key dish catchlight, razor-thin
    /// top anodized bevel highlight, deep hardware key-well border, and bottom-left legend.
    fn draw_machined_keycap(
        &mut self,
        rect: DipRect,
        label: &str,
        pressed: bool,
        amber_accent: bool,
        theme: &Theme,
    ) {
        let is_dark = theme.appearance == Appearance::Dark;
        let radius = 11.0_f32;
        let dy = if pressed { 2.0_f32 } else { 0.0_f32 };
        let key = DipRect::new(rect.left, rect.top + dy, rect.right, rect.bottom + dy);

        // Ambient subtle halo underneath keycap when active/amber.
        if amber_accent {
            self.fill_rounded(
                key.expand(4.0),
                radius + 4.0,
                Color::rgb(0xF5, 0x9E, 0x0B).with_alpha(if is_dark { 0.18 } else { 0.12 }),
            );
        }

        // Deep deck drop shadow + crisp 1px pitch-black key-well housing gap.
        if !pressed {
            let shadow = DipRect::new(
                key.left - 1.0,
                key.top + 3.0,
                key.right + 1.0,
                key.bottom + 8.0,
            );
            self.fill_rounded(
                shadow,
                radius + 2.0,
                Color::rgb(0x00, 0x00, 0x00).with_alpha(if is_dark { 0.62 } else { 0.16 }),
            );
        }
        let well = key.expand(1.2);
        self.fill_rounded(
            well,
            radius + 1.2,
            if is_dark {
                Color::rgb(0x00, 0x00, 0x00)
            } else {
                Color::rgb(0xCB, 0xD2, 0xE0)
            },
        );

        // Machined anodized key face base gradient.
        let (face_top, face_bot) = if is_dark {
            if pressed {
                (Color::rgb(0x0D, 0x0E, 0x11), Color::rgb(0x0A, 0x0A, 0x0D))
            } else {
                (Color::rgb(0x19, 0x1A, 0x1E), Color::rgb(0x11, 0x12, 0x16))
            }
        } else if pressed {
            (Color::rgb(0xEA, 0xED, 0xF4), Color::rgb(0xE2, 0xE6, 0xEF))
        } else {
            (Color::rgb(0xFF, 0xFF, 0xFF), Color::rgb(0xF1, 0xF3, 0xF8))
        };
        self.fill_rounded_linear(
            key,
            radius,
            (key.left, key.top),
            (key.left, key.bottom),
            &[(0.0, face_top), (1.0, face_bot)],
        );

        // Signature concave key-dish radial catchlight from bottom edge (`45% 100%`).
        if let Some(dish) = self.radial_gradient(
            (key.left + key.width() * 0.45, key.bottom),
            (key.width() * 0.62, key.height() * 0.72),
            &[
                (
                    0.0,
                    if amber_accent {
                        Color::rgb(0xF5, 0x9E, 0x0B).with_alpha(if is_dark { 0.22 } else { 0.16 })
                    } else if is_dark {
                        Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(if pressed { 0.08 } else { 0.15 })
                    } else {
                        Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.65)
                    },
                ),
                (1.0, Color::rgba(0xFF, 0xFF, 0xFF, 0x00)),
            ],
        ) {
            let rr = key.to_rounded(radius);
            unsafe {
                self.target.FillRoundedRectangle(&rr, &dish);
            }
        }

        // Crisp top anodized rim + subtle inner shadow lip.
        let rim = if amber_accent {
            Color::rgb(0xF5, 0x9E, 0x0B).with_alpha(0.70)
        } else if is_dark {
            Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(if pressed { 0.11 } else { 0.18 })
        } else {
            Color::rgb(0x0F, 0x17, 0x2A).with_alpha(0.16)
        };
        self.stroke_rounded(key, radius, 1.0, rim);
        self.draw_top_specular_line(
            key,
            radius,
            if is_dark {
                if pressed {
                    0.12
                } else {
                    0.28
                }
            } else {
                0.95
            },
        );

        // Hardware key legends: subtle modifier glyph top-left + primary legend bottom-left (`12px` inset).
        let fg = if amber_accent {
            if is_dark {
                Color::rgb(0xFD, 0xBA, 0x74)
            } else {
                Color::rgb(0xB4, 0x53, 0x09)
            }
        } else if is_dark {
            Color::rgb(0xDD, 0xE0, 0xE8)
        } else {
            Color::rgb(0x1E, 0x24, 0x33)
        };

        let top_glyph = match label.to_ascii_lowercase().as_str() {
            "alt" => Some("⌥"),
            "ctrl" => Some("⌃"),
            "shift" => Some("⇧"),
            "win" => Some("⊞"),
            _ => None,
        };
        if let Some(sym) = top_glyph {
            let sym_fmt = self.hw_key_symbol_format.clone();
            self.draw_text_in_rect(
                sym,
                &sym_fmt,
                DipRect::new(
                    key.left + 13.0,
                    key.top + 11.0,
                    key.right - 12.0,
                    key.top + 32.0,
                ),
                fg.with_alpha(0.60),
                false,
            );
        }

        let leg_fmt = self.hw_key_legend_format.clone();
        self.draw_text_in_rect(
            label,
            &leg_fmt,
            DipRect::new(
                key.left + 14.0,
                key.bottom - 34.0,
                key.right - 12.0,
                key.bottom - 10.0,
            ),
            fg,
            false,
        );
    }

    /// Renders monumental floating hardware keys (`96×96` standard key, `360×96` Spacebar)
    /// centered at `(center_x, center_y)`, automatically scaling smoothly if a wide custom chord
    /// exceeds `max_total_width`.
    fn draw_machined_hardware_keys(
        &mut self,
        shortcut: &str,
        center: (f32, f32),
        max_total_width: f32,
        pressed: bool,
        amber_accent: bool,
        theme: &Theme,
    ) {
        let (center_x, center_y) = center;
        let mut tokens = shortcut_keycap_tokens(shortcut);
        if tokens.is_empty() {
            tokens.push("Alt".to_string());
            tokens.push("Space".to_string());
        }

        let base_h = 96.0_f32;
        let plus_gap = 34.0_f32;
        let leg_fmt = self.hw_key_legend_format.clone();

        let mut raw_widths: Vec<f32> = tokens
            .iter()
            .map(|tok| {
                let lower = tok.to_ascii_lowercase();
                if lower == "space" {
                    360.0_f32
                } else if lower == "shift" {
                    137.0_f32
                } else if let Some(l) = self.layout(tok, &leg_fmt, 340.0, 32.0) {
                    (measure_width(&l) + 32.0).max(96.0)
                } else {
                    96.0
                }
            })
            .collect();

        let connectors = tokens.len().saturating_sub(1) as f32;
        let raw_total: f32 = raw_widths.iter().sum::<f32>() + connectors * plus_gap;
        let scale = if raw_total > max_total_width && raw_total > 1.0 {
            (max_total_width / raw_total).clamp(0.55, 1.0)
        } else {
            1.0
        };

        for w in &mut raw_widths {
            *w *= scale;
        }
        let key_h = base_h * scale;
        let gap = plus_gap * scale;
        let total_w: f32 = raw_widths.iter().sum::<f32>() + connectors * gap;

        let mut cursor_x = center_x - total_w * 0.5;
        let top_y = center_y - key_h * 0.5;
        let plus_fmt = self.button_format.clone();
        let plus_col = Self::muted_text(theme).with_alpha(0.55);

        for (idx, (token, &kw)) in tokens.iter().zip(raw_widths.iter()).enumerate() {
            if idx > 0 {
                let plus_rect = DipRect::new(cursor_x - gap, top_y, cursor_x, top_y + key_h);
                self.draw_text_in_rect("+", &plus_fmt, plus_rect, plus_col, true);
            }
            let rect = DipRect::new(cursor_x, top_y, cursor_x + kw, top_y + key_h);
            self.draw_machined_keycap(rect, token, pressed, amber_accent, theme);
            cursor_x += kw + gap;
        }
    }

    /// Renders compact sculpted keycap pills right-aligned inside a Step 4 Bento card header.
    fn draw_mini_keycaps_right(
        &mut self,
        shortcut: &str,
        right: f32,
        center_y: f32,
        theme: &Theme,
    ) {
        let tokens = shortcut_keycap_tokens(shortcut);
        let is_dark = theme.appearance == Appearance::Dark;
        if tokens.is_empty() || shortcut.trim().eq_ignore_ascii_case("disabled") {
            let pill = DipRect::new(right - 54.0, center_y - 9.5, right, center_y + 9.5);
            let bg = if is_dark {
                Color::rgba(0xFF, 0xFF, 0xFF, 0x08)
            } else {
                Color::rgba(0x0F, 0x17, 0x2A, 0x07)
            };
            self.fill_rounded(pill, 5.0, bg);
            let fmt = self.keycap_sm_format.clone();
            self.draw_text_in_rect("Disabled", &fmt, pill, Self::muted_text(theme), true);
            return;
        }

        let cap_h = 19.0_f32;
        let top = center_y - cap_h * 0.5;
        let fmt = self.keycap_sm_format.clone();
        let widths: Vec<f32> = tokens
            .iter()
            .map(|tok| {
                self.layout(tok, &fmt, 120.0, cap_h)
                    .map(|p| (measure_width(&p) + 10.0).max(20.0))
                    .unwrap_or(22.0)
            })
            .collect();
        let gap = 3.5_f32;
        let total_w: f32 =
            widths.iter().sum::<f32>() + (widths.len().saturating_sub(1) as f32) * gap;
        let mut cursor = right - total_w;

        let bg_top = if is_dark {
            Color::rgb(0x20, 0x22, 0x2A)
        } else {
            Color::rgb(0xFF, 0xFF, 0xFF)
        };
        let bg_bot = if is_dark {
            Color::rgb(0x16, 0x17, 0x1D)
        } else {
            Color::rgb(0xEE, 0xF1, 0xF7)
        };
        let border = if is_dark {
            Color::rgba(0xFF, 0xFF, 0xFF, 0x1C)
        } else {
            Color::rgba(0x0F, 0x17, 0x2A, 0x1C)
        };
        let text_col = if is_dark {
            Color::rgb(0xCE, 0xD3, 0xE0)
        } else {
            Color::rgb(0x33, 0x41, 0x55)
        };

        for (i, (tok, &w)) in tokens.iter().zip(widths.iter()).enumerate() {
            if i > 0 {
                cursor += gap;
            }
            let rect = DipRect::new(cursor, top, cursor + w, top + cap_h);
            self.fill_rounded_linear(
                rect,
                4.5,
                (rect.left, rect.top),
                (rect.left, rect.bottom),
                &[(0.0, bg_top), (1.0, bg_bot)],
            );
            self.stroke_rounded(rect, 4.5, 0.9, border);
            self.draw_text_in_rect(tok, &fmt, rect, text_col, true);
            cursor += w;
        }
    }

    /// Draws custom crisp Direct2D geometric icons for the 6 Step-4 feature tour cards.
    fn draw_tour_vector_icon(&mut self, idx: usize, badge: DipRect, accent: Color) {
        let cx = badge.center_x();
        let cy = badge.center_y();
        match idx {
            0 => {
                // Clipboard History: layered overlapping document cards
                let back = DipRect::new(cx - 4.0, cy - 6.5, cx + 6.5, cy + 4.5);
                self.stroke_rounded(back, 2.0, 1.5, accent.with_alpha(0.55));
                let front = DipRect::new(cx - 6.5, cy - 4.0, cx + 4.0, cy + 6.5);
                self.fill_rounded(front, 2.0, accent.with_alpha(0.22));
                self.stroke_rounded(front, 2.0, 1.6, accent);
                self.draw_line(cx - 3.5, cy, cx + 1.0, cy, 1.4, accent);
                self.draw_line(cx - 3.5, cy + 3.0, cx + 0.2, cy + 3.0, 1.4, accent);
            }
            1 => {
                // Screen OCR & QR: four crisp viewfinder corner brackets + scan beam
                let r = 6.5_f32;
                let arm = 3.6_f32;
                // Top-left
                self.draw_line(cx - r, cy - r + arm, cx - r, cy - r, 1.7, accent);
                self.draw_line(cx - r, cy - r, cx - r + arm, cy - r, 1.7, accent);
                // Top-right
                self.draw_line(cx + r - arm, cy - r, cx + r, cy - r, 1.7, accent);
                self.draw_line(cx + r, cy - r, cx + r, cy - r + arm, 1.7, accent);
                // Bottom-left
                self.draw_line(cx - r, cy + r - arm, cx - r, cy + r, 1.7, accent);
                self.draw_line(cx - r, cy + r, cx - r + arm, cy + r, 1.7, accent);
                // Bottom-right
                self.draw_line(cx + r - arm, cy + r, cx + r, cy + r, 1.7, accent);
                self.draw_line(cx + r, cy + r, cx + r, cy + r - arm, 1.7, accent);
                // Center scan beam
                self.draw_line(cx - 4.2, cy, cx + 4.2, cy, 1.6, accent);
            }
            2 => {
                // Color Picker: concentric optical loupe reticle + vibrant core dot
                self.stroke_circle(cx, cy, 6.4, 1.6, accent);
                self.fill_circle(cx, cy, 2.6, accent);
                self.draw_line(cx + 4.5, cy + 4.5, cx + 7.2, cy + 7.2, 1.8, accent);
            }
            3 => {
                // Calculator & Units: crisp mini plus & equals math bars
                self.draw_line(cx - 5.5, cy - 3.0, cx - 1.5, cy - 3.0, 1.7, accent);
                self.draw_line(cx - 3.5, cy - 5.0, cx - 3.5, cy - 1.0, 1.7, accent);
                self.draw_line(
                    cx + 1.5,
                    cy - 3.0,
                    cx + 5.5,
                    cy - 3.0,
                    1.7,
                    accent.with_alpha(0.75),
                );
                self.draw_line(cx - 5.0, cy + 2.5, cx + 5.0, cy + 2.5, 1.8, accent);
                self.draw_line(cx - 5.0, cy + 5.3, cx + 5.0, cy + 5.3, 1.8, accent);
            }
            4 => {
                // Files & Snippets: clean rounded folder with tab
                let body = DipRect::new(cx - 6.8, cy - 3.5, cx + 6.8, cy + 6.0);
                self.fill_rounded(body, 2.2, accent.with_alpha(0.20));
                self.stroke_rounded(body, 2.2, 1.6, accent);
                self.draw_line(cx - 6.0, cy - 4.8, cx - 1.2, cy - 4.8, 1.8, accent);
            }
            _ => {
                // Window Manager: crisp split-pane tiling layout
                let frame = DipRect::new(cx - 6.8, cy - 5.6, cx + 6.8, cy + 5.6);
                self.stroke_rounded(frame, 2.2, 1.6, accent);
                self.draw_line(cx - 0.5, cy - 5.0, cx - 0.5, cy + 5.0, 1.5, accent);
                self.draw_line(cx - 0.5, cy, cx + 6.2, cy, 1.5, accent.with_alpha(0.72));
            }
        }
    }

    /// Paints the complete `700.0 × 520.0` DIP onboarding wizard frame.
    /// Returns `false` if `EndDraw` returned `D2DERR_RECREATE_TARGET`.
    fn draw(
        &mut self,
        state: &OnboardingState,
        theme: &Theme,
        confetti: Option<&ConfettiBurst>,
    ) -> bool {
        unsafe {
            self.target.BeginDraw();
        }

        let clip = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: WIZARD_WIDTH_DIP,
            bottom: WIZARD_HEIGHT_DIP,
        };
        unsafe {
            self.target
                .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        self.draw_backdrop(state, theme);

        match state.step {
            OnboardingStep::Welcome => self.draw_step_welcome(state, theme),
            OnboardingStep::Hotkey => self.draw_step_hotkey(state, theme),
            OnboardingStep::Appearance => self.draw_step_appearance(state, theme),
            OnboardingStep::Tour => self.draw_step_tour(state, theme),
            OnboardingStep::Ready => self.draw_step_ready(state, theme, confetti),
        }

        if !(state.step == OnboardingStep::Ready && state.celebrating) {
            self.draw_floating_dock(state, theme);
        }

        if state.step == OnboardingStep::Ready && state.celebrating {
            if let Some(burst) = confetti {
                self.draw_confetti(burst);
            }
        }

        unsafe {
            self.target.PopAxisAlignedClip();
            match self.target.EndDraw(None, None) {
                Ok(()) => true,
                Err(err) if err.code() == D2DERR_RECREATE_TARGET_HRESULT => false,
                Err(_) => true,
            }
        }
    }

    /// Floating Raycast-style bottom translucent glass navigation dock (`44 DIP` tall,
    /// inset `8 DIP` from edges): glowing `4px` segmented step bars on the left, subtle
    /// ghost `Skip` in the center, and ghost `Back` + tactile primary CTA on the right.
    fn draw_floating_dock(&mut self, state: &OnboardingState, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;

        let shadow = DipRect::new(
            DOCK_RECT.left,
            DOCK_RECT.top + 3.0,
            DOCK_RECT.right,
            DOCK_RECT.bottom + 5.0,
        );
        self.fill_rounded(
            shadow,
            10.0,
            Color::rgb(0x00, 0x00, 0x00).with_alpha(if is_dark { 0.48 } else { 0.12 }),
        );

        let dock_bg = if is_dark {
            Color::rgb(0xD9, 0xD9, 0xD9).with_alpha(0.055)
        } else {
            Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.88)
        };
        let dock_rim = if is_dark {
            Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.10)
        } else {
            Color::rgb(0x0F, 0x17, 0x2A).with_alpha(0.11)
        };
        self.fill_rounded(DOCK_RECT, 10.0, dock_bg);
        self.stroke_rounded(DOCK_RECT, 10.0, 0.9, dock_rim);
        if is_dark {
            self.draw_top_specular_line(DOCK_RECT, 14.0, 0.12);
        }

        // Left: 5 horizontal `4px`-tall glowing segmented progress bars.
        let active_idx = state.step.index();
        let seg_w = 30.0_f32;
        let seg_h = 4.0_f32;
        let seg_gap = 6.0_f32;
        let seg_top = DOCK_RECT.center_y() - seg_h * 0.5;
        let mut cursor_x = DOCK_RECT.left + 16.0;

        for step in OnboardingStep::ALL {
            let idx = step.index();
            let rect = DipRect::new(cursor_x, seg_top, cursor_x + seg_w, seg_top + seg_h);
            if idx == active_idx {
                self.fill_rounded(
                    rect.expand(3.5),
                    5.5,
                    Self::brand_cyan().with_alpha(if is_dark { 0.34 } else { 0.24 }),
                );
                self.fill_rounded_linear(
                    rect,
                    2.0,
                    (rect.left, rect.top),
                    (rect.right, rect.top),
                    &[(0.0, Self::brand_periwinkle()), (1.0, Self::brand_cyan())],
                );
            } else if idx < active_idx {
                self.fill_rounded(
                    rect,
                    2.0,
                    if is_dark {
                        Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.38)
                    } else {
                        Self::brand_indigo().with_alpha(0.45)
                    },
                );
            } else {
                self.fill_rounded(
                    rect,
                    2.0,
                    if is_dark {
                        Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.14)
                    } else {
                        Color::rgb(0x0F, 0x17, 0x2A).with_alpha(0.14)
                    },
                );
            }
            cursor_x += seg_w + seg_gap;
        }

        // Center: borderless ghost `Skip` action.
        let skip_hovered = state.hovered == Some(HitTarget::Skip);
        if skip_hovered {
            self.fill_rounded(
                SKIP_BTN_RECT,
                7.0,
                if is_dark {
                    Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.08)
                } else {
                    Color::rgb(0x0F, 0x17, 0x2A).with_alpha(0.07)
                },
            );
        }
        let skip_fg = if skip_hovered {
            Self::primary_text(theme)
        } else {
            Self::muted_text(theme)
        };
        let pill_fmt = self.pill_format.clone();
        self.draw_text_in_rect("Skip", &pill_fmt, SKIP_BTN_RECT, skip_fg, true);
        self.draw_focus_ring_if_focused(state, HitTarget::Skip, SKIP_BTN_RECT, 7.0, theme);

        // Right cluster: ghost `Back` (Steps 2..=5) + crisp tactile primary CTA button.
        if state.step != OnboardingStep::Welcome {
            let back_hovered = state.hovered == Some(HitTarget::Back);
            if back_hovered {
                self.fill_rounded(
                    BACK_BTN_RECT,
                    7.0,
                    if is_dark {
                        Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.10)
                    } else {
                        Color::rgb(0x0F, 0x17, 0x2A).with_alpha(0.08)
                    },
                );
            }
            let btn_fmt = self.button_format.clone();
            let fg = if back_hovered {
                Self::primary_text(theme)
            } else {
                Self::muted_text(theme)
            };
            self.draw_text_in_rect("Back", &btn_fmt, BACK_BTN_RECT, fg, true);
            self.draw_focus_ring_if_focused(state, HitTarget::Back, BACK_BTN_RECT, 7.0, theme);
        }

        let cta_hovered = state.hovered == Some(HitTarget::PrimaryCta);
        let (cta_top, cta_bot, cta_fg) = if is_dark {
            if cta_hovered {
                (
                    Color::rgb(0xFF, 0xFF, 0xFF),
                    Color::rgb(0xEE, 0xF1, 0xF7),
                    Color::rgb(0x05, 0x05, 0x05),
                )
            } else {
                (
                    Color::rgb(0xF2, 0xF4, 0xF8),
                    Color::rgb(0xE0, 0xE4, 0xEE),
                    Color::rgb(0x05, 0x05, 0x05),
                )
            }
        } else if cta_hovered {
            (
                Color::rgb(0x1E, 0x22, 0x2E),
                Color::rgb(0x11, 0x13, 0x1A),
                Color::rgb(0xFF, 0xFF, 0xFF),
            )
        } else {
            (
                Color::rgb(0x14, 0x16, 0x1F),
                Color::rgb(0x0A, 0x0B, 0x10),
                Color::rgb(0xFF, 0xFF, 0xFF),
            )
        };
        self.fill_rounded_linear(
            PRIMARY_BTN_RECT,
            7.0,
            (PRIMARY_BTN_RECT.left, PRIMARY_BTN_RECT.top),
            (PRIMARY_BTN_RECT.left, PRIMARY_BTN_RECT.bottom),
            &[(0.0, cta_top), (1.0, cta_bot)],
        );
        if is_dark {
            self.draw_top_specular_line(PRIMARY_BTN_RECT, 6.0, 0.90);
        }
        let btn_fmt = self.button_format.clone();
        self.draw_text_in_rect(
            state.primary_cta_label(),
            &btn_fmt,
            PRIMARY_BTN_RECT,
            cta_fg,
            true,
        );
        self.draw_focus_ring_if_focused(state, HitTarget::PrimaryCta, PRIMARY_BTN_RECT, 7.0, theme);
    }

    /// Renders YAL's sculpted `assets/yal.svg` squircle jewel icon centered at `(cx, cy)`.
    fn draw_yal_squircle_hero(&mut self, cx: f32, cy: f32, size: f32, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;
        let half = size * 0.5;
        let rect = DipRect::new(cx - half, cy - half, cx + half, cy + half);
        let radius = size * (54.0 / 224.0);

        // Wide atmospheric indigo-cyan halo behind the squircle jewel.
        self.fill_radial_glow(
            (cx, cy),
            (size * 1.15, size * 0.95),
            Self::brand_indigo().with_alpha(if is_dark { 0.30 } else { 0.16 }),
            Self::brand_cyan().with_alpha(if is_dark { 0.10 } else { 0.05 }),
            Self::brand_indigo().with_alpha(0.0),
        );

        // Deep layered elevation shadow under squircle.
        let shadow_far = DipRect::new(
            rect.left - 2.0,
            rect.top + 8.0,
            rect.right + 2.0,
            rect.bottom + 14.0,
        );
        self.fill_rounded(
            shadow_far,
            radius + 2.0,
            Color::rgb(0x00, 0x00, 0x00).with_alpha(if is_dark { 0.55 } else { 0.22 }),
        );
        let shadow_near = DipRect::new(rect.left, rect.top + 3.0, rect.right, rect.bottom + 5.0);
        self.fill_rounded(
            shadow_near,
            radius,
            Color::rgb(0x00, 0x00, 0x00).with_alpha(if is_dark { 0.45 } else { 0.16 }),
        );

        // Squircle diagonal deep-space gradient (`#20253E -> #111322`).
        self.fill_rounded_linear(
            rect,
            radius,
            (rect.left, rect.top),
            (rect.right, rect.bottom),
            &[
                (0.0, Color::rgb(0x20, 0x25, 0x3E)),
                (1.0, Color::rgb(0x11, 0x13, 0x22)),
            ],
        );

        // Internal top-right radial indigo bloom (`glow5` in assets/yal.svg).
        let glow_cx = rect.left + size * 0.68;
        let glow_cy = rect.top + size * 0.32;
        if let Some(brush) = self.radial_gradient(
            (glow_cx, glow_cy),
            (size * 0.56, size * 0.56),
            &[
                (0.0, Self::brand_indigo().with_alpha(0.32)),
                (1.0, Self::brand_indigo().with_alpha(0.0)),
            ],
        ) {
            let rr = rect.to_rounded(radius);
            unsafe {
                self.target.FillRoundedRectangle(&rr, &brush);
            }
        }

        // Specular bevel rim (`rim5` in assets/yal.svg).
        self.stroke_rounded_linear(
            rect.expand(-0.8),
            (radius - 0.8).max(4.0),
            1.6,
            (cx, rect.top),
            (cx, rect.bottom),
            &[
                (0.0, Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.32)),
                (0.45, Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.08)),
                (1.0, Color::rgb(0x00, 0x00, 0x00).with_alpha(0.44)),
            ],
        );

        // Crisp `#F1F5F9` open ring + `#818CF8 -> #38BDF8` gradient launch bolt.
        let stroke = self.round_stroke.clone();
        let ring_geo = self.hero_ring.clone();
        let arrow_geo = self.hero_arrow.clone();
        let bolt_grad = self.linear_gradient(
            (-16.0, 16.0),
            (22.0, -22.0),
            &[(0.0, Self::brand_periwinkle()), (1.0, Self::brand_cyan())],
        );

        unsafe {
            self.target.SetTransform(&Matrix3x2::translation(cx, cy));
            if let (Some(arrow), Some(glow)) = (
                arrow_geo.as_ref(),
                self.brush(Self::brand_cyan().with_alpha(0.28)),
            ) {
                self.target
                    .DrawGeometry(arrow, &glow, 10.5, stroke.as_ref());
            }
            if let (Some(ring), Some(brush)) =
                (ring_geo.as_ref(), self.brush(Color::rgb(0xF1, 0xF5, 0xF9)))
            {
                self.target.DrawGeometry(ring, &brush, 5.8, stroke.as_ref());
            }
            if let (Some(arrow), Some(grad)) = (arrow_geo.as_ref(), bolt_grad.as_ref()) {
                self.target.DrawGeometry(arrow, grad, 5.8, stroke.as_ref());
            }
            self.target.SetTransform(&Matrix3x2::identity());
        }
    }

    fn draw_step_welcome(&mut self, _state: &OnboardingState, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;
        let cx = WIZARD_WIDTH_DIP * 0.5;
        let cy = 228.0_f32;

        // Subtle architectural concentric orbital rings radiating from YAL's Launch Ring jewel.
        let ring_col = if is_dark {
            Color::rgb(0xFF, 0xFF, 0xFF)
        } else {
            Color::rgb(0x1E, 0x29, 0x3B)
        };
        for &(r, alpha) in &[(108.0_f32, 0.08_f32), (168.0, 0.045), (236.0, 0.025)] {
            self.stroke_circle(cx, cy, r, 1.0, ring_col.with_alpha(alpha));
        }

        // Monumental `118 × 118` DIP sculpted `assets/yal.svg` glass squircle floating in open dark space.
        self.draw_yal_squircle_hero(cx, cy, 118.0, theme);

        // Lower-anchored editorial cinema typography (no pill-box clutter).
        let title_fmt = self.hero_title_format.clone();
        self.draw_text_in_rect(
            "Welcome to YAL",
            &title_fmt,
            DipRect::new(140.0, 368.0, 900.0, 420.0),
            Self::primary_text(theme),
            true,
        );

        let sub_fmt = self.subtitle_format.clone();
        self.draw_text_in_rect(
            "Your pure-native shortcut to everything on Windows.\nBuilt in Rust + Direct2D — zero WebView2, zero bloat.",
            &sub_fmt,
            DipRect::new(220.0, 428.0, 820.0, 486.0),
            Self::muted_text(theme),
            false,
        );

        let cap_fmt = self.caption_center_format.clone();
        self.draw_text_in_rect(
            "Press Enter or click Get Started to set up in 20 seconds",
            &cap_fmt,
            DipRect::new(240.0, 510.0, 800.0, 536.0),
            Self::muted_text(theme).with_alpha(0.68),
            true,
        );
    }

    fn draw_step_hotkey(&mut self, state: &OnboardingState, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;
        let cx = WIZARD_WIDTH_DIP * 0.5;

        let title_fmt = self.step_title_format.clone();
        self.draw_text_in_rect(
            "Set your launcher hotkey",
            &title_fmt,
            DipRect::new(120.0, 54.0, 920.0, 98.0),
            Self::primary_text(theme),
            true,
        );

        let sub_fmt = self.subtitle_format.clone();
        self.draw_text_in_rect(
            "Press this shortcut anywhere in Windows to open YAL instantaneously.",
            &sub_fmt,
            DipRect::new(160.0, 102.0, 880.0, 134.0),
            Self::muted_text(theme),
            true,
        );

        // Monumental floating `96×96` + `360×96` machined hardware keys on pure obsidian space!
        self.draw_machined_hardware_keys(
            &state.hotkey_label,
            (cx, 286.0),
            840.0,
            state.recording,
            state.recording,
            theme,
        );

        // Compact Raycast-style bottom glass control banner (`520 × 60` DIPs).
        let rec_hovered = state.hovered == Some(HitTarget::RecorderBox);
        let amber = Color::rgb(0xF5, 0x9E, 0x0B);

        if state.recording {
            self.fill_rounded(
                RECORDER_BOX_RECT,
                12.0,
                amber.with_alpha(if is_dark { 0.14 } else { 0.12 }),
            );
            self.stroke_rounded(RECORDER_BOX_RECT, 12.0, 1.4, amber.with_alpha(0.75));
        } else {
            let bg = if rec_hovered {
                if is_dark {
                    Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.085)
                } else {
                    Color::rgb(0xFF, 0xFF, 0xFF)
                }
            } else if is_dark {
                Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.05)
            } else {
                Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.85)
            };
            self.fill_rounded(RECORDER_BOX_RECT, 12.0, bg);
            self.stroke_rounded(
                RECORDER_BOX_RECT,
                12.0,
                1.0,
                Self::card_border_color(theme, false, rec_hovered),
            );
        }

        let left_title = if state.recording {
            "● Recording… Press your shortcut"
        } else {
            "Customize launcher shortcut"
        };
        let left_sub = if state.recording {
            "Chords (Alt+Space, Ctrl+Alt+T) or Double-Tap · Esc to cancel"
        } else {
            "Click Record or press R on your keyboard"
        };
        let left_title_col = if state.recording {
            if is_dark {
                Color::rgb(0xFD, 0xBA, 0x74)
            } else {
                Color::rgb(0xB4, 0x53, 0x09)
            }
        } else {
            Self::primary_text(theme)
        };
        let ct_fmt = self.card_title_format.clone();
        let cs_fmt = self.card_sub_format.clone();
        self.draw_text_in_rect(
            left_title,
            &ct_fmt,
            DipRect::new(
                RECORDER_BOX_RECT.left + 18.0,
                RECORDER_BOX_RECT.top + 11.0,
                RECORDER_BOX_RECT.right - 156.0,
                RECORDER_BOX_RECT.top + 31.0,
            ),
            left_title_col,
            true,
        );
        self.draw_text_in_rect(
            left_sub,
            &cs_fmt,
            DipRect::new(
                RECORDER_BOX_RECT.left + 18.0,
                RECORDER_BOX_RECT.top + 32.0,
                RECORDER_BOX_RECT.right - 156.0,
                RECORDER_BOX_RECT.bottom - 9.0,
            ),
            Self::muted_text(theme),
            true,
        );

        // Right pill button inside control banner.
        let action_pill = DipRect::new(
            RECORDER_BOX_RECT.right - 144.0,
            RECORDER_BOX_RECT.top + 13.0,
            RECORDER_BOX_RECT.right - 14.0,
            RECORDER_BOX_RECT.bottom - 13.0,
        );
        let pill_bg = if state.recording {
            amber.with_alpha(0.24)
        } else if is_dark {
            Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(if rec_hovered { 0.18 } else { 0.12 })
        } else {
            Color::rgb(0x0F, 0x17, 0x2A).with_alpha(if rec_hovered { 0.14 } else { 0.09 })
        };
        self.fill_rounded(action_pill, 8.0, pill_bg);
        let btn_fmt = self.button_format.clone();
        self.draw_text_in_rect(
            if state.recording {
                "Cancel"
            } else {
                "Record Hotkey"
            },
            &btn_fmt,
            action_pill,
            if state.recording {
                left_title_col
            } else {
                Self::primary_text(theme)
            },
            true,
        );

        self.draw_focus_ring_if_focused(
            state,
            HitTarget::RecorderBox,
            RECORDER_BOX_RECT,
            12.0,
            theme,
        );

        // Inline feedback banner (error or warning) beneath control bar.
        if let Some(err) = state.hotkey_error.as_deref() {
            let bg = Color::rgba(0xEF, 0x44, 0x44, 0x1A);
            let border = Color::rgba(0xEF, 0x44, 0x44, 0x68);
            let fg = if is_dark {
                Color::rgb(0xFC, 0xA5, 0xA5)
            } else {
                Color::rgb(0xDC, 0x26, 0x26)
            };
            self.fill_rounded(HOTKEY_BANNER_RECT, 8.0, bg);
            self.stroke_rounded(HOTKEY_BANNER_RECT, 8.0, 1.0, border);
            let pill_fmt = self.pill_format.clone();
            self.draw_text_in_rect(err, &pill_fmt, HOTKEY_BANNER_RECT, fg, true);
        } else if let Some(warn) = state.hotkey_warning.as_deref() {
            let bg = Color::rgba(0xF5, 0x9E, 0x0B, 0x18);
            let border = Color::rgba(0xF5, 0x9E, 0x0B, 0x68);
            let fg = if is_dark {
                Color::rgb(0xFD, 0xBA, 0x74)
            } else {
                Color::rgb(0xB4, 0x53, 0x09)
            };
            self.fill_rounded(HOTKEY_BANNER_RECT, 8.0, bg);
            self.stroke_rounded(HOTKEY_BANNER_RECT, 8.0, 1.0, border);
            let pill_fmt = self.pill_format.clone();
            self.draw_text_in_rect(warn, &pill_fmt, HOTKEY_BANNER_RECT, fg, true);
        }

        // Subtle "Reset to Alt+Space" link when hotkey != "Alt+Space".
        if state.can_reset_hotkey() {
            let reset_hovered = state.hovered == Some(HitTarget::ResetHotkey);
            if reset_hovered {
                self.fill_rounded(
                    RESET_HOTKEY_RECT,
                    7.0,
                    if is_dark {
                        Color::rgba(0xFF, 0xFF, 0xFF, 0x0B)
                    } else {
                        Color::rgba(0x0F, 0x17, 0x2A, 0x08)
                    },
                );
            }
            let fg = if reset_hovered {
                Self::brand_cyan()
            } else {
                Self::muted_text(theme)
            };
            let pill_fmt = self.pill_format.clone();
            self.draw_text_in_rect("Reset to Alt+Space", &pill_fmt, RESET_HOTKEY_RECT, fg, true);
            self.draw_focus_ring_if_focused(
                state,
                HitTarget::ResetHotkey,
                RESET_HOTKEY_RECT,
                7.0,
                theme,
            );
        }
    }

    /// Draws a miniature realistic YAL palette inside a desktop preview thumbnail.
    fn draw_mini_desktop_preview(&mut self, box_rect: DipRect, dark_mode: bool, expanded: bool) {
        let (wp_top, wp_bot) = if dark_mode {
            (Color::rgb(0x16, 0x1B, 0x33), Color::rgb(0x0A, 0x0B, 0x12))
        } else {
            (Color::rgb(0xDC, 0xE7, 0xFC), Color::rgb(0xEF, 0xF3, 0xFB))
        };
        self.fill_rounded_linear(
            box_rect,
            7.0,
            (box_rect.left, box_rect.top),
            (box_rect.right, box_rect.bottom),
            &[(0.0, wp_top), (1.0, wp_bot)],
        );
        self.stroke_rounded(
            box_rect,
            7.0,
            0.9,
            if dark_mode {
                Color::rgba(0xFF, 0xFF, 0xFF, 0x14)
            } else {
                Color::rgba(0x0F, 0x17, 0x2A, 0x14)
            },
        );

        let win_bg = if dark_mode {
            Color::rgb(0x17, 0x18, 0x1F)
        } else {
            Color::rgb(0xFF, 0xFF, 0xFF)
        };
        let win_rim = if dark_mode {
            Color::rgba(0xFF, 0xFF, 0xFF, 0x20)
        } else {
            Color::rgba(0x0F, 0x17, 0x2A, 0x1A)
        };
        let muted = if dark_mode {
            Color::rgba(0xFF, 0xFF, 0xFF, 0x22)
        } else {
            Color::rgba(0x0F, 0x17, 0x2A, 0x18)
        };

        if !expanded {
            let pill = DipRect::new(
                box_rect.left + 12.0,
                box_rect.center_y() - 9.5,
                box_rect.right - 12.0,
                box_rect.center_y() + 9.5,
            );
            self.fill_rounded(
                DipRect::new(pill.left, pill.top + 2.0, pill.right, pill.bottom + 2.5),
                5.5,
                Color::rgb(0x00, 0x00, 0x00).with_alpha(if dark_mode { 0.45 } else { 0.12 }),
            );
            self.fill_rounded(pill, 5.5, win_bg);
            self.stroke_rounded(pill, 5.5, 1.0, win_rim);
            self.fill_circle(pill.left + 8.5, pill.center_y(), 3.0, Self::brand_cyan());
            self.draw_line(
                pill.left + 16.0,
                pill.center_y(),
                pill.right - 14.0,
                pill.center_y(),
                2.0,
                muted,
            );
        } else {
            let win = DipRect::new(
                box_rect.left + 10.0,
                box_rect.top + 8.0,
                box_rect.right - 10.0,
                box_rect.bottom - 8.0,
            );
            self.fill_rounded(
                DipRect::new(win.left, win.top + 2.0, win.right, win.bottom + 2.5),
                6.0,
                Color::rgb(0x00, 0x00, 0x00).with_alpha(if dark_mode { 0.45 } else { 0.12 }),
            );
            self.fill_rounded(win, 6.0, win_bg);
            self.stroke_rounded(win, 6.0, 1.0, win_rim);
            self.fill_circle(win.left + 8.5, win.top + 9.0, 2.6, Self::brand_cyan());
            self.draw_line(
                win.left + 15.0,
                win.top + 9.0,
                win.right - 16.0,
                win.top + 9.0,
                1.8,
                muted,
            );
            self.draw_line(
                win.left + 2.0,
                win.top + 17.0,
                win.right - 2.0,
                win.top + 17.0,
                0.8,
                win_rim,
            );

            let row_colors = [
                Self::brand_periwinkle(),
                Color::rgb(0xF5, 0x9E, 0x0B),
                Color::rgb(0x10, 0xB9, 0x81),
            ];
            for (row_i, &icon_col) in row_colors.iter().enumerate() {
                let ry = win.top + 21.0 + (row_i as f32) * 14.5;
                if ry + 11.0 > win.bottom - 3.0 {
                    break;
                }
                let row_rect = DipRect::new(win.left + 4.0, ry, win.right - 4.0, ry + 11.5);
                if row_i == 0 {
                    self.fill_rounded(
                        row_rect,
                        3.5,
                        Self::brand_indigo().with_alpha(if dark_mode { 0.30 } else { 0.16 }),
                    );
                }
                let icon_box = DipRect::new(
                    row_rect.left + 3.0,
                    row_rect.center_y() - 3.2,
                    row_rect.left + 9.4,
                    row_rect.center_y() + 3.2,
                );
                self.fill_rounded(icon_box, 2.0, icon_col.with_alpha(0.85));
                self.draw_line(
                    row_rect.left + 13.5,
                    row_rect.center_y(),
                    row_rect.right - 10.0 - (row_i as f32) * 9.0,
                    row_rect.center_y(),
                    1.8,
                    if row_i == 0 {
                        if dark_mode {
                            Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.85)
                        } else {
                            Color::rgb(0x1E, 0x29, 0x3B)
                        }
                    } else {
                        muted
                    },
                );
            }
        }
    }

    fn draw_step_appearance(&mut self, state: &OnboardingState, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;

        // Left 40% Editorial Column (`x = 56..392`, vertically centered, left-aligned).
        let sec_fmt = self.section_format.clone();
        self.draw_text_in_rect(
            "APPEARANCE & MODE",
            &sec_fmt,
            DipRect::new(56.0, 178.0, 384.0, 198.0),
            Self::brand_cyan(),
            true,
        );
        let ed_title = self.editorial_title_format.clone();
        self.draw_text_in_rect(
            "Make it feel\nlike home",
            &ed_title,
            DipRect::new(56.0, 204.0, 384.0, 296.0),
            Self::primary_text(theme),
            false,
        );
        let ed_body = self.editorial_body_format.clone();
        self.draw_text_in_rect(
            "Preview pure obsidian dark or crisp daylight live, and choose how YAL opens over your desktop.",
            &ed_body,
            DipRect::new(56.0, 308.0, 378.0, 390.0),
            Self::muted_text(theme),
            false,
        );
        let cs_fmt = self.card_sub_format.clone();
        self.draw_text_in_rect(
            "Keys 1 · 2 · 3 for theme  ·  Tab to switch focus",
            &cs_fmt,
            DipRect::new(56.0, 412.0, 384.0, 434.0),
            Self::muted_text(theme).with_alpha(0.72),
            true,
        );

        // Right 60% Studio Panel — Top Row: 3 Tall Appearance Scene Cards.
        let appearances = [
            (
                OnboardingAppearance::System,
                "System",
                "Follows Windows",
                "1",
            ),
            (OnboardingAppearance::Dark, "Dark", "Pure obsidian", "2"),
            (OnboardingAppearance::Light, "Light", "Crisp daylight", "3"),
        ];

        for ((variant, title, caption, key_hint), &rect) in
            appearances.iter().zip(APPEARANCE_CARD_RECTS.iter())
        {
            let target = HitTarget::AppearanceCard(*variant);
            let selected = state.appearance == *variant;
            let hovered = state.hovered == Some(target);

            self.draw_glass_card(rect, 14.0, selected, hovered, theme);

            let thumb = DipRect::new(
                rect.left + 12.0,
                rect.top + 12.0,
                rect.right - 12.0,
                rect.bottom - 62.0,
            );
            match variant {
                OnboardingAppearance::Dark => self.draw_mini_desktop_preview(thumb, true, true),
                OnboardingAppearance::Light => self.draw_mini_desktop_preview(thumb, false, true),
                OnboardingAppearance::System => {
                    self.draw_mini_desktop_preview(thumb, true, true);
                    let right_clip = D2D_RECT_F {
                        left: thumb.center_x(),
                        top: thumb.top,
                        right: thumb.right + 1.0,
                        bottom: thumb.bottom + 1.0,
                    };
                    unsafe {
                        self.target
                            .PushAxisAlignedClip(&right_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    }
                    self.draw_mini_desktop_preview(thumb, false, true);
                    unsafe {
                        self.target.PopAxisAlignedClip();
                    }
                    self.draw_line(
                        thumb.center_x(),
                        thumb.top + 2.0,
                        thumb.center_x(),
                        thumb.bottom - 2.0,
                        1.0,
                        Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.35),
                    );
                }
            }

            let ct_fmt = self.card_title_format.clone();
            self.draw_text_in_rect(
                title,
                &ct_fmt,
                DipRect::new(
                    rect.left + 14.0,
                    rect.bottom - 52.0,
                    rect.right - 56.0,
                    rect.bottom - 32.0,
                ),
                Self::primary_text(theme),
                true,
            );
            self.draw_text_in_rect(
                caption,
                &cs_fmt,
                DipRect::new(
                    rect.left + 14.0,
                    rect.bottom - 32.0,
                    rect.right - 56.0,
                    rect.bottom - 13.0,
                ),
                Self::muted_text(theme),
                true,
            );

            let key_rect = DipRect::new(
                rect.right - 34.0,
                rect.bottom - 44.0,
                rect.right - 14.0,
                rect.bottom - 24.0,
            );
            let key_bg = if is_dark {
                Color::rgba(0xFF, 0xFF, 0xFF, 0x0C)
            } else {
                Color::rgba(0x0F, 0x17, 0x2A, 0x08)
            };
            self.fill_rounded(key_rect, 5.0, key_bg);
            self.stroke_rounded(key_rect, 5.0, 0.9, Self::hairline_border(theme));
            let kc_fmt = self.keycap_sm_format.clone();
            self.draw_text_in_rect(key_hint, &kc_fmt, key_rect, Self::muted_text(theme), true);

            if selected {
                self.draw_check_badge(
                    rect.right - 22.0,
                    rect.top + 22.0,
                    9.0,
                    Self::brand_periwinkle(),
                    Color::rgb(0xFF, 0xFF, 0xFF),
                );
            }

            self.draw_focus_ring_if_focused(state, target, rect, 14.0, theme);
        }

        // Right 60% Studio Panel — Bottom Row: 2 Wide Window Mode Cards.
        let modes = [
            (
                OnboardingWindowMode::Compact,
                "Compact",
                "Minimal floating search bar that unfolds as you type.",
            ),
            (
                OnboardingWindowMode::Expanded,
                "Expanded",
                "Full palette showing pinned & recent apps immediately.",
            ),
        ];

        for ((mode, title, desc), &rect) in modes.iter().zip(WINDOW_MODE_CARD_RECTS.iter()) {
            let target = HitTarget::WindowModeCard(*mode);
            let selected = state.window_mode == *mode;
            let hovered = state.hovered == Some(target);

            self.draw_glass_card(rect, 14.0, selected, hovered, theme);

            let preview_box = DipRect::new(
                rect.left + 14.0,
                rect.top + 14.0,
                rect.right - 14.0,
                rect.bottom - 76.0,
            );
            self.draw_mini_desktop_preview(
                preview_box,
                is_dark,
                *mode == OnboardingWindowMode::Expanded,
            );

            if selected {
                self.draw_check_badge(
                    rect.right - 24.0,
                    rect.top + 24.0,
                    9.0,
                    Self::brand_periwinkle(),
                    Color::rgb(0xFF, 0xFF, 0xFF),
                );
            }

            let ct_fmt = self.card_title_format.clone();
            self.draw_text_in_rect(
                title,
                &ct_fmt,
                DipRect::new(
                    rect.left + 16.0,
                    rect.bottom - 66.0,
                    rect.right - 16.0,
                    rect.bottom - 44.0,
                ),
                Self::primary_text(theme),
                true,
            );
            let csw_fmt = self.card_sub_wrap_format.clone();
            self.draw_text_in_rect(
                desc,
                &csw_fmt,
                DipRect::new(
                    rect.left + 16.0,
                    rect.bottom - 44.0,
                    rect.right - 16.0,
                    rect.bottom - 10.0,
                ),
                Self::muted_text(theme),
                false,
            );

            self.draw_focus_ring_if_focused(state, target, rect, 14.0, theme);
        }
    }

    /// Hand-drawn live Direct2D miniature UI vignette rendered inside each Step 4 Bento card.
    fn draw_tour_vignette(&mut self, idx: usize, area: DipRect, accent: Color, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;
        let panel_bg = if is_dark {
            Color::rgb(0x0B, 0x0C, 0x10)
        } else {
            Color::rgb(0xF1, 0xF4, 0xFA)
        };
        let surface = if is_dark {
            Color::rgb(0x16, 0x18, 0x20)
        } else {
            Color::rgb(0xFF, 0xFF, 0xFF)
        };
        let muted = if is_dark {
            Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.18)
        } else {
            Color::rgb(0x0F, 0x17, 0x2A).with_alpha(0.16)
        };
        let rim = Self::hairline_border(theme);

        self.fill_rounded(area, 8.0, panel_bg);
        self.stroke_rounded(area, 8.0, 0.8, rim);

        match idx {
            0 => {
                // Clipboard History: mini split-view list (left) + preview card (right)
                let split_x = area.left + area.width() * 0.44;
                self.draw_line(
                    split_x,
                    area.top + 6.0,
                    split_x,
                    area.bottom - 6.0,
                    0.8,
                    rim,
                );
                for r in 0..3 {
                    let y = area.top + 10.0 + (r as f32) * 20.0;
                    let row = DipRect::new(area.left + 8.0, y, split_x - 7.0, y + 16.0);
                    if r == 0 {
                        self.fill_rounded(row, 4.0, accent.with_alpha(0.24));
                    }
                    self.fill_rounded(
                        DipRect::new(
                            row.left + 4.0,
                            row.top + 4.0,
                            row.left + 12.0,
                            row.bottom - 4.0,
                        ),
                        2.0,
                        if r == 0 { accent } else { muted },
                    );
                    self.draw_line(
                        row.left + 17.0,
                        row.center_y(),
                        row.right - 8.0 - (r as f32) * 8.0,
                        row.center_y(),
                        2.0,
                        if r == 0 {
                            Self::primary_text(theme).with_alpha(0.8)
                        } else {
                            muted
                        },
                    );
                }
                // Right preview lines + scrollbar
                let pv = DipRect::new(
                    split_x + 8.0,
                    area.top + 10.0,
                    area.right - 10.0,
                    area.bottom - 10.0,
                );
                self.fill_rounded(pv, 5.0, surface);
                self.fill_rounded(
                    DipRect::new(pv.left + 8.0, pv.top + 8.0, pv.right - 22.0, pv.top + 18.0),
                    2.5,
                    accent.with_alpha(0.32),
                );
                for ln in 0..3 {
                    let ly = pv.top + 25.0 + (ln as f32) * 10.0;
                    self.draw_line(
                        pv.left + 8.0,
                        ly,
                        pv.right - 18.0 - (ln as f32) * 14.0,
                        ly,
                        2.0,
                        muted,
                    );
                }
                self.fill_rounded(
                    DipRect::new(pv.right - 5.0, pv.top + 8.0, pv.right - 2.5, pv.top + 32.0),
                    1.2,
                    muted,
                );
            }
            1 => {
                // Screen OCR & QR: dimmed crop + glowing amber cutout + crisp mini 5x5 QR matrix!
                let crop = DipRect::new(
                    area.left + 14.0,
                    area.top + 12.0,
                    area.right - 86.0,
                    area.bottom - 12.0,
                );
                self.fill_rounded(crop, 5.0, accent.with_alpha(0.10));
                self.stroke_rounded(crop, 5.0, 1.3, accent.with_alpha(0.85));
                for ln in 0..3 {
                    let ly = crop.top + 14.0 + (ln as f32) * 13.0;
                    self.draw_line(
                        crop.left + 10.0,
                        ly,
                        crop.right - 12.0 - (ln as f32) * 18.0,
                        ly,
                        2.4,
                        Self::primary_text(theme).with_alpha(0.75),
                    );
                }
                // Mini QR code matrix on right
                let qr = DipRect::new(
                    area.right - 72.0,
                    area.top + 13.0,
                    area.right - 16.0,
                    area.top + 69.0,
                );
                self.fill_rounded(qr, 5.0, Color::rgb(0xFF, 0xFF, 0xFF));
                let fg = Color::rgb(0x11, 0x13, 0x1A);
                let cell = 7.0_f32;
                let ox = qr.left + 7.0;
                let oy = qr.top + 7.0;
                // 3 QR finder squares + inner data modules
                for &(fx, fy) in &[(0.0, 0.0), (4.0, 0.0), (0.0, 4.0)] {
                    self.stroke_rounded(
                        DipRect::new(
                            ox + fx * cell,
                            oy + fy * cell,
                            ox + (fx + 2.0) * cell,
                            oy + (fy + 2.0) * cell,
                        ),
                        1.0,
                        1.8,
                        fg,
                    );
                }
                for &(mx, my) in &[(2.5, 2.5), (3.5, 3.5), (4.5, 4.5), (2.5, 4.5), (4.5, 2.5)] {
                    self.fill_rounded(
                        DipRect::new(
                            ox + mx * cell,
                            oy + my * cell,
                            ox + (mx + 0.85) * cell,
                            oy + (my + 0.85) * cell,
                        ),
                        0.8,
                        fg,
                    );
                }
            }
            2 => {
                // Color Picker: mini circular pixel-grid magnifier loupe + 5-step color ramp!
                let lcx = area.left + 44.0;
                let lcy = area.center_y();
                let lr = 27.0_f32;
                self.fill_circle(lcx, lcy, lr, surface);
                // Crisp 3x3 magnified pixels inside loupe
                let px_cols = [
                    Color::rgb(0x3B, 0x82, 0xF6),
                    Color::rgb(0x63, 0x66, 0xF1),
                    Color::rgb(0xA8, 0x55, 0xF7),
                    Color::rgb(0x38, 0xBD, 0xF8),
                    accent,
                    Color::rgb(0xF4, 0x3F, 0x5E),
                    Color::rgb(0x10, 0xB9, 0x81),
                    Color::rgb(0xF5, 0x9E, 0x0B),
                    Color::rgb(0xEC, 0x48, 0x99),
                ];
                let step = 11.0_f32;
                for r in 0..3 {
                    for c in 0..3 {
                        let px_r = DipRect::new(
                            lcx - 16.5 + (c as f32) * step,
                            lcy - 16.5 + (r as f32) * step,
                            lcx - 16.5 + ((c + 1) as f32) * step - 1.0,
                            lcy - 16.5 + ((r + 1) as f32) * step - 1.0,
                        );
                        self.fill_rounded(px_r, 1.5, px_cols[r * 3 + c]);
                    }
                }
                self.stroke_rounded(
                    DipRect::new(lcx - 5.5, lcy - 5.5, lcx + 5.5, lcy + 5.5),
                    1.0,
                    1.5,
                    Color::rgb(0xFF, 0xFF, 0xFF),
                );
                self.stroke_circle(lcx, lcy, lr, 2.0, accent.with_alpha(0.85));

                // Right side: mini `#EC4899` badge + 5-step shade ramp
                let badge = DipRect::new(
                    area.left + 84.0,
                    area.top + 14.0,
                    area.right - 14.0,
                    area.top + 38.0,
                );
                self.fill_rounded(badge, 5.0, surface);
                self.fill_rounded(
                    DipRect::new(
                        badge.left + 6.0,
                        badge.top + 5.0,
                        badge.left + 20.0,
                        badge.bottom - 5.0,
                    ),
                    3.0,
                    accent,
                );
                let sm = self.keycap_sm_format.clone();
                self.draw_text_in_rect(
                    "#EC4899 · OKLCH",
                    &sm,
                    DipRect::new(
                        badge.left + 24.0,
                        badge.top,
                        badge.right - 6.0,
                        badge.bottom,
                    ),
                    Self::primary_text(theme),
                    true,
                );
                let ramp = [
                    Color::rgb(0xFC, 0xE7, 0xF3),
                    Color::rgb(0xF9, 0xA8, 0xD4),
                    accent,
                    Color::rgb(0xBE, 0x18, 0x5D),
                    Color::rgb(0x83, 0x18, 0x43),
                ];
                let sw_w = ((area.right - 14.0 - (area.left + 84.0)) - 16.0) / 5.0;
                for (i, &c) in ramp.iter().enumerate() {
                    let sx = area.left + 84.0 + (i as f32) * (sw_w + 4.0);
                    self.fill_rounded(
                        DipRect::new(sx, area.top + 46.0, sx + sw_w, area.bottom - 12.0),
                        4.0,
                        c,
                    );
                }
            }
            3 => {
                // Calculator & Units: mini Raycast-style split hero card (`10kg + 500g` -> `10,500 g`)
                let card = DipRect::new(
                    area.left + 12.0,
                    area.top + 12.0,
                    area.right - 12.0,
                    area.bottom - 12.0,
                );
                self.fill_rounded(card, 7.0, surface);
                self.stroke_rounded(card, 7.0, 0.9, rim);
                let mid = card.center_x();
                self.draw_line(mid, card.top + 10.0, mid, card.bottom - 10.0, 0.8, rim);
                let pill_f = self.pill_format.clone();
                let btn_f = self.button_format.clone();
                self.draw_text_in_rect(
                    "10kg + 500g",
                    &pill_f,
                    DipRect::new(
                        card.left + 4.0,
                        card.top + 6.0,
                        mid - 4.0,
                        card.bottom - 6.0,
                    ),
                    Self::muted_text(theme),
                    true,
                );
                self.draw_text_in_rect(
                    "10,500 g",
                    &btn_f,
                    DipRect::new(
                        mid + 4.0,
                        card.top + 6.0,
                        card.right - 4.0,
                        card.bottom - 6.0,
                    ),
                    accent,
                    true,
                );
            }
            4 => {
                // Files & Snippets: mini FTS5 file rows + glowing `!sig` snippet expansion badge
                let rows = [
                    (Color::rgb(0xF5, 0x9E, 0x0B), "projects / yal"),
                    (Self::brand_cyan(), "README.md"),
                ];
                let cs_f = self.card_sub_format.clone();
                for (i, &(icol, label)) in rows.iter().enumerate() {
                    let y = area.top + 10.0 + (i as f32) * 21.0;
                    let rr = DipRect::new(area.left + 10.0, y, area.right - 10.0, y + 17.0);
                    if i == 0 {
                        self.fill_rounded(rr, 4.0, surface);
                    }
                    self.fill_rounded(
                        DipRect::new(rr.left + 5.0, rr.top + 4.0, rr.left + 14.0, rr.bottom - 4.0),
                        2.0,
                        icol,
                    );
                    self.draw_text_in_rect(
                        label,
                        &cs_f,
                        DipRect::new(rr.left + 20.0, rr.top, rr.right - 8.0, rr.bottom),
                        Self::primary_text(theme).with_alpha(0.85),
                        true,
                    );
                }
                let snip = DipRect::new(
                    area.left + 10.0,
                    area.bottom - 26.0,
                    area.right - 10.0,
                    area.bottom - 8.0,
                );
                self.fill_rounded(snip, 4.5, accent.with_alpha(0.18));
                self.stroke_rounded(snip, 4.5, 0.8, accent.with_alpha(0.45));
                let sm = self.keycap_sm_format.clone();
                self.draw_text_in_rect("!sig  →  Thanks & best regards!", &sm, snip, accent, true);
            }
            _ => {
                // Window Manager: mini monitor frame with snapped luminous left/right tiled panes
                let mon = DipRect::new(
                    area.left + 18.0,
                    area.top + 10.0,
                    area.right - 18.0,
                    area.bottom - 10.0,
                );
                self.fill_rounded(mon, 6.0, surface);
                self.stroke_rounded(mon, 6.0, 1.0, rim);
                let left_pane = DipRect::new(
                    mon.left + 6.0,
                    mon.top + 6.0,
                    mon.center_x() - 3.0,
                    mon.bottom - 6.0,
                );
                let right_top = DipRect::new(
                    mon.center_x() + 3.0,
                    mon.top + 6.0,
                    mon.right - 6.0,
                    mon.center_y() - 2.0,
                );
                let right_bot = DipRect::new(
                    mon.center_x() + 3.0,
                    mon.center_y() + 2.0,
                    mon.right - 6.0,
                    mon.bottom - 6.0,
                );
                self.fill_rounded(left_pane, 4.0, accent.with_alpha(0.24));
                self.stroke_rounded(left_pane, 4.0, 1.1, accent.with_alpha(0.75));
                self.fill_rounded(right_top, 4.0, muted.with_alpha(0.55));
                self.fill_rounded(right_bot, 4.0, muted.with_alpha(0.35));
            }
        }
    }

    fn draw_step_tour(&mut self, state: &OnboardingState, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;

        // Left 40% Editorial Column (`x = 56..388`, vertically balanced with Launch-at-Login switch below).
        let sec_fmt = self.section_format.clone();
        self.draw_text_in_rect(
            "BUILT-IN POWER TOOLS",
            &sec_fmt,
            DipRect::new(56.0, 134.0, 384.0, 154.0),
            Self::brand_cyan(),
            true,
        );
        let ed_title = self.editorial_title_format.clone();
        self.draw_text_in_rect(
            "Everything built\nright in",
            &ed_title,
            DipRect::new(56.0, 160.0, 384.0, 252.0),
            Self::primary_text(theme),
            false,
        );
        let ed_body = self.editorial_body_format.clone();
        self.draw_text_in_rect(
            "No browser runtimes or plugin setup required. Your daily clipboard, OCR, color, math, file & window tools live one shortcut away.",
            &ed_body,
            DipRect::new(56.0, 264.0, 380.0, 362.0),
            Self::muted_text(theme),
            false,
        );

        // Spacious Launch-at-Login studio switch card in left column.
        let portable = state.config.portable_mode;
        let strip_hovered = !portable && state.hovered == Some(HitTarget::LaunchAtLogin);
        self.draw_glass_card(LAUNCH_AT_LOGIN_RECT, 13.0, false, strip_hovered, theme);

        let ct_fmt = self.card_title_format.clone();
        let cs_fmt = self.card_sub_format.clone();
        let label_fg = if portable {
            Self::muted_text(theme)
        } else {
            Self::primary_text(theme)
        };
        self.draw_text_in_rect(
            "Launch at Login",
            &ct_fmt,
            DipRect::new(
                LAUNCH_AT_LOGIN_RECT.left + 16.0,
                LAUNCH_AT_LOGIN_RECT.top + 13.0,
                LAUNCH_AT_LOGIN_RECT.right - 82.0,
                LAUNCH_AT_LOGIN_RECT.top + 34.0,
            ),
            label_fg,
            true,
        );
        self.draw_text_in_rect(
            if portable {
                "Portable mode — disabled"
            } else {
                "Start hidden in tray · Space to toggle"
            },
            &cs_fmt,
            DipRect::new(
                LAUNCH_AT_LOGIN_RECT.left + 16.0,
                LAUNCH_AT_LOGIN_RECT.top + 35.0,
                LAUNCH_AT_LOGIN_RECT.right - 82.0,
                LAUNCH_AT_LOGIN_RECT.bottom - 11.0,
            ),
            Self::muted_text(theme),
            true,
        );

        // Tactile `52 × 26` DIP Raycast pill toggle switch.
        let track_w = 50.0_f32;
        let track_h = 26.0_f32;
        let track = DipRect::new(
            LAUNCH_AT_LOGIN_RECT.right - 16.0 - track_w,
            LAUNCH_AT_LOGIN_RECT.center_y() - track_h * 0.5,
            LAUNCH_AT_LOGIN_RECT.right - 16.0,
            LAUNCH_AT_LOGIN_RECT.center_y() + track_h * 0.5,
        );
        let toggle_on = !portable && state.launch_at_login;
        if toggle_on {
            self.fill_rounded_linear(
                track,
                track_h * 0.5,
                (track.left, track.top),
                (track.right, track.bottom),
                &[(0.0, Self::brand_indigo()), (1.0, Self::brand_cyan())],
            );
        } else {
            let off_bg = if is_dark {
                Color::rgba(0xFF, 0xFF, 0xFF, 0x16)
            } else {
                Color::rgba(0x0F, 0x17, 0x2A, 0x18)
            };
            self.fill_rounded(track, track_h * 0.5, off_bg);
            self.stroke_rounded(track, track_h * 0.5, 1.0, Self::hairline_border(theme));
        }
        let knob_r = 9.5_f32;
        let knob_cx = if toggle_on {
            track.right - knob_r - 3.5
        } else {
            track.left + knob_r + 3.5
        };
        let knob_cy = track.center_y();
        self.fill_circle(
            knob_cx,
            knob_cy + 1.0,
            knob_r,
            Color::rgb(0x00, 0x00, 0x00).with_alpha(0.28),
        );
        self.fill_circle(
            knob_cx,
            knob_cy,
            knob_r,
            if portable {
                Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.45)
            } else {
                Color::rgb(0xFF, 0xFF, 0xFF)
            },
        );
        if !portable {
            self.draw_focus_ring_if_focused(
                state,
                HitTarget::LaunchAtLogin,
                LAUNCH_AT_LOGIN_RECT,
                13.0,
                theme,
            );
        }

        // Right 60% 2×3 Bento Feature Showcase Grid with live Direct2D miniature UI vignettes!
        let fallback_items;
        let items: &[TourFeatureItem] = if state.config.tour_items.is_empty() {
            fallback_items = default_tour_items(&state.hotkey_label);
            &fallback_items
        } else {
            &state.config.tour_items
        };

        for (idx, (item, &card)) in items.iter().take(6).zip(TOUR_GRID_RECTS.iter()).enumerate() {
            self.draw_glass_card(card, 13.0, false, false, theme);

            // Soft top radial accent tint inside each bento card.
            if let Some(brush) = self.radial_gradient(
                (card.left + 32.0, card.top + 22.0),
                (120.0, 82.0),
                &[
                    (
                        0.0,
                        item.accent.with_alpha(if is_dark { 0.14 } else { 0.08 }),
                    ),
                    (1.0, item.accent.with_alpha(0.0)),
                ],
            ) {
                let rr = card.to_rounded(13.0);
                unsafe {
                    self.target.FillRoundedRectangle(&rr, &brush);
                }
            }

            // Header row: tinted squircle vector icon + title + right-aligned live shortcut keycaps.
            let badge = DipRect::new(
                card.left + 12.0,
                card.top + 12.0,
                card.left + 38.0,
                card.top + 38.0,
            );
            self.fill_rounded_linear(
                badge,
                7.5,
                (badge.left, badge.top),
                (badge.right, badge.bottom),
                &[
                    (
                        0.0,
                        item.accent.with_alpha(if is_dark { 0.24 } else { 0.16 }),
                    ),
                    (
                        1.0,
                        item.accent.with_alpha(if is_dark { 0.10 } else { 0.07 }),
                    ),
                ],
            );
            self.stroke_rounded(badge, 7.5, 0.9, item.accent.with_alpha(0.45));
            self.draw_tour_vector_icon(idx, badge, item.accent);

            self.draw_text_in_rect(
                &item.title,
                &ct_fmt,
                DipRect::new(
                    card.left + 46.0,
                    card.top + 13.0,
                    card.right - 92.0,
                    card.top + 37.0,
                ),
                Self::primary_text(theme),
                true,
            );
            self.draw_mini_keycaps_right(&item.shortcut, card.right - 12.0, card.top + 25.0, theme);

            self.draw_text_in_rect(
                &item.subtitle,
                &cs_fmt,
                DipRect::new(
                    card.left + 12.0,
                    card.top + 43.0,
                    card.right - 12.0,
                    card.top + 61.0,
                ),
                Self::muted_text(theme),
                true,
            );

            // Live miniature Direct2D UI vignette filling the lower half of the bento card!
            let vignette = DipRect::new(
                card.left + 12.0,
                card.top + 66.0,
                card.right - 12.0,
                card.bottom - 12.0,
            );
            self.draw_tour_vignette(idx, vignette, item.accent, theme);
        }
    }

    fn draw_step_ready(
        &mut self,
        state: &OnboardingState,
        theme: &Theme,
        confetti: Option<&ConfettiBurst>,
    ) {
        let is_dark = theme.appearance == Appearance::Dark;
        let cx = WIZARD_WIDTH_DIP * 0.5;

        if state.celebrating {
            let elapsed = confetti.map_or(0.5, |b| b.elapsed);
            let badge_alpha = confetti.map_or(1.0, ConfettiBurst::badge_opacity);
            let cy = 266.0_f32;

            // Expanding celebratory shockwave ring flash across the 1040×640 cinema stage.
            if elapsed < 0.55 && state.config.animations_enabled {
                let t = (elapsed / 0.55).clamp(0.0, 1.0);
                let ring_r = 42.0 + t * 230.0;
                let ring_alpha = (1.0 - t).powi(2) * 0.55;
                self.stroke_circle(
                    cx,
                    cy,
                    ring_r,
                    2.6 * (1.0 - t * 0.6),
                    Self::brand_cyan().with_alpha(ring_alpha),
                );
            }

            if badge_alpha > 0.01 {
                let emerald = Color::rgb(0x10, 0xB9, 0x81);
                self.fill_radial_glow(
                    (cx, cy),
                    (160.0, 160.0),
                    emerald.with_alpha(0.30 * badge_alpha),
                    Self::brand_cyan().with_alpha(0.11 * badge_alpha),
                    emerald.with_alpha(0.0),
                );
                if let Some(brush) = self.linear_gradient(
                    (cx - 42.0, cy - 42.0),
                    (cx + 42.0, cy + 42.0),
                    &[
                        (0.0, emerald.with_alpha(badge_alpha)),
                        (1.0, Self::brand_cyan().with_alpha(badge_alpha)),
                    ],
                ) {
                    let ellipse = D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: cy },
                        radiusX: 42.0,
                        radiusY: 42.0,
                    };
                    unsafe {
                        self.target.FillEllipse(&ellipse, &brush);
                    }
                }
                self.stroke_circle(
                    cx,
                    cy,
                    42.0,
                    1.6,
                    Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.38 * badge_alpha),
                );
                let check_col = Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(badge_alpha);
                self.draw_line(cx - 14.0, cy + 1.0, cx - 3.5, cy + 12.0, 4.2, check_col);
                self.draw_line(cx - 3.5, cy + 12.0, cx + 16.0, cy - 11.0, 4.2, check_col);

                let hero_fmt = self.hero_title_format.clone();
                self.draw_text_in_rect(
                    "You're all set!",
                    &hero_fmt,
                    DipRect::new(160.0, 338.0, 880.0, 392.0),
                    Self::primary_text(theme).with_alpha(badge_alpha),
                    true,
                );
                let sub_fmt = self.subtitle_format.clone();
                self.draw_text_in_rect(
                    "Launching YAL…",
                    &sub_fmt,
                    DipRect::new(220.0, 398.0, 820.0, 432.0),
                    Self::muted_text(theme).with_alpha(badge_alpha),
                    true,
                );
            }
            return;
        }

        let title_fmt = self.step_title_format.clone();
        self.draw_text_in_rect(
            "You're ready to fly",
            &title_fmt,
            DipRect::new(140.0, 68.0, 900.0, 114.0),
            Self::primary_text(theme),
            true,
        );

        let sub_text = if state.config.hotkey_service_available {
            "Press your assigned shortcut to celebrate and launch YAL."
        } else {
            "Global hotkey hook is unavailable — click Open YAL below to launch."
        };
        let sub_fmt = self.subtitle_format.clone();
        self.draw_text_in_rect(
            sub_text,
            &sub_fmt,
            DipRect::new(160.0, 118.0, 880.0, 150.0),
            Self::muted_text(theme),
            true,
        );

        // Monumental floating `96×96` + `360×96` machined hardware keys on open obsidian space (zero enclosing box!).
        self.draw_machined_hardware_keys(
            &state.hotkey_label,
            (cx, 314.0),
            840.0,
            false,
            false,
            theme,
        );

        let hint = if state.config.hotkey_service_available {
            format!("● Listening for {}…", state.hotkey_label)
        } else {
            "Ready to launch — click Open YAL below".to_string()
        };
        let pill_fmt = self.pill_format.clone();
        self.draw_text_in_rect(
            &hint,
            &pill_fmt,
            DipRect::new(240.0, 426.0, 800.0, 454.0),
            if is_dark {
                Self::brand_cyan()
            } else {
                Self::brand_indigo()
            },
            true,
        );

        let cap_fmt = self.caption_center_format.clone();
        self.draw_text_in_rect(
            "Or press Enter / click Open YAL in the bar below",
            &cap_fmt,
            DipRect::new(240.0, 462.0, 800.0, 488.0),
            Self::muted_text(theme).with_alpha(0.75),
            true,
        );
    }

    fn draw_confetti(&mut self, burst: &ConfettiBurst) {
        if !burst.animations_enabled || burst.particles.is_empty() {
            return;
        }

        for p in &burst.particles {
            if p.alpha <= 0.01 {
                continue;
            }
            let col = p.color.with_alpha(p.alpha);
            let Some(brush) = self.brush(col) else {
                continue;
            };

            if p.is_circle {
                let r = p.width * 0.52;
                let ellipse = D2D1_ELLIPSE {
                    point: Vector2 { X: p.x, Y: p.y },
                    radiusX: r,
                    radiusY: r,
                };
                unsafe {
                    self.target.FillEllipse(&ellipse, &brush);
                }
            } else {
                // Perspective 3D ribbon flutter (oscillating ribbon thickness from spin angle).
                let flutter = (p.angle * 1.7).cos().abs().clamp(0.32, 1.0);
                let hw = p.width * 0.55;
                let hh = (p.height * 0.55) * flutter;
                let (sin, cos) = p.angle.sin_cos();
                let transform = Matrix3x2 {
                    M11: cos,
                    M12: sin,
                    M21: -sin,
                    M22: cos,
                    M31: p.x - p.x * cos + p.y * sin,
                    M32: p.y - p.x * sin - p.y * cos,
                };
                let rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: p.x - hw,
                        top: p.y - hh,
                        right: p.x + hw,
                        bottom: p.y + hh,
                    },
                    radiusX: 1.8,
                    radiusY: 1.8,
                };
                unsafe {
                    self.target.SetTransform(&transform);
                    self.target.FillRoundedRectangle(&rr, &brush);
                    self.target.SetTransform(&Matrix3x2::identity());
                }
            }
        }
    }
}

pub fn default_tour_items(hotkey_label: &str) -> Vec<TourFeatureItem> {
    vec![
        TourFeatureItem {
            title: "App & File Search".to_string(),
            subtitle: "Instant fuzzy launch".to_string(),
            shortcut: hotkey_label.to_string(),
            accent: Color::rgb(0x4F, 0xA3, 0xF8),
            glyph: "⚡".to_string(),
        },
        TourFeatureItem {
            title: "Clipboard History".to_string(),
            subtitle: "Text, images & pin".to_string(),
            shortcut: "Ctrl+Shift+V".to_string(),
            accent: Color::rgb(0xA7, 0x8B, 0xFA),
            glyph: "📋".to_string(),
        },
        TourFeatureItem {
            title: "Snippets & Macros".to_string(),
            subtitle: "Dynamic placeholders".to_string(),
            shortcut: "Ctrl+Shift+S".to_string(),
            accent: Color::rgb(0x10, 0xB9, 0x81),
            glyph: "✨".to_string(),
        },
        TourFeatureItem {
            title: "Calculator & Dates".to_string(),
            subtitle: "Math, units & timezones".to_string(),
            shortcut: "2 + 2".to_string(),
            accent: Color::rgb(0xF5, 0x9E, 0x0B),
            glyph: "∑".to_string(),
        },
        TourFeatureItem {
            title: "Window Snapper".to_string(),
            subtitle: "Halves, thirds & center".to_string(),
            shortcut: "Ctrl+Alt+←".to_string(),
            accent: Color::rgb(0x38, 0xBD, 0xF8),
            glyph: "⊞".to_string(),
        },
        TourFeatureItem {
            title: "Screen OCR & Color".to_string(),
            subtitle: "Extract text & HEX".to_string(),
            shortcut: "Ctrl+Shift+O".to_string(),
            accent: Color::rgb(0xFF, 0x6B, 0x6B),
            glyph: "⌖".to_string(),
        },
    ]
}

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

// ============================================================================
// Pure Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_config() -> OnboardingConfig {
        OnboardingConfig {
            hotkey_label: "Alt+Space".to_string(),
            appearance: OnboardingAppearance::System,
            window_mode: OnboardingWindowMode::Compact,
            launch_at_login: false,
            portable_mode: false,
            animations_enabled: true,
            hotkey_service_available: true,
            tour_items: default_tour_items("Alt+Space"),
            is_replay: false,
        }
    }

    #[test]
    fn keycap_tokenization_splits_chords_and_preserves_tap_phrases() {
        assert_eq!(
            shortcut_keycap_tokens("Alt+Space"),
            vec!["Alt".to_string(), "Space".to_string()]
        );
        assert_eq!(
            shortcut_keycap_tokens("Double-Tap Ctrl"),
            vec!["Double-Tap Ctrl".to_string()]
        );
        assert_eq!(
            shortcut_keycap_tokens("Ctrl+Alt+T"),
            vec!["Ctrl".to_string(), "Alt".to_string(), "T".to_string()]
        );
        assert_eq!(
            shortcut_keycap_tokens("Double Alt"),
            vec!["Double Alt".to_string()]
        );
        assert_eq!(
            shortcut_keycap_tokens("Disabled"),
            vec!["Disabled".to_string()]
        );
    }

    #[test]
    fn onboarding_state_step_transitions_and_dirty_flag_tracking() {
        let mut state = OnboardingState::new(sample_config());
        assert_eq!(state.step, OnboardingStep::Welcome);
        assert_eq!(state.step.number(), 1);
        assert_eq!(state.primary_cta_label(), "Get Started →");
        assert_eq!(state.previous_step(), None);

        // Advance through all 5 steps
        assert_eq!(state.advance_step(), Some(OnboardingStep::Hotkey));
        assert_eq!(state.step.number(), 2);
        assert_eq!(state.primary_cta_label(), "Continue →");

        // While recording on Step 2, advancing is blocked
        state.recording = true;
        assert_eq!(state.advance_step(), None);
        assert_eq!(state.step, OnboardingStep::Hotkey);

        // Deliver a captured hotkey with a warning
        let updated = state.apply_captured_hotkey(
            Ok("Ctrl+Alt+T".to_string()),
            Some("Another app may use Ctrl+Alt+T".to_string()),
        );
        assert_eq!(updated.as_deref(), Some("Ctrl+Alt+T"));
        assert!(!state.recording);
        assert!(state.hotkey_changed());
        assert!(state.can_reset_hotkey());
        assert_eq!(
            state.hotkey_warning.as_deref(),
            Some("Another app may use Ctrl+Alt+T")
        );

        // Advance to Step 3 (Appearance & Window Mode)
        assert_eq!(state.advance_step(), Some(OnboardingStep::Appearance));
        assert!(state.select_appearance(OnboardingAppearance::Dark));
        assert!(state.appearance_changed());
        assert!(state.select_window_mode(OnboardingWindowMode::Expanded));
        assert!(state.window_mode_changed());

        // Advance to Step 4 (Tour + Launch at Login)
        assert_eq!(state.advance_step(), Some(OnboardingStep::Tour));
        assert!(state.toggle_launch_at_login());
        assert!(state.launch_at_login);
        assert!(state.autostart_changed());

        // Advance to Step 5 (Ready)
        assert_eq!(state.advance_step(), Some(OnboardingStep::Ready));
        assert_eq!(state.primary_cta_label(), "Open YAL →");
        assert_eq!(state.advance_step(), None);

        // Verify completed outcome carries all updated fields & dirty flags
        assert_eq!(
            state.completed_outcome(),
            OnboardingOutcome::Completed {
                hotkey_label: "Ctrl+Alt+T".to_string(),
                hotkey_changed: true,
                appearance: OnboardingAppearance::Dark,
                appearance_changed: true,
                window_mode: OnboardingWindowMode::Expanded,
                window_mode_changed: true,
                launch_at_login: true,
                autostart_changed: true,
            }
        );

        // Step backward cleanly
        assert_eq!(state.previous_step(), Some(OnboardingStep::Tour));
        assert_eq!(state.previous_step(), Some(OnboardingStep::Appearance));
        assert_eq!(state.previous_step(), Some(OnboardingStep::Hotkey));

        // Reset hotkey back to Alt+Space clears dirty flag
        assert!(state.reset_hotkey_to_default());
        assert!(!state.hotkey_changed());
        assert!(!state.can_reset_hotkey());
    }

    #[test]
    fn portable_mode_blocks_autostart_and_replay_skip_is_non_destructive() {
        let mut cfg = sample_config();
        cfg.portable_mode = true;
        cfg.launch_at_login = true;
        cfg.is_replay = true;

        let mut state = OnboardingState::new(cfg);
        assert!(!state.launch_at_login);
        assert!(!state.toggle_launch_at_login());
        assert!(!state.launch_at_login);
        assert!(!state.autostart_changed());

        // Mutate preferences during replay, then verify Skipped outcome discards changes cleanly
        let _ = state.apply_captured_hotkey(Ok("Double-Tap Ctrl".to_string()), None);
        let _ = state.select_appearance(OnboardingAppearance::Light);
        assert_eq!(state.skipped_outcome(), OnboardingOutcome::Skipped);
    }

    #[test]
    fn confetti_burst_deterministic_physics_dt_clamping_and_completion() {
        let mut burst_a = ConfettiBurst::with_seed(42, true);
        let burst_b = ConfettiBurst::with_seed(42, true);

        assert_eq!(burst_a.particles.len(), CONFETTI_PARTICLE_COUNT);
        assert_eq!(burst_a.particles, burst_b.particles);
        assert!(!burst_a.is_finished());
        assert_eq!(burst_a.badge_opacity(), 0.0);

        let initial_p0 = burst_a.particles[0];

        // Huge delta time (e.g. 0.50s lag spike) must be clamped to CONFETTI_MAX_DT_SECS (0.05s)
        assert!(!burst_a.step(0.50));
        assert!((burst_a.elapsed - CONFETTI_MAX_DT_SECS).abs() < 1e-5);
        assert_ne!(burst_a.particles[0].x, initial_p0.x);
        assert_ne!(burst_a.particles[0].y, initial_p0.y);

        // Advance past 0.30s so celebratory badge begins fading in
        for _ in 0..7 {
            let _ = burst_a.step(0.05);
        }
        assert!(burst_a.elapsed > 0.30);
        assert!(burst_a.badge_opacity() > 0.0);
        assert!(!burst_a.is_finished());

        // Advance to full 1.35s completion
        let mut completed = false;
        for _ in 0..30 {
            if burst_a.step(0.05) {
                completed = true;
                break;
            }
        }
        assert!(completed);
        assert!(burst_a.is_finished());
        assert!((burst_a.badge_opacity() - 1.0).abs() < 1e-5);
        assert!(burst_a.particles.iter().all(|p| p.alpha <= 0.05));
    }

    #[test]
    fn confetti_reduced_motion_fallback_completes_at_600ms_with_zero_particles() {
        let mut burst = ConfettiBurst::new(false);
        assert!(burst.particles.is_empty());
        assert!(!burst.animations_enabled);
        assert_eq!(burst.badge_opacity(), 1.0);
        assert!((burst.duration - REDUCED_MOTION_DURATION_SECS).abs() < 1e-5);

        // 11 steps of 0.05s = 0.55s (not finished yet)
        for _ in 0..11 {
            assert!(!burst.step(0.05));
        }
        // 12th step of 0.05s reaches 0.60s -> finished!
        assert!(burst.step(0.05));
        assert!(burst.is_finished());
    }

    #[test]
    fn hit_test_geometry_on_all_five_steps_has_zero_overlaps_within_1040x640() {
        let canvas = DipRect::new(0.0, 0.0, WIZARD_WIDTH_DIP, WIZARD_HEIGHT_DIP);
        let mut state = OnboardingState::new(sample_config());
        // Set non-default hotkey so Step 2 includes ResetHotkey alongside RecorderBox
        state.hotkey_label = "Ctrl+Space".to_string();

        for step in OnboardingStep::ALL {
            state.step = step;
            let targets = state.interactive_targets();
            assert!(
                !targets.is_empty(),
                "step {step:?} should expose interactive targets"
            );

            for (i, (target_a, rect_a)) in targets.iter().enumerate() {
                assert!(
                    rect_a.left >= canvas.left
                        && rect_a.top >= canvas.top
                        && rect_a.right <= canvas.right
                        && rect_a.bottom <= canvas.bottom
                        && rect_a.width() > 0.0
                        && rect_a.height() > 0.0,
                    "step {step:?} target {target_a:?} rect {rect_a:?} exceeds 1040x640 canvas"
                );
                assert_eq!(
                    state.hit_test(rect_a.center_x(), rect_a.center_y()),
                    Some(*target_a),
                    "center hit-test failed for {target_a:?} on step {step:?}"
                );

                for (target_b, rect_b) in targets.iter().skip(i + 1) {
                    assert!(
                        !rect_a.intersects(*rect_b),
                        "step {step:?} has overlapping targets {target_a:?} ({rect_a:?}) and {target_b:?} ({rect_b:?})"
                    );
                }
            }
        }

        // Also verify Step 4 2x3 feature grid cards and Launch at Login strip never overlap
        let mut step4_rects: Vec<DipRect> = TOUR_GRID_RECTS.to_vec();
        step4_rects.push(LAUNCH_AT_LOGIN_RECT);
        step4_rects.push(STEP_PILL_RECT);
        step4_rects.push(SKIP_BTN_RECT);
        step4_rects.push(BACK_BTN_RECT);
        step4_rects.push(PRIMARY_BTN_RECT);

        for (i, a) in step4_rects.iter().enumerate() {
            assert!(
                a.left >= 0.0
                    && a.top >= 0.0
                    && a.right <= WIZARD_WIDTH_DIP
                    && a.bottom <= WIZARD_HEIGHT_DIP
            );
            for b in step4_rects.iter().skip(i + 1) {
                assert!(
                    !a.intersects(*b),
                    "Step 4 layout rects overlap: {a:?} vs {b:?}"
                );
            }
        }
    }
}
