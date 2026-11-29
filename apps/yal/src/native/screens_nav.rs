//! Screen entry helpers (`enter_*`), backup/Raycast import dialogs, and window filtering.

use std::sync::{Arc, Mutex};

use tc_palette::FileType;
use tc_platform::Settings;
use tc_platform_win::window_control::WindowInfo;
use tc_ui::{Color, Icon, PaletteHandle, PaletteReply, Row};

use crate::features::{ClipboardViewFilter, Quicklink};
use crate::hotkeys;
use crate::launcher::{parse_numeric_answer, LauncherState, ResultRow};
use crate::screens::{
    calc_history_model, color_history_model, create_note_model, create_quicklink_model,
    create_snippet_model, emoji_model, files_model, notes_model, quicklink_arg_model,
    quicklinks_model, run_shell_model, snippets_model, status_screen_model, windows_model,
    NoteDraft, QuicklinkDraft, SnippetDraft,
};
use crate::shell::{FILE_SEARCH_ENABLED, FILE_SEARCH_SHOW};
use crate::tools;
use crate::win_settings;

use super::render_model::{build_clipboard_screen_model, model_for_with_icons};
use super::settings::{collect_settings_rows, settings_model_for};
use super::state::{
    Mode, NativeContext, Shown, COMMAND_SHOW_STATUS, KEY_WINDOW_MANAGEMENT_ENABLED,
};

pub(super) fn enter_launcher(
    launcher: &LauncherState,
    ctx: Option<&NativeContext>,
    shown: &mut Shown,
    clear_edit: bool,
) -> PaletteReply {
    let rows = suggestions_with_favorites(launcher, ctx);
    shown.mode = Mode::Launcher;
    shown.query.clear();
    shown.selected = 0;
    shown.action_menu_open = false;
    shown.compact_expanded = false;
    shown.rows = rows.clone();
    shown.settings_rows.clear();
    let model = model_for_with_icons("", &rows, true, 0, ctx, shown);
    if clear_edit {
        PaletteReply::Navigate(model)
    } else {
        PaletteReply::Update(model)
    }
}

pub(super) fn enter_quicklink_arg(
    link: Quicklink,
    from_launcher: bool,
    previous_query: String,
    shown: &mut Shown,
) -> PaletteReply {
    let model = quicklink_arg_model(&link, "");
    shown.mode = Mode::QuicklinkArg {
        link,
        from_launcher,
        previous_query,
    };
    shown.query.clear();
    shown.selected = 0;
    shown.action_menu_open = false;
    PaletteReply::UpdateWithEdit(String::new(), model)
}

pub(super) fn suggestions_with_favorites(
    launcher: &LauncherState,
    ctx: Option<&NativeContext>,
) -> Vec<ResultRow> {
    let mut base = launcher.suggestions();
    let Some(ctx) = ctx else {
        return base;
    };
    let fav_ids = ctx.features.favorite_ids();
    if fav_ids.is_empty() {
        return base;
    }
    let mut favs = Vec::new();
    for id in &fav_ids {
        if let Some(pos) = base.iter().position(|r| r.id == *id) {
            favs.push(base.remove(pos));
        }
    }
    favs.extend(base);
    favs
}

pub(super) fn enter_notes(ctx: &NativeContext, shown: &mut Shown) -> PaletteReply {
    shown.mode = Mode::Notes;
    shown.query.clear();
    shown.selected = 0;
    shown.action_menu_open = false;
    let list = ctx.features.search_notes("");
    shown.notes = list.clone();
    PaletteReply::Navigate(notes_model("", &list, 0, shown.show_detail))
}

pub(super) fn enter_create_note(shown: &mut Shown) -> PaletteReply {
    let draft = NoteDraft::new();
    shown.mode = Mode::CreateNote(draft.clone());
    shown.query.clear();
    shown.selected = 0;
    shown.action_menu_open = false;
    PaletteReply::Navigate(create_note_model(&draft, ""))
}

pub(super) fn enter_quicklinks(ctx: &NativeContext, shown: &mut Shown) -> PaletteReply {
    shown.mode = Mode::Quicklinks;
    shown.query.clear();
    shown.selected = 0;
    shown.action_menu_open = false;
    let list = ctx.features.search_quicklinks("");
    shown.quicklinks = list.clone();
    PaletteReply::Navigate(quicklinks_model("", &list, 0, shown.show_detail))
}

