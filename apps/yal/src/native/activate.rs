//! Palette keyboard & mouse activation handlers (Enter, Esc/Back, copy chords,
//! tertiary/quaternary shortcuts, inline editor submission, and clipboard paste queue).

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use tc_clipboard::{ClipboardItem, ItemKind};
use tc_core::CommandId;
use tc_palette::FileType;
use tc_platform::{Clipboard, Settings};
use tc_platform_win::WindowsClipboard;
use tc_ui::{PaletteHandle, PaletteReply, ToastKind, ToastModel};

use crate::features::{ClipboardViewFilter, FeatureStores};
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
    edit_setting_value_model, ocr_preview_model, parse_clipboard_file_paths, run_shell_model,
    shows_create_note_row, shows_create_quicklink_row, shows_create_snippet_row, snippets_model,
    NoteDraftStep, QuicklinkDraftStep, SnippetDraftStep, FALLBACK_CMD_PREFIX, FALLBACK_URL_PREFIX,
};
use crate::shell::FILE_SEARCH_ENABLED;
use crate::tools;
use crate::translate;
use crate::win_settings::{self, WIN_SETTING_PREFIX, WIN_SETTING_SECTION};

use super::actions::start_hotkey_capture;
use super::render_model::{
    apply_recording_overlay, build_clipboard_screen_model, build_root_search_rows,
    is_compact_window_mode, model_for_with_icons, rebuild_reply,
};
use super::screens_nav::{
    build_files_model, enter_about, enter_calc_history, enter_clipboard, enter_color_history,
    enter_create_note, enter_create_quicklink, enter_create_snippet, enter_emoji, enter_files,
    enter_files_directory, enter_launcher, enter_notes, enter_quicklink_arg, enter_quicklinks,
    enter_run_shell, enter_snippets, enter_switch_windows, run_export_backup,
    spawn_import_backup_dialog, spawn_import_raycast_dialog, suggestions_with_favorites,
};
use super::settings::{
    advance_native_setting, collect_settings_rows, settings_model_for, theme_from_settings,
};
use super::state::{
    lock_or_recover, lock_shown, toast, update_with_toast, Mode, NativeContext, RecordingTarget,
    Shown, APPLICATIONS, INLINE_SNIPPET_PREFIX, KEY_RECORD_CMD_HOTKEY_PREFIX,
    KEY_RECORD_LAUNCHER_HOTKEY, KEY_RESET_WINDOW_POSITION, KEY_TRANSLATE_API_KEY_EDIT,
    QUICKLINK_SECTION, REFRESH_SHELL, ROOT_QUICKLINK_PREFIX, SNIPPET_SECTION,
};

fn copy_and_close(
    mut shown: MutexGuard<'_, Shown>,
    text: &str,
    hud: impl Into<String>,
    close_with_hud: &dyn Fn(String) -> PaletteReply,
) -> PaletteReply {
    shown.last_dismissed_at = Some(Instant::now());
    drop(shown);
    let _ = tc_platform_win::clipboard().write_text(text);
    close_with_hud(hud.into())
}

fn paste_or_copy_and_close(
    mut shown: MutexGuard<'_, Shown>,
    text: &str,
    name: &str,
    secondary: bool,
    close_with_hud: &dyn Fn(String) -> PaletteReply,
) -> PaletteReply {
    shown.last_dismissed_at = Some(Instant::now());
    drop(shown);
    if secondary {
        let _ = tc_platform_win::clipboard().write_text(text);
        close_with_hud(format!("Copied {name}"))
    } else {
        let _ = tc_platform_win::copy_and_paste_async(text);
        close_with_hud(format!("Pasted {name}"))
    }
}

fn reveal_and_close(
    mut shown: MutexGuard<'_, Shown>,
    path: &str,
    close_with_hud: &dyn Fn(String) -> PaletteReply,
) -> PaletteReply {
    shown.last_dismissed_at = Some(Instant::now());
    drop(shown);
    let _ = tc_platform_win::reveal(path);
    close_with_hud("Opened in Explorer".to_string())
}

fn open_and_close(
    mut shown: MutexGuard<'_, Shown>,
    target: &str,
    hud: impl Into<String>,
    close_with_hud: &dyn Fn(String) -> PaletteReply,
) -> PaletteReply {
    shown.last_dismissed_at = Some(Instant::now());
    drop(shown);
    let _ = tc_platform_win::open(target);
    close_with_hud(hud.into())
}

