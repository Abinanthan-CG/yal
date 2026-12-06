//! Palette keyboard & mouse activation handlers (Enter, Esc/Back, copy chords,
//! tertiary/quaternary shortcuts, inline editor submission, and clipboard paste queue).

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tc_clipboard::{ClipboardItem, ItemKind};
use tc_core::CommandId;
use tc_palette::FileType;
use tc_platform::{Clipboard, Settings};
use tc_platform_win::WindowsClipboard;
use tc_ui::{PaletteHandle, PaletteReply, ToastKind, ToastModel};

use crate::features::{ClipboardViewFilter, FeatureStores, PasteNext};
use crate::hotkeys;
use crate::launcher::{
    is_power_tool_command, parse_numeric_answer, LauncherState, CALCULATOR_PREFIX,
    CALCULATOR_SECTION, CMD_COLOR_HISTORY, CMD_COLOR_PICKER, CMD_SCREEN_OCR, CMD_SCREEN_TRANSLATE,
    CMD_WELCOME_GUIDE, FILE_PREFIX, FILE_SECTION,
};
use crate::onboarding::COMMAND_OPEN_ONBOARDING;
use crate::open::Runner;
use crate::screens::{
    create_note_model, create_quicklink_model, create_snippet_model, edit_clipboard_model,
    edit_setting_value_model, files_model, ocr_preview_model, parse_clipboard_file_paths,
    run_shell_model, shows_create_note_row, shows_create_quicklink_row, shows_create_snippet_row,
    snippets_model, NoteDraftStep, QuicklinkDraftStep, SnippetDraftStep, FALLBACK_CMD_PREFIX,
    FALLBACK_URL_PREFIX,
};
use crate::shell::FILE_SEARCH_ENABLED;
use crate::tools;
use crate::translate;
use crate::win_settings::{self, WIN_SETTING_PREFIX, WIN_SETTING_SECTION};

use super::actions::start_hotkey_capture;
use super::render_model::{
    apply_recording_overlay, build_clipboard_screen_model, build_root_search_rows,
    is_compact_window_mode, model_for_with_icons, rebuild_current_model,
};
use super::screens_nav::{
    enter_about, enter_calc_history, enter_clipboard, enter_color_history, enter_create_note,
    enter_create_quicklink, enter_create_snippet, enter_emoji, enter_files, enter_launcher,
    enter_notes, enter_quicklink_arg, enter_quicklinks, enter_run_shell, enter_snippets,
    enter_switch_windows, run_export_backup, spawn_import_backup_dialog,
    spawn_import_raycast_dialog, suggestions_with_favorites,
};
use super::settings::{
    advance_native_setting, collect_settings_rows, settings_model_for, theme_from_settings,
};
use super::state::{
    lock_or_recover, lock_shown, Mode, NativeContext, RecordingTarget, Shown, APPLICATIONS,
    INLINE_SNIPPET_PREFIX, KEY_RECORD_CMD_HOTKEY_PREFIX, KEY_RECORD_LAUNCHER_HOTKEY,
    KEY_RESET_WINDOW_POSITION, KEY_TRANSLATE_API_KEY_EDIT, QUICKLINK_SECTION,
    ROOT_QUICKLINK_PREFIX, SNIPPET_SECTION,
};

pub(super) fn execute_clipboard_item(
    ctx: &NativeContext,
    item: &ClipboardItem,
    paste: bool,
    close_with_hud: &dyn Fn(String) -> PaletteReply,
) -> PaletteReply {
    ctx.features.promote_clipboard_item(item);
    // Only inject Ctrl+V if there is an actual visible, pasteable target app;
    // otherwise keep it as an active copy on the system clipboard.
    let should_paste = paste && tc_platform_win::has_paste_target();
    match item.kind {
        ItemKind::Image => {
            let Some((w, h, rgba)) = ctx.features.load_clipboard_image_rgba(item) else {
                return close_with_hud("Image unavailable".to_string());
            };
            ctx.hotkeys.suppress_clipboard_for_ms(700);
            if should_paste {
                let _ = tc_platform_win::paste_image_async(w, h, &rgba);
                close_with_hud("Pasted Image".to_string())
            } else {
                let _ = WindowsClipboard::new().write_dib_rgba(w, h, &rgba);
                close_with_hud("Copied Image".to_string())
            }
        }
        ItemKind::File => {
            let paths = parse_clipboard_file_paths(item);
            if paths.is_empty() {
                return close_with_hud("No files in entry".to_string());
            }
            let count = paths.len();
            ctx.hotkeys.suppress_clipboard_for_ms(700);
            if should_paste {
                let _ = tc_platform_win::paste_files_async(&paths);
                if count == 1 {
                    close_with_hud("Pasted File".to_string())
                } else {
                    close_with_hud(format!("Pasted {count} Files"))
                }
            } else {
                let _ = WindowsClipboard::new().write_files(&paths);
                if count == 1 {
                    close_with_hud("Copied File".to_string())
                } else {
                    close_with_hud(format!("Copied {count} Files"))
                }
            }
        }
        ItemKind::Text => {
            let Some(text) = item.text.as_deref() else {
                return PaletteReply::Keep;
            };
            ctx.hotkeys.suppress_clipboard_for_ms(700);
            if should_paste {
                let _ = tc_platform_win::copy_and_paste_async(text);
                close_with_hud("Pasted".to_string())
            } else {
                let _ = tc_platform_win::clipboard().write_text(text);
                close_with_hud("Copied to Clipboard".to_string())
            }
        }
    }
}

pub(super) fn paste_next_from_queue(
    ctx: &NativeContext,
    close_with_hud: &dyn Fn(String) -> PaletteReply,
) -> PaletteReply {
    let (item, remaining) = match ctx.features.paste_queue_pop_next() {
        PasteNext::Item { item, remaining } => (item, remaining),
        PasteNext::Settling => return PaletteReply::Keep,
        PasteNext::Empty => return close_with_hud("Paste Queue Empty".to_string()),
    };
    let hud = if remaining == 0 {
        "Paste Queue Complete".to_string()
    } else {
        format!("Pasted from Queue ({remaining} left)")
    };
    match item.kind {
        ItemKind::Image => {
            if let Some((w, h, rgba)) = ctx.features.load_clipboard_image_rgba(&item) {
                ctx.hotkeys.suppress_clipboard_for_ms(700);
                let _ = tc_platform_win::paste_image_async(w, h, &rgba);
            }
        }
        ItemKind::File => {
            let paths = parse_clipboard_file_paths(&item);
            if !paths.is_empty() {
                ctx.hotkeys.suppress_clipboard_for_ms(700);
                let _ = tc_platform_win::paste_files_async(&paths);
            }
        }
        ItemKind::Text => {
            if let Some(text) = item.text.as_deref() {
                ctx.hotkeys.suppress_clipboard_for_ms(700);
                let _ = tc_platform_win::copy_and_paste_async(text);
            }
        }
    }
    close_with_hud(hud)
}