pub(super) fn enter_create_quicklink(shown: &mut Shown) -> PaletteReply {
    let draft = QuicklinkDraft::new();
    shown.mode = Mode::CreateQuicklink(draft.clone());
    shown.query.clear();
    shown.selected = 0;
    shown.action_menu_open = false;
    PaletteReply::Navigate(create_quicklink_model(&draft, ""))
}

pub(super) fn enter_run_shell(shown: &mut Shown) -> PaletteReply {
    shown.mode = Mode::RunShell;
    shown.query.clear();
    shown.selected = 0;
    shown.action_menu_open = false;
    let last = shown.last_shell_output.clone();
    PaletteReply::Navigate(run_shell_model("", last.as_deref()))
}

pub(super) fn run_export_backup(ctx: &NativeContext) -> PaletteReply {
    match ctx.features.export_backup_to_desktop() {
        Ok((path, count)) => {
            let path_str = path.to_string_lossy().to_string();
            let _ = tc_platform_win::reveal(&path_str);
            PaletteReply::Navigate(status_screen_model(
                "Backup Exported",
                &format!("Saved {count} files with SHA-256 checksum"),
                &path_str,
                Vec::new(),
            ))
        }
        Err(err) => PaletteReply::Navigate(status_screen_model(
            "Backup Failed",
            "Could not export backup",
            &err,
            Vec::new(),
        )),
    }
}

/// Show the Windows 11 native file picker on a dedicated STA thread (never inside
/// `WndProc`), restore & hot-reload all stores, then re-open the palette with status.
pub(super) fn spawn_import_backup_dialog(
    ctx: Arc<NativeContext>,
    launcher: Arc<LauncherState>,
    shown: Arc<Mutex<Shown>>,
    handle_slot: Arc<Mutex<Option<PaletteHandle>>>,
) {
    let _ = std::thread::Builder::new()
        .name("yal-file-dialog".to_string())
        .spawn(move || {
            let picked = tc_platform_win::pick_file(
                "Select YAL Backup (.yalbackup.json)",
                "YAL Backup (*.json)",
                "*.json",
            );
            let status = match picked {
                None => (
                    "Import Cancelled".to_string(),
                    "No backup file selected".to_string(),
                    "Press Esc to return to Launcher".to_string(),
                    false,
                ),
                Some(path) => match ctx
                    .features
                    .import_backup_from(&path, &ctx.settings, &launcher)
                {
                    Ok(count) => {
                        let wm_on = ctx.settings.get(KEY_WINDOW_MANAGEMENT_ENABLED).as_deref()
                            != Some("false");
                        launcher.set_show_window_commands(wm_on);
                        let fs_show =
                            ctx.settings.get(FILE_SEARCH_SHOW).as_deref() != Some("false");
                        launcher.set_show_files(fs_show);
                        ctx.hotkeys.reload_bindings(&ctx.settings);
                        ctx.hotkeys
                            .set_hyperkey_enabled(hotkeys::hyperkey_enabled(&*ctx.settings));
                        ctx.hotkeys
                            .sync_snippet_keywords(&ctx.settings, Arc::clone(&ctx.features));
                        (
                            "Backup Restored".to_string(),
                            format!("Verified SHA-256 & restored {count} files"),
                            path.to_string_lossy().to_string(),
                            true,
                        )
                    }
                    Err(err) => (
                        "Import Failed".to_string(),
                        "Backup verification or restore failed".to_string(),
                        err,
                        false,
                    ),
                },
            };
            if let Ok(mut guard) = shown.lock() {
                guard.pending_status = Some(status);
            }
            if let Ok(guard) = handle_slot.lock() {
                if let Some(handle) = *guard {
                    tc_ui::post_command(handle, COMMAND_SHOW_STATUS);
                }
            }
        });
}

