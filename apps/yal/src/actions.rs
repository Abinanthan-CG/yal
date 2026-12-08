//! Context-sensitive `Ctrl+K` Action Panel builders for every YAL screen and
//! launcher row kind.

use tc_clipboard::{ClipboardItem, ItemKind, PickerColorFormat};
use tc_snippets::StoredSnippet;
use tc_ui::{ActionMenuItem, ActionMenuModel};

use crate::features::{CalcHistoryEntry, ColorHistoryEntry, NoteItem, Quicklink};
use crate::launcher::{
    ResultRow, CALCULATOR_SECTION, COMMAND_SECTION, CUSTOM_COMMAND_SECTION, FILE_SECTION,
    SYSTEM_ACTION_SECTION, WINDOW_COMMAND_SECTION,
};
use crate::tools::OcrPreviewState;
use crate::win_settings::WIN_SETTING_SECTION;

pub mod id {
    macro_rules! ids {
        ($($name:ident = $val:literal;)*) => { $(pub const $name: &str = $val;)* };
    }
    ids! {
        OPEN = "open"; RUN_ADMIN = "run_admin"; REVEAL = "reveal";
        OPEN_TERMINAL = "open_terminal"; COPY_PATH = "copy_path"; COPY_FILE = "copy_file";
        PROPERTIES = "properties"; TOGGLE_PIN = "toggle_pin"; RECYCLE = "recycle";
        CALC_COPY_ANSWER = "calc_copy_answer"; CALC_COPY_EXPR = "calc_copy_expr";
        CALC_SWAP_UNITS = "calc_swap_units"; CALC_PUT_IN_SEARCH = "calc_put_in_search";
        CALC_OPEN_HISTORY = "calc_open_history"; CALC_REFRESH_FX = "calc_refresh_fx";
        CLIP_PASTE = "clip_paste"; CLIP_COPY = "clip_copy"; CLIP_COPY_PLAIN = "clip_copy_plain";
        CLIP_EDIT = "clip.edit"; CLIP_TOGGLE_PIN = "clip_toggle_pin";
        CLIP_CYCLE_FILTER = "clip_cycle_filter"; CLIP_QUEUE_ADD = "clip_queue_add";
        CLIP_QUEUE_PASTE_NEXT = "clip_queue_paste_next"; CLIP_QUEUE_CLEAR = "clip_queue_clear";
        CLIP_OCR = "clip.ocr"; CLIP_TRANSLATE_IMAGE = "clip.translate_image";
        CLIP_DELETE = "clip_delete"; CLIP_CLEAR_UNPINNED = "clip_clear_unpinned";
        SET_HOTKEY = "set_hotkey"; CLEAR_HOTKEY = "clear_hotkey";
        SET_ALIAS = "set_alias"; CLEAR_ALIAS = "clear_alias";
        SNIPPET_PASTE = "snippet_paste"; SNIPPET_COPY = "snippet_copy";
        SNIPPET_COPY_RAW = "snippet_copy_raw"; SNIPPET_CREATE = "snippet_create";
        SNIPPET_DELETE = "snippet_delete";
        QL_OPEN = "ql_open"; QL_FILL_ARGS = "ql_fill_args"; QL_COPY_URL = "ql_copy_url";
        QL_CREATE = "ql_create"; QL_DELETE = "ql_delete";
        WS_OPEN = "ws_open"; WS_COPY_URI = "ws_copy_uri";
        NOTE_COPY = "note_copy"; NOTE_OPEN_FILE = "note_open_file"; NOTE_REVEAL = "note_reveal";
        NOTE_CREATE = "note_create"; NOTE_DELETE = "note_delete";
        CALCHIST_COPY = "calchist_copy"; CALCHIST_PASTE = "calchist_paste";
        CALCHIST_COPY_EXPR = "calchist_copy_expr";
        CALCHIST_USE_IN_LAUNCHER = "calchist_use_in_launcher"; CALCHIST_DELETE = "calchist_delete";
        RUN_PRIMARY = "run_primary"; COPY_TEXT = "copy_text"; TOGGLE_DETAIL = "toggle_detail";
        EMOJI_PASTE = "emoji_paste"; EMOJI_COPY = "emoji_copy";
        EMOJI_COPY_NAME = "emoji_copy_name"; EMOJI_TOGGLE_PIN = "emoji_toggle_pin";
        COLOR_COPY_DEFAULT = "color.copy.default"; COLOR_COPY_HEX = "color.copy.hex";
        COLOR_COPY_RGB = "color.copy.rgb"; COLOR_COPY_HSL = "color.copy.hsl";
        COLOR_COPY_OKLCH = "color.copy.oklch"; COLOR_PICK_NEW = "color.pick.new";
        COLOR_TOGGLE_PIN = "color.toggle.pin"; COLOR_DELETE = "color.delete";
        COLOR_CLEAR_UNPINNED = "color.clear.unpinned";
        OCR_COPY = "ocr.copy"; OCR_TOGGLE_MODE = "ocr.toggle.mode";
        OCR_CAPTURE_AGAIN = "ocr.capture.again";
    }
}

