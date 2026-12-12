use tc_platform_win::WindowsSettings;
use tc_ui::{Color, IconBitmap};

use crate::features::FeatureStores;
use crate::hotkeys::HotkeyController;
use crate::launcher::{
    ResultRow, CALCULATOR_SECTION, CMD_COLOR_PICKER, CMD_SCREEN_OCR, COMMAND_SECTION,
    CUSTOM_COMMAND_SECTION, FILE_SECTION, SYSTEM_ACTION_SECTION, WINDOW_COMMAND_SECTION,
};
use crate::onboarding::OnboardingBridge;
use crate::palette::{PaletteState, SettingRow};
use crate::tools::{
    ToolsBridge, KEY_COLOR_PICKER_FORMAT, KEY_OCR_ENGINE, KEY_OCR_LANGUAGE, KEY_OCR_MODE,
};
use crate::win_settings::WIN_SETTING_SECTION;

use super::render_model::*;
use super::settings::*;
use super::state::*;
use super::*;
use tc_apps::{Program, Source};

fn result(name: &str, detail: &str, kind: &str) -> ResultRow {
    ResultRow {
        id: format!("app:{name}"),
        name: name.to_string(),
        detail: detail.to_string(),
        kind: kind.to_string(),
        target: name.to_string(),
        needs_confirm: false,
        arguments: Vec::new(),
        is_dir: None,
        calc_source_badge: None,
        calc_badge: None,
        color_swatch: None,
    }
}

#[test]
fn a_result_becomes_a_row_with_its_name_and_detail() {
    let row = row_of(&result("Notepad", "Documents", APPLICATIONS), "no", false);
    assert_eq!(row.name, "Notepad");
    assert_eq!(row.detail, "Documents");
    assert_eq!(row.icon.map(|icon| icon.letter), Some("N".to_string()));
    assert_eq!(row.section, APPLICATIONS);
}

#[test]
fn calculator_result_renders_as_hero_card_with_badge() {
    let mut calc = result("17.00 USD", "20% tip on $85", CALCULATOR_SECTION);
    calc.calc_badge = Some("Tip".to_string());
    let row = row_of(&calc, "20% tip on $85", false);
    assert!(row.is_calculator);
    assert_eq!(row.name, "17.00 USD");
    assert_eq!(row.detail, "20% tip on $85");
    assert_eq!(row.badge, "Tip");
}

#[test]
fn the_letter_is_the_first_one_and_it_is_upper_case() {
    assert_eq!(letter_of("notepad"), "N");
    assert_eq!(letter_of("Éclair"), "É");
    assert_eq!(letter_of("7-Zip"), "7");
}

#[test]
fn a_row_with_no_name_still_has_a_tile() {
    assert_eq!(letter_of(""), "·");
}

#[test]
fn each_section_has_its_own_colour() {
    let applications = color_of(APPLICATIONS);
    let files = color_of(FILE_SECTION);
    let commands = color_of(COMMAND_SECTION);
    assert_ne!(applications, files);
    assert_ne!(files, commands);
    assert_ne!(applications, commands);
}

#[test]
fn a_section_nobody_heard_of_gets_the_neutral_colour() {
    assert_eq!(color_of("Something Else"), Color::rgb(0x9a, 0x9a, 0x9a));
}

#[test]
fn the_model_carries_the_query_and_the_rows() {
    let rows = vec![
        result("Notepad", "Documents", APPLICATIONS),
        result("Notes.txt", "Desktop", FILE_SECTION),
    ];
    let model = model_for("no", &rows);
    assert_eq!(model.query, "no");
    assert_eq!(model.rows.len(), 2);
    assert_eq!(model.rows[0].name, "Notepad");
    assert_eq!(model.rows[1].name, "Notes.txt");
    assert_eq!(model.selected, 0);
    assert!(!model.footer_hints.is_empty());
}

#[test]
fn an_empty_result_set_is_an_empty_list() {
    let model = model_for("nothing", &[]);
    assert!(model.rows.is_empty());
    assert_eq!(model.query, "nothing");
}