/// Show the Windows 11 native file picker on a dedicated STA thread for Raycast snippets.
pub(super) fn spawn_import_raycast_dialog(
    ctx: Arc<NativeContext>,
    shown: Arc<Mutex<Shown>>,
    handle_slot: Arc<Mutex<Option<PaletteHandle>>>,
) {
    let _ = std::thread::Builder::new()
        .name("yal-file-dialog".to_string())
        .spawn(move || {
            let picked = tc_platform_win::pick_file(
                "Select Raycast Snippets JSON Export",
                "Raycast Export (*.json)",
                "*.json",
            );
            let status = match picked {
                None => (
                    "Import Cancelled".to_string(),
                    "No Raycast file selected".to_string(),
                    "Press Esc to return to Launcher".to_string(),
                    false,
                ),
                Some(path) => match ctx.features.import_raycast_snippets_from(&path) {
                    Ok(count) => {
                        ctx.hotkeys
                            .sync_snippet_keywords(&ctx.settings, Arc::clone(&ctx.features));
                        (
                            "Raycast Import".to_string(),
                            format!("Imported {count} Raycast snippets"),
                            "Open Search Snippets to browse & expand them".to_string(),
                            false,
                        )
                    }
                    Err(err) => (
                        "Import Failed".to_string(),
                        "Could not import Raycast snippets".to_string(),
                        err,
                        false,
                    ),
                },
            };
            if let Ok(mut guard) = shown.lock() {
                guard.pending_status = Some(status);
            }
            if let Ok(guard) = handle_slot.lock() {
                if let Some(handle) = *guard {
                    tc_ui::post_command(handle, COMMAND_SHOW_STATUS);
                }
            }
        });
}

pub(super) fn enter_about(launcher: &LauncherState, shown: &mut Shown) -> PaletteReply {
    shown.mode = Mode::Status;
    shown.query.clear();
    shown.selected = 0;
    shown.action_menu_open = false;
    let extra = vec![
        Row::detailed(
            "Pure Win32 + Direct2D + DirectWrite",
            "Zero WebView2, zero Node, 0% idle CPU",
        )
        .with_section("Runtime")
        .with_icon(Icon::new("⚡", Color::rgb(0x34, 0xd3, 0x99))),
        Row::detailed(
            format!("{} Indexed Applications", launcher.program_count()),
            "Start Menu, Microsoft Store/MSIX, Registry & App Paths",
        )
        .with_section("Runtime")
        .with_icon(Icon::new("⊞", Color::rgb(0x38, 0xbd, 0xf8))),
        Row::detailed(
            format!(
                "{} Windows Settings & Admin Tools",
                win_settings::all().len()
            ),
            "Instant ms-settings: URIs and classic Control Panel applets",
        )
        .with_section("Runtime")
        .with_icon(Icon::new("⚙", Color::rgb(0x0e, 0xa5, 0xe9))),
    ];
    PaletteReply::Navigate(status_screen_model(
        "About YAL",
        &format!("YAL v{}", env!("CARGO_PKG_VERSION")),
        "Yet Another Launcher — Fast Native Windows Launcher",
        extra,
    ))
}

pub(super) fn enter_clipboard(ctx: &NativeContext, shown: &mut Shown) -> PaletteReply {
    ctx.palette.open_screen("Clipboard History");
    shown.mode = Mode::Clipboard;
    shown.query.clear();
    shown.selected = 0;
    shown.action_menu_open = false;
    shown.clipboard_filter = ClipboardViewFilter::All;
    let items = ctx
        .features
        .search_clipboard_view("", ClipboardViewFilter::All);
    shown.clipboard_items = items.clone();
    PaletteReply::Navigate(build_clipboard_screen_model(ctx, shown, "", &items, 0))
}

pub(super) fn enter_emoji(ctx: &NativeContext, shown: &mut Shown) -> PaletteReply {
    ctx.palette.open_screen("Emoji & Symbols");
    shown.mode = Mode::Emoji;
    shown.query.clear();
    shown.selected = 0;
    shown.action_menu_open = false;
    let cells = ctx.features.emoji_cells("");
    shown.emoji_cells = cells.clone();
    PaletteReply::Navigate(emoji_model("", cells, 0))
}

pub(super) fn enter_snippets(ctx: &NativeContext, shown: &mut Shown) -> PaletteReply {
    ctx.palette.open_screen("Snippets");
    shown.mode = Mode::Snippets;
    shown.query.clear();
    shown.selected = 0;
    shown.action_menu_open = false;
    let list = ctx.features.search_snippets("");
    shown.snippets = list.clone();
    PaletteReply::Navigate(snippets_model("", &list, 0, shown.show_detail, |rec| {
        ctx.features.expand_snippet(rec)
    }))
}