pub(super) fn handle_escape_or_back(
    shown_lock: &Arc<Mutex<Shown>>,
    launcher: &Arc<LauncherState>,
    ctx: Option<&NativeContext>,
    close_at_root: bool,
    close_reply: &dyn Fn() -> PaletteReply,
) -> PaletteReply {
    let mut shown = lock_shown(shown_lock);
    shown.action_menu_open = false;
    if shown.recording_hotkey.take().is_some() {
        if let Some(ctx) = ctx {
            ctx.hotkeys.cancel_capture();
        }
        let toast = ToastModel {
            kind: ToastKind::Info,
            message: "Hotkey recording cancelled".to_string(),
        };
        return match rebuild_current_model(ctx, &mut shown, Some(toast)) {
            Some(model) => PaletteReply::Update(model),
            None => PaletteReply::Keep,
        };
    }
    match shown.mode.clone() {
        Mode::Launcher => {
            if close_at_root {
                shown.visible = false;
                shown.last_dismissed_at = Some(Instant::now());
                close_reply()
            } else {
                PaletteReply::Keep
            }
        }
        Mode::Files => {
            if let Some(dir) = shown.file_dir.clone() {
                let next_dir = dir
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(Path::to_path_buf);
                shown.file_dir = next_dir.clone();
                shown.file_dir_cache = None;
                shown.query.clear();
                shown.selected = 0;
                let filter = shown.file_filter;
                let rows = shown.filtered_file_rows(launcher, "");
                let indexing = ctx.is_some_and(|c| c.features.is_file_indexing());
                let show_detail = shown.show_detail;
                shown.file_rows = rows.clone();
                let model = files_model(
                    "",
                    &rows,
                    filter,
                    next_dir.as_deref(),
                    indexing,
                    0,
                    show_detail,
                    |target| shown.lookup_or_queue_icon(target),
                );
                return PaletteReply::UpdateWithEdit(String::new(), model);
            }
            if let Some(ctx) = ctx {
                ctx.palette.back_to_root();
            }
            enter_launcher(launcher, ctx, &mut shown, true)
        }
        Mode::SetAlias { previous_query, .. } => {
            restore_launcher_query(launcher, ctx, &mut shown, previous_query)
        }
        Mode::EditSettingValue {
            previous_query,
            previous_selected,
            ..
        } => {
            if let Some(ctx) = ctx {
                let rows = collect_settings_rows(ctx, &previous_query);
                let sel = previous_selected.min(rows.len().saturating_sub(1));
                shown.mode = Mode::Settings;
                shown.query = previous_query.clone();
                shown.settings_rows = rows.clone();
                shown.selected = sel;
                PaletteReply::UpdateWithEdit(
                    previous_query.clone(),
                    settings_model_for(&previous_query, &rows, sel),
                )
            } else {
                enter_launcher(launcher, ctx, &mut shown, true)
            }
        }
        Mode::CreateSnippet(_) => {
            if let Some(ctx) = ctx {
                enter_snippets(ctx, &mut shown)
            } else {
                enter_launcher(launcher, ctx, &mut shown, true)
            }
        }
        Mode::CreateNote(_) => {
            if let Some(ctx) = ctx {
                enter_notes(ctx, &mut shown)
            } else {
                enter_launcher(launcher, ctx, &mut shown, true)
            }
        }
        Mode::QuicklinkArg {
            from_launcher,
            previous_query,
            ..
        } => {
            if from_launcher {
                restore_launcher_query(launcher, ctx, &mut shown, previous_query)
            } else if let Some(ctx) = ctx {
                enter_quicklinks(ctx, &mut shown)
            } else {
                enter_launcher(launcher, ctx, &mut shown, true)
            }
        }
        Mode::CreateQuicklink(_) => {
            if let Some(ctx) = ctx {
                enter_quicklinks(ctx, &mut shown)
            } else {
                enter_launcher(launcher, ctx, &mut shown, true)
            }
        }
        Mode::EditClipboard {
            previous_query,
            previous_selected,
            ..
        } => {
            if let Some(ctx) = ctx {
                shown.mode = Mode::Clipboard;
                shown.action_menu_open = false;
                shown.query = previous_query.clone();
                let filter = shown.clipboard_filter;
                let items = ctx.features.search_clipboard_view(&previous_query, filter);
                let idx = previous_selected.min(items.len().saturating_sub(1));
                shown.clipboard_items = items.clone();
                shown.selected = idx;
                let mut model =
                    build_clipboard_screen_model(ctx, &mut shown, &previous_query, &items, idx);
                apply_recording_overlay(&mut model, &shown);
                PaletteReply::UpdateWithEdit(previous_query, model)
            } else {
                enter_launcher(launcher, ctx, &mut shown, true)
            }
        }
        _ => {
            if let Some(ctx) = ctx {
                ctx.palette.back_to_root();
            }
            enter_launcher(launcher, ctx, &mut shown, true)
        }
    }
}

