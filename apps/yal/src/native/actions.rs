//! Built-in command dispatch (`handle_action`), contextual `Ctrl+K` action menu construction,
//! and action menu execution (`handle_action_menu_choice`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tc_clipboard::{ItemKind, PickerColorFormat};
use tc_platform::Clipboard;
use tc_ui::{ActionKey, ActionMenuModel, PaletteHandle, PaletteReply, ToastKind};

use crate::actions::{self, LauncherActionMeta};
use crate::hotkeys;
use crate::launcher::{parse_numeric_answer, LauncherState, CALCULATOR_SECTION, FILE_SECTION};
use crate::open::Runner;
use crate::screens::{
    calc_history_model, color_history_model, emoji_model, notes_model, ocr_preview_model,
    quicklinks_model, set_alias_model, snippets_model,
};
use crate::shell::{spawn_rates_refresh, RATES_FILE};
use crate::tools;

use super::activate::{
    enter_edit_clipboard, handle_activate, handle_copy_chord, handle_escape_or_back,
    handle_quaternary, handle_tertiary, paste_next_from_queue, restore_launcher_query,
    restore_settings_view,
};
use super::render_model::{
    build_clipboard_screen_model, build_root_search_rows, is_compact_window_mode,
    model_for_with_icons, rebuild_current_model, rebuild_reply,
};
use super::screens_nav::{
    build_files_model, enter_calc_history, enter_clipboard, enter_create_note,
    enter_create_quicklink, enter_create_snippet, enter_files_directory, enter_launcher,
    enter_quicklink_arg, enter_quicklinks, suggestions_with_favorites,
};
use super::settings::{collect_settings_rows, settings_model_for};
use super::state::{
    lock_or_recover, lock_shown, toast, update_with_toast, CapturedHotkeyEvent, Mode,
    NativeContext, RecordingTarget, Shown, APPLICATIONS, COMMAND_HOTKEY_CAPTURED,
    INLINE_SNIPPET_PREFIX, KEY_RECORD_CMD_HOTKEY_PREFIX, ROOT_QUICKLINK_PREFIX,
};

pub(super) fn start_hotkey_capture(
    ctx: &NativeContext,
    handle_slot: &Arc<Mutex<Option<PaletteHandle>>>,
    shown: &mut Shown,
    target: RecordingTarget,
) -> PaletteReply {
    let label = match &target {
        RecordingTarget::Launcher => "Launcher Hotkey".to_string(),
        RecordingTarget::Command { title, .. } => title.clone(),
    };
    let slot = Arc::clone(&shown.captured_hotkey);
    let h_slot = Arc::clone(handle_slot);
    let started = ctx.hotkeys.begin_capture(move |result| {
        *lock_or_recover(&slot) = Some(match result {
            Some(trigger) => CapturedHotkeyEvent::Trigger(trigger),
            None => CapturedHotkeyEvent::Cancelled,
        });
        if let Some(handle) = *lock_or_recover(&h_slot) {
            tc_ui::post_command(handle, COMMAND_HOTKEY_CAPTURED);
        }
    });
    if !started {
        return rebuild_reply(
            Some(ctx),
            shown,
            Some(toast(ToastKind::Error, "Global hotkey hook is not active")),
        );
    }
    shown.recording_hotkey = Some(target);
    rebuild_reply(
        Some(ctx),
        shown,
        Some(toast(
            ToastKind::Info,
            format!("Press shortcut for {label} (Esc to cancel)"),
        )),
    )
}

fn take_selected_file_or_launcher_target(
    shown_lock: &Arc<Mutex<Shown>>,
    selected: usize,
) -> Option<String> {
    let mut shown = lock_shown(shown_lock);
    let target = match shown.mode {
        Mode::Launcher => shown.rows.get(selected).map(|r| r.target.clone()),
        Mode::Files => shown.file_rows.get(selected).map(|r| r.target.clone()),
        _ => None,
    };
    if target.is_some() {
        shown.last_dismissed_at = Some(Instant::now());
    }
    target
}