#[test]
fn settings_model_displays_current_values_in_shortcut_column() {
    let rows = vec![SettingRow {
        key: KEY_LAUNCHER_HOTKEY.to_string(),
        label: "Launcher Hotkey".to_string(),
        value: "Alt+Space".to_string(),
        options: vec!["Alt+Space".to_string(), "Ctrl+Space".to_string()],
    }];
    let model = settings_model_for("", &rows, 0);
    assert_eq!(model.rows.len(), 1);
    assert_eq!(model.rows[0].name, "Launcher Hotkey");
    assert_eq!(model.rows[0].shortcut, "Alt+Space");
    assert_eq!(model.header_badge.as_deref(), Some("Settings"));
}

#[test]
fn pop_to_root_policy_cycles_and_evaluates_timer_cleanly() {
    assert_eq!(PopToRootPolicy::parse(None), PopToRootPolicy::Immediately);
    assert_eq!(PopToRootPolicy::parse(None).label(), "Immediately (0s)");

    let mut p = PopToRootPolicy::Immediately;
    p = p.next();
    assert_eq!(p, PopToRootPolicy::AfterSecs(30));
    p = p.next();
    assert_eq!(p, PopToRootPolicy::AfterSecs(60));
    p = p.next();
    assert_eq!(p, PopToRootPolicy::AfterSecs(300));
    p = p.next();
    assert_eq!(p, PopToRootPolicy::Never);
    p = p.next();
    assert_eq!(p, PopToRootPolicy::Immediately);

    let now = Instant::now();
    let ten_secs_ago = now.checked_sub(Duration::from_secs(10));
    let two_mins_ago = now.checked_sub(Duration::from_secs(120));

    assert!(PopToRootPolicy::Immediately.should_reset(ten_secs_ago, now));
    assert!(!PopToRootPolicy::AfterSecs(60).should_reset(ten_secs_ago, now));
    if two_mins_ago.is_some() {
        assert!(PopToRootPolicy::AfterSecs(60).should_reset(two_mins_ago, now));
    }
    assert!(!PopToRootPolicy::Never.should_reset(two_mins_ago, now));
}

#[test]
fn root_search_ranks_apps_and_calc_above_windows_settings() {
    let launcher = LauncherState::from_programs(
        vec![Program::new(
            "DisplayCal",
            "C:\\DisplayCal.exe",
            Source::Registry,
        )],
        std::path::PathBuf::from("unused-ranking.json"),
    );
    let rows = build_root_search_rows(&launcher, None, "display");
    assert_eq!(rows[0].kind, APPLICATIONS);
    assert_eq!(rows[0].name, "DisplayCal");
    assert!(rows
        .iter()
        .skip(1)
        .any(|r| r.kind == WIN_SETTING_SECTION && r.target == "ms-settings:display"));
}

#[test]
fn root_search_ranks_builtin_commands_above_windows_settings() {
    let launcher =
        LauncherState::from_programs(Vec::new(), std::path::PathBuf::from("unused-ranking.json"));
    let rows = build_root_search_rows(&launcher, None, "clipboard history");
    assert!(!rows.is_empty());
    assert_eq!(rows[0].kind, COMMAND_SECTION);
    assert_eq!(rows[0].name, "Clipboard History");
    assert!(rows
        .iter()
        .skip(1)
        .any(|r| r.kind == WIN_SETTING_SECTION && r.name == "Clipboard Settings"));
}

