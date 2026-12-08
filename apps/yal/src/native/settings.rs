//! Native Settings screen row collection, live theme computation, setting mutation,
//! and settings model formatting.

use std::sync::{Arc, Mutex};

use tc_clipboard::OcrFormatMode;
use tc_platform::Settings;
use tc_platform_win::{HotkeyTrigger, WindowsSettings};
use tc_ui::{Color, Icon, Model, PaletteHandle, Row, Theme, ThemePreset, ToastKind, ToastModel};

pub(super) const KEY_THEME_PRESET: &str = ThemePreset::SETTING_KEY;

use crate::hotkeys::{
    self, BINDING_LAUNCHER_TOGGLE, KEY_HOTKEY_HYPERKEY, KEY_HOTKEY_LAUNCHER,
    KEY_SNIPPETS_AUTO_EXPAND,
};
use crate::launcher::LauncherState;
use crate::palette::SettingRow;
use crate::shell::{FILE_SEARCH_ENABLED, FILE_SEARCH_SHOW};
use crate::tools::{self, KEY_COLOR_PICKER_FORMAT, KEY_OCR_ENGINE, KEY_OCR_LANGUAGE, KEY_OCR_MODE};
use crate::translate::{
    self, TranslateProvider, KEY_TRANSLATE_OPENAI_MODEL, KEY_TRANSLATE_OPENAI_URL,
    KEY_TRANSLATE_PROVIDER, KEY_TRANSLATE_TARGET,
};

use super::state::{
    pop_to_root_policy, toast, NativeContext, HOTKEY_PRESETS, KEY_LAUNCHER_HOTKEY,
    KEY_POP_TO_ROOT_SECS, KEY_POSITION_X, KEY_POSITION_Y, KEY_RECORD_CMD_HOTKEY_PREFIX,
    KEY_RECORD_LAUNCHER_HOTKEY, KEY_RESET_WINDOW_POSITION, KEY_TRANSLATE_API_KEY_EDIT,
    KEY_WINDOW_MANAGEMENT_ENABLED,
};

pub(super) fn theme_from_settings(settings: &WindowsSettings) -> Theme {
    let sys_dark = tc_platform_win::apps_use_dark_theme();
    let preset = settings
        .get(KEY_THEME_PRESET)
        .map(|s| ThemePreset::parse(&s))
        .unwrap_or(ThemePreset::Auto);
    if preset != ThemePreset::Auto {
        return Theme::from_preset(preset, sys_dark);
    }
    let appearance = settings.get(tc_palette::KEY_APPEARANCE).unwrap_or_default();
    match appearance.trim().to_ascii_lowercase().as_str() {
        "light" => Theme::light(),
        "dark" => Theme::dark(),
        _ => Theme::from_preset(ThemePreset::Auto, sys_dark),
    }
}

pub(super) fn has_custom_window_position(settings: &WindowsSettings) -> bool {
    settings
        .get(KEY_POSITION_X)
        .and_then(|s| s.trim().parse::<i32>().ok())
        .is_some()
        && settings
            .get(KEY_POSITION_Y)
            .and_then(|s| s.trim().parse::<i32>().ok())
            .is_some()
}

pub(super) fn save_captured_hotkey(
    ctx: &NativeContext,
    command_target: Option<(&str, &str, bool)>,
    trigger: HotkeyTrigger,
) -> (ToastKind, String) {
    let formatted = trigger.format();
    match command_target {
        None => {
            if let Some(conflict) = hotkeys::check_hotkey_conflict(
                &*ctx.settings,
                trigger,
                Some(BINDING_LAUNCHER_TOGGLE),
            ) {
                (ToastKind::Error, hotkeys::conflict_message(conflict))
            } else {
                let _ = hotkeys::save_launcher_hotkey(&*ctx.settings, trigger);
                ctx.hotkeys.reload_bindings(&ctx.settings);
                (
                    ToastKind::Success,
                    format!("Launcher hotkey set to {formatted}"),
                )
            }
        }
        Some((entry_id, title, compact_toast)) => {
            let binding_id = hotkeys::command_binding_id(entry_id);
            if let Some(conflict) =
                hotkeys::check_hotkey_conflict(&*ctx.settings, trigger, Some(&binding_id))
            {
                (ToastKind::Error, hotkeys::conflict_message(conflict))
            } else {
                let _ = hotkeys::set_command_hotkey(&*ctx.settings, entry_id, Some(trigger));
                ctx.hotkeys.reload_bindings(&ctx.settings);
                let msg = if compact_toast {
                    format!("{title}: {formatted}")
                } else {
                    format!("Hotkey {formatted} bound to {title}")
                };
                (ToastKind::Success, msg)
            }
        }
    }
}