pub(super) fn handle_action(
    action: ActionKey,
    selected: usize,
    shown_lock: &Arc<Mutex<Shown>>,
    launcher: &Arc<LauncherState>,
    ctx: Option<&NativeContext>,
    handle_slot: &Arc<Mutex<Option<PaletteHandle>>>,
    close_with_hud: &dyn Fn(String) -> PaletteReply,
) -> PaletteReply {
    if action == ActionKey::Back {
        return handle_escape_or_back(shown_lock, launcher, ctx, false, &|| PaletteReply::Keep);
    }

    let mut shown = lock_shown(shown_lock);
    if matches!(shown.mode, Mode::EditClipboard { .. }) {
        return PaletteReply::Keep;
    }
    shown.selected = selected;

    if action == ActionKey::CtrlE {
        return if shown.mode == Mode::Clipboard {
            enter_edit_clipboard(ctx, &mut shown, selected)
        } else {
            PaletteReply::Keep
        };
    }

    if action == ActionKey::Expand {
        if shown.mode == Mode::Launcher && !shown.compact_expanded {
            shown.compact_expanded = true;
            return PaletteReply::Update(model_for_with_icons(
                &shown.query,
                &shown.rows,
                shown.query.trim().is_empty(),
                0,
                ctx,
                &shown,
            ));
        }
        return PaletteReply::Keep;
    }

    if action == ActionKey::CtrlK {
        if shown.mode == Mode::Launcher
            && shown.query.trim().is_empty()
            && !shown.compact_expanded
            && is_compact_window_mode(ctx)
        {
            return PaletteReply::Keep;
        }
        if shown.action_menu_open {
            shown.action_menu_open = false;
            return rebuild_reply(ctx, &mut shown, None);
        }
        if let Some(menu) = build_action_menu_for_current(ctx, &shown, selected) {
            shown.action_menu_open = true;
            if let Some(mut model) = rebuild_current_model(ctx, &mut shown, None) {
                model.action_menu = Some(menu);
                return PaletteReply::Update(model);
            }
        }
        return PaletteReply::Keep;
    }

    if action == ActionKey::CtrlI {
        shown.show_detail = !shown.show_detail;
        shown.action_menu_open = false;
        let msg = if shown.show_detail {
            "Preview pane shown"
        } else {
            "Preview pane hidden"
        };
        return rebuild_reply(ctx, &mut shown, Some(toast(ToastKind::Info, msg)));
    }

    if action == ActionKey::ShiftTab {
        return match shown.mode.clone() {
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
            Mode::Files => {
                if let Some(dir) = shown.file_dir.clone() {
                    let next_dir = dir
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(Path::to_path_buf);
                    enter_files_directory(&mut shown, launcher, ctx, next_dir)
                } else {
                    PaletteReply::Keep
                }
            }
            _ => PaletteReply::Keep,
        };
    }

    if action == ActionKey::Tab {
        return match shown.mode.clone() {
            Mode::Launcher => {
                if let Some(row) = shown.rows.get(selected).cloned() {
                    if row.kind == CALCULATOR_SECTION {
                        if let Some(val) = parse_numeric_answer(&row.target) {
                            launcher.set_last_calc_answer(Some(val));
                        }
                        return restore_launcher_query(launcher, ctx, &mut shown, row.target);
                    }
                    if let (Some(ql_name), Some(ctx)) =
                        (row.id.strip_prefix(ROOT_QUICKLINK_PREFIX), ctx)
                    {
                        if let Some(link) = ctx
                            .features
                            .search_quicklinks("")
                            .into_iter()
                            .find(|l| l.name == ql_name && l.needs_query())
                        {
                            return enter_quicklink_arg(
                                link,
                                true,
                                shown.query.clone(),
                                &mut shown,
                            );
                        }
                    }
                }
                if shown.query.trim().is_empty() {
                    if let Some(ctx) = ctx {
                        return enter_clipboard(ctx, &mut shown);
                    }
                }
                PaletteReply::Keep
            }
            Mode::Files => {
                if let Some(row) = shown
                    .file_rows
                    .get(selected)
                    .filter(|r| r.is_dir == Some(true))
                {
                    let next_dir = Some(PathBuf::from(&row.target));
                    return enter_files_directory(&mut shown, launcher, ctx, next_dir);
                }
                PaletteReply::Keep
            }
            Mode::Quicklinks => {
                if let Some(link) = shown
                    .quicklinks
                    .get(selected)
                    .filter(|l| l.needs_query())
                    .cloned()
                {
                    return enter_quicklink_arg(link, false, shown.query.clone(), &mut shown);
                }
                PaletteReply::Keep
            }
            Mode::CalcHistory => {
                let copy_text = if let Some(live) = shown.calc_live.as_ref() {
                    if selected == 0 {
                        Some(live.target.clone())
                    } else {
                        shown
                            .calc_entries
                            .get(selected - 1)
                            .map(|e| e.copy_text.clone())
                    }
                } else {
                    shown
                        .calc_entries
                        .get(selected)
                        .map(|e| e.copy_text.clone())
                };
                if let Some(ans_text) = copy_text {
                    if let Some(val) = parse_numeric_answer(&ans_text) {
                        launcher.set_last_calc_answer(Some(val));
                    }
                    restore_launcher_query(launcher, ctx, &mut shown, ans_text)
                } else {
                    PaletteReply::Keep
                }
            }
            Mode::Clipboard => {
                let Some(ctx) = ctx else {
                    return PaletteReply::Keep;
                };
                shown.clipboard_filter = shown.clipboard_filter.next();
                let q = shown.query.clone();
                let items = ctx
                    .features
                    .search_clipboard_view(&q, shown.clipboard_filter);
                shown.clipboard_items = items.clone();
                shown.selected = 0;
                PaletteReply::Update(build_clipboard_screen_model(ctx, &mut shown, &q, &items, 0))
            }
            Mode::ColorHistory => {
                let Some(ctx) = ctx else {
                    return PaletteReply::Keep;
                };
                let next = tools::cycle_color_format(&*ctx.settings);
                let sel = selected.min(shown.color_entries.len().saturating_sub(1));
                shown.selected = sel;
                let model = color_history_model(
                    &shown.query,
                    &shown.color_entries,
                    sel,
                    shown.show_detail,
                    next,
                );
                update_with_toast(
                    model,
                    ToastKind::Info,
                    format!("Default format: {}", next.label()),
                )
            }
            Mode::OcrPreview => {
                let Some(state) = shown.ocr_preview.as_mut() else {
                    return PaletteReply::Keep;
                };
                state.toggle_mode();
                let mode_label = state.mode.label();
                let model = ocr_preview_model(state, selected);
                update_with_toast(
                    model,
                    ToastKind::Info,
                    format!("Switched to {mode_label} mode"),
                )
            }
            _ => PaletteReply::Keep,
        };
    }

    if action == ActionKey::CtrlH && shown.mode == Mode::Files {
        shown.show_hidden_files = !shown.show_hidden_files;
        shown.file_dir_cache = None;
        let msg = if shown.show_hidden_files {
            "Showing hidden files"
        } else {
            "Hiding dot files"
        };
        let model = build_files_model(&mut shown, launcher, ctx, 0);
        return update_with_toast(model, ToastKind::Info, msg);
    }

    if action == ActionKey::CtrlR {
        if let Some(ctx) = ctx {
            match shown.mode {
                Mode::Launcher | Mode::CalcHistory => {
                    spawn_rates_refresh(
                        Arc::clone(launcher),
                        ctx.features.data_dir.join(RATES_FILE),
                        true,
                    );
                    return rebuild_reply(
                        Some(ctx),
                        &mut shown,
                        Some(toast(ToastKind::Info, "Refreshing exchange rates…")),
                    );
                }
                Mode::Files => {
                    ctx.features
                        .trigger_file_index(Arc::clone(launcher), Some(Arc::clone(handle_slot)));
                    return rebuild_reply(
                        Some(ctx),
                        &mut shown,
                        Some(toast(ToastKind::Info, "Re-indexing files in background…")),
                    );
                }
                _ => {}
            }
        }
        return PaletteReply::Keep;
    }

    let Some(ctx) = ctx else {
        return PaletteReply::Keep;
    };

    match (&shown.mode, action) {
        (Mode::Launcher, ActionKey::CtrlP) => {
            if let Some(row) = shown
                .rows
                .get(selected)
                .filter(|r| r.kind == APPLICATIONS)
                .cloned()
            {
                let pinned = ctx.features.toggle_favorite(&row.id);
                let q = shown.query.clone();
                let is_suggestions = q.trim().is_empty();
                if is_suggestions {
                    shown.rows = suggestions_with_favorites(launcher, Some(ctx));
                }
                let sel = selected.min(shown.rows.len().saturating_sub(1));
                shown.selected = sel;
                let model =
                    model_for_with_icons(&q, &shown.rows, is_suggestions, sel, Some(ctx), &shown);
                let msg = if pinned {
                    format!("Pinned {}", row.name)
                } else {
                    format!("Unpinned {}", row.name)
                };
                return update_with_toast(model, ToastKind::Success, msg);
            }
            PaletteReply::Keep
        }
        (Mode::Launcher, ActionKey::CtrlDelete) => {
            if let Some(row) = shown.rows.get(selected).cloned() {
                if row.kind == FILE_SECTION {
                    shown.last_dismissed_at = Some(Instant::now());
                    drop(shown);
                    let _ = tc_platform_win::recycle(&row.target);
                    return close_with_hud("Moved to Recycle Bin".to_string());
                }
                let deleted_label = if let Some(sid) = row.id.strip_prefix(INLINE_SNIPPET_PREFIX) {
                    ctx.features.delete_snippet(sid);
                    ctx.hotkeys
                        .sync_snippet_keywords(&ctx.settings, Arc::clone(&ctx.features));
                    Some("Deleted Snippet")
                } else if let Some(ql_name) = row.id.strip_prefix(ROOT_QUICKLINK_PREFIX) {
                    ctx.features.delete_quicklink(ql_name);
                    Some("Deleted Quicklink")
                } else {
                    None
                };
                if let Some(msg) = deleted_label {
                    let q = shown.query.clone();
                    let rows = build_root_search_rows(launcher, Some(ctx), &q);
                    let sel = selected.min(rows.len().saturating_sub(1));
                    shown.rows = rows.clone();
                    shown.selected = sel;
                    let model = model_for_with_icons(&q, &rows, false, sel, Some(ctx), &shown);
                    return update_with_toast(model, ToastKind::Info, msg);
                }
            }
            PaletteReply::Keep
        }
        (Mode::Notes, ActionKey::CtrlDelete) => {
            if let Some(note) = shown.notes.get(selected).cloned() {
                ctx.features.delete_note(&note.path);
                let list = ctx.features.search_notes(&shown.query);
                let next_sel = selected.min(list.len().saturating_sub(1));
                shown.notes = list.clone();
                shown.selected = next_sel;
                let model = notes_model(&shown.query, &list, next_sel, shown.show_detail);
                return update_with_toast(model, ToastKind::Info, "Deleted Note");
            }
            PaletteReply::Keep
        }
        (Mode::Quicklinks, ActionKey::CtrlDelete) => {
            if let Some(link) = shown.quicklinks.get(selected).cloned() {
                ctx.features.delete_quicklink(&link.name);
                let list = ctx.features.search_quicklinks(&shown.query);
                let next_sel = selected.min(list.len().saturating_sub(1));
                shown.quicklinks = list.clone();
                shown.selected = next_sel;
                let model = quicklinks_model(&shown.query, &list, next_sel, shown.show_detail);
                return update_with_toast(model, ToastKind::Info, "Deleted Quicklink");
            }
            PaletteReply::Keep
        }
        (Mode::Settings, ActionKey::CtrlDelete) => {
            if let Some(setting) = shown.settings_rows.get(selected).cloned() {
                if let Some(entry_id) = setting.key.strip_prefix(KEY_RECORD_CMD_HOTKEY_PREFIX) {
                    let _ = hotkeys::set_command_hotkey(&*ctx.settings, entry_id, None);
                    ctx.hotkeys.reload_bindings(&ctx.settings);
                    let updated = collect_settings_rows(ctx, &shown.query);
                    let clamped = selected.min(updated.len().saturating_sub(1));
                    shown.settings_rows = updated.clone();
                    shown.selected = clamped;
                    let model = settings_model_for(&shown.query, &updated, clamped);
                    return update_with_toast(
                        model,
                        ToastKind::Info,
                        format!("Cleared hotkey for {}", setting.label),
                    );
                }
            }
            PaletteReply::Keep
        }
        (Mode::Clipboard, ActionKey::CtrlP) => {
            if let Some(item) = shown.clipboard_items.get(selected).cloned() {
                ctx.features.toggle_clipboard_pin(&item);
                let q = shown.query.clone();
                let items = ctx
                    .features
                    .search_clipboard_view(&q, shown.clipboard_filter);
                let next_sel = selected.min(items.len().saturating_sub(1));
                shown.clipboard_items = items.clone();
                shown.selected = next_sel;
                return PaletteReply::Update(build_clipboard_screen_model(
                    ctx, &mut shown, &q, &items, next_sel,
                ));
            }
            PaletteReply::Keep
        }
        (Mode::Clipboard, ActionKey::CtrlDelete) => {
            if let Some(item) = shown.clipboard_items.get(selected).cloned() {
                ctx.features.remove_clipboard_item(&item);
                lock_or_recover(&shown.clipboard_thumbs).remove(&item.id);
                let q = shown.query.clone();
                let items = ctx
                    .features
                    .search_clipboard_view(&q, shown.clipboard_filter);
                let next_sel = selected.min(items.len().saturating_sub(1));
                shown.clipboard_items = items.clone();
                shown.selected = next_sel;
                let model = build_clipboard_screen_model(ctx, &mut shown, &q, &items, next_sel);
                return update_with_toast(model, ToastKind::Info, "Deleted Entry");
            }
            PaletteReply::Keep
        }
        (Mode::Emoji, ActionKey::CtrlP) => {
            if let Some(cell) = shown.emoji_cells.get(selected).cloned() {
                ctx.features.toggle_emoji_pin(&cell.glyph);
                let cells = ctx.features.emoji_cells(&shown.query);
                let next_sel = selected.min(cells.len().saturating_sub(1));
                shown.emoji_cells = cells.clone();
                shown.selected = next_sel;
                return PaletteReply::Update(emoji_model(&shown.query, cells, next_sel));
            }
            PaletteReply::Keep
        }
        (Mode::Snippets, ActionKey::CtrlDelete) => {
            if let Some(rec) = shown.snippets.get(selected).cloned() {
                ctx.features.delete_snippet(&rec.id());
                ctx.hotkeys
                    .sync_snippet_keywords(&ctx.settings, Arc::clone(&ctx.features));
                let list = ctx.features.search_snippets(&shown.query);
                let next_sel = selected.min(list.len().saturating_sub(1));
                shown.snippets = list.clone();
                shown.selected = next_sel;
                let model = snippets_model(&shown.query, &list, next_sel, shown.show_detail, |r| {
                    ctx.features.expand_snippet(r)
                });
                return update_with_toast(model, ToastKind::Info, "Deleted Snippet");
            }
            PaletteReply::Keep
        }
        (Mode::Files, ActionKey::CtrlP) => {
            shown.file_filter = shown.file_filter.next();
            PaletteReply::Update(build_files_model(&mut shown, launcher, Some(ctx), 0))
        }
        (Mode::Files, ActionKey::CtrlDelete) => {
            if let Some(row) = shown.file_rows.get(selected).cloned() {
                shown.file_dir_cache = None;
                shown.last_dismissed_at = Some(Instant::now());
                drop(shown);
                let _ = tc_platform_win::recycle(&row.target);
                return close_with_hud("Moved to Recycle Bin".to_string());
            }
            PaletteReply::Keep
        }
        (Mode::CalcHistory, ActionKey::CtrlDelete) => {
            let entry_idx = if shown.calc_live.is_some() {
                if selected == 0 {
                    return PaletteReply::Keep;
                }
                selected - 1
            } else {
                selected
            };
            if let Some(entry) = shown.calc_entries.get(entry_idx).cloned() {
                ctx.features.remove_calc_entry(&entry);
                let entries = ctx.features.search_calc_history(&shown.query);
                let total = entries.len() + usize::from(shown.calc_live.is_some());
                let next_sel = selected.min(total.saturating_sub(1));
                shown.calc_entries = entries.clone();
                shown.selected = next_sel;
                return PaletteReply::Update(calc_history_model(
                    &shown.query,
                    shown.calc_live.as_ref(),
                    &entries,
                    next_sel,
                    shown.show_detail,
                ));
            }
            PaletteReply::Keep
        }
        (Mode::ColorHistory, ActionKey::CtrlP) => {
            if let Some(entry) = shown.color_entries.get(selected).cloned() {
                if let Some(pinned) = ctx.features.toggle_pin_color(&entry.hex) {
                    let entries = ctx.features.color_history_items(&shown.query);
                    let next_sel = entries
                        .iter()
                        .position(|e| e.hex.eq_ignore_ascii_case(&entry.hex))
                        .unwrap_or_else(|| selected.min(entries.len().saturating_sub(1)));
                    shown.color_entries = entries.clone();
                    shown.selected = next_sel;
                    let fmt = tools::configured_color_format(&*ctx.settings);
                    let model = color_history_model(
                        &shown.query,
                        &entries,
                        next_sel,
                        shown.show_detail,
                        fmt,
                    );
                    let msg = if pinned {
                        format!("Pinned {}", entry.hex)
                    } else {
                        format!("Unpinned {}", entry.hex)
                    };
                    return update_with_toast(model, ToastKind::Success, msg);
                }
            }
            PaletteReply::Keep
        }
        (Mode::ColorHistory, ActionKey::CtrlDelete) => {
            if let Some(entry) = shown.color_entries.get(selected).cloned() {
                if ctx.features.delete_color(&entry.hex) {
                    let entries = ctx.features.color_history_items(&shown.query);
                    let next_sel = selected.min(entries.len().saturating_sub(1));
                    shown.color_entries = entries.clone();
                    shown.selected = next_sel;
                    let fmt = tools::configured_color_format(&*ctx.settings);
                    let model = color_history_model(
                        &shown.query,
                        &entries,
                        next_sel,
                        shown.show_detail,
                        fmt,
                    );
                    return update_with_toast(
                        model,
                        ToastKind::Info,
                        format!("Deleted {}", entry.hex),
                    );
                }
            }
            PaletteReply::Keep
        }
        _ => PaletteReply::Keep,
    }
}