pub(super) fn restore_launcher_query(
    launcher: &LauncherState,
    ctx: Option<&NativeContext>,
    shown: &mut Shown,
    query: String,
) -> PaletteReply {
    shown.mode = Mode::Launcher;
    shown.query = query.clone();
    shown.selected = 0;
    shown.action_menu_open = false;
    let is_suggestions = query.trim().is_empty();
    let rows = if is_suggestions {
        suggestions_with_favorites(launcher, ctx)
    } else {
        build_root_search_rows(launcher, ctx, &query)
    };
    shown.rows = rows.clone();
    let model = model_for_with_icons(&query, &rows, is_suggestions, 0, ctx, shown);
    PaletteReply::UpdateWithEdit(query, model)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_activate(
    index: usize,
    secondary: bool,
    shown_lock: &Arc<Mutex<Shown>>,
    launcher: &Arc<LauncherState>,
    runner: &Arc<Runner>,
    ctx_arc: Option<&Arc<NativeContext>>,
    handle_slot: &Arc<Mutex<Option<PaletteHandle>>>,
    close_reply: &dyn Fn() -> PaletteReply,
    close_with_hud: &dyn Fn(String) -> PaletteReply,
) -> PaletteReply {
    let ctx = ctx_arc.map(Arc::as_ref);
    let mut shown = lock_shown(shown_lock);
    shown.action_menu_open = false;
    match shown.mode.clone() {
        Mode::Launcher => {
            if shown.query.trim().is_empty()
                && !shown.compact_expanded
                && is_compact_window_mode(ctx)
            {
                return PaletteReply::Keep;
            }
            let Some(row) = shown.rows.get(index).cloned() else {
                return PaletteReply::Keep;
            };

            // 1. Inline / Root Search snippet -> expand & paste (or copy on Ctrl+Enter).
            if let Some(snippet_id) = row.id.strip_prefix(INLINE_SNIPPET_PREFIX) {
                if let Some(ctx) = ctx {
                    let record = ctx
                        .features
                        .snippets
                        .lock()
                        .ok()
                        .and_then(|g| g.record(snippet_id).cloned());
                    if let Some(record) = record {
                        let expanded = ctx.features.expand_snippet(&record);
                        let name = record.snippet.name;
                        shown.last_dismissed_at = Some(Instant::now());
                        drop(shown);
                        if secondary {
                            let _ = tc_platform_win::clipboard().write_text(&expanded);
                            return close_with_hud(format!("Copied {name}"));
                        }
                        let _ = tc_platform_win::copy_and_paste_async(&expanded);
                        return close_with_hud(format!("Pasted {name}"));
                    }
                }
                return PaletteReply::Keep;
            }

            // 1b. Root Search Quicklink -> inline argument mode if parameterized, else open!
            if let Some(ql_name) = row.id.strip_prefix(ROOT_QUICKLINK_PREFIX) {
                if let Some(ctx) = ctx {
                    let link = ctx
                        .features
                        .search_quicklinks("")
                        .into_iter()
                        .find(|l| l.name == ql_name);
                    if let Some(link) = link {
                        if link.needs_query() {
                            return enter_quicklink_arg(
                                link,
                                true,
                                shown.query.clone(),
                                &mut shown,
                            );
                        }
                        let url = link.expand_url("");
                        let name = link.name;
                        shown.last_dismissed_at = Some(Instant::now());
                        drop(shown);
                        let _ = tc_platform_win::open(&url);
                        return close_with_hud(format!("Opened {name}"));
                    }
                }
                return PaletteReply::Keep;
            }

            // 1c. Windows Settings & Admin Tool -> launch ms-settings: URI or control applet.
            if let Some(setting_id) = row.id.strip_prefix(WIN_SETTING_PREFIX) {
                let target = win_settings::find_by_id(setting_id)
                    .map(|item| item.target)
                    .unwrap_or(&row.target)
                    .to_string();
                let name = row.name.clone();
                shown.last_dismissed_at = Some(Instant::now());
                drop(shown);
                if secondary {
                    let _ = tc_platform_win::clipboard().write_text(&target);
                    return close_with_hud("Copied URI".to_string());
                }
                let _ = win_settings::launch(&target);
                return close_with_hud(format!("Opened {name}"));
            }

            // 1d. Fallback command (`Use “<query>” with…` -> Search Files / Search Snippets pre-filled!).
            if let Some(cmd_key) = row.id.strip_prefix(FALLBACK_CMD_PREFIX) {
                let prefill = row.target.clone();
                if let Some(ctx) = ctx {
                    match cmd_key {
                        "search-files" => {
                            ctx.palette.open_screen("File Search");
                            shown.mode = Mode::Files;
                            shown.query = prefill.clone();
                            shown.selected = 0;
                            shown.action_menu_open = false;
                            shown.file_filter = FileType::All;
                            shown.file_dir = None;
                            shown.file_dir_cache = None;
                            if !launcher.has_file_search() {
                                let _ = ctx.settings.set(FILE_SEARCH_ENABLED, "true");
                                ctx.features.trigger_file_index(
                                    Arc::clone(launcher),
                                    Some(Arc::clone(handle_slot)),
                                );
                            }
                            let rows = shown.filtered_file_rows(launcher, &prefill);
                            let indexing = ctx.features.is_file_indexing();
                            let show_detail = shown.show_detail;
                            shown.file_rows = rows.clone();
                            let model = files_model(
                                &prefill,
                                &rows,
                                FileType::All,
                                None,
                                indexing,
                                0,
                                show_detail,
                                |target| shown.lookup_or_queue_icon(target),
                            );
                            return PaletteReply::UpdateWithEdit(prefill, model);
                        }
                        "search-snippets" => {
                            ctx.palette.open_screen("Snippets");
                            shown.mode = Mode::Snippets;
                            shown.query = prefill.clone();
                            shown.selected = 0;
                            shown.action_menu_open = false;
                            let list = ctx.features.search_snippets(&prefill);
                            shown.snippets = list.clone();
                            let model =
                                snippets_model(&prefill, &list, 0, shown.show_detail, |rec| {
                                    ctx.features.expand_snippet(rec)
                                });
                            return PaletteReply::UpdateWithEdit(prefill, model);
                        }
                        _ => {}
                    }
                }
                return PaletteReply::Keep;
            }

            // 1e. Fallback web search URL -> open in default browser immediately.
            if let Some(url) = row.id.strip_prefix(FALLBACK_URL_PREFIX) {
                let url = url.to_string();
                shown.last_dismissed_at = Some(Instant::now());
                drop(shown);
                if secondary {
                    let _ = tc_platform_win::clipboard().write_text(&url);
                    return close_with_hud("Copied URL".to_string());
                }
                let _ = tc_platform_win::open(&url);
                return close_with_hud("Opened in Browser".to_string());
            }

            // 1f. Native Screen OCR, Color Picker, Color Inspector, and Welcome Guide power tools.
            if is_power_tool_command(&row.id) {
                launcher.remember(&row.id, &shown.query);
                match row.id.as_str() {
                    CMD_WELCOME_GUIDE => {
                        if let Some(ctx) = ctx {
                            ctx.onboarding.request_replay(true);
                            shown.visible = false;
                            shown.last_dismissed_at = Some(Instant::now());
                            drop(shown);
                            if let Some(handle) = *lock_or_recover(handle_slot) {
                                tc_ui::post_command(handle, COMMAND_OPEN_ONBOARDING);
                            }
                            return close_reply();
                        }
                        return PaletteReply::Keep;
                    }
                    CMD_SCREEN_OCR => {
                        if let Some(ctx_shared) = ctx_arc {
                            shown.visible = false;
                            shown.last_dismissed_at = Some(Instant::now());
                            drop(shown);
                            if let Some(handle) = *lock_or_recover(handle_slot) {
                                tools::launch_screen_ocr(
                                    handle,
                                    Arc::clone(&ctx_shared.settings),
                                    Arc::clone(&ctx_shared.tools),
                                    110,
                                );
                            }
                            return close_reply();
                        }
                        return PaletteReply::Keep;
                    }
                    CMD_SCREEN_TRANSLATE => {
                        if let Some(ctx_shared) = ctx_arc {
                            shown.visible = false;
                            shown.last_dismissed_at = Some(Instant::now());
                            drop(shown);
                            tools::launch_screen_translate(Arc::clone(&ctx_shared.settings), 110);
                            return close_reply();
                        }
                        return PaletteReply::Keep;
                    }
                    CMD_COLOR_PICKER => {
                        if let Some(ctx_shared) = ctx_arc {
                            shown.visible = false;
                            shown.last_dismissed_at = Some(Instant::now());
                            drop(shown);
                            if let Some(handle) = *lock_or_recover(handle_slot) {
                                tools::launch_color_picker(
                                    handle,
                                    Arc::clone(&ctx_shared.features),
                                    Arc::clone(&ctx_shared.settings),
                                    Arc::clone(&ctx_shared.tools),
                                    110,
                                );
                            }
                            return close_reply();
                        }
                        return PaletteReply::Keep;
                    }
                    CMD_COLOR_HISTORY => {
                        if let Some(ctx) = ctx {
                            return enter_color_history(ctx, &mut shown, None);
                        }
                        return PaletteReply::Keep;
                    }
                    _ => {}
                }
            }

            // 2. Built-in screen commands navigate cleanly inside the same palette window!
            if let Some(cmd) = LauncherState::command_of(&row.id) {
                if let Some(ctx) = ctx {
                    match cmd {
                        CommandId::ClipboardHistory => return enter_clipboard(ctx, &mut shown),
                        CommandId::PasteSequentially => {
                            shown.last_dismissed_at = Some(Instant::now());
                            drop(shown);
                            return paste_next_from_queue(ctx, close_with_hud);
                        }
                        CommandId::SearchEmoji => return enter_emoji(ctx, &mut shown),
                        CommandId::SearchSnippets => return enter_snippets(ctx, &mut shown),
                        CommandId::CreateSnippet => return enter_create_snippet(&mut shown),
                        CommandId::ShowNotes | CommandId::SearchNotes => {
                            return enter_notes(ctx, &mut shown);
                        }
                        CommandId::CreateNote => return enter_create_note(&mut shown),
                        CommandId::SearchQuicklinks => return enter_quicklinks(ctx, &mut shown),
                        CommandId::CreateQuicklink => return enter_create_quicklink(&mut shown),
                        CommandId::RunShellCommand => return enter_run_shell(&mut shown),
                        CommandId::ExportSettings => {
                            shown.mode = Mode::Status;
                            shown.query.clear();
                            shown.selected = 0;
                            shown.action_menu_open = false;
                            drop(shown);
                            return run_export_backup(ctx);
                        }
                        CommandId::ImportSettings => {
                            if let Some(ctx_shared) = ctx_arc {
                                shown.last_dismissed_at = Some(Instant::now());
                                drop(shown);
                                spawn_import_backup_dialog(
                                    Arc::clone(ctx_shared),
                                    Arc::clone(launcher),
                                    Arc::clone(shown_lock),
                                    Arc::clone(handle_slot),
                                );
                                return close_reply();
                            }
                            return PaletteReply::Keep;
                        }
                        CommandId::ImportFromRaycast => {
                            if let Some(ctx_shared) = ctx_arc {
                                shown.last_dismissed_at = Some(Instant::now());
                                drop(shown);
                                spawn_import_raycast_dialog(
                                    Arc::clone(ctx_shared),
                                    Arc::clone(shown_lock),
                                    Arc::clone(handle_slot),
                                );
                                return close_reply();
                            }
                            return PaletteReply::Keep;
                        }
                        CommandId::About => return enter_about(launcher, &mut shown),
                        CommandId::SearchFiles => {
                            return enter_files(launcher, ctx, handle_slot, &mut shown);
                        }
                        CommandId::SwitchWindows => return enter_switch_windows(&mut shown),
                        CommandId::CalculatorHistory => {
                            return enter_calc_history(ctx, launcher, &mut shown);
                        }
                        CommandId::Settings => {
                            drop(shown);
                            if let Some(handle) = *lock_or_recover(handle_slot) {
                                tc_ui::post_command(handle, super::state::COMMAND_OPEN_SETTINGS);
                            }
                            return PaletteReply::CloseNoRestore;
                        }
                        _ => {}
                    }
                }
            }

            // 3. Calculator answer -> remember in persistent Calculator History AND update `ans`!
            if row.id.starts_with(CALCULATOR_PREFIX) {
                if secondary {
                    let expr = row.detail;
                    shown.last_dismissed_at = Some(Instant::now());
                    drop(shown);
                    let _ = tc_platform_win::clipboard().write_text(&expr);
                    return close_with_hud("Copied Expression".to_string());
                }
                if let Some(ctx) = ctx {
                    let badge = row.calc_badge.as_deref().unwrap_or("Result");
                    ctx.features
                        .record_calc(&row.detail, &row.name, &row.target, badge);
                }
                if let Some(val) = parse_numeric_answer(&row.target) {
                    launcher.set_last_calc_answer(Some(val));
                }
                let answer = row.target.clone();
                let display = row.name;
                shown.last_dismissed_at = Some(Instant::now());
                drop(shown);
                let _ = tc_platform_win::clipboard().write_text(&answer);
                return close_with_hud(format!("Copied {display}"));
            }

            // 4. Secondary action (`Ctrl+Enter`) on a File or App row -> Reveal in File Explorer.
            if secondary {
                if let Some(path) = row.id.strip_prefix(FILE_PREFIX) {
                    let path = path.to_string();
                    shown.last_dismissed_at = Some(Instant::now());
                    drop(shown);
                    let _ = tc_platform_win::reveal(&path);
                    return close_with_hud("Opened in Explorer".to_string());
                }
            }

            let is_window_cmd = LauncherState::window_command_of(&row.id).is_some();
            let id = row.id.clone();
            let name = row.name;
            let query = shown.query.clone();
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            match runner.open_with_feedback(&id, &query, false) {
                Ok(Some(feedback)) => close_with_hud(feedback),
                Ok(None) if is_window_cmd => close_with_hud(format!("Applied {name}")),
                _ => close_reply(),
            }
        }
        Mode::Clipboard => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let Some(item) = shown.clipboard_items.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            execute_clipboard_item(ctx, &item, !secondary, close_with_hud)
        }
        Mode::EditClipboard { .. } => PaletteReply::Keep,
        Mode::Emoji => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let Some(cell) = shown.emoji_cells.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            ctx.features.record_emoji_use(&cell.glyph);
            let glyph = cell.glyph;
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            if secondary || !tc_platform_win::has_paste_target() {
                // Keep emojis out of both YAL's Clipboard History and Windows Win+V history.
                ctx.hotkeys.suppress_clipboard_for_ms(800);
                let _ = tc_platform_win::clipboard().write_text_private(&glyph);
                close_with_hud(format!("Copied {glyph}"))
            } else {
                // Inject the emoji directly via Unicode SendInput so the user's clipboard
                // and Clipboard History are never overwritten or cluttered.
                let _ = tc_platform_win::type_unicode_async(&glyph);
                close_with_hud(format!("Inserted {glyph}"))
            }
        }
        Mode::Snippets => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            if index == shown.snippets.len() && shows_create_snippet_row(&shown.query) {
                return enter_create_snippet(&mut shown);
            }
            let Some(record) = shown.snippets.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            let expanded = ctx.features.expand_snippet(&record);
            let name = record.snippet.name;
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            if secondary {
                let _ = tc_platform_win::clipboard().write_text(&expanded);
                close_with_hud(format!("Copied {name}"))
            } else {
                let _ = tc_platform_win::copy_and_paste_async(&expanded);
                close_with_hud(format!("Pasted {name}"))
            }
        }
        Mode::CreateSnippet(draft) => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let mut next_draft = draft;
            let input = shown.query.clone();
            match next_draft.step {
                SnippetDraftStep::Name => {
                    let trimmed = input.trim();
                    if trimmed.is_empty() {
                        return PaletteReply::Keep;
                    }
                    next_draft.name = trimmed.to_string();
                    next_draft.step = SnippetDraftStep::Keyword;
                    shown.mode = Mode::CreateSnippet(next_draft.clone());
                    shown.query.clear();
                    PaletteReply::Navigate(create_snippet_model(&next_draft, ""))
                }
                SnippetDraftStep::Keyword => {
                    next_draft.keyword = input.trim().trim_start_matches('!').trim().to_string();
                    next_draft.step = SnippetDraftStep::Content;
                    shown.mode = Mode::CreateSnippet(next_draft.clone());
                    shown.query.clear();
                    PaletteReply::Navigate(create_snippet_model(&next_draft, ""))
                }
                SnippetDraftStep::Content => {
                    let body = if input.trim().is_empty() {
                        tc_platform_win::clipboard().read_text().unwrap_or_default()
                    } else {
                        input
                    };
                    if body.trim().is_empty() {
                        return PaletteReply::Keep;
                    }
                    let kw = if next_draft.keyword.is_empty() {
                        None
                    } else {
                        Some(next_draft.keyword.clone())
                    };
                    let _ = ctx.features.create_snippet(&next_draft.name, kw, body);
                    ctx.hotkeys
                        .sync_snippet_keywords(&ctx.settings, Arc::clone(&ctx.features));
                    enter_snippets(ctx, &mut shown)
                }
            }
        }
        Mode::Notes => {
            if index == shown.notes.len() && shows_create_note_row(&shown.query) {
                return enter_create_note(&mut shown);
            }
            let Some(note) = shown.notes.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            if secondary {
                let _ = tc_platform_win::open(&note.path.to_string_lossy());
                close_with_hud("Opened Note".to_string())
            } else {
                let _ = tc_platform_win::clipboard().write_text(&note.body);
                close_with_hud("Copied Note".to_string())
            }
        }
        Mode::CreateNote(draft) => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let mut next_draft = draft;
            let input = shown.query.clone();
            match next_draft.step {
                NoteDraftStep::Title => {
                    let trimmed = input.trim();
                    if trimmed.is_empty() {
                        return PaletteReply::Keep;
                    }
                    next_draft.title = trimmed.to_string();
                    next_draft.step = NoteDraftStep::Body;
                    shown.mode = Mode::CreateNote(next_draft.clone());
                    shown.query.clear();
                    PaletteReply::Navigate(create_note_model(&next_draft, ""))
                }
                NoteDraftStep::Body => {
                    let body = if input.trim().is_empty() {
                        tc_platform_win::clipboard().read_text().unwrap_or_default()
                    } else {
                        input
                    };
                    if body.trim().is_empty() {
                        return PaletteReply::Keep;
                    }
                    let _ = ctx.features.create_note(&next_draft.title, &body);
                    enter_notes(ctx, &mut shown)
                }
            }
        }
        Mode::Quicklinks => {
            if index == shown.quicklinks.len() && shows_create_quicklink_row(&shown.query) {
                return enter_create_quicklink(&mut shown);
            }
            let Some(link) = shown.quicklinks.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            if link.needs_query() {
                return enter_quicklink_arg(link, false, shown.query.clone(), &mut shown);
            }
            let url = link.expand_url("");
            let name = link.name;
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::open(&url);
            close_with_hud(format!("Opened {name}"))
        }
        Mode::QuicklinkArg { link, .. } => {
            let url = link.expand_url(&shown.query);
            let name = link.name;
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::open(&url);
            close_with_hud(format!("Opened {name}"))
        }
        Mode::SetAlias {
            entry_id,
            title,
            previous_query,
            ..
        } => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let trimmed = shown.query.trim().to_string();
            let value = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.as_str())
            };
            let _ = hotkeys::set_alias(&*ctx.settings, &entry_id, value);
            let reply = restore_launcher_query(launcher, Some(ctx), &mut shown, previous_query);
            if let PaletteReply::UpdateWithEdit(q, mut model) = reply {
                model.toast = Some(ToastModel {
                    kind: ToastKind::Success,
                    message: if trimmed.is_empty() {
                        format!("Cleared alias for {title}")
                    } else {
                        format!("Alias `{trimmed}` set for {title}")
                    },
                });
                return PaletteReply::UpdateWithEdit(q, model);
            }
            reply
        }
        Mode::EditSettingValue {
            key,
            title,
            previous_query,
            previous_selected,
            ..
        } => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let trimmed = shown.query.trim().to_string();
            let toast = if key == KEY_TRANSLATE_API_KEY_EDIT {
                let provider = translate::configured_provider(&*ctx.settings);
                if let Some(secret_key) = provider.secret_key() {
                    match tc_platform_win::secrets::set_secret(secret_key, &trimmed) {
                        Ok(()) => ToastModel {
                            kind: ToastKind::Success,
                            message: if trimmed.is_empty() {
                                format!("Cleared {} API key", provider.short_label())
                            } else {
                                format!("Saved {} API key (DPAPI)", provider.short_label())
                            },
                        },
                        Err(err) => ToastModel {
                            kind: ToastKind::Error,
                            message: format!("Failed to save API key: {err}"),
                        },
                    }
                } else {
                    ToastModel {
                        kind: ToastKind::Info,
                        message: "Google Free requires no API key".to_string(),
                    }
                }
            } else {
                let _ = ctx.settings.set(&key, &trimmed);
                ToastModel {
                    kind: ToastKind::Success,
                    message: if trimmed.is_empty() {
                        format!("Reset {title} to default")
                    } else {
                        format!("Saved {title}")
                    },
                }
            };
            let rows = collect_settings_rows(ctx, &previous_query);
            let sel = previous_selected.min(rows.len().saturating_sub(1));
            shown.mode = Mode::Settings;
            shown.query = previous_query.clone();
            shown.settings_rows = rows.clone();
            shown.selected = sel;
            let mut model = settings_model_for(&previous_query, &rows, sel);
            model.toast = Some(toast);
            PaletteReply::UpdateWithEdit(previous_query, model)
        }
        Mode::CreateQuicklink(draft) => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let mut next_draft = draft;
            let input = shown.query.clone();
            match next_draft.step {
                QuicklinkDraftStep::Name => {
                    let trimmed = input.trim();
                    if trimmed.is_empty() {
                        return PaletteReply::Keep;
                    }
                    next_draft.name = trimmed.to_string();
                    next_draft.step = QuicklinkDraftStep::Url;
                    shown.mode = Mode::CreateQuicklink(next_draft.clone());
                    shown.query.clear();
                    PaletteReply::Navigate(create_quicklink_model(&next_draft, ""))
                }
                QuicklinkDraftStep::Url => {
                    let trimmed = input.trim();
                    if trimmed.is_empty() {
                        return PaletteReply::Keep;
                    }
                    ctx.features.add_quicklink(&next_draft.name, trimmed);
                    enter_quicklinks(ctx, &mut shown)
                }
            }
        }
        Mode::RunShell => {
            let cmd = shown.query.trim().to_string();
            if cmd.is_empty() {
                return PaletteReply::Keep;
            }
            let running_msg = format!("Running `{cmd}`…");
            shown.last_shell_output = Some(running_msg.clone());
            shown.query.clear();
            drop(shown);

            let shown_bg = Arc::clone(shown_lock);
            let handle_bg = Arc::clone(handle_slot);
            let _ = std::thread::Builder::new()
                .name("yal-shell-cmd".to_string())
                .spawn(move || {
                    let output = match FeatureStores::run_shell_command(&cmd) {
                        Ok(out) => {
                            let _ = tc_platform_win::clipboard().write_text(&out);
                            out
                        }
                        Err(err) => format!("Error: {err}"),
                    };
                    if let Ok(mut guard) = shown_bg.lock() {
                        guard.last_shell_output = Some(output);
                    }
                    if let Ok(guard) = handle_bg.lock() {
                        if let Some(handle) = *guard {
                            tc_ui::post_refresh(handle);
                        }
                    }
                });
            PaletteReply::Navigate(run_shell_model("", Some(&running_msg)))
        }
        Mode::Status => enter_launcher(launcher, ctx, &mut shown, true),
        Mode::Files => {
            let Some(row) = shown.file_rows.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            let path = row.target;
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            if secondary {
                let _ = tc_platform_win::reveal(&path);
                close_with_hud("Opened in Explorer".to_string())
            } else {
                let _ = tc_platform_win::open(&path);
                close_reply()
            }
        }
        Mode::SwitchWindows => {
            let Some(win) = shown.windows.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::window_control::focus_window(win.handle);
            close_reply()
        }
        Mode::CalcHistory => {
            // Index 0 may be a live `ans` calculation hero card.
            if let Some(live) = shown.calc_live.clone() {
                if index == 0 {
                    if let Some(ctx) = ctx {
                        let badge = live.calc_badge.as_deref().unwrap_or("Result");
                        ctx.features
                            .record_calc(&live.detail, &live.name, &live.target, badge);
                    }
                    if let Some(val) = parse_numeric_answer(&live.target) {
                        launcher.set_last_calc_answer(Some(val));
                    }
                    shown.last_dismissed_at = Some(Instant::now());
                    drop(shown);
                    if secondary {
                        let _ = tc_platform_win::copy_and_paste_async(&live.target);
                        return close_with_hud(format!("Pasted {}", live.name));
                    }
                    let _ = tc_platform_win::clipboard().write_text(&live.target);
                    return close_with_hud(format!("Copied {}", live.name));
                }
            }
            let entry_idx = if shown.calc_live.is_some() {
                index.saturating_sub(1)
            } else {
                index
            };
            let Some(entry) = shown.calc_entries.get(entry_idx).cloned() else {
                return PaletteReply::Keep;
            };
            if let Some(val) = parse_numeric_answer(&entry.copy_text) {
                launcher.set_last_calc_answer(Some(val));
            }
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            if secondary {
                let _ = tc_platform_win::copy_and_paste_async(&entry.copy_text);
                close_with_hud(format!("Pasted {}", entry.display))
            } else {
                let _ = tc_platform_win::clipboard().write_text(&entry.copy_text);
                close_with_hud(format!("Copied {}", entry.display))
            }
        }
        Mode::ColorHistory => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            if shown.color_entries.is_empty() && shown.query.trim().is_empty() {
                if let Some(ctx_shared) = ctx_arc {
                    shown.visible = false;
                    shown.last_dismissed_at = Some(Instant::now());
                    drop(shown);
                    if let Some(handle) = *lock_or_recover(handle_slot) {
                        tools::launch_color_picker(
                            handle,
                            Arc::clone(&ctx_shared.features),
                            Arc::clone(&ctx_shared.settings),
                            Arc::clone(&ctx_shared.tools),
                            110,
                        );
                    }
                    return close_reply();
                }
                return PaletteReply::Keep;
            }
            let Some(entry) = shown.color_entries.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            let fmt = tools::configured_color_format(&*ctx.settings);
            let fmt = if secondary { fmt.next() } else { fmt };
            let formatted = fmt.format(tc_clipboard::color_from_rgb(entry.r, entry.g, entry.b));
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::clipboard().write_text(&formatted);
            close_with_hud(format!("Copied {formatted}"))
        }
        Mode::OcrPreview => match index {
            0 => {
                let Some(state) = shown.ocr_preview.clone() else {
                    return PaletteReply::Keep;
                };
                if state.text.trim().is_empty() {
                    return PaletteReply::Keep;
                }
                shown.last_dismissed_at = Some(Instant::now());
                drop(shown);
                let _ = tc_platform_win::clipboard().write_text(&state.text);
                close_with_hud(format!(
                    "Copied {} chars ({})",
                    state.char_count,
                    state.mode.label()
                ))
            }
            1 => {
                let Some(state) = shown.ocr_preview.as_mut() else {
                    return PaletteReply::Keep;
                };
                state.toggle_mode();
                let mode_label = state.mode.label();
                let mut model = ocr_preview_model(state, 1);
                shown.selected = 1;
                model.toast = Some(ToastModel {
                    kind: ToastKind::Info,
                    message: format!("Switched to {mode_label} mode"),
                });
                PaletteReply::Update(model)
            }
            2 => {
                if let Some(ctx_shared) = ctx_arc {
                    shown.visible = false;
                    shown.last_dismissed_at = Some(Instant::now());
                    drop(shown);
                    if let Some(handle) = *lock_or_recover(handle_slot) {
                        tools::launch_screen_ocr(
                            handle,
                            Arc::clone(&ctx_shared.settings),
                            Arc::clone(&ctx_shared.tools),
                            110,
                        );
                    }
                    return close_reply();
                }
                PaletteReply::Keep
            }
            _ => PaletteReply::Keep,
        },
        Mode::Settings => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let Some(setting) = shown.settings_rows.get(index) else {
                return PaletteReply::Keep;
            };
            let key = setting.key.clone();
            let label = setting.label.clone();
            shown.selected = index;
            if key == KEY_RECORD_LAUNCHER_HOTKEY {
                return start_hotkey_capture(
                    ctx,
                    handle_slot,
                    &mut shown,
                    RecordingTarget::Launcher,
                );
            }
            if let Some(entry_id) = key.strip_prefix(KEY_RECORD_CMD_HOTKEY_PREFIX) {
                return start_hotkey_capture(
                    ctx,
                    handle_slot,
                    &mut shown,
                    RecordingTarget::Command {
                        entry_id: entry_id.to_string(),
                        title: label,
                    },
                );
            }
            if key == KEY_RESET_WINDOW_POSITION {
                if let Some(handle) = *lock_or_recover(handle_slot) {
                    tc_ui::post_reset_position(handle);
                }
                return PaletteReply::Keep;
            }
            if key == KEY_TRANSLATE_API_KEY_EDIT {
                let provider = translate::configured_provider(&*ctx.settings);
                let has_existing = provider
                    .secret_key()
                    .is_some_and(tc_platform_win::secrets::has_secret);
                let title = format!("{} API Key", provider.short_label());
                let hint =
                    "Encrypted per-user with Windows DPAPI (never exported in backups)".to_string();
                let prev_q = shown.query.clone();
                shown.mode = Mode::EditSettingValue {
                    key: KEY_TRANSLATE_API_KEY_EDIT.to_string(),
                    title: title.clone(),
                    hint: hint.clone(),
                    masked: true,
                    has_existing,
                    previous_query: prev_q,
                    previous_selected: index,
                };
                shown.query.clear();
                shown.selected = 0;
                return PaletteReply::UpdateWithEdit(
                    String::new(),
                    edit_setting_value_model(&title, &hint, true, has_existing, ""),
                );
            }
            if key == translate::KEY_TRANSLATE_OPENAI_URL
                || key == translate::KEY_TRANSLATE_OPENAI_MODEL
            {
                let (title, hint, current) = if key == translate::KEY_TRANSLATE_OPENAI_URL {
                    (
                        "Translate Endpoint URL".to_string(),
                        "OpenAI-compatible base URL (e.g. https://api.openai.com/v1 or http://127.0.0.1:11434/v1)".to_string(),
                        translate::configured_openai_base_url(&*ctx.settings),
                    )
                } else {
                    (
                        "Translate Model".to_string(),
                        "Model ID (e.g. gpt-4o-mini, gemini-2.5-flash, qwen2.5:7b)".to_string(),
                        translate::configured_openai_model(&*ctx.settings),
                    )
                };
                let prev_q = shown.query.clone();
                shown.mode = Mode::EditSettingValue {
                    key,
                    title: title.clone(),
                    hint: hint.clone(),
                    masked: false,
                    has_existing: true,
                    previous_query: prev_q,
                    previous_selected: index,
                };
                shown.query = current.clone();
                shown.selected = 0;
                return PaletteReply::UpdateWithEdit(
                    current.clone(),
                    edit_setting_value_model(&title, &hint, false, true, &current),
                );
            }
            let query = shown.query.clone();
            let toast = advance_native_setting(ctx, launcher, handle_slot, &key);
            let updated = collect_settings_rows(ctx, &query);
            let clamped = index.min(updated.len().saturating_sub(1));
            shown.settings_rows = updated.clone();
            shown.selected = clamped;
            let mut model = settings_model_for(&query, &updated, clamped);
            model.toast = toast;
            if key == tc_palette::KEY_APPEARANCE || key == super::settings::KEY_THEME_PRESET {
                PaletteReply::UpdateTheme(Box::new(theme_from_settings(&ctx.settings)), model)
            } else {
                PaletteReply::Update(model)
            }
        }
    }
}

