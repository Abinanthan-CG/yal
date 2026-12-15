//! Host bridge wiring YAL's standalone Raycast-DNA `SettingsWindow` directly to
//! `WindowsSettings`, `HotkeyController`, `FeatureStores`, DPAPI secrets, and `PaletteState`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use tc_clipboard::{OcrFormatMode, PickerColorFormat};
use tc_platform::Settings;
use tc_platform_win::{HotkeyTrigger, OcrLanguage};
use tc_ui::{
    ActionHotkeyEntry, PaletteHandle, SettingsEvent, SettingsRecordingTarget, SettingsReply,
    SettingsSnapshot, SettingsWindow, ThemePreset, ToastKind,
};

use crate::hotkeys;
use crate::launcher::LauncherState;
use crate::onboarding::COMMAND_OPEN_ONBOARDING;
use crate::shell::{FILE_SEARCH_ENABLED, FILE_SEARCH_SHOW};
use crate::tools::{
    self, OcrEnginePreference, KEY_COLOR_PICKER_FORMAT, KEY_OCR_ENGINE, KEY_OCR_MODE,
};
use crate::translate::{
    self, TranslateProvider, KEY_TRANSLATE_OPENAI_MODEL, KEY_TRANSLATE_OPENAI_URL,
    KEY_TRANSLATE_PROVIDER,
};

use super::screens_nav::spawn_import_backup_dialog;
use super::settings::{
    has_custom_window_position, save_captured_hotkey, theme_from_settings, KEY_THEME_PRESET,
};
use super::state::{
    lock_or_recover, lock_shown, pop_to_root_policy, NativeContext, Shown, KEY_POP_TO_ROOT_SECS,
    KEY_POSITION_X, KEY_POSITION_Y, KEY_WINDOW_MANAGEMENT_ENABLED,
};

pub(super) const COMMAND_SETTINGS_CAPTURE_DONE: u32 = 11;

fn cached_ocr_languages() -> &'static [OcrLanguage] {
    static LANGS: OnceLock<Vec<OcrLanguage>> = OnceLock::new();
    LANGS.get_or_init(tc_platform_win::available_ocr_languages)
}

/// Pre-warms the Windows WinRT OCR language pack list off the UI thread so the
/// first `Ctrl+,` Settings open never stalls on WinRT activation.
pub fn prewarm_ocr_languages() {
    let _ = cached_ocr_languages();
}

#[derive(Default)]
struct CaptureInner {
    generation: u64,
    target: Option<SettingsRecordingTarget>,
    captured: Option<(u64, Option<HotkeyTrigger>)>,
}

#[derive(Default)]
pub(super) struct SettingsCaptureBridge {
    inner: Mutex<CaptureInner>,
}

impl SettingsCaptureBridge {
    pub(super) fn begin_target(&self, target: SettingsRecordingTarget) -> u64 {
        let mut g = lock_or_recover(&self.inner);
        g.generation = g.generation.wrapping_add(1).max(1);
        g.target = Some(target);
        g.captured = None;
        g.generation
    }

    pub(super) fn invalidate(&self) {
        let mut g = lock_or_recover(&self.inner);
        g.generation = g.generation.wrapping_add(1).max(1);
        g.target = None;
        g.captured = None;
    }

    pub(super) fn store_result(&self, gen: u64, result: Option<HotkeyTrigger>) {
        let mut g = lock_or_recover(&self.inner);
        if g.generation == gen && g.target.is_some() {
            g.captured = Some((gen, result));
        }
    }

    pub(super) fn take_completed(
        &self,
    ) -> Option<(SettingsRecordingTarget, Option<HotkeyTrigger>)> {
        let mut g = lock_or_recover(&self.inner);
        let (gen, result) = g.captured.take()?;
        if gen != g.generation {
            return None;
        }
        Some((g.target.take()?, result))
    }
}

