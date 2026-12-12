//! Tests for the clipboard model layer.
//!
//! Every case here is derived from upstream's own test files, and each test
//! names the upstream behaviour it pins. The expected values are read from
//! upstream's source or its tests, never computed from this port's
//! implementation.
//!
//! Upstream oracles:
//! - `Tests/clipboard-test.swift`
//! - `Tests/clipboard-search-test.swift`
//! - `Tests/paste-sequence-test.swift`
//! - `Tests/raycast-test.swift`

use crate::color::{ColorFormat, ColorValue};
use crate::file_kind::ClipboardFileKind;
use crate::filter::ClipboardFilter;
use crate::item::{classify, ClipboardItem, ItemKind, TextForm};
use crate::paste_sequence::PasteSequence;
use crate::policy::CapturePolicy;
use crate::raycast;
use crate::store::{ClipboardStore, MEMORY_WINDOW};
use tempfile::TempDir;

/// A scratch store, torn down afterwards.
fn store() -> (TempDir, ClipboardStore) {
    let directory = TempDir::new().expect("a scratch directory");
    let store = ClipboardStore::open(directory.path()).expect("the store opens");
    (directory, store)
}

/// The texts a query answers with, under a filter.
fn texts(store: &ClipboardStore, query: &str, filter: ClipboardFilter) -> Vec<String> {
    store
        .search(query, filter)
        .into_iter()
        .filter_map(|item| item.text)
        .collect()
}

/// The entry whose text is the given one.
fn item(store: &ClipboardStore, text: &str) -> ClipboardItem {
    store
        .items()
        .iter()
        .find(|item| item.text.as_deref() == Some(text))
        .cloned()
        .expect("the entry is listed")
}

// MARK: - The entry record and its kinds

#[test]
fn an_entry_holds_the_fields_upstream_records() {
    // Upstream `ClipboardItem`: the id, kind, text, image path, creation
    // time, source bundle ID and pin stamp.
    let entry = ClipboardItem::text("hello", Some("com.example.app".to_string()));
    assert_eq!(entry.kind, ItemKind::Text);
    assert_eq!(entry.text.as_deref(), Some("hello"));
    assert_eq!(entry.image_path, None);
    assert_eq!(entry.source_bundle_id.as_deref(), Some("com.example.app"));
    assert_eq!(entry.pinned_at, None);
    assert!(!entry.is_pinned());
    assert!(!entry.id.is_empty());
}

#[test]
fn a_text_entry_is_its_own_plain_text() {
    // Upstream `plainTextSkipsTheFile`: text is itself.
    assert_eq!(ClipboardItem::text("hi", None).plain_text(), Some("hi"));
}

#[test]
fn a_file_entry_is_its_own_plain_text() {
    // Upstream `plainTextSkipsTheFile`: a file is its path.
    assert_eq!(
        ClipboardItem::file("/a/b.pdf", None).plain_text(),
        Some("/a/b.pdf")
    );
}

#[test]
fn an_image_entry_has_no_plain_text() {
    // Upstream `plainTextSkipsTheFile`: an image has no plain text.
    assert_eq!(ClipboardItem::image("/a/b.png", None).plain_text(), None);
}

#[test]
fn only_an_image_offers_text_extraction() {
    // Upstream `offersTextExtraction`: a captured blob, or an image file,
    // never text and never a PDF.
    assert!(ClipboardItem::image("/tmp/shot.png", None).offers_text_extraction());
    assert!(!ClipboardItem::text("hello", None).offers_text_extraction());
    assert!(ClipboardItem::file("/Users/me/shot.png", None).offers_text_extraction());
    assert!(!ClipboardItem::file("/Users/me/notes.txt", None).offers_text_extraction());
    assert!(!ClipboardItem::file("/Users/me/report.pdf", None).offers_text_extraction());
}

#[test]
fn an_image_without_its_blob_does_not_offer_text_extraction() {
    // Upstream `offersTextExtraction`: an image entry without its blob does
    // not.
    let mut entry = ClipboardItem::image("/tmp/shot.png", None);
    entry.image_path = None;
    assert!(!entry.offers_text_extraction());
}

#[test]
fn a_file_entry_is_never_a_text_form() {
    // Upstream `filePathsAreNeverATextForm`: a path is not prose.
    let entry = ClipboardItem::file("/Users/me/apple.com/#FF5733.txt", None);
    assert_eq!(entry.text_form(), None);
    assert_eq!(entry.color_value(), None);
    assert!(!ClipboardFilter::Link.matches(&entry));
    assert!(!ClipboardFilter::Text.matches(&entry));
    assert!(ClipboardFilter::File.matches(&entry));
}

#[test]
fn an_image_entry_is_never_a_text_form() {
    // Upstream `textFormClassification`: an image has no text form.
    assert_eq!(ClipboardItem::image("/tmp/x.png", None).text_form(), None);
}

// MARK: - The file kinds

#[test]
fn a_file_kind_is_resolved_from_its_extension() {
    // Upstream `fileKindClassification`.
    assert_eq!(
        ClipboardFileKind::of("/a/b.mov", false),
        ClipboardFileKind::Movie
    );
    assert_eq!(
        ClipboardFileKind::of("/a/b.png", false),
        ClipboardFileKind::Image
    );
    assert_eq!(
        ClipboardFileKind::of("/a/b.pdf", false),
        ClipboardFileKind::Pdf
    );
    assert_eq!(
        ClipboardFileKind::of("/a/b.m4a", false),
        ClipboardFileKind::Audio
    );
}

#[test]
fn a_bare_name_is_not_a_folder() {
    // Upstream `fileKindClassification`: a bare name is not a folder.
    assert_eq!(
        ClipboardFileKind::of("/a/README", false),
        ClipboardFileKind::Other
    );
}

#[test]
fn a_directory_is_a_folder() {
    // Upstream `fileKindClassification`: a folder is one.
    assert_eq!(
        ClipboardFileKind::of("/a/b", true),
        ClipboardFileKind::Folder
    );
}

#[test]
fn only_a_movie_and_an_audio_are_playable() {
    // Upstream `ClipboardFileKind.isPlayable`.
    assert!(ClipboardFileKind::Movie.is_playable());
    assert!(ClipboardFileKind::Audio.is_playable());
    assert!(!ClipboardFileKind::Image.is_playable());
    assert!(!ClipboardFileKind::Pdf.is_playable());
    assert!(!ClipboardFileKind::Folder.is_playable());
    assert!(!ClipboardFileKind::Other.is_playable());
}

// MARK: - The text classification

#[test]
fn a_link_is_classified_as_a_link() {
    // Upstream `textFormClassification`: the links.
    for text in [
        "https://apple.com",
        "http://apple.com/path?q=1",
        "apple.com",
        "apple.com/store",
        "www.Apple.com",
        "vscode://file/tmp/x",
        "docs.google.com",
        "bit.ly/abc",
    ] {
        assert_eq!(classify(text), TextForm::Link, "{text} is a link");
    }
}

#[test]
fn an_address_is_classified_as_an_address() {
    // Upstream `textFormClassification`: the addresses.
    for text in [
        "hi@apple.com",
        "mailto:hi@apple.com",
        "first.last@mail.example.co.uk",
    ] {
        assert_eq!(classify(text), TextForm::Email, "{text} is an address");
    }
}

#[test]
fn a_filename_is_never_a_link() {
    // Upstream `textFormClassification`: extensions that collide with a real
    // TLD are the whole reason for the TLD set.
    for text in [
        "report.pdf",
        "index.html",
        "App.swift",
        "data.json",
        "Safari.app",
        "image.png",
        "hello world",
        "visit apple.com today",
        "3.14",
        "",
        "   ",
        "no-dot-at-all",
        "two@at@signs.com",
        "@apple.com",
        "hi@localhost",
        "line one\nline two",
    ] {
        assert_eq!(classify(text), TextForm::Plain, "{text} is plain text");
    }
}

#[test]
fn a_colour_is_its_own_form() {
    // Upstream `textFormClassification`: a colour is its own form, and beats
    // the prose branch even when written with spaces.
    for text in ["#FF5733", "#0f0", "rgb(255, 87, 51)", "hsl(11, 100%, 60%)"] {
        assert_eq!(classify(text), TextForm::Color, "{text} is a colour");
    }
}

#[test]
fn an_over_long_token_is_plain_by_definition() {
    // Upstream `textFormClassification`: past the scan cap, so a multi-MB
    // copy is never walked looking for a scheme.
    let text = format!("https://apple.com/{}", "a".repeat(4096));
    assert_eq!(classify(&text), TextForm::Plain);
}

// MARK: - The filter

#[test]
fn each_filter_returns_only_its_own_kind() {
    // Upstream `typeFilterSplitsTheHistory`.
    let (_directory, mut store) = store();
    store
        .add_text("just some prose", None)
        .expect("the text is recorded");
    store
        .add_text("https://apple.com", None)
        .expect("the text is recorded");
    store
        .add_text("hi@apple.com", None)
        .expect("the text is recorded");
    store
        .add_text("second.link.dev", None)
        .expect("the text is recorded");
    store
        .add_text("#FF5733", None)
        .expect("the text is recorded");
    store
        .add_text("rgb(0 255 0 / 0.5)", None)
        .expect("the text is recorded");

    assert_eq!(texts(&store, "", ClipboardFilter::All).len(), 6);
    assert_eq!(
        texts(&store, "", ClipboardFilter::Text),
        vec!["just some prose"]
    );
    assert_eq!(
        texts(&store, "", ClipboardFilter::Color),
        vec!["rgb(0 255 0 / 0.5)", "#FF5733"]
    );
    assert_eq!(
        texts(&store, "", ClipboardFilter::Link),
        vec!["second.link.dev", "https://apple.com"]
    );
    assert_eq!(
        texts(&store, "", ClipboardFilter::Email),
        vec!["hi@apple.com"]
    );
    assert!(texts(&store, "", ClipboardFilter::Image).is_empty());
}

#[test]
fn a_pinned_link_leads_its_filtered_block() {
    // Upstream `typeFilterSplitsTheHistory`: a pinned link leads its filtered
    // block.
    let (_directory, mut store) = store();
    store
        .add_text("https://apple.com", None)
        .expect("the text is recorded");
    store
        .add_text("second.link.dev", None)
        .expect("the text is recorded");
    store
        .toggle_pinned(&item(&store, "https://apple.com"))
        .expect("the pin is set");

    assert_eq!(
        texts(&store, "", ClipboardFilter::Link),
        vec!["https://apple.com", "second.link.dev"]
    );
}