/// Tertiary action (`Alt+Enter`): Run as Administrator (App) / Properties (File) / Reveal (Note).
pub(super) fn handle_tertiary(
    index: usize,
    shown_lock: &Arc<Mutex<Shown>>,
    close_with_hud: &dyn Fn(String) -> PaletteReply,
) -> PaletteReply {
    let mut shown = lock_shown(shown_lock);
    match shown.mode {
        Mode::Launcher => {
            let Some(row) = shown.rows.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            match row.kind.as_str() {
                APPLICATIONS => {
                    let _ = tc_platform_win::run_as_admin(&row.target);
                    close_with_hud(format!("Running {} as Admin", row.name))
                }
                FILE_SECTION => {
                    let _ = tc_platform_win::show_properties(&row.target);
                    close_with_hud("Opened Properties".to_string())
                }
                CALCULATOR_SECTION => {
                    let _ = tc_platform_win::clipboard().write_text(&row.detail);
                    close_with_hud("Copied Expression".to_string())
                }
                WIN_SETTING_SECTION => {
                    let _ = tc_platform_win::clipboard().write_text(&row.target);
                    close_with_hud("Copied URI".to_string())
                }
                QUICKLINK_SECTION => {
                    let _ = tc_platform_win::clipboard().write_text(&row.target);
                    close_with_hud("Copied URL".to_string())
                }
                _ if row.id.starts_with(FALLBACK_URL_PREFIX) => {
                    let _ = tc_platform_win::clipboard().write_text(&row.target);
                    close_with_hud("Copied URL".to_string())
                }
                _ => PaletteReply::Keep,
            }
        }
        Mode::Files => {
            let Some(row) = shown.file_rows.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::show_properties(&row.target);
            close_with_hud("Opened Properties".to_string())
        }
        Mode::Notes => {
            let Some(note) = shown.notes.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::reveal(&note.path.to_string_lossy());
            close_with_hud("Opened in Explorer".to_string())
        }
        _ => PaletteReply::Keep,
    }
}