pub(super) fn restore_settings_view(
    ctx: &NativeContext,
    shown: &mut Shown,
    previous_query: String,
    previous_selected: usize,
    toast_opt: Option<ToastModel>,
) -> PaletteReply {
    let rows = collect_settings_rows(ctx, &previous_query);
    let sel = previous_selected.min(rows.len().saturating_sub(1));
    shown.mode = Mode::Settings;
    shown.query = previous_query.clone();
    shown.settings_rows = rows.clone();
    shown.selected = sel;
    let mut model = settings_model_for(&previous_query, &rows, sel);
    model.toast = toast_opt;
    PaletteReply::UpdateWithEdit(previous_query, model)
}

#[allow(clippy::too_many_arguments)]
fn restore_clipboard_view(
    ctx: &NativeContext,
    shown: &mut Shown,
    query: String,
    filter: ClipboardViewFilter,
    target_id: Option<&str>,
    fallback_idx: usize,
    toast_opt: Option<ToastModel>,
    navigate: bool,
) -> PaletteReply {
    let items = ctx.features.search_clipboard_view(&query, filter);
    let idx = target_id
        .and_then(|id| items.iter().position(|c| c.id == id))
        .unwrap_or_else(|| fallback_idx.min(items.len().saturating_sub(1)));
    shown.mode = Mode::Clipboard;
    shown.action_menu_open = false;
    shown.query = query.clone();
    shown.clipboard_filter = filter;
    shown.clipboard_items = items.clone();
    shown.selected = idx;
    let mut model = build_clipboard_screen_model(ctx, shown, &query, &items, idx);
    apply_recording_overlay(&mut model, shown);
    model.toast = toast_opt;
    if navigate {
        PaletteReply::Navigate(model)
    } else {
        PaletteReply::UpdateWithEdit(query, model)
    }
}