#[test]
fn the_filter_joins_the_search_memo() {
    // Upstream `typeFilterJoinsTheSearchMemo`: the same query under another
    // filter is not served from the wider memo.
    let (_directory, mut store) = store();
    store
        .add_text("shared token prose", None)
        .expect("the text is recorded");
    store
        .add_text("shared-token.com", None)
        .expect("the text is recorded");

    assert_eq!(store.search("shared", ClipboardFilter::All).len(), 2);
    assert_eq!(
        texts(&store, "shared", ClipboardFilter::Link),
        vec!["shared-token.com"]
    );
    assert_eq!(
        texts(&store, "shared", ClipboardFilter::Text),
        vec!["shared token prose"]
    );
    assert_eq!(store.search("shared", ClipboardFilter::All).len(), 2);
}

// MARK: - The store's rules

#[test]
fn a_repeated_copy_is_not_recorded_twice() {
    // Upstream `ClipboardStore.addText`: a copy of the text that is already
    // the newest entry is a repeat of the same ⌘C.
    let (_directory, mut store) = store();
    store.add_text("hello", None).expect("the text is recorded");
    store
        .add_text("hello", None)
        .expect("the repeat is dropped");
    assert_eq!(store.items().len(), 1);

    store.add_text("world", None).expect("the text is recorded");
    store.add_text("hello", None).expect("the text is recorded");
    assert_eq!(store.items().len(), 3);
}

#[test]
fn a_repeated_single_file_is_not_recorded_twice() {
    // Upstream `ClipboardStore.addFiles`: only a single file can be a ⌘C
    // repeat, which is the case `addText` also guards.
    let (_directory, mut store) = store();
    store
        .add_files(&["/tmp/c.pdf".to_string()], None)
        .expect("the file is recorded");
    store
        .add_files(&["/tmp/c.pdf".to_string()], None)
        .expect("the repeat is dropped");
    assert_eq!(store.items().len(), 1);
}

#[test]
fn a_multi_file_copy_makes_one_row_each() {
    // Upstream `multiFileCopyMakesOneRowEach`: three files make three rows,
    // and the reader inserts them newest-last.
    let (_directory, mut store) = store();
    store
        .add_files(
            &[
                "/tmp/a.png".to_string(),
                "/tmp/b.mov".to_string(),
                "/tmp/c.pdf".to_string(),
            ],
            None,
        )
        .expect("the files are recorded");
    assert_eq!(store.items().len(), 3);
    let paths: Vec<&str> = store
        .items()
        .iter()
        .filter_map(|entry| entry.file_path())
        .collect();
    assert_eq!(paths, vec!["/tmp/c.pdf", "/tmp/b.mov", "/tmp/a.png"]);
}

#[test]
fn the_history_is_ordered_newest_first() {
    // Upstream's store keeps `items` newest-first.
    let (_directory, mut store) = store();
    store.add_text("first", None).expect("the text is recorded");
    store
        .add_text("second", None)
        .expect("the text is recorded");
    store.add_text("third", None).expect("the text is recorded");
    assert_eq!(
        texts(&store, "", ClipboardFilter::All),
        vec!["third", "second", "first"]
    );
}

#[test]
fn pins_stack_in_pin_order() {
    // Upstream `pinOrder`: pins hold pin order, not the recency order they
    // had in the history.
    let (_directory, mut store) = store();
    store
        .add_text("oldest", None)
        .expect("the text is recorded");
    store
        .add_text("middle", None)
        .expect("the text is recorded");
    store
        .add_text("newest", None)
        .expect("the text is recorded");

    store
        .toggle_pinned(&item(&store, "oldest"))
        .expect("the pin is set");
    assert_eq!(
        texts(&store, "", ClipboardFilter::All),
        vec!["oldest", "newest", "middle"]
    );

    store
        .toggle_pinned(&item(&store, "middle"))
        .expect("the pin is set");
    assert_eq!(
        texts(&store, "", ClipboardFilter::All),
        vec!["oldest", "middle", "newest"]
    );

    store
        .toggle_pinned(&item(&store, "newest"))
        .expect("the pin is set");
    assert_eq!(
        texts(&store, "", ClipboardFilter::All),
        vec!["oldest", "middle", "newest"]
    );
}

#[test]
fn unpinning_rejoins_as_the_newest_entry() {
    // Upstream `unpinRejoinsAsNewest`: an unpinned row leads the history and
    // the row is re-recencied.
    let (_directory, mut store) = store();
    store.add_text("a", None).expect("the text is recorded");
    store.add_text("b", None).expect("the text is recorded");
    store.add_text("c", None).expect("the text is recorded");
    let before = item(&store, "a").created_at;

    store
        .toggle_pinned(&item(&store, "a"))
        .expect("the pin is set");
    store
        .toggle_pinned(&item(&store, "a"))
        .expect("the pin is cleared");

    assert_eq!(texts(&store, "", ClipboardFilter::All), vec!["a", "c", "b"]);
    assert!(!item(&store, "a").is_pinned());
    assert!(item(&store, "a").created_at > before);
}

#[test]
fn promoting_leaves_a_pinned_row_in_place() {
    // Upstream `pasteLeavesPinsAlone`: a pinned row holds its place, and an
    // unpinned row still promotes to the head of the history.
    let (_directory, mut store) = store();
    store.add_text("one", None).expect("the text is recorded");
    store.add_text("two", None).expect("the text is recorded");
    store
        .toggle_pinned(&item(&store, "one"))
        .expect("the pin is set");
    store
        .toggle_pinned(&item(&store, "two"))
        .expect("the pin is set");
    let stamp = item(&store, "one").created_at;

    store
        .promote(&item(&store, "one"))
        .expect("the promotion is recorded");

    assert_eq!(texts(&store, "", ClipboardFilter::All), vec!["one", "two"]);
    assert_eq!(item(&store, "one").created_at, stamp);

    store.add_text("three", None).expect("the text is recorded");
    store.add_text("four", None).expect("the text is recorded");
    store
        .promote(&item(&store, "three"))
        .expect("the promotion is recorded");
    assert_eq!(
        texts(&store, "", ClipboardFilter::All),
        vec!["one", "two", "three", "four"]
    );
}

#[test]
fn an_edit_keeps_the_entry_where_it_was() {
    // Upstream `editRewritesInPlace`: an edit keeps the entry's id, its pin
    // and its place; the old text is no longer found.
    let (_directory, mut store) = store();
    store
        .add_text("first draft", None)
        .expect("the text is recorded");
    store
        .add_text("pinned draft", None)
        .expect("the text is recorded");
    store
        .add_text("newest", None)
        .expect("the text is recorded");
    store
        .toggle_pinned(&item(&store, "pinned draft"))
        .expect("the pin is set");
    let original = item(&store, "first draft");

    let edited = store
        .update_text("final copy", &original)
        .expect("the edit is saved")
        .expect("the entry is edited");
    assert_eq!(edited.id, original.id);
    assert_eq!(
        texts(&store, "", ClipboardFilter::All),
        vec!["pinned draft", "newest", "final copy"]
    );
    assert_eq!(
        texts(&store, "draft", ClipboardFilter::All),
        vec!["pinned draft"]
    );
    assert_eq!(
        store
            .search("final", ClipboardFilter::All)
            .iter()
            .map(|entry| entry.id.clone())
            .collect::<Vec<_>>(),
        vec![original.id.clone()]
    );
}

#[test]
fn an_edit_keeps_the_pin() {
    // Upstream `editRewritesInPlace`: an edit keeps the pin.
    let (_directory, mut store) = store();
    store
        .add_text("pinned draft", None)
        .expect("the text is recorded");
    store
        .toggle_pinned(&item(&store, "pinned draft"))
        .expect("the pin is set");
    store
        .update_text("pinned final", &item(&store, "pinned draft"))
        .expect("the edit is saved");
    assert!(item(&store, "pinned final").is_pinned());
}

#[test]
fn a_deleted_entry_cannot_be_edited() {
    // Upstream `editRewritesInPlace`: a deleted entry cannot be edited and
    // does not come back.
    let (_directory, mut store) = store();
    store
        .add_text("newest", None)
        .expect("the text is recorded");
    let deleted = item(&store, "newest");
    store.remove(&deleted).expect("the entry is removed");
    assert_eq!(
        store
            .update_text("ghost", &deleted)
            .expect("the edit is answered"),
        None
    );
    assert!(!texts(&store, "", ClipboardFilter::All).contains(&"ghost".to_string()));
}

#[test]
fn only_a_text_entry_is_editable() {
    // Upstream `editRewritesInPlace`: only a text entry is editable.
    let (_directory, mut store) = store();
    let image = ClipboardItem::image("/tmp/shot.png", None);
    assert_eq!(
        store
            .update_text("caption", &image)
            .expect("the edit is answered"),
        None
    );
}

#[test]
fn an_edit_is_held_to_the_capture_limit() {
    // Upstream `editHonoursTheCaptureLimit`: an edit at the limit saves, and
    // one past it is refused with its length.
    let (_directory, mut store) = store();
    store.add_text("short", None).expect("the text is recorded");
    let longest = "a".repeat(32_000);
    assert!(store.update_text(&longest, &item(&store, "short")).is_ok());
    assert_eq!(
        store.update_text(&format!("{longest}a"), &item(&store, &longest)),
        Err(crate::UpdateError::TooLong)
    );
    assert_eq!(texts(&store, "", ClipboardFilter::All), vec![longest]);
}

#[test]
fn pins_outlive_a_cleared_history() {
    // Upstream `persistence`: Clear History spares the pin.
    let (_directory, mut store) = store();
    store.add_text("first", None).expect("the text is recorded");
    store
        .add_text("second", None)
        .expect("the text is recorded");
    store.add_text("third", None).expect("the text is recorded");
    store
        .toggle_pinned(&item(&store, "third"))
        .expect("the pin is set");
    store
        .toggle_pinned(&item(&store, "first"))
        .expect("the pin is set");

    store.clear_all().expect("the history is cleared");
    // The pins survive, in pin order: the oldest pin leads.
    assert_eq!(
        texts(&store, "", ClipboardFilter::All),
        vec!["third", "first"]
    );
}

#[test]
fn the_pin_order_is_restored_from_disk() {
    // Upstream `persistence`: pin order is restored from disk, not recomputed
    // from recency.
    let (directory, mut store) = store();
    store.add_text("first", None).expect("the text is recorded");
    store
        .add_text("second", None)
        .expect("the text is recorded");
    store.add_text("third", None).expect("the text is recorded");
    store
        .toggle_pinned(&item(&store, "third"))
        .expect("the pin is set");
    store
        .toggle_pinned(&item(&store, "first"))
        .expect("the pin is set");

    let mut reopened = ClipboardStore::open(directory.path()).expect("the store reopens");
    reopened.load().expect("the history is read");
    assert_eq!(
        texts(&reopened, "", ClipboardFilter::All),
        vec!["third", "first", "second"]
    );

    reopened
        .toggle_pinned(&item(&reopened, "third"))
        .expect("the pin is cleared");
    assert_eq!(
        texts(&reopened, "", ClipboardFilter::All),
        vec!["first", "third", "second"]
    );
}