pub(super) fn build_settings_snapshot(ctx: &NativeContext) -> SettingsSnapshot {
    let palette_rows = ctx.palette.settings_rows();
    let find_palette = |key: &str, default: &str| -> String {
        palette_rows
            .iter()
            .find(|r| r.key == key)
            .map_or_else(|| default.to_string(), |r| r.value.clone())
    };

    let theme_preset = ctx
        .settings
        .get(KEY_THEME_PRESET)
        .map_or(ThemePreset::Auto, |s| ThemePreset::parse(&s));
    let action_hotkeys = hotkeys::DEFAULT_COMMAND_HOTKEYS
        .iter()
        .map(|&(entry_id, label, _)| ActionHotkeyEntry {
            entry_id: entry_id.to_string(),
            label: label.to_string(),
            shortcut: hotkeys::get_command_hotkey(&*ctx.settings, entry_id)
                .map_or_else(|| "Not Set".to_string(), |t| t.format()),
        })
        .collect();

    let ocr_engine = tools::configured_ocr_engine(&*ctx.settings);
    let translate_provider = translate::configured_provider(&*ctx.settings);

    SettingsSnapshot {
        system_dark: tc_platform_win::apps_use_dark_theme(),
        theme_preset,
        appearance: find_palette(tc_palette::KEY_APPEARANCE, "System"),
        window_mode_compact: find_palette(tc_palette::KEY_WINDOW_MODE, "Expanded")
            .eq_ignore_ascii_case("compact"),
        pop_to_root: pop_to_root_policy(&ctx.settings).label().to_string(),
        escape_behaviour: find_palette(tc_palette::KEY_ESCAPE_BEHAVIOUR, "Clear search, then hide"),
        animations: !find_palette(tc_palette::KEY_ANIMATIONS, "true").eq_ignore_ascii_case("false"),
        has_custom_position: has_custom_window_position(&ctx.settings),
        launcher_hotkey: hotkeys::configured_launcher_hotkey(&*ctx.settings).format(),
        hyperkey_enabled: hotkeys::hyperkey_enabled(&*ctx.settings),
        action_hotkeys,
        snippets_auto_expand: hotkeys::snippets_auto_expand_enabled(&*ctx.settings),
        window_management: ctx.settings.get(KEY_WINDOW_MANAGEMENT_ENABLED).as_deref()
            != Some("false"),
        file_search_enabled: ctx.settings.get(FILE_SEARCH_ENABLED).as_deref() != Some("false"),
        file_search_show: ctx.settings.get(FILE_SEARCH_SHOW).as_deref() != Some("false"),
        ocr_engine_neural: ocr_engine == OcrEnginePreference::Neural,
        ocr_engine_status: tools::ocr_engine_display(ocr_engine),
        ocr_language: tools::ocr_language_display(
            &tools::configured_ocr_language(&*ctx.settings),
            cached_ocr_languages(),
        ),
        ocr_mode_smart: tools::configured_ocr_mode(&*ctx.settings) == OcrFormatMode::Smart,
        color_format: tools::configured_color_format(&*ctx.settings)
            .label()
            .to_string(),
        translate_target: translate::configured_target_language(&*ctx.settings)
            .label
            .to_string(),
        translate_provider: translate_provider.label().to_string(),
        translate_api_key_configured: translate_provider
            .secret_key()
            .is_some_and(tc_platform_win::secrets::has_secret),
        translate_openai_url: translate::configured_openai_base_url(&*ctx.settings),
        translate_openai_model: translate::configured_openai_model(&*ctx.settings),
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

pub(super) fn open_or_focus_settings_window(
    ctx: &Arc<NativeContext>,
    launcher: &Arc<LauncherState>,
    shown_lock: &Arc<Mutex<Shown>>,
    handle_slot: &Arc<Mutex<Option<PaletteHandle>>>,
    settings_window: &Rc<RefCell<Option<SettingsWindow>>>,
    capture_bridge: &Arc<SettingsCaptureBridge>,
) {
    if let Some(existing) = settings_window.borrow().as_ref() {
        if existing.is_open() {
            existing.focus();
            return;
        }
    }
    let _ = settings_window.borrow_mut().take();

    {
        let mut shown = lock_shown(shown_lock);
        shown.visible = false;
        shown.action_menu_open = false;
        shown.recording_hotkey = None;
    }
    capture_bridge.invalidate();
    ctx.hotkeys.cancel_capture();

    let snapshot = build_settings_snapshot(ctx);
    let theme = theme_from_settings(&ctx.settings);
    let (cb_ctx, cb_launcher, cb_shown, cb_handle, cb_capture) = (
        Arc::clone(ctx),
        Arc::clone(launcher),
        Arc::clone(shown_lock),
        Arc::clone(handle_slot),
        Arc::clone(capture_bridge),
    );
    let callback = Box::new(move |ev: SettingsEvent| -> SettingsReply {
        handle_settings_event(
            &cb_ctx,
            &cb_launcher,
            &cb_shown,
            &cb_handle,
            &cb_capture,
            ev,
        )
    });

    match SettingsWindow::open(snapshot, theme, callback) {
        Ok(win) => *settings_window.borrow_mut() = Some(win),
        Err(err) => eprintln!("yal: settings window unavailable: {err}"),
    }
}

fn handle_settings_event(
    ctx: &Arc<NativeContext>,
    launcher: &Arc<LauncherState>,
    shown_lock: &Arc<Mutex<Shown>>,
    handle_slot: &Arc<Mutex<Option<PaletteHandle>>>,
    capture_bridge: &Arc<SettingsCaptureBridge>,
    ev: SettingsEvent,
) -> SettingsReply {
    let mut theme_update = None;
    let mut toast: Option<(ToastKind, String)> = None;
    let mut clear_recording = false;

    let cancel_capture = |clear_rec: &mut bool| {
        capture_bridge.invalidate();
        ctx.hotkeys.cancel_capture();
        *clear_rec = true;
    };

    match ev {
        SettingsEvent::SetThemePreset(preset) => {
            let _ = ctx.settings.set(KEY_THEME_PRESET, preset.id());
            let new_theme = theme_from_settings(&ctx.settings);
            if let Some(handle) = *lock_or_recover(handle_slot) {
                tc_ui::post_apply_theme(handle, new_theme);
            }
            theme_update = Some(Box::new(new_theme));
            toast = Some((ToastKind::Success, format!("Theme: {}", preset.label())));
        }
        SettingsEvent::SetAppearance(label) => {
            let _ = ctx.settings.set(tc_palette::KEY_APPEARANCE, &label);
            let _ = ctx.settings.set(KEY_THEME_PRESET, ThemePreset::Auto.id());
            ctx.palette.set_setting(tc_palette::KEY_APPEARANCE, &label);
            let new_theme = theme_from_settings(&ctx.settings);
            if let Some(handle) = *lock_or_recover(handle_slot) {
                tc_ui::post_apply_theme(handle, new_theme);
            }
            theme_update = Some(Box::new(new_theme));
            toast = Some((ToastKind::Success, format!("Appearance: {label}")));
        }
        SettingsEvent::SetWindowModeCompact(compact) => {
            let label = if compact { "Compact" } else { "Expanded" };
            let _ = ctx.settings.set(tc_palette::KEY_WINDOW_MODE, label);
            ctx.palette.set_setting(tc_palette::KEY_WINDOW_MODE, label);
            toast = Some((ToastKind::Success, format!("Window mode: {label}")));
        }
        SettingsEvent::SetPopToRoot(stored) => {
            let _ = ctx.settings.set(KEY_POP_TO_ROOT_SECS, &stored);
            toast = Some((
                ToastKind::Success,
                format!("Pop to Root: {}", pop_to_root_policy(&ctx.settings).label()),
            ));
        }
        SettingsEvent::CycleEscapeBehaviour => {
            if let Some(next) = ctx
                .palette
                .advance_setting(tc_palette::KEY_ESCAPE_BEHAVIOUR)
            {
                let _ = ctx.settings.set(tc_palette::KEY_ESCAPE_BEHAVIOUR, &next);
                toast = Some((ToastKind::Success, format!("Escape key: {next}")));
            }
        }
        SettingsEvent::ToggleAnimations => {
            if let Some(next) = ctx.palette.advance_setting(tc_palette::KEY_ANIMATIONS) {
                let _ = ctx.settings.set(tc_palette::KEY_ANIMATIONS, &next);
            }
        }
        SettingsEvent::ResetWindowPosition => {
            let _ = ctx.settings.set(KEY_POSITION_X, "");
            let _ = ctx.settings.set(KEY_POSITION_Y, "");
            if let Some(handle) = *lock_or_recover(handle_slot) {
                tc_ui::post_reset_position(handle);
            }
            toast = Some((ToastKind::Success, "Window position centered".to_string()));
        }
        SettingsEvent::SetLauncherPreset(preset) => {
            cancel_capture(&mut clear_recording);
            if let Some(trigger) = HotkeyTrigger::parse(&preset) {
                let _ = hotkeys::save_launcher_hotkey(&*ctx.settings, trigger);
                ctx.hotkeys.reload_bindings(&ctx.settings);
                toast = Some((
                    ToastKind::Success,
                    format!("Launcher hotkey: {}", trigger.format()),
                ));
            }
        }
        SettingsEvent::StartHotkeyCapture(target) => {
            capture_bridge.invalidate();
            ctx.hotkeys.cancel_capture();
            let gen = capture_bridge.begin_target(target);
            let bridge = Arc::clone(capture_bridge);
            let h_slot = Arc::clone(handle_slot);
            if !ctx.hotkeys.begin_capture(move |res| {
                bridge.store_result(gen, res);
                if let Some(handle) = *lock_or_recover(&h_slot) {
                    tc_ui::post_command(handle, COMMAND_SETTINGS_CAPTURE_DONE);
                }
            }) {
                capture_bridge.invalidate();
                clear_recording = true;
                toast = Some((
                    ToastKind::Error,
                    "Global hotkey service unavailable".to_string(),
                ));
            } else {
                return SettingsReply::None;
            }
        }
        SettingsEvent::CancelHotkeyCapture => {
            cancel_capture(&mut clear_recording);
            toast = Some((ToastKind::Info, "Hotkey recording cancelled".to_string()));
        }
        SettingsEvent::ClearCommandHotkey(entry_id) => {
            cancel_capture(&mut clear_recording);
            let _ = hotkeys::set_command_hotkey(&*ctx.settings, &entry_id, None);
            ctx.hotkeys.reload_bindings(&ctx.settings);
            toast = Some((ToastKind::Info, "Action hotkey cleared".to_string()));
        }
        SettingsEvent::ToggleHyperkey => {
            cancel_capture(&mut clear_recording);
            let now_on = !hotkeys::hyperkey_enabled(&*ctx.settings);
            let _ = hotkeys::set_hyperkey_enabled_setting(&*ctx.settings, now_on);
            ctx.hotkeys.set_hyperkey_enabled(now_on);
            toast = Some((
                ToastKind::Success,
                format!("CapsLock Hyperkey {}", if now_on { "On" } else { "Off" }),
            ));
        }
        SettingsEvent::ToggleSnippetsAutoExpand => {
            let now_on = !hotkeys::snippets_auto_expand_enabled(&*ctx.settings);
            let _ = hotkeys::set_snippets_auto_expand_setting(&*ctx.settings, now_on);
            ctx.hotkeys
                .sync_snippet_keywords(&ctx.settings, Arc::clone(&ctx.features));
        }
        SettingsEvent::ToggleWindowManagement => {
            let now_on =
                ctx.settings.get(KEY_WINDOW_MANAGEMENT_ENABLED).as_deref() == Some("false");
            let _ = ctx.settings.set(
                KEY_WINDOW_MANAGEMENT_ENABLED,
                if now_on { "true" } else { "false" },
            );
            launcher.set_show_window_commands(now_on);
        }
        SettingsEvent::ToggleFileSearchEnabled => {
            let now_on = ctx.settings.get(FILE_SEARCH_ENABLED).as_deref() == Some("false");
            let _ = ctx
                .settings
                .set(FILE_SEARCH_ENABLED, if now_on { "true" } else { "false" });
            if now_on {
                ctx.features
                    .trigger_file_index(Arc::clone(launcher), Some(Arc::clone(handle_slot)));
            }
        }
        SettingsEvent::ToggleFileSearchShow => {
            let now_on = ctx.settings.get(FILE_SEARCH_SHOW).as_deref() == Some("false");
            let _ = ctx
                .settings
                .set(FILE_SEARCH_SHOW, if now_on { "true" } else { "false" });
            launcher.set_show_files(now_on);
            if now_on && !launcher.has_file_search() {
                let _ = ctx.settings.set(FILE_SEARCH_ENABLED, "true");
                ctx.features
                    .trigger_file_index(Arc::clone(launcher), Some(Arc::clone(handle_slot)));
            }
        }
        SettingsEvent::SetOcrEngineNeural(neural) => {
            let choice = if neural {
                OcrEnginePreference::Neural
            } else {
                OcrEnginePreference::Windows
            };
            let _ = ctx.settings.set(KEY_OCR_ENGINE, choice.key());
            toast = Some((
                ToastKind::Success,
                format!("OCR Engine: {}", choice.label()),
            ));
        }
        SettingsEvent::CycleOcrLanguage => match tools::cycle_ocr_language(&*ctx.settings) {
            Ok(label) => toast = Some((ToastKind::Success, format!("OCR Language: {label}"))),
            Err(msg) => toast = Some((ToastKind::Info, msg.to_string())),
        },
        SettingsEvent::SetOcrModeSmart(smart) => {
            let mode = if smart {
                OcrFormatMode::Smart
            } else {
                OcrFormatMode::Raw
            };
            let _ = ctx.settings.set(KEY_OCR_MODE, mode.key());
            toast = Some((ToastKind::Success, format!("OCR Mode: {}", mode.label())));
        }
        SettingsEvent::SetColorFormat(fmt_label) => {
            let fmt = PickerColorFormat::parse(&fmt_label).unwrap_or(PickerColorFormat::Hex);
            let _ = ctx.settings.set(KEY_COLOR_PICKER_FORMAT, fmt.key());
            toast = Some((ToastKind::Success, format!("Color Format: {}", fmt.label())));
        }
        SettingsEvent::CycleTranslateTarget => {
            let next = translate::cycle_target_language(&*ctx.settings);
            toast = Some((
                ToastKind::Success,
                format!("Translate target: {}", next.label),
            ));
        }
        SettingsEvent::SetTranslateProvider(slug) => {
            let prov = TranslateProvider::parse(&slug).unwrap_or(TranslateProvider::GoogleFree);
            let _ = ctx.settings.set(KEY_TRANSLATE_PROVIDER, prov.key());
            toast = Some((ToastKind::Success, format!("Provider: {}", prov.label())));
        }
        SettingsEvent::SaveTranslateApiKey(raw) => {
            let prov = translate::configured_provider(&*ctx.settings);
            let trimmed = raw.trim();
            if let Some(secret_key) = prov.secret_key() {
                toast = Some(if trimmed.is_empty() {
                    (ToastKind::Info, "Paste an API key first".to_string())
                } else {
                    match tc_platform_win::secrets::set_secret(secret_key, trimmed) {
                        Ok(()) => (
                            ToastKind::Success,
                            format!("{} API key encrypted (DPAPI)", prov.short_label()),
                        ),
                        Err(e) => (ToastKind::Error, format!("Save failed: {e}")),
                    }
                });
            }
        }
        SettingsEvent::ClearTranslateApiKey => {
            let prov = translate::configured_provider(&*ctx.settings);
            if let Some(secret_key) = prov.secret_key() {
                toast = Some(match tc_platform_win::secrets::set_secret(secret_key, "") {
                    Ok(()) => (
                        ToastKind::Info,
                        format!("{} API key cleared", prov.short_label()),
                    ),
                    Err(e) => (ToastKind::Error, format!("Clear failed: {e}")),
                });
            }
        }
        SettingsEvent::SaveTranslateOpenAi { url, model } => {
            let _ = ctx.settings.set(KEY_TRANSLATE_OPENAI_URL, url.trim());
            let _ = ctx.settings.set(KEY_TRANSLATE_OPENAI_MODEL, model.trim());
            toast = Some((ToastKind::Success, "OpenAI endpoint saved".to_string()));
        }
        SettingsEvent::ExportBackup => match ctx.features.export_backup_to_desktop() {
            Ok((path, count)) => {
                let _ = tc_platform_win::reveal(&path.to_string_lossy());
                toast = Some((
                    ToastKind::Success,
                    format!("Exported {count} files to Desktop"),
                ));
            }
            Err(err) => toast = Some((ToastKind::Error, format!("Export failed: {err}"))),
        },
        SettingsEvent::ImportBackup => {
            spawn_import_backup_dialog(
                Arc::clone(ctx),
                Arc::clone(launcher),
                Arc::clone(shown_lock),
                Arc::clone(handle_slot),
            );
            toast = Some((
                ToastKind::Info,
                "Select a backup file to import…".to_string(),
            ));
        }
        SettingsEvent::ReplayWelcomeGuide => {
            ctx.onboarding.request_replay(true);
            if let Some(handle) = *lock_or_recover(handle_slot) {
                tc_ui::post_command(handle, COMMAND_OPEN_ONBOARDING);
            }
            return SettingsReply::Close;
        }
        SettingsEvent::Closed => {
            capture_bridge.invalidate();
            ctx.hotkeys.cancel_capture();
            return SettingsReply::None;
        }
    }

    SettingsReply::Update {
        snapshot: Box::new(build_settings_snapshot(ctx)),
        theme: theme_update,
        toast,
        clear_recording,
    }
}

pub(super) fn deliver_settings_hotkey_capture(
    ctx: &Arc<NativeContext>,
    settings_window: &Rc<RefCell<Option<SettingsWindow>>>,
    capture_bridge: &Arc<SettingsCaptureBridge>,
) {
    let Some((target, captured)) = capture_bridge.take_completed() else {
        return;
    };
    if !settings_window
        .borrow()
        .as_ref()
        .is_some_and(SettingsWindow::is_open)
    {
        return;
    }

    let toast = match captured {
        None => (ToastKind::Info, "Hotkey recording cancelled".to_string()),
        Some(trigger) => match target {
            SettingsRecordingTarget::Launcher => save_captured_hotkey(ctx, None, trigger),
            SettingsRecordingTarget::Command { entry_id, label } => {
                save_captured_hotkey(ctx, Some((&entry_id, &label, true)), trigger)
            }
        },
    };

    if let Some(win) = settings_window.borrow().as_ref() {
        win.apply_update(build_settings_snapshot(ctx), None, Some(toast), true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_bridge_generation_ignores_stale_hotkey_callbacks() {
        let bridge = SettingsCaptureBridge::default();
        let gen_a = bridge.begin_target(SettingsRecordingTarget::Launcher);
        let gen_b = bridge.begin_target(SettingsRecordingTarget::Command {
            entry_id: "command:clipboard-history".to_string(),
            label: "Clipboard History".to_string(),
        });
        assert!(gen_b > gen_a);

        bridge.store_result(gen_a, None);
        assert!(bridge.take_completed().is_none());

        let trig = HotkeyTrigger::parse("Alt+V").expect("valid hotkey");
        bridge.store_result(gen_b, Some(trig));
        let completed = bridge.take_completed().expect("target B result");
        assert!(matches!(
            completed.0,
            SettingsRecordingTarget::Command { ref entry_id, .. }
                if entry_id == "command:clipboard-history"
        ));
        assert_eq!(completed.1, Some(trig));
    }

    #[test]
    fn capture_bridge_invalidate_drops_inflight_and_stale_results() {
        let bridge = SettingsCaptureBridge::default();
        let gen = bridge.begin_target(SettingsRecordingTarget::Launcher);
        bridge.invalidate();
        let trig = HotkeyTrigger::parse("Alt+Space").expect("valid hotkey");
        bridge.store_result(gen, Some(trig));
        assert!(bridge.take_completed().is_none());
    }
}