pub(super) fn enter_create_snippet(shown: &mut Shown) -> PaletteReply {
    let draft = SnippetDraft::new();
    shown.mode = Mode::CreateSnippet(draft.clone());
    shown.query.clear();
    shown.selected = 0;
    shown.action_menu_open = false;
    PaletteReply::Navigate(create_snippet_model(&draft, ""))
}

pub(super) fn enter_files(
    launcher: &Arc<LauncherState>,
    ctx: &NativeContext,
    handle_slot: &Arc<Mutex<Option<PaletteHandle>>>,
    shown: &mut Shown,
) -> PaletteReply {
    ctx.palette.open_screen("File Search");
    shown.mode = Mode::Files;
    shown.query.clear();
    shown.selected = 0;
    shown.action_menu_open = false;
    shown.file_filter = FileType::All;
    shown.file_dir = None;
    shown.file_dir_cache = None;
    if !launcher.has_file_search() {
        let _ = ctx.settings.set(FILE_SEARCH_ENABLED, "true");
        ctx.features
            .trigger_file_index(Arc::clone(launcher), Some(Arc::clone(handle_slot)));
    }
    let rows = shown.filtered_file_rows(launcher, "");
    let indexing = ctx.features.is_file_indexing();
    let show_detail = shown.show_detail;
    shown.file_rows = rows.clone();
    PaletteReply::Navigate(files_model(
        "",
        &rows,
        FileType::All,
        None,
        indexing,
        0,
        show_detail,
        |target| shown.lookup_or_queue_icon(target),
    ))
}

pub(super) fn enter_switch_windows(shown: &mut Shown) -> PaletteReply {
    shown.mode = Mode::SwitchWindows;
    shown.query.clear();
    shown.selected = 0;
    shown.action_menu_open = false;
    let windows = filter_windows("");
    shown.windows = windows.clone();
    PaletteReply::Navigate(windows_model("", &windows, 0))
}

pub(super) fn enter_calc_history(
    ctx: &NativeContext,
    launcher: &LauncherState,
    shown: &mut Shown,
) -> PaletteReply {
    shown.mode = Mode::CalcHistory;
    shown.query.clear();
    shown.selected = 0;
    shown.action_menu_open = false;
    shown.calc_live = None;
    let entries = ctx.features.search_calc_history("");
    if launcher.last_calc_answer().is_none() {
        if let Some(ans) = entries
            .iter()
            .find_map(|e| parse_numeric_answer(&e.copy_text))
        {
            launcher.set_last_calc_answer(Some(ans));
        }
    }
    shown.calc_entries = entries.clone();
    PaletteReply::Navigate(calc_history_model("", None, &entries, 0, shown.show_detail))
}

pub(super) fn enter_color_history(
    ctx: &NativeContext,
    shown: &mut Shown,
    select_hex: Option<&str>,
) -> PaletteReply {
    ctx.palette.open_screen("Color Inspector");
    shown.mode = Mode::ColorHistory;
    shown.query.clear();
    shown.action_menu_open = false;
    let entries = ctx.features.color_history_items("");
    let selected = select_hex
        .and_then(|hex| {
            entries
                .iter()
                .position(|entry| entry.hex.eq_ignore_ascii_case(hex))
        })
        .unwrap_or(0);
    shown.selected = selected;
    shown.color_entries = entries.clone();
    let fmt = tools::configured_color_format(&*ctx.settings);
    PaletteReply::Navigate(color_history_model(
        "",
        &entries,
        selected,
        shown.show_detail,
        fmt,
    ))
}

pub(super) fn enter_settings(ctx: &NativeContext, shown: &mut Shown) -> PaletteReply {
    ctx.palette.open_screen("Settings");
    let rows = collect_settings_rows(ctx, "");
    shown.mode = Mode::Settings;
    shown.query.clear();
    shown.selected = 0;
    shown.action_menu_open = false;
    shown.rows.clear();
    shown.settings_rows = rows.clone();
    PaletteReply::Navigate(settings_model_for("", &rows, 0))
}

pub(super) fn filter_windows(query: &str) -> Vec<WindowInfo> {
    let q = query.trim().to_ascii_lowercase();
    let all = tc_platform_win::window_control::list_switchable_windows();
    if q.is_empty() {
        return all;
    }
    all.into_iter()
        .filter(|w| {
            w.title.to_ascii_lowercase().contains(&q) || w.class.to_ascii_lowercase().contains(&q)
        })
        .collect()
}