pub(super) fn build_action_menu_for_current(
    ctx: Option<&NativeContext>,
    shown: &Shown,
    selected: usize,
) -> Option<ActionMenuModel> {
    match &shown.mode {
        Mode::Launcher => {
            let row = shown.rows.get(selected)?;
            let is_favorite =
                row.kind == APPLICATIONS && ctx.is_some_and(|c| c.features.is_favorite(&row.id));
            let quicklink_needs_args =
                row.id
                    .strip_prefix(ROOT_QUICKLINK_PREFIX)
                    .is_some_and(|name| {
                        ctx.is_some_and(|c| {
                            c.features
                                .search_quicklinks("")
                                .into_iter()
                                .any(|l| l.name == name && l.needs_query())
                        })
                    });
            let has_hotkey =
                ctx.is_some_and(|c| hotkeys::get_command_hotkey(&*c.settings, &row.id).is_some());
            let has_alias =
                ctx.is_some_and(|c| hotkeys::get_alias(&*c.settings, &row.id).is_some());
            Some(actions::for_launcher_row(
                row,
                &shown.query,
                LauncherActionMeta {
                    is_favorite,
                    quicklink_needs_args,
                    has_hotkey,
                    has_alias,
                },
            ))
        }
        Mode::Files => shown.file_rows.get(selected).map(actions::for_file_row),
        Mode::Clipboard => {
            let queue_len = ctx.map_or(0, |c| c.features.paste_queue_len());
            shown
                .clipboard_items
                .get(selected)
                .map(|item| actions::for_clipboard_item(item, queue_len))
        }
        Mode::Snippets => shown.snippets.get(selected).map(|rec| {
            let entry_id = format!("{INLINE_SNIPPET_PREFIX}{}", rec.id());
            let has_hotkey =
                ctx.is_some_and(|c| hotkeys::get_command_hotkey(&*c.settings, &entry_id).is_some());
            let has_alias =
                ctx.is_some_and(|c| hotkeys::get_alias(&*c.settings, &entry_id).is_some());
            actions::for_snippet(rec, true, has_hotkey, has_alias)
        }),
        Mode::Quicklinks => shown
            .quicklinks
            .get(selected)
            .map(|link| actions::for_quicklink(link, true)),
        Mode::Notes => shown.notes.get(selected).map(actions::for_note),
        Mode::CalcHistory => {
            let idx = if shown.calc_live.is_some() {
                if selected == 0 {
                    return shown.calc_live.as_ref().map(|r| {
                        actions::for_launcher_row(r, &shown.query, LauncherActionMeta::default())
                    });
                }
                selected - 1
            } else {
                selected
            };
            shown.calc_entries.get(idx).map(actions::for_calc_history)
        }
        Mode::SwitchWindows => shown
            .windows
            .get(selected)
            .map(|w| actions::for_window(&w.title)),
        Mode::Emoji => shown
            .emoji_cells
            .get(selected)
            .map(|c| actions::for_emoji(&c.glyph, &c.name, c.pinned)),
        Mode::ColorHistory => {
            let fmt = ctx.map_or(PickerColorFormat::Hex, |c| {
                tools::configured_color_format(&*c.settings)
            });
            Some(actions::for_color_history(
                shown.color_entries.get(selected),
                fmt,
            ))
        }
        Mode::OcrPreview => shown.ocr_preview.as_ref().map(actions::for_ocr_preview),
        _ => None,
    }
}