#[test]
fn settings_rows_and_model_include_ocr_color_picker_and_action_hotkeys() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let base = std::env::temp_dir().join(format!(
        "yal-native-settings-test-{}-{unique}",
        std::process::id()
    ));
    let paths = tc_platform::Paths {
        data_dir: base.join("data"),
        cache_dir: base.join("cache"),
        home_dir: base.join("home"),
        settings_file: base.join("settings.json"),
    };
    let ctx = NativeContext {
        palette: Arc::new(PaletteState::new()),
        settings: Arc::new(WindowsSettings::load(paths.settings_file.clone())),
        features: Arc::new(FeatureStores::open(&paths)),
        hotkeys: Arc::new(HotkeyController::new()),
        pending_hotkey_command: Arc::new(Mutex::new(None)),
        tools: Arc::new(ToolsBridge::new()),
        onboarding: Arc::new(OnboardingBridge::new()),
    };

    let rows = collect_settings_rows(&ctx, "");
    let ocr_engine_pos = rows.iter().position(|r| r.key == KEY_OCR_ENGINE);
    let ocr_lang_pos = rows.iter().position(|r| r.key == KEY_OCR_LANGUAGE);
    let ocr_mode_pos = rows.iter().position(|r| r.key == KEY_OCR_MODE);
    let color_fmt_pos = rows.iter().position(|r| r.key == KEY_COLOR_PICKER_FORMAT);
    let ocr_hk_key = format!("{KEY_RECORD_CMD_HOTKEY_PREFIX}{CMD_SCREEN_OCR}");
    let color_hk_key = format!("{KEY_RECORD_CMD_HOTKEY_PREFIX}{CMD_COLOR_PICKER}");
    let first_action_hk_pos = rows
        .iter()
        .position(|r| r.key.starts_with(KEY_RECORD_CMD_HOTKEY_PREFIX));
    let ocr_hk_row = rows.iter().find(|r| r.key == ocr_hk_key);
    let color_hk_row = rows.iter().find(|r| r.key == color_hk_key);

    assert!(ocr_engine_pos.is_some());
    assert!(ocr_lang_pos.is_some());
    assert!(ocr_mode_pos.is_some());
    assert!(color_fmt_pos.is_some());
    assert!(first_action_hk_pos.is_some());
    assert!(ocr_engine_pos < ocr_lang_pos);
    assert!(ocr_lang_pos < ocr_mode_pos);
    assert!(ocr_mode_pos < color_fmt_pos);
    assert!(color_fmt_pos < first_action_hk_pos);

    assert_eq!(
        ocr_hk_row.map(|r| r.label.as_str()),
        Some("Extract Text (OCR) Hotkey")
    );
    assert_eq!(
        color_hk_row.map(|r| r.label.as_str()),
        Some("Pick Color Hotkey")
    );

    let model = settings_model_for("", &rows, 0);
    for (label, glyph) in [
        ("OCR Language", "A"),
        ("OCR Formatting Mode", "¶"),
        ("Color Picker Default Format", "◉"),
    ] {
        let ui_row = model.rows.iter().find(|r| r.name == label);
        assert!(ui_row.is_some(), "missing settings row `{label}`");
        if let Some(ui_row) = ui_row {
            assert_eq!(ui_row.section, "Screen OCR & Color Picker");
            assert_eq!(ui_row.icon.as_ref().map(|i| i.letter.as_str()), Some(glyph));
            assert!(!ui_row.detail.is_empty());
        }
    }
    for label in ["Extract Text (OCR) Hotkey", "Pick Color Hotkey"] {
        let ui_row = model.rows.iter().find(|r| r.name == label);
        assert!(ui_row.is_some(), "missing action hotkey row `{label}`");
        if let Some(ui_row) = ui_row {
            assert_eq!(ui_row.section, "Action Hotkeys");
        }
    }

    let _ = std::fs::remove_dir_all(&base);
}

fn test_shown(rows: Vec<ResultRow>, query: &str) -> Shown {
    let icons = Arc::new(Mutex::new(IconCache::default()));
    let (icon_tx, _icon_rx) = std::sync::mpsc::channel();
    let refresh_reasons = Arc::new(AtomicU32::new(0));
    let mut shown = Shown::new(icons, icon_tx, refresh_reasons);
    shown.mode = Mode::Launcher;
    shown.visible = true;
    shown.query = query.to_string();
    shown.rows = rows;
    shown
}

