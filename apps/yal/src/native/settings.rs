//! Native Settings screen row collection, live theme computation, setting mutation,
//! and settings model formatting.

use std::sync::{Arc, Mutex};

use tc_clipboard::OcrFormatMode;
use tc_platform::Settings;
use tc_platform_win::{HotkeyTrigger, WindowsSettings};
use tc_ui::{Color, Icon, Model, PaletteHandle, Row, Theme, ThemePreset, ToastKind, ToastModel};

/// Persisted curated mood theme preset (`auto`, `obsidian`, `porcelain`, `nordic`, `ember`,
/// `midnight`, `rose-mist`, `glacier`, `amber-dusk`).
pub(super) const KEY_THEME_PRESET: &str = ThemePreset::SETTING_KEY;

use crate::hotkeys::{self, KEY_HOTKEY_HYPERKEY, KEY_HOTKEY_LAUNCHER, KEY_SNIPPETS_AUTO_EXPAND};
use crate::launcher::LauncherState;
use crate::palette::SettingRow;
use crate::shell::{FILE_SEARCH_ENABLED, FILE_SEARCH_SHOW};
use crate::tools::{self, KEY_COLOR_PICKER_FORMAT, KEY_OCR_ENGINE, KEY_OCR_LANGUAGE, KEY_OCR_MODE};
use crate::translate::{
    self, TranslateProvider, KEY_TRANSLATE_OPENAI_MODEL, KEY_TRANSLATE_OPENAI_URL,
    KEY_TRANSLATE_PROVIDER, KEY_TRANSLATE_TARGET,
};

use super::state::{
    pop_to_root_policy, NativeContext, HOTKEY_PRESETS, KEY_LAUNCHER_HOTKEY, KEY_POP_TO_ROOT_SECS,
    KEY_POSITION_X, KEY_POSITION_Y, KEY_RECORD_CMD_HOTKEY_PREFIX, KEY_RECORD_LAUNCHER_HOTKEY,
    KEY_RESET_WINDOW_POSITION, KEY_TRANSLATE_API_KEY_EDIT, KEY_WINDOW_MANAGEMENT_ENABLED,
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
    let appearance = settings
        .get(tc_palette::KEY_APPEARANCE)
        .unwrap_or_else(|| "System".to_string());
    match appearance.trim().to_ascii_lowercase().as_str() {
        "light" => Theme::light(),
        "dark" => Theme::dark(),
        _ => Theme::from_preset(ThemePreset::Auto, sys_dark),
    }
}