pub(super) fn shortcut_target_for_current(
    shown: &Shown,
    selected: usize,
) -> Option<(String, String)> {
    match &shown.mode {
        Mode::Launcher => shown
            .rows
            .get(selected)
            .map(|r| (r.id.clone(), r.name.clone())),
        Mode::Snippets => shown.snippets.get(selected).map(|rec| {
            (
                format!("{INLINE_SNIPPET_PREFIX}{}", rec.id()),
                rec.snippet.name.clone(),
            )
        }),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_action_menu_choice(
    action_id: &str,
    shown_lock: &Arc<Mutex<Shown>>,
    launcher: &Arc<LauncherState>,
    runner: &Arc<Runner>,
    ctx_arc: Option<&Arc<NativeContext>>,
    handle_slot: &Arc<Mutex<Option<PaletteHandle>>>,
    close_reply: &dyn Fn() -> PaletteReply,
    close_with_hud: &dyn Fn(String) -> PaletteReply,
) -> PaletteReply {
    let ctx = ctx_arc.map(Arc::as_ref);
    let (mode, selected, query) = {
        let mut shown = lock_shown(shown_lock);
        shown.action_menu_open = false;
        (shown.mode.clone(), shown.selected, shown.query.clone())
    };
    if matches!(mode, Mode::EditClipboard { .. }) {
        return PaletteReply::Keep;
    }

    let activate = |idx: usize, sec: bool| {
        handle_activate(
            idx,
            sec,
            shown_lock,
            launcher,
            runner,
            ctx_arc,
            handle_slot,
            close_reply,
            close_with_hud,
        )
    };
    let do_action = |key: ActionKey| {
        handle_action(
            key,
            selected,
            shown_lock,
            launcher,
            ctx,
            handle_slot,
            close_with_hud,
        )
    };

    match action_id {
        actions::id::TOGGLE_DETAIL => do_action(ActionKey::CtrlI),
        actions::id::OPEN
        | actions::id::RUN_PRIMARY
        | actions::id::WS_OPEN
        | actions::id::CALC_COPY_ANSWER
        | actions::id::CLIP_PASTE
        | actions::id::SNIPPET_PASTE
        | actions::id::EMOJI_PASTE
        | actions::id::QL_OPEN
        | actions::id::NOTE_COPY
        | actions::id::CALCHIST_COPY
        | actions::id::COLOR_COPY_DEFAULT => activate(selected, false),
        actions::id::CLIP_COPY
        | actions::id::SNIPPET_COPY
        | actions::id::EMOJI_COPY
        | actions::id::NOTE_OPEN_FILE
        | actions::id::CALCHIST_PASTE => activate(selected, true),
        actions::id::RUN_ADMIN => handle_tertiary(selected, shown_lock, close_with_hud),
        actions::id::REVEAL | actions::id::NOTE_REVEAL => {
            handle_quaternary(selected, shown_lock, close_with_hud)
        }
        actions::id::OPEN_TERMINAL => {
            if let Some(path) = take_selected_file_or_launcher_target(shown_lock, selected) {
                let _ = tc_platform_win::open_in_terminal(&path);
                close_with_hud("Opened in Terminal".to_string())
            } else {
                PaletteReply::Keep
            }
        }
        actions::id::COPY_PATH
        | actions::id::WS_COPY_URI
        | actions::id::QL_COPY_URL
        | actions::id::SNIPPET_COPY_RAW
        | actions::id::CLIP_COPY_PLAIN
        | actions::id::COPY_TEXT
        | actions::id::EMOJI_COPY_NAME
        | actions::id::CALCHIST_COPY_EXPR => {
            handle_copy_chord(selected, shown_lock, launcher, ctx, close_with_hud)
        }
        actions::id::COPY_FILE => {
            if let Some(path) = take_selected_file_or_launcher_target(shown_lock, selected) {
                let _ = tc_platform_win::clipboard().write_files(&[path]);
                close_with_hud("Copied File".to_string())
            } else {
                PaletteReply::Keep
            }
        }
        actions::id::PROPERTIES => {
            if let Some(path) = take_selected_file_or_launcher_target(shown_lock, selected) {
                let _ = tc_platform_win::show_properties(&path);
                close_with_hud("Opened Properties".to_string())
            } else {
                PaletteReply::Keep
            }
        }
        actions::id::TOGGLE_PIN
        | actions::id::CLIP_TOGGLE_PIN
        | actions::id::EMOJI_TOGGLE_PIN
        | actions::id::COLOR_TOGGLE_PIN => do_action(ActionKey::CtrlP),
        actions::id::RECYCLE
        | actions::id::CLIP_DELETE
        | actions::id::SNIPPET_DELETE
        | actions::id::QL_DELETE
        | actions::id::NOTE_DELETE
        | actions::id::CALCHIST_DELETE
        | actions::id::COLOR_DELETE => do_action(ActionKey::CtrlDelete),
        actions::id::CALC_COPY_EXPR => {
            if mode == Mode::CalcHistory {
                handle_copy_chord(selected, shown_lock, launcher, ctx, close_with_hud)
            } else {
                activate(selected, true)
            }
        }
        actions::id::CALC_SWAP_UNITS => {
            if let Some(swapped) = tc_calc::swap_units_query(&query) {
                let mut shown = lock_shown(shown_lock);
                if mode == Mode::CalcHistory {
                    if let Some(ctx) = ctx {
                        shown.query = swapped.clone();
                        shown.selected = 0;
                        let live = launcher.evaluate_calc(&swapped);
                        let entries = ctx.features.search_calc_history(&swapped);
                        shown.calc_live = live.clone();
                        shown.calc_entries = entries.clone();
                        let model = calc_history_model(
                            &swapped,
                            live.as_ref(),
                            &entries,
                            0,
                            shown.show_detail,
                        );
                        return PaletteReply::UpdateWithEdit(swapped, model);
                    }
                }
                return restore_launcher_query(launcher, ctx, &mut shown, swapped);
            }
            PaletteReply::Keep
        }
        actions::id::CALC_PUT_IN_SEARCH
        | actions::id::CALCHIST_USE_IN_LAUNCHER
        | actions::id::QL_FILL_ARGS
        | actions::id::OCR_TOGGLE_MODE => do_action(ActionKey::Tab),
        actions::id::CALC_OPEN_HISTORY => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            enter_calc_history(ctx, launcher, &mut lock_shown(shown_lock))
        }
        actions::id::CALC_REFRESH_FX => do_action(ActionKey::CtrlR),
        actions::id::CLIP_EDIT => {
            let mut shown = lock_shown(shown_lock);
            if shown.mode == Mode::Clipboard {
                enter_edit_clipboard(ctx, &mut shown, selected)
            } else {
                PaletteReply::Keep
            }
        }
        actions::id::SET_HOTKEY => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let mut shown = lock_shown(shown_lock);
            shown.selected = selected;
            let Some((entry_id, title)) = shortcut_target_for_current(&shown, selected) else {
                return PaletteReply::Keep;
            };
            start_hotkey_capture(
                ctx,
                handle_slot,
                &mut shown,
                RecordingTarget::Command { entry_id, title },
            )
        }
        actions::id::CLEAR_HOTKEY => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let mut shown = lock_shown(shown_lock);
            let Some((entry_id, title)) = shortcut_target_for_current(&shown, selected) else {
                return PaletteReply::Keep;
            };
            let _ = hotkeys::set_command_hotkey(&*ctx.settings, &entry_id, None);
            ctx.hotkeys.reload_bindings(&ctx.settings);
            rebuild_reply(
                Some(ctx),
                &mut shown,
                Some(toast(
                    ToastKind::Info,
                    format!("Cleared hotkey for {title}"),
                )),
            )
        }
        actions::id::SET_ALIAS => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let mut shown = lock_shown(shown_lock);
            let Some((entry_id, title)) = shortcut_target_for_current(&shown, selected) else {
                return PaletteReply::Keep;
            };
            let current_alias = hotkeys::get_alias(&*ctx.settings, &entry_id);
            let initial_edit = current_alias.clone().unwrap_or_default();
            let previous_query = shown.query.clone();
            shown.reset_mode(Mode::SetAlias {
                entry_id,
                title: title.clone(),
                current_alias: current_alias.clone(),
                previous_query,
            });
            shown.query = initial_edit.clone();
            PaletteReply::UpdateWithEdit(
                initial_edit.clone(),
                set_alias_model(&title, current_alias.as_deref(), &initial_edit),
            )
        }
        actions::id::CLEAR_ALIAS => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let mut shown = lock_shown(shown_lock);
            let Some((entry_id, title)) = shortcut_target_for_current(&shown, selected) else {
                return PaletteReply::Keep;
            };
            let _ = hotkeys::set_alias(&*ctx.settings, &entry_id, None);
            rebuild_reply(
                Some(ctx),
                &mut shown,
                Some(toast(ToastKind::Info, format!("Cleared alias for {title}"))),
            )
        }
        actions::id::CLIP_CYCLE_FILTER => do_action(ActionKey::Tab),
        actions::id::CLIP_QUEUE_ADD => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let mut shown = lock_shown(shown_lock);
            let Some(item) = shown.clipboard_items.get(selected).cloned() else {
                return PaletteReply::Keep;
            };
            let len = ctx.features.paste_queue_add(item);
            let q = shown.query.clone();
            let items = shown.clipboard_items.clone();
            let model = build_clipboard_screen_model(ctx, &mut shown, &q, &items, selected);
            update_with_toast(
                model,
                ToastKind::Success,
                format!("Added to Paste Queue ({len} queued)"),
            )
        }
        actions::id::CLIP_QUEUE_PASTE_NEXT => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            lock_shown(shown_lock).last_dismissed_at = Some(Instant::now());
            paste_next_from_queue(ctx, close_with_hud)
        }
        actions::id::CLIP_QUEUE_CLEAR => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let cleared = ctx.features.paste_queue_clear();
            let mut shown = lock_shown(shown_lock);
            let q = shown.query.clone();
            let items = shown.clipboard_items.clone();
            let model = build_clipboard_screen_model(ctx, &mut shown, &q, &items, selected);
            update_with_toast(
                model,
                ToastKind::Info,
                format!("Cleared Paste Queue ({cleared} items)"),
            )
        }
        actions::id::CLIP_CLEAR_UNPINNED => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let removed = ctx.features.clear_unpinned_clipboard();
            let mut shown = lock_shown(shown_lock);
            lock_or_recover(&shown.clipboard_thumbs).clear();
            let q = shown.query.clone();
            let items = ctx
                .features
                .search_clipboard_view(&q, shown.clipboard_filter);
            shown.clipboard_items = items.clone();
            shown.selected = 0;
            let model = build_clipboard_screen_model(ctx, &mut shown, &q, &items, 0);
            update_with_toast(
                model,
                ToastKind::Info,
                format!("Cleared {removed} unpinned clips"),
            )
        }
        actions::id::SNIPPET_CREATE => enter_create_snippet(&mut lock_shown(shown_lock)),
        actions::id::QL_CREATE => enter_create_quicklink(&mut lock_shown(shown_lock)),
        actions::id::NOTE_CREATE => enter_create_note(&mut lock_shown(shown_lock)),
        actions::id::CLIP_OCR | actions::id::CLIP_TRANSLATE_IMAGE => {
            let is_translate = action_id == actions::id::CLIP_TRANSLATE_IMAGE;
            let Some(ctx_shared) = ctx_arc else {
                return PaletteReply::Keep;
            };
            let item = {
                let shown = lock_shown(shown_lock);
                (shown.mode == Mode::Clipboard)
                    .then(|| shown.clipboard_items.get(selected).cloned())
                    .flatten()
            };
            let png_bytes = item
                .filter(|item| item.kind == ItemKind::Image)
                .and_then(|item| {
                    item.image_path
                        .as_deref()
                        .and_then(|path| std::fs::read(path).ok())
                        .or_else(|| {
                            ctx_shared
                                .features
                                .load_clipboard_image_rgba(&item)
                                .and_then(|(w, h, rgba)| tc_clipboard::encode_png_rgba(w, h, &rgba))
                        })
                });
            if let Some(png_bytes) = png_bytes {
                lock_shown(shown_lock).dismiss();
                if is_translate {
                    tools::run_clipboard_image_translate(
                        png_bytes,
                        Arc::clone(&ctx_shared.settings),
                    );
                } else {
                    tools::run_clipboard_image_ocr(png_bytes, Arc::clone(&ctx_shared.settings));
                }
                close_reply()
            } else {
                let mut shown = lock_shown(shown_lock);
                let msg = if is_translate {
                    "Clipboard image unavailable for translation"
                } else {
                    "Clipboard image unavailable for OCR"
                };
                rebuild_reply(ctx, &mut shown, Some(toast(ToastKind::Error, msg)))
            }
        }
        actions::id::COLOR_COPY_HEX
        | actions::id::COLOR_COPY_RGB
        | actions::id::COLOR_COPY_HSL
        | actions::id::COLOR_COPY_OKLCH => {
            let fmt = match action_id {
                actions::id::COLOR_COPY_HEX => PickerColorFormat::Hex,
                actions::id::COLOR_COPY_RGB => PickerColorFormat::Rgb,
                actions::id::COLOR_COPY_HSL => PickerColorFormat::Hsl,
                _ => PickerColorFormat::Oklch,
            };
            let entry = {
                let mut shown = lock_shown(shown_lock);
                let entry = shown.color_entries.get(selected).cloned();
                if entry.is_some() {
                    shown.last_dismissed_at = Some(Instant::now());
                }
                entry
            };
            let Some(entry) = entry else {
                return PaletteReply::Keep;
            };
            let formatted = fmt.format(tc_clipboard::color_from_rgb(entry.r, entry.g, entry.b));
            let _ = tc_platform_win::clipboard().write_text(&formatted);
            close_with_hud(format!("Copied {formatted}"))
        }
        actions::id::COLOR_PICK_NEW => {
            let Some(ctx_shared) = ctx_arc else {
                return PaletteReply::Keep;
            };
            lock_shown(shown_lock).dismiss();
            if let Some(handle) = *lock_or_recover(handle_slot) {
                tools::launch_color_picker(
                    handle,
                    Arc::clone(&ctx_shared.features),
                    Arc::clone(&ctx_shared.settings),
                    Arc::clone(&ctx_shared.tools),
                    110,
                );
            }
            close_reply()
        }
        actions::id::COLOR_CLEAR_UNPINNED => {
            let Some(ctx) = ctx else {
                return PaletteReply::Keep;
            };
            let removed = ctx.features.clear_unpinned_colors();
            let mut shown = lock_shown(shown_lock);
            let entries = ctx.features.color_history_items(&shown.query);
            shown.color_entries = entries.clone();
            shown.selected = 0;
            let fmt = tools::configured_color_format(&*ctx.settings);
            let model = color_history_model(&shown.query, &entries, 0, shown.show_detail, fmt);
            update_with_toast(
                model,
                ToastKind::Info,
                format!("Cleared {removed} unpinned colors"),
            )
        }
        actions::id::OCR_COPY => activate(0, false),
        actions::id::OCR_CAPTURE_AGAIN => activate(2, false),
        _ => rebuild_reply(ctx, &mut lock_shown(shown_lock), None),
    }
}
