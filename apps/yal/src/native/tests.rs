use tc_platform_win::WindowsSettings;
use tc_ui::Color;

use crate::features::FeatureStores;
use crate::hotkeys::HotkeyController;
use crate::launcher::{
    ResultRow, CALCULATOR_SECTION, CMD_COLOR_PICKER, CMD_SCREEN_OCR, COMMAND_SECTION, FILE_SECTION,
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

#[test]
fn shown_dismiss_trims_clipboard_detail_previews_and_clears_file_dir_cache() {
    let icons = Arc::new(Mutex::new(IconCache::default()));
    let (tx, _rx) = std::sync::mpsc::channel();
    let thumbs = ClipboardThumbCache::new_for_test();
    let mut shown = Shown::new(icons, tx, thumbs);
    shown.visible = true;
    shown.action_menu_open = true;
    shown.compact_expanded = true;

    let bmp = Arc::new(tc_ui::IconBitmap {
        width: 2,
        height: 2,
        premultiplied_rgba: vec![255; 16],
    });
    for i in 0..8 {
        shown.clipboard_thumbs.insert_for_test(
            &format!("img-{i}"),
            2,
            2,
            Arc::clone(&bmp),
            Some(Arc::clone(&bmp)),
        );
    }
    shown.file_dir_cache = Some((
        std::path::PathBuf::from("C:\\Temp"),
        false,
        Instant::now(),
        Vec::new(),
    ));

    shown.dismiss();

    assert!(!shown.visible);
    assert!(!shown.action_menu_open);
    assert!(!shown.compact_expanded);
    assert!(shown.last_dismissed_at.is_some());
    assert!(shown.file_dir_cache.is_none());
    // Row thumbnails stay warm (~370 KiB cap) while detail previews trim to idle cap (4).
    let (row_count, detail_count, pending_count) = shown.clipboard_thumbs.counts_for_test();
    assert_eq!(row_count, 8);
    assert_eq!(detail_count, CLIPBOARD_IDLE_DETAIL_CAPACITY);
    assert_eq!(pending_count, 0);
}

#[test]
fn clipboard_thumb_cache_peek_never_evicts_active_window_at_55_images() {
    let cache = ClipboardThumbCache::new_for_test();
    let bmp = Arc::new(tc_ui::IconBitmap {
        width: 2,
        height: 2,
        premultiplied_rgba: vec![255; 16],
    });
    let items: Vec<tc_clipboard::ClipboardItem> = (0..55)
        .map(|i| {
            let mut item =
                tc_clipboard::ClipboardItem::image(format!("C:\\fake\\img_{i}.png"), None);
            item.id = format!("img-{i}");
            item
        })
        .collect();

    // Fill all 48 row-thumb slots with 0..48.
    for item in items.iter().take(CLIPBOARD_ROW_THUMB_CAPACITY) {
        cache.insert_for_test(&item.id, 100, 100, Arc::clone(&bmp), None);
    }

    // Simulate clipboard_model walking 0..55 with selected = 50:
    // 0..32 use load_if_missing = true (promotes LRU), 32..48 use load_if_missing = false (peek only!).
    for (idx, item) in items.iter().enumerate() {
        let is_selected = idx == 50;
        let load = is_selected || idx < 32;
        let _ = cache.lookup_or_queue(item, load, is_selected);
    }

    // Now simulate the selected item (50) finishing decode and inserting into the full cache.
    cache.insert_for_test(
        &items[50].id,
        100,
        100,
        Arc::clone(&bmp),
        Some(Arc::clone(&bmp)),
    );

    // Every item in the active 0..32 window MUST remain cached (no eviction storm!).
    for item in items.iter().take(32) {
        assert!(
            cache.lookup_or_queue(item, false, false).is_some(),
            "active window item {} should never be evicted by peeked tail rows",
            item.id
        );
    }
}

#[test]
fn clipboard_thumb_cache_remove_and_clear_drop_inflight_decodes() {
    let cache = ClipboardThumbCache::new_for_test();
    let bmp = Arc::new(tc_ui::IconBitmap {
        width: 2,
        height: 2,
        premultiplied_rgba: vec![255; 16],
    });
    let mut item_a = tc_clipboard::ClipboardItem::image("C:\\fake\\a.png".to_string(), None);
    item_a.id = "img-a".to_string();
    let mut item_b = tc_clipboard::ClipboardItem::image("C:\\fake\\b.png".to_string(), None);
    item_b.id = "img-b".to_string();

    assert!(cache.lookup_or_queue(&item_a, true, false).is_none());
    assert!(cache.lookup_or_queue(&item_b, true, true).is_none());

    // Priority queue must pop selected `item_b` before non-selected `item_a`!
    let (id_b, need_detail_b, gen_b) = cache.pop_next_job_for_test().expect("job b");
    assert_eq!(id_b, "img-b");
    assert!(need_detail_b);
    let (id_a, need_detail_a, gen_a) = cache.pop_next_job_for_test().expect("job a");
    assert_eq!(id_a, "img-a");
    assert!(!need_detail_a);

    // Deleting `img-b` while in-flight must discard its completed decode.
    cache.remove("img-b");
    assert!(!cache.simulate_inflight_insert_for_test("img-b", gen_b, Arc::clone(&bmp)));
    assert!(cache.lookup_or_queue(&item_b, false, false).is_none());

    // Clearing while `img-a` is in-flight must bump generation and discard its decode.
    cache.clear();
    assert!(!cache.simulate_inflight_insert_for_test("img-a", gen_a, bmp));
    assert!(cache.lookup_or_queue(&item_a, false, false).is_none());
}

#[test]
fn clipboard_thumb_worker_decodes_real_png_asynchronously_and_shuts_down() {
    let unique = format!(
        "yal-clip-thumb-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let dir = std::env::temp_dir().join(unique);
    let _ = std::fs::create_dir_all(&dir);
    let png_path = dir.join("sample.png");
    let rgba = vec![180u8; 64 * 48 * 4];
    let png = tc_clipboard::encode_png_rgba(64, 48, &rgba).expect("encode valid png");
    std::fs::write(&png_path, &png).expect("write png");

    let handle_slot = Arc::new(Mutex::new(None));
    let cache = ClipboardThumbCache::new_with_worker(handle_slot);
    let mut item =
        tc_clipboard::ClipboardItem::image(png_path.to_string_lossy().into_owned(), None);
    item.id = "real-img-1".to_string();

    // Non-blocking first call queues decode and returns None immediately.
    assert!(cache.lookup_or_queue(&item, true, true).is_none());

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut result = None;
    while Instant::now() < deadline {
        if let Some(hit) = cache.lookup_or_queue(&item, false, true) {
            if hit.2.is_some() {
                result = Some(hit);
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    cache.shutdown();
    let _ = std::fs::remove_dir_all(&dir);

    let (w, h, detail_bmp, row_thumb) = result.expect("async worker should decode png");
    assert_eq!((w, h), (64, 48));
    assert_eq!((row_thumb.width, row_thumb.height), (44, 44));
    let detail = detail_bmp.expect("detail bitmap");
    assert_eq!((detail.width, detail.height), (64, 48));
}
