//! Screen model builders (`rebuild_current_model`, root search rows, clipboard preview,
//! calculator cards, icons, and row formatting).

use std::collections::{HashMap, HashSet};
use std::sync::{mpsc, Arc, Mutex, OnceLock};

use tc_clipboard::{ClipboardItem, ItemKind};
use tc_core::CommandId;
use tc_platform_win::HotkeyTrigger;
use tc_snippets::StoredSnippet;
use tc_ui::{Color, Icon, IconBitmap, Model, PaletteReply, Row, ToastModel};

use crate::features::{ClipboardViewFilter, Quicklink};
use crate::hotkeys;
use crate::launcher::{
    LauncherState, ResultRow, CALCULATOR_SECTION, COMMAND_SECTION, CUSTOM_COMMAND_SECTION,
    FILE_SECTION, SYSTEM_ACTION_SECTION, WINDOW_COMMAND_SECTION,
};
use crate::screens::{
    calc_history_detail, calc_history_model, calc_live_detail, clipboard_detail_with_image,
    clipboard_model, collapse_preview_line, color_history_detail, color_history_model,
    create_note_model, create_quicklink_model, create_snippet_model, edit_setting_value_model,
    emoji_model, fallback_search_rows, file_detail, files_model, note_detail, notes_model,
    ocr_preview_model, parse_clipboard_file_paths, quicklink_arg_model, quicklink_detail,
    quicklinks_model, run_shell_model, set_alias_model, shorten_home_path, shows_create_note_row,
    shows_create_quicklink_row, shows_create_snippet_row, snippet_detail, snippets_model,
    windows_model, FALLBACK_CMD_PREFIX, FALLBACK_URL_PREFIX,
};
use crate::tools;
use crate::win_settings::{self, WIN_SETTING_SECTION};

use super::settings::settings_model_for;
use super::state::{
    lock_or_recover, lookup_clipboard_thumb_in, lookup_or_queue_icon_in, ClipboardThumbMap,
    IconCache, Mode, NativeContext, Shown, APPLICATIONS, INLINE_SNIPPET_PREFIX, QUICKLINK_SECTION,
    RECORDING_HOTKEY_BADGE, ROOT_QUICKLINK_PREFIX, SNIPPET_SECTION,
};