use id::*;

fn build_menu(title: impl Into<String>, items: Vec<ActionMenuItem>) -> ActionMenuModel {
    ActionMenuModel {
        title: title.into(),
        query: String::new(),
        items,
        selected: 0,
        hovered: None,
    }
}

fn non_empty_title(primary: &str, fallback: &str) -> String {
    if primary.trim().is_empty() {
        fallback.to_string()
    } else {
        primary.to_string()
    }
}

fn mi(id: &str, title: impl Into<String>, section: &str, glyph: &str, sc: &str) -> ActionMenuItem {
    let m = ActionMenuItem::new(id, title, section).with_glyph(glyph);
    if sc.is_empty() {
        m
    } else {
        m.with_shortcut(sc)
    }
}

fn dmi(id: &str, title: &str, section: &str, glyph: &str, sc: &str) -> ActionMenuItem {
    mi(id, title, section, glyph, sc).destructive()
}

fn toggle_detail_item() -> ActionMenuItem {
    mi(TOGGLE_DETAIL, "Toggle Preview Pane", "View", "◧", "Ctrl+I")
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LauncherActionMeta {
    pub is_favorite: bool,
    pub quicklink_needs_args: bool,
    pub has_hotkey: bool,
    pub has_alias: bool,
}

fn push_shortcut_actions(items: &mut Vec<ActionMenuItem>, has_hotkey: bool, has_alias: bool) {
    let hk_label = if has_hotkey {
        "Change Hotkey"
    } else {
        "Assign Hotkey"
    };
    items.push(mi(SET_HOTKEY, hk_label, "Shortcuts", "⌨", ""));
    if has_hotkey {
        items.push(mi(CLEAR_HOTKEY, "Clear Hotkey", "Shortcuts", "✕", ""));
    }
    let alias_label = if has_alias {
        "Change Alias"
    } else {
        "Set Alias"
    };
    items.push(mi(SET_ALIAS, alias_label, "Shortcuts", "⌘", ""));
    if has_alias {
        items.push(mi(CLEAR_ALIAS, "Clear Alias", "Shortcuts", "✕", ""));
    }
}

macro_rules! items {
    ($($id:ident, $title:expr, $sec:literal, $glyph:expr $(, $sc:literal)? $(=> $dest:ident)?);* $(;)?) => {
        vec![$(items!(@one $id, $title, $sec, $glyph $(, $sc)? $(=> $dest)?)),*]
    };
    (@one $id:ident, $title:expr, $sec:literal, $glyph:expr) => {
        mi($id, $title, $sec, $glyph, "")
    };
    (@one $id:ident, $title:expr, $sec:literal, $glyph:expr, $sc:literal) => {
        mi($id, $title, $sec, $glyph, $sc)
    };
    (@one $id:ident, $title:expr, $sec:literal, $glyph:expr, $sc:literal => danger) => {
        dmi($id, $title, $sec, $glyph, $sc)
    };
}

fn snippet_menu(title: String, in_screen: bool, has_hk: bool, has_alias: bool) -> ActionMenuModel {
    let mut list = items! {
        SNIPPET_PASTE, "Paste Snippet", "Primary", "↳", "↵";
        SNIPPET_COPY, "Copy Expanded", "Copy", "⧉", "Ctrl+↵";
        SNIPPET_COPY_RAW, "Copy Template", "Copy", "≡", "Alt+C";
    };
    if in_screen {
        list.push(mi(SNIPPET_CREATE, "Create New Snippet", "Manage", "+", ""));
        list.push(toggle_detail_item());
    }
    push_shortcut_actions(&mut list, has_hk, has_alias);
    list.push(dmi(
        SNIPPET_DELETE,
        "Delete Snippet",
        "Danger",
        "✕",
        "Ctrl+D",
    ));
    build_menu(title, list)
}

fn quicklink_menu(
    title: String,
    needs_args: bool,
    in_screen: bool,
    has_hk: bool,
    has_alias: bool,
) -> ActionMenuModel {
    let mut list = vec![mi(QL_OPEN, "Open Quicklink", "Primary", "↗", "↵")];
    if needs_args {
        list.push(mi(QL_FILL_ARGS, "Fill Arguments", "Primary", "✎", "Tab"));
    }
    list.push(mi(QL_COPY_URL, "Copy URL", "Copy", "⧉", "Alt+C"));
    if in_screen {
        list.push(mi(QL_CREATE, "Create New Quicklink", "Manage", "+", ""));
        list.push(toggle_detail_item());
    } else {
        push_shortcut_actions(&mut list, has_hk, has_alias);
    }
    list.push(dmi(QL_DELETE, "Delete Quicklink", "Danger", "✕", "Ctrl+D"));
    build_menu(title, list)
}

pub fn for_launcher_row(row: &ResultRow, query: &str, meta: LauncherActionMeta) -> ActionMenuModel {
    let title = non_empty_title(&row.name, &row.kind);
    match row.kind.as_str() {
        "Applications" => {
            let (pin_lbl, pin_g) = if meta.is_favorite {
                ("Unpin Favorite", "★")
            } else {
                ("Pin Favorite", "☆")
            };
            let mut list = items! {
                OPEN, "Open", "Primary", "↗", "↵";
                RUN_ADMIN, "Run as Administrator", "Primary", "⚡", "Alt+↵";
                REVEAL, "Open File Location", "File", "▤", "Shift+↵";
                OPEN_TERMINAL, "Open Parent in Terminal", "File", ">";
                COPY_PATH, "Copy Path", "File", "⧉", "Alt+C";
                PROPERTIES, "Properties", "File", "ℹ";
                TOGGLE_PIN, pin_lbl, "Organize", pin_g, "Ctrl+P";
            };
            push_shortcut_actions(&mut list, meta.has_hotkey, meta.has_alias);
            build_menu(title, list)
        }
        FILE_SECTION => for_file_row(row),
        CALCULATOR_SECTION => {
            let mut list = items! {
                CALC_COPY_ANSWER, "Copy Answer", "Calculator", "⧉", "↵";
                CALC_COPY_EXPR, "Copy Expression", "Calculator", "≡", "Ctrl+↵";
            };
            if tc_calc::swap_units_query(query).is_some() {
                list.push(mi(
                    CALC_SWAP_UNITS,
                    "Swap Units",
                    "Calculator",
                    "⇄",
                    "Ctrl+Shift+S",
                ));
            }
            list.extend(items! {
                CALC_PUT_IN_SEARCH, "Put Answer in Search Bar", "Calculator", "↰", "Tab";
                CALC_OPEN_HISTORY, "Open Calculator History", "Tools", "◷";
                CALC_REFRESH_FX, "Refresh Exchange Rates", "Tools", "↻", "Ctrl+R";
            });
            build_menu(title, list)
        }
        "Snippets" => snippet_menu(title, false, meta.has_hotkey, meta.has_alias),
        "Quicklinks" => quicklink_menu(
            title,
            meta.quicklink_needs_args,
            false,
            meta.has_hotkey,
            meta.has_alias,
        ),
        WIN_SETTING_SECTION
        | WINDOW_COMMAND_SECTION
        | SYSTEM_ACTION_SECTION
        | COMMAND_SECTION
        | CUSTOM_COMMAND_SECTION => {
            let (p_id, p_lbl, p_g, c_id, c_lbl) = match row.kind.as_str() {
                WIN_SETTING_SECTION => (WS_OPEN, "Open Setting", "⚙", WS_COPY_URI, "Copy URI"),
                WINDOW_COMMAND_SECTION => (
                    RUN_PRIMARY,
                    "Apply Window Layout",
                    "⊞",
                    COPY_TEXT,
                    "Copy Command Name",
                ),
                SYSTEM_ACTION_SECTION => (
                    RUN_PRIMARY,
                    "Run System Action",
                    "⚡",
                    COPY_TEXT,
                    "Copy Action Name",
                ),
                _ => (RUN_PRIMARY, "Run Command", "›", COPY_TEXT, "Copy Name"),
            };
            let mut list = vec![
                mi(p_id, p_lbl, "Primary", p_g, "↵"),
                mi(c_id, c_lbl, "Copy", "⧉", "Alt+C"),
            ];
            push_shortcut_actions(&mut list, meta.has_hotkey, meta.has_alias);
            build_menu(title, list)
        }
        _ if row.id.starts_with(crate::screens::FALLBACK_URL_PREFIX) => build_menu(
            title,
            items! { OPEN, "Open in Browser", "Primary", "↗", "↵"; QL_COPY_URL, "Copy URL", "Copy", "⧉", "Alt+C" },
        ),
        _ if row.id.starts_with(crate::screens::FALLBACK_CMD_PREFIX) => build_menu(
            title,
            items! { RUN_PRIMARY, "Run with Query", "Primary", "›", "↵"; COPY_TEXT, "Copy Query", "Copy", "⧉", "Alt+C" },
        ),
        _ => build_menu(
            title,
            items! { RUN_PRIMARY, "Open", "Primary", "↗", "↵"; COPY_TEXT, "Copy Name", "Copy", "⧉", "Alt+C" },
        ),
    }
}

pub fn for_file_row(row: &ResultRow) -> ActionMenuModel {
    build_menu(
        non_empty_title(&row.name, FILE_SECTION),
        items! {
            OPEN, "Open", "Primary", "↗", "↵";
            REVEAL, "Show in Explorer", "File", "▤", "Shift+↵";
            OPEN_TERMINAL, "Open in Terminal", "File", ">";
            COPY_PATH, "Copy Path", "Copy", "⧉", "Alt+C";
            COPY_FILE, "Copy File to Clipboard", "Copy", "◫";
            PROPERTIES, "Properties", "File", "ℹ", "Alt+↵";
            TOGGLE_DETAIL, "Toggle Preview Pane", "View", "◧", "Ctrl+I";
            RECYCLE, "Move to Recycle Bin", "Danger", "✕", "Ctrl+D" => danger;
        },
    )
}

pub fn for_clipboard_item(clip: &ClipboardItem, queue_len: usize) -> ActionMenuModel {
    let (pin_lbl, pin_g) = if clip.is_pinned() {
        ("Unpin Entry", "★")
    } else {
        ("Pin Entry", "☆")
    };
    let next_lbl = if queue_len > 0 {
        format!("Paste Next in Queue ({queue_len})")
    } else {
        "Paste Next in Queue".to_string()
    };
    let mut list = items! {
        CLIP_PASTE, "Paste to Active App", "Primary", "↳", "↵";
        CLIP_COPY, "Copy to Clipboard", "Copy", "⧉", "Ctrl+↵";
        CLIP_COPY_PLAIN, "Copy Plain Text", "Copy", "≡", "Alt+C";
    };
    if clip.kind == ItemKind::Text {
        list.push(mi(CLIP_EDIT, "Edit Entry…", "Edit", "✎", "Ctrl+E"));
    }
    if clip.kind == ItemKind::Image {
        list.extend(items! {
            CLIP_OCR, "Extract Text / QR (OCR)", "Image", "⌖", "Ctrl+Shift+O";
            CLIP_TRANSLATE_IMAGE, "Translate Image (Lens)", "Image", "🌐", "Ctrl+Shift+T";
        });
    }
    list.extend(items! {
        CLIP_TOGGLE_PIN, pin_lbl, "Organize", pin_g, "Ctrl+P";
        CLIP_CYCLE_FILTER, "Cycle Filter", "View", "⏷", "Tab";
        TOGGLE_DETAIL, "Toggle Preview Pane", "View", "◧", "Ctrl+I";
        CLIP_QUEUE_ADD, "Add to Paste Queue", "Paste Queue", "+";
        CLIP_QUEUE_PASTE_NEXT, next_lbl, "Paste Queue", "⏭";
    });
    if queue_len > 0 {
        list.push(dmi(
            CLIP_QUEUE_CLEAR,
            "Clear Paste Queue",
            "Paste Queue",
            "⊘",
            "",
        ));
    }
    list.extend(items! {
        CLIP_DELETE, "Delete Entry", "Danger", "✕", "Ctrl+D" => danger;
        CLIP_CLEAR_UNPINNED, "Clear Unpinned History", "Danger", "⊘", "" => danger;
    });
    build_menu("Clipboard Entry", list)
}

pub fn for_snippet(
    record: &StoredSnippet,
    in_snippets_screen: bool,
    has_hotkey: bool,
    has_alias: bool,
) -> ActionMenuModel {
    snippet_menu(
        non_empty_title(&record.snippet.name, "Snippet"),
        in_snippets_screen,
        has_hotkey,
        has_alias,
    )
}

pub fn for_quicklink(link: &Quicklink, in_quicklinks_screen: bool) -> ActionMenuModel {
    quicklink_menu(
        non_empty_title(&link.name, "Quicklink"),
        link.needs_query(),
        in_quicklinks_screen,
        false,
        false,
    )
}

pub fn for_note(note: &NoteItem) -> ActionMenuModel {
    build_menu(
        non_empty_title(&note.title, "Note"),
        items! {
            NOTE_COPY, "Copy Note Text", "Primary", "⧉", "↵";
            NOTE_OPEN_FILE, "Open Markdown File", "File", "↗", "Ctrl+↵";
            NOTE_REVEAL, "Show in Explorer", "File", "▤", "Shift+↵";
            NOTE_CREATE, "Create New Note", "Manage", "+";
            TOGGLE_DETAIL, "Toggle Preview Pane", "View", "◧", "Ctrl+I";
            NOTE_DELETE, "Delete Note", "Danger", "✕", "Ctrl+D" => danger;
        },
    )
}

pub fn for_calc_history(entry: &CalcHistoryEntry) -> ActionMenuModel {
    build_menu(
        non_empty_title(&entry.display, &entry.expression),
        items! {
            CALCHIST_COPY, "Copy Answer", "Primary", "⧉", "↵";
            CALCHIST_PASTE, "Paste Answer", "Primary", "↳", "Ctrl+↵";
            CALCHIST_COPY_EXPR, "Copy Expression", "Copy", "≡", "Alt+C";
            CALCHIST_USE_IN_LAUNCHER, "Put Answer in Search Bar", "Calculator", "↰", "Tab";
            TOGGLE_DETAIL, "Toggle Preview Pane", "View", "◧", "Ctrl+I";
            CALCHIST_DELETE, "Remove Entry", "Danger", "✕", "Ctrl+D" => danger;
        },
    )
}

pub fn for_window(title: &str) -> ActionMenuModel {
    build_menu(
        non_empty_title(title, "Window"),
        items! {
            RUN_PRIMARY, "Focus Window", "Primary", "↗", "↵";
            COPY_TEXT, "Copy Window Title", "Copy", "⧉", "Alt+C";
        },
    )
}

pub fn for_emoji(glyph: &str, name: &str, pinned: bool) -> ActionMenuModel {
    let (pin_lbl, pin_g) = if pinned {
        ("Unpin Emoji", "★")
    } else {
        ("Pin Emoji", "☆")
    };
    let title = match (glyph.trim().is_empty(), name.trim().is_empty()) {
        (false, false) => format!("{glyph} {name}"),
        (false, true) => glyph.to_string(),
        (true, false) => name.to_string(),
        (true, true) => "Emoji".to_string(),
    };
    build_menu(
        title,
        items! {
            EMOJI_PASTE, "Paste Emoji", "Primary", "↳", "↵";
            EMOJI_COPY, "Copy Emoji", "Copy", "⧉", "Ctrl+↵";
            EMOJI_COPY_NAME, "Copy Name", "Copy", "≡", "Alt+C";
            EMOJI_TOGGLE_PIN, pin_lbl, "Organize", pin_g, "Ctrl+P";
        },
    )
}

pub fn for_color_history(
    entry: Option<&ColorHistoryEntry>,
    default_format: PickerColorFormat,
) -> ActionMenuModel {
    let Some(entry) = entry else {
        return build_menu(
            "Color Inspector",
            vec![mi(COLOR_PICK_NEW, "Pick New Color", "Primary", "⌖", "↵")],
        );
    };
    let (pin_lbl, pin_g) = if entry.pinned {
        ("Unpin Color", "★")
    } else {
        ("Pin Color", "☆")
    };
    build_menu(
        non_empty_title(&entry.hex, "Color"),
        items! {
            COLOR_COPY_DEFAULT, format!("Copy {}", default_format.label()), "Primary", "⧉", "↵";
            COLOR_COPY_HEX, "Copy HEX", "Copy", "#";
            COLOR_COPY_RGB, "Copy RGB", "Copy", "◉";
            COLOR_COPY_HSL, "Copy HSL", "Copy", "◐";
            COLOR_COPY_OKLCH, "Copy OKLCH", "Copy", "◈";
            COLOR_PICK_NEW, "Pick New Color", "Color Picker", "⌖", "Ctrl+Alt+X";
            COLOR_TOGGLE_PIN, pin_lbl, "Organize", pin_g, "Ctrl+P";
            TOGGLE_DETAIL, "Toggle Preview Pane", "View", "◧", "Ctrl+I";
            COLOR_DELETE, "Delete Color", "Danger", "✕", "Ctrl+D" => danger;
            COLOR_CLEAR_UNPINNED, "Clear Unpinned Colors", "Danger", "⊘", "" => danger;
        },
    )
}

pub fn for_ocr_preview(state: &OcrPreviewState) -> ActionMenuModel {
    let toggle_lbl = format!("Switch to {}", state.mode.toggle().label());
    build_menu(
        format!("OCR Preview · {}", state.mode.label()),
        items! {
            OCR_COPY, "Copy Extracted Text", "Primary", "⧉", "↵";
            OCR_TOGGLE_MODE, toggle_lbl, "Format", "⇄", "Tab";
            OCR_CAPTURE_AGAIN, "Capture Again", "OCR", "⌖", "Ctrl+Alt+T";
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row_with_kind(name: &str, kind: &str) -> ResultRow {
        ResultRow {
            name: name.to_string(),
            kind: kind.to_string(),
            ..ResultRow::default()
        }
    }

    fn item_ids(menu: &ActionMenuModel) -> Vec<&str> {
        menu.items.iter().map(|i| i.id.as_str()).collect()
    }

    fn find_item<'a>(menu: &'a ActionMenuModel, action_id: &str) -> Option<&'a ActionMenuItem> {
        menu.items.iter().find(|i| i.id == action_id)
    }

    #[test]
    fn application_menu_includes_core_actions_and_flips_favorite_label() {
        let row = row_with_kind("Notepad", "Applications");
        let unpinned = for_launcher_row(&row, "note", LauncherActionMeta::default());
        assert_eq!(
            item_ids(&unpinned),
            vec![
                id::OPEN,
                id::RUN_ADMIN,
                id::REVEAL,
                id::OPEN_TERMINAL,
                id::COPY_PATH,
                id::PROPERTIES,
                id::TOGGLE_PIN,
                id::SET_HOTKEY,
                id::SET_ALIAS,
            ]
        );
        assert_eq!(
            find_item(&unpinned, id::TOGGLE_PIN).map(|i| i.title.as_str()),
            Some("Pin Favorite")
        );

        let pinned = for_launcher_row(
            &row,
            "note",
            LauncherActionMeta {
                is_favorite: true,
                has_hotkey: true,
                has_alias: true,
                ..LauncherActionMeta::default()
            },
        );
        assert_eq!(
            find_item(&pinned, id::TOGGLE_PIN).map(|i| i.title.as_str()),
            Some("Unpin Favorite")
        );
        assert!(find_item(&pinned, id::SET_HOTKEY).is_some());
        assert!(find_item(&pinned, id::CLEAR_HOTKEY).is_some());
        assert!(find_item(&pinned, id::SET_ALIAS).is_some());
        assert!(find_item(&pinned, id::CLEAR_ALIAS).is_some());
    }

    #[test]
    fn file_menu_includes_copy_file_and_destructive_recycle() {
        let row = row_with_kind("report.pdf", FILE_SECTION);
        let via_launcher = for_launcher_row(&row, "report", LauncherActionMeta::default());
        let direct = for_file_row(&row);
        assert_eq!(via_launcher, direct);

        assert!(find_item(&direct, id::COPY_FILE).is_some());
        let recycle = find_item(&direct, id::RECYCLE);
        assert!(recycle.is_some());
        assert!(recycle.is_some_and(|item| item.destructive));
    }

    #[test]
    fn calculator_menu_toggles_swap_units_based_on_query() {
        let row = row_with_kind("6.2137 mi", CALCULATOR_SECTION);
        let conversion = for_launcher_row(&row, "10 km to mi", LauncherActionMeta::default());
        assert!(find_item(&conversion, id::CALC_SWAP_UNITS).is_some());

        let arithmetic = for_launcher_row(&row, "2 + 2", LauncherActionMeta::default());
        assert!(find_item(&arithmetic, id::CALC_SWAP_UNITS).is_none());
    }

    #[test]
    fn clipboard_menu_includes_queue_actions_and_destructive_items() {
        let item = ClipboardItem::text("hello world", None);
        let empty_queue = for_clipboard_item(&item, 0);

        assert_eq!(
            find_item(&empty_queue, id::CLIP_CYCLE_FILTER).map(|i| i.shortcut.as_str()),
            Some("Tab")
        );
        assert!(find_item(&empty_queue, id::CLIP_QUEUE_ADD).is_some());
        assert_eq!(
            find_item(&empty_queue, id::CLIP_QUEUE_PASTE_NEXT).map(|i| i.title.as_str()),
            Some("Paste Next in Queue")
        );
        assert!(find_item(&empty_queue, id::CLIP_QUEUE_CLEAR).is_none());

        let delete = find_item(&empty_queue, id::CLIP_DELETE);
        let clear = find_item(&empty_queue, id::CLIP_CLEAR_UNPINNED);
        assert!(delete.is_some_and(|entry| entry.destructive && entry.shortcut == "Ctrl+D"));
        assert!(clear.is_some_and(|entry| entry.destructive));

        let populated_queue = for_clipboard_item(&item, 3);
        assert_eq!(
            find_item(&populated_queue, id::CLIP_QUEUE_PASTE_NEXT).map(|i| i.title.as_str()),
            Some("Paste Next in Queue (3)")
        );
        let clear_queue = find_item(&populated_queue, id::CLIP_QUEUE_CLEAR);
        assert!(clear_queue.is_some_and(|entry| entry.destructive));
    }

    #[test]
    fn snippet_menu_includes_shortcuts_before_danger_delete() {
        let record = StoredSnippet::for_content(
            std::path::PathBuf::from("sig.md"),
            tc_snippets::Snippet::with_options(
                "Signature",
                "Best regards",
                Some("sig".to_string()),
                true,
                false,
            ),
            "Best regards",
        );
        let menu = for_snippet(&record, true, true, true);
        let ids = item_ids(&menu);
        let hotkey_pos = ids
            .iter()
            .position(|&x| x == id::SET_HOTKEY)
            .expect("set hotkey");
        let clear_hotkey_pos = ids
            .iter()
            .position(|&x| x == id::CLEAR_HOTKEY)
            .expect("clear hotkey");
        let alias_pos = ids
            .iter()
            .position(|&x| x == id::SET_ALIAS)
            .expect("set alias");
        let clear_alias_pos = ids
            .iter()
            .position(|&x| x == id::CLEAR_ALIAS)
            .expect("clear alias");
        let delete_pos = ids
            .iter()
            .position(|&x| x == id::SNIPPET_DELETE)
            .expect("delete");
        assert!(hotkey_pos < clear_hotkey_pos);
        assert!(clear_hotkey_pos < alias_pos);
        assert!(alias_pos < clear_alias_pos);
        assert!(clear_alias_pos < delete_pos);
    }

    #[test]
    fn quicklink_menu_includes_fill_args_only_for_templated_urls() {
        let with_query = Quicklink {
            name: "Google Search".to_string(),
            url_template: "https://www.google.com/search?q={query}".to_string(),
            alias: Some("g".to_string()),
        };
        let with_arg = Quicklink {
            name: "GitHub Repo".to_string(),
            url_template: "https://github.com/{argument}".to_string(),
            alias: None,
        };
        let direct = Quicklink {
            name: "Docs".to_string(),
            url_template: "https://docs.rs".to_string(),
            alias: None,
        };

        assert!(find_item(&for_quicklink(&with_query, false), id::QL_FILL_ARGS).is_some());
        assert!(find_item(&for_quicklink(&with_arg, true), id::QL_FILL_ARGS).is_some());
        assert!(find_item(&for_quicklink(&direct, false), id::QL_FILL_ARGS).is_none());
    }

    #[test]
    fn windows_settings_menu_includes_open_and_copy_uri_and_shortcuts() {
        let row = row_with_kind("Display", WIN_SETTING_SECTION);
        let menu = for_launcher_row(&row, "display", LauncherActionMeta::default());
        assert_eq!(
            item_ids(&menu),
            vec![id::WS_OPEN, id::WS_COPY_URI, id::SET_HOTKEY, id::SET_ALIAS]
        );
    }

    #[test]
    fn clipboard_menu_includes_ocr_action_only_for_images() {
        let text_item = ClipboardItem::text("plain text", None);
        let file_item = ClipboardItem::file("C:\\temp\\doc.pdf", None);
        let image_item = ClipboardItem::image("C:\\temp\\shot.png", None);

        assert!(find_item(&for_clipboard_item(&text_item, 0), id::CLIP_OCR).is_none());
        assert!(find_item(&for_clipboard_item(&file_item, 0), id::CLIP_OCR).is_none());
        assert!(find_item(&for_clipboard_item(&text_item, 0), id::CLIP_TRANSLATE_IMAGE).is_none());

        let image_menu = for_clipboard_item(&image_item, 0);
        let ocr_item = find_item(&image_menu, id::CLIP_OCR).expect("image ocr action");
        assert_eq!(ocr_item.title, "Extract Text / QR (OCR)");
        assert_eq!(ocr_item.shortcut, "Ctrl+Shift+O");
        let translate_item =
            find_item(&image_menu, id::CLIP_TRANSLATE_IMAGE).expect("image translate action");
        assert_eq!(translate_item.title, "Translate Image (Lens)");
        assert_eq!(translate_item.shortcut, "Ctrl+Shift+T");

        let ids = item_ids(&image_menu);
        let copy_plain_pos = ids
            .iter()
            .position(|&x| x == id::CLIP_COPY_PLAIN)
            .expect("copy plain");
        let ocr_pos = ids.iter().position(|&x| x == id::CLIP_OCR).expect("ocr");
        let pin_pos = ids
            .iter()
            .position(|&x| x == id::CLIP_TOGGLE_PIN)
            .expect("pin");
        assert!(copy_plain_pos < ocr_pos && ocr_pos < pin_pos);
    }

    #[test]
    fn clipboard_menu_includes_edit_action_only_for_text_items() {
        let plain_item = ClipboardItem::text("hello world", None);
        let link_item = ClipboardItem::text("https://example.com/docs", None);
        let color_item = ClipboardItem::text("#3B82F6", None);
        let file_item = ClipboardItem::file("C:\\temp\\doc.pdf", None);
        let image_item = ClipboardItem::image("C:\\temp\\shot.png", None);

        for item in [&plain_item, &link_item, &color_item] {
            let menu = for_clipboard_item(item, 0);
            let edit = find_item(&menu, id::CLIP_EDIT).expect("text edit action");
            assert_eq!(edit.title, "Edit Entry…");
            assert_eq!(edit.section, "Edit");
            assert_eq!(edit.shortcut, "Ctrl+E");
            assert_eq!(edit.glyph, "✎");

            let ids = item_ids(&menu);
            let copy_plain_pos = ids
                .iter()
                .position(|&x| x == id::CLIP_COPY_PLAIN)
                .expect("copy plain");
            let edit_pos = ids.iter().position(|&x| x == id::CLIP_EDIT).expect("edit");
            let pin_pos = ids
                .iter()
                .position(|&x| x == id::CLIP_TOGGLE_PIN)
                .expect("pin");
            assert!(copy_plain_pos < edit_pos && edit_pos < pin_pos);
        }

        assert!(find_item(&for_clipboard_item(&file_item, 0), id::CLIP_EDIT).is_none());
        assert!(find_item(&for_clipboard_item(&image_item, 0), id::CLIP_EDIT).is_none());
    }

    #[test]
    fn color_history_menu_handles_empty_and_selected_entries() {
        let empty = for_color_history(None, PickerColorFormat::Hex);
        assert_eq!(item_ids(&empty), vec![id::COLOR_PICK_NEW]);
        assert_eq!(empty.items[0].shortcut, "↵");

        let entry = ColorHistoryEntry {
            hex: "#3B82F6".to_string(),
            r: 0x3b,
            g: 0x82,
            b: 0xf6,
            pinned: true,
            picked_at: 1_700_000_000,
        };
        let menu = for_color_history(Some(&entry), PickerColorFormat::Oklch);
        assert_eq!(
            item_ids(&menu),
            vec![
                id::COLOR_COPY_DEFAULT,
                id::COLOR_COPY_HEX,
                id::COLOR_COPY_RGB,
                id::COLOR_COPY_HSL,
                id::COLOR_COPY_OKLCH,
                id::COLOR_PICK_NEW,
                id::COLOR_TOGGLE_PIN,
                id::TOGGLE_DETAIL,
                id::COLOR_DELETE,
                id::COLOR_CLEAR_UNPINNED,
            ]
        );
        assert_eq!(
            find_item(&menu, id::COLOR_COPY_DEFAULT).map(|i| i.title.as_str()),
            Some("Copy OKLCH")
        );
        assert_eq!(
            find_item(&menu, id::COLOR_TOGGLE_PIN).map(|i| i.title.as_str()),
            Some("Unpin Color")
        );
        assert!(find_item(&menu, id::COLOR_DELETE).is_some_and(|i| i.destructive));
        assert!(find_item(&menu, id::COLOR_CLEAR_UNPINNED).is_some_and(|i| i.destructive));
    }

    #[test]
    fn ocr_preview_menu_returns_expected_actions_and_toggle_label() {
        let state = OcrPreviewState::from_texts(
            "Smart text".to_string(),
            "Raw\ntext".to_string(),
            tc_clipboard::OcrFormatMode::Smart,
            "en-US".to_string(),
        );
        let menu = for_ocr_preview(&state);
        assert_eq!(
            item_ids(&menu),
            vec![id::OCR_COPY, id::OCR_TOGGLE_MODE, id::OCR_CAPTURE_AGAIN]
        );
        assert_eq!(
            find_item(&menu, id::OCR_TOGGLE_MODE).map(|i| i.title.as_str()),
            Some("Switch to Raw")
        );
    }
}