fn srow(
    key: impl Into<String>,
    label: impl Into<String>,
    value: impl Into<String>,
    options: &[&str],
) -> SettingRow {
    SettingRow {
        key: key.into(),
        label: label.into(),
        value: value.into(),
        options: options.iter().map(|s| (*s).to_string()).collect(),
    }
}

fn bool_srow(key: &str, label: &str, on: bool) -> SettingRow {
    srow(
        key,
        label,
        if on { "true" } else { "false" },
        &["true", "false"],
    )
}

pub(super) fn collect_settings_rows(ctx: &NativeContext, query: &str) -> Vec<SettingRow> {
    let mut rows: Vec<SettingRow> = ctx
        .palette
        .settings_rows()
        .into_iter()
        .filter(|r| r.key != tc_palette::KEY_POP_TO_ROOT)
        .collect();

    let current_hotkey = hotkeys::configured_launcher_hotkey(&*ctx.settings).format();
    let hyperkey_on = hotkeys::hyperkey_enabled(&*ctx.settings);
    let snippets_expand_on = hotkeys::snippets_auto_expand_enabled(&*ctx.settings);
    let wm_on = ctx.settings.get(KEY_WINDOW_MANAGEMENT_ENABLED).as_deref() != Some("false");
    let fs_on = ctx.settings.get(FILE_SEARCH_ENABLED).as_deref() != Some("false");
    let fs_show = ctx.settings.get(FILE_SEARCH_SHOW).as_deref() != Some("false");
    let pop_policy = pop_to_root_policy(&ctx.settings);
    let has_custom_pos = has_custom_window_position(&ctx.settings);

    let ocr_engine_value = tools::ocr_engine_display(tools::configured_ocr_engine(&*ctx.settings));
    let ocr_language_value = tools::ocr_language_display(
        &tools::configured_ocr_language(&*ctx.settings),
        &tc_platform_win::available_ocr_languages(),
    );
    let ocr_mode_value = match tools::configured_ocr_mode(&*ctx.settings) {
        OcrFormatMode::Smart => "Smart (NormCap)",
        OcrFormatMode::Raw => "Raw",
    };
    let color_picker_format_value = tools::configured_color_format(&*ctx.settings).label();
    let translate_target = translate::configured_target_language(&*ctx.settings);
    let translate_provider = translate::configured_provider(&*ctx.settings);

    let mut extra = vec![
        srow(
            KEY_RECORD_LAUNCHER_HOTKEY,
            "Record Launcher Hotkey",
            &current_hotkey,
            &[],
        ),
        srow(
            KEY_HOTKEY_LAUNCHER,
            "Launcher Hotkey Preset",
            current_hotkey,
            &HOTKEY_PRESETS,
        ),
        bool_srow(KEY_HOTKEY_HYPERKEY, "CapsLock Hyperkey", hyperkey_on),
        srow(
            KEY_OCR_ENGINE,
            "OCR Engine",
            ocr_engine_value,
            &["PP-OCRv6 (Neural)", "Windows (WinRT)"],
        ),
        srow(KEY_OCR_LANGUAGE, "OCR Language", ocr_language_value, &[]),
        srow(
            KEY_OCR_MODE,
            "OCR Formatting Mode",
            ocr_mode_value,
            &["Smart (NormCap)", "Raw"],
        ),
        srow(
            KEY_COLOR_PICKER_FORMAT,
            "Color Picker Default Format",
            color_picker_format_value,
            &["HEX", "RGB", "HSL", "OKLCH"],
        ),
        SettingRow {
            key: KEY_TRANSLATE_TARGET.to_string(),
            label: "Translate Target Language".to_string(),
            value: translate_target.label.to_string(),
            options: translate::TARGET_LANGUAGES
                .iter()
                .map(|t| t.label.to_string())
                .collect(),
        },
        srow(
            KEY_TRANSLATE_PROVIDER,
            "Translate Provider",
            translate_provider.label(),
            &[
                TranslateProvider::GoogleFree.label(),
                TranslateProvider::DeepL.label(),
                TranslateProvider::OpenAiCompat.label(),
            ],
        ),
    ];

    if let Some(secret_key) = translate_provider.secret_key() {
        let key_status = if tc_platform_win::secrets::has_secret(secret_key) {
            "Configured (DPAPI)"
        } else {
            "Not Set"
        };
        extra.push(srow(
            KEY_TRANSLATE_API_KEY_EDIT,
            format!("{} API Key", translate_provider.short_label()),
            key_status,
            &[],
        ));
    }
    if translate_provider == TranslateProvider::OpenAiCompat {
        extra.push(srow(
            KEY_TRANSLATE_OPENAI_URL,
            "Translate Endpoint URL",
            translate::configured_openai_base_url(&*ctx.settings),
            &[],
        ));
        extra.push(srow(
            KEY_TRANSLATE_OPENAI_MODEL,
            "Translate Model",
            translate::configured_openai_model(&*ctx.settings),
            &[],
        ));
    }

    for &(entry_id, label, _) in hotkeys::DEFAULT_COMMAND_HOTKEYS {
        let current = hotkeys::get_command_hotkey(&*ctx.settings, entry_id)
            .map_or_else(|| "Not Set".to_string(), |t| t.format());
        extra.push(srow(
            format!("{KEY_RECORD_CMD_HOTKEY_PREFIX}{entry_id}"),
            format!("{label} Hotkey"),
            current,
            &[],
        ));
    }

    extra.extend([
        bool_srow(
            KEY_SNIPPETS_AUTO_EXPAND,
            "Auto-Expand Snippets",
            snippets_expand_on,
        ),
        bool_srow(KEY_WINDOW_MANAGEMENT_ENABLED, "Window Management", wm_on),
        bool_srow(FILE_SEARCH_ENABLED, "File Search Indexing", fs_on),
        bool_srow(FILE_SEARCH_SHOW, "Show Files in Launcher", fs_show),
    ]);
    for (idx, item) in extra.into_iter().enumerate() {
        rows.insert(idx, item);
    }

    let theme_preset = ctx
        .settings
        .get(KEY_THEME_PRESET)
        .map_or(ThemePreset::Auto, |s| ThemePreset::parse(&s));

    rows.insert(
        0,
        SettingRow {
            key: KEY_THEME_PRESET.to_string(),
            label: "Theme Preset".to_string(),
            value: theme_preset.label().to_string(),
            options: ThemePreset::ALL
                .iter()
                .map(|p| p.label().to_string())
                .collect(),
        },
    );

    rows.push(srow(
        KEY_RESET_WINDOW_POSITION,
        "Reset Window Position",
        if has_custom_pos { "Custom" } else { "Centered" },
        &[],
    ));
    rows.push(srow(
        KEY_POP_TO_ROOT_SECS,
        "Pop to Root Search",
        pop_policy.label(),
        &[
            "Immediately (0s)",
            "30 seconds",
            "1 minute",
            "5 minutes",
            "Never",
        ],
    ));

    let trimmed = query.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return rows;
    }
    rows.into_iter()
        .filter(|row| {
            row.label.to_ascii_lowercase().contains(&trimmed)
                || row.value.to_ascii_lowercase().contains(&trimmed)
        })
        .collect()
}

