//! First-run onboarding wizard coordinator, thread-safe `OnboardingBridge`,
//! live `OnboardingConfig` builder, and transactional settings persistence.

use std::sync::{Mutex, MutexGuard};

use tc_platform::Settings;
use tc_platform_win::{HotkeyTrigger, WindowsSettings};
use tc_ui::{
    Color, OnboardingAppearance, OnboardingConfig, OnboardingOutcome, OnboardingWindowMode, Theme,
    TourFeatureItem,
};

use crate::hotkeys::{
    self, HotkeyController, BINDING_LAUNCHER_TOGGLE, KEY_HOTKEY_LAUNCHER,
    KEY_LEGACY_LAUNCHER_HOTKEY,
};
use crate::palette::PaletteState;

/// Settings key persisted once the user completes or skips the onboarding wizard.
pub const KEY_ONBOARDING_COMPLETED: &str = "onboarding.completed";

/// Cross-thread command code asking the UI thread to open or focus the onboarding wizard.
pub const COMMAND_OPEN_ONBOARDING: u32 = 7;
/// Cross-thread command code fired when the user presses the launcher hotkey on Step 5.
pub const COMMAND_ONBOARDING_HOTKEY_FIRED: u32 = 8;
/// Cross-thread command code fired when Step 2 live hotkey capture completes.
pub const COMMAND_ONBOARDING_CAPTURE_DONE: u32 = 9;
/// UI-thread command code fired when the onboarding wizard finishes (`Completed` or `Skipped`).
pub const COMMAND_ONBOARDING_FINISHED: u32 = 10;

fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, Default)]
struct BridgeState {
    active: bool,
    waiting_for_hotkey: bool,
    generation: u64,
    is_replay_requested: bool,
}

/// Thread-safe coordination bridge between background watchers/hooks
/// (`GlobalHotkeyService`, `ShowWatcher`, `OnboardingWatcher`, `WindowsTray`)
/// and the UI-thread `OnboardingWindow`.
#[derive(Default)]
pub struct OnboardingBridge {
    state: Mutex<BridgeState>,
    pending_capture: Mutex<Option<(u64, Option<HotkeyTrigger>)>>,
    pending_finish: Mutex<Option<OnboardingOutcome>>,
}

impl OnboardingBridge {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the onboarding wizard is currently open on screen.
    pub fn is_active(&self) -> bool {
        lock_or_recover(&self.state).active
    }

    /// Whether the onboarding wizard is open on Step 5 waiting for the user's hotkey press.
    pub fn is_waiting_for_hotkey(&self) -> bool {
        let guard = lock_or_recover(&self.state);
        guard.active && guard.waiting_for_hotkey
    }

    /// Mark onboarding active for a new session and return its monotonic generation ID.
    pub fn enter(&self) -> u64 {
        let gen = {
            let mut guard = lock_or_recover(&self.state);
            guard.generation = guard.generation.saturating_add(1).max(1);
            guard.active = true;
            guard.waiting_for_hotkey = false;
            guard.generation
        };
        *lock_or_recover(&self.pending_capture) = None;
        *lock_or_recover(&self.pending_finish) = None;
        gen
    }

    /// Arm or disarm Step 5 hotkey celebration interception for generation `gen`.
    pub fn set_waiting(&self, gen: u64, waiting: bool) {
        let mut guard = lock_or_recover(&self.state);
        if guard.active && guard.generation == gen {
            guard.waiting_for_hotkey = waiting;
        }
    }

    /// Mark onboarding inactive if the current session matches `gen`.
    pub fn exit(&self, gen: u64) {
        let mut guard = lock_or_recover(&self.state);
        if guard.generation == gen {
            guard.active = false;
            guard.waiting_for_hotkey = false;
        }
    }

    /// Unconditionally clear all active/pending state (used on shutdown or fatal open error).
    pub fn force_clear(&self) {
        {
            let mut guard = lock_or_recover(&self.state);
            guard.active = false;
            guard.waiting_for_hotkey = false;
            guard.is_replay_requested = false;
        }
        *lock_or_recover(&self.pending_capture) = None;
        *lock_or_recover(&self.pending_finish) = None;
    }

    /// Return the current monotonic session generation ID.
    pub fn current_generation(&self) -> u64 {
        lock_or_recover(&self.state).generation
    }