#[test]
fn a_referenced_file_outlives_its_row() {
    // Upstream `referencedFilesOutliveTheirRows`: removing a row leaves the
    // referenced file on disk, and so does a retention cut.
    let (directory, mut store) = store();
    let outside = directory.path().join("original.txt");
    std::fs::write(&outside, b"keep me").expect("the file is written");

    store
        .add_files(&[outside.to_string_lossy().to_string()], None)
        .expect("the file is recorded");
    store
        .remove(&store.items()[0].clone())
        .expect("the row is removed");
    assert!(outside.exists());

    store
        .add_files(&[outside.to_string_lossy().to_string()], None)
        .expect("the file is recorded");
    store.set_max_age(-1);
    store.enforce_limits().expect("the retention cut runs");
    assert!(store.items().is_empty());
    assert!(outside.exists());
}

#[test]
fn the_resident_window_is_capped() {
    // Upstream `fileBatchesRespectTheMemoryWindow`: the resident window holds
    // back some of the history, and trimming removes the oldest unpinned rows
    // while the trimmed rows remain searchable on disk.
    let (_directory, mut store) = store();
    for index in 0..1000 {
        store
            .add_text(&format!("entry {index}"), None)
            .expect("the text is recorded");
    }
    assert_eq!(store.items().len(), MEMORY_WINDOW);

    let pinned = item(&store, "entry 0");
    store.toggle_pinned(&pinned).expect("the pin is set");

    for batch in 0..3 {
        let paths: Vec<String> = (0..32)
            .map(|index| format!("/Users/me/batch-{batch}-{index}.txt"))
            .collect();
        store
            .add_files(&paths, None)
            .expect("the files are recorded");
        assert_eq!(store.items().len(), MEMORY_WINDOW + 1);
        assert_eq!(
            store
                .items()
                .iter()
                .filter(|entry| !entry.is_pinned())
                .count(),
            MEMORY_WINDOW
        );
        // The entire new batch stays in recency order.
        let batch_paths: Vec<&str> = store
            .items()
            .iter()
            .take(paths.len())
            .filter_map(|entry| entry.file_path())
            .collect();
        let expected: Vec<&str> = paths.iter().rev().map(String::as_str).collect();
        assert_eq!(batch_paths, expected);
        // Trimming preserves the oldest pin.
        assert!(store
            .items()
            .iter()
            .any(|entry| entry.id == pinned.id && entry.is_pinned()));
    }
    // Trimming removes the oldest unpinned rows: ninety-five of them went, so
    // "entry 1" through "entry 95" are gone from the window.
    assert_eq!(
        store
            .items()
            .iter()
            .rev()
            .find(|entry| !entry.is_pinned())
            .and_then(|entry| entry.text.clone()),
        Some("entry 96".to_string())
    );
    // Trimmed rows remain searchable on disk.
    assert!(store
        .search("entry 1", ClipboardFilter::Text)
        .iter()
        .any(|entry| entry.text.as_deref() == Some("entry 1")));
}

#[test]
fn an_export_sees_past_the_memory_window() {
    // Upstream `exportSeesPastTheMemoryWindow`: the export streams every row,
    // not just the window.
    let (_directory, mut store) = store();
    let total = 1_200;
    // Upstream dates the entries relative to now, so the retention cut keeps
    // them all.
    let now = crate::store::now_millis();
    let entries: Vec<ClipboardItem> = (0..total)
        .map(|index| {
            let mut entry = ClipboardItem::text(format!("entry {index}"), None);
            entry.created_at = now - (total - index) as i64 * 1000;
            entry
        })
        .collect();
    store
        .import_entries(&entries)
        .expect("the entries are imported");
    assert!(store.items().len() < total);

    let mut streamed = 0usize;
    let mut seen = std::collections::HashSet::new();
    store
        .for_each_stored_item(|entry| {
            streamed += 1;
            if let Some(text) = &entry.text {
                seen.insert(text.clone());
            }
        })
        .expect("the export runs");
    assert_eq!(streamed, total);
    assert_eq!(seen.len(), total);
}

#[test]
fn an_imported_file_arrives_once_per_path() {
    // Upstream `importedFilesArriveOncePerPath`: two distinct paths import as
    // two rows, and re-importing one adds nothing.
    let (_directory, mut store) = store();
    let now = crate::store::now_millis();
    let mut one = ClipboardItem::file("/tmp/one.pdf", None);
    one.created_at = now - 1000;
    let mut two = ClipboardItem::file("/tmp/two.pdf", None);
    two.created_at = now;

    assert_eq!(
        store
            .import_entries(&[one.clone(), two])
            .expect("the import runs"),
        2
    );
    assert_eq!(store.import_entries(&[one]).expect("the import runs"), 0);
    assert!(store.items().iter().all(|entry| entry.image_path.is_none()));
}

#[test]
fn a_file_entry_is_found_by_name_and_by_folder() {
    // Upstream `fileEntriesAreFoundByNameAndFolder`: the path lives in the
    // text, so the entry is found by name, by folder and by the sub-trigram
    // fallback.
    let (_directory, mut store) = store();
    store
        .add_files(
            &["/Users/me/Downloads/Quarterly Report.pdf".to_string()],
            None,
        )
        .expect("the file is recorded");
    assert_eq!(store.search("report", ClipboardFilter::All).len(), 1);
    assert_eq!(store.search("downloads", ClipboardFilter::All).len(), 1);
    assert_eq!(store.search("re", ClipboardFilter::All).len(), 1);
}

#[test]
fn a_pinned_match_leads_a_filtered_search() {
    // Upstream `pinsLeadFilteredSearches`: the pinned match leads the results
    // even when the index's limit cannot reach it, and it is not duplicated.
    let (_directory, mut store) = store();
    let mut seed: Vec<ClipboardItem> = Vec::new();
    // The pinned hit is the oldest of 260 matches; the index stops at 200.
    let now = crate::store::now_millis();
    let mut pinned = ClipboardItem::text("needle in the haystack", None);
    pinned.created_at = now - 260_000;
    seed.push(pinned);
    for index in 1..=259 {
        let mut filler = ClipboardItem::text(format!("haystack filler {index}"), None);
        filler.created_at = now - (260 - index) as i64 * 1000;
        seed.push(filler);
    }
    store
        .import_entries(&seed)
        .expect("the entries are imported");
    store
        .toggle_pinned(&item(&store, "needle in the haystack"))
        .expect("the pin is set");

    let results = store.search("haystack", ClipboardFilter::All);
    assert_eq!(
        results.first().and_then(|entry| entry.text.clone()),
        Some("needle in the haystack".to_string())
    );
    assert_eq!(results.iter().filter(|entry| entry.is_pinned()).count(), 1);
    // The pinned block plus the index's own answers.
    assert!(results.len() > 200);
}

#[test]
fn a_reset_passes_the_pins_for_the_newest_clip() {
    // Upstream `landingSkipsThePins`.
    let (_directory, mut store) = store();
    store
        .add_text("alpha one", None)
        .expect("the text is recorded");
    store
        .add_text("beta two", None)
        .expect("the text is recorded");
    store
        .add_text("https://example.com", None)
        .expect("the text is recorded");
    store
        .add_text("beta three", None)
        .expect("the text is recorded");
    assert_eq!(store.landing_index("", ClipboardFilter::All), 0);

    store
        .toggle_pinned(&item(&store, "alpha one"))
        .expect("the pin is set");
    store
        .toggle_pinned(&item(&store, "beta two"))
        .expect("the pin is set");
    let landing = store.landing_index("", ClipboardFilter::All);
    assert_eq!(landing, 2);
    assert_eq!(
        store.search("", ClipboardFilter::All)[landing].text.clone(),
        Some("beta three".to_string())
    );
    assert_eq!(store.landing_index("  ", ClipboardFilter::All), 2);
    assert_eq!(store.landing_index("beta", ClipboardFilter::All), 0);
}

#[test]
fn a_pinned_slot_maps_to_the_visible_pinned_row() {
    // Upstream `pinnedSlotResolutionUsesVisiblePins`: slot picks are taken
    // from the visible pinned block after the query and filter.
    let (_directory, mut store) = store();
    store
        .add_text("alpha one", None)
        .expect("the text is recorded");
    store
        .add_text("beta two", None)
        .expect("the text is recorded");
    store
        .add_text("beta three", None)
        .expect("the text is recorded");
    store
        .add_text("plain text", None)
        .expect("the text is recorded");

    store
        .toggle_pinned(&item(&store, "alpha one"))
        .expect("the pin is set");
    store
        .toggle_pinned(&item(&store, "beta two"))
        .expect("the pin is set");
    store
        .toggle_pinned(&item(&store, "beta three"))
        .expect("the pin is set");

    assert_eq!(
        store
            .pinned_item(0, "", ClipboardFilter::All)
            .and_then(|entry| entry.text),
        Some("alpha one".to_string())
    );
    assert_eq!(
        store
            .pinned_item(1, "", ClipboardFilter::All)
            .and_then(|entry| entry.text),
        Some("beta two".to_string())
    );
    assert!(store.pinned_item(3, "", ClipboardFilter::All).is_none());
    assert_eq!(
        store
            .pinned_item(0, "beta", ClipboardFilter::All)
            .and_then(|entry| entry.text),
        Some("beta two".to_string())
    );
    assert_eq!(
        store
            .pinned_item(1, "beta", ClipboardFilter::All)
            .and_then(|entry| entry.text),
        Some("beta three".to_string())
    );
    assert!(store.pinned_item(2, "beta", ClipboardFilter::All).is_none());
    assert!(store.pinned_item(0, "", ClipboardFilter::Link).is_none());
}

// MARK: - The search

#[test]
fn a_search_finds_the_rows_past_the_window() {
    // Upstream `editReachesPastTheMemoryWindow`: the oldest entry is found
    // past the window.
    let (_directory, mut store) = store();
    let total = 1_200;
    // Upstream dates the entries relative to now, so the retention cut keeps
    // them all.
    let now = crate::store::now_millis();
    let entries: Vec<ClipboardItem> = (0..total)
        .map(|index| {
            let mut entry = ClipboardItem::text(format!("entry {index}"), None);
            entry.created_at = now - (total - index) as i64 * 1000;
            entry
        })
        .collect();
    store
        .import_entries(&entries)
        .expect("the entries are imported");

    let oldest = store
        .search("entry 0", ClipboardFilter::All)
        .first()
        .cloned()
        .expect("the oldest entry is found past the window");
    assert!(!store.items().iter().any(|entry| entry.id == oldest.id));
}

