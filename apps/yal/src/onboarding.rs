//! First-run onboarding wizard coordinator, thread-safe `OnboardingBridge`,
//! live `OnboardingConfig` builder, and transactional settings persistence.

use std::sync::Mutex;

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
use crate::lock_or_recover;
use crate::palette::PaletteState;

pub const KEY_ONBOARDING_COMPLETED: &str = "onboarding.completed";
pub const COMMAND_OPEN_ONBOARDING: u32 = 7;
pub const COMMAND_ONBOARDING_HOTKEY_FIRED: u32 = 8;
pub const COMMAND_ONBOARDING_CAPTURE_DONE: u32 = 9;
pub const COMMAND_ONBOARDING_FINISHED: u32 = 10;

#[derive(Debug, Default)]
struct BridgeState {
    active: bool,
    waiting_for_hotkey: bool,
    generation: u64,
    is_replay_requested: bool,
}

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

    pub fn is_active(&self) -> bool {
        lock_or_recover(&self.state).active
    }

    pub fn is_waiting_for_hotkey(&self) -> bool {
        let guard = lock_or_recover(&self.state);
        guard.active && guard.waiting_for_hotkey
    }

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

    pub fn set_waiting(&self, gen: u64, waiting: bool) {
        let mut guard = lock_or_recover(&self.state);
        if guard.active && guard.generation == gen {
            guard.waiting_for_hotkey = waiting;
        }
    }

    pub fn exit(&self, gen: u64) {
        let mut guard = lock_or_recover(&self.state);
        if guard.generation == gen {
            guard.active = false;
            guard.waiting_for_hotkey = false;
        }
    }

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

    pub fn current_generation(&self) -> u64 {
        lock_or_recover(&self.state).generation
    }

    pub fn request_replay(&self, replay: bool) {
        lock_or_recover(&self.state).is_replay_requested = replay;
    }

    pub fn take_replay_flag(&self) -> bool {
        std::mem::replace(&mut lock_or_recover(&self.state).is_replay_requested, false)
    }

    pub fn store_capture(&self, gen: u64, trigger: Option<HotkeyTrigger>) {
        *lock_or_recover(&self.pending_capture) = Some((gen, trigger));
    }

    pub fn take_capture(&self) -> Option<(u64, Option<HotkeyTrigger>)> {
        lock_or_recover(&self.pending_capture).take()
    }

    pub fn store_finish(&self, outcome: OnboardingOutcome) {
        *lock_or_recover(&self.pending_finish) = Some(outcome);
    }

    pub fn take_finish(&self) -> Option<OnboardingOutcome> {
        lock_or_recover(&self.pending_finish).take()
    }
}

pub fn should_auto_show_onboarding(
    settings_existed_before_load: bool,
    settings: &impl Settings,
    args: &[String],
) -> bool {
    if settings_existed_before_load
        || args.iter().any(|arg| {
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
        })
    {
        return false;
    }
    !settings
        .get(KEY_ONBOARDING_COMPLETED)
        .is_some_and(|val| val.trim().eq_ignore_ascii_case("true"))
}

fn parse_appearance(settings: &impl Settings) -> OnboardingAppearance {
    match settings
        .get(tc_palette::KEY_APPEARANCE)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "light" => OnboardingAppearance::Light,
        "dark" => OnboardingAppearance::Dark,
        _ => OnboardingAppearance::System,
    }
}