    /// Record whether the next `COMMAND_OPEN_ONBOARDING` was explicitly requested as a replay.
    pub fn request_replay(&self, replay: bool) {
        lock_or_recover(&self.state).is_replay_requested = replay;
    }

    /// Consume and return the pending replay flag.
    pub fn take_replay_flag(&self) -> bool {
        let mut guard = lock_or_recover(&self.state);
        std::mem::replace(&mut guard.is_replay_requested, false)
    }

    /// Store a completed hotkey capture result from `GlobalHotkeyService` for generation `gen`.
    pub fn store_capture(&self, gen: u64, trigger: Option<HotkeyTrigger>) {
        *lock_or_recover(&self.pending_capture) = Some((gen, trigger));
    }

    /// Pop the most recent hotkey capture result, if any.
    pub fn take_capture(&self) -> Option<(u64, Option<HotkeyTrigger>)> {
        lock_or_recover(&self.pending_capture).take()
    }

    /// Store the final `OnboardingOutcome` when the wizard finishes.
    pub fn store_finish(&self, outcome: OnboardingOutcome) {
        *lock_or_recover(&self.pending_finish) = Some(outcome);
    }

    /// Pop the final `OnboardingOutcome` on the UI thread.
    pub fn take_finish(&self) -> Option<OnboardingOutcome> {
        lock_or_recover(&self.pending_finish).take()
    }
}

/// Pure predicate deciding whether YAL should automatically open the first-run
/// onboarding wizard on startup.
///
/// Note: `--onboarding` is handled separately via `force_onboarding` so that it
/// always opens even on existing installs.
pub fn should_auto_show_onboarding(
    settings_existed_before_load: bool,
    settings: &impl Settings,
    args: &[String],
) -> bool {
    let suppressed_by_arg = args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "--autostart"
                | "--settings"
                | "--self-test"
                | "--quit-running"
                | "--native-palette"
                | "--style-pack"
                | "--onboarding"
        )
    });
    if suppressed_by_arg {
        return false;
    }
    if settings_existed_before_load {
        return false;
    }
    if settings
        .get(KEY_ONBOARDING_COMPLETED)
        .is_some_and(|val| val.trim().eq_ignore_ascii_case("true"))
    {
        return false;
    }
    true
}

/// Build the initial `OnboardingConfig` seeded from live `settings`, OS autostart
/// registry state, and portable-mode detection.
pub fn build_onboarding_config(
    settings: &impl Settings,
    hotkey_service_available: bool,
    is_replay: bool,
) -> OnboardingConfig {
    let hotkey_label = hotkeys::configured_launcher_hotkey(settings).format();

    let appearance = match settings
        .get(tc_palette::KEY_APPEARANCE)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "light" => OnboardingAppearance::Light,
        "dark" => OnboardingAppearance::Dark,
        _ => OnboardingAppearance::System,
    };

    let window_mode = match settings
        .get(tc_palette::KEY_WINDOW_MODE)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "expanded" => OnboardingWindowMode::Expanded,
        _ => OnboardingWindowMode::Compact,
    };

    let animations_enabled = !settings
        .get(tc_palette::KEY_ANIMATIONS)
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "false" | "off"));

    let tour_items = vec![
        TourFeatureItem {
            title: "Clipboard History".to_string(),
            subtitle: "Search, scroll, select & edit".to_string(),
            shortcut: hotkeys::configured_command_hotkey_label(
                settings,
                "command:clipboard-history",
            ),
            accent: Color::rgb(0x5e, 0x9e, 0xff),
            glyph: "⧉".to_string(),
        },
        TourFeatureItem {
            title: "Screen OCR & QR".to_string(),
            subtitle: "Smart/Raw OCR & QR scan".to_string(),
            shortcut: hotkeys::configured_command_hotkey_label(settings, "command:screen-ocr"),
            accent: Color::rgb(0xf5, 0x9e, 0x0b),
            glyph: "⌖".to_string(),
        },
        TourFeatureItem {
            title: "Color Picker".to_string(),
            subtitle: "Loupe, HEX/OKLCH & ramps".to_string(),
            shortcut: hotkeys::configured_command_hotkey_label(settings, "command:color-picker"),
            accent: Color::rgb(0xec, 0x48, 0x99),
            glyph: "◉".to_string(),
        },
        TourFeatureItem {
            title: "Calculator & Units".to_string(),
            subtitle: "Math, 159 FX & timezones".to_string(),
            shortcut: "Type math".to_string(),
            accent: Color::rgb(0x10, 0xb9, 0x81),
            glyph: "=".to_string(),
        },
        TourFeatureItem {
            title: "Files & Snippets".to_string(),
            subtitle: "FTS5 files & !keyword text".to_string(),
            shortcut: hotkeys::configured_command_hotkey_label(settings, "command:search-files"),
            accent: Color::rgb(0x8b, 0x5c, 0xf6),
            glyph: "⌘".to_string(),
        },
        TourFeatureItem {
            title: "Window Manager".to_string(),
            subtitle: "40 layouts & window switch".to_string(),
            shortcut: hotkeys::configured_command_hotkey_label(settings, "command:switch-windows"),
            accent: Color::rgb(0x38, 0xbd, 0xf8),
            glyph: "◫".to_string(),
        },
    ];

    OnboardingConfig {
        hotkey_label,
        appearance,
        window_mode,
        launch_at_login: tc_platform_win::is_autostart_enabled(),
        portable_mode: tc_platform_win::is_portable(),
        animations_enabled,
        hotkey_service_available,
        tour_items,
        is_replay,
    }
}

