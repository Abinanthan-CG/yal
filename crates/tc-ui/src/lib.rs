//! The palette, drawn by the system rather than by a browser.
//!
//! `tc-ui` is the native surface: a borderless window, painted with Direct2D
//! and typed into with a real Windows edit control.

pub mod capture_overlay;
pub(crate) mod d2d_shared;
pub mod event;
pub mod hud;
pub mod lens_inpaint;
pub mod lens_overlay;
pub mod model;
pub mod onboarding;
pub mod paint;
pub mod settings_window;
pub mod theme;
pub mod tokens;
pub(crate) mod win32_host;
pub mod window;

pub use capture_overlay::{
    run_capture_overlay, CaptureMode, CaptureResult, OverlayColorFormat, OverlayOcrMode,
    OverlaySnapshot,
};
pub use event::{ignore, ActionKey, Handler, PaletteEvent, PaletteReply};
pub use hud::show_hud;
pub use lens_inpaint::{
    analyze_block_style, compute_obstacle_clearance, inpaint_text_regions_bgra,
    split_translation_across_lines, BackgroundRegime, BlockStyle, ClearanceBounds, LensFontWeight,
    LensLineRect, LensTextAlignment,
};
pub use lens_overlay::{
    run_lens_overlay, sample_block_colors, LensOverlayConfig, LensOverlayResult, LensRequest,
    LensTargetLang, LensTranslatedBlock, LensTranslationOutcome,
};
pub use model::{
    ActionMenuItem, ActionMenuModel, DetailPane, EditorModel, GridCell, GridModel, Icon,
    IconBitmap, IconKind, InlineArgBanner, Model, PaletteLayout, Row, ToastKind, ToastModel,
};
pub use onboarding::{
    OnboardingAppearance, OnboardingCallback, OnboardingConfig, OnboardingEvent, OnboardingOutcome,
    OnboardingReply, OnboardingStep, OnboardingWindow, OnboardingWindowMode, TourFeatureItem,
};
pub use settings_window::{
    ActionHotkeyEntry, SettingsCallback, SettingsCategory, SettingsEvent, SettingsRecordingTarget,
    SettingsReply, SettingsSnapshot, SettingsWindow,
};
pub use theme::{Appearance, Color, Metrics, Theme, ThemePreset, PALETTE};
pub use tokens::{TokenColor, TokenColors, TokenMetrics, Tokens};
pub use window::{
    is_visible, post_apply_theme, post_close, post_command, post_prewarm_emojis, post_quit,
    post_refresh, post_reset_position, post_show, post_toggle_from_tray, Palette, PaletteHandle,
};
