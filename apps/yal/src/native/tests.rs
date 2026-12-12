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

fn dummy_thumb_entry(tag: u8) -> ClipboardThumbEntry {
    let detail = Arc::new(tc_ui::IconBitmap {
        width: 440,
        height: 260,
        premultiplied_rgba: vec![tag; 440 * 260 * 4],
    });
    let row = Arc::new(tc_ui::IconBitmap {
        width: 44,
        height: 44,
        premultiplied_rgba: vec![tag; 44 * 44 * 4],
    });
    (880, 520, detail, row)
}

#[test]
fn clipboard_thumb_cache_evicts_single_lru_entry_at_capacity() {
    let mut cache = ClipboardThumbCache::new(CLIPBOARD_THUMB_CACHE_CAPACITY);
    for i in 0..CLIPBOARD_THUMB_CACHE_CAPACITY {
        cache.insert(format!("clip-{i}"), Some(dummy_thumb_entry(i as u8)));
    }
    assert_eq!(cache.len(), CLIPBOARD_THUMB_CACHE_CAPACITY);

    // Touch the oldest entry so `clip-1` becomes the least recently used.
    assert!(cache.get("clip-0").flatten().is_some());

    // Inserting a 49th key must evict only `clip-1`.
    cache.insert(
        format!("clip-{CLIPBOARD_THUMB_CACHE_CAPACITY}"),
        Some(dummy_thumb_entry(99)),
    );
    assert_eq!(cache.len(), CLIPBOARD_THUMB_CACHE_CAPACITY);
    assert!(cache.contains("clip-0"));
    assert!(!cache.contains("clip-1"));
    assert!(cache.contains(&format!("clip-{CLIPBOARD_THUMB_CACHE_CAPACITY}")));
    for i in 2..CLIPBOARD_THUMB_CACHE_CAPACITY {
        assert!(cache.contains(&format!("clip-{i}")));
    }
}