pub(super) fn advance_native_setting(
    ctx: &NativeContext,
    launcher: &Arc<LauncherState>,
    handle_slot: &Arc<Mutex<Option<PaletteHandle>>>,
    key: &str,
) -> Option<ToastModel> {
    match key {
        KEY_THEME_PRESET => {
            let next = ctx
                .settings
                .get(KEY_THEME_PRESET)
                .map_or(ThemePreset::Auto, |s| ThemePreset::parse(&s))
                .next();
            let _ = ctx.settings.set(KEY_THEME_PRESET, next.id());
            return Some(toast(
                ToastKind::Success,
                format!("Theme: {}", next.label()),
            ));
        }
        KEY_HOTKEY_LAUNCHER | KEY_LAUNCHER_HOTKEY => {
            let current = hotkeys::configured_launcher_hotkey(&*ctx.settings).format();
            let pos = HOTKEY_PRESETS
                .iter()
                .position(|preset| preset.eq_ignore_ascii_case(&current))
                .map_or(0, |i| (i + 1) % HOTKEY_PRESETS.len());
            if let Some(trigger) = HotkeyTrigger::parse(HOTKEY_PRESETS[pos]) {
                let _ = hotkeys::save_launcher_hotkey(&*ctx.settings, trigger);
                ctx.hotkeys.reload_bindings(&ctx.settings);
            }
            return None;
        }
        KEY_HOTKEY_HYPERKEY => {
            let now_on = !hotkeys::hyperkey_enabled(&*ctx.settings);
            let _ = hotkeys::set_hyperkey_enabled_setting(&*ctx.settings, now_on);
            ctx.hotkeys.set_hyperkey_enabled(now_on);
            return None;
        }
        KEY_OCR_ENGINE => {
            let next = tools::toggle_ocr_engine(&*ctx.settings);
            return Some(toast(
                ToastKind::Success,
                format!("OCR engine: {}", next.label()),
            ));
        }
        KEY_TRANSLATE_TARGET => {
            let next = translate::cycle_target_language(&*ctx.settings);
            return Some(toast(
                ToastKind::Success,
                format!("Translate target: {}", next.label),
            ));
        }
        KEY_TRANSLATE_PROVIDER => {
            let next = translate::cycle_provider(&*ctx.settings);
            return Some(toast(
                ToastKind::Success,
                format!("Translate provider: {}", next.label()),
            ));
        }
        KEY_OCR_LANGUAGE => {
            return match tools::cycle_ocr_language(&*ctx.settings) {
                Ok(label) => Some(toast(ToastKind::Success, format!("OCR language: {label}"))),
                Err(msg) => {
                    tc_ui::show_hud(msg, tools::settings_prefers_dark(&*ctx.settings));
                    Some(toast(ToastKind::Info, msg))
                }
            };
        }
        KEY_OCR_MODE => {
            let next = tools::toggle_ocr_mode(&*ctx.settings);
            return Some(toast(
                ToastKind::Success,
                format!("OCR mode: {}", next.label()),
            ));
        }
        KEY_COLOR_PICKER_FORMAT => {
            let next = tools::cycle_color_format(&*ctx.settings);
            return Some(toast(
                ToastKind::Success,
                format!("Color format: {}", next.label()),
            ));
        }
        KEY_SNIPPETS_AUTO_EXPAND => {
            let now_on = !hotkeys::snippets_auto_expand_enabled(&*ctx.settings);
            let _ = hotkeys::set_snippets_auto_expand_setting(&*ctx.settings, now_on);
            ctx.hotkeys
                .sync_snippet_keywords(&ctx.settings, Arc::clone(&ctx.features));
            return None;
        }
        KEY_WINDOW_MANAGEMENT_ENABLED => {
            let now_on =
                ctx.settings.get(KEY_WINDOW_MANAGEMENT_ENABLED).as_deref() == Some("false");
            let _ = ctx.settings.set(
                KEY_WINDOW_MANAGEMENT_ENABLED,
                if now_on { "true" } else { "false" },
            );
            launcher.set_show_window_commands(now_on);
            return None;
        }
        KEY_POP_TO_ROOT_SECS => {
            let next = pop_to_root_policy(&ctx.settings).next();
            let _ = ctx.settings.set(KEY_POP_TO_ROOT_SECS, next.stored_value());
            return None;
        }
        FILE_SEARCH_ENABLED => {
            let now_on = ctx.settings.get(FILE_SEARCH_ENABLED).as_deref() == Some("false");
            let _ = ctx
                .settings
                .set(FILE_SEARCH_ENABLED, if now_on { "true" } else { "false" });
            if now_on {
                ctx.features
                    .trigger_file_index(Arc::clone(launcher), Some(Arc::clone(handle_slot)));
            }
            return None;
        }
        FILE_SEARCH_SHOW => {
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
            return None;
        }
        _ => {}
    }

    if let Some(next) = ctx.palette.advance_setting(key) {
        let _ = ctx.settings.set(key, &next);
        if key == tc_palette::KEY_APPEARANCE {
            let _ = ctx.settings.set(KEY_THEME_PRESET, ThemePreset::Auto.id());
        }
    }
    None
}

