//! Live stateful feature stores shared between the Win32 shell and the native
//! Direct2D palette: Clipboard History, Emoji Picker, Snippets, Calculator
//! History, and the background incremental File Indexer.

use std::collections::{BTreeMap, HashSet};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use jiff::Zoned;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::{Deserialize, Serialize};
use tc_clipboard::{
    color_from_rgb, ClipboardFilter, ClipboardItem, ClipboardStore, PasteSequence,
    PickerColorFormat,
};
use tc_commands::runner::ShellRunner;
use tc_commands::shell::Shell;
use tc_emoji::{EmojiIndex, FrequentEmojiStore, PinnedEmojiStore};
use tc_files::scope::IgnoreRules;
use tc_files::store::IndexStore;
use tc_platform::{Clipboard, Paths};
use tc_snippets::raycast::RaycastSnippetImport;
use tc_snippets::template::{ExpansionContext, SnippetTemplateEngine};
use tc_snippets::{Snippet, SnippetRepository, SnippetsStore, StoredSnippet};
use tc_ui::PaletteHandle;

use crate::launcher::{FileSearch, LauncherState};
use crate::lock_or_recover;
use crate::shell::INDEX_FILE;

const EMOJI_PINS_FILE: &str = "emoji-pins.json";
const EMOJI_FREQ_FILE: &str = "emoji-frequency.json";
const CALC_HISTORY_FILE: &str = "calc-history.json";
pub const COLOR_HISTORY_FILE: &str = "color-history.json";
const FAVORITES_FILE: &str = "favorites.json";
const QUICKLINKS_FILE: &str = "quicklinks.json";
const SNIPPETS_DIR: &str = "snippets";
const NOTES_DIR: &str = "notes";
const MAX_CALC_HISTORY: usize = 100;
const MAX_COLOR_HISTORY: usize = 100;

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn filter_items<T: Clone>(items: &[T], query: &str, pred: impl Fn(&T, &str) -> bool) -> Vec<T> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return items.to_vec();
    }
    items
        .iter()
        .filter(|item| pred(item, &q))
        .cloned()
        .collect()
}

/// Generic JSON-backed list store handling load, reload, and directory-safe pretty persistence.
#[derive(Debug)]
pub struct JsonFileStore<T> {
    pub path: PathBuf,
    pub items: Vec<T>,
}

impl<T> Default for JsonFileStore<T> {
    fn default() -> Self {
        Self {
            path: PathBuf::new(),
            items: Vec::new(),
        }
    }
}

impl<T: Serialize + for<'de> Deserialize<'de>> JsonFileStore<T> {
    pub fn open(path: impl AsRef<Path>) -> Self {
        Self::open_or(path, Vec::new)
    }

    pub fn open_or(path: impl AsRef<Path>, default: impl FnOnce() -> Vec<T>) -> Self {
        let path = path.as_ref().to_path_buf();
        let items = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_else(default);
        Self { path, items }
    }

    pub fn reload(&mut self) -> bool {
        if let Ok(bytes) = std::fs::read(&self.path) {
            if let Ok(loaded) = serde_json::from_slice(&bytes) {
                self.items = loaded;
                return true;
            }
        }
        false
    }

    pub fn save(&self) {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(&self.items) {
            let _ = std::fs::write(&self.path, json);
        }
    }
}

