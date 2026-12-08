//! Pure onboarding state machine, public config/event types, and 1040×640 DIP hit-test geometry.

pub use crate::d2d_shared::DipRect;
use crate::theme::{Color, Theme};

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
// Pure Layout Geometry & Hit-Test Targets (1040.0 × 640.0 DIPs)
// ============================================================================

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
        let launch_at_login = !config.portable_mode && config.launch_at_login;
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
            OnboardingStep::Welcome | OnboardingStep::Ready => HitTarget::PrimaryCta,
            OnboardingStep::Hotkey => HitTarget::RecorderBox,
            OnboardingStep::Appearance => HitTarget::AppearanceCard(self.appearance),
            OnboardingStep::Tour => {
                if self.config.portable_mode {
                    HitTarget::PrimaryCta
                } else {
                    HitTarget::LaunchAtLogin
                }
            }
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
            launch_at_login: !self.config.portable_mode && self.launch_at_login,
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
            OnboardingStep::Welcome | OnboardingStep::Ready => {}
            OnboardingStep::Hotkey => {
                out.push((HitTarget::RecorderBox, RECORDER_BOX_RECT));
                if self.can_reset_hotkey() {
                    out.push((HitTarget::ResetHotkey, RESET_HOTKEY_RECT));
                }
            }
            OnboardingStep::Appearance => {
                for (app, rect) in OnboardingAppearance::ALL
                    .into_iter()
                    .zip(APPEARANCE_CARD_RECTS)
                {
                    out.push((HitTarget::AppearanceCard(app), rect));
                }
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

pub fn default_tour_items(hotkey_label: &str) -> Vec<TourFeatureItem> {
    [
        (
            "App & File Search",
            "Instant fuzzy launch",
            hotkey_label,
            Color::rgb(0x4F, 0xA3, 0xF8),
            "⚡",
        ),
        (
            "Clipboard History",
            "Text, images & pin",
            "Ctrl+Shift+V",
            Color::rgb(0xA7, 0x8B, 0xFA),
            "📋",
        ),
        (
            "Snippets & Macros",
            "Dynamic placeholders",
            "Ctrl+Shift+S",
            Color::rgb(0x10, 0xB9, 0x81),
            "✨",
        ),
        (
            "Calculator & Dates",
            "Math, units & timezones",
            "2 + 2",
            Color::rgb(0xF5, 0x9E, 0x0B),
            "∑",
        ),
        (
            "Window Snapper",
            "Halves, thirds & center",
            "Ctrl+Alt+←",
            Color::rgb(0x38, 0xBD, 0xF8),
            "⊞",
        ),
        (
            "Screen OCR & Color",
            "Extract text & HEX",
            "Ctrl+Shift+O",
            Color::rgb(0xFF, 0x6B, 0x6B),
            "⌖",
        ),
    ]
    .into_iter()
    .map(
        |(title, subtitle, shortcut, accent, glyph)| TourFeatureItem {
            title: title.to_string(),
            subtitle: subtitle.to_string(),
            shortcut: shortcut.to_string(),
            accent,
            glyph: glyph.to_string(),
        },
    )
    .collect()
}