/// Resolve the live Direct2D `Theme` for an `OnboardingAppearance` selection.
pub fn resolve_theme_for_appearance(appearance: OnboardingAppearance) -> Theme {
    match appearance {
        OnboardingAppearance::Dark => Theme::dark(),
        OnboardingAppearance::Light => Theme::light(),
        OnboardingAppearance::System => {
            if tc_platform_win::apps_use_dark_theme() {
                Theme::dark()
            } else {
                Theme::light()
            }
        }
    }
}

/// Validate a captured launcher hotkey during Step 2 of onboarding.
///
/// Returns `(Ok(formatted_label), optional_os_warning)` when valid, or
/// `(Err(conflict_reason), None)` when the trigger conflicts with a reserved
/// system shortcut or an existing per-command hotkey.
pub fn validate_onboarding_hotkey(
    trigger: HotkeyTrigger,
    settings: &impl Settings,
) -> (Result<String, String>, Option<String>) {
    if let Some(conflict) =
        hotkeys::check_hotkey_conflict(settings, trigger, Some(BINDING_LAUNCHER_TOGGLE))
    {
        return (Err(hotkeys::conflict_message(conflict)), None);
    }

    let warning = match trigger {
        HotkeyTrigger::Chord { modifiers, vk } => {
            if tc_platform_win::is_chord_available_in_os(modifiers, vk) {
                None
            } else {
                Some(
                    "Another app may already use this shortcut — YAL will still intercept it"
                        .to_string(),
                )
            }
        }
        HotkeyTrigger::SingleTap { .. } | HotkeyTrigger::DoubleTap { .. } => None,
    };

    (Ok(trigger.format()), warning)
}

fn theme_from_persisted_settings(settings: &impl Settings) -> Theme {
    let appearance = match settings
        .get(tc_palette::KEY_APPEARANCE)
        .unwrap_or_else(|| "System".to_string())
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "light" => OnboardingAppearance::Light,
        "dark" => OnboardingAppearance::Dark,
        _ => OnboardingAppearance::System,
    };
    resolve_theme_for_appearance(appearance)
}

fn appearance_setting_label(appearance: OnboardingAppearance) -> &'static str {
    match appearance {
        OnboardingAppearance::System => tc_palette::Appearance::System.label(),
        OnboardingAppearance::Dark => tc_palette::Appearance::Dark.label(),
        OnboardingAppearance::Light => tc_palette::Appearance::Light.label(),
    }
}

fn window_mode_setting_label(mode: OnboardingWindowMode) -> &'static str {
    match mode {
        OnboardingWindowMode::Compact => tc_palette::WindowMode::Compact.label(),
        OnboardingWindowMode::Expanded => tc_palette::WindowMode::Expanded.label(),
    }
}