macro_rules! impl_json_store_deref {
    ($ wrapper:ident, $item:ty) => {
        impl Deref for $wrapper {
            type Target = JsonFileStore<$item>;
            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }
        impl DerefMut for $wrapper {
            fn deref_mut(&mut self) -> &mut Self::Target {
                &mut self.0
            }
        }
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClipboardViewFilter {
    #[default]
    All,
    Text,
    Images,
    Files,
    Links,
    Colors,
    Pinned,
}

impl ClipboardViewFilter {
    pub const ALL: [ClipboardViewFilter; 7] = [
        Self::All,
        Self::Text,
        Self::Images,
        Self::Files,
        Self::Links,
        Self::Colors,
        Self::Pinned,
    ];

    pub fn next(self) -> Self {
        let index = Self::ALL.iter().position(|f| *f == self).unwrap_or(0);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Text => "Text",
            Self::Images => "Images",
            Self::Files => "Files",
            Self::Links => "Links",
            Self::Colors => "Colors",
            Self::Pinned => "Pinned",
        }
    }

    pub fn store_filter(self) -> ClipboardFilter {
        match self {
            Self::All | Self::Pinned => ClipboardFilter::All,
            Self::Text => ClipboardFilter::Text,
            Self::Images => ClipboardFilter::Image,
            Self::Files => ClipboardFilter::File,
            Self::Links => ClipboardFilter::Link,
            Self::Colors => ClipboardFilter::Color,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasteNext {
    Item {
        item: ClipboardItem,
        remaining: usize,
    },
    Settling,
    Empty,
}

#[derive(Debug, Default)]
pub struct PasteQueue {
    queued: Vec<ClipboardItem>,
    sequence: Option<PasteSequence>,
    sequence_consumed: usize,
    change_count: u64,
    last_paste_ms: Option<i64>,
}

impl PasteQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn note_external_change(&mut self) {
        self.change_count = self.change_count.wrapping_add(1);
    }

    pub fn add(&mut self, item: ClipboardItem) -> usize {
        self.queued.push(item);
        self.sequence = None;
        self.sequence_consumed = 0;
        self.queued.len()
    }

    pub fn len(&self) -> usize {
        self.queued.len()
    }

    pub fn clear(&mut self) -> usize {
        let count = self.queued.len();
        self.queued.clear();
        self.sequence = None;
        self.sequence_consumed = 0;
        count
    }

    pub fn pop_next(&mut self, history: &[ClipboardItem], now_ms: i64) -> PasteNext {
        if !self.queued.is_empty() {
            if self
                .last_paste_ms
                .is_some_and(|t| now_ms - t < tc_clipboard::paste_sequence::SETTLE_INTERVAL_MILLIS)
            {
                return PasteNext::Settling;
            }
            let item = self.queued.remove(0);
            self.change_count = self.change_count.wrapping_add(1);
            self.last_paste_ms = Some(now_ms);
            self.sequence = None;
            self.sequence_consumed = 0;
            return PasteNext::Item {
                item,
                remaining: self.queued.len(),
            };
        }

        if history.is_empty() {
            self.sequence = None;
            self.sequence_consumed = 0;
            return PasteNext::Empty;
        }

        if let Some(seq) = self.sequence.as_ref() {
            if seq.continues(self.change_count, now_ms) {
                if seq.is_settling(now_ms) {
                    return PasteNext::Settling;
                }
            } else {
                self.sequence = Some(PasteSequence::new(history, self.change_count, now_ms));
                self.sequence_consumed = 0;
            }
        } else {
            self.sequence = Some(PasteSequence::new(history, self.change_count, now_ms));
            self.sequence_consumed = 0;
        }

        let Some(seq) = self.sequence.as_mut() else {
            return PasteNext::Empty;
        };
        match seq.next(history) {
            Some(item) => {
                self.change_count = self.change_count.wrapping_add(1);
                seq.record_paste(self.change_count, now_ms);
                self.last_paste_ms = Some(now_ms);
                self.sequence_consumed += 1;
                let remaining = history.len().saturating_sub(self.sequence_consumed);
                PasteNext::Item { item, remaining }
            }
            None => {
                self.sequence = None;
                self.sequence_consumed = 0;
                PasteNext::Empty
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CalcHistoryEntry {
    pub expression: String,
    pub display: String,
    pub copy_text: String,
    pub badge: String,
    pub created_at: i64,
}

#[derive(Debug, Default)]
pub struct CalcHistoryStore(JsonFileStore<CalcHistoryEntry>);
impl_json_store_deref!(CalcHistoryStore, CalcHistoryEntry);

impl CalcHistoryStore {
    pub fn open(path: impl AsRef<Path>) -> Self {
        Self(JsonFileStore::open(path))
    }

    pub fn entries(&self) -> &[CalcHistoryEntry] {
        &self.0.items
    }

    pub fn record(&mut self, expression: &str, display: &str, copy_text: &str, badge: &str) {
        let (expr, disp) = (expression.trim(), display.trim());
        if expr.is_empty() || disp.is_empty() {
            return;
        }
        self.0
            .items
            .retain(|e| !(e.expression == expr && e.copy_text == copy_text));
        self.0.items.insert(
            0,
            CalcHistoryEntry {
                expression: expr.to_string(),
                display: disp.to_string(),
                copy_text: copy_text.to_string(),
                badge: badge.to_string(),
                created_at: now_secs(),
            },
        );
        self.0.items.truncate(MAX_CALC_HISTORY);
        self.0.save();
    }

    pub fn remove_at(&mut self, index: usize) {
        if index < self.0.items.len() {
            self.0.items.remove(index);
            self.0.save();
        }
    }

    pub fn search(&self, query: &str) -> Vec<CalcHistoryEntry> {
        filter_items(&self.0.items, query, |e, q| {
            e.expression.to_ascii_lowercase().contains(q)
                || e.display.to_ascii_lowercase().contains(q)
                || e.badge.to_ascii_lowercase().contains(q)
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColorHistoryEntry {
    pub hex: String,
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub pinned: bool,
    pub picked_at: i64,
}

#[derive(Debug, Default)]
pub struct ColorHistoryStore(JsonFileStore<ColorHistoryEntry>);
impl_json_store_deref!(ColorHistoryStore, ColorHistoryEntry);

impl ColorHistoryStore {
    pub fn open(path: impl AsRef<Path>) -> Self {
        let mut s = Self(JsonFileStore::open(path));
        s.normalize();
        s
    }

    fn normalize(&mut self) {
        self.0.items.sort_by_key(|e| !e.pinned);
        self.0.items.truncate(MAX_COLOR_HISTORY);
    }

    pub fn reload(&mut self) {
        if self.0.reload() {
            self.normalize();
        }
    }

    pub fn record(&mut self, r: u8, g: u8, b: u8) -> ColorHistoryEntry {
        let hex = format!("#{r:02X}{g:02X}{b:02X}");
        let pinned = self
            .0
            .items
            .iter()
            .find(|e| e.hex.eq_ignore_ascii_case(&hex))
            .is_some_and(|e| e.pinned);
        self.0.items.retain(|e| !e.hex.eq_ignore_ascii_case(&hex));
        let entry = ColorHistoryEntry {
            hex,
            r,
            g,
            b,
            pinned,
            picked_at: now_secs(),
        };
        self.0.items.insert(0, entry.clone());
        self.normalize();
        self.0.save();
        entry
    }

    pub fn search(&self, query: &str) -> Vec<ColorHistoryEntry> {
        let mut results = filter_items(&self.0.items, query, |entry, q| {
            if entry.hex.to_ascii_lowercase().contains(q) {
                return true;
            }
            let color = color_from_rgb(entry.r, entry.g, entry.b);
            [
                PickerColorFormat::Rgb,
                PickerColorFormat::Hsl,
                PickerColorFormat::Oklch,
            ]
            .into_iter()
            .any(|fmt| fmt.format(color).to_ascii_lowercase().contains(q))
        });
        results.sort_by_key(|e| !e.pinned);
        results
    }

    pub fn toggle_pin(&mut self, hex: &str) -> Option<bool> {
        let target = hex.trim();
        let entry = self
            .0
            .items
            .iter_mut()
            .find(|e| e.hex.eq_ignore_ascii_case(target))?;
        entry.pinned = !entry.pinned;
        let new_pinned = entry.pinned;
        self.0.items.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.picked_at.cmp(&a.picked_at))
        });
        self.0.save();
        Some(new_pinned)
    }

    pub fn delete(&mut self, hex: &str) -> bool {
        let target = hex.trim();
        let before = self.0.items.len();
        self.0.items.retain(|e| !e.hex.eq_ignore_ascii_case(target));
        let removed = self.0.items.len() < before;
        if removed {
            self.0.save();
        }
        removed
    }

    pub fn clear_unpinned(&mut self) -> usize {
        let before = self.0.items.len();
        self.0.items.retain(|e| e.pinned);
        let removed = before.saturating_sub(self.0.items.len());
        if removed > 0 {
            self.0.save();
        }
        removed
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteItem {
    pub path: PathBuf,
    pub title: String,
    pub body: String,
    pub modified_ms: i64,
}

#[derive(Debug, Default)]
pub struct NotesStore {
    dir: PathBuf,
    notes: Vec<NoteItem>,
}

impl NotesStore {
    pub fn open(dir: impl AsRef<Path>) -> Self {
        let dir = dir.as_ref().to_path_buf();
        let _ = std::fs::create_dir_all(&dir);
        let mut store = Self {
            dir,
            notes: Vec::new(),
        };
        store.reload();
        store
    }

    pub fn reload(&mut self) {
        self.notes.clear();
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file()
                || !path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("md"))
            {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };
            let modified_ms = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let (title, body) = split_note_title_and_body(&path, &content);
            self.notes.push(NoteItem {
                path,
                title,
                body,
                modified_ms,
            });
        }
        self.notes.sort_by_key(|a| std::cmp::Reverse(a.modified_ms));
    }

    pub fn search(&self, query: &str) -> Vec<NoteItem> {
        filter_items(&self.notes, query, |n, q| {
            n.title.to_ascii_lowercase().contains(q) || n.body.to_ascii_lowercase().contains(q)
        })
    }

    pub fn create(&mut self, title: &str, body: &str) -> Result<NoteItem, String> {
        let _ = std::fs::create_dir_all(&self.dir);
        let clean_title = title.trim();
        if clean_title.is_empty() {
            return Err("note title cannot be empty".to_string());
        }
        let slug: String = clean_title
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect::<String>()
            .trim_matches('-')
            .chars()
            .take(40)
            .collect();
        let slug = if slug.is_empty() { "note" } else { &slug };
        let path = self.dir.join(format!("{slug}-{}.md", now_secs()));
        std::fs::write(&path, format!("# {clean_title}\n\n{}\n", body.trim()))
            .map_err(|e| e.to_string())?;
        self.reload();
        self.notes
            .iter()
            .find(|n| n.path == path)
            .cloned()
            .ok_or_else(|| "created note could not be reloaded".to_string())
    }

    pub fn delete(&mut self, path: &Path) {
        let _ = std::fs::remove_file(path);
        self.reload();
    }
}

fn split_note_title_and_body(path: &Path, content: &str) -> (String, String) {
    let mut lines = content.lines();
    if let Some(heading) = lines.next().and_then(|l| l.trim().strip_prefix("# ")) {
        let body = lines.collect::<Vec<_>>().join("\n").trim().to_string();
        return (heading.trim().to_string(), body);
    }
    let fallback = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled Note");
    (fallback.to_string(), content.trim().to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quicklink {
    pub name: String,
    pub url_template: String,
    #[serde(default)]
    pub alias: Option<String>,
}

impl Quicklink {
    pub fn needs_query(&self) -> bool {
        self.url_template.contains("{query}") || self.url_template.contains("{argument}")
    }

    pub fn expand_url(&self, query: &str) -> String {
        if self.needs_query() {
            let encoded = utf8_percent_encode(query.trim(), NON_ALPHANUMERIC).to_string();
            self.url_template
                .replace("{query}", &encoded)
                .replace("{argument}", &encoded)
        } else {
            self.url_template.clone()
        }
    }
}

#[derive(Debug, Default)]
pub struct QuicklinksStore(JsonFileStore<Quicklink>);
impl_json_store_deref!(QuicklinksStore, Quicklink);

impl QuicklinksStore {
    pub fn open(path: impl AsRef<Path>) -> Self {
        Self(JsonFileStore::open_or(path, Self::defaults))
    }

    pub fn defaults() -> Vec<Quicklink> {
        [
            (
                "Google Search",
                "https://www.google.com/search?q={query}",
                "g",
            ),
            ("GitHub Search", "https://github.com/search?q={query}", "gh"),
            (
                "YouTube Search",
                "https://www.youtube.com/results?search_query={query}",
                "yt",
            ),
            (
                "Crates.io Search",
                "https://crates.io/search?q={query}",
                "crates",
            ),
            (
                "MDN Web Docs",
                "https://developer.mozilla.org/en-US/search?q={query}",
                "mdn",
            ),
            (
                "Wikipedia",
                "https://en.wikipedia.org/wiki/Special:Search?search={query}",
                "wiki",
            ),
        ]
        .into_iter()
        .map(|(name, url, alias)| Quicklink {
            name: name.to_string(),
            url_template: url.to_string(),
            alias: Some(alias.to_string()),
        })
        .collect()
    }

    pub fn search(&self, query: &str) -> Vec<Quicklink> {
        filter_items(&self.0.items, query, |l, q| {
            l.name.to_ascii_lowercase().contains(q)
                || l.url_template.to_ascii_lowercase().contains(q)
                || l.alias
                    .as_deref()
                    .is_some_and(|a| a.to_ascii_lowercase().contains(q))
        })
    }

    pub fn add(&mut self, name: &str, url_template: &str) {
        let clean_name = name.trim().to_string();
        let clean_url = normalize_quicklink_url(url_template);
        if clean_name.is_empty() || clean_url.is_empty() {
            return;
        }
        self.0.items.insert(
            0,
            Quicklink {
                name: clean_name,
                url_template: clean_url,
                alias: None,
            },
        );
        self.0.save();
    }

    pub fn remove_by_name(&mut self, name: &str) {
        self.0.items.retain(|l| l.name != name);
        self.0.save();
    }
}

fn normalize_quicklink_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        String::new()
    } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    }
}

#[derive(Debug, Default)]
pub struct FavoritesStore(JsonFileStore<String>);
impl_json_store_deref!(FavoritesStore, String);

impl FavoritesStore {
    pub fn open(path: impl AsRef<Path>) -> Self {
        Self(JsonFileStore::open(path))
    }

    pub fn ids(&self) -> &[String] {
        &self.0.items
    }

    pub fn contains(&self, id: &str) -> bool {
        self.0.items.iter().any(|existing| existing == id)
    }

    pub fn toggle(&mut self, id: &str) -> bool {
        let pinned = if let Some(pos) = self.0.items.iter().position(|existing| existing == id) {
            self.0.items.remove(pos);
            false
        } else {
            self.0.items.insert(0, id.to_string());
            true
        };
        self.0.save();
        pinned
    }
}

pub struct FeatureStores {
    pub data_dir: PathBuf,
    pub home_dir: PathBuf,
    pub settings_file: PathBuf,
    pub clipboard: Mutex<Option<ClipboardStore>>,
    pub paste_queue: Mutex<PasteQueue>,
    emoji_index: OnceLock<EmojiIndex>,
    pub emoji_pins: Mutex<PinnedEmojiStore>,
    pub emoji_freq: Mutex<FrequentEmojiStore>,
    pub snippets: Mutex<SnippetsStore>,
    pub notes: Mutex<NotesStore>,
    pub quicklinks: Mutex<QuicklinksStore>,
    pub favorites: Mutex<FavoritesStore>,
    pub calc_history: Mutex<CalcHistoryStore>,
    pub color_history: Mutex<ColorHistoryStore>,
    pub file_indexing: Arc<AtomicBool>,
}

impl FeatureStores {
    pub fn open(paths: &Paths) -> Self {
        let _ = std::fs::create_dir_all(&paths.data_dir);
        let clipboard = match ClipboardStore::open(&paths.data_dir) {
            Ok(mut store) => {
                let _ = store.load();
                Some(store)
            }
            Err(error) => {
                eprintln!("yal: clipboard store unavailable: {error}");
                None
            }
        };
        let snippets_dir = paths.data_dir.join(SNIPPETS_DIR);
        let _ = std::fs::create_dir_all(&snippets_dir);
        let mut snippets = SnippetsStore::new(SnippetRepository::new(snippets_dir));
        let _ = snippets.start();

        Self {
            data_dir: paths.data_dir.clone(),
            home_dir: paths.home_dir.clone(),
            settings_file: paths.settings_file.clone(),
            clipboard: Mutex::new(clipboard),
            paste_queue: Mutex::new(PasteQueue::new()),
            emoji_index: OnceLock::new(),
            emoji_pins: Mutex::new(PinnedEmojiStore::open(paths.data_dir.join(EMOJI_PINS_FILE))),
            emoji_freq: Mutex::new(FrequentEmojiStore::open(
                paths.data_dir.join(EMOJI_FREQ_FILE),
            )),
            snippets: Mutex::new(snippets),
            notes: Mutex::new(NotesStore::open(paths.data_dir.join(NOTES_DIR))),
            quicklinks: Mutex::new(QuicklinksStore::open(paths.data_dir.join(QUICKLINKS_FILE))),
            favorites: Mutex::new(FavoritesStore::open(paths.data_dir.join(FAVORITES_FILE))),
            calc_history: Mutex::new(CalcHistoryStore::open(
                paths.data_dir.join(CALC_HISTORY_FILE),
            )),
            color_history: Mutex::new(ColorHistoryStore::open(
                paths.data_dir.join(COLOR_HISTORY_FILE),
            )),
            file_indexing: Arc::new(AtomicBool::new(false)),
        }
    }

    fn with_clip_mut<R>(&self, f: impl FnOnce(&mut ClipboardStore) -> R) -> Option<R> {
        lock_or_recover(&self.clipboard).as_mut().map(f)
    }

    pub fn record_clipboard_text(&self, text: &str, source: Option<&str>) {
        if text.is_empty() || text.chars().count() > tc_clipboard::store::MAX_TEXT_LENGTH {
            return;
        }
        self.with_clip_mut(|s| {
            let _ = s.add_text(text, source);
        });
        lock_or_recover(&self.paste_queue).note_external_change();
    }

    pub fn update_clipboard_text(
        &self,
        item: &ClipboardItem,
        text: &str,
    ) -> Result<Option<ClipboardItem>, String> {
        let mut guard = lock_or_recover(&self.clipboard);
        let Some(store) = guard.as_mut() else {
            return Err("Clipboard history is unavailable".to_string());
        };
        store.update_text(text, item).map_err(|err| match err {
            tc_clipboard::UpdateError::TooLong => {
                "Text exceeds the 32,000-character limit".to_string()
            }
            tc_clipboard::UpdateError::WriteFailed => {
                "Failed to save edited clipboard entry".to_string()
            }
        })
    }

    pub fn add_clipboard_text(&self, text: &str) -> Result<Option<ClipboardItem>, String> {
        if text.is_empty() {
            return Ok(None);
        }
        if text.chars().count() > tc_clipboard::store::MAX_TEXT_LENGTH {
            return Err("Text exceeds the 32,000-character limit".to_string());
        }
        let created = {
            let mut guard = lock_or_recover(&self.clipboard);
            let Some(store) = guard.as_mut() else {
                return Err("Clipboard history is unavailable".to_string());
            };
            store
                .add_text(text, Some("YAL"))
                .map_err(|_| "Failed to save clipboard copy".to_string())?;
            store
                .items()
                .first()
                .filter(|i| {
                    i.kind == tc_clipboard::ItemKind::Text && i.text.as_deref() == Some(text)
                })
                .cloned()
        };
        if created.is_some() {
            lock_or_recover(&self.paste_queue).note_external_change();
        }
        Ok(created)
    }

    pub fn record_clipboard_files(&self, paths: &[String], source: Option<&str>) {
        if paths.is_empty() {
            return;
        }
        self.with_clip_mut(|s| {
            let _ = s.add_files(paths, source);
        });
        lock_or_recover(&self.paste_queue).note_external_change();
    }

    pub fn record_clipboard_image(
        &self,
        width: u32,
        height: u32,
        rgba: &[u8],
        source: Option<&str>,
    ) {
        if width == 0 || height == 0 || rgba.is_empty() {
            return;
        }
        let Some(snapshot) = lock_or_recover(&self.clipboard)
            .as_ref()
            .map(ClipboardStore::image_capture_snapshot)
        else {
            lock_or_recover(&self.paste_queue).note_external_change();
            return;
        };

        let Some(png) = tc_clipboard::encode_png_rgba(width, height, rgba) else {
            lock_or_recover(&self.paste_queue).note_external_change();
            return;
        };
        if png.is_empty()
            || png.len() > tc_clipboard::store::MAX_IMAGE_PNG_BYTES
            || !png.starts_with(tc_clipboard::image_blob::PNG_SIGNATURE)
        {
            lock_or_recover(&self.paste_queue).note_external_change();
            return;
        }

        if let Some((_, existing_path)) = snapshot.newest_image.as_ref() {
            if std::fs::read(existing_path).ok().as_deref() == Some(png.as_slice()) {
                lock_or_recover(&self.paste_queue).note_external_change();
                return;
            }
        }

        if std::fs::create_dir_all(&snapshot.images_dir).is_err() {
            lock_or_recover(&self.paste_queue).note_external_change();
            return;
        }

        let id = tc_clipboard::store::new_entry_id();
        let tmp_path = snapshot.images_dir.join(format!(".{id}.png.tmp"));
        let final_path = snapshot.images_dir.join(format!("{id}.png"));
        if std::fs::write(&tmp_path, &png).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            lock_or_recover(&self.paste_queue).note_external_change();
            return;
        }
        if std::fs::rename(&tmp_path, &final_path).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            lock_or_recover(&self.paste_queue).note_external_change();
            return;
        }

        enum CommitStep {
            Committed,
            Failed,
            Recheck(String),
        }

        let step = {
            let mut guard = lock_or_recover(&self.clipboard);
            match guard.as_mut() {
                None => CommitStep::Failed,
                Some(store) => {
                    let current_newest = store.image_capture_snapshot().newest_image;
                    let changed_path = if current_newest != snapshot.newest_image {
                        current_newest.map(|(_, path)| path)
                    } else {
                        None
                    };
                    if let Some(path) = changed_path {
                        CommitStep::Recheck(path)
                    } else if store.commit_prepared_image(&id, source).is_ok() {
                        CommitStep::Committed
                    } else {
                        CommitStep::Failed
                    }
                }
            }
        };

        let committed = match step {
            CommitStep::Committed => true,
            CommitStep::Failed => false,
            CommitStep::Recheck(changed_path) => {
                if std::fs::read(&changed_path).ok().as_deref() == Some(png.as_slice()) {
                    false
                } else {
                    lock_or_recover(&self.clipboard)
                        .as_mut()
                        .is_some_and(|store| store.commit_prepared_image(&id, source).is_ok())
                }
            }
        };

        if !committed {
            let _ = std::fs::remove_file(&final_path);
        }
        lock_or_recover(&self.paste_queue).note_external_change();
    }

    pub fn load_clipboard_image_rgba(&self, item: &ClipboardItem) -> Option<(u32, u32, Vec<u8>)> {
        if item.kind != tc_clipboard::ItemKind::Image {
            return None;
        }
        let bytes = std::fs::read(item.image_path.as_deref()?).ok()?;
        tc_clipboard::decode_png_rgba(&bytes)
    }

    pub fn search_clipboard(&self, query: &str, filter: ClipboardFilter) -> Vec<ClipboardItem> {
        lock_or_recover(&self.clipboard)
            .as_ref()
            .map(|s| s.search(query, filter))
            .unwrap_or_default()
    }

    pub fn search_clipboard_view(
        &self,
        query: &str,
        filter: ClipboardViewFilter,
    ) -> Vec<ClipboardItem> {
        let items = self.search_clipboard(query, filter.store_filter());
        if filter == ClipboardViewFilter::Pinned {
            items.into_iter().filter(ClipboardItem::is_pinned).collect()
        } else {
            items
        }
    }

    pub fn paste_queue_add(&self, item: ClipboardItem) -> usize {
        lock_or_recover(&self.paste_queue).add(item)
    }

    pub fn paste_queue_len(&self) -> usize {
        lock_or_recover(&self.paste_queue).len()
    }

    pub fn paste_queue_clear(&self) -> usize {
        lock_or_recover(&self.paste_queue).clear()
    }

    pub fn paste_queue_pop_next(&self) -> PasteNext {
        self.paste_queue_pop_next_at(now_ms())
    }

    pub fn execute_paste_queue_next(
        &self,
        hotkeys: &crate::hotkeys::HotkeyController,
    ) -> Option<String> {
        let (item, remaining) = match self.paste_queue_pop_next() {
            PasteNext::Item { item, remaining } => (item, remaining),
            PasteNext::Settling => return None,
            PasteNext::Empty => return Some("Paste Queue Empty".to_string()),
        };
        match item.kind {
            tc_clipboard::ItemKind::Image => {
                if let Some((w, h, rgba)) = self.load_clipboard_image_rgba(&item) {
                    hotkeys.suppress_clipboard_for_ms(700);
                    let _ = tc_platform_win::paste_image_async(w, h, &rgba);
                }
            }
            tc_clipboard::ItemKind::File => {
                let paths = crate::screens::parse_clipboard_file_paths(&item);
                if !paths.is_empty() {
                    hotkeys.suppress_clipboard_for_ms(700);
                    let _ = tc_platform_win::paste_files_async(&paths);
                }
            }
            tc_clipboard::ItemKind::Text => {
                if let Some(text) = item.text.as_deref() {
                    hotkeys.suppress_clipboard_for_ms(700);
                    let _ = tc_platform_win::copy_and_paste_async(text);
                }
            }
        }
        Some(if remaining == 0 {
            "Paste Queue Complete".to_string()
        } else {
            format!("Pasted from Queue ({remaining} left)")
        })
    }

    pub fn paste_queue_pop_next_at(&self, now_ms: i64) -> PasteNext {
        let history: Vec<ClipboardItem> = lock_or_recover(&self.clipboard)
            .as_ref()
            .map(|s| s.items().to_vec())
            .unwrap_or_default();
        lock_or_recover(&self.paste_queue).pop_next(&history, now_ms)
    }

    pub fn toggle_clipboard_pin(&self, item: &ClipboardItem) {
        self.with_clip_mut(|s| {
            let _ = s.toggle_pinned(item);
        });
    }

    pub fn remove_clipboard_item(&self, item: &ClipboardItem) {
        self.with_clip_mut(|s| {
            let _ = s.remove(item);
        });
    }

    pub fn clear_unpinned_clipboard(&self) -> usize {
        self.with_clip_mut(|store| {
            let unpinned: Vec<ClipboardItem> = store
                .items()
                .iter()
                .filter(|i| !i.is_pinned())
                .cloned()
                .collect();
            unpinned
                .iter()
                .filter(|item| store.remove(item).is_ok())
                .count()
        })
        .unwrap_or(0)
    }

    pub fn promote_clipboard_item(&self, item: &ClipboardItem) {
        self.with_clip_mut(|s| {
            let _ = s.promote(item);
        });
    }

    pub fn emoji_index(&self) -> &EmojiIndex {
        self.emoji_index.get_or_init(EmojiIndex::load)
    }

    pub fn emoji_cells(&self, query: &str) -> Vec<tc_ui::GridCell> {
        let index = self.emoji_index();
        let pinned_glyphs = lock_or_recover(&self.emoji_pins).glyphs().to_vec();
        let freq = lock_or_recover(&self.emoji_freq);

        let trimmed = query.trim();
        if !trimmed.is_empty() {
            return index
                .search(trimmed, &freq, 160)
                .into_iter()
                .map(|entry| tc_ui::GridCell {
                    glyph: entry.glyph.clone(),
                    name: entry.name.clone(),
                    pinned: pinned_glyphs.iter().any(|g| g == &entry.glyph),
                })
                .collect();
        }

        let mut seen = HashSet::<String>::new();
        let mut cells = Vec::with_capacity(200);
        for glyph in &pinned_glyphs {
            if seen.insert(glyph.clone()) {
                let name = index
                    .entry(glyph)
                    .map(|e| e.name.clone())
                    .unwrap_or_else(|| "Pinned".to_string());
                cells.push(tc_ui::GridCell {
                    glyph: glyph.clone(),
                    name,
                    pinned: true,
                });
            }
        }
        for glyph in freq.top(32) {
            if seen.insert(glyph.clone()) {
                if let Some(entry) = index.entry(&glyph) {
                    cells.push(tc_ui::GridCell {
                        glyph: entry.glyph.clone(),
                        name: entry.name.clone(),
                        pinned: false,
                    });
                }
            }
        }
        for entry in index.entries().iter().take(240) {
            if seen.insert(entry.glyph.clone()) {
                cells.push(tc_ui::GridCell {
                    glyph: entry.glyph.clone(),
                    name: entry.name.clone(),
                    pinned: false,
                });
            }
        }
        cells
    }

    pub fn record_emoji_use(&self, glyph: &str) {
        lock_or_recover(&self.emoji_freq).record(glyph);
    }

    pub fn toggle_emoji_pin(&self, glyph: &str) {
        lock_or_recover(&self.emoji_pins).toggle(glyph);
    }

    pub fn search_snippets(&self, query: &str) -> Vec<StoredSnippet> {
        let guard = lock_or_recover(&self.snippets);
        let q = query.trim().to_ascii_lowercase();
        let q_no_bang = q.strip_prefix('!').unwrap_or(&q);
        guard
            .snippets()
            .iter()
            .filter(|record| {
                q.is_empty()
                    || record.snippet.name.to_ascii_lowercase().contains(&q)
                    || record.snippet.text.to_ascii_lowercase().contains(&q)
                    || record.snippet.keyword.as_deref().is_some_and(|kw| {
                        let kl = kw.to_ascii_lowercase();
                        kl.contains(&q) || kl.contains(q_no_bang)
                    })
            })
            .cloned()
            .collect()
    }

    pub fn find_snippet_by_keyword(&self, query: &str) -> Option<StoredSnippet> {
        let trimmed = query.trim();
        if trimmed.len() < 2 {
            return None;
        }
        let stripped = trimmed.strip_prefix('!').unwrap_or(trimmed);
        lock_or_recover(&self.snippets)
            .snippets()
            .iter()
            .find(|record| {
                record.snippet.is_enabled
                    && record.snippet.keyword.as_deref().is_some_and(|kw| {
                        let kw_clean = kw.trim().strip_prefix('!').unwrap_or(kw.trim());
                        !kw_clean.is_empty() && kw_clean.eq_ignore_ascii_case(stripped)
                    })
            })
            .cloned()
    }

    pub fn auto_expand_keywords(&self) -> Vec<String> {
        let guard = lock_or_recover(&self.snippets);
        let mut seen = HashSet::new();
        let mut keywords = Vec::new();
        for record in guard.snippets() {
            if !record.snippet.is_enabled {
                continue;
            }
            let Some(kw) = record
                .snippet
                .keyword
                .as_deref()
                .map(str::trim)
                .filter(|k| !k.is_empty())
            else {
                continue;
            };
            if seen.insert(kw.to_string()) {
                keywords.push(kw.to_string());
            }
            if kw.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) {
                let prefixed = format!("!{kw}");
                if seen.insert(prefixed.clone()) {
                    keywords.push(prefixed);
                }
            }
        }
        keywords
    }

    pub fn expand_snippet_keyword(&self, keyword: &str) -> Option<String> {
        let record = self.find_snippet_by_keyword(keyword)?;
        Some(self.expand_snippet(&record))
    }

    pub fn expand_snippet(&self, record: &StoredSnippet) -> String {
        let all_snippets = lock_or_recover(&self.snippets).snippets().to_vec();
        let mut clip_history: Vec<String> = lock_or_recover(&self.clipboard)
            .as_ref()
            .map(|s| {
                s.items()
                    .iter()
                    .filter_map(|i| i.plain_text().map(str::to_string))
                    .take(10)
                    .collect()
            })
            .unwrap_or_default();
        if clip_history.is_empty() {
            if let Some(current) = tc_platform_win::clipboard().read_text() {
                clip_history.push(current);
            }
        }
        let local_now = Zoned::now();
        let ctx = ExpansionContext::new(
            clip_history,
            "",
            local_now.timestamp(),
            "en_US",
            local_now.offset(),
        );
        SnippetTemplateEngine::expand(record, &all_snippets, &ctx, &BTreeMap::new()).text
    }

    pub fn create_snippet(
        &self,
        name: &str,
        keyword: Option<String>,
        text: String,
    ) -> Result<StoredSnippet, String> {
        let clean_kw = keyword
            .map(|k| k.trim().trim_start_matches('!').trim().to_string())
            .filter(|k| !k.is_empty());
        let snippet = Snippet::with_options(name.trim(), text, clean_kw, true, false);
        lock_or_recover(&self.snippets)
            .create(&snippet)
            .map_err(|e| e.to_string())
    }

    pub fn delete_snippet(&self, id: &str) {
        let _ = lock_or_recover(&self.snippets).delete(id);
    }

    pub fn record_calc(&self, expression: &str, display: &str, copy_text: &str, badge: &str) {
        lock_or_recover(&self.calc_history).record(expression, display, copy_text, badge);
    }

    pub fn latest_calc_numeric_answer(&self) -> Option<f64> {
        lock_or_recover(&self.calc_history)
            .entries()
            .iter()
            .find_map(|entry| crate::launcher::parse_numeric_answer(&entry.copy_text))
    }

    pub fn search_calc_history(&self, query: &str) -> Vec<CalcHistoryEntry> {
        lock_or_recover(&self.calc_history).search(query)
    }

    pub fn remove_calc_entry(&self, entry: &CalcHistoryEntry) {
        let mut guard = lock_or_recover(&self.calc_history);
        if let Some(pos) = guard
            .entries()
            .iter()
            .position(|e| e.expression == entry.expression && e.copy_text == entry.copy_text)
        {
            guard.remove_at(pos);
        }
    }

    pub fn record_picked_color(&self, r: u8, g: u8, b: u8) -> ColorHistoryEntry {
        lock_or_recover(&self.color_history).record(r, g, b)
    }

    pub fn color_history_items(&self, query: &str) -> Vec<ColorHistoryEntry> {
        lock_or_recover(&self.color_history).search(query)
    }

    pub fn toggle_pin_color(&self, hex: &str) -> Option<bool> {
        lock_or_recover(&self.color_history).toggle_pin(hex)
    }

    pub fn delete_color(&self, hex: &str) -> bool {
        lock_or_recover(&self.color_history).delete(hex)
    }

    pub fn clear_unpinned_colors(&self) -> usize {
        lock_or_recover(&self.color_history).clear_unpinned()
    }

    pub fn is_file_indexing(&self) -> bool {
        self.file_indexing.load(Ordering::Relaxed)
    }

    pub fn search_notes(&self, query: &str) -> Vec<NoteItem> {
        lock_or_recover(&self.notes).search(query)
    }

    pub fn create_note(&self, title: &str, body: &str) -> Result<NoteItem, String> {
        lock_or_recover(&self.notes).create(title, body)
    }

    pub fn delete_note(&self, path: &Path) {
        lock_or_recover(&self.notes).delete(path);
    }

    pub fn search_quicklinks(&self, query: &str) -> Vec<Quicklink> {
        lock_or_recover(&self.quicklinks).search(query)
    }

    pub fn add_quicklink(&self, name: &str, url_template: &str) {
        lock_or_recover(&self.quicklinks).add(name, url_template);
    }

    pub fn delete_quicklink(&self, name: &str) {
        lock_or_recover(&self.quicklinks).remove_by_name(name);
    }

    pub fn toggle_favorite(&self, id: &str) -> bool {
        lock_or_recover(&self.favorites).toggle(id)
    }

    pub fn favorite_ids(&self) -> Vec<String> {
        lock_or_recover(&self.favorites).ids().to_vec()
    }

    pub fn is_favorite(&self, id: &str) -> bool {
        lock_or_recover(&self.favorites).contains(id)
    }

    pub fn export_backup_to_desktop(&self) -> Result<(PathBuf, usize), String> {
        if self.settings_file.is_file() {
            let mirror = self.data_dir.join("settings.json");
            if mirror != self.settings_file {
                let _ = std::fs::copy(&self.settings_file, &mirror);
            }
        }
        let today = Zoned::now().date();
        let date = format!(
            "{:04}-{:02}-{:02}",
            today.year(),
            today.month(),
            today.day()
        );
        let desktop = self.home_dir.join("Desktop");
        let target_dir = if desktop.is_dir() {
            desktop
        } else {
            self.home_dir.clone()
        };
        let out = target_dir.join(format!("yal-backup-{date}.yalbackup.json"));
        let summary = tc_backup::export_backup(&self.data_dir, &out).map_err(|e| e.to_string())?;
        Ok((out, summary.files_processed))
    }

    pub fn import_backup_from(
        &self,
        path: &Path,
        settings: &tc_platform_win::WindowsSettings,
        launcher: &LauncherState,
    ) -> Result<usize, String> {
        let summary = tc_backup::import_backup(path, &self.data_dir).map_err(|e| e.to_string())?;
        let restored_settings = self.data_dir.join("settings.json");
        if restored_settings.is_file() && restored_settings != self.settings_file {
            if let Some(parent) = self.settings_file.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::copy(&restored_settings, &self.settings_file);
        }
        settings.reload();
        launcher.reload_ranking(self.data_dir.join(crate::launcher::RANKING_FILE));
        let _ = lock_or_recover(&self.snippets).start();
        lock_or_recover(&self.notes).reload();
        lock_or_recover(&self.quicklinks).reload();
        lock_or_recover(&self.favorites).reload();
        *lock_or_recover(&self.emoji_pins) =
            PinnedEmojiStore::open(self.data_dir.join(EMOJI_PINS_FILE));
        *lock_or_recover(&self.emoji_freq) =
            FrequentEmojiStore::open(self.data_dir.join(EMOJI_FREQ_FILE));
        *lock_or_recover(&self.calc_history) =
            CalcHistoryStore::open(self.data_dir.join(CALC_HISTORY_FILE));
        lock_or_recover(&self.color_history).reload();
        Ok(summary.files_processed)
    }

    pub fn import_raycast_snippets_from(&self, path: &Path) -> Result<usize, String> {
        let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let val: serde_json::Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let parsed = RaycastSnippetImport::parse(&val);
        if parsed.is_empty() {
            return Err("no valid Raycast snippets found in file".to_string());
        }
        let created = lock_or_recover(&self.snippets)
            .import_snippets(&parsed)
            .map_err(|e| e.to_string())?;
        Ok(created.len())
    }

    pub fn run_shell_command(command: &str) -> Result<String, String> {
        let plan = Shell::PowerShell
            .plan(command, &[], false, None)
            .map_err(|e| e.to_string())?;
        let mut running = ShellRunner::spawn(&plan).map_err(|e| e.to_string())?;
        let outcome = running.wait();
        if outcome.succeeded() {
            let out = outcome.stdout.trim();
            Ok(if out.is_empty() {
                "Command completed (no output)".to_string()
            } else {
                out.to_string()
            })
        } else {
            let msg = outcome.failure_message();
            Err(if msg.is_empty() {
                format!("Exited with status {}", outcome.status)
            } else {
                msg
            })
        }
    }

    pub fn trigger_file_index(
        &self,
        launcher: Arc<LauncherState>,
        handle_slot: Option<Arc<Mutex<Option<PaletteHandle>>>>,
    ) {
        if self
            .file_indexing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let flag = Arc::clone(&self.file_indexing);
        let db_path = self.data_dir.join(INDEX_FILE);
        let home_dir = self.home_dir.clone();

        let _ = std::thread::Builder::new()
            .name("yal-file-index".to_string())
            .spawn(move || {
                let roots = default_index_roots(&home_dir);
                if let Ok(mut store) = IndexStore::open(&db_path) {
                    if !launcher.has_file_search() {
                        if let Ok(reader) = IndexStore::open(&db_path) {
                            launcher.set_file_search(FileSearch::new(
                                reader,
                                home_dir.clone(),
                                Vec::new(),
                            ));
                        }
                    }
                    let _ = store.walk_batched(&roots, &IgnoreRules::defaults(), &home_dir);
                    let now_ns = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos() as i64)
                        .unwrap_or(0);
                    let _ = store.set_built_at(now_ns);
                    launcher.set_file_search(FileSearch::new(store, home_dir, Vec::new()));
                }
                flag.store(false, Ordering::Release);
                if let Some(slot) = handle_slot {
                    if let Some(handle) = *lock_or_recover(&slot) {
                        tc_ui::post_refresh(handle);
                    }
                }
            });
    }
}

const SKIPPED_PROFILE_DIRS: &[&str] = &[
    "contacts",
    "favorites",
    "links",
    "saved games",
    "searches",
    "3d objects",
    "intelgraphicsprofiles",
];

const PRIORITY_HOME_DIRS: &[&str] = &[
    "Desktop",
    "Documents",
    "Downloads",
    "Pictures",
    "Videos",
    "Music",
];

pub fn default_index_roots(home: &Path) -> Vec<PathBuf> {
    let rules = IgnoreRules::defaults();
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for name in PRIORITY_HOME_DIRS {
        let candidate = home.join(name);
        if is_indexable_home_subdir(&candidate, name, home, &rules)
            && seen.insert(name.to_ascii_lowercase())
        {
            roots.push(candidate);
        }
    }

    if let Ok(read_dir) = std::fs::read_dir(home) {
        let mut extras: Vec<(String, PathBuf)> = Vec::new();
        for entry in read_dir.flatten() {
            let path = entry.path();
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let key = name.to_ascii_lowercase();
            if !seen.contains(&key) && is_indexable_home_subdir(&path, &name, home, &rules) {
                seen.insert(key.clone());
                extras.push((key, path));
            }
        }
        extras.sort_by(|a, b| a.0.cmp(&b.0));
        roots.extend(extras.into_iter().map(|(_, p)| p));
    }

    if roots.is_empty() && home.is_dir() {
        roots.push(home.to_path_buf());
    }
    roots
}

fn is_indexable_home_subdir(path: &Path, name: &str, home: &Path, rules: &IgnoreRules) -> bool {
    if name.starts_with('.')
        || SKIPPED_PROFILE_DIRS.contains(&name.to_ascii_lowercase().as_str())
        || rules.is_ignored(name, path, home)
    {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    let ft = meta.file_type();
    if !ft.is_dir() || ft.is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const MASK: u32 = 0x0002 | 0x0004 | 0x0400;
        if meta.file_attributes() & MASK != 0 {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calc_history_records_deduplicates_and_searches() {
        let dir = std::env::temp_dir().join(format!(
            "yal-calc-hist-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("calc-history.json");
        let mut store = CalcHistoryStore::open(&path);
        store.record("100 USD to INR", "8,440.00 INR", "8440.00 INR", "INR");
        store.record("2+2", "4", "4", "Result");
        store.record("100 USD to INR", "8,440.00 INR", "8440.00 INR", "INR");
        assert_eq!(store.entries().len(), 2);
        assert_eq!(store.entries()[0].expression, "100 USD to INR");
        assert_eq!(store.search("inr").len(), 1);

        let reloaded = CalcHistoryStore::open(&path);
        assert_eq!(reloaded.entries().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quicklink_expands_both_query_and_argument_placeholders() {
        let q1 = Quicklink {
            name: "GitHub".to_string(),
            url_template: "https://github.com/search?q={query}".to_string(),
            alias: Some("gh".to_string()),
        };
        assert!(q1.needs_query());
        assert_eq!(
            q1.expand_url("rust win32"),
            "https://github.com/search?q=rust%20win32"
        );

        let q2 = Quicklink {
            name: "Docs".to_string(),
            url_template: "https://docs.rs/{argument}".to_string(),
            alias: None,
        };
        assert!(q2.needs_query());
        assert_eq!(q2.expand_url("serde json"), "https://docs.rs/serde%20json");

        let q3 = Quicklink {
            name: "Direct".to_string(),
            url_template: "https://example.com".to_string(),
            alias: None,
        };
        assert!(!q3.needs_query());
        assert_eq!(q3.expand_url("ignored"), "https://example.com");
    }

    #[test]
    fn clipboard_view_filter_cycles_in_order() {
        let mut current = ClipboardViewFilter::All;
        let mut visited = Vec::new();
        for _ in 0..ClipboardViewFilter::ALL.len() {
            visited.push((current, current.label()));
            current = current.next();
        }
        assert_eq!(current, ClipboardViewFilter::All);
        assert_eq!(
            visited,
            vec![
                (ClipboardViewFilter::All, "All"),
                (ClipboardViewFilter::Text, "Text"),
                (ClipboardViewFilter::Images, "Images"),
                (ClipboardViewFilter::Files, "Files"),
                (ClipboardViewFilter::Links, "Links"),
                (ClipboardViewFilter::Colors, "Colors"),
                (ClipboardViewFilter::Pinned, "Pinned"),
            ]
        );
        assert_eq!(
            ClipboardViewFilter::Pinned.store_filter(),
            ClipboardFilter::All
        );
        assert_eq!(
            ClipboardViewFilter::Images.store_filter(),
            ClipboardFilter::Image
        );
    }

    #[test]
    fn paste_queue_supports_fifo_explicit_items_and_history_sequence_walk() {
        let mut first = ClipboardItem::text("first", None);
        first.id = "id-1".to_string();
        let mut second = ClipboardItem::text("second", None);
        second.id = "id-2".to_string();
        let mut third = ClipboardItem::text("third", None);
        third.id = "id-3".to_string();

        let mut queue = PasteQueue::new();
        assert_eq!(queue.len(), 0);
        assert_eq!(queue.add(first.clone()), 1);
        assert_eq!(queue.add(second.clone()), 2);
        assert_eq!(queue.len(), 2);

        match queue.pop_next(&[], 1_000) {
            PasteNext::Item { item, remaining } => {
                assert_eq!(item.plain_text(), Some("first"));
                assert_eq!(remaining, 1);
            }
            other => panic!("expected first fifo item, got {other:?}"),
        }
        assert_eq!(queue.pop_next(&[], 1_100), PasteNext::Settling);
        assert_eq!(queue.clear(), 1);
        assert_eq!(queue.len(), 0);

        let history = vec![third, second, first];
        match queue.pop_next(&history, 10_000) {
            PasteNext::Item { item, remaining } => {
                assert_eq!(item.plain_text(), Some("third"));
                assert_eq!(remaining, 2);
            }
            other => panic!("expected history 1, got {other:?}"),
        }

        assert_eq!(queue.pop_next(&history, 10_100), PasteNext::Settling);

        match queue.pop_next(&history, 10_500) {
            PasteNext::Item { item, remaining } => {
                assert_eq!(item.plain_text(), Some("second"));
                assert_eq!(remaining, 1);
            }
            other => panic!("expected history 2, got {other:?}"),
        }

        queue.note_external_change();
        match queue.pop_next(&history, 10_900) {
            PasteNext::Item { item, remaining } => {
                assert_eq!(item.plain_text(), Some("third"));
                assert_eq!(remaining, 2);
            }
            other => panic!("expected restarted walk after external copy, got {other:?}"),
        }

        assert!(matches!(
            queue.pop_next(&history, 11_300),
            PasteNext::Item { remaining: 1, .. }
        ));
        assert!(matches!(
            queue.pop_next(&history, 11_700),
            PasteNext::Item { remaining: 0, .. }
        ));

        assert_eq!(queue.pop_next(&history, 12_100), PasteNext::Empty);

        match queue.pop_next(&history, 12_500) {
            PasteNext::Item { item, remaining } => {
                assert_eq!(item.plain_text(), Some("third"));
                assert_eq!(remaining, 2);
            }
            other => panic!("expected restarted walk, got {other:?}"),
        }
    }

    #[test]
    fn snippets_auto_expand_keywords_and_template_placeholders() {
        let dir = std::env::temp_dir().join(format!(
            "yal-features-snippets-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let paths = Paths {
            data_dir: dir.join("data"),
            cache_dir: dir.join("cache"),
            home_dir: dir.join("home"),
            settings_file: dir.join("settings.json"),
        };
        let stores = FeatureStores::open(&paths);
        stores.record_clipboard_text("clip-payload", None);
        stores
            .create_snippet(
                "Meta",
                Some("meta".to_string()),
                "d={date}|t={time}|dt={datetime}|u={uuid}|c={clipboard}".to_string(),
            )
            .expect("create snippet");

        let keywords = stores.auto_expand_keywords();
        assert!(keywords.contains(&"meta".to_string()));
        assert!(keywords.contains(&"!meta".to_string()));

        let expanded_bare = stores
            .expand_snippet_keyword("meta")
            .expect("expand bare keyword");
        let expanded_bang = stores
            .expand_snippet_keyword("!meta")
            .expect("expand bang keyword");
        for expanded in [&expanded_bare, &expanded_bang] {
            assert!(!expanded.contains("{date}"));
            assert!(!expanded.contains("{time}"));
            assert!(!expanded.contains("{datetime}"));
            assert!(!expanded.contains("{uuid}"));
            assert!(!expanded.contains("{clipboard}"));
            assert!(expanded.ends_with("|c=clip-payload"));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_index_roots_discovers_user_project_dirs_and_skips_noise() {
        let dir = std::env::temp_dir().join(format!(
            "yal-index-roots-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in [
            "Desktop",
            "Documents",
            "development",
            "tools",
            "AppData",
            "node_modules",
            ".vscode",
            ".cache",
            "Contacts",
        ] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }

        let roots = default_index_roots(&dir);
        let names: Vec<String> = roots
            .iter()
            .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_string))
            .collect();
        assert_eq!(names, vec!["Desktop", "Documents", "development", "tools"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn color_history_dedup_pins_sort_cap_search_mutations_and_reload() {
        let dir = std::env::temp_dir().join(format!(
            "yal-color-hist-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let path = dir.join(COLOR_HISTORY_FILE);
        let mut store = ColorHistoryStore::open(&path);

        let coral = store.record(255, 87, 51);
        assert_eq!(coral.hex, "#FF5733");
        assert!(!coral.pinned);
        let sky = store.record(14, 165, 233);
        assert_eq!(sky.hex, "#0EA5E9");
        let mint = store.record(16, 185, 129);
        assert_eq!(mint.hex, "#10B981");

        let hexes = |items: &[ColorHistoryEntry]| -> Vec<String> {
            items.iter().map(|e| e.hex.clone()).collect()
        };
        assert_eq!(
            hexes(&store.search("")),
            vec!["#10B981", "#0EA5E9", "#FF5733"]
        );

        assert_eq!(store.toggle_pin("#ff5733"), Some(true));
        assert_eq!(store.toggle_pin("#000000"), None);
        assert_eq!(
            hexes(&store.search("")),
            vec!["#FF5733", "#10B981", "#0EA5E9"]
        );

        assert_eq!(store.toggle_pin("#0ea5e9"), Some(true));
        let re_coral = store.record(255, 87, 51);
        assert!(re_coral.pinned);
        let after_repick = store.search("");
        assert_eq!(after_repick.len(), 3);
        assert_eq!(after_repick[0].hex, "#FF5733");
        assert!(after_repick[0].pinned);
        assert_eq!(after_repick[1].hex, "#0EA5E9");
        assert!(after_repick[1].pinned);
        assert_eq!(after_repick[2].hex, "#10B981");
        assert!(!after_repick[2].pinned);

        let coral_val = color_from_rgb(255, 87, 51);
        let rgb_str = PickerColorFormat::Rgb.format(coral_val);
        let hsl_str = PickerColorFormat::Hsl.format(coral_val);
        let oklch_str = PickerColorFormat::Oklch.format(coral_val);
        for q in ["ff5733", &rgb_str.to_uppercase(), &hsl_str, &oklch_str] {
            let found = store.search(q);
            assert!(
                found.iter().any(|e| e.hex == "#FF5733"),
                "expected query `{q}` to match #FF5733"
            );
        }

        let reopened = ColorHistoryStore::open(&path);
        assert_eq!(reopened.search(""), store.search(""));

        assert_eq!(store.toggle_pin("#0EA5E9"), Some(false));
        assert!(store.delete("#10b981"));
        assert!(!store.delete("#10b981"));
        assert_eq!(store.clear_unpinned(), 1);
        assert_eq!(hexes(&store.search("")), vec!["#FF5733"]);

        for idx in 0..120u8 {
            store.record(idx, idx.wrapping_mul(2), idx.wrapping_mul(3));
        }
        let capped = store.search("");
        assert_eq!(capped.len(), MAX_COLOR_HISTORY);
        assert_eq!(capped[0].hex, "#FF5733");
        assert!(capped[0].pinned);
        assert_eq!(capped[1].hex, format!("#{:02X}{:02X}{:02X}", 119, 238, 101));

        let mut reloaded = ColorHistoryStore::open(dir.join("other.json"));
        reloaded.path = path;
        reloaded.reload();
        assert_eq!(reloaded.search("").len(), MAX_COLOR_HISTORY);
        assert_eq!(reloaded.search("")[0].hex, "#FF5733");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn feature_stores_color_history_methods_round_trip() {
        let dir = std::env::temp_dir().join(format!(
            "yal-features-colors-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let paths = Paths {
            data_dir: dir.join("data"),
            cache_dir: dir.join("cache"),
            home_dir: dir.join("home"),
            settings_file: dir.join("settings.json"),
        };
        let stores = FeatureStores::open(&paths);
        let first = stores.record_picked_color(17, 34, 51);
        assert_eq!(first.hex, "#112233");
        stores.record_picked_color(68, 85, 102);
        assert_eq!(stores.toggle_pin_color("#112233"), Some(true));
        let items = stores.color_history_items("");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].hex, "#112233");
        assert_eq!(stores.clear_unpinned_colors(), 1);
        assert!(stores.delete_color("#112233"));
        assert!(stores.color_history_items("").is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_clipboard_text_updates_in_place_and_validates_bounds() {
        let dir = std::env::temp_dir().join(format!(
            "yal-features-clip-update-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let paths = Paths {
            data_dir: dir.join("data"),
            cache_dir: dir.join("cache"),
            home_dir: dir.join("home"),
            settings_file: dir.join("settings.json"),
        };
        let stores = FeatureStores::open(&paths);
        stores.record_clipboard_text("original text", Some("Notepad"));

        let original = stores
            .search_clipboard("", ClipboardFilter::All)
            .into_iter()
            .next()
            .expect("recorded item");
        stores.toggle_clipboard_pin(&original);
        let pinned = stores
            .search_clipboard("", ClipboardFilter::All)
            .into_iter()
            .next()
            .expect("pinned item");
        assert!(pinned.pinned_at.is_some());

        let updated = stores
            .update_clipboard_text(&pinned, "edited text")
            .expect("update succeeds")
            .expect("item exists");
        assert_eq!(updated.id, pinned.id);
        assert_eq!(updated.pinned_at, pinned.pinned_at);
        assert_eq!(updated.text.as_deref(), Some("edited text"));

        let persisted = stores
            .search_clipboard("", ClipboardFilter::All)
            .into_iter()
            .next()
            .expect("persisted item");
        assert_eq!(persisted.id, pinned.id);
        assert_eq!(persisted.pinned_at, pinned.pinned_at);
        assert_eq!(persisted.text.as_deref(), Some("edited text"));

        let too_long = "x".repeat(tc_clipboard::store::MAX_TEXT_LENGTH + 1);
        let err = stores
            .update_clipboard_text(&pinned, &too_long)
            .expect_err("over-limit text must fail");
        assert_eq!(err, "Text exceeds the 32,000-character limit");

        let mut missing = ClipboardItem::text("missing", None);
        missing.id = "nonexistent-entry-id".to_string();
        assert_eq!(
            stores
                .update_clipboard_text(&missing, "still missing")
                .expect("missing entry returns Ok(None)"),
            None
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_clipboard_text_creates_distinct_copy_and_validates_bounds() {
        let dir = std::env::temp_dir().join(format!(
            "yal-features-clip-add-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let paths = Paths {
            data_dir: dir.join("data"),
            cache_dir: dir.join("cache"),
            home_dir: dir.join("home"),
            settings_file: dir.join("settings.json"),
        };
        let stores = FeatureStores::open(&paths);
        stores.record_clipboard_text("original entry", Some("Notepad"));
        let original = stores
            .search_clipboard("", ClipboardFilter::All)
            .into_iter()
            .next()
            .expect("original entry");

        let created = stores
            .add_clipboard_text("saved copy")
            .expect("add copy succeeds")
            .expect("new entry returned");
        assert_ne!(created.id, original.id);
        assert_eq!(created.text.as_deref(), Some("saved copy"));
        assert_eq!(created.source_bundle_id.as_deref(), Some("YAL"));

        let all = stores.search_clipboard("", ClipboardFilter::All);
        assert_eq!(all.len(), 2);
        assert!(all
            .iter()
            .any(|i| i.id == original.id && i.text.as_deref() == Some("original entry")));
        assert!(all
            .iter()
            .any(|i| i.id == created.id && i.text.as_deref() == Some("saved copy")));

        assert_eq!(
            stores
                .add_clipboard_text("")
                .expect("empty returns Ok(None)"),
            None
        );

        let too_long = "y".repeat(tc_clipboard::store::MAX_TEXT_LENGTH + 1);
        let err = stores
            .add_clipboard_text(&too_long)
            .expect_err("over-limit text must fail");
        assert_eq!(err, "Text exceeds the 32,000-character limit");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn record_clipboard_image_deduplicates_and_cleans_up_orphans() {
        let dir = std::env::temp_dir().join(format!(
            "yal-features-clip-img-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let paths = Paths {
            data_dir: dir.join("data"),
            cache_dir: dir.join("cache"),
            home_dir: dir.join("home"),
            settings_file: dir.join("settings.json"),
        };
        let stores = FeatureStores::open(&paths);

        let width = 4u32;
        let height = 4u32;
        let rgba: Vec<u8> = (0..(width * height * 4) as usize)
            .map(|i| (i % 256) as u8)
            .collect();

        stores.record_clipboard_image(width, height, &rgba, Some("SnippingTool"));
        stores.record_clipboard_image(width, height, &rgba, Some("SnippingTool"));

        let items = stores.search_clipboard("", ClipboardFilter::Images);
        assert_eq!(items.len(), 1);
        assert_eq!(
            stores.load_clipboard_image_rgba(&items[0]),
            Some((width, height, rgba))
        );

        let images_dir = paths.data_dir.join("images");
        let files: Vec<_> = std::fs::read_dir(&images_dir)
            .expect("read images dir")
            .filter_map(Result::ok)
            .collect();
        assert_eq!(
            files.len(),
            1,
            "deduplicated capture must not leave orphan blobs"
        );

        // When the store is unavailable, no orphan files are written.
        *lock_or_recover(&stores.clipboard) = None;
        let other_rgba = vec![200u8; (width * height * 4) as usize];
        stores.record_clipboard_image(width, height, &other_rgba, Some("SnippingTool"));
        let files_after: Vec<_> = std::fs::read_dir(&images_dir)
            .expect("read images dir")
            .filter_map(Result::ok)
            .collect();
        assert_eq!(files_after.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_clipboard_is_not_blocked_by_concurrent_image_capture() {
        let dir = std::env::temp_dir().join(format!(
            "yal-features-clip-concurrent-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let paths = Paths {
            data_dir: dir.join("data"),
            cache_dir: dir.join("cache"),
            home_dir: dir.join("home"),
            settings_file: dir.join("settings.json"),
        };
        let stores = Arc::new(FeatureStores::open(&paths));
        stores.record_clipboard_text("alpha searchable text", Some("Notepad"));

        let width = 1280u32;
        let height = 720u32;
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        for (i, byte) in rgba.iter_mut().enumerate() {
            *byte = ((i.wrapping_mul(31)) & 0xff) as u8;
        }

        let writer_stores = Arc::clone(&stores);
        let writer = std::thread::spawn(move || {
            writer_stores.record_clipboard_image(width, height, &rgba, Some("SnippingTool"));
        });

        let mut max_search_ms = 0.0f64;
        for _ in 0..10 {
            let start = std::time::Instant::now();
            let hits = stores.search_clipboard("searchable", ClipboardFilter::All);
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            if elapsed_ms > max_search_ms {
                max_search_ms = elapsed_ms;
            }
            assert_eq!(hits.len(), 1);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }

        writer.join().expect("image writer finished");
        assert!(
            max_search_ms < 100.0,
            "search_clipboard stalled for {max_search_ms:.2} ms during image capture"
        );
        assert_eq!(
            stores.search_clipboard("", ClipboardFilter::Images).len(),
            1
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