#[test]
fn launcher_selection_fast_path_matches_full_model_for_every_row_kind() {
    assert!(supports_selection_detail_fast_path(&Mode::Launcher));

    let rows = vec![
        result("Notepad", "C:\\Windows\\notepad.exe", APPLICATIONS),
        result("Notes.txt", "C:\\Users\\demo\\Notes.txt", FILE_SECTION),
        result("42", "21 + 21", CALCULATOR_SECTION),
        result("Greeting", "Hello world", SNIPPET_SECTION),
        result("Left Half", "Window layout", WINDOW_COMMAND_SECTION),
        result("Lock Screen", "System action", SYSTEM_ACTION_SECTION),
        result("Deploy", "Custom script", CUSTOM_COMMAND_SECTION),
        result(
            "Display Settings",
            "ms-settings:display",
            WIN_SETTING_SECTION,
        ),
        result("Clipboard History", "Command", COMMAND_SECTION),
        result("GitHub", "https://github.com", QUICKLINK_SECTION),
    ];

    let mut shown = test_shown(rows.clone(), "test");
    let mut fast_model = model_for_with_icons(&shown.query, &shown.rows, false, 0, None, &shown);

    for (idx, row) in rows.iter().enumerate() {
        shown.selected = idx;
        assert!(
            update_model_for_selection(&mut fast_model, None, &mut shown),
            "fast path must succeed for row kind `{}`",
            row.kind
        );
        let full_model = model_for_with_icons(&shown.query, &shown.rows, false, idx, None, &shown);
        assert_eq!(fast_model.query, full_model.query);
        assert_eq!(fast_model.rows, full_model.rows);
        assert_eq!(fast_model.selected, full_model.selected);
        assert_eq!(fast_model.hovered, full_model.hovered);
        assert_eq!(fast_model.scroll_offset, full_model.scroll_offset);
        assert_eq!(fast_model.footer, full_model.footer);
        assert_eq!(fast_model.placeholder, full_model.placeholder);
        assert_eq!(fast_model.result_count, full_model.result_count);
        assert_eq!(fast_model.footer_hints, full_model.footer_hints);
        assert_eq!(fast_model.primary_action, full_model.primary_action);
        assert_eq!(fast_model.compact, full_model.compact);
        assert_eq!(fast_model.header_badge, full_model.header_badge);
        assert_eq!(fast_model.toast, full_model.toast);
        assert_eq!(fast_model.action_menu, full_model.action_menu);
        assert!(fast_model.detail.is_none() && full_model.detail.is_none());
        assert!(fast_model.grid.is_none() && full_model.grid.is_none());
        assert!(fast_model.editor.is_none() && full_model.editor.is_none());
    }
}