/// Collect all native Settings rows (Hotkey + Feature Toggles + General), filtered by query.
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

    let has_custom_pos = ctx
        .settings
        .get(KEY_POSITION_X)
        .and_then(|s| s.trim().parse::<i32>().ok())
        .is_some()
        && ctx
            .settings
            .get(KEY_POSITION_Y)
            .and_then(|s| s.trim().parse::<i32>().ok())
            .is_some();

    let ocr_engine_value = tools::ocr_engine_display(tools::configured_ocr_engine(&*ctx.settings));
    let ocr_language_value = tools::ocr_language_display(
        &tools::configured_ocr_language(&*ctx.settings),
        &tc_platform_win::available_ocr_languages(),
    );
    let ocr_mode_value = match tools::configured_ocr_mode(&*ctx.settings) {
        OcrFormatMode::Smart => "Smart (NormCap)",
        OcrFormatMode::Raw => "Raw",
    }
    .to_string();
    let color_picker_format_value = tools::configured_color_format(&*ctx.settings)
        .label()
        .to_string();
    let translate_target = translate::configured_target_language(&*ctx.settings);
    let translate_provider = translate::configured_provider(&*ctx.settings);

    let mut extra = vec![
        SettingRow {
            key: KEY_RECORD_LAUNCHER_HOTKEY.to_string(),
            label: "Record Launcher Hotkey".to_string(),
            value: current_hotkey.clone(),
            options: Vec::new(),
        },
        SettingRow {
            key: KEY_HOTKEY_LAUNCHER.to_string(),
            label: "Launcher Hotkey Preset".to_string(),
            value: current_hotkey,
            options: HOTKEY_PRESETS.iter().map(|s| (*s).to_string()).collect(),
        },
        SettingRow {
            key: KEY_HOTKEY_HYPERKEY.to_string(),
            label: "CapsLock Hyperkey".to_string(),
            value: if hyperkey_on { "true" } else { "false" }.to_string(),
            options: vec!["true".to_string(), "false".to_string()],
        },
        SettingRow {
            key: KEY_OCR_ENGINE.to_string(),
            label: "OCR Engine".to_string(),
            value: ocr_engine_value,
            options: vec![
                "PP-OCRv6 (Neural)".to_string(),
                "Windows (WinRT)".to_string(),
            ],
        },
        SettingRow {
            key: KEY_OCR_LANGUAGE.to_string(),
            label: "OCR Language".to_string(),
            value: ocr_language_value,
            options: Vec::new(),
        },
        SettingRow {
            key: KEY_OCR_MODE.to_string(),
            label: "OCR Formatting Mode".to_string(),
            value: ocr_mode_value,
            options: vec!["Smart (NormCap)".to_string(), "Raw".to_string()],
        },
        SettingRow {
            key: KEY_COLOR_PICKER_FORMAT.to_string(),
            label: "Color Picker Default Format".to_string(),
            value: color_picker_format_value,
            options: vec![
                "HEX".to_string(),
                "RGB".to_string(),
                "HSL".to_string(),
                "OKLCH".to_string(),
            ],
        },
        SettingRow {
            key: KEY_TRANSLATE_TARGET.to_string(),
            label: "Translate Target Language".to_string(),
            value: translate_target.label.to_string(),
            options: translate::TARGET_LANGUAGES
                .iter()
                .map(|t| t.label.to_string())
                .collect(),
        },
        SettingRow {
            key: KEY_TRANSLATE_PROVIDER.to_string(),
            label: "Translate Provider".to_string(),
            value: translate_provider.label().to_string(),
            options: vec![
                TranslateProvider::GoogleFree.label().to_string(),
                TranslateProvider::DeepL.label().to_string(),
                TranslateProvider::OpenAiCompat.label().to_string(),
            ],
        },
    ];

    if let Some(secret_key) = translate_provider.secret_key() {
        let key_status = if tc_platform_win::secrets::has_secret(secret_key) {
            "Configured (DPAPI)"
        } else {
            "Not Set"
        };
        extra.push(SettingRow {
            key: KEY_TRANSLATE_API_KEY_EDIT.to_string(),
            label: format!("{} API Key", translate_provider.short_label()),
            value: key_status.to_string(),
            options: Vec::new(),
        });
    }
    if translate_provider == TranslateProvider::OpenAiCompat {
        extra.push(SettingRow {
            key: KEY_TRANSLATE_OPENAI_URL.to_string(),
            label: "Translate Endpoint URL".to_string(),
            value: translate::configured_openai_base_url(&*ctx.settings),
            options: Vec::new(),
        });
        extra.push(SettingRow {
            key: KEY_TRANSLATE_OPENAI_MODEL.to_string(),
            label: "Translate Model".to_string(),
            value: translate::configured_openai_model(&*ctx.settings),
            options: Vec::new(),
        });
    }

    for &(entry_id, label, _) in hotkeys::DEFAULT_COMMAND_HOTKEYS {
        let current = hotkeys::get_command_hotkey(&*ctx.settings, entry_id)
            .map(|t| t.format())
            .unwrap_or_else(|| "Not Set".to_string());
        extra.push(SettingRow {
            key: format!("{KEY_RECORD_CMD_HOTKEY_PREFIX}{entry_id}"),
            label: format!("{label} Hotkey"),
            value: current,
            options: Vec::new(),
        });
    }

    extra.extend([
        SettingRow {
            key: KEY_SNIPPETS_AUTO_EXPAND.to_string(),
            label: "Auto-Expand Snippets".to_string(),
            value: if snippets_expand_on { "true" } else { "false" }.to_string(),
            options: vec!["true".to_string(), "false".to_string()],
        },
        SettingRow {
            key: KEY_WINDOW_MANAGEMENT_ENABLED.to_string(),
            label: "Window Management".to_string(),
            value: if wm_on { "true" } else { "false" }.to_string(),
            options: vec!["true".to_string(), "false".to_string()],
        },
        SettingRow {
            key: FILE_SEARCH_ENABLED.to_string(),
            label: "File Search Indexing".to_string(),
            value: if fs_on { "true" } else { "false" }.to_string(),
            options: vec!["true".to_string(), "false".to_string()],
        },
        SettingRow {
            key: FILE_SEARCH_SHOW.to_string(),
            label: "Show Files in Launcher".to_string(),
            value: if fs_show { "true" } else { "false" }.to_string(),
            options: vec!["true".to_string(), "false".to_string()],
        },
    ]);
    for (idx, item) in extra.into_iter().enumerate() {
        rows.insert(idx, item);
    }

    let theme_preset = ctx
        .settings
        .get(KEY_THEME_PRESET)
        .map(|s| ThemePreset::parse(&s))
        .unwrap_or(ThemePreset::Auto);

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

    rows.push(SettingRow {
        key: KEY_RESET_WINDOW_POSITION.to_string(),
        label: "Reset Window Position".to_string(),
        value: if has_custom_pos { "Custom" } else { "Centered" }.to_string(),
        options: Vec::new(),
    });

    rows.push(SettingRow {
        key: KEY_POP_TO_ROOT_SECS.to_string(),
        label: "Pop to Root Search".to_string(),
        value: pop_policy.label().to_string(),
        options: vec![
            "Immediately (0s)".to_string(),
            "30 seconds".to_string(),
            "1 minute".to_string(),
            "5 minutes".to_string(),
            "Never".to_string(),
        ],
    });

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