/// Transactionally commit the onboarding wizard's outcome to disk, live hotkey
/// service, `PaletteState`, and (after settings are durably persisted) `HKCU\...\Run`.
///
/// Returns `(resolved_theme, should_open_palette, optional_welcome_toast)`.
pub fn commit_onboarding_outcome(
    outcome: &OnboardingOutcome,
    settings: &WindowsSettings,
    palette_state: &PaletteState,
    hotkeys: &HotkeyController,
) -> (Theme, bool, Option<String>) {
    match outcome {
        OnboardingOutcome::Skipped => {
            let _ = settings.set_batch(&[(KEY_ONBOARDING_COMPLETED, "true")]);
            hotkeys.reload_bindings(settings);
            let theme = theme_from_persisted_settings(settings);
            (theme, true, None)
        }
        OnboardingOutcome::Completed {
            hotkey_label,
            hotkey_changed,
            appearance,
            appearance_changed,
            window_mode,
            window_mode_changed,
            launch_at_login,
            autostart_changed,
        } => {
            let mut batch: Vec<(&str, &str)> = vec![(KEY_ONBOARDING_COMPLETED, "true")];

            let normalized_hotkey = HotkeyTrigger::parse(hotkey_label)
                .map(|t| t.format())
                .unwrap_or_else(|| hotkey_label.clone());
            if *hotkey_changed {
                batch.push((KEY_HOTKEY_LAUNCHER, normalized_hotkey.as_str()));
                batch.push((KEY_LEGACY_LAUNCHER_HOTKEY, normalized_hotkey.as_str()));
            }

            if *appearance_changed {
                let label = appearance_setting_label(*appearance);
                batch.push((tc_palette::KEY_APPEARANCE, label));
                batch.push((
                    tc_ui::ThemePreset::SETTING_KEY,
                    tc_ui::ThemePreset::Auto.id(),
                ));
                palette_state.set_setting(tc_palette::KEY_APPEARANCE, label);
            }

            if *window_mode_changed {
                let label = window_mode_setting_label(*window_mode);
                batch.push((tc_palette::KEY_WINDOW_MODE, label));
                palette_state.set_setting(tc_palette::KEY_WINDOW_MODE, label);
            }

            // Persist all dirty settings atomically BEFORE touching live bindings or HKCU Run.
            let _ = settings.set_batch(&batch);
            hotkeys.reload_bindings(settings);

            let mut toast_message = "Welcome to YAL! Start typing to search…".to_string();
            if *autostart_changed && !tc_platform_win::is_portable() {
                if let Err(err) = tc_platform_win::set_autostart_enabled(*launch_at_login) {
                    toast_message =
                        format!("Welcome to YAL! (Launch at login could not be updated: {err})");
                }
            }

            let theme = theme_from_persisted_settings(settings);
            (theme, true, Some(toast_message))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tc_platform::fakes::FakeSettings;

    fn vec_args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn should_auto_show_onboarding_truth_table() {
        let settings = FakeSettings::new();

        // Fresh install with no CLI flags -> auto-show.
        assert!(should_auto_show_onboarding(false, &settings, &[]));

        // Existing settings.json before load -> never auto-show.
        assert!(!should_auto_show_onboarding(true, &settings, &[]));

        // Each special CLI flag suppresses auto-onboarding.
        for flag in [
            "--autostart",
            "--settings",
            "--self-test",
            "--quit-running",
            "--native-palette",
            "--style-pack",
            "--onboarding",
        ] {
            assert!(
                !should_auto_show_onboarding(false, &settings, &vec_args(&[flag])),
                "flag `{flag}` must suppress auto-show"
            );
        }

        // Case-insensitive "true" in onboarding.completed suppresses auto-show.
        for val in ["true", "TRUE", "  True  "] {
            settings
                .set(KEY_ONBOARDING_COMPLETED, val)
                .expect("set completed");
            assert!(!should_auto_show_onboarding(false, &settings, &[]));
        }

        // Non-true value on a fresh install still shows onboarding.
        settings
            .set(KEY_ONBOARDING_COMPLETED, "false")
            .expect("set false");
        assert!(should_auto_show_onboarding(false, &settings, &[]));
    }

    #[test]
    fn build_onboarding_config_reflects_live_settings_and_disabled_hotkeys() {
        let settings = FakeSettings::new();
        settings
            .set(KEY_HOTKEY_LAUNCHER, "Ctrl+Space")
            .expect("set launcher hotkey");
        settings
            .set(tc_palette::KEY_APPEARANCE, "Dark")
            .expect("set appearance");
        settings
            .set(tc_palette::KEY_WINDOW_MODE, "Expanded")
            .expect("set window mode");
        settings
            .set(tc_palette::KEY_ANIMATIONS, "false")
            .expect("set animations");

        // Customize Clipboard History hotkey and explicitly disable Screen OCR hotkey.
        hotkeys::set_command_hotkey(
            &settings,
            "command:clipboard-history",
            HotkeyTrigger::parse("Alt+V"),
        )
        .expect("custom clipboard hotkey");
        hotkeys::set_command_hotkey(&settings, "command:screen-ocr", None)
            .expect("disable ocr hotkey");

        let cfg = build_onboarding_config(&settings, true, true);
        assert_eq!(cfg.hotkey_label, "Ctrl+Space");
        assert_eq!(cfg.appearance, OnboardingAppearance::Dark);
        assert_eq!(cfg.window_mode, OnboardingWindowMode::Expanded);
        assert!(!cfg.animations_enabled);
        assert!(cfg.hotkey_service_available);
        assert!(cfg.is_replay);
        assert_eq!(cfg.tour_items.len(), 6);

        let clip_card = cfg
            .tour_items
            .iter()
            .find(|item| item.title == "Clipboard History")
            .expect("clipboard card");
        assert_eq!(clip_card.shortcut, "Alt+V");

        let ocr_card = cfg
            .tour_items
            .iter()
            .find(|item| item.title == "Screen OCR & QR")
            .expect("ocr card");
        assert_eq!(ocr_card.shortcut, "Disabled");

        let calc_card = cfg
            .tour_items
            .iter()
            .find(|item| item.title == "Calculator & Units")
            .expect("calc card");
        assert_eq!(calc_card.shortcut, "Type math");
    }

    #[test]
    fn onboarding_bridge_tracks_generations_and_drops_stale_updates() {
        let bridge = OnboardingBridge::new();
        assert!(!bridge.is_active());
        assert!(!bridge.is_waiting_for_hotkey());
        assert_eq!(bridge.current_generation(), 0);

        bridge.request_replay(true);
        assert!(bridge.take_replay_flag());
        assert!(!bridge.take_replay_flag());

        let gen1 = bridge.enter();
        assert_eq!(gen1, 1);
        assert!(bridge.is_active());
        assert!(!bridge.is_waiting_for_hotkey());

        bridge.set_waiting(gen1, true);
        assert!(bridge.is_waiting_for_hotkey());

        // Stale generation cannot disarm or exit gen1.
        bridge.set_waiting(999, false);
        assert!(bridge.is_waiting_for_hotkey());
        bridge.exit(999);
        assert!(bridge.is_active());

        // Entering a new session increments generation and resets waiting & pending slots.
        bridge.store_capture(gen1, HotkeyTrigger::parse("Ctrl+Space"));
        bridge.store_finish(OnboardingOutcome::Skipped);
        let gen2 = bridge.enter();
        assert_eq!(gen2, 2);
        assert!(!bridge.is_waiting_for_hotkey());
        assert!(bridge.take_capture().is_none());
        assert!(bridge.take_finish().is_none());

        // Stale exit for gen1 is ignored.
        bridge.exit(gen1);
        assert!(bridge.is_active());

        // Matching exit for gen2 deactivates cleanly.
        bridge.exit(gen2);
        assert!(!bridge.is_active());
        assert!(!bridge.is_waiting_for_hotkey());

        // force_clear resets all state.
        let _gen3 = bridge.enter();
        bridge.request_replay(true);
        bridge.store_finish(OnboardingOutcome::Skipped);
        bridge.force_clear();
        assert!(!bridge.is_active());
        assert!(!bridge.take_replay_flag());
        assert!(bridge.take_finish().is_none());
    }

    #[test]
    fn validate_onboarding_hotkey_rejects_system_and_duplicate_chords() {
        let settings = FakeSettings::new();

        let alt_tab = HotkeyTrigger::parse("Alt+Tab").expect("parse Alt+Tab");
        let (res, warn) = validate_onboarding_hotkey(alt_tab, &settings);
        assert_eq!(res, Err("Alt+Tab is reserved by Windows".to_string()));
        assert!(warn.is_none());

        let copy = HotkeyTrigger::parse("Ctrl+C").expect("parse Ctrl+C");
        let (res, _) = validate_onboarding_hotkey(copy, &settings);
        assert!(res.is_err());

        // Built-in command hotkey (`Ctrl+Alt+V` for Clipboard History) is rejected as duplicate.
        let clip_default = HotkeyTrigger::parse("Ctrl+Alt+V").expect("parse Ctrl+Alt+V");
        let (res, _) = validate_onboarding_hotkey(clip_default, &settings);
        assert!(res
            .expect_err("duplicate command hotkey")
            .contains("command:clipboard-history"));

        // Launcher's own current hotkey is allowed (ignores self binding).
        let alt_space = HotkeyTrigger::default_launcher();
        let (res, _) = validate_onboarding_hotkey(alt_space, &settings);
        assert_eq!(res, Ok("Alt+Space".to_string()));
    }

    #[test]
    fn commit_onboarding_outcome_is_transactional_for_skip_and_completed() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "yal-onboarding-commit-test-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let settings_file = dir.join("settings.json");

        let settings = WindowsSettings::load(settings_file);
        settings
            .set_batch(&[
                (KEY_HOTKEY_LAUNCHER, "Alt+Space"),
                (tc_palette::KEY_APPEARANCE, "Dark"),
                (tc_palette::KEY_WINDOW_MODE, "Compact"),
            ])
            .expect("seed settings");

        let palette_state = PaletteState::new();
        palette_state.set_setting(tc_palette::KEY_APPEARANCE, "Dark");
        palette_state.set_setting(tc_palette::KEY_WINDOW_MODE, "Compact");
        let hotkeys = HotkeyController::new();

        // 1. Skipped writes ONLY `onboarding.completed = "true"` and preserves existing settings.
        let (_theme, open_palette, toast) = commit_onboarding_outcome(
            &OnboardingOutcome::Skipped,
            &settings,
            &palette_state,
            &hotkeys,
        );
        assert!(open_palette);
        assert!(toast.is_none());
        assert_eq!(
            settings.get(KEY_ONBOARDING_COMPLETED).as_deref(),
            Some("true")
        );
        assert_eq!(
            settings.get(KEY_HOTKEY_LAUNCHER).as_deref(),
            Some("Alt+Space")
        );
        assert_eq!(
            settings.get(tc_palette::KEY_APPEARANCE).as_deref(),
            Some("Dark")
        );
        assert_eq!(
            settings.get(tc_palette::KEY_WINDOW_MODE).as_deref(),
            Some("Compact")
        );

        // 2. Completed writes only changed fields + `onboarding.completed = "true"` and updates PaletteState.
        let completed = OnboardingOutcome::Completed {
            hotkey_label: "Ctrl+Space".to_string(),
            hotkey_changed: true,
            appearance: OnboardingAppearance::Light,
            appearance_changed: true,
            window_mode: OnboardingWindowMode::Expanded,
            window_mode_changed: true,
            launch_at_login: false,
            autostart_changed: false,
        };
        let (_theme, open_palette, toast) =
            commit_onboarding_outcome(&completed, &settings, &palette_state, &hotkeys);
        assert!(open_palette);
        assert_eq!(
            toast.as_deref(),
            Some("Welcome to YAL! Start typing to search…")
        );
        assert_eq!(
            settings.get(KEY_ONBOARDING_COMPLETED).as_deref(),
            Some("true")
        );
        assert_eq!(
            settings.get(KEY_HOTKEY_LAUNCHER).as_deref(),
            Some("Ctrl+Space")
        );
        assert_eq!(
            settings.get(KEY_LEGACY_LAUNCHER_HOTKEY).as_deref(),
            Some("Ctrl+Space")
        );
        assert_eq!(
            settings.get(tc_palette::KEY_APPEARANCE).as_deref(),
            Some("Light")
        );
        assert_eq!(
            settings.get(tc_palette::KEY_WINDOW_MODE).as_deref(),
            Some("Expanded")
        );
        assert_eq!(palette_state.view().appearance, "Light");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