#[test]
fn refresh_icons_patches_cached_launcher_rows_without_running_root_search() {
    let rows: Vec<ResultRow> = (0..32)
        .map(|i| result(&format!("App{i}"), "Start Menu", APPLICATIONS))
        .collect();
    let launcher =
        LauncherState::from_programs(Vec::new(), std::path::PathBuf::from("unused-ranking.json"));
    let mut shown = test_shown(rows, "app");
    let initial = model_for_with_icons(&shown.query, &shown.rows, false, 0, None, &shown);
    assert!(initial.rows[0].bitmap.is_none());

    let cache = RefCell::new(Some(CachedDetailModel {
        mode: Mode::Launcher,
        query: shown.query.clone(),
        show_detail: shown.show_detail,
        compact_expanded: shown.compact_expanded,
        settings_revision: 0,
        model: initial,
    }));

    let bmp0 = Arc::new(IconBitmap {
        width: 2,
        height: 2,
        premultiplied_rgba: vec![255; 16],
    });
    let bmp31 = Arc::new(IconBitmap {
        width: 2,
        height: 2,
        premultiplied_rgba: vec![128; 16],
    });
    {
        let mut icons = lock_or_recover(&shown.icons);
        icons
            .entries
            .insert("App0".to_string(), Some(Arc::clone(&bmp0)));
        icons
            .entries
            .insert("App31".to_string(), Some(Arc::clone(&bmp31)));
    }

    reset_build_root_search_calls();
    shown
        .refresh_reasons
        .fetch_or(REFRESH_ICONS, Ordering::Release);
    let (reply, reused_cache) = handle_refresh_event(&mut shown, &launcher, None, &cache);
    assert_eq!(build_root_search_calls(), 0);
    assert!(reused_cache);
    let PaletteReply::Update(updated) = reply else {
        panic!("expected PaletteReply::Update when icon bitmap was patched");
    };
    assert_eq!(updated.rows[0].bitmap.as_ref(), Some(&bmp0));
    assert_eq!(updated.rows[0].icon_key.as_deref(), Some("App0"));
    assert!(updated.rows[31].bitmap.is_none());

    // When the detail model cache is empty, REFRESH_ICONS falls back to
    // `model_for_with_icons` using existing `shown.rows` without running root search.
    let empty_cache = RefCell::new(None);
    reset_build_root_search_calls();
    shown
        .refresh_reasons
        .fetch_or(REFRESH_ICONS, Ordering::Release);
    let (fallback_reply, fallback_reused) =
        handle_refresh_event(&mut shown, &launcher, None, &empty_cache);
    assert_eq!(build_root_search_calls(), 0);
    assert!(!fallback_reused);
    let PaletteReply::Update(rebuilt) = fallback_reply else {
        panic!("expected PaletteReply::Update on empty-cache REFRESH_ICONS fallback");
    };
    assert_eq!(rebuilt.rows[0].bitmap.as_ref(), Some(&bmp0));
}

#[test]
fn refresh_clipboard_is_ignored_in_launcher_mode_and_when_hidden() {
    let launcher =
        LauncherState::from_programs(Vec::new(), std::path::PathBuf::from("unused-ranking.json"));
    let mut shown = test_shown(vec![result("Notepad", "Start Menu", APPLICATIONS)], "note");
    let cache = RefCell::new(None);

    // In Mode::Launcher while visible, REFRESH_CLIPBOARD returns Keep.
    reset_build_root_search_calls();
    shown
        .refresh_reasons
        .fetch_or(REFRESH_CLIPBOARD, Ordering::Release);
    let (reply, _) = handle_refresh_event(&mut shown, &launcher, None, &cache);
    assert!(matches!(reply, PaletteReply::Keep));
    assert_eq!(build_root_search_calls(), 0);

    // When hidden, even REFRESH_CLIPBOARD in Mode::Clipboard returns Keep.
    shown.mode = Mode::Clipboard;
    shown.visible = false;
    shown
        .refresh_reasons
        .fetch_or(REFRESH_CLIPBOARD, Ordering::Release);
    let (hidden_reply, _) = handle_refresh_event(&mut shown, &launcher, None, &cache);
    assert!(matches!(hidden_reply, PaletteReply::Keep));

    // In Mode::Launcher with empty query, REFRESH_FILES does not run root search.
    shown.mode = Mode::Launcher;
    shown.visible = true;
    shown.query.clear();
    reset_build_root_search_calls();
    shown
        .refresh_reasons
        .fetch_or(REFRESH_FILES, Ordering::Release);
    let (files_empty_reply, _) = handle_refresh_event(&mut shown, &launcher, None, &cache);
    assert!(matches!(files_empty_reply, PaletteReply::Keep));
    assert_eq!(build_root_search_calls(), 0);

    // In Mode::Launcher with non-empty query, REFRESH_FILES runs root search.
    shown.query = "display".to_string();
    reset_build_root_search_calls();
    shown
        .refresh_reasons
        .fetch_or(REFRESH_FILES, Ordering::Release);
    let (files_query_reply, _) = handle_refresh_event(&mut shown, &launcher, None, &cache);
    assert!(matches!(files_query_reply, PaletteReply::Update(_)));
    assert_eq!(build_root_search_calls(), 1);
}