#[test]
fn a_search_matches_case_insensitively() {
    // Upstream's search compares against `localizedCaseInsensitiveContains`.
    let (_directory, mut store) = store();
    store
        .add_text("Common alphabet", None)
        .expect("the text is recorded");
    assert_eq!(store.search("COMMON", ClipboardFilter::All).len(), 1);
    assert_eq!(store.search("common", ClipboardFilter::All).len(), 1);
    assert_eq!(store.search("absent-value", ClipboardFilter::All).len(), 0);
}

#[test]
fn an_empty_query_answers_with_the_whole_window() {
    // Upstream's search: an empty query is the ordered history.
    let (_directory, mut store) = store();
    store.add_text("alpha", None).expect("the text is recorded");
    store.add_text("beta", None).expect("the text is recorded");
    assert_eq!(
        texts(&store, "", ClipboardFilter::All),
        vec!["beta", "alpha"]
    );
    assert_eq!(
        texts(&store, " ", ClipboardFilter::All),
        vec!["beta", "alpha"]
    );
}

// MARK: - The colours

/// Whether two colours agree to a channel.
///
/// Upstream `near(_:_:matchingAlpha:)`: 8-bit channels are what every
/// notation states, so agreement to a channel is agreement. The alpha is
/// only compared when the two spellings agree about carrying one, because an
/// alpha-free notation is an opaque spelling by design.
fn near(left: &ColorValue, right: &ColorValue) -> bool {
    near_matching(left, right, left.has_alpha() == right.has_alpha())
}

/// Whether two colours agree, comparing the alpha only when asked.
fn near_matching(left: &ColorValue, right: &ColorValue, matching_alpha: bool) -> bool {
    let mut channels = vec![
        (left.red, right.red),
        (left.green, right.green),
        (left.blue, right.blue),
    ];
    if matching_alpha {
        channels.push((left.alpha, right.alpha));
    }
    channels.iter().all(|(a, b)| (a - b).abs() < 1.0 / 255.0)
}

#[test]
fn every_colour_notation_parses_to_its_components() {
    // Upstream `colorParsing`: every notation the parser accepts.
    let cases: [(String, ColorValue); 10] = [
        (
            "#FF5733".to_string(),
            ColorValue::new(1.0, 87.0 / 255.0, 51.0 / 255.0, 1.0),
        ),
        // Shorthand doubles each digit rather than padding it with a zero.
        ("#0f0".to_string(), ColorValue::new(0.0, 1.0, 0.0, 1.0)),
        (
            "#0f08".to_string(),
            ColorValue::new(0.0, 1.0, 0.0, 136.0 / 255.0),
        ),
        (
            "rgb(255, 87, 51)".to_string(),
            ColorValue::new(1.0, 87.0 / 255.0, 51.0 / 255.0, 1.0),
        ),
        (
            "rgb(0 255 0 / 0.5)".to_string(),
            ColorValue::new(0.0, 1.0, 0.0, 0.5),
        ),
        (
            "rgba(255,87,51,0.5)".to_string(),
            ColorValue::new(1.0, 87.0 / 255.0, 51.0 / 255.0, 0.5),
        ),
        (
            "hsl(120, 100%, 50%)".to_string(),
            ColorValue::new(0.0, 1.0, 0.0, 1.0),
        ),
        (
            "hsl(10.6deg 100% 60%)".to_string(),
            ColorValue::new(1.0, 87.0 / 255.0, 51.0 / 255.0, 1.0),
        ),
        // The notation a colour picker hands an extension, and its
        // percentage chroma.
        (
            "oklch(62.7955% 0.257683 29.2338)".to_string(),
            ColorValue::new(1.0, 0.0, 0.0, 1.0),
        ),
        (
            "oklch(0.627955 64.42% 29.2338deg / 0.5)".to_string(),
            ColorValue::new(1.0, 0.0, 0.0, 0.5),
        ),
    ];
    for (text, expected) in cases {
        let parsed = ColorValue::parse(&text).unwrap_or_else(|| panic!("{text} parses"));
        assert!(
            near(&parsed, &expected),
            "{text} resolves to its components"
        );
    }
}

#[test]
fn a_colour_that_is_not_one_is_rejected() {
    // Upstream `colorParsing`: the near-misses it must reject.
    for text in [
        "#FF5733 and more",
        "rgb(255, 87, 51) plus",
        "(255, 87, 51)",
        "#",
        "rgb",
    ] {
        assert!(ColorValue::parse(text).is_none(), "{text} is not a colour");
    }
}

#[test]
fn a_malformed_colour_is_rejected() {
    // Upstream `colorParsing`: a hex-shaped word and a malformed digit count
    // must never read as a colour.
    for text in [
        "#GGGGGG",
        "#12345",
        "report.pdf",
        "rgb(1, 2)",
        "rgb(1, 2, 3",
        "hsl(1, 2, 3, 4, 5)",
        "cmyk(0, 1, 1, 0)",
        "255, 87, 51",
        // Non-finite literals parse as doubles, and every notation ends in an
        // integer conversion.
        "rgb(nan, 0, 0)",
        "hsl(inf, 100%, 50%)",
        "rgb(1e400, 0, 0)",
        "rgba(0, 0, 0, nan)",
        // CSS writes an HSL channel as a percentage; `100` would otherwise
        // clamp to white.
        "hsl(120, 100, 50)",
        "hsl(120 100 50)",
        "hsla(120, 100, 50, 1)",
        // An argument list is counted, so a hole in it is malformed rather
        // than dropped.
        "rgb(255,,87,51)",
        "rgb(255,87,51,)",
        "rgb(255, 87)",
        "rgb()",
        "rgb(1,2,3,4,5)",
        // The spellings never mix, so a comma body may not also carry a slash.
        "rgb(1/2, 3, 4)",
        "rgb(255, 87, 51 / 0.5)",
        "rgb(0 255 0 / 0.5 / 1)",
        "rgb(/0.5)",
        // Each side of the slash is counted: flattening reads an alpha as a
        // blue channel.
        "rgb(0 255 / 0.5)",
        "hsl(120 100% / 50%)",
        "rgb(0 / 255 0)",
        "rgb(0 255 0 0)",
        // A double reads Swift literals CSS never writes, and a hex digit
        // reads the fullwidth forms.
        "rgb(0x10, 0, 0)",
        "rgb(1e2, 0, 0)",
        "rgb(+255, 0, 0)",
        "\u{ff46}\u{ff46}\u{ff46}",
    ] {
        assert!(ColorValue::parse(text).is_none(), "{text} is not a colour");
    }
}

#[test]
fn an_alpha_is_optional_in_both_spellings() {
    // Upstream `colorParsing`: `rgba()` is an alias of `rgb()` under CSS
    // Color 4, so alpha is optional in both.
    for text in [
        "rgba(255, 87, 51)",
        "rgb(255, 87, 51, 0.5)",
        "hsla(120, 100%, 50%)",
        "hsl(120, 100%, 50%, 0.5)",
        "hsl(120, 100%, 50%, 50%)",
        "rgb(0 255 0)",
        // CSS treats every whitespace alike, and a copied declaration spans
        // lines.
        "rgb(255,\n87,\n51)",
        "rgb(0\n255\n0)",
    ] {
        assert!(ColorValue::parse(text).is_some(), "{text} is a colour");
    }
}

#[test]
fn an_almost_white_colour_states_a_value_rather_than_trapping() {
    // Upstream `colorParsing`: rounding leaves a chroma of ~1e-16 at a
    // lightness of 1, whose saturation divisor is 0.
    let almost_white = ColorValue::parse("rgb(100%, 100%, 99.99999999999999%)")
        .expect("an almost-white colour parses");
    assert!(ColorFormat::offered(&almost_white)
        .iter()
        .all(|format| !format.string(&almost_white).is_empty()));
    assert!(almost_white.hsl().saturation.is_finite());
}

#[test]
fn a_four_digit_shorthand_doubles_its_alpha_digit() {
    // Upstream `colorParsing`: the four-digit shorthand doubles its alpha
    // digit like the three-digit form doubles the rest.
    let parsed = ColorValue::parse("#0f0f").expect("the colour parses");
    assert_eq!(ColorFormat::HexWithAlpha.string(&parsed), "#00FF00FF");
}

#[test]
fn an_alpha_that_rounds_back_to_opaque_is_opaque() {
    // Upstream `colorParsing`: an alpha that rounds back to opaque is opaque,
    // so no alpha row is offered.
    let parsed = ColorValue::parse("#000000FF").expect("the colour parses");
    assert!(!parsed.has_alpha());
}

#[test]
fn the_hsl_conversion_round_trips() {
    // Upstream `colorParsing`: the two directions of the HSL conversion must
    // agree, or a copied value drifts.
    let original = ColorValue::new(0.2, 0.6, 0.9, 1.0);
    let hsl = original.hsl();
    let back = ColorValue::from_hsl(hsl.hue, hsl.saturation, hsl.lightness, 1.0);
    assert!(near(&back, &original));
}

#[test]
fn a_colour_is_written_in_each_notation() {
    // Upstream `colorFormatting`: the exact strings a colour card shows.
    let color = ColorValue::parse("#FF5733").expect("the fixture parses");
    assert_eq!(ColorFormat::Hex.string(&color), "#FF5733");
    assert_eq!(ColorFormat::Rgba.string(&color), "rgba(255, 87, 51, 1)");
    assert_eq!(ColorFormat::Hsl.string(&color), "hsl(10.6deg, 100%, 60%)");
    assert_eq!(ColorFormat::Oklch.string(&color), "oklch(68% 0.21 33.7deg)");
    assert!(!ColorFormat::offered(&color).contains(&ColorFormat::HslWithAlpha));
}

#[test]
fn a_translucent_colour_is_offered_every_notation() {
    // Upstream `colorFormatting`: a colour with alpha is offered every
    // notation, and alpha is the fourth hex channel.
    let translucent = ColorValue::parse("rgba(255, 87, 51, 0.5)").expect("the fixture parses");
    assert_eq!(
        ColorFormat::offered(&translucent).len(),
        ColorFormat::ALL.len()
    );
    assert_eq!(ColorFormat::HexWithAlpha.string(&translucent), "#FF573380");
    assert_eq!(
        ColorFormat::primary(&translucent),
        ColorFormat::HexWithAlpha
    );
    assert_eq!(ColorFormat::primary(&color_opaque()), ColorFormat::Hex);
}

/// The opaque colour upstream's formatting test uses.
fn color_opaque() -> ColorValue {
    ColorValue::parse("#FF5733").expect("the fixture parses")
}

#[test]
fn a_neutral_colour_has_no_hue() {
    // Upstream `colorSpaceConversions`: a neutral has no hue, and `atan2` over
    // two rounding errors would still name one.
    let grey = ColorValue::parse("#DDDDDD").expect("the fixture parses");
    assert_eq!(ColorFormat::Oklch.string(&grey), "oklch(89.8% 0 0deg)");
}