/// Quaternary action (`Shift+Enter`): Open File Location / Show in Explorer.
pub(super) fn handle_quaternary(
    index: usize,
    shown_lock: &Arc<Mutex<Shown>>,
    close_with_hud: &dyn Fn(String) -> PaletteReply,
) -> PaletteReply {
    let mut shown = lock_shown(shown_lock);
    match shown.mode {
        Mode::Launcher => {
            let Some(row) = shown.rows.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            if matches!(row.kind.as_str(), APPLICATIONS | FILE_SECTION) {
                shown.last_dismissed_at = Some(Instant::now());
                drop(shown);
                let _ = tc_platform_win::reveal(&row.target);
                return close_with_hud("Opened in Explorer".to_string());
            }
            PaletteReply::Keep
        }
        Mode::Files => {
            let Some(row) = shown.file_rows.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::reveal(&row.target);
            close_with_hud("Opened in Explorer".to_string())
        }
        Mode::Notes => {
            let Some(note) = shown.notes.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::reveal(&note.path.to_string_lossy());
            close_with_hud("Opened in Explorer".to_string())
        }
        _ => PaletteReply::Keep,
    }
}

/// Copy chord (`Alt+C`): Copy Path / Plain Text / Raw Template / URL / URI / Expression.
pub(super) fn handle_copy_chord(
    index: usize,
    shown_lock: &Arc<Mutex<Shown>>,
    launcher: &Arc<LauncherState>,
    ctx: Option<&NativeContext>,
    close_with_hud: &dyn Fn(String) -> PaletteReply,
) -> PaletteReply {
    let mut shown = lock_shown(shown_lock);
    match shown.mode {
        Mode::Launcher => {
            let Some(row) = shown.rows.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            let (text, hud) =
                match row.kind.as_str() {
                    APPLICATIONS | FILE_SECTION => (row.target.clone(), "Copied Path".to_string()),
                    CALCULATOR_SECTION => {
                        if let Some(val) = parse_numeric_answer(&row.target) {
                            launcher.set_last_calc_answer(Some(val));
                        }
                        (row.target.clone(), format!("Copied {}", row.name))
                    }
                    SNIPPET_SECTION => {
                        let raw =
                            row.id
                                .strip_prefix(INLINE_SNIPPET_PREFIX)
                                .and_then(|sid| {
                                    ctx.and_then(|c| {
                                        c.features.snippets.lock().ok().and_then(|g| {
                                            g.record(sid).map(|r| r.snippet.text.clone())
                                        })
                                    })
                                })
                                .unwrap_or_else(|| row.detail.clone());
                        (raw, "Copied Template".to_string())
                    }
                    QUICKLINK_SECTION => (row.target.clone(), "Copied URL".to_string()),
                    _ if row.id.starts_with(FALLBACK_URL_PREFIX) => {
                        (row.target.clone(), "Copied URL".to_string())
                    }
                    WIN_SETTING_SECTION => (row.target.clone(), "Copied URI".to_string()),
                    _ => (row.name.clone(), "Copied Name".to_string()),
                };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::clipboard().write_text(&text);
            close_with_hud(hud)
        }
        Mode::Clipboard => {
            let Some(item) = shown.clipboard_items.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            let text = item
                .plain_text()
                .map(str::to_string)
                .or(item.text)
                .unwrap_or_default();
            if text.is_empty() {
                return PaletteReply::Keep;
            }
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::clipboard().write_text(&text);
            close_with_hud("Copied Plain Text".to_string())
        }
        Mode::Snippets => {
            let Some(rec) = shown.snippets.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::clipboard().write_text(&rec.snippet.text);
            close_with_hud("Copied Template".to_string())
        }
        Mode::Quicklinks => {
            let Some(link) = shown.quicklinks.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::clipboard().write_text(&link.url_template);
            close_with_hud("Copied URL".to_string())
        }
        Mode::Files => {
            let Some(row) = shown.file_rows.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::clipboard().write_text(&row.target);
            close_with_hud("Copied Path".to_string())
        }
        Mode::CalcHistory => {
            let expr = if let Some(live) = shown.calc_live.as_ref() {
                if index == 0 {
                    live.detail.clone()
                } else {
                    match shown.calc_entries.get(index.saturating_sub(1)) {
                        Some(e) => e.expression.clone(),
                        None => return PaletteReply::Keep,
                    }
                }
            } else {
                match shown.calc_entries.get(index) {
                    Some(e) => e.expression.clone(),
                    None => return PaletteReply::Keep,
                }
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::clipboard().write_text(&expr);
            close_with_hud("Copied Expression".to_string())
        }
        Mode::Notes => {
            let Some(note) = shown.notes.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::clipboard().write_text(&note.body);
            close_with_hud("Copied Note".to_string())
        }
        Mode::SwitchWindows => {
            let Some(win) = shown.windows.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::clipboard().write_text(&win.title);
            close_with_hud("Copied Window Title".to_string())
        }
        Mode::Emoji => {
            let Some(cell) = shown.emoji_cells.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::clipboard().write_text(&cell.name);
            close_with_hud("Copied Emoji Name".to_string())
        }
        Mode::ColorHistory => {
            let Some(entry) = shown.color_entries.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::clipboard().write_text(&entry.hex);
            close_with_hud(format!("Copied {}", entry.hex))
        }
        Mode::OcrPreview => {
            let Some(state) = shown.ocr_preview.clone() else {
                return PaletteReply::Keep;
            };
            if state.text.trim().is_empty() {
                return PaletteReply::Keep;
            }
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            let _ = tc_platform_win::clipboard().write_text(&state.text);
            close_with_hud(format!(
                "Copied {} chars ({})",
                state.char_count,
                state.mode.label()
            ))
        }
        _ => PaletteReply::Keep,
    }
}

pub(super) fn enter_edit_clipboard(
    ctx: Option<&NativeContext>,
    shown: &mut Shown,
    selected: usize,
) -> PaletteReply {
    let Some(item) = shown.clipboard_items.get(selected).cloned() else {
        return PaletteReply::Keep;
    };
    if item.kind == ItemKind::Text {
        let text = item.text.clone().unwrap_or_default();
        let previous_query = shown.query.clone();
        shown.mode = Mode::EditClipboard {
            item: item.clone(),
            previous_query,
            previous_selected: selected,
        };
        shown.action_menu_open = false;
        PaletteReply::Navigate(edit_clipboard_model(&item, &text))
    } else {
        shown.action_menu_open = false;
        let toast = ToastModel {
            kind: ToastKind::Info,
            message: "Only text clipboard entries can be edited".to_string(),
        };
        match rebuild_current_model(ctx, shown, Some(toast)) {
            Some(model) => PaletteReply::Update(model),
            None => PaletteReply::Keep,
        }
    }
}

pub(super) fn handle_editor_submit(
    text: &str,
    as_new: bool,
    shown_lock: &Arc<Mutex<Shown>>,
    ctx: Option<&NativeContext>,
) -> PaletteReply {
    let (item, previous_query, previous_selected, filter) = {
        let shown = lock_shown(shown_lock);
        let Mode::EditClipboard {
            item,
            previous_query,
            previous_selected,
        } = shown.mode.clone()
        else {
            return PaletteReply::Keep;
        };
        (
            item,
            previous_query,
            previous_selected,
            shown.clipboard_filter,
        )
    };
    let dark = ctx
        .map(|c| tools::settings_prefers_dark(&*c.settings))
        .unwrap_or_else(tc_platform_win::apps_use_dark_theme);
    if text.trim().is_empty() {
        tc_ui::show_hud("Cannot save empty text", dark);
        return PaletteReply::Keep;
    }
    let Some(ctx) = ctx else {
        return PaletteReply::Keep;
    };
    if !as_new {
        match ctx.features.update_clipboard_text(&item, text) {
            Ok(Some(updated)) => {
                let items = ctx.features.search_clipboard_view(&previous_query, filter);
                let idx = items
                    .iter()
                    .position(|c| c.id == updated.id)
                    .unwrap_or_else(|| previous_selected.min(items.len().saturating_sub(1)));
                let mut shown = lock_shown(shown_lock);
                shown.mode = Mode::Clipboard;
                shown.action_menu_open = false;
                shown.query = previous_query.clone();
                shown.clipboard_items = items.clone();
                shown.selected = idx;
                let mut model =
                    build_clipboard_screen_model(ctx, &mut shown, &previous_query, &items, idx);
                apply_recording_overlay(&mut model, &shown);
                model.toast = Some(ToastModel {
                    kind: ToastKind::Success,
                    message: "Updated clipboard entry".to_string(),
                });
                PaletteReply::UpdateWithEdit(previous_query, model)
            }
            Ok(None) => {
                let items = ctx.features.search_clipboard_view(&previous_query, filter);
                let idx = previous_selected.min(items.len().saturating_sub(1));
                let mut shown = lock_shown(shown_lock);
                shown.mode = Mode::Clipboard;
                shown.action_menu_open = false;
                shown.query = previous_query.clone();
                shown.clipboard_items = items.clone();
                shown.selected = idx;
                let mut model =
                    build_clipboard_screen_model(ctx, &mut shown, &previous_query, &items, idx);
                apply_recording_overlay(&mut model, &shown);
                model.toast = Some(ToastModel {
                    kind: ToastKind::Info,
                    message: "Entry no longer exists".to_string(),
                });
                PaletteReply::UpdateWithEdit(previous_query, model)
            }
            Err(err) => {
                tc_ui::show_hud(err, dark);
                PaletteReply::Keep
            }
        }
    } else {
        match ctx.features.add_clipboard_text(text) {
            Ok(Some(created)) => {
                ctx.hotkeys.suppress_clipboard_for_ms(600);
                let copied = tc_platform_win::clipboard().write_text(text).is_ok();
                let mut active_filter = filter;
                let mut items = ctx.features.search_clipboard_view("", active_filter);
                if !items.iter().any(|c| c.id == created.id) {
                    active_filter = ClipboardViewFilter::All;
                    items = ctx.features.search_clipboard_view("", active_filter);
                }
                let idx = items.iter().position(|c| c.id == created.id).unwrap_or(0);
                let mut shown = lock_shown(shown_lock);
                shown.mode = Mode::Clipboard;
                shown.action_menu_open = false;
                shown.query.clear();
                shown.clipboard_filter = active_filter;
                shown.clipboard_items = items.clone();
                shown.selected = idx;
                let mut model = build_clipboard_screen_model(ctx, &mut shown, "", &items, idx);
                apply_recording_overlay(&mut model, &shown);
                model.toast = Some(if copied {
                    ToastModel {
                        kind: ToastKind::Success,
                        message: "Saved as new copy & copied to clipboard".to_string(),
                    }
                } else {
                    ToastModel {
                        kind: ToastKind::Info,
                        message: "Saved as new copy (failed to copy to clipboard)".to_string(),
                    }
                });
                PaletteReply::Navigate(model)
            }
            Ok(None) => {
                tc_ui::show_hud(
                    "Entry could not be added (check clipboard length/policy)",
                    dark,
                );
                PaletteReply::Keep
            }
            Err(err) => {
                tc_ui::show_hud(err, dark);
                PaletteReply::Keep
            }
        }
    }
}