#[test]
fn lookup_or_queue_clipboard_thumb_is_non_blocking_and_deduplicates() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let base = std::env::temp_dir().join(format!(
        "yal-clip-thumb-nonblock-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&base).expect("create temp dir");
    let png_path = base.join("shot.png");
    let rgba = vec![0x80u8; 64 * 64 * 4];
    let png_bytes = tc_clipboard::encode_png_rgba(64, 64, &rgba).expect("encode png");
    std::fs::write(&png_path, png_bytes).expect("write png");

    let item = tc_clipboard::ClipboardItem::image(png_path.to_string_lossy().into_owned(), None);
    let other = tc_clipboard::ClipboardItem::image(png_path.to_string_lossy().into_owned(), None);
    let thumbs = Mutex::new(ClipboardThumbCache::default());
    let (tx, rx) = std::sync::mpsc::channel();

    // First lookup must return None immediately and enqueue exactly one job without decoding.
    assert!(lookup_or_queue_clipboard_thumb_in(&thumbs, Some(&tx), &item, true).is_none());
    {
        let cache = lock_or_recover(&thumbs);
        assert!(!cache.contains(&item.id));
        assert!(cache.is_queued(&item.id));
    }
    let job = rx.try_recv().expect("expected one queued thumbnail job");
    assert_eq!(job.id, item.id);
    assert_eq!(job.image_path, png_path.to_string_lossy());
    assert!(rx.try_recv().is_err());

    // Repeated lookup while queued must deduplicate.
    assert!(lookup_or_queue_clipboard_thumb_in(&thumbs, Some(&tx), &item, true).is_none());
    assert!(rx.try_recv().is_err());

    // Lookup with load_if_missing = false must not enqueue.
    assert!(lookup_or_queue_clipboard_thumb_in(&thumbs, Some(&tx), &other, false).is_none());
    assert!(rx.try_recv().is_err());

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn clipboard_thumb_worker_decodes_populates_cache_and_notifies_refresh() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let base = std::env::temp_dir().join(format!(
        "yal-clip-thumb-worker-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&base).expect("create temp dir");
    let png_path = base.join("preview.png");
    let rgba = vec![0x40u8; 880 * 520 * 4];
    let png_bytes = tc_clipboard::encode_png_rgba(880, 520, &rgba).expect("encode png");
    std::fs::write(&png_path, png_bytes).expect("write png");

    let item = tc_clipboard::ClipboardItem::image(png_path.to_string_lossy().into_owned(), None);
    let items = vec![item.clone()];
    let thumbs = Arc::new(Mutex::new(ClipboardThumbCache::default()));
    let (notify_tx, notify_rx) = std::sync::mpsc::channel();
    let thumb_tx = spawn_clipboard_thumb_worker_with_notifier(Arc::clone(&thumbs), move || {
        let _ = notify_tx.send(());
    });

    // Cold-cache build returns placeholder immediately and queues worker decode.
    let cold_model = crate::screens::clipboard_model(
        "",
        &items,
        crate::features::ClipboardViewFilter::All,
        0,
        0,
        true,
        |clip, load| lookup_or_queue_clipboard_thumb_in(&thumbs, Some(&thumb_tx), clip, load),
        |_| None,
    );
    assert_eq!(cold_model.rows.len(), 1);
    assert_eq!(cold_model.rows[0].name, "Captured Image");
    assert!(cold_model.rows[0].bitmap.is_none());
    assert!(cold_model
        .detail
        .as_ref()
        .and_then(|d| d.image.as_ref())
        .is_none());

    // Wait for yal-clip-thumbs worker to finish and fire refresh notification.
    notify_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("worker should trigger refresh after decoding");
    {
        let cache = lock_or_recover(&thumbs);
        assert!(cache.contains(&item.id));
        assert!(!cache.is_queued(&item.id));
    }

    // Subsequent rebuild renders 44x44 row bitmap and 440x260 detail preview.
    let warm_model = crate::screens::clipboard_model(
        "",
        &items,
        crate::features::ClipboardViewFilter::All,
        0,
        0,
        true,
        |clip, load| lookup_or_queue_clipboard_thumb_in(&thumbs, Some(&thumb_tx), clip, load),
        |_| None,
    );
    assert_eq!(warm_model.rows[0].name, "Image · 880×520");
    assert_eq!(
        warm_model.rows[0].icon_key.as_deref(),
        Some(format!("clip-row:{}", item.id).as_str())
    );
    let row_bmp = warm_model.rows[0]
        .bitmap
        .as_ref()
        .expect("row bitmap should be populated");
    assert_eq!((row_bmp.width, row_bmp.height), (44, 44));

    let detail = warm_model.detail.as_ref().expect("detail pane expected");
    assert_eq!(detail.title, "Image · 880×520");
    assert_eq!(
        detail.image_key.as_deref(),
        Some(format!("clip-img-{}", item.id).as_str())
    );
    let detail_bmp = detail
        .image
        .as_ref()
        .expect("detail preview bitmap should be populated");
    assert_eq!((detail_bmp.width, detail_bmp.height), (440, 260));

    drop(thumb_tx);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn clipboard_thumb_worker_records_negative_cache_for_missing_and_corrupt_files() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let base = std::env::temp_dir().join(format!(
        "yal-clip-thumb-errors-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&base).expect("create temp dir");
    let missing_path = base.join("does-not-exist.png");
    let corrupt_path = base.join("corrupt.png");
    std::fs::write(&corrupt_path, b"not a valid png file").expect("write corrupt file");

    let missing_item =
        tc_clipboard::ClipboardItem::image(missing_path.to_string_lossy().into_owned(), None);
    let corrupt_item =
        tc_clipboard::ClipboardItem::image(corrupt_path.to_string_lossy().into_owned(), None);

    let thumbs = Arc::new(Mutex::new(ClipboardThumbCache::default()));
    let refresh_count = Arc::new(AtomicUsize::new(0));
    let refresh_count_worker = Arc::clone(&refresh_count);
    let thumb_tx = spawn_clipboard_thumb_worker_with_notifier(Arc::clone(&thumbs), move || {
        refresh_count_worker.fetch_add(1, Ordering::SeqCst);
    });

    assert!(
        lookup_or_queue_clipboard_thumb_in(&thumbs, Some(&thumb_tx), &missing_item, true).is_none()
    );
    assert!(
        lookup_or_queue_clipboard_thumb_in(&thumbs, Some(&thumb_tx), &corrupt_item, true).is_none()
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let done = {
            let cache = lock_or_recover(&thumbs);
            cache.contains(&missing_item.id) && cache.contains(&corrupt_item.id)
        };
        if done {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "worker timed out recording negative cache entries"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    {
        let mut cache = lock_or_recover(&thumbs);
        assert!(!cache.is_queued(&missing_item.id));
        assert!(!cache.is_queued(&corrupt_item.id));
        assert_eq!(cache.get(&missing_item.id).map(|v| v.is_none()), Some(true));
        assert_eq!(cache.get(&corrupt_item.id).map(|v| v.is_none()), Some(true));
    }
    assert_eq!(refresh_count.load(Ordering::SeqCst), 0);

    // Subsequent lookups must hit the negative cache and never re-queue.
    let (probe_tx, probe_rx) = std::sync::mpsc::channel();
    assert!(
        lookup_or_queue_clipboard_thumb_in(&thumbs, Some(&probe_tx), &missing_item, true).is_none()
    );
    assert!(
        lookup_or_queue_clipboard_thumb_in(&thumbs, Some(&probe_tx), &corrupt_item, true).is_none()
    );
    assert!(probe_rx.try_recv().is_err());

    drop(thumb_tx);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn clipboard_thumb_cache_remove_and_clear_invalidate_entries_and_queue() {
    let mut cache = ClipboardThumbCache::default();
    cache.insert("a".to_string(), Some(dummy_thumb_entry(1)));
    cache.insert("b".to_string(), Some(dummy_thumb_entry(2)));
    assert!(cache.mark_queued("c"));

    cache.remove("a");
    assert!(!cache.contains("a"));
    assert!(cache.contains("b"));
    assert!(cache.is_queued("c"));

    let gen_before = cache.generation();
    cache.clear();
    assert_eq!(cache.len(), 0);
    assert!(!cache.contains("b"));
    assert!(!cache.is_queued("c"));
    assert_ne!(cache.generation(), gen_before);
}