#[test]
fn a_slash_carries_alpha_and_an_opaque_colour_states_none() {
    // Upstream `colorSpaceConversions`: the CSS4 spellings carry alpha behind
    // a slash, and say nothing when there is none.
    let translucent = ColorValue::parse("rgba(0, 255, 0, 0.5)").expect("the fixture parses");
    assert_eq!(
        ColorFormat::Oklch.string(&translucent),
        "oklch(86.6% 0.295 142.5deg / 0.5)"
    );
    let orange = ColorValue::parse("#FF5733").expect("the fixture parses");
    assert_eq!(
        ColorFormat::Oklch.string(&orange),
        "oklch(68% 0.21 33.7deg)"
    );
    assert_eq!(
        ColorFormat::offered(&orange).len(),
        ColorFormat::ALL.len() - 2
    );
}

#[test]
fn every_offered_notation_re_parses_to_its_own_colour() {
    // Upstream `colorFormatsRoundTrip`: one sweep for loss and lost alpha.
    let mut checked = 0usize;
    for red in (0..=255).step_by(17) {
        for green in (0..=255).step_by(29) {
            for blue in (0..=255).step_by(43) {
                for alpha in [255, 128] {
                    let color = ColorValue::new(
                        f64::from(red) / 255.0,
                        f64::from(green) / 255.0,
                        f64::from(blue) / 255.0,
                        f64::from(alpha) / 255.0,
                    );
                    for format in ColorFormat::offered(&color) {
                        // `oklch()` re-parses, but states too few digits to land
                        // on a channel.
                        if format == ColorFormat::Oklch {
                            continue;
                        }
                        let text = format.string(&color);
                        let back =
                            ColorValue::parse(&text).unwrap_or_else(|| panic!("{text} re-parses"));
                        assert!(near(&back, &color), "{text} states the colour it came from");
                        checked += 1;
                    }
                }
            }
        }
    }
    assert!(checked > 500, "the sweep actually covered the notations");
}

// MARK: - The paste sequence

/// The history upstream's paste-sequence test walks.
fn walk_history() -> Vec<ClipboardItem> {
    vec![
        ClipboardItem::text("newest", None),
        ClipboardItem::image("/scratch/shot.png", None),
        ClipboardItem::text("middle", None),
        ClipboardItem::file("/scratch/report.pdf", None),
        ClipboardItem::text("oldest", None),
    ]
}

/// The start of upstream's paste-sequence test clock.
const START: i64 = 0;

/// Every entry the walk pastes from a live history.
fn pasted(sequence: &mut PasteSequence, live: &[ClipboardItem]) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(entry) = sequence.next(live) {
        out.push(entry.id);
    }
    out
}

/// A fresh walk over the given history.
fn fresh_sequence(history: &[ClipboardItem]) -> PasteSequence {
    PasteSequence::new(history, 1, START)
}

#[test]
fn the_walk_pastes_every_kind_newest_first() {
    // Upstream `walksEveryKindNewestFirst`: the walk pastes text, images and
    // files alike, newest first.
    let history = walk_history();
    let mut sequence = fresh_sequence(&history);
    let expected: Vec<String> = history.iter().map(|entry| entry.id.clone()).collect();
    assert_eq!(pasted(&mut sequence, &history), expected);
}

#[test]
fn the_walk_stops_at_the_end_rather_than_wrapping() {
    // Upstream `stopsAtTheEndRatherThanWrapping`: a press past the oldest
    // entry pastes nothing.
    let history = walk_history();
    let mut sequence = fresh_sequence(&history);
    let _ = pasted(&mut sequence, &history);
    assert!(sequence.next(&history).is_none());
}

#[test]
fn an_empty_history_has_nothing_to_paste() {
    // Upstream `emptyHistoryHasNothingToPaste`.
    let mut sequence = PasteSequence::new(&[], 1, START);
    assert!(sequence.next(&[]).is_none());
}

#[test]
fn a_promoted_entry_neither_repeats_nor_jumps_the_walk() {
    // Upstream `promotionMidWalkNeitherRepeatsNorSkips`: the promoted history
    // is `[middle, newest, image, file, oldest]`, and the walk pastes the
    // image, the middle, the file and the oldest.
    let history = walk_history();
    let mut sequence = fresh_sequence(&history);
    let _ = sequence.next(&history);
    let mut promoted = history.clone();
    promoted.swap(0, 1);
    let expected: Vec<String> = [1usize, 2, 3, 4]
        .iter()
        .map(|index| history[*index].id.clone())
        .collect();
    assert_eq!(pasted(&mut sequence, &promoted), expected);
}

#[test]
fn an_entry_captured_mid_walk_is_not_pasted_by_it() {
    // Upstream `captureMidWalkWaitsForTheNextWalk`.
    let history = walk_history();
    let mut sequence = fresh_sequence(&history);
    let mut captured = vec![ClipboardItem::text("captured", None)];
    captured.extend(history.iter().cloned());
    let expected: Vec<String> = history.iter().map(|entry| entry.id.clone()).collect();
    assert_eq!(pasted(&mut sequence, &captured), expected);
}

#[test]
fn an_entry_deleted_mid_walk_is_skipped_rather_than_pasted() {
    // Upstream `entryDeletedMidWalkIsSkipped`.
    let history = walk_history();
    let mut sequence = fresh_sequence(&history);
    let middle = history[2].id.clone();
    let remaining: Vec<ClipboardItem> = history
        .iter()
        .filter(|entry| entry.id != middle)
        .cloned()
        .collect();
    let expected: Vec<String> = remaining.iter().map(|entry| entry.id.clone()).collect();
    assert_eq!(pasted(&mut sequence, &remaining), expected);
}

#[test]
fn clearing_the_history_ends_the_walk() {
    // Upstream `clearedHistoryEndsTheWalk`.
    let history = walk_history();
    let mut sequence = fresh_sequence(&history);
    let _ = sequence.next(&history);
    assert!(sequence.next(&[]).is_none());
}

#[test]
fn our_own_paste_keeps_the_walk_going() {
    // Upstream `ownPasteKeepsTheWalkGoing`: the count our own paste left keeps
    // the walk going.
    let history = walk_history();
    let mut sequence = fresh_sequence(&history);
    sequence.record_paste(4, START);
    assert!(sequence.continues(4, START));
}

#[test]
fn a_copy_since_the_last_paste_ends_the_walk() {
    // Upstream `newCopyEndsTheWalk`.
    let history = walk_history();
    let mut sequence = fresh_sequence(&history);
    sequence.record_paste(4, START);
    assert!(!sequence.continues(5, START));
}

#[test]
fn a_pause_under_the_timeout_keeps_the_walk_going() {
    // Upstream `pauseUnderTheTimeoutKeepsTheWalkGoing`.
    let later = START + 60_000 - 1;
    assert!(fresh_sequence(&walk_history()).continues(1, later));
}

#[test]
fn a_pause_of_the_full_timeout_ends_the_walk() {
    // Upstream `pauseOfTheFullTimeoutEndsTheWalk`.
    let later = START + 60_000;
    assert!(!fresh_sequence(&walk_history()).continues(1, later));
}

#[test]
fn each_paste_restarts_the_timeout() {
    // Upstream `eachPasteRestartsTheTimeout`: the timeout counts from the
    // last paste, not the first press.
    let history = walk_history();
    let mut sequence = fresh_sequence(&history);
    let paste = START + 60_000 - 1;
    sequence.record_paste(2, paste);
    assert!(sequence.continues(2, paste + 60_000 - 1));
}

#[test]
fn a_press_inside_the_settle_interval_is_held_back() {
    // Upstream `pressInsideTheSettleIntervalIsHeldBack`: a press before the
    // last ⌘V can land is held back.
    let history = walk_history();
    let mut sequence = fresh_sequence(&history);
    sequence.record_paste(2, START);
    assert!(sequence.is_settling(START + 125));
}

#[test]
fn a_press_at_the_settle_interval_goes_through() {
    // Upstream `pressAtTheSettleIntervalGoesThrough`: a press once the last
    // paste has landed goes through.
    let history = walk_history();
    let mut sequence = fresh_sequence(&history);
    sequence.record_paste(2, START);
    assert!(!sequence.is_settling(START + 250));
}

// MARK: - The Raycast import

/// A Raycast clipboard entry with one text representation.
fn raycast_entry(text: &str, created_at: &str, pinned: Option<bool>) -> serde_json::Value {
    let mut entry = serde_json::json!({
        "createdAt": created_at,
        "items": [{"representations": [{"mimeType": "text/plain", "content": text}]}]
    });
    if let Some(pinned) = pinned {
        entry["pinned"] = serde_json::Value::Bool(pinned);
    }
    entry
}

/// The Raycast export upstream's test builds.
fn raycast_export(entries: &[serde_json::Value]) -> serde_json::Value {
    serde_json::json!({ "clipboardEntries": entries })
}

/// The clock upstream's import test injects.
const NOW: i64 = 1_700_000_000_000;

#[test]
fn a_raycast_text_entry_imports_with_its_pin() {
    // Upstream `clipboardMapping`: text/plain still wins over rich text and
    // images, and a Boolean pin uses the original creation date.
    let export = raycast_export(&[raycast_entry(
        "plain text",
        "2001-01-01T00:00:00.123Z",
        Some(true),
    )]);
    let result = raycast::parse(&export, || NOW, |_| true);

    assert_eq!(result.items.len(), 1);
    assert_eq!(result.missing, 0);
    let entry = &result.items[0];
    assert_eq!(entry.kind, ItemKind::Text);
    assert_eq!(entry.text.as_deref(), Some("plain text"));
    assert_eq!(entry.image_path, None);
    assert_eq!(entry.source_bundle_id, None);
    assert_eq!(entry.created_at, 978_307_200_123);
    assert!(entry.is_pinned());
    assert_eq!(entry.pinned_at, Some(978_307_200_123));
}

#[test]
fn a_raycast_pin_that_is_false_stays_unpinned() {
    // Upstream `clipboardMapping`: an explicit false stays unpinned.
    let export = raycast_export(&[raycast_entry(
        "ordinary",
        "2001-01-01T00:00:00.123Z",
        Some(false),
    )]);
    let result = raycast::parse(&export, || NOW, |_| true);
    assert_eq!(result.items.len(), 1);
    assert!(!result.items[0].is_pinned());
}

#[test]
fn a_malformed_raycast_pin_stays_unpinned_and_keeps_the_text() {
    // Upstream `clipboardPinMetadata`: a malformed or missing pin does not
    // discard the text, and stays unpinned.
    for value in [
        serde_json::Value::Null,
        serde_json::json!("true"),
        serde_json::json!(0),
        serde_json::json!(1),
        serde_json::json!(42),
        serde_json::json!(1.0),
        serde_json::json!([]),
        serde_json::json!([{"pinned": true}]),
    ] {
        let mut entry = raycast_entry("malformed", "2001-01-01T00:00:00.123Z", None);
        entry["pinned"] = value;
        let export = raycast_export(&[entry]);
        let result = raycast::parse(&export, || NOW, |_| true);
        assert_eq!(result.items.len(), 1, "the text is not discarded");
        assert!(!result.items[0].is_pinned(), "the pin stays unpinned");
    }
}