/// Cycle one setting in native Settings, persist it, and apply it live.
pub(super) fn advance_native_setting(
    ctx: &NativeContext,
    launcher: &Arc<LauncherState>,
    handle_slot: &Arc<Mutex<Option<PaletteHandle>>>,
    key: &str,
) -> Option<ToastModel> {
    if key == KEY_THEME_PRESET {
        let current = ctx
            .settings
            .get(KEY_THEME_PRESET)
            .map(|s| ThemePreset::parse(&s))
            .unwrap_or(ThemePreset::Auto);
        let next = current.next();
        let _ = ctx.settings.set(KEY_THEME_PRESET, next.id());
        return Some(ToastModel {
            kind: ToastKind::Success,
            message: format!("Theme: {}", next.label()),
        });
    }

    if key == KEY_HOTKEY_LAUNCHER || key == KEY_LAUNCHER_HOTKEY {
        let current = hotkeys::configured_launcher_hotkey(&*ctx.settings).format();
        let pos = HOTKEY_PRESETS
            .iter()
            .position(|preset| preset.eq_ignore_ascii_case(&current))
            .map(|i| (i + 1) % HOTKEY_PRESETS.len())
            .unwrap_or(0);
        let next = HOTKEY_PRESETS[pos];
        if let Some(trigger) = HotkeyTrigger::parse(next) {
            let _ = hotkeys::save_launcher_hotkey(&*ctx.settings, trigger);
            ctx.hotkeys.reload_bindings(&ctx.settings);
        }
        return None;
    }

    if key == KEY_HOTKEY_HYPERKEY {
        let now_on = !hotkeys::hyperkey_enabled(&*ctx.settings);
        let _ = hotkeys::set_hyperkey_enabled_setting(&*ctx.settings, now_on);
        ctx.hotkeys.set_hyperkey_enabled(now_on);
        return None;
    }

    if key == KEY_OCR_ENGINE {
        let next = tools::toggle_ocr_engine(&*ctx.settings);
        return Some(ToastModel {
            kind: ToastKind::Success,
            message: format!("OCR engine: {}", next.label()),
        });
    }

    if key == KEY_TRANSLATE_TARGET {
        let next = translate::cycle_target_language(&*ctx.settings);
        return Some(ToastModel {
            kind: ToastKind::Success,
            message: format!("Translate target: {}", next.label),
        });
    }

    if key == KEY_TRANSLATE_PROVIDER {
        let next = translate::cycle_provider(&*ctx.settings);
        return Some(ToastModel {
            kind: ToastKind::Success,
            message: format!("Translate provider: {}", next.label()),
        });
    }

    if key == KEY_OCR_LANGUAGE {
        return match tools::cycle_ocr_language(&*ctx.settings) {
            Ok(label) => Some(ToastModel {
                kind: ToastKind::Success,
                message: format!("OCR language: {label}"),
            }),
            Err(msg) => {
                tc_ui::show_hud(msg, tools::settings_prefers_dark(&*ctx.settings));
                Some(ToastModel {
                    kind: ToastKind::Info,
                    message: msg.to_string(),
                })
            }
        };
    }

    if key == KEY_OCR_MODE {
        let next = tools::toggle_ocr_mode(&*ctx.settings);
        return Some(ToastModel {
            kind: ToastKind::Success,
            message: format!("OCR mode: {}", next.label()),
        });
    }

    if key == KEY_COLOR_PICKER_FORMAT {
        let next = tools::cycle_color_format(&*ctx.settings);
        return Some(ToastModel {
            kind: ToastKind::Success,
            message: format!("Color format: {}", next.label()),
        });
    }

    if key == KEY_SNIPPETS_AUTO_EXPAND {
        let now_on = !hotkeys::snippets_auto_expand_enabled(&*ctx.settings);
        let _ = hotkeys::set_snippets_auto_expand_setting(&*ctx.settings, now_on);
        ctx.hotkeys
            .sync_snippet_keywords(&ctx.settings, Arc::clone(&ctx.features));
        return None;
    }

    if key == KEY_WINDOW_MANAGEMENT_ENABLED {
        let currently_on =
            ctx.settings.get(KEY_WINDOW_MANAGEMENT_ENABLED).as_deref() != Some("false");
        let now_on = !currently_on;
        let _ = ctx.settings.set(
            KEY_WINDOW_MANAGEMENT_ENABLED,
            if now_on { "true" } else { "false" },
        );
        launcher.set_show_window_commands(now_on);
        return None;
    }

    if key == KEY_POP_TO_ROOT_SECS {
        let next = pop_to_root_policy(&ctx.settings).next();
        let _ = ctx.settings.set(KEY_POP_TO_ROOT_SECS, next.stored_value());
        return None;
    }

    if key == FILE_SEARCH_ENABLED {
        let currently_on = ctx.settings.get(FILE_SEARCH_ENABLED).as_deref() != Some("false");
        let now_on = !currently_on;
        let _ = ctx
            .settings
            .set(FILE_SEARCH_ENABLED, if now_on { "true" } else { "false" });
        if now_on {
            ctx.features
                .trigger_file_index(Arc::clone(launcher), Some(Arc::clone(handle_slot)));
        }
        return None;
    }

    if key == FILE_SEARCH_SHOW {
        let currently_on = ctx.settings.get(FILE_SEARCH_SHOW).as_deref() != Some("false");
        let now_on = !currently_on;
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

    if let Some(next) = ctx.palette.advance_setting(key) {
        let _ = ctx.settings.set(key, &next);
        // Switching Appearance (System / Dark / Light) resets any fixed mood preset
        // back to Auto so the Appearance choice always takes visible effect immediately.
        if key == tc_palette::KEY_APPEARANCE {
            let _ = ctx.settings.set(KEY_THEME_PRESET, ThemePreset::Auto.id());
        }
    }
    None
}

/// The palette's content for the native Settings screen.
pub(super) fn settings_model_for(query: &str, rows: &[SettingRow], selected: usize) -> Model {
    let ui_rows: Vec<Row> = rows
        .iter()
        .map(|row| {
            let is_cmd_hotkey = row.key.starts_with(KEY_RECORD_CMD_HOTKEY_PREFIX);
            let section = if is_cmd_hotkey {
                "Action Hotkeys"
            } else {
                match row.key.as_str() {
                    KEY_RECORD_LAUNCHER_HOTKEY
                    | KEY_HOTKEY_LAUNCHER
                    | KEY_LAUNCHER_HOTKEY
                    | KEY_HOTKEY_HYPERKEY => "Hotkeys",
                    KEY_OCR_ENGINE
                    | KEY_OCR_LANGUAGE
                    | KEY_OCR_MODE
                    | KEY_COLOR_PICKER_FORMAT => "Screen OCR & Color Picker",
                    KEY_TRANSLATE_TARGET
                    | KEY_TRANSLATE_PROVIDER
                    | KEY_TRANSLATE_API_KEY_EDIT
                    | KEY_TRANSLATE_OPENAI_URL
                    | KEY_TRANSLATE_OPENAI_MODEL => "Screen Translate",
                    KEY_SNIPPETS_AUTO_EXPAND
                    | KEY_WINDOW_MANAGEMENT_ENABLED
                    | FILE_SEARCH_ENABLED
                    | FILE_SEARCH_SHOW => "Features",
                    _ => "General",
                }
            };
            let glyph = if is_cmd_hotkey {
                "⌨"
            } else {
                match row.key.as_str() {
                    KEY_RECORD_LAUNCHER_HOTKEY => "⏺",
                    KEY_HOTKEY_LAUNCHER | KEY_LAUNCHER_HOTKEY => "⌘",
                    KEY_HOTKEY_HYPERKEY => "✦",
                    KEY_OCR_ENGINE => "◈",
                    KEY_OCR_LANGUAGE => "A",
                    KEY_OCR_MODE => "¶",
                    KEY_COLOR_PICKER_FORMAT => "◉",
                    KEY_TRANSLATE_TARGET | KEY_TRANSLATE_PROVIDER => "🌐",
                    KEY_TRANSLATE_API_KEY_EDIT => "🔑",
                    KEY_TRANSLATE_OPENAI_URL | KEY_TRANSLATE_OPENAI_MODEL => "⚡",
                    KEY_SNIPPETS_AUTO_EXPAND => "✂",
                    KEY_WINDOW_MANAGEMENT_ENABLED => "⊞",
                    FILE_SEARCH_ENABLED | FILE_SEARCH_SHOW => "F",
                    KEY_RESET_WINDOW_POSITION => "⌖",
                    KEY_POP_TO_ROOT_SECS => "◷",
                    KEY_THEME_PRESET => "◐",
                    _ => "⚙",
                }
            };
            let display_value = match row.value.trim().to_ascii_lowercase().as_str() {
                "true" => "On".to_string(),
                "false" => "Off".to_string(),
                _ => row.value.clone(),
            };
            let description = if is_cmd_hotkey {
                "Press Enter to record shortcut · Ctrl+D to clear"
            } else {
                match row.key.as_str() {
                    KEY_RECORD_LAUNCHER_HOTKEY => "Press Enter, then press any chord or double-tap",
                    KEY_THEME_PRESET => {
                        "Cycle 9 curated dark & light mood palettes (contrast-calibrated live)"
                    }
                    KEY_HOTKEY_LAUNCHER | KEY_LAUNCHER_HOTKEY => {
                        "Cycle built-in global shortcut presets"
                    }
                    KEY_HOTKEY_HYPERKEY => "Hold CapsLock as Ctrl+Alt+Shift+Win Hyperkey",
                    KEY_OCR_ENGINE => {
                        "PP-OCRv6 Small (pure-Rust neural, 50 languages, code & symbols) or Windows WinRT"
                    }
                    KEY_OCR_LANGUAGE => {
                        "Cycle Auto (System) and installed Windows OCR language packs (WinRT fallback)"
                    }
                    KEY_OCR_MODE => {
                        "Smart (NormCap) reflows wrapped paragraphs · Raw keeps exact line breaks"
                    }
                    KEY_COLOR_PICKER_FORMAT => {
                        "Default copy notation for Color Picker & Color Inspector (HEX, RGB, HSL, OKLCH)"
                    }
                    KEY_TRANSLATE_TARGET => {
                        "Default target language for Screen Translate (Ctrl+Alt+L · Tab switches live)"
                    }
                    KEY_TRANSLATE_PROVIDER => {
                        "Google (Free, zero setup), DeepL API, or OpenAI-compatible / local Ollama"
                    }
                    KEY_TRANSLATE_API_KEY_EDIT => {
                        "Press Enter to save or clear API key (encrypted with Windows DPAPI, never backed up)"
                    }
                    KEY_TRANSLATE_OPENAI_URL => {
                        "OpenAI-compatible base URL (https://api.openai.com/v1 or http://127.0.0.1:11434/v1)"
                    }
                    KEY_TRANSLATE_OPENAI_MODEL => {
                        "Model name for OpenAI-compatible translation (e.g. gpt-4o-mini, qwen2.5:7b)"
                    }
                    KEY_SNIPPETS_AUTO_EXPAND => "Auto-expand snippet keywords globally as you type",
                    KEY_WINDOW_MANAGEMENT_ENABLED => {
                        "Snap windows with Left/Right Half, Maximize, Always on Top"
                    }
                    FILE_SEARCH_ENABLED => "Index your user folders live in background",
                    FILE_SEARCH_SHOW => "Include indexed files inside root Launcher results",
                    KEY_RESET_WINDOW_POSITION => {
                        "Drag header/footer to move · Enter or double-click header to re-center"
                    }
                    KEY_POP_TO_ROOT_SECS => {
                        "Automatically reset sub-screens to Root Search after hiding"
                    }
                    tc_palette::KEY_APPEARANCE => "Color theme",
                    tc_palette::KEY_ANIMATIONS => "Motion & transitions",
                    tc_palette::KEY_INTERFACE_SIZE => "Palette text scale",
                    tc_palette::KEY_WINDOW_MODE => "Open as compact search bar or expanded list",
                    tc_palette::KEY_ESCAPE_BEHAVIOUR => "Action on Esc key",
                    tc_palette::KEY_POP_TO_ROOT => "Reset screen after hiding",
                    _ => "",
                }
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
        hovered: None,
        footer: count_label.clone(),
        placeholder: "Filter settings…".to_string(),
        header_badge: Some("Settings".to_string()),
        result_count: Some(count_label),
        footer_hints: vec![
            ("↵".to_string(), "Toggle / Cycle".to_string()),
            ("↑↓".to_string(), "Move".to_string()),
            ("Esc".to_string(), "Back".to_string()),
        ],
        scroll_offset: 0.0,
        grid: None,
        back_button: true,
        primary_action: Some("Toggle".to_string()),
        ..Model::default()
    }
}