pub(super) fn settings_model_for(query: &str, rows: &[SettingRow], selected: usize) -> Model {
    let ui_rows: Vec<Row> = rows
        .iter()
        .map(|row| {
            let (section, glyph, description) = if row.key.starts_with(KEY_RECORD_CMD_HOTKEY_PREFIX) {
                ("Action Hotkeys", "⌨", "Press Enter to record shortcut · Ctrl+D to clear")
            } else {
                match row.key.as_str() {
                    KEY_RECORD_LAUNCHER_HOTKEY => ("Hotkeys", "⏺", "Press Enter, then press any chord or double-tap"),
                    KEY_HOTKEY_LAUNCHER | KEY_LAUNCHER_HOTKEY => ("Hotkeys", "⌘", "Cycle built-in global shortcut presets"),
                    KEY_HOTKEY_HYPERKEY => ("Hotkeys", "✦", "Hold CapsLock as Ctrl+Alt+Shift+Win Hyperkey"),
                    KEY_OCR_ENGINE => ("Screen OCR & Color Picker", "◈", "PP-OCRv6 Small (pure-Rust neural, 50 languages, code & symbols) or Windows WinRT"),
                    KEY_OCR_LANGUAGE => ("Screen OCR & Color Picker", "A", "Cycle Auto (System) and installed Windows OCR language packs (WinRT fallback)"),
                    KEY_OCR_MODE => ("Screen OCR & Color Picker", "¶", "Smart (NormCap) reflows wrapped paragraphs · Raw keeps exact line breaks"),
                    KEY_COLOR_PICKER_FORMAT => ("Screen OCR & Color Picker", "◉", "Default copy notation for Color Picker & Color Inspector (HEX, RGB, HSL, OKLCH)"),
                    KEY_TRANSLATE_TARGET => ("Screen Translate", "🌐", "Default target language for Screen Translate (Ctrl+Alt+L · Tab switches live)"),
                    KEY_TRANSLATE_PROVIDER => ("Screen Translate", "🌐", "Google (Free, zero setup), DeepL API, or OpenAI-compatible / local Ollama"),
                    KEY_TRANSLATE_API_KEY_EDIT => ("Screen Translate", "🔑", "Press Enter to save or clear API key (encrypted with Windows DPAPI, never backed up)"),
                    KEY_TRANSLATE_OPENAI_URL => ("Screen Translate", "⚡", "OpenAI-compatible base URL (https://api.openai.com/v1 or http://127.0.0.1:11434/v1)"),
                    KEY_TRANSLATE_OPENAI_MODEL => ("Screen Translate", "⚡", "Model name for OpenAI-compatible translation (e.g. gpt-4o-mini, qwen2.5:7b)"),
                    KEY_SNIPPETS_AUTO_EXPAND => ("Features", "✂", "Auto-expand snippet keywords globally as you type"),
                    KEY_WINDOW_MANAGEMENT_ENABLED => ("Features", "⊞", "Snap windows with Left/Right Half, Maximize, Always on Top"),
                    FILE_SEARCH_ENABLED => ("Features", "F", "Index your user folders live in background"),
                    FILE_SEARCH_SHOW => ("Features", "F", "Include indexed files inside root Launcher results"),
                    KEY_RESET_WINDOW_POSITION => ("General", "⌖", "Drag header/footer to move · Enter or double-click header to re-center"),
                    KEY_POP_TO_ROOT_SECS => ("General", "◷", "Automatically reset sub-screens to Root Search after hiding"),
                    KEY_THEME_PRESET => ("General", "◐", "Cycle 9 curated dark & light mood palettes (contrast-calibrated live)"),
                    tc_palette::KEY_APPEARANCE => ("General", "⚙", "Color theme"),
                    tc_palette::KEY_ANIMATIONS => ("General", "⚙", "Motion & transitions"),
                    tc_palette::KEY_INTERFACE_SIZE => ("General", "⚙", "Palette text scale"),
                    tc_palette::KEY_WINDOW_MODE => ("General", "⚙", "Open as compact search bar or expanded list"),
                    tc_palette::KEY_ESCAPE_BEHAVIOUR => ("General", "⚙", "Action on Esc key"),
                    tc_palette::KEY_POP_TO_ROOT => ("General", "⚙", "Reset screen after hiding"),
                    _ => ("General", "⚙", ""),
                }
            };
            let display_value = match row.value.trim().to_ascii_lowercase().as_str() {
                "true" => "On".to_string(),
                "false" => "Off".to_string(),
                _ => row.value.clone(),
            };
            Row {
                name: row.label.clone(),
                detail: description.to_string(),
                shortcut: display_value,
                icon: Some(Icon::new(glyph, Color::rgb(0x3b, 0x82, 0xf6))),
                section: section.to_string(),
                ..Row::default()
            }
        })
        .collect();

    let count_label = match ui_rows.len() {
        1 => "1 setting".to_string(),
        n => format!("{n} settings"),
    };

    Model {
        query: query.to_string(),
        rows: ui_rows,
        selected,
        footer: count_label.clone(),
        placeholder: "Filter settings…".to_string(),
        header_badge: Some("Settings".to_string()),
        result_count: Some(count_label),
        footer_hints: vec![
            ("↵".to_string(), "Toggle / Cycle".to_string()),
            ("↑↓".to_string(), "Move".to_string()),
            ("Esc".to_string(), "Back".to_string()),
        ],
        back_button: true,
        primary_action: Some("Toggle".to_string()),
        ..Model::default()
    }
}