#[test]
fn a_raycast_entry_with_a_bad_date_uses_the_clock() {
    // Upstream `clipboardPinMetadata`: bad dates still use the clock.
    for date in ["invalid", ""] {
        let export = raycast_export(&[raycast_entry("fallback", date, Some(true))]);
        let result = raycast::parse(&export, || NOW, |_| true);
        assert_eq!(result.items[0].created_at, NOW);
    }
}

#[test]
fn a_raycast_image_imports_when_its_file_is_there() {
    // Upstream `clipboardMapping`: the original image path is preserved and
    // the image kind and text stay unchanged.
    let entry = serde_json::json!({
        "createdAt": "2001-01-02T00:00:00Z",
        "pinned": true,
        "items": [{"representations": [
            {"mimeType": "image/png", "contentType": "url", "content": "/synthetic/pin.png"}
        ]}]
    });
    let export = raycast_export(&[entry]);
    let result = raycast::parse(&export, || NOW, |path| path == "/synthetic/pin.png");

    assert_eq!(result.items.len(), 1);
    assert_eq!(result.missing, 0);
    let image = &result.items[0];
    assert_eq!(image.kind, ItemKind::Image);
    assert_eq!(image.text, None);
    assert_eq!(image.image_path.as_deref(), Some("/synthetic/pin.png"));
    assert_eq!(image.source_bundle_id, None);
    assert_eq!(image.created_at, 978_393_600_000);
    assert!(image.is_pinned());
}

#[test]
fn a_raycast_image_whose_file_is_gone_counts_as_missing() {
    // Upstream `clipboardMapping`: missing images count equally with and
    // without a pin.
    let entry = serde_json::json!({
        "createdAt": "2001-01-02T00:00:00Z",
        "pinned": true,
        "items": [{"representations": [
            {"mimeType": "image/png", "contentType": "url", "content": "/synthetic/missing.png"}
        ]}]
    });
    let export = raycast_export(&[entry]);
    let result = raycast::parse(&export, || NOW, |_| false);

    assert_eq!(result.items.len(), 0);
    assert_eq!(result.missing, 1);
}

#[test]
fn an_empty_raycast_text_falls_through_to_the_image() {
    // Upstream `clipboardMapping`: empty text still falls through to an
    // image.
    let entry = serde_json::json!({
        "createdAt": "2001-01-02T00:00:00Z",
        "items": [{"representations": [
            {"mimeType": "text/plain", "content": ""},
            {"mimeType": "image/png", "contentType": "url", "content": "/synthetic/pin.png"}
        ]}]
    });
    let export = raycast_export(&[entry]);
    let result = raycast::parse(&export, || NOW, |_| true);
    assert_eq!(result.items.len(), 1);
    assert_eq!(result.items[0].kind, ItemKind::Image);
}

#[test]
fn a_raycast_export_without_entries_imports_nothing() {
    // Upstream `RaycastClipboardImport.parse`: a value that is not a
    // clipboard export imports nothing.
    let export = serde_json::json!({ "somethingElse": [] });
    let result = raycast::parse(&export, || NOW, |_| true);
    assert_eq!(result.items.len(), 0);
    assert_eq!(result.missing, 0);
}

// MARK: - The capture policy

#[test]
fn a_password_manager_is_excluded_by_default() {
    // Upstream `AppSettings.clipboardDisabledApps`: password managers ship
    // excluded, until the user first edits the list.
    let policy = CapturePolicy::default();
    assert!(policy.allows_source(None));
    assert!(policy.allows_source(Some("com.example.editor")));
    assert!(!policy.allows_source(Some("com.apple.keychainaccess")));
    assert!(!policy.allows_source(Some("com.apple.Passwords")));
}

#[test]
fn an_excluded_app_is_never_recorded() {
    // Upstream `ClipboardManager.poll`: a copy from an excluded app is
    // dropped.
    let policy = CapturePolicy::with_disabled_apps(&["com.example.secret".to_string()]);
    assert!(!policy.allows_source(Some("com.example.secret")));
    assert!(policy.allows_source(Some("com.example.editor")));
}

#[test]
fn a_long_copy_is_not_recorded() {
    // Upstream `ClipboardManager.poll`: a copy longer than the capture limit
    // is skipped, since truncation would lose the tail.
    let policy = CapturePolicy::default();
    assert!(policy.allows_text_length(32_000));
    assert!(!policy.allows_text_length(32_001));
}

#[test]
fn a_huge_file_selection_is_not_recorded() {
    // Upstream `ClipboardManager.maxCapturedFiles`: a finder's select-all must
    // not insert ten thousand rows on one poll tick.
    let policy = CapturePolicy::default();
    assert!(policy.allows_file_count(32));
    assert!(!policy.allows_file_count(33));
}

// MARK: - Regressions

#[test]
fn classify_handles_multibyte_utf8_and_ascii_case_without_panicking() {
    assert_eq!(classify("日本語"), TextForm::Plain);
    assert_eq!(classify("日本"), TextForm::Plain);
    assert_eq!(classify("日本語://example.com"), TextForm::Plain);
    assert_eq!(classify("mailto:hi@apple.com"), TextForm::Email);
    assert_eq!(classify("MAILTO:hi@apple.com"), TextForm::Email);
    assert_eq!(classify("WWW.APPLE.COM"), TextForm::Link);
    for text in [
        "🚀",
        "🚀🎉🔥",
        "🚀://example.com",
        "café",
        "éééé",
        "résumé.com",
        "über://example.com",
    ] {
        assert_eq!(classify(text), TextForm::Plain, "{text} is plain text");
    }
}

#[test]
fn owns_image_rejects_traversal_images_dir_and_symlink_escapes() {
    let (dir, mut store) = store();
    let settings = dir.path().join("settings.json");
    std::fs::write(&settings, b"{\"theme\":\"dark\"}").expect("write settings.json");

    let traversal_parent = store.images_dir().join("..").join("settings.json");
    let traversal_nested = store
        .images_dir()
        .join("sub")
        .join("..")
        .join("..")
        .join("settings.json");
    let images_root = store.images_dir().to_path_buf();

    for evil_path in [traversal_parent, traversal_nested, images_root] {
        let evil = store
            .add_image(&evil_path.to_string_lossy(), None)
            .expect("record image entry");
        assert!(
            !store.owns_image(&evil),
            "path must not be owned: {}",
            evil_path.display()
        );
        store.remove(&evil).expect("remove entry");
        assert!(
            settings.exists(),
            "settings.json must survive removing {}",
            evil_path.display()
        );
    }

    let link_path = store.images_dir().join("escape.png");
    #[cfg(windows)]
    let symlink_result = std::os::windows::fs::symlink_file(&settings, &link_path);
    #[cfg(unix)]
    let symlink_result = std::os::unix::fs::symlink(&settings, &link_path);

    if symlink_result.is_ok() {
        let symlink_item = store
            .add_image(&link_path.to_string_lossy(), None)
            .expect("record symlink image entry");
        assert!(!store.owns_image(&symlink_item));
        store.remove(&symlink_item).expect("remove symlink entry");
        assert!(
            settings.exists(),
            "settings.json must survive symlink removal"
        );
        let _ = std::fs::remove_file(&link_path);
    }
}

#[test]
fn matching_pins_do_not_starve_unpinned_search_results() {
    let (_dir, mut store) = store();
    let now = crate::store::now_millis();
    let mut seed = Vec::with_capacity(221);
    let mut unpinned = ClipboardItem::text("foo target", None);
    unpinned.created_at = now - 300_000;
    seed.push(unpinned);
    for i in 0..220 {
        let mut pin = ClipboardItem::text(format!("foo pin {i}"), None);
        pin.created_at = now - (220 - i) as i64 * 1000;
        pin.pinned_at = Some(pin.created_at);
        seed.push(pin);
    }
    store.import_entries(&seed).expect("import entries");

    let results = store.search("foo", ClipboardFilter::All);
    let pinned_count = results.iter().filter(|entry| entry.is_pinned()).count();
    assert_eq!(pinned_count, 220);
    assert!(
        results
            .iter()
            .any(|entry| !entry.is_pinned() && entry.text.as_deref() == Some("foo target")),
        "unpinned match must not be starved by >SEARCH_LIMIT matching pins"
    );
}

#[test]
fn trim_window_caps_unpinned_entries_without_evicting_new_items_over_pins() {
    let (_dir, mut store) = store();
    let now = crate::store::now_millis();
    let pins: Vec<ClipboardItem> = (0..MEMORY_WINDOW)
        .map(|i| {
            let mut pin = ClipboardItem::text(format!("pinned {i}"), None);
            pin.created_at = now - (MEMORY_WINDOW - i) as i64 * 1000;
            pin.pinned_at = Some(pin.created_at);
            pin
        })
        .collect();
    store.import_entries(&pins).expect("import 1000 pins");
    assert_eq!(store.items().len(), MEMORY_WINDOW);

    store
        .add_text("brand new", None)
        .expect("add new unpinned text");
    assert_eq!(store.items().len(), MEMORY_WINDOW + 1);
    assert!(store
        .items()
        .iter()
        .any(|entry| entry.text.as_deref() == Some("brand new")));
    assert!(store
        .search("brand new", ClipboardFilter::All)
        .iter()
        .any(|entry| entry.text.as_deref() == Some("brand new")));

    // Add 1,000 more unpinned entries (1,001 total unpinned over 1,000 pins).
    for i in 0..MEMORY_WINDOW {
        store
            .add_text(&format!("unpinned {i}"), None)
            .expect("add unpinned entry");
    }
    let pinned_count = store
        .items()
        .iter()
        .filter(|entry| entry.is_pinned())
        .count();
    let unpinned_count = store
        .items()
        .iter()
        .filter(|entry| !entry.is_pinned())
        .count();
    assert_eq!(pinned_count, MEMORY_WINDOW);
    assert_eq!(unpinned_count, MEMORY_WINDOW);
    assert_eq!(store.items().len(), MEMORY_WINDOW * 2);
    assert!(!store
        .items()
        .iter()
        .any(|entry| entry.text.as_deref() == Some("brand new")));
}