pub fn build_onboarding_config(
    settings: &impl Settings,
    hotkey_service_available: bool,
    is_replay: bool,
) -> OnboardingConfig {
    let window_mode = if settings
        .get(tc_palette::KEY_WINDOW_MODE)
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("expanded"))
    {
        OnboardingWindowMode::Expanded
    } else {
        OnboardingWindowMode::Compact
    };
    let animations_enabled = !settings
        .get(tc_palette::KEY_ANIMATIONS)
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "false" | "off"));

    let tour_items = [
        (
            "Clipboard History",
            "Search, scroll, select & edit",
            Some("command:clipboard-history"),
            (0x5e, 0x9e, 0xff),
            "⧉",
        ),
        (
            "Screen OCR & QR",
            "Smart/Raw OCR & QR scan",
            Some("command:screen-ocr"),
            (0xf5, 0x9e, 0x0b),
            "⌖",
        ),
        (
            "Color Picker",
            "Loupe, HEX/OKLCH & ramps",
            Some("command:color-picker"),
            (0xec, 0x48, 0x99),
            "◉",
        ),
        (
            "Calculator & Units",
            "Math, 159 FX & timezones",
            None,
            (0x10, 0xb9, 0x81),
            "=",
        ),
        (
            "Files & Snippets",
            "FTS5 files & !keyword text",
            Some("command:search-files"),
            (0x8b, 0x5c, 0xf6),
            "⌘",
        ),
        (
            "Window Manager",
            "40 layouts & window switch",
            Some("command:switch-windows"),
            (0x38, 0xbd, 0xf8),
            "◫",
        ),
    ]
    .into_iter()
    .map(|(title, subtitle, cmd, (r, g, b), glyph)| TourFeatureItem {
        title: title.to_string(),
        subtitle: subtitle.to_string(),
        shortcut: cmd.map_or_else(
            || "Type math".to_string(),
            |id| hotkeys::configured_command_hotkey_label(settings, id),
        ),
        accent: Color::rgb(r, g, b),
        glyph: glyph.to_string(),
    })
    .collect();

    OnboardingConfig {
        hotkey_label: hotkeys::configured_launcher_hotkey(settings).format(),
        appearance: parse_appearance(settings),
        window_mode,
        launch_at_login: tc_platform_win::is_autostart_enabled(),
        portable_mode: tc_platform_win::is_portable(),
        animations_enabled,
        hotkey_service_available,
        tour_items,
        is_replay,
    }
}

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
        HotkeyTrigger::Chord { modifiers, vk }
            if !tc_platform_win::is_chord_available_in_os(modifiers, vk) =>
        {
            Some(
                "Another app may already use this shortcut — YAL will still intercept it"
                    .to_string(),
            )
        }
        _ => None,
    };
    (Ok(trigger.format()), warning)
}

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
            (
                resolve_theme_for_appearance(parse_appearance(settings)),
                true,
                None,
            )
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
                let label = match appearance {
                    OnboardingAppearance::System => tc_palette::Appearance::System.label(),
                    OnboardingAppearance::Dark => tc_palette::Appearance::Dark.label(),
                    OnboardingAppearance::Light => tc_palette::Appearance::Light.label(),
                };
                batch.push((tc_palette::KEY_APPEARANCE, label));
                batch.push((
                    tc_ui::ThemePreset::SETTING_KEY,
                    tc_ui::ThemePreset::Auto.id(),
                ));
                palette_state.set_setting(tc_palette::KEY_APPEARANCE, label);
            }
            if *window_mode_changed {
                let label = match window_mode {
                    OnboardingWindowMode::Compact => tc_palette::WindowMode::Compact.label(),
                    OnboardingWindowMode::Expanded => tc_palette::WindowMode::Expanded.label(),
                };
                batch.push((tc_palette::KEY_WINDOW_MODE, label));
                palette_state.set_setting(tc_palette::KEY_WINDOW_MODE, label);
            }
            let _ = settings.set_batch(&batch);
            hotkeys.reload_bindings(settings);

            let mut toast_message = "Welcome to YAL! Start typing to search…".to_string();
            if *autostart_changed && !tc_platform_win::is_portable() {
                if let Err(err) = tc_platform_win::set_autostart_enabled(*launch_at_login) {
                    toast_message =
                        format!("Welcome to YAL! (Launch at login could not be updated: {err})");
                }
            }
            (
                resolve_theme_for_appearance(parse_appearance(settings)),
                true,
                Some(toast_message),
            )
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
        assert!(should_auto_show_onboarding(false, &settings, &[]));
        assert!(!should_auto_show_onboarding(true, &settings, &[]));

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

        for val in ["true", "TRUE", "  True  "] {
            settings
                .set(KEY_ONBOARDING_COMPLETED, val)
                .expect("set completed");
            assert!(!should_auto_show_onboarding(false, &settings, &[]));
        }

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

        bridge.set_waiting(999, false);
        assert!(bridge.is_waiting_for_hotkey());
        bridge.exit(999);
        assert!(bridge.is_active());

        bridge.store_capture(gen1, HotkeyTrigger::parse("Ctrl+Space"));
        bridge.store_finish(OnboardingOutcome::Skipped);
        let gen2 = bridge.enter();
        assert_eq!(gen2, 2);
        assert!(!bridge.is_waiting_for_hotkey());
        assert!(bridge.take_capture().is_none());
        assert!(bridge.take_finish().is_none());

        bridge.exit(gen1);
        assert!(bridge.is_active());

        bridge.exit(gen2);
        assert!(!bridge.is_active());
        assert!(!bridge.is_waiting_for_hotkey());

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

        let clip_default = HotkeyTrigger::parse("Ctrl+Alt+V").expect("parse Ctrl+Alt+V");
        let (res, _) = validate_onboarding_hotkey(clip_default, &settings);
        assert!(res
            .expect_err("duplicate command hotkey")
            .contains("command:clipboard-history"));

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