#[test]
#[ignore = "microbenchmark harness; run with --ignored --nocapture"]
fn bench_launcher_refresh_selection_and_root_search_1000_iters() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let base = std::env::temp_dir().join(format!("yal-bench-{}-{unique}", std::process::id()));
    let paths = tc_platform::Paths {
        data_dir: base.join("data"),
        cache_dir: base.join("cache"),
        home_dir: base.join("home"),
        settings_file: base.join("settings.json"),
    };
    let settings = Arc::new(WindowsSettings::load(paths.settings_file.clone()));
    let mut entries: Vec<(String, String)> = Vec::with_capacity(100);
    for i in 0..40 {
        entries.push((format!("alias.app:prog{i}"), format!("p{i}")));
    }
    for i in 0u8..20 {
        entries.push((
            format!("hotkey.command.cmd{i}"),
            format!("Ctrl+Alt+{}", char::from(b'A' + (i % 26))),
        ));
    }
    for i in 0..40 {
        entries.push((format!("pref.key{i}"), format!("value{i}")));
    }
    let refs: Vec<(&str, &str)> = entries
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    settings.set_batch(&refs).expect("seed 100 settings keys");

    let programs: Vec<Program> = (0..30)
        .map(|i| {
            Program::new(
                format!("Program {i}"),
                format!("C:\\Apps\\Program{i}.exe"),
                Source::StartMenu,
            )
        })
        .collect();
    let launcher = LauncherState::from_programs(programs, base.join("ranking.json"));
    let ctx = NativeContext {
        palette: Arc::new(PaletteState::new()),
        settings: Arc::clone(&settings),
        features: Arc::new(FeatureStores::open(&paths)),
        hotkeys: Arc::new(HotkeyController::new()),
        pending_hotkey_command: Arc::new(Mutex::new(None)),
        tools: Arc::new(ToolsBridge::new()),
        onboarding: Arc::new(OnboardingBridge::new()),
    };

    let rows = build_root_search_rows(&launcher, Some(&ctx), "program");
    let mut shown = test_shown(rows, "program");
    let initial = model_for_with_icons(&shown.query, &shown.rows, false, 0, Some(&ctx), &shown);
    let cache = RefCell::new(Some(CachedDetailModel {
        mode: Mode::Launcher,
        query: shown.query.clone(),
        show_detail: shown.show_detail,
        compact_expanded: shown.compact_expanded,
        settings_revision: ctx.settings.revision(),
        model: initial,
    }));

    let mut measure = |label: &str, mut f: impl FnMut(usize)| {
        let mut samples = Vec::with_capacity(1000);
        for i in 0..1000 {
            let start = Instant::now();
            f(i);
            samples.push(start.elapsed().as_nanos());
        }
        samples.sort_unstable();
        eprintln!("{label}: p50={}ns p95={}ns", samples[500], samples[950]);
    };

    measure("refresh_clipboard_in_launcher", |_| {
        shown
            .refresh_reasons
            .fetch_or(REFRESH_CLIPBOARD, Ordering::Release);
        let _ = handle_refresh_event(&mut shown, &launcher, Some(&ctx), &cache);
    });
    measure("refresh_icons_in_launcher", |_| {
        shown
            .refresh_reasons
            .fetch_or(REFRESH_ICONS, Ordering::Release);
        let _ = handle_refresh_event(&mut shown, &launcher, Some(&ctx), &cache);
    });
    measure("selection_changed_launcher_fast_path", |i| {
        shown.selected = i % shown.rows.len().max(1);
        if let Some(cached) = cache.borrow_mut().as_mut() {
            let _ = update_model_for_selection(&mut cached.model, Some(&ctx), &mut shown);
        }
    });
    measure("build_root_search_rows_cached_settings", |_| {
        let _ = build_root_search_rows(&launcher, Some(&ctx), "program");
    });

    let _ = std::fs::remove_dir_all(&base);
}