#[test]
fn spilled_search_uses_fts5_query_plan() {
    let (_dir, mut store) = store();
    let now = crate::store::now_millis();
    let mut seed = Vec::with_capacity(MEMORY_WINDOW + 20);
    for i in 0..(MEMORY_WINDOW + 20) {
        let mut item = ClipboardItem::text(format!("spilled plan entry {i} target_token"), None);
        item.created_at = now - ((MEMORY_WINDOW + 20 - i) as i64) * 1000;
        seed.push(item);
    }
    store.import_entries(&seed).expect("import entries");

    let conn = rusqlite::Connection::open(store.db_path()).expect("open sqlite db");
    let mut stmt = conn
        .prepare(
            "EXPLAIN QUERY PLAN \
             SELECT i.id, i.kind, i.text, i.image_path, i.created_at, i.source_app, i.pinned_at \
             FROM items_fts \
             JOIN items AS i ON i.rowid = items_fts.rowid \
             WHERE items_fts MATCH ?1 \
               AND i.rowid < ?2 \
               AND i.pinned_at IS NULL \
               AND i.text IS NOT NULL \
             ORDER BY i.rowid DESC",
        )
        .expect("prepare explain query plan");
    let details: Vec<String> = stmt
        .query_map(rusqlite::params!["\"target_token\"", 500i64], |row| {
            row.get::<_, String>(3)
        })
        .expect("run explain")
        .map(|row| row.expect("detail row"))
        .collect();
    let plan = details.join("\n");
    assert!(
        plan.contains("items_fts") && plan.contains("VIRTUAL TABLE"),
        "expected FTS5 virtual table lookup in query plan, got:\n{plan}"
    );
    assert!(
        !plan.contains("SCAN i\n") && !plan.ends_with("SCAN i") && !plan.contains("SCAN items "),
        "spilled search fell back to a full scan of items:\n{plan}"
    );
}

#[test]
fn opening_existing_database_backfills_items_fts_without_data_loss() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("clipboard.sqlite3");
    let now = crate::store::now_millis();
    let total_rows = MEMORY_WINDOW + 15;

    {
        let conn = rusqlite::Connection::open(&db_path).expect("create legacy db");
        conn.execute_batch(
            "CREATE TABLE items(
               id TEXT NOT NULL UNIQUE,
               kind TEXT NOT NULL,
               text TEXT,
               image_path TEXT,
               created_at INTEGER NOT NULL,
               source_app TEXT,
               pinned_at INTEGER
             );
             CREATE INDEX items_created_at ON items(created_at);
             CREATE INDEX items_pinned_at ON items(pinned_at) WHERE pinned_at IS NOT NULL;",
        )
        .expect("create legacy schema");

        let mut insert = conn
            .prepare(
                "INSERT INTO items(id, kind, text, image_path, created_at, source_app, pinned_at) \
                 VALUES(?1, ?2, ?3, ?4, ?5, NULL, NULL)",
            )
            .expect("prepare legacy insert");
        for i in 0..total_rows {
            let id = crate::store::new_entry_id();
            let created_at = now - ((total_rows - i) as i64) * 1000;
            match i {
                0 => insert
                    .execute(rusqlite::params![
                        id,
                        "text",
                        "Legacy ASCII SpilledMarker",
                        Option::<String>::None,
                        created_at
                    ])
                    .expect("insert legacy ascii"),
                1 => insert
                    .execute(rusqlite::params![
                        id,
                        "text",
                        "Legacy Café 日本語テスト",
                        Option::<String>::None,
                        created_at
                    ])
                    .expect("insert legacy unicode"),
                2 => insert
                    .execute(rusqlite::params![
                        id,
                        "text",
                        "Legacy \"quoted::phrase\" entry",
                        Option::<String>::None,
                        created_at
                    ])
                    .expect("insert legacy quoted"),
                3 => insert
                    .execute(rusqlite::params![
                        id,
                        "image",
                        Option::<String>::None,
                        "/tmp/fake-legacy-image.png",
                        created_at
                    ])
                    .expect("insert legacy image"),
                _ => insert
                    .execute(rusqlite::params![
                        id,
                        "text",
                        format!("filler row {i}"),
                        Option::<String>::None,
                        created_at
                    ])
                    .expect("insert legacy filler"),
            };
        }
    }

    let mut store = ClipboardStore::open(dir.path()).expect("open existing db");
    store.load().expect("load existing db");

    let mut stored_count = 0usize;
    store
        .for_each_stored_item(|_| stored_count += 1)
        .expect("iterate stored items");
    assert_eq!(stored_count, total_rows);

    let ascii_hits = store.search("spilledmarker", ClipboardFilter::All);
    assert_eq!(ascii_hits.len(), 1);
    assert_eq!(
        ascii_hits[0].text.as_deref(),
        Some("Legacy ASCII SpilledMarker")
    );

    let unicode_hits = store.search("café 日本語", ClipboardFilter::All);
    assert_eq!(unicode_hits.len(), 1);
    assert_eq!(
        unicode_hits[0].text.as_deref(),
        Some("Legacy Café 日本語テスト")
    );

    let quoted_hits = store.search("\"quoted::phrase\"", ClipboardFilter::All);
    assert_eq!(quoted_hits.len(), 1);
    assert_eq!(
        quoted_hits[0].text.as_deref(),
        Some("Legacy \"quoted::phrase\" entry")
    );
}

#[test]
fn spilled_search_handles_unicode_quotes_nul_and_all_mutations() {
    let (_dir, mut store) = store();
    let now = crate::store::now_millis();

    let mut seed = Vec::with_capacity(MEMORY_WINDOW + 16);
    let special_texts = [
        "SpilledAscii AlphaToken",
        "Café Crème 日本語テスト",
        "Turkish İSTANBUL and Kelvin",
        "say \"quoted::call(42)\" now",
        "prefix\0nul_fragment_match\0suffix",
        "short_nul ab\0cd end",
        "to_be_edited_spilled_original",
        "to_be_promoted_spilled_entry",
        "to_be_pinned_then_unpinned_entry",
        "to_be_removed_spilled_entry",
    ];
    for (idx, text) in special_texts.iter().enumerate() {
        let mut item = ClipboardItem::text(*text, None);
        item.created_at = now - ((MEMORY_WINDOW + 100 - idx) as i64) * 1000;
        seed.push(item);
    }
    // Add one file entry that will also spill.
    let mut spilled_file = ClipboardItem::file("/projects/spilled_report_file.rs", None);
    spilled_file.created_at = now - ((MEMORY_WINDOW + 80) as i64) * 1000;
    seed.push(spilled_file);

    // Push all special entries past MEMORY_WINDOW with newer filler rows.
    for i in 0..(MEMORY_WINDOW + 5) {
        let mut filler = ClipboardItem::text(format!("resident filler {i}"), None);
        filler.created_at = now - ((MEMORY_WINDOW + 5 - i) as i64) * 1000;
        seed.push(filler);
    }
    store.import_entries(&seed).expect("import seed");

    // 1. ASCII, Unicode, diacritics, punctuation, quotes, file path, and NUL queries.
    assert_eq!(
        store.search("alphatoken", ClipboardFilter::All).len(),
        1,
        "ASCII case-insensitive spilled match"
    );
    assert_eq!(
        store
            .search("CAFÉ CRÈME 日本語", ClipboardFilter::All)
            .len(),
        1,
        "Unicode & diacritics spilled match"
    );
    // Diacritics must not be stripped: searching "cafe" must not match "Café".
    assert_eq!(
        store.search("cafe crème", ClipboardFilter::All).len(),
        0,
        "diacritics must remain distinct"
    );
    assert_eq!(
        store.search("kelvin", ClipboardFilter::All).len(),
        1,
        "Unicode Kelvin sign lowercasing match"
    );
    assert_eq!(
        store
            .search("\"quoted::call(42)\"", ClipboardFilter::All)
            .len(),
        1,
        "double quotes and punctuation match"
    );
    assert_eq!(
        store
            .search("prefix\0nul_fragment_match", ClipboardFilter::All)
            .len(),
        1,
        "NUL query with >=3-char fragment"
    );
    assert_eq!(
        store.search("ab\0cd", ClipboardFilter::All).len(),
        1,
        "NUL query with only <3-char fragments (verified fallback scan)"
    );
    assert_eq!(
        store
            .search("spilled_report_file.rs", ClipboardFilter::File)
            .len(),
        1,
        "spilled file entry match"
    );

    // 2. update_text on a spilled entry keeps items_fts synchronized.
    let to_edit = store
        .search("to_be_edited_spilled_original", ClipboardFilter::All)
        .pop()
        .expect("find spilled entry to edit");
    store
        .update_text("edited_spilled_replacement_text", &to_edit)
        .expect("update_text");
    assert!(
        store
            .search("to_be_edited_spilled_original", ClipboardFilter::All)
            .is_empty(),
        "old text must not match after update_text"
    );
    assert_eq!(
        store
            .search("edited_spilled_replacement_text", ClipboardFilter::All)
            .len(),
        1,
        "new text must match after update_text"
    );

    // 3. promote rewrites rowid and keeps items_fts synchronized even after spilling again.
    let to_promote = store
        .search("to_be_promoted_spilled_entry", ClipboardFilter::All)
        .pop()
        .expect("find spilled entry to promote");
    store.promote(&to_promote).expect("promote");
    assert_eq!(
        store.items().first().map(|item| item.id.as_str()),
        Some(to_promote.id.as_str())
    );

    // 4. toggle_pinned (pin -> unpin rewrites rowid via reinsert) keeps items_fts synchronized.
    let to_pin = store
        .search("to_be_pinned_then_unpinned_entry", ClipboardFilter::All)
        .pop()
        .expect("find spilled entry to pin");
    store.toggle_pinned(&to_pin).expect("pin");
    let pinned_version = store
        .items()
        .iter()
        .find(|item| item.id == to_pin.id)
        .cloned()
        .expect("pinned item is resident");
    store.toggle_pinned(&pinned_version).expect("unpin");

    // 5. remove on a spilled entry drops it from items_fts.
    let to_remove = store
        .search("to_be_removed_spilled_entry", ClipboardFilter::All)
        .pop()
        .expect("find spilled entry to remove");
    store.remove(&to_remove).expect("remove");
    assert!(
        store
            .search("to_be_removed_spilled_entry", ClipboardFilter::All)
            .is_empty(),
        "removed spilled entry must not match"
    );

    // 6. Push promoted and unpinned entries back past MEMORY_WINDOW using add_text/add_files,
    //    then confirm both are still found in SQLite FTS5 at their rewritten rowids.
    let mut extra = Vec::with_capacity(MEMORY_WINDOW + 2);
    for i in 0..(MEMORY_WINDOW + 2) {
        let mut item = ClipboardItem::text(format!("post-mutation filler {i}"), None);
        item.created_at = crate::store::now_millis();
        extra.push(item);
    }
    store.import_entries(&extra).expect("push past window");
    store
        .add_text("fresh_added_text_entry", None)
        .expect("add_text");
    store
        .add_files(&["/tmp/fresh_added_file.txt".to_string()], None)
        .expect("add_files");

    assert_eq!(
        store
            .search("to_be_promoted_spilled_entry", ClipboardFilter::All)
            .len(),
        1,
        "promoted entry must remain searchable after spilling again"
    );
    assert_eq!(
        store
            .search("to_be_pinned_then_unpinned_entry", ClipboardFilter::All)
            .len(),
        1,
        "unpinned entry must remain searchable after spilling again"
    );

    // 7. Pin one entry, then clear_all removes unpinned entries from items_fts while keeping pin.
    let pin_keep = store
        .search("fresh_added_text_entry", ClipboardFilter::All)
        .pop()
        .expect("find fresh_added_text_entry");
    store.toggle_pinned(&pin_keep).expect("pin keeper");
    store.clear_all().expect("clear_all");
    assert!(
        store
            .search("to_be_promoted_spilled_entry", ClipboardFilter::All)
            .is_empty(),
        "clear_all must clear unpinned entries from FTS"
    );
    assert_eq!(
        store
            .search("fresh_added_text_entry", ClipboardFilter::All)
            .len(),
        1,
        "pinned entry must survive clear_all"
    );

    // 8. Prune deletes expired unpinned entries from items_fts.
    let mut old_item = ClipboardItem::text("ancient_pruned_spilled_entry", None);
    old_item.created_at = 1_000;
    store.set_max_age(i64::MAX);
    store.import_entries(&[old_item]).expect("import old entry");
    assert_eq!(
        store
            .search("ancient_pruned_spilled_entry", ClipboardFilter::All)
            .len(),
        1
    );
    store.set_max_age(60_000);
    store.enforce_limits().expect("prune expired");
    assert!(
        store
            .search("ancient_pruned_spilled_entry", ClipboardFilter::All)
            .is_empty(),
        "pruned entry must be removed from FTS"
    );
}