pub(super) fn execute_clipboard_item(
    ctx: &NativeContext,
    item: &ClipboardItem,
    paste: bool,
    close_with_hud: &dyn Fn(String) -> PaletteReply,
) -> PaletteReply {
    ctx.features.promote_clipboard_item(item);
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
            let verb = if should_paste {
                let _ = tc_platform_win::paste_files_async(&paths);
                "Pasted"
            } else {
                let _ = WindowsClipboard::new().write_files(&paths);
                "Copied"
            };
            close_with_hud(if count == 1 {
                format!("{verb} File")
            } else {
                format!("{verb} {count} Files")
            })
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
    ctx.features
        .execute_paste_queue_next(&ctx.hotkeys)
        .map_or(PaletteReply::Keep, close_with_hud)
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
        return rebuild_reply(
            ctx,
            &mut shown,
            Some(toast(ToastKind::Info, "Hotkey recording cancelled")),
        );
    }
    match shown.mode.clone() {
        Mode::Launcher => {
            if close_at_root {
                shown.dismiss();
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
                return enter_files_directory(&mut shown, launcher, ctx, next_dir);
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
                restore_settings_view(ctx, &mut shown, previous_query, previous_selected, None)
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
                let filter = shown.clipboard_filter;
                restore_clipboard_view(
                    ctx,
                    &mut shown,
                    previous_query,
                    filter,
                    None,
                    previous_selected,
                    None,
                    false,
                )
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
    shown.reset_mode(Mode::Launcher);
    shown.query = query.clone();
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

pub(super) fn run_power_tool(
    id: &str,
    mut shown: MutexGuard<'_, Shown>,
    ctx: &Arc<NativeContext>,
    handle_slot: &Arc<Mutex<Option<PaletteHandle>>>,
    delay_ms: u64,
    close_if_visible: bool,
    close_reply: &dyn Fn() -> PaletteReply,
) -> Option<PaletteReply> {
    match id {
        CMD_WELCOME_GUIDE => {
            ctx.onboarding.request_replay(true);
            shown.dismiss();
            drop(shown);
            if let Some(handle) = *lock_or_recover(handle_slot) {
                tc_ui::post_command(handle, COMMAND_OPEN_ONBOARDING);
            }
            Some(if close_if_visible {
                close_reply()
            } else {
                PaletteReply::Keep
            })
        }
        CMD_COLOR_HISTORY => {
            shown.visible = true;
            Some(enter_color_history(ctx, &mut shown, None))
        }
        CMD_SCREEN_OCR | CMD_SCREEN_TRANSLATE | CMD_COLOR_PICKER => {
            shown.dismiss();
            drop(shown);
            match id {
                CMD_SCREEN_OCR => {
                    if let Some(handle) = *lock_or_recover(handle_slot) {
                        tools::launch_screen_ocr(
                            handle,
                            Arc::clone(&ctx.settings),
                            Arc::clone(&ctx.tools),
                            delay_ms,
                        );
                    }
                }
                CMD_SCREEN_TRANSLATE => {
                    tools::launch_screen_translate(Arc::clone(&ctx.settings), delay_ms);
                }
                _ => {
                    if let Some(handle) = *lock_or_recover(handle_slot) {
                        tools::launch_color_picker(
                            handle,
                            Arc::clone(&ctx.features),
                            Arc::clone(&ctx.settings),
                            Arc::clone(&ctx.tools),
                            delay_ms,
                        );
                    }
                }
            }
            Some(close_reply())
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_screen_command(
    cmd: CommandId,
    mut shown: MutexGuard<'_, Shown>,
    shown_lock: &Arc<Mutex<Shown>>,
    launcher: &Arc<LauncherState>,
    ctx: &Arc<NativeContext>,
    handle_slot: &Arc<Mutex<Option<PaletteHandle>>>,
    close_reply: &dyn Fn() -> PaletteReply,
    close_with_hud: &dyn Fn(String) -> PaletteReply,
) -> Option<PaletteReply> {
    match cmd {
        CommandId::ClipboardHistory => Some(enter_clipboard(ctx, &mut shown)),
        CommandId::PasteSequentially => {
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            Some(paste_next_from_queue(ctx, close_with_hud))
        }
        CommandId::SearchEmoji => Some(enter_emoji(ctx, &mut shown)),
        CommandId::SearchSnippets => Some(enter_snippets(ctx, &mut shown)),
        CommandId::CreateSnippet => Some(enter_create_snippet(&mut shown)),
        CommandId::ShowNotes | CommandId::SearchNotes => Some(enter_notes(ctx, &mut shown)),
        CommandId::CreateNote => Some(enter_create_note(&mut shown)),
        CommandId::SearchQuicklinks => Some(enter_quicklinks(ctx, &mut shown)),
        CommandId::CreateQuicklink => Some(enter_create_quicklink(&mut shown)),
        CommandId::RunShellCommand => Some(enter_run_shell(&mut shown)),
        CommandId::ExportSettings => {
            shown.reset_mode(Mode::Status);
            drop(shown);
            Some(run_export_backup(ctx))
        }
        CommandId::ImportSettings | CommandId::ImportFromRaycast => {
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            if cmd == CommandId::ImportSettings {
                spawn_import_backup_dialog(
                    Arc::clone(ctx),
                    Arc::clone(launcher),
                    Arc::clone(shown_lock),
                    Arc::clone(handle_slot),
                );
            } else {
                spawn_import_raycast_dialog(
                    Arc::clone(ctx),
                    Arc::clone(shown_lock),
                    Arc::clone(handle_slot),
                );
            }
            Some(close_reply())
        }
        CommandId::About => Some(enter_about(launcher, &mut shown)),
        CommandId::SearchFiles => Some(enter_files(launcher, ctx, handle_slot, &mut shown)),
        CommandId::SwitchWindows => Some(enter_switch_windows(&mut shown)),
        CommandId::CalculatorHistory => Some(enter_calc_history(ctx, launcher, &mut shown)),
        CommandId::Settings => {
            drop(shown);
            if let Some(handle) = *lock_or_recover(handle_slot) {
                tc_ui::post_command(handle, super::state::COMMAND_OPEN_SETTINGS);
            }
            Some(PaletteReply::CloseNoRestore)
        }
        _ => None,
    }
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

            if let Some(snippet_id) = row.id.strip_prefix(INLINE_SNIPPET_PREFIX) {
                if let Some(ctx) = ctx {
                    if let Some(record) = lock_or_recover(&ctx.features.snippets)
                        .record(snippet_id)
                        .cloned()
                    {
                        let expanded = ctx.features.expand_snippet(&record);
                        return paste_or_copy_and_close(
                            shown,
                            &expanded,
                            &record.snippet.name,
                            secondary,
                            close_with_hud,
                        );
                    }
                }
                return PaletteReply::Keep;
            }

            if let Some(ql_name) = row.id.strip_prefix(ROOT_QUICKLINK_PREFIX) {
                if let Some(ctx) = ctx {
                    if let Some(link) = ctx
                        .features
                        .search_quicklinks("")
                        .into_iter()
                        .find(|l| l.name == ql_name)
                    {
                        if link.needs_query() {
                            return enter_quicklink_arg(
                                link,
                                true,
                                shown.query.clone(),
                                &mut shown,
                            );
                        }
                        let url = link.expand_url("");
                        return open_and_close(
                            shown,
                            &url,
                            format!("Opened {}", link.name),
                            close_with_hud,
                        );
                    }
                }
                return PaletteReply::Keep;
            }

            if let Some(setting_id) = row.id.strip_prefix(WIN_SETTING_PREFIX) {
                let target = win_settings::find_by_id(setting_id)
                    .map_or(&row.target[..], |item| item.target)
                    .to_string();
                if secondary {
                    return copy_and_close(shown, &target, "Copied URI", close_with_hud);
                }
                shown.last_dismissed_at = Some(Instant::now());
                drop(shown);
                let _ = win_settings::launch(&target);
                return close_with_hud(format!("Opened {}", row.name));
            }

            if let Some(cmd_key) = row.id.strip_prefix(FALLBACK_CMD_PREFIX) {
                let prefill = row.target.clone();
                if let Some(ctx) = ctx {
                    match cmd_key {
                        "search-files" => {
                            ctx.palette.open_screen("File Search");
                            shown.reset_mode(Mode::Files);
                            shown.query = prefill.clone();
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
                            let model = build_files_model(&mut shown, launcher, Some(ctx), 0);
                            return PaletteReply::UpdateWithEdit(prefill, model);
                        }
                        "search-snippets" => {
                            ctx.palette.open_screen("Snippets");
                            shown.reset_mode(Mode::Snippets);
                            shown.query = prefill.clone();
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

            if let Some(url) = row.id.strip_prefix(FALLBACK_URL_PREFIX) {
                if secondary {
                    return copy_and_close(shown, url, "Copied URL", close_with_hud);
                }
                return open_and_close(shown, url, "Opened in Browser", close_with_hud);
            }

            if is_power_tool_command(&row.id) {
                launcher.remember(&row.id, &shown.query);
                let Some(ctx_shared) = ctx_arc else {
                    return PaletteReply::Keep;
                };
                if let Some(reply) = run_power_tool(
                    &row.id,
                    shown,
                    ctx_shared,
                    handle_slot,
                    110,
                    true,
                    close_reply,
                ) {
                    return reply;
                }
                return PaletteReply::Keep;
            }

            if let Some(cmd) = LauncherState::command_of(&row.id) {
                if let Some(ctx_shared) = ctx_arc {
                    if matches!(
                        cmd,
                        CommandId::ClipboardHistory
                            | CommandId::PasteSequentially
                            | CommandId::SearchEmoji
                            | CommandId::SearchSnippets
                            | CommandId::CreateSnippet
                            | CommandId::ShowNotes
                            | CommandId::SearchNotes
                            | CommandId::CreateNote
                            | CommandId::SearchQuicklinks
                            | CommandId::CreateQuicklink
                            | CommandId::RunShellCommand
                            | CommandId::ExportSettings
                            | CommandId::ImportSettings
                            | CommandId::ImportFromRaycast
                            | CommandId::About
                            | CommandId::SearchFiles
                            | CommandId::SwitchWindows
                            | CommandId::CalculatorHistory
                            | CommandId::Settings
                    ) {
                        return run_screen_command(
                            cmd,
                            shown,
                            shown_lock,
                            launcher,
                            ctx_shared,
                            handle_slot,
                            close_reply,
                            close_with_hud,
                        )
                        .unwrap_or(PaletteReply::Keep);
                    }
                }
            }

            if row.id.starts_with(CALCULATOR_PREFIX) {
                if secondary {
                    return copy_and_close(shown, &row.detail, "Copied Expression", close_with_hud);
                }
                if let Some(ctx) = ctx {
                    let badge = row.calc_badge.as_deref().unwrap_or("Result");
                    ctx.features
                        .record_calc(&row.detail, &row.name, &row.target, badge);
                }
                if let Some(val) = parse_numeric_answer(&row.target) {
                    launcher.set_last_calc_answer(Some(val));
                }
                return copy_and_close(
                    shown,
                    &row.target,
                    format!("Copied {}", row.name),
                    close_with_hud,
                );
            }

            if secondary {
                if let Some(path) = row.id.strip_prefix(FILE_PREFIX) {
                    return reveal_and_close(shown, path, close_with_hud);
                }
            }

            let is_window_cmd = LauncherState::window_command_of(&row.id).is_some();
            let (id, name, query) = (row.id.clone(), row.name, shown.query.clone());
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            match runner.open_with_feedback(&id, &query, false) {
                Ok(Some(feedback)) => close_with_hud(feedback),
                Ok(None) if is_window_cmd => close_with_hud(format!("Applied {name}")),
                _ => close_reply(),
            }
        }
        Mode::Clipboard => {
            let (Some(ctx), Some(item)) = (ctx, shown.clipboard_items.get(index).cloned()) else {
                return PaletteReply::Keep;
            };
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            execute_clipboard_item(ctx, &item, !secondary, close_with_hud)
        }
        Mode::EditClipboard { .. } => PaletteReply::Keep,
        Mode::Emoji => {
            let (Some(ctx), Some(cell)) = (ctx, shown.emoji_cells.get(index).cloned()) else {
                return PaletteReply::Keep;
            };
            ctx.features.record_emoji_use(&cell.glyph);
            let glyph = cell.glyph;
            shown.last_dismissed_at = Some(Instant::now());
            drop(shown);
            if secondary || !tc_platform_win::has_paste_target() {
                ctx.hotkeys.suppress_clipboard_for_ms(800);
                let _ = tc_platform_win::clipboard().write_text_private(&glyph);
                close_with_hud(format!("Copied {glyph}"))
            } else {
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
            paste_or_copy_and_close(
                shown,
                &expanded,
                &record.snippet.name,
                secondary,
                close_with_hud,
            )
        }
        Mode::CreateSnippet(mut next_draft) => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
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
                    let kw = (!next_draft.keyword.is_empty()).then(|| next_draft.keyword.clone());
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
            if secondary {
                open_and_close(
                    shown,
                    &note.path.to_string_lossy(),
                    "Opened Note",
                    close_with_hud,
                )
            } else {
                copy_and_close(shown, &note.body, "Copied Note", close_with_hud)
            }
        }
        Mode::CreateNote(mut next_draft) => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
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
            open_and_close(shown, &url, format!("Opened {}", link.name), close_with_hud)
        }
        Mode::QuicklinkArg { link, .. } => {
            let url = link.expand_url(&shown.query);
            open_and_close(shown, &url, format!("Opened {}", link.name), close_with_hud)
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
            let _ = hotkeys::set_alias(
                &*ctx.settings,
                &entry_id,
                (!trimmed.is_empty()).then_some(trimmed.as_str()),
            );
            let reply = restore_launcher_query(launcher, Some(ctx), &mut shown, previous_query);
            if let PaletteReply::UpdateWithEdit(q, mut model) = reply {
                let msg = if trimmed.is_empty() {
                    format!("Cleared alias for {title}")
                } else {
                    format!("Alias `{trimmed}` set for {title}")
                };
                model.toast = Some(toast(ToastKind::Success, msg));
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
            let t = if key == KEY_TRANSLATE_API_KEY_EDIT {
                let provider = translate::configured_provider(&*ctx.settings);
                if let Some(secret_key) = provider.secret_key() {
                    match tc_platform_win::secrets::set_secret(secret_key, &trimmed) {
                        Ok(()) => toast(
                            ToastKind::Success,
                            if trimmed.is_empty() {
                                format!("Cleared {} API key", provider.short_label())
                            } else {
                                format!("Saved {} API key (DPAPI)", provider.short_label())
                            },
                        ),
                        Err(err) => {
                            toast(ToastKind::Error, format!("Failed to save API key: {err}"))
                        }
                    }
                } else {
                    toast(ToastKind::Info, "Google Free requires no API key")
                }
            } else {
                let _ = ctx.settings.set(&key, &trimmed);
                toast(
                    ToastKind::Success,
                    if trimmed.is_empty() {
                        format!("Reset {title} to default")
                    } else {
                        format!("Saved {title}")
                    },
                )
            };
            restore_settings_view(ctx, &mut shown, previous_query, previous_selected, Some(t))
        }
        Mode::CreateQuicklink(mut next_draft) => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let input = shown.query.clone();
            let trimmed = input.trim();
            if trimmed.is_empty() {
                return PaletteReply::Keep;
            }
            match next_draft.step {
                QuicklinkDraftStep::Name => {
                    next_draft.name = trimmed.to_string();
                    next_draft.step = QuicklinkDraftStep::Url;
                    shown.mode = Mode::CreateQuicklink(next_draft.clone());
                    shown.query.clear();
                    PaletteReply::Navigate(create_quicklink_model(&next_draft, ""))
                }
                QuicklinkDraftStep::Url => {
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

            let (shown_bg, handle_bg) = (Arc::clone(shown_lock), Arc::clone(handle_slot));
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
                    {
                        let mut shown = lock_or_recover(&shown_bg);
                        shown.last_shell_output = Some(output);
                        shown
                            .refresh_reasons
                            .fetch_or(REFRESH_SHELL, Ordering::Release);
                    }
                    if let Some(handle) = *lock_or_recover(&handle_bg) {
                        tc_ui::post_refresh(handle);
                    }
                });
            PaletteReply::Navigate(run_shell_model("", Some(&running_msg)))
        }
        Mode::Status => enter_launcher(launcher, ctx, &mut shown, true),
        Mode::Files => {
            let Some(row) = shown.file_rows.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            if secondary {
                reveal_and_close(shown, &row.target, close_with_hud)
            } else {
                shown.last_dismissed_at = Some(Instant::now());
                drop(shown);
                let _ = tc_platform_win::open(&row.target);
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
            if let Some(live) = shown.calc_live.clone().filter(|_| index == 0) {
                if let Some(ctx) = ctx {
                    let badge = live.calc_badge.as_deref().unwrap_or("Result");
                    ctx.features
                        .record_calc(&live.detail, &live.name, &live.target, badge);
                }
                if let Some(val) = parse_numeric_answer(&live.target) {
                    launcher.set_last_calc_answer(Some(val));
                }
                return paste_or_copy_and_close(
                    shown,
                    &live.target,
                    &live.name,
                    !secondary,
                    close_with_hud,
                );
            }
            let entry_idx = index.saturating_sub(usize::from(shown.calc_live.is_some()));
            let Some(entry) = shown.calc_entries.get(entry_idx).cloned() else {
                return PaletteReply::Keep;
            };
            if let Some(val) = parse_numeric_answer(&entry.copy_text) {
                launcher.set_last_calc_answer(Some(val));
            }
            paste_or_copy_and_close(
                shown,
                &entry.copy_text,
                &entry.display,
                !secondary,
                close_with_hud,
            )
        }
        Mode::ColorHistory => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            if shown.color_entries.is_empty() && shown.query.trim().is_empty() {
                if let Some(ctx_shared) = ctx_arc {
                    shown.dismiss();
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
            let base_fmt = tools::configured_color_format(&*ctx.settings);
            let fmt = if secondary { base_fmt.next() } else { base_fmt };
            let formatted = fmt.format(tc_clipboard::color_from_rgb(entry.r, entry.g, entry.b));
            copy_and_close(
                shown,
                &formatted,
                format!("Copied {formatted}"),
                close_with_hud,
            )
        }
        Mode::OcrPreview => match index {
            0 => {
                let Some(state) = shown
                    .ocr_preview
                    .clone()
                    .filter(|s| !s.text.trim().is_empty())
                else {
                    return PaletteReply::Keep;
                };
                copy_and_close(
                    shown,
                    &state.text,
                    format!("Copied {} chars ({})", state.char_count, state.mode.label()),
                    close_with_hud,
                )
            }
            1 => {
                let Some(state) = shown.ocr_preview.as_mut() else {
                    return PaletteReply::Keep;
                };
                state.toggle_mode();
                let mode_label = state.mode.label();
                let model = ocr_preview_model(state, 1);
                shown.selected = 1;
                update_with_toast(
                    model,
                    ToastKind::Info,
                    format!("Switched to {mode_label} mode"),
                )
            }
            2 => {
                if let Some(ctx_shared) = ctx_arc {
                    shown.dismiss();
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
            let (Some(ctx), Some(setting)) = (ctx, shown.settings_rows.get(index)) else {
                return PaletteReply::Keep;
            };
            let (key, label) = (setting.key.clone(), setting.label.clone());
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
            if key == KEY_TRANSLATE_API_KEY_EDIT
                || key == translate::KEY_TRANSLATE_OPENAI_URL
                || key == translate::KEY_TRANSLATE_OPENAI_MODEL
            {
                let (title, hint, masked, has_existing, initial) = if key
                    == KEY_TRANSLATE_API_KEY_EDIT
                {
                    let provider = translate::configured_provider(&*ctx.settings);
                    let has_existing = provider
                        .secret_key()
                        .is_some_and(tc_platform_win::secrets::has_secret);
                    (
                        format!("{} API Key", provider.short_label()),
                        "Encrypted per-user with Windows DPAPI (never exported in backups)"
                            .to_string(),
                        true,
                        has_existing,
                        String::new(),
                    )
                } else if key == translate::KEY_TRANSLATE_OPENAI_URL {
                    (
                            "Translate Endpoint URL".to_string(),
                            "OpenAI-compatible base URL (e.g. https://api.openai.com/v1 or http://127.0.0.1:11434/v1)".to_string(),
                            false,
                            true,
                            translate::configured_openai_base_url(&*ctx.settings),
                        )
                } else {
                    (
                        "Translate Model".to_string(),
                        "Model ID (e.g. gpt-4o-mini, gemini-2.5-flash, qwen2.5:7b)".to_string(),
                        false,
                        true,
                        translate::configured_openai_model(&*ctx.settings),
                    )
                };
                let prev_q = shown.query.clone();
                shown.reset_mode(Mode::EditSettingValue {
                    key,
                    title: title.clone(),
                    hint: hint.clone(),
                    masked,
                    has_existing,
                    previous_query: prev_q,
                    previous_selected: index,
                });
                shown.query = initial.clone();
                return PaletteReply::UpdateWithEdit(
                    initial.clone(),
                    edit_setting_value_model(&title, &hint, masked, has_existing, &initial),
                );
            }
            let query = shown.query.clone();
            let toast_opt = advance_native_setting(ctx, launcher, handle_slot, &key);
            let updated = collect_settings_rows(ctx, &query);
            let clamped = index.min(updated.len().saturating_sub(1));
            shown.settings_rows = updated.clone();
            shown.selected = clamped;
            let mut model = settings_model_for(&query, &updated, clamped);
            model.toast = toast_opt;
            if key == tc_palette::KEY_APPEARANCE || key == super::settings::KEY_THEME_PRESET {
                PaletteReply::UpdateTheme(Box::new(theme_from_settings(&ctx.settings)), model)
            } else {
                PaletteReply::Update(model)
            }
        }
    }
}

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
            match row.kind.as_str() {
                APPLICATIONS => {
                    shown.last_dismissed_at = Some(Instant::now());
                    drop(shown);
                    let _ = tc_platform_win::run_as_admin(&row.target);
                    close_with_hud(format!("Running {} as Admin", row.name))
                }
                FILE_SECTION => {
                    shown.last_dismissed_at = Some(Instant::now());
                    drop(shown);
                    let _ = tc_platform_win::show_properties(&row.target);
                    close_with_hud("Opened Properties".to_string())
                }
                CALCULATOR_SECTION => {
                    copy_and_close(shown, &row.detail, "Copied Expression", close_with_hud)
                }
                WIN_SETTING_SECTION => {
                    copy_and_close(shown, &row.target, "Copied URI", close_with_hud)
                }
                QUICKLINK_SECTION => {
                    copy_and_close(shown, &row.target, "Copied URL", close_with_hud)
                }
                _ if row.id.starts_with(FALLBACK_URL_PREFIX) => {
                    copy_and_close(shown, &row.target, "Copied URL", close_with_hud)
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
            reveal_and_close(shown, &note.path.to_string_lossy(), close_with_hud)
        }
        _ => PaletteReply::Keep,
    }
}

pub(super) fn handle_quaternary(
    index: usize,
    shown_lock: &Arc<Mutex<Shown>>,
    close_with_hud: &dyn Fn(String) -> PaletteReply,
) -> PaletteReply {
    let shown = lock_shown(shown_lock);
    match shown.mode {
        Mode::Launcher => {
            let Some(row) = shown.rows.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            if matches!(row.kind.as_str(), APPLICATIONS | FILE_SECTION) {
                return reveal_and_close(shown, &row.target, close_with_hud);
            }
            PaletteReply::Keep
        }
        Mode::Files => {
            let Some(row) = shown.file_rows.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            reveal_and_close(shown, &row.target, close_with_hud)
        }
        Mode::Notes => {
            let Some(note) = shown.notes.get(index).cloned() else {
                return PaletteReply::Keep;
            };
            reveal_and_close(shown, &note.path.to_string_lossy(), close_with_hud)
        }
        _ => PaletteReply::Keep,
    }
}

pub(super) fn handle_copy_chord(
    index: usize,
    shown_lock: &Arc<Mutex<Shown>>,
    launcher: &Arc<LauncherState>,
    ctx: Option<&NativeContext>,
    close_with_hud: &dyn Fn(String) -> PaletteReply,
) -> PaletteReply {
    let shown = lock_shown(shown_lock);
    let pair: Option<(String, String)> = (|| match shown.mode {
        Mode::Launcher => {
            let row = shown.rows.get(index)?.clone();
            Some(match row.kind.as_str() {
                APPLICATIONS | FILE_SECTION => (row.target, "Copied Path".to_string()),
                CALCULATOR_SECTION => {
                    if let Some(val) = parse_numeric_answer(&row.target) {
                        launcher.set_last_calc_answer(Some(val));
                    }
                    (row.target, format!("Copied {}", row.name))
                }
                SNIPPET_SECTION => {
                    let raw = row
                        .id
                        .strip_prefix(INLINE_SNIPPET_PREFIX)
                        .and_then(|sid| {
                            ctx.and_then(|c| {
                                lock_or_recover(&c.features.snippets)
                                    .record(sid)
                                    .map(|r| r.snippet.text.clone())
                            })
                        })
                        .unwrap_or(row.detail);
                    (raw, "Copied Template".to_string())
                }
                QUICKLINK_SECTION => (row.target, "Copied URL".to_string()),
                _ if row.id.starts_with(FALLBACK_URL_PREFIX) => {
                    (row.target, "Copied URL".to_string())
                }
                WIN_SETTING_SECTION => (row.target, "Copied URI".to_string()),
                _ => (row.name, "Copied Name".to_string()),
            })
        }
        Mode::Clipboard => {
            let item = shown.clipboard_items.get(index)?.clone();
            let text = item
                .plain_text()
                .map(str::to_string)
                .or(item.text)
                .filter(|t| !t.is_empty())?;
            Some((text, "Copied Plain Text".to_string()))
        }
        Mode::Snippets => Some((
            shown.snippets.get(index)?.snippet.text.clone(),
            "Copied Template".to_string(),
        )),
        Mode::Quicklinks => Some((
            shown.quicklinks.get(index)?.url_template.clone(),
            "Copied URL".to_string(),
        )),
        Mode::Files => Some((
            shown.file_rows.get(index)?.target.clone(),
            "Copied Path".to_string(),
        )),
        Mode::CalcHistory => {
            let expr = if let Some(live) = shown.calc_live.as_ref() {
                if index == 0 {
                    live.detail.clone()
                } else {
                    shown.calc_entries.get(index - 1)?.expression.clone()
                }
            } else {
                shown.calc_entries.get(index)?.expression.clone()
            };
            Some((expr, "Copied Expression".to_string()))
        }
        Mode::Notes => Some((
            shown.notes.get(index)?.body.clone(),
            "Copied Note".to_string(),
        )),
        Mode::SwitchWindows => Some((
            shown.windows.get(index)?.title.clone(),
            "Copied Window Title".to_string(),
        )),
        Mode::Emoji => Some((
            shown.emoji_cells.get(index)?.name.clone(),
            "Copied Emoji Name".to_string(),
        )),
        Mode::ColorHistory => {
            let hex = shown.color_entries.get(index)?.hex.clone();
            let hud = format!("Copied {hex}");
            Some((hex, hud))
        }
        Mode::OcrPreview => {
            let state = shown
                .ocr_preview
                .as_ref()
                .filter(|s| !s.text.trim().is_empty())?;
            Some((
                state.text.clone(),
                format!("Copied {} chars ({})", state.char_count, state.mode.label()),
            ))
        }
        _ => None,
    })();
    let Some((text, hud)) = pair else {
        return PaletteReply::Keep;
    };
    copy_and_close(shown, &text, hud, close_with_hud)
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
        shown.mode = Mode::EditClipboard {
            item: item.clone(),
            previous_query: shown.query.clone(),
            previous_selected: selected,
        };
        shown.action_menu_open = false;
        PaletteReply::Navigate(edit_clipboard_model(&item, &text))
    } else {
        shown.action_menu_open = false;
        rebuild_reply(
            ctx,
            shown,
            Some(toast(
                ToastKind::Info,
                "Only text clipboard entries can be edited",
            )),
        )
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
    let dark = ctx.map_or_else(tc_platform_win::apps_use_dark_theme, |c| {
        tools::settings_prefers_dark(&*c.settings)
    });
    if text.trim().is_empty() {
        tc_ui::show_hud("Cannot save empty text", dark);
        return PaletteReply::Keep;
    }
    let Some(ctx) = ctx else {
        return PaletteReply::Keep;
    };
    if !as_new {
        match ctx.features.update_clipboard_text(&item, text) {
            Ok(Some(updated)) => restore_clipboard_view(
                ctx,
                &mut lock_shown(shown_lock),
                previous_query,
                filter,
                Some(&updated.id),
                previous_selected,
                Some(toast(ToastKind::Success, "Updated clipboard entry")),
                false,
            ),
            Ok(None) => restore_clipboard_view(
                ctx,
                &mut lock_shown(shown_lock),
                previous_query,
                filter,
                None,
                previous_selected,
                Some(toast(ToastKind::Info, "Entry no longer exists")),
                false,
            ),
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
                if !ctx
                    .features
                    .search_clipboard_view("", active_filter)
                    .iter()
                    .any(|c| c.id == created.id)
                {
                    active_filter = ClipboardViewFilter::All;
                }
                let t = if copied {
                    toast(
                        ToastKind::Success,
                        "Saved as new copy & copied to clipboard",
                    )
                } else {
                    toast(
                        ToastKind::Info,
                        "Saved as new copy (failed to copy to clipboard)",
                    )
                };
                restore_clipboard_view(
                    ctx,
                    &mut lock_shown(shown_lock),
                    String::new(),
                    active_filter,
                    Some(&created.id),
                    0,
                    Some(t),
                    true,
                )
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