#[cfg(test)]
thread_local! {
    static BUILD_ROOT_SEARCH_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn reset_build_root_search_calls() {
    BUILD_ROOT_SEARCH_CALLS.with(|c| c.set(0));
}

#[cfg(test)]
pub(super) fn build_root_search_calls() -> usize {
    BUILD_ROOT_SEARCH_CALLS.with(std::cell::Cell::get)
}

pub(super) fn apply_recording_overlay(model: &mut Model, shown: &Shown) {
    if shown.recording_hotkey.is_some() {
        model.header_badge = Some(RECORDING_HOTKEY_BADGE.to_string());
        if let Some(row) = model.rows.get_mut(model.selected) {
            row.recording = true;
            row.shortcut = RECORDING_HOTKEY_BADGE.to_string();
            row.detail = "Press any key combination now · Esc to cancel".to_string();
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_clipboard_screen_model_fields(
    ctx: &NativeContext,
    filter: ClipboardViewFilter,
    show_detail: bool,
    thumbs: &mut ClipboardThumbMap,
    icons: &Mutex<IconCache>,
    icon_tx: Option<&mpsc::Sender<String>>,
    query: &str,
    items: &[ClipboardItem],
    selected: usize,
) -> Model {
    let queue_len = ctx.features.paste_queue_len();
    let features = &ctx.features;
    let mut preloaded_icons: HashMap<String, Arc<IconBitmap>> = HashMap::new();
    for item in items.iter().take(32) {
        match item.kind {
            ItemKind::File => {
                if let Some(first) = parse_clipboard_file_paths(item).into_iter().next() {
                    if let Some(bmp) = lookup_or_queue_icon_in(icons, icon_tx, &first) {
                        preloaded_icons.insert(first, bmp);
                    }
                }
            }
            ItemKind::Text => {
                if let Some(src) = item.source_bundle_id.as_deref() {
                    if src.contains('\\') || src.to_ascii_lowercase().ends_with(".exe") {
                        if let Some(bmp) = lookup_or_queue_icon_in(icons, icon_tx, src) {
                            preloaded_icons.insert(src.to_string(), bmp);
                        }
                    }
                }
            }
            ItemKind::Image => {}
        }
    }
    let mut model = clipboard_model(
        query,
        items,
        filter,
        queue_len,
        selected,
        show_detail,
        |item, load| lookup_clipboard_thumb_in(thumbs, features, item, load),
        |target| preloaded_icons.get(target).cloned(),
    );
    let primary = if tc_platform_win::has_paste_target() {
        "Paste"
    } else {
        "Copy"
    };
    model.primary_action = Some(primary.to_string());
    if let Some(first_hint) = model.footer_hints.first_mut() {
        first_hint.1 = primary.to_string();
    }
    model
}

pub(super) fn build_clipboard_screen_model(
    ctx: &NativeContext,
    shown: &mut Shown,
    query: &str,
    items: &[ClipboardItem],
    selected: usize,
) -> Model {
    build_clipboard_screen_model_fields(
        ctx,
        shown.clipboard_filter,
        shown.show_detail,
        &mut shown.clipboard_thumbs,
        &shown.icons,
        shown.icon_tx.as_ref(),
        query,
        items,
        selected,
    )
}

pub(super) fn supports_selection_detail_fast_path(mode: &Mode) -> bool {
    matches!(
        mode,
        Mode::Launcher
            | Mode::Files
            | Mode::Clipboard
            | Mode::Snippets
            | Mode::Notes
            | Mode::Quicklinks
            | Mode::CalcHistory
            | Mode::ColorHistory
    )
}

pub(super) fn patch_launcher_row_icons(
    model: &mut Model,
    rows: &[ResultRow],
    icons: &Mutex<IconCache>,
) -> bool {
    let cache = lock_or_recover(icons);
    let mut patched = false;
    for (row_ui, result) in model.rows.iter_mut().zip(rows.iter()).take(30) {
        if row_ui.bitmap.is_some() || !matches!(result.kind.as_str(), APPLICATIONS | FILE_SECTION) {
            continue;
        }
        if let Some(Some(bitmap)) = cache.entries.get(&result.target) {
            row_ui.icon_key = Some(result.target.clone());
            row_ui.bitmap = Some(Arc::clone(bitmap));
            patched = true;
        }
    }
    patched
}

pub(super) fn update_model_for_selection(
    model: &mut Model,
    ctx: Option<&NativeContext>,
    shown: &mut Shown,
) -> bool {
    if shown.recording_hotkey.is_some() || shown.action_menu_open {
        return false;
    }
    let show_detail = shown.show_detail;
    let expected_rows = match &shown.mode {
        Mode::Launcher => shown.rows.len(),
        Mode::Clipboard => shown.clipboard_items.len(),
        Mode::Files => shown.file_rows.len(),
        Mode::Snippets => {
            shown.snippets.len() + usize::from(shows_create_snippet_row(&shown.query))
        }
        Mode::Notes => shown.notes.len() + usize::from(shows_create_note_row(&shown.query)),
        Mode::Quicklinks => {
            shown.quicklinks.len() + usize::from(shows_create_quicklink_row(&shown.query))
        }
        Mode::CalcHistory => shown.calc_entries.len() + usize::from(shown.calc_live.is_some()),
        Mode::ColorHistory => {
            if shown.color_entries.is_empty() {
                usize::from(shown.query.trim().is_empty())
            } else {
                shown.color_entries.len()
            }
        }
        _ => return false,
    };
    if model.rows.len() != expected_rows {
        return false;
    }
    let clamped = shown.selected.min(model.rows.len().saturating_sub(1));
    model.selected = clamped;
    model.hovered = None;
    model.scroll_offset = 0.0;
    model.toast = None;
    model.action_menu = None;

    let set_primary = |m: &mut Model, p: &str| {
        m.primary_action = Some(p.to_string());
        if let Some(first_hint) = m.footer_hints.first_mut() {
            first_hint.1 = p.to_string();
        }
    };

    match &shown.mode {
        Mode::Launcher => {
            let primary = primary_action_for_row(shown.rows.get(clamped));
            set_primary(model, primary);
            true
        }
        Mode::Clipboard => {
            let Some(ctx) = ctx else {
                return false;
            };
            let mut selected_image_info = None;
            if let Some(item) = shown.clipboard_items.get(clamped) {
                if item.kind == ItemKind::Image {
                    if let Some((w, h, detail_bmp, row_thumb)) = lookup_clipboard_thumb_in(
                        &mut shown.clipboard_thumbs,
                        &ctx.features,
                        item,
                        true,
                    ) {
                        selected_image_info = Some((w, h, detail_bmp));
                        if let Some(row) = model.rows.get_mut(clamped) {
                            if row.bitmap.is_none() {
                                row.name = format!("Image · {w}×{h}");
                                row.icon_key = Some(format!("clip-row:{}", item.id));
                                row.bitmap = Some(row_thumb);
                            }
                        }
                    }
                }
                model.detail =
                    show_detail.then(|| clipboard_detail_with_image(item, selected_image_info));
            } else {
                model.detail = None;
            }
            true
        }
        Mode::Files => {
            model.detail = show_detail
                .then(|| shown.file_rows.get(clamped))
                .flatten()
                .map(file_detail);
            if shown.file_dir.is_none() {
                let selected_is_dir =
                    shown.file_rows.get(clamped).and_then(|r| r.is_dir) == Some(true);
                let mut hints = vec![("↵".to_string(), "Open".to_string())];
                if selected_is_dir {
                    hints.push(("Tab".to_string(), "Browse Folder".to_string()));
                }
                hints.push(("Ctrl+K".to_string(), "Actions".to_string()));
                hints.push(("Ctrl+I".to_string(), "Preview".to_string()));
                model.footer_hints = hints;
            }
            true
        }
        Mode::Snippets => {
            let Some(ctx) = ctx else {
                return false;
            };
            model.detail = show_detail
                .then(|| shown.snippets.get(clamped))
                .flatten()
                .map(|rec| snippet_detail(rec, &ctx.features.expand_snippet(rec)));
            set_primary(
                model,
                if clamped < shown.snippets.len() {
                    "Paste"
                } else {
                    "Create"
                },
            );
            true
        }
        Mode::Notes => {
            model.detail = show_detail
                .then(|| shown.notes.get(clamped))
                .flatten()
                .map(note_detail);
            set_primary(
                model,
                if clamped < shown.notes.len() {
                    "Copy"
                } else {
                    "Create"
                },
            );
            true
        }
        Mode::Quicklinks => {
            model.detail = show_detail
                .then(|| shown.quicklinks.get(clamped))
                .flatten()
                .map(quicklink_detail);
            set_primary(
                model,
                if clamped < shown.quicklinks.len() {
                    "Open"
                } else {
                    "Create"
                },
            );
            true
        }
        Mode::CalcHistory => {
            model.detail = if show_detail {
                if let Some(calc) = shown.calc_live.as_ref() {
                    if clamped == 0 {
                        Some(calc_live_detail(calc))
                    } else {
                        shown.calc_entries.get(clamped - 1).map(calc_history_detail)
                    }
                } else {
                    shown.calc_entries.get(clamped).map(calc_history_detail)
                }
            } else {
                None
            };
            true
        }
        Mode::ColorHistory => {
            let Some(ctx) = ctx else {
                return false;
            };
            let fmt = tools::configured_color_format(&*ctx.settings);
            model.detail = show_detail
                .then(|| shown.color_entries.get(clamped))
                .flatten()
                .map(|entry| color_history_detail(entry, fmt));
            true
        }
        _ => false,
    }
}

pub(super) fn rebuild_current_model(
    ctx: Option<&NativeContext>,
    shown: &mut Shown,
    toast: Option<ToastModel>,
) -> Option<Model> {
    let sel = shown.selected;
    let show_detail = shown.show_detail;
    let mut model = match &shown.mode {
        Mode::Launcher => model_for_with_icons(
            &shown.query,
            &shown.rows,
            shown.query.trim().is_empty(),
            sel,
            ctx,
            shown,
        ),
        Mode::Clipboard => build_clipboard_screen_model_fields(
            ctx?,
            shown.clipboard_filter,
            show_detail,
            &mut shown.clipboard_thumbs,
            &shown.icons,
            shown.icon_tx.as_ref(),
            &shown.query,
            &shown.clipboard_items,
            sel,
        ),
        Mode::EditClipboard { .. } | Mode::Status => return None,
        Mode::Emoji => emoji_model(&shown.query, shown.emoji_cells.clone(), sel),
        Mode::Snippets => {
            let ctx = ctx?;
            snippets_model(&shown.query, &shown.snippets, sel, show_detail, |rec| {
                ctx.features.expand_snippet(rec)
            })
        }
        Mode::CreateSnippet(draft) => create_snippet_model(draft, &shown.query),
        Mode::Notes => notes_model(&shown.query, &shown.notes, sel, show_detail),
        Mode::CreateNote(draft) => create_note_model(draft, &shown.query),
        Mode::Quicklinks => quicklinks_model(&shown.query, &shown.quicklinks, sel, show_detail),
        Mode::QuicklinkArg { link, .. } => quicklink_arg_model(link, &shown.query),
        Mode::SetAlias {
            title,
            current_alias,
            ..
        } => set_alias_model(title, current_alias.as_deref(), &shown.query),
        Mode::EditSettingValue {
            title,
            hint,
            masked,
            has_existing,
            ..
        } => edit_setting_value_model(title, hint, *masked, *has_existing, &shown.query),
        Mode::CreateQuicklink(draft) => create_quicklink_model(draft, &shown.query),
        Mode::RunShell => run_shell_model(&shown.query, shown.last_shell_output.as_deref()),
        Mode::Files => files_model(
            &shown.query,
            &shown.file_rows,
            shown.file_filter,
            shown.file_dir.as_deref(),
            ctx.is_some_and(|c| c.features.is_file_indexing()),
            sel,
            show_detail,
            |target| shown.lookup_or_queue_icon(target),
        ),
        Mode::SwitchWindows => windows_model(&shown.query, &shown.windows, sel),
        Mode::CalcHistory => calc_history_model(
            &shown.query,
            shown.calc_live.as_ref(),
            &shown.calc_entries,
            sel,
            show_detail,
        ),
        Mode::ColorHistory => {
            let fmt = tools::configured_color_format(&*ctx?.settings);
            color_history_model(&shown.query, &shown.color_entries, sel, show_detail, fmt)
        }
        Mode::OcrPreview => ocr_preview_model(shown.ocr_preview.as_ref()?, sel),
        Mode::Settings => settings_model_for(&shown.query, &shown.settings_rows, sel),
    };
    apply_recording_overlay(&mut model, shown);
    if toast.is_some() {
        model.toast = toast;
    }
    Some(model)
}

pub(super) fn rebuild_reply(
    ctx: Option<&NativeContext>,
    shown: &mut Shown,
    toast: Option<ToastModel>,
) -> PaletteReply {
    rebuild_current_model(ctx, shown, toast).map_or(PaletteReply::Keep, PaletteReply::Update)
}

pub(super) fn resolve_alias_row(
    launcher: &LauncherState,
    ctx: &NativeContext,
    entry_id: &str,
) -> Option<ResultRow> {
    if let Some(row) = launcher.row_for_entry_id(entry_id) {
        return Some(row);
    }
    if let Some(sid) = entry_id.strip_prefix(INLINE_SNIPPET_PREFIX) {
        return ctx
            .features
            .search_snippets("")
            .into_iter()
            .find(|s| s.id() == sid)
            .map(|s| inline_snippet_row(&s));
    }
    if let Some(ql_name) = entry_id.strip_prefix(ROOT_QUICKLINK_PREFIX) {
        return ctx
            .features
            .search_quicklinks("")
            .into_iter()
            .find(|l| l.name.eq_ignore_ascii_case(ql_name))
            .map(|l| root_quicklink_row(&l));
    }
    None
}

pub(super) fn build_root_search_rows(
    launcher: &LauncherState,
    ctx: Option<&NativeContext>,
    query: &str,
) -> Vec<ResultRow> {
    #[cfg(test)]
    BUILD_ROOT_SEARCH_CALLS.with(|c| c.set(c.get() + 1));

    let base = launcher.search(query);
    let mut calc_rows = Vec::new();
    let mut app_rows = Vec::new();
    let mut command_rows = Vec::new();
    let mut other_rows = Vec::new();
    let mut file_rows = Vec::new();

    for row in base {
        match row.kind.as_str() {
            CALCULATOR_SECTION => calc_rows.push(row),
            APPLICATIONS => app_rows.push(row),
            COMMAND_SECTION | CUSTOM_COMMAND_SECTION => command_rows.push(row),
            FILE_SECTION => file_rows.push(row),
            _ => other_rows.push(row),
        }
    }

    let mut exact_alias_rows = Vec::new();
    let mut prefix_alias_rows = Vec::new();
    let mut exact_snippet: Option<ResultRow> = None;
    let mut exact_snippet_id: Option<String> = None;
    let mut snippet_rows = Vec::new();
    let mut quicklink_rows = Vec::new();

    if let Some(ctx) = ctx {
        let (exact_ids, prefix_ids) = ctx.hotkeys.find_alias_matches(&ctx.settings, query);
        exact_alias_rows.extend(
            exact_ids
                .into_iter()
                .filter_map(|id| resolve_alias_row(launcher, ctx, &id)),
        );
        prefix_alias_rows.extend(
            prefix_ids
                .into_iter()
                .filter_map(|id| resolve_alias_row(launcher, ctx, &id)),
        );

        if let Some(snippet) = ctx.features.find_snippet_by_keyword(query) {
            exact_snippet_id = Some(snippet.id());
            exact_snippet = Some(inline_snippet_row(&snippet));
        }
        let trimmed = query.trim();
        if trimmed.chars().count() >= 2 {
            quicklink_rows.extend(
                ctx.features
                    .search_quicklinks(trimmed)
                    .into_iter()
                    .take(5)
                    .map(|l| root_quicklink_row(&l)),
            );
            for snippet in ctx.features.search_snippets(trimmed).into_iter().take(4) {
                if exact_snippet_id.as_deref() != Some(snippet.id().as_str()) {
                    snippet_rows.push(inline_snippet_row(&snippet));
                }
            }
        }
    }

    let win_setting_rows: Vec<ResultRow> = win_settings::search(query, 8)
        .into_iter()
        .map(win_settings::to_result_row)
        .collect();

    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(
        calc_rows.len()
            + exact_alias_rows.len()
            + prefix_alias_rows.len()
            + app_rows.len()
            + quicklink_rows.len()
            + snippet_rows.len()
            + command_rows.len()
            + win_setting_rows.len()
            + other_rows.len()
            + file_rows.len()
            + 1,
    );

    let mut push_unique = |row: ResultRow| {
        if row.kind == CALCULATOR_SECTION || seen.insert(row.id.clone()) {
            out.push(row);
        }
    };

    for row in calc_rows.into_iter().chain(exact_alias_rows) {
        push_unique(row);
    }
    if query.trim_start().starts_with('!') {
        if let Some(s) = exact_snippet.take() {
            push_unique(s);
        }
    }
    for row in prefix_alias_rows.into_iter().chain(app_rows) {
        push_unique(row);
    }
    if let Some(s) = exact_snippet {
        push_unique(s);
    }
    for row in quicklink_rows
        .into_iter()
        .chain(snippet_rows)
        .chain(command_rows)
        .chain(win_setting_rows)
        .chain(other_rows)
        .chain(file_rows)
    {
        push_unique(row);
    }
    drop(push_unique);

    if query.trim().chars().count() >= 2 {
        if let Some(ctx) = ctx {
            let links = ctx.features.search_quicklinks("");
            let files_fb_id = format!("{FALLBACK_CMD_PREFIX}search-files");
            let snippets_fb_id = format!("{FALLBACK_CMD_PREFIX}search-snippets");
            let has_files_cmd = seen.contains(CommandId::SearchFiles.entry_id());
            let has_snippets_cmd = seen.contains(CommandId::SearchSnippets.entry_id());
            for fb in fallback_search_rows(query, &links) {
                if (fb.id == files_fb_id && has_files_cmd)
                    || (fb.id == snippets_fb_id && has_snippets_cmd)
                {
                    continue;
                }
                if seen.insert(fb.id.clone()) {
                    out.push(fb);
                }
            }
        }
    }
    out
}

pub(super) fn inline_snippet_row(record: &StoredSnippet) -> ResultRow {
    let name = match record
        .snippet
        .keyword
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
    {
        Some(k) => format!("{}  (!{})", record.snippet.name, k.trim_start_matches('!')),
        None => record.snippet.name.clone(),
    };
    ResultRow {
        id: format!("{INLINE_SNIPPET_PREFIX}{}", record.id()),
        name,
        detail: collapse_preview_line(&record.snippet.text, 64),
        kind: SNIPPET_SECTION.to_string(),
        target: record.id(),
        ..ResultRow::default()
    }
}

pub(super) fn root_quicklink_row(link: &Quicklink) -> ResultRow {
    ResultRow {
        id: format!("{ROOT_QUICKLINK_PREFIX}{}", link.name),
        name: link.name.clone(),
        detail: link.url_template.clone(),
        kind: QUICKLINK_SECTION.to_string(),
        target: link.url_template.clone(),
        ..ResultRow::default()
    }
}

pub(super) fn primary_action_for_row(row: Option<&ResultRow>) -> &'static str {
    match row.map(|r| r.kind.as_str()) {
        Some(CALCULATOR_SECTION) => "Copy Answer",
        Some(SNIPPET_SECTION) => "Paste",
        Some(WINDOW_COMMAND_SECTION) => "Apply",
        Some(SYSTEM_ACTION_SECTION | CUSTOM_COMMAND_SECTION) => "Run",
        Some(WIN_SETTING_SECTION) => "Open Setting",
        _ => "Open",
    }
}

pub(super) fn is_compact_window_mode(ctx: Option<&NativeContext>) -> bool {
    ctx.is_some_and(|c| {
        !c.hotkeys
            .settings_snapshot(&c.settings)
            .window_mode_expanded
    })
}

fn default_command_hotkey_labels() -> &'static HashMap<&'static str, String> {
    static TABLE: OnceLock<HashMap<&'static str, String>> = OnceLock::new();
    TABLE.get_or_init(|| {
        hotkeys::DEFAULT_COMMAND_HOTKEYS
            .iter()
            .filter_map(|&(id, _, chord)| {
                HotkeyTrigger::parse(chord).map(|trigger| (id, trigger.format()))
            })
            .collect()
    })
}

pub(super) fn model_for_with_icons(
    query: &str,
    rows: &[ResultRow],
    is_suggestions: bool,
    selected: usize,
    ctx: Option<&NativeContext>,
    shown: &Shown,
) -> Model {
    let clamped_sel = selected.min(rows.len().saturating_sub(1));
    let mut favorites: HashSet<String> = HashSet::new();
    let settings_snapshot = ctx.map(|c| {
        if rows.iter().any(|r| r.kind == APPLICATIONS) {
            favorites = c.features.favorite_ids().into_iter().collect();
        }
        c.hotkeys.settings_snapshot(&c.settings)
    });
    let window_mode_expanded = settings_snapshot
        .as_deref()
        .is_some_and(|s| s.window_mode_expanded);
    let default_hotkeys = ctx.map(|_| default_command_hotkey_labels());

    let ui_rows: Vec<Row> = rows
        .iter()
        .enumerate()
        .map(|(idx, result)| {
            let mut row = row_of(result, query, is_suggestions);
            if result.kind == APPLICATIONS && favorites.contains(&result.id) {
                if is_suggestions {
                    row.section = "Favorites".to_string();
                }
                row.shortcut = "★".to_string();
            }
            if let (Some(defaults), Some(snap)) = (default_hotkeys, settings_snapshot.as_deref()) {
                if let Some(alias) = snap.aliases.get(&result.id) {
                    row.detail = if row.detail.is_empty() {
                        format!("alias: {alias}")
                    } else {
                        format!("{} · alias: {alias}", row.detail)
                    };
                }
                let hk_label = match snap.explicit_hotkeys.get(&result.id) {
                    Some(opt) => opt.as_deref(),
                    None => defaults.get(result.id.as_str()).map(String::as_str),
                };
                if let Some(label) = hk_label {
                    row.shortcut = label.to_string();
                }
            }
            if idx < 30 && matches!(result.kind.as_str(), APPLICATIONS | FILE_SECTION) {
                if let Some(bitmap) = shown.lookup_or_queue_icon(&result.target) {
                    row = row.with_bitmap(result.target.clone(), bitmap);
                }
            }
            row
        })
        .collect();

    let count_label = match ui_rows.len() {
        0 => "No results".to_string(),
        1 => "1 result".to_string(),
        n => format!("{n} results"),
    };
    let primary = primary_action_for_row(rows.get(clamped_sel));
    let compact =
        is_suggestions && !shown.compact_expanded && ctx.is_some() && !window_mode_expanded;

    Model {
        query: query.to_string(),
        rows: ui_rows,
        selected: clamped_sel,
        footer: count_label.clone(),
        placeholder: "Search for apps or commands…".to_string(),
        result_count: Some(count_label),
        footer_hints: vec![
            ("↵".to_string(), primary.to_string()),
            ("Ctrl+K".to_string(), "Actions".to_string()),
        ],
        primary_action: Some(primary.to_string()),
        compact,
        ..Model::default()
    }
}

#[cfg(test)]
pub(super) fn model_for(query: &str, rows: &[ResultRow]) -> Model {
    let ui_rows: Vec<Row> = rows
        .iter()
        .map(|r| row_of(r, query, query.trim().is_empty()))
        .collect();
    let primary = primary_action_for_row(rows.first());
    Model {
        query: query.to_string(),
        rows: ui_rows,
        footer: "Enter to open".to_string(),
        placeholder: "Search apps, settings, commands, or calculate…".to_string(),
        footer_hints: vec![
            ("↵".to_string(), primary.to_string()),
            ("Ctrl+K".to_string(), "Actions".to_string()),
        ],
        primary_action: Some(primary.to_string()),
        ..Model::default()
    }
}

pub(super) fn row_of(result: &ResultRow, query: &str, is_suggestions: bool) -> Row {
    if result.kind == CALCULATOR_SECTION {
        return Row {
            name: result.name.clone(),
            detail: if result.detail.is_empty() {
                query.trim().to_string()
            } else {
                result.detail.clone()
            },
            icon: Some(Icon::new("=", color_of(&result.kind))),
            section: CALCULATOR_SECTION.to_string(),
            source_badge: result
                .calc_source_badge
                .clone()
                .filter(|b| !b.is_empty())
                .unwrap_or_else(|| "Expression".to_string()),
            badge: result
                .calc_badge
                .clone()
                .filter(|b| !b.is_empty())
                .unwrap_or_else(|| "Result".to_string()),
            is_calculator: true,
            color_swatch: result.color_swatch,
            ..Row::default()
        };
    }

    let section = if is_suggestions && result.kind == APPLICATIONS {
        "Suggestions".to_string()
    } else {
        result.kind.clone()
    };

    let is_fallback =
        result.id.starts_with(FALLBACK_URL_PREFIX) || result.id.starts_with(FALLBACK_CMD_PREFIX);

    let detail = if result.kind == FILE_SECTION {
        shorten_home_path(&result.detail)
    } else if result.kind == APPLICATIONS
        && matches!(
            result.detail.trim().to_ascii_lowercase().as_str(),
            "start menu"
                | "application path"
                | "desktop"
                | "store app"
                | "microsoft store"
                | "registry"
                | "uninstall"
        )
    {
        String::new()
    } else {
        result.detail.clone()
    };

    let accessory = if is_fallback {
        "Command"
    } else {
        match result.kind.as_str() {
            APPLICATIONS => "Application",
            FILE_SECTION if result.is_dir == Some(true) => "Folder",
            FILE_SECTION => "File",
            COMMAND_SECTION | CUSTOM_COMMAND_SECTION => "Command",
            QUICKLINK_SECTION => "Quicklink",
            SNIPPET_SECTION => "Snippet",
            WIN_SETTING_SECTION | SYSTEM_ACTION_SECTION => "System",
            WINDOW_COMMAND_SECTION => "Window",
            _ => "",
        }
    }
    .to_string();

    let shortcut = if result.kind == QUICKLINK_SECTION
        && (result.target.contains("{query}") || result.target.contains("{argument}"))
    {
        "Tab".to_string()
    } else {
        String::new()
    };

    Row {
        name: result.name.clone(),
        detail,
        accessory,
        shortcut,
        icon: Some(icon_of(result)),
        section,
        ..Row::default()
    }
}

pub(super) fn icon_of(result: &ResultRow) -> Icon {
    if let Some(cmd) = result.id.strip_prefix(FALLBACK_CMD_PREFIX) {
        if cmd == "search-files" {
            return Icon::new("F", Color::rgb(0x56, 0xc2, 0xff));
        }
        if cmd == "search-snippets" {
            return Icon::new("✂", Color::rgb(0x59, 0xd4, 0x99));
        }
    }
    if result.id.starts_with(FALLBACK_URL_PREFIX) {
        return Icon::new("↗", Color::rgb(0x56, 0xc2, 0xff));
    }
    let glyph = match result.kind.as_str() {
        CALCULATOR_SECTION => "=".to_string(),
        COMMAND_SECTION => "›".to_string(),
        CUSTOM_COMMAND_SECTION => ">_".to_string(),
        WINDOW_COMMAND_SECTION => "⊞".to_string(),
        SYSTEM_ACTION_SECTION => "⚡".to_string(),
        FILE_SECTION if result.is_dir == Some(true) => "📁".to_string(),
        FILE_SECTION => "📄".to_string(),
        SNIPPET_SECTION => "✂".to_string(),
        QUICKLINK_SECTION => "↗".to_string(),
        WIN_SETTING_SECTION => "⚙".to_string(),
        _ => letter_of(&result.name),
    };
    Icon::new(glyph, color_of(&result.kind))
}

pub(super) fn letter_of(name: &str) -> String {
    name.chars()
        .next()
        .map_or_else(|| "·".to_string(), |c| c.to_uppercase().to_string())
}

pub(super) fn color_of(kind: &str) -> Color {
    match kind {
        APPLICATIONS | QUICKLINK_SECTION | WIN_SETTING_SECTION | CALCULATOR_SECTION => {
            Color::rgb(0x56, 0xc2, 0xff)
        }
        FILE_SECTION => Color::rgb(0xff, 0xc5, 0x31),
        COMMAND_SECTION | SNIPPET_SECTION => Color::rgb(0x59, 0xd4, 0x99),
        CUSTOM_COMMAND_SECTION => Color::rgb(0xa4, 0x85, 0xff),
        WINDOW_COMMAND_SECTION => Color::rgb(0xff, 0x92, 0x17),
        SYSTEM_ACTION_SECTION => Color::rgb(0xff, 0x63, 0x63),
        _ => Color::rgb(0x9a, 0x9a, 0x9a),
    }
}