// MARK: - Property tests

mod prop_tests {
    use super::*;
    use crate::store::SEARCH_LIMIT;
    use proptest::prelude::*;

    fn arb_classify_input() -> impl Strategy<Value = String> {
        prop_oneof![
            3 => any::<String>().prop_map(|s| s.chars().take(150).collect()),
            2 => prop_oneof![
                Just("mailto:user@example.com".to_string()),
                Just("MAILTO:日本語@example.com".to_string()),
                Just("www.example.com/path".to_string()),
                Just("WWW.日本語.com".to_string()),
                Just("https://example.com/🚀".to_string()),
                Just("vscode://file/C:/foo".to_string()),
                Just("#ff00aa".to_string()),
                Just("  rgb(10, 20, 30)  ".to_string()),
                Just("hsl(120deg, 50%, 50%)".to_string()),
                Just("oklch(65% 0.15 40deg / 0.5)".to_string()),
                Just("   \t\n\r  ".to_string()),
                Just("\0\x01\x1f".to_string()),
                Just("e\u{0301}cafe\u{0301}.com".to_string()),
                Just("🚀🎉".to_string()),
            ],
            1 => (2049usize..=2200).prop_map(|len| {
                let mut s = "https://example.com/".to_string();
                while s.len() < len {
                    s.push('a');
                }
                s
            }),
            1 => (2049usize..=2200).prop_map(|len| format!("{}#ff00aa", " ".repeat(len))),
        ]
    }

    #[derive(Debug, Clone)]
    enum StoreOp {
        AddText(String),
        TogglePin(usize),
        Remove(usize),
        Search(String, usize),
        Reload,
    }

    fn arb_store_op() -> impl Strategy<Value = StoreOp> {
        prop_oneof![
            4 => prop_oneof![
                "[a-z0-9 ]{1,12}",
                Just("needle alpha".to_string()),
                Just("https://example.com".to_string()),
                Just("#112233".to_string()),
                Just("user@example.com".to_string()),
                Just("café 日本語 🚀".to_string()),
            ].prop_map(StoreOp::AddText),
            3 => (0usize..=32).prop_map(StoreOp::TogglePin),
            2 => (0usize..=32).prop_map(StoreOp::Remove),
            2 => (
                prop_oneof![
                    Just("".to_string()),
                    Just("a".to_string()),
                    Just("needle".to_string()),
                    Just("example".to_string()),
                    Just("café".to_string()),
                    Just("nonexistent".to_string()),
                ],
                0usize..ClipboardFilter::ALL.len(),
            ).prop_map(|(q, f)| StoreOp::Search(q, f)),
            1 => Just(StoreOp::Reload),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            failure_persistence: None,
            cases: 512,
            ..ProptestConfig::default()
        })]

        #[test]
        fn prop_classify_unicode_and_boundaries(input in arb_classify_input()) {
            let form = classify(&input);
            if input.len() > 2048 || input.trim().is_empty() {
                prop_assert_eq!(form, TextForm::Plain);
            } else if ColorValue::parse(input.trim()).is_some() {
                prop_assert_eq!(form, TextForm::Color);
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            failure_persistence: None,
            cases: 48,
            ..ProptestConfig::default()
        })]

        #[test]
        fn prop_store_stateful_sequences_preserve_invariants_and_reload(
            ops in prop::collection::vec(arb_store_op(), 1..=35),
        ) {
            let (dir, mut store) = store();
            for op in ops {
                match op {
                    StoreOp::AddText(text) => {
                        store.add_text(&text, None).expect("add_text");
                    }
                    StoreOp::TogglePin(idx) => {
                        let len = store.items().len();
                        if len > 0 {
                            let target = store.items()[idx % len].clone();
                            store.toggle_pinned(&target).expect("toggle_pinned");
                        }
                    }
                    StoreOp::Remove(idx) => {
                        let len = store.items().len();
                        if len > 0 {
                            let target = store.items()[idx % len].clone();
                            store.remove(&target).expect("remove");
                        }
                    }
                    StoreOp::Search(query, filter_idx) => {
                        let filter = ClipboardFilter::ALL[filter_idx];
                        let results = store.search(&query, filter);
                        // Pins always precede unpinned entries in search results.
                        let mut seen_unpinned = false;
                        for item in &results {
                            prop_assert!(filter.matches(item));
                            if item.is_pinned() {
                                prop_assert!(!seen_unpinned, "pinned item appeared after unpinned");
                            } else {
                                seen_unpinned = true;
                            }
                        }
                    }
                    StoreOp::Reload => {
                        let before: Vec<(String, Option<i64>)> = store
                            .items()
                            .iter()
                            .map(|i| (i.id.clone(), i.pinned_at))
                            .collect();
                        store.load().expect("reload");
                        let after: Vec<(String, Option<i64>)> = store
                            .items()
                            .iter()
                            .map(|i| (i.id.clone(), i.pinned_at))
                            .collect();
                        prop_assert_eq!(after, before, "reload changed resident order or pins");
                    }
                }

                let unpinned = store.items().iter().filter(|i| !i.is_pinned()).count();
                prop_assert!(unpinned <= MEMORY_WINDOW);
            }

            // Final fresh reopen from disk matches in-memory resident state.
            let before: Vec<(String, Option<i64>, Option<String>)> = store
                .items()
                .iter()
                .map(|i| (i.id.clone(), i.pinned_at, i.text.clone()))
                .collect();
            let mut reopened = ClipboardStore::open(dir.path()).expect("reopen");
            reopened.load().expect("load reopened");
            let after: Vec<(String, Option<i64>, Option<String>)> = reopened
                .items()
                .iter()
                .map(|i| (i.id.clone(), i.pinned_at, i.text.clone()))
                .collect();
            prop_assert_eq!(after, before, "reopened store diverged from in-memory state");
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            failure_persistence: None,
            cases: 16,
            ..ProptestConfig::default()
        })]

        #[test]
        fn prop_store_pinned_never_starves_unpinned_search(
            pin_count in 21usize..=60,
            unpinned_count in 205usize..=240,
        ) {
            let (_dir, mut store) = store();
            let now = crate::store::now_millis();
            let total = pin_count + unpinned_count;
            let mut seed = Vec::with_capacity(total);
            for i in 0..unpinned_count {
                let mut item = ClipboardItem::text(format!("shared_token unpinned {i}"), None);
                item.created_at = now - (total - i) as i64 * 100;
                seed.push(item);
            }
            for i in 0..pin_count {
                let mut item = ClipboardItem::text(format!("shared_token pinned {i}"), None);
                item.created_at = now - (pin_count - i) as i64 * 100;
                item.pinned_at = Some(item.created_at);
                seed.push(item);
            }
            store.import_entries(&seed).expect("import seed");

            let results = store.search("shared_token", ClipboardFilter::All);
            let pinned_hits = results.iter().filter(|i| i.is_pinned()).count();
            let unpinned_hits = results.iter().filter(|i| !i.is_pinned()).count();
            prop_assert_eq!(pinned_hits, pin_count);
            prop_assert_eq!(unpinned_hits, SEARCH_LIMIT);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            failure_persistence: None,
            cases: 10,
            ..ProptestConfig::default()
        })]

        #[test]
        fn prop_store_memory_window_caps_unpinned_while_keeping_pins(
            pin_count in 1usize..=25,
            extra_unpinned in 1usize..=120,
            extra_adds in 1usize..=5,
        ) {
            let (dir, mut store) = store();
            let now = crate::store::now_millis();
            let total_unpinned = MEMORY_WINDOW + extra_unpinned;
            let total = total_unpinned + pin_count;
            let mut seed = Vec::with_capacity(total);
            for i in 0..pin_count {
                let mut item = ClipboardItem::text(format!("win_pin_{i}"), None);
                item.created_at = now - (total - i) as i64 * 10;
                item.pinned_at = Some(item.created_at);
                seed.push(item);
            }
            for i in 0..total_unpinned {
                let mut item = ClipboardItem::text(format!("win_unpin_{i}"), None);
                item.created_at = now - (total_unpinned - i) as i64 * 10;
                seed.push(item);
            }
            store.import_entries(&seed).expect("import window seed");

            for k in 0..extra_adds {
                store
                    .add_text(&format!("win_fresh_{k}"), None)
                    .expect("add fresh");
            }

            let resident_pins = store.items().iter().filter(|i| i.is_pinned()).count();
            let resident_unpinned = store.items().iter().filter(|i| !i.is_pinned()).count();
            prop_assert_eq!(resident_pins, pin_count);
            prop_assert_eq!(resident_unpinned, MEMORY_WINDOW);

            let before: Vec<(String, Option<i64>)> = store
                .items()
                .iter()
                .map(|i| (i.id.clone(), i.pinned_at))
                .collect();
            let mut reopened = ClipboardStore::open(dir.path()).expect("reopen");
            reopened.load().expect("load");
            let after: Vec<(String, Option<i64>)> = reopened
                .items()
                .iter()
                .map(|i| (i.id.clone(), i.pinned_at))
                .collect();
            prop_assert_eq!(after, before);
        }
    }
}
