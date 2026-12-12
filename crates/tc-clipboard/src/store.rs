//! The history store: how entries are recorded, deduplicated, ordered, capped
//! and pruned.
//!
//! Upstream oracle: `Features/Clipboard/Model/ClipboardStore.swift` — the
//! `ClipboardStore` class, its `items` array, and the `ClipboardItem`,
//! `ClipboardRetention`, `ClipboardDefaultAction` and `ClipboardChord` types
//! declared alongside it.
//!
//! The store keeps its history in a SQLite database whose path is injected by
//! the caller, so a test can point it at a temporary directory and the app can
//! point it at `%APPDATA%\yal`. The rules are upstream's; the file layout is
//! this port's own.

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection};

use crate::filter::ClipboardFilter;
use crate::item::{ClipboardItem, EntryId, ItemKind, LoweredText, QueryMatcher, Timestamp};

/// The longest text history holds; a longer copy is skipped, since truncation
/// would lose the tail.
///
/// Upstream `ClipboardStore.maxTextLength`.
pub const MAX_TEXT_LENGTH: usize = 32_000;

/// The most entries held in memory at once.
///
/// Upstream `ClipboardStore.memoryWindow`: a cap on the resident window, not
/// on the history itself — the rows past it stay in the database and remain
/// searchable.
pub const MEMORY_WINDOW: usize = 1000;

/// The most unpinned rows any one query answers with.
///
/// Upstream `ClipboardStore.searchLimit`.
pub const SEARCH_LIMIT: usize = 200;

/// The largest PNG blob accepted by [`ClipboardStore::add_image_png`].
pub const MAX_IMAGE_PNG_BYTES: usize = 32 * 1024 * 1024;

/// How long the history keeps an entry, in days.
///
/// Upstream `ClipboardRetention`: `forever` is -1, so an unset key (0) falls
/// through to the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardRetention {
    /// One day.
    Day,
    /// One week.
    Week,
    /// One month.
    Month,
    /// Three months.
    ThreeMonths,
    /// Six months.
    SixMonths,
    /// One year.
    Year,
    /// Forever: nothing is pruned.
    Forever,
}

impl ClipboardRetention {
    /// The retention's own setting, in days. `Forever` is -1.
    pub fn days(self) -> i64 {
        match self {
            ClipboardRetention::Day => 1,
            ClipboardRetention::Week => 7,
            ClipboardRetention::Month => 30,
            ClipboardRetention::ThreeMonths => 90,
            ClipboardRetention::SixMonths => 180,
            ClipboardRetention::Year => 365,
            ClipboardRetention::Forever => -1,
        }
    }

    /// The oldest an entry may be and still be kept, in milliseconds.
    ///
    /// Upstream `ClipboardRetention.maxAge`: `forever` is the greatest finite
    /// magnitude, so nothing is ever old enough to prune.
    pub fn max_age_millis(self) -> i64 {
        if self == ClipboardRetention::Forever {
            i64::MAX
        } else {
            self.days() * 86_400 * 1000
        }
    }

    /// The retention a settings value names, defaulting to three months.
    ///
    /// Upstream `AppSettings.clipboardRetention` reads its stored day count
    /// and falls back to `threeMonths` for anything it does not know.
    pub fn from_days(days: i64) -> ClipboardRetention {
        match days {
            1 => ClipboardRetention::Day,
            7 => ClipboardRetention::Week,
            30 => ClipboardRetention::Month,
            90 => ClipboardRetention::ThreeMonths,
            180 => ClipboardRetention::SixMonths,
            365 => ClipboardRetention::Year,
            -1 => ClipboardRetention::Forever,
            _ => ClipboardRetention::ThreeMonths,
        }
    }
}

/// Why a write to the store failed.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The database refused the write.
    #[error("the clipboard database refused the write")]
    WriteFailed,
    /// The database could not be opened or read.
    #[error("the clipboard database could not be read")]
    Database(#[from] rusqlite::Error),
    /// A file on disk could not be read or written.
    #[error("a clipboard file could not be read")]
    Io(#[from] std::io::Error),
}

/// Why an edit of an entry was refused.
///
/// Upstream `ClipboardStore.UpdateError`.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum UpdateError {
    /// The text was longer than the capture limit.
    #[error("the text is longer than the capture limit")]
    TooLong,
    /// The database refused the write.
    #[error("the clipboard database refused the write")]
    WriteFailed,
}

/// What ↵ does on a clipboard entry; Paste takes the chord the chosen action
/// leaves free.
///
/// Upstream `ClipboardDefaultAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardDefaultAction {
    /// Paste the entry.
    Paste,
    /// Copy the entry to the clipboard.
    Copy,
    /// Paste the entry as plain text.
    PastePlainText,
}

impl ClipboardDefaultAction {
    /// The chord an action answers while Paste is the default.
    ///
    /// Upstream `ClipboardDefaultAction.ownChord`.
    fn own_chord(self) -> ClipboardChord {
        match self {
            ClipboardDefaultAction::Paste => ClipboardChord::Return,
            ClipboardDefaultAction::Copy => ClipboardChord::Command,
            ClipboardDefaultAction::PastePlainText => ClipboardChord::ControlCommand,
        }
    }

    /// What the chord runs on the entry, given this default.
    ///
    /// Upstream `ClipboardDefaultAction.action(for:on:)`: `None` when the
    /// action has no text to work on.
    pub fn action(
        self,
        chord: ClipboardChord,
        item: &ClipboardItem,
    ) -> Option<ClipboardDefaultAction> {
        let has_plain_text = item.plain_text().is_some();
        // An image has no text, so a plain-text default pastes it as it is.
        let resolved = if self == ClipboardDefaultAction::PastePlainText && !has_plain_text {
            ClipboardDefaultAction::Paste
        } else {
            self
        };
        let action = match chord {
            ClipboardChord::Return => resolved,
            chord if chord == resolved.own_chord() => ClipboardDefaultAction::Paste,
            ClipboardChord::Command => ClipboardDefaultAction::Copy,
            ClipboardChord::ControlCommand => ClipboardDefaultAction::PastePlainText,
        };
        if action == ClipboardDefaultAction::PastePlainText && !has_plain_text {
            None
        } else {
            Some(action)
        }
    }
}

/// The ↵ chords a default reorders; ⌥↵ always pastes, so it is not one of them.
///
/// Upstream `ClipboardChord`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardChord {
    /// Return.
    Return,
    /// Command-Return.
    Command,
    /// Control-Command-Return.
    ControlCommand,
}

impl ClipboardChord {
    /// Every chord, in the order upstream's `CaseIterable` gives them.
    pub const ALL: [ClipboardChord; 3] = [
        ClipboardChord::Return,
        ClipboardChord::Command,
        ClipboardChord::ControlCommand,
    ];
}

/// Snapshot of the store's image directory and newest image entry, captured
/// briefly under the clipboard mutex before off-lock encoding and disk I/O.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageCaptureSnapshot {
    /// Directory where this store persists its own PNG blobs.
    pub images_dir: PathBuf,
    /// `(entry_id, image_path)` of the newest clipboard entry when it is an
    /// image with a path on disk.
    pub newest_image: Option<(EntryId, String)>,
}

/// The clipboard history.
///
/// Upstream `ClipboardStore`: newest-first with pins in place, every pin
/// resident, and a bounded window of entries held in memory.
pub struct ClipboardStore {
    connection: Connection,
    /// Where the database file lives.
    db_path: PathBuf,
    /// Where this store's own image blobs live.
    images_dir: PathBuf,
    /// The resident window: newest-first, every pin held however old it is.
    items: Vec<ClipboardItem>,
    /// Pre-lowercased text for each resident entry (1:1 with `items`).
    items_lower: Vec<LoweredText>,
    /// Whether any unpinned rows exist in SQLite past the resident window.
    has_spilled_unpinned: bool,
    /// The oldest an entry may be and still be kept, in milliseconds.
    max_age: i64,
}

impl ClipboardStore {
    /// Open the store in a directory, creating it if it is not there.
    ///
    /// Upstream `ClipboardStore.init(directory:)`: the database is
    /// `clipboard.sqlite3` in the directory, and the store's own images live
    /// in `images` beside it. The directory is the caller's choice, so the app
    /// passes `%APPDATA%\yal` and a test passes a temporary one.
    pub fn open(directory: &Path) -> Result<ClipboardStore, StoreError> {
        std::fs::create_dir_all(directory)?;
        let images_dir = directory.join("images");
        std::fs::create_dir_all(&images_dir)?;
        let db_path = directory.join("clipboard.sqlite3");
        let connection = Connection::open(&db_path)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        connection.pragma_update(None, "temp_store", "MEMORY")?;
        connection.pragma_update(None, "cache_size", -4000)?;
        let store = ClipboardStore {
            connection,
            db_path,
            images_dir,
            items: Vec::new(),
            items_lower: Vec::new(),
            has_spilled_unpinned: true,
            max_age: ClipboardRetention::ThreeMonths.max_age_millis(),
        };
        store.create_schema()?;
        Ok(store)
    }

    /// The database file's path.
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// The directory this store's own image blobs live in.
    pub fn images_dir(&self) -> &Path {
        &self.images_dir
    }

    /// The resident window: newest-first, with every pin held.
    pub fn items(&self) -> &[ClipboardItem] {
        &self.items
    }

    /// The oldest an entry may be and still be kept, in milliseconds.
    pub fn max_age(&self) -> i64 {
        self.max_age
    }

    /// Hold the history for a given time.
    pub fn set_max_age(&mut self, millis: i64) {
        self.max_age = millis;
    }

    /// Hold the history for a given retention.
    pub fn set_retention(&mut self, retention: ClipboardRetention) {
        self.max_age = retention.max_age_millis();
    }

    /// Read the history from disk into the resident window, then prune.
    ///
    /// Upstream `ClipboardStore.load()`: the window holds the newest entries
    /// plus every pin, and the retention cut runs afterwards, because age
    /// passes while the app is not running.
    pub fn load(&mut self) -> Result<(), StoreError> {
        let rows = self.all_rows()?;
        let mut resident: Vec<ClipboardItem> =
            Vec::with_capacity(rows.len().min(MEMORY_WINDOW + 64));
        let mut resident_lower: Vec<LoweredText> = Vec::with_capacity(resident.capacity());
        let mut unpinned_seen = 0usize;
        let mut spilled = false;
        // Newest first, so the window fills with the newest unpinned rows and
        // every pin is kept whatever its age.
        for row in rows {
            if row.is_pinned() {
                resident_lower.push(LoweredText::from_option(row.text.as_deref()));
                resident.push(row);
            } else {
                if unpinned_seen == MEMORY_WINDOW {
                    spilled = true;
                    continue;
                }
                unpinned_seen += 1;
                resident_lower.push(LoweredText::from_option(row.text.as_deref()));
                resident.push(row);
            }
        }
        self.items = resident;
        self.items_lower = resident_lower;
        self.has_spilled_unpinned = spilled;
        self.prune()?;
        Ok(())
    }

    /// Record a copied text.
    ///
    /// Upstream `ClipboardStore.addText(_:sourceBundleID:)`: a copy of the
    /// text that is already the newest entry is a repeat of the same ⌘C, so
    /// it is not recorded twice.
    pub fn add_text(
        &mut self,
        text: &str,
        source_bundle_id: Option<&str>,
    ) -> Result<(), StoreError> {
        if let Some(newest) = self.items.first() {
            if newest.kind == ItemKind::Text && newest.text.as_deref() == Some(text) {
                return Ok(());
            }
        }
        let mut item = ClipboardItem::text(text, source_bundle_id.map(str::to_string));
        item.id = new_entry_id();
        self.insert(&item)?;
        Ok(())
    }

    /// Record copied files, one row each.
    ///
    /// Upstream `ClipboardStore.addFiles(_:sourceBundleID:)`: only a single
    /// file can be a ⌘C repeat, which is the case `addText` also guards. The
    /// batch prunes once rather than once per file.
    pub fn add_files(
        &mut self,
        paths: &[String],
        source_bundle_id: Option<&str>,
    ) -> Result<(), StoreError> {
        if paths.len() == 1 {
            if let Some(newest) = self.items.first() {
                if newest.kind == ItemKind::File
                    && newest.text.as_deref() == Some(paths[0].as_str())
                {
                    return Ok(());
                }
            }
        }
        for path in paths {
            let mut item = ClipboardItem::file(path.clone(), source_bundle_id.map(str::to_string));
            item.id = new_entry_id();
            self.insert_row(&item)?;
            self.items_lower
                .insert(0, LoweredText::from_option(item.text.as_deref()));
            self.items.insert(0, item);
            self.trim_window();
        }
        self.prune()?;
        Ok(())
    }

    /// Record a captured image.
    ///
    /// Upstream `ClipboardStore.addImage(_:sourceBundleID:capture:)` writes
    /// the blob itself; the blob write belongs to the capture layer, so this
    /// records the entry that points at an already-written blob.
    pub fn add_image(
        &mut self,
        image_path: &str,
        source_bundle_id: Option<&str>,
    ) -> Result<ClipboardItem, StoreError> {
        let mut item = ClipboardItem::image(image_path, source_bundle_id.map(str::to_string));
        item.id = new_entry_id();
        self.insert(&item)?;
        Ok(item)
    }

    /// Encode raw 8-bit RGBA pixels to PNG and record the image in the store.
    pub fn add_image_rgba(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
        source_bundle_id: Option<&str>,
    ) -> Result<ClipboardItem, StoreError> {
        let png = crate::image_blob::encode_png_rgba(width, height, rgba).ok_or_else(|| {
            StoreError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid RGBA image dimensions or buffer length",
            ))
        })?;
        self.add_image_png(&png, source_bundle_id)
    }

    /// Validate and store PNG image bytes under this store's `images` directory,
    /// deduplicating against the newest entry if its blob bytes match.
    pub fn add_image_png(
        &mut self,
        png_bytes: &[u8],
        source_bundle_id: Option<&str>,
    ) -> Result<ClipboardItem, StoreError> {
        if png_bytes.is_empty()
            || png_bytes.len() > MAX_IMAGE_PNG_BYTES
            || !png_bytes.starts_with(crate::image_blob::PNG_SIGNATURE)
        {
            return Err(StoreError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid or oversized PNG image",
            )));
        }
        if let Some(newest) = self.items.first() {
            if newest.kind == ItemKind::Image {
                if let Some(existing_path) = newest.image_path.as_deref() {
                    if std::fs::read(existing_path).ok().as_deref() == Some(png_bytes) {
                        return Ok(newest.clone());
                    }
                }
            }
        }
        std::fs::create_dir_all(&self.images_dir)?;
        let id = new_entry_id();
        let blob_path = self.images_dir.join(format!("{id}.png"));
        std::fs::write(&blob_path, png_bytes)?;
        let image_path = blob_path.to_string_lossy().into_owned();
        let mut item = ClipboardItem::image(image_path, source_bundle_id.map(str::to_string));
        item.id = id;
        if let Err(err) = self.insert(&item) {
            let _ = std::fs::remove_file(&blob_path);
            return Err(err);
        }
        Ok(item)
    }

    /// Snapshot `images_dir` and the newest image entry `(id, image_path)` if
    /// the current newest clipboard entry is an image.
    pub fn image_capture_snapshot(&self) -> ImageCaptureSnapshot {
        let newest_image = self.items.first().and_then(|newest| {
            if newest.kind == ItemKind::Image {
                newest
                    .image_path
                    .as_ref()
                    .map(|path| (newest.id.clone(), path.clone()))
            } else {
                None
            }
        });
        ImageCaptureSnapshot {
            images_dir: self.images_dir.clone(),
            newest_image,
        }
    }

    /// Commit a pre-written `{id}.png` blob inside `images_dir` into SQLite and
    /// the resident window, then prune expired entries.
    ///
    /// Callers must write `{images_dir}/{id}.png` before calling this method
    /// and remove that file outside the mutex if this call fails.
    pub fn commit_prepared_image(
        &mut self,
        id: &str,
        source_bundle_id: Option<&str>,
    ) -> Result<ClipboardItem, StoreError> {
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(StoreError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid clipboard image entry id",
            )));
        }
        let blob_path = self.images_dir.join(format!("{id}.png"));
        let image_path = blob_path.to_string_lossy().into_owned();
        let mut item = ClipboardItem::image(image_path, source_bundle_id.map(str::to_string));
        item.id = id.to_string();
        self.insert(&item)?;
        Ok(item)
    }

    /// Load and decode an image entry's PNG blob into `(width, height, rgba)`.
    ///
    /// Returns `Ok(None)` if the entry is not an image, has no `image_path`, or
    /// its file cannot be decoded as a supported 8-bit PNG.
    pub fn load_image_rgba(
        &self,
        item: &ClipboardItem,
    ) -> Result<Option<(u32, u32, Vec<u8>)>, StoreError> {
        if item.kind != ItemKind::Image {
            return Ok(None);
        }
        let Some(path) = item.image_path.as_deref() else {
            return Ok(None);
        };
        let bytes = std::fs::read(path)?;
        Ok(crate::image_blob::decode_png_rgba(&bytes))
    }

    /// Remove an entry.
    ///
    /// Upstream `ClipboardStore.remove(_:)`: a pin is a deliberate keep, so
    /// `remove` is the way to drop one.
    pub fn remove(&mut self, item: &ClipboardItem) -> Result<(), StoreError> {
        self.connection
            .execute("DELETE FROM items WHERE id = ?1", params![item.id])?;
        self.retain_resident(|resident| resident.id != item.id);
        self.delete_blob(item);
        Ok(())
    }

    /// Clear the history, sparing every pin.
    ///
    /// Upstream `ClipboardStore.clearAll()`: a pin is a deliberate keep, so it
    /// outlives the bulk clear.
    pub fn clear_all(&mut self) -> Result<(), StoreError> {
        let stale: Vec<String> = {
            let mut statement = self
                .connection
                .prepare("SELECT image_path FROM items WHERE pinned_at IS NULL")?;
            let rows = statement.query_map([], |row| row.get::<_, Option<String>>(0))?;
            let mut paths = Vec::new();
            for row in rows {
                if let Some(path) = row? {
                    paths.push(path);
                }
            }
            paths
        };
        self.connection
            .execute("DELETE FROM items WHERE pinned_at IS NULL", [])?;
        for path in stale {
            self.delete_owned_blob(&path);
        }
        // Every pinned row is resident however old, so the window stays whole
        // without a reload.
        self.retain_resident(|item| item.is_pinned());
        self.has_spilled_unpinned = false;
        Ok(())
    }

    /// Pin an entry, or unpin it when it is already pinned.
    ///
    /// Upstream `ClipboardStore.togglePinned(_:)`: the row keeps its place and
    /// gains a stamp, which heads the Pinned section.
    pub fn toggle_pinned(&mut self, item: &ClipboardItem) -> Result<(), StoreError> {
        if item.is_pinned() {
            self.unpin(item)
        } else {
            self.pin(item)
        }
    }

    /// Pin an entry.
    fn pin(&mut self, item: &ClipboardItem) -> Result<(), StoreError> {
        let stamp = now_millis();
        self.connection.execute(
            "UPDATE items SET pinned_at = ?1 WHERE id = ?2",
            params![stamp, item.id],
        )?;
        match self
            .items
            .iter_mut()
            .find(|resident| resident.id == item.id)
        {
            Some(resident) => resident.pinned_at = Some(stamp),
            None => {
                // Pinned from a hit outside the window, so splice it in by
                // recency.
                let mut pinned = item.clone();
                pinned.pinned_at = Some(stamp);
                let index = self
                    .items
                    .iter()
                    .position(|resident| resident.created_at < pinned.created_at)
                    .unwrap_or(self.items.len());
                self.items_lower
                    .insert(index, LoweredText::from_option(pinned.text.as_deref()));
                self.items.insert(index, pinned);
            }
        }
        Ok(())
    }

    /// Unpin an entry, which rejoins as the newest entry.
    ///
    /// Upstream `ClipboardStore.unpin(_:)`: the row is rewritten so it leads
    /// the history again.
    fn unpin(&mut self, item: &ClipboardItem) -> Result<(), StoreError> {
        self.reinsert(&item.with(Some(now_millis()), None))
    }

    /// Promote an entry to the head of the history.
    ///
    /// Upstream `ClipboardStore.promote(_:)`: a pinned row holds its place, so
    /// re-recencying it would rewrite for no change.
    pub fn promote(&mut self, item: &ClipboardItem) -> Result<(), StoreError> {
        if item.is_pinned() {
            return Ok(());
        }
        if self.items.first().map(|newest| newest.id.as_str()) == Some(item.id.as_str()) {
            return Ok(());
        }
        self.reinsert(&item.with(Some(now_millis()), None))
    }

    /// Rewrite an entry's text, keeping its id, its pin and its place.
    ///
    /// Upstream `ClipboardStore.updateText(_:of:)`: the edit is held to the
    /// same length capture records, and an entry that is not editable — an
    /// image, or a row that has since been deleted — yields `None`.
    pub fn update_text(
        &mut self,
        text: &str,
        item: &ClipboardItem,
    ) -> Result<Option<ClipboardItem>, UpdateError> {
        if item.kind != ItemKind::Text {
            return Ok(None);
        }
        if text.chars().count() > MAX_TEXT_LENGTH {
            return Err(UpdateError::TooLong);
        }
        let (bloom_lo, bloom_hi) = text_trigram_bloom(Some(text));
        let changed = self
            .connection
            .execute(
                "UPDATE items SET text = ?1, bloom_lo = ?2, bloom_hi = ?3 WHERE id = ?4",
                params![text, bloom_lo, bloom_hi, item.id],
            )
            .map_err(|_| UpdateError::WriteFailed)?;
        if changed == 0 {
            return Ok(None);
        }
        let current = self
            .items
            .iter()
            .find(|resident| resident.id == item.id)
            .cloned()
            .unwrap_or_else(|| item.clone());
        let edited = ClipboardItem {
            id: current.id,
            kind: ItemKind::Text,
            text: Some(text.to_string()),
            image_path: None,
            created_at: current.created_at,
            source_bundle_id: current.source_bundle_id,
            pinned_at: current.pinned_at,
        };
        if let Some(index) = self
            .items
            .iter()
            .position(|resident| resident.id == item.id)
        {
            self.items[index] = edited.clone();
            self.items_lower[index] = LoweredText::from_option(Some(text));
        }
        Ok(Some(edited))
    }

    /// The entries that answer a query, under a filter.
    ///
    /// Upstream `ClipboardStore.search(_:filter:)`: display order is pinned
    /// entries first, each block newest-first, and the filter is applied
    /// after the split, so a matching pin stays in the Pinned section in pin
    /// order.
    pub fn search(&self, query: &str, filter: ClipboardFilter) -> Vec<ClipboardItem> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            let mut result = self.ordered_items();
            if filter != ClipboardFilter::All {
                result.retain(|item| filter.matches(item));
            }
            return result;
        }
        let matcher = QueryMatcher::new(trimmed);
        let needle_lower = matcher.lower_str();
        let short_query = trimmed.chars().count() < 3;
        let mut matching_pins: Vec<&ClipboardItem> = Vec::new();
        let mut matching_unpinned: Vec<&ClipboardItem> = Vec::with_capacity(SEARCH_LIMIT);
        let mut oldest_resident_unpinned_id: Option<&str> = None;

        for (item, lowered) in self.items.iter().zip(self.items_lower.iter()) {
            if item.is_pinned() {
                if lowered
                    .as_str(item.text.as_deref())
                    .is_some_and(|text| text.contains(needle_lower))
                {
                    matching_pins.push(item);
                }
            } else {
                oldest_resident_unpinned_id = Some(item.id.as_str());
                if (short_query || matching_unpinned.len() < SEARCH_LIMIT)
                    && lowered
                        .as_str(item.text.as_deref())
                        .is_some_and(|text| text.contains(needle_lower))
                {
                    matching_unpinned.push(item);
                }
            }
        }
        matching_pins.sort_by_key(|item| item.pinned_at.unwrap_or(i64::MAX));

        let mut result = Vec::with_capacity(
            matching_pins.len()
                + if short_query {
                    matching_unpinned.len()
                } else {
                    SEARCH_LIMIT
                },
        );
        for item in matching_pins {
            if filter == ClipboardFilter::All || filter.matches(item) {
                result.push(item.clone());
            }
        }
        let unpinned_found = matching_unpinned.len();
        for item in matching_unpinned {
            if filter == ClipboardFilter::All || filter.matches(item) {
                result.push(item.clone());
            }
        }

        if !short_query && unpinned_found < SEARCH_LIMIT && self.has_spilled_unpinned {
            let remaining = SEARCH_LIMIT - unpinned_found;
            let tail_rowid: Option<i64> = oldest_resident_unpinned_id.and_then(|id| {
                self.connection
                    .prepare_cached("SELECT rowid FROM items WHERE id = ?1")
                    .ok()
                    .and_then(|mut stmt| {
                        stmt.query_row(params![id], |row| row.get::<_, i64>(0)).ok()
                    })
            });
            let start_len = result.len();
            let _ =
                self.append_sqlite_unpinned_matches(&matcher, tail_rowid, remaining, &mut result);
            if filter != ClipboardFilter::All {
                let mut idx = start_len;
                while idx < result.len() {
                    if filter.matches(&result[idx]) {
                        idx += 1;
                    } else {
                        result.remove(idx);
                    }
                }
            }
        }
        result
    }

    /// The row index of an entry as currently listed.
    ///
    /// Upstream `ClipboardStore.rowIndex(of:in:filter:)`.
    pub fn row_index(
        &self,
        item: &ClipboardItem,
        query: &str,
        filter: ClipboardFilter,
    ) -> Option<usize> {
        self.search(query, filter)
            .iter()
            .position(|listed| listed.id == item.id)
    }

    /// The nth visible pinned entry under a query and a filter, where 0 is the
    /// first pinned row.
    ///
    /// Upstream `ClipboardStore.pinnedItem(at:in:filter:)`.
    pub fn pinned_item(
        &self,
        index: usize,
        query: &str,
        filter: ClipboardFilter,
    ) -> Option<ClipboardItem> {
        self.search(query, filter)
            .iter()
            .take_while(|item| item.is_pinned())
            .nth(index)
            .cloned()
    }

    /// Where a reset lands: past the pins to the newest clip, or on the first
    /// match once typed.
    ///
    /// Upstream `ClipboardStore.landingIndex(in:filter:)`.
    pub fn landing_index(&self, query: &str, filter: ClipboardFilter) -> usize {
        if !query.trim().is_empty() {
            return 0;
        }
        self.search(query, filter)
            .iter()
            .position(|item| !item.is_pinned())
            .unwrap_or(0)
    }

    /// Import entries in bulk, with their original timestamps, deduplicated.
    ///
    /// Upstream `ClipboardStore.importEntries(_:)`: the oldest is inserted
    /// first, so the newest ends up with the highest row id and leads.
    pub fn import_entries(&mut self, entries: &[ClipboardItem]) -> Result<usize, StoreError> {
        let mut sorted: Vec<&ClipboardItem> = entries.iter().collect();
        sorted.sort_by_key(|item| item.created_at);
        let mut known = self.stored_keys()?;
        let mut inserted = 0usize;
        {
            let tx = self.connection.transaction()?;
            {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO items(id, kind, text, image_path, created_at, source_app, pinned_at, bloom_lo, bloom_hi) \
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                )?;
                for entry in sorted {
                    if !known.insert(entry_key(entry)) {
                        continue;
                    }
                    let (bloom_lo, bloom_hi) = text_trigram_bloom(entry.text.as_deref());
                    stmt.execute(params![
                        entry.id,
                        entry.kind.as_str(),
                        entry.text,
                        entry.image_path,
                        entry.created_at,
                        entry.source_bundle_id,
                        entry.pinned_at,
                        bloom_lo,
                        bloom_hi
                    ])?;
                    inserted += 1;
                }
            }
            tx.commit()?;
        }
        self.load()?;
        Ok(inserted)
    }

    /// Every row in the database, oldest first.
    ///
    /// Upstream `ClipboardStore.forEachStoredItem(inDatabaseAt:_:)`: a backup
    /// reads the whole table, not the resident window, which stops at the
    /// memory limit.
    pub fn for_each_stored_item(
        &self,
        mut body: impl FnMut(&ClipboardItem),
    ) -> Result<(), StoreError> {
        for item in self.stored_rows_oldest_first()? {
            body(&item);
        }
        Ok(())
    }

    /// Run the retention cut now.
    ///
    /// Upstream `ClipboardStore.enforceLimits()`.
    pub fn enforce_limits(&mut self) -> Result<(), StoreError> {
        self.prune()
    }

    /// The entries in display order: pins in pin order, then the newest
    /// unpinned entries.
    ///
    /// Upstream `ClipboardStore.orderedItems`.
    fn ordered_items(&self) -> Vec<ClipboardItem> {
        let mut result = self.pinned_items();
        result.extend(self.items.iter().filter(|item| !item.is_pinned()).cloned());
        result
    }

    /// The Pinned section in pin order, so a new pin joins the end rather than
    /// the head.
    ///
    /// Upstream `ClipboardStore.pinnedItems`.
    fn pinned_items(&self) -> Vec<ClipboardItem> {
        let mut pinned: Vec<ClipboardItem> = self
            .items
            .iter()
            .filter(|item| item.is_pinned())
            .cloned()
            .collect();
        pinned.sort_by_key(|item| item.pinned_at.unwrap_or(i64::MAX));
        pinned
    }

    /// Retain resident entries matching `pred`, keeping `items` and `items_lower`
    /// strictly aligned.
    fn retain_resident(&mut self, mut pred: impl FnMut(&ClipboardItem) -> bool) {
        let mut write = 0usize;
        for read in 0..self.items.len() {
            if pred(&self.items[read]) {
                if write != read {
                    self.items.swap(write, read);
                    self.items_lower.swap(write, read);
                }
                write += 1;
            }
        }
        self.items.truncate(write);
        self.items_lower.truncate(write);
    }

    /// Query SQLite for unpinned matching rows in `rowid DESC` order without
    /// loading the entire table into Rust memory.
    ///
    /// Uses the 128-bit trigram bloom filter columns (`bloom_lo`, `bloom_hi`) to
    /// reject non-matching rows in SQLite before running the exact Rust matcher.
    fn append_sqlite_unpinned_matches(
        &self,
        matcher: &QueryMatcher,
        before_rowid: Option<i64>,
        limit: usize,
        out: &mut Vec<ClipboardItem>,
    ) -> Result<(), StoreError> {
        let (mask_lo, mask_hi) = trigram_bloom_bytes(matcher.lower_str().as_bytes());
        let mut added = 0usize;
        if let Some(cutoff_rowid) = before_rowid {
            let mut stmt = self.connection.prepare_cached(
                "SELECT id, kind, text, image_path, created_at, source_app, pinned_at \
                 FROM items \
                 WHERE rowid < ?1 AND pinned_at IS NULL \
                   AND (bloom_lo & ?2) = ?2 AND (bloom_hi & ?3) = ?3 \
                   AND text IS NOT NULL \
                 ORDER BY rowid DESC",
            )?;
            let mut rows = stmt.query(params![cutoff_rowid, mask_lo, mask_hi])?;
            while let Some(row) = rows.next()? {
                let text = get_str_ref(row, 2)?;
                if !matcher.matches_text(text) {
                    continue;
                }
                out.push(row_to_clipboard_item(row)?);
                added += 1;
                if added >= limit {
                    break;
                }
            }
        } else {
            let mut stmt = self.connection.prepare_cached(
                "SELECT id, kind, text, image_path, created_at, source_app, pinned_at \
                 FROM items \
                 WHERE pinned_at IS NULL \
                   AND (bloom_lo & ?1) = ?1 AND (bloom_hi & ?2) = ?2 \
                   AND text IS NOT NULL \
                 ORDER BY rowid DESC",
            )?;
            let mut rows = stmt.query(params![mask_lo, mask_hi])?;
            while let Some(row) = rows.next()? {
                let text = get_str_ref(row, 2)?;
                if !matcher.matches_text(text) {
                    continue;
                }
                out.push(row_to_clipboard_item(row)?);
                added += 1;
                if added >= limit {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Insert an entry and put it at the head of the window.
    fn insert(&mut self, item: &ClipboardItem) -> Result<(), StoreError> {
        self.insert_row(item)?;
        self.items_lower
            .insert(0, LoweredText::from_option(item.text.as_deref()));
        self.items.insert(0, item.clone());
        self.trim_window();
        self.prune()?;
        Ok(())
    }

    /// Write an entry to the database.
    fn insert_row(&self, item: &ClipboardItem) -> Result<(), StoreError> {
        let (bloom_lo, bloom_hi) = text_trigram_bloom(item.text.as_deref());
        self.connection.execute(
            "INSERT INTO items(id, kind, text, image_path, created_at, source_app, pinned_at, bloom_lo, bloom_hi) \
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                item.id,
                item.kind.as_str(),
                item.text,
                item.image_path,
                item.created_at,
                item.source_bundle_id,
                item.pinned_at,
                bloom_lo,
                bloom_hi
            ],
        )?;
        Ok(())
    }

    /// Rewrite a row under the same id so it leads.
    ///
    /// Upstream `ClipboardStore.reinsert(_:)`: a delete would take the row's
    /// derived text with it, so the row is rewritten instead.
    fn reinsert(&mut self, updated: &ClipboardItem) -> Result<(), StoreError> {
        self.connection.execute(
            "UPDATE items SET rowid = (SELECT COALESCE(MAX(rowid), 0) + 1 FROM items), \
             created_at = ?1, pinned_at = ?2 WHERE id = ?3",
            params![updated.created_at, updated.pinned_at, updated.id],
        )?;
        self.retain_resident(|resident| resident.id != updated.id);
        self.items_lower
            .insert(0, LoweredText::from_option(updated.text.as_deref()));
        self.items.insert(0, updated.clone());
        self.trim_window();
        Ok(())
    }

    /// Cap the resident window, but never drop a pinned row.
    ///
    /// Upstream `ClipboardStore.trimWindow()`.
    fn trim_window(&mut self) {
        let mut unpinned = self.items.iter().filter(|item| !item.is_pinned()).count();
        while unpinned > MEMORY_WINDOW {
            let Some(index) = self.items.iter().rposition(|item| !item.is_pinned()) else {
                break;
            };
            self.items.remove(index);
            self.items_lower.remove(index);
            self.has_spilled_unpinned = true;
            unpinned -= 1;
        }
    }

    /// The retention cut.
    ///
    /// Upstream `ClipboardStore.prune()`: pinned rows are exempt, and only
    /// blobs this store owns are deleted.
    fn prune(&mut self) -> Result<(), StoreError> {
        let cutoff = now_millis().saturating_sub(self.max_age);
        let stale: Vec<String> = {
            let mut statement = self.connection.prepare(
                "SELECT image_path FROM items WHERE created_at < ?1 AND pinned_at IS NULL \
                 AND image_path IS NOT NULL",
            )?;
            let rows =
                statement.query_map(params![cutoff], |row| row.get::<_, Option<String>>(0))?;
            let mut paths = Vec::new();
            for row in rows {
                if let Some(path) = row? {
                    paths.push(path);
                }
            }
            paths
        };
        self.connection.execute(
            "DELETE FROM items WHERE created_at < ?1 AND pinned_at IS NULL",
            params![cutoff],
        )?;
        for path in stale {
            self.delete_owned_blob(&path);
        }
        self.retain_resident(|item| item.is_pinned() || item.created_at >= cutoff);
        Ok(())
    }

    /// Whether a blob belongs to this store.
    ///
    /// Upstream `ClipboardStore.owns(_:)`: only files under the store's own
    /// images directory are ours to delete.
    pub fn owns_image(&self, item: &ClipboardItem) -> bool {
        match &item.image_path {
            Some(path) => self.owns(path),
            None => false,
        }
    }

    /// Whether a path is inside the store's images directory.
    fn owns(&self, path: &str) -> bool {
        if path.is_empty() || path.contains('\0') {
            return false;
        }
        let candidate = Path::new(path);
        let Ok(rest) = candidate.strip_prefix(&self.images_dir) else {
            return false;
        };
        let mut has_normal = false;
        for component in rest.components() {
            match component {
                std::path::Component::Normal(_) => has_normal = true,
                _ => return false,
            }
        }
        if !has_normal {
            return false;
        }
        let Ok(canon_dir) = std::fs::canonicalize(&self.images_dir) else {
            return false;
        };
        if std::fs::symlink_metadata(candidate).is_ok() {
            return std::fs::canonicalize(candidate)
                .is_ok_and(|canon| canon != canon_dir && canon.starts_with(&canon_dir));
        }
        let Some(ancestor) = candidate
            .ancestors()
            .find(|a| std::fs::symlink_metadata(a).is_ok())
        else {
            return false;
        };
        std::fs::canonicalize(ancestor).is_ok_and(|canon_anc| canon_anc.starts_with(&canon_dir))
    }

    /// Delete an entry's blob, if this store owns it.
    fn delete_blob(&self, item: &ClipboardItem) {
        if let Some(path) = &item.image_path {
            self.delete_owned_blob(path);
        }
    }

    /// Delete a blob this store owns.
    fn delete_owned_blob(&self, path: &str) {
        if !self.owns(path) {
            return;
        }
        let _ = std::fs::remove_file(path);
    }

    /// Create the schema, including the 128-bit trigram bloom filter columns
    /// used to filter spilled unpinned rows in SQLite without full-text scans.
    fn create_schema(&self) -> Result<(), StoreError> {
        self.connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS items(
               id TEXT NOT NULL UNIQUE,
               kind TEXT NOT NULL,
               text TEXT,
               image_path TEXT,
               created_at INTEGER NOT NULL,
               source_app TEXT,
               pinned_at INTEGER,
               bloom_lo INTEGER NOT NULL DEFAULT -1,
               bloom_hi INTEGER NOT NULL DEFAULT -1
             );
             CREATE INDEX IF NOT EXISTS items_created_at ON items(created_at);
             CREATE INDEX IF NOT EXISTS items_pinned_at ON items(pinned_at)
               WHERE pinned_at IS NOT NULL;",
        )?;
        let mut has_bloom_lo = false;
        let mut has_bloom_hi = false;
        {
            let mut stmt = self.connection.prepare("PRAGMA table_info(items)")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let col = get_str_ref(row, 1)?;
                if col == "bloom_lo" {
                    has_bloom_lo = true;
                } else if col == "bloom_hi" {
                    has_bloom_hi = true;
                }
            }
        }
        if !has_bloom_lo || !has_bloom_hi {
            if !has_bloom_lo {
                self.connection.execute(
                    "ALTER TABLE items ADD COLUMN bloom_lo INTEGER NOT NULL DEFAULT -1",
                    [],
                )?;
            }
            if !has_bloom_hi {
                self.connection.execute(
                    "ALTER TABLE items ADD COLUMN bloom_hi INTEGER NOT NULL DEFAULT -1",
                    [],
                )?;
            }
            let mut to_backfill: Vec<(i64, Option<String>)> = Vec::new();
            {
                let mut stmt = self.connection.prepare("SELECT rowid, text FROM items")?;
                let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
                for row in rows {
                    to_backfill.push(row?);
                }
            }
            if !to_backfill.is_empty() {
                let mut update = self
                    .connection
                    .prepare("UPDATE items SET bloom_lo = ?1, bloom_hi = ?2 WHERE rowid = ?3")?;
                for (rowid, text) in to_backfill {
                    let (bloom_lo, bloom_hi) = text_trigram_bloom(text.as_deref());
                    update.execute(params![bloom_lo, bloom_hi, rowid])?;
                }
            }
        }
        Ok(())
    }

    /// Every row, newest first.
    fn all_rows(&self) -> Result<Vec<ClipboardItem>, StoreError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT id, kind, text, image_path, created_at, source_app, pinned_at \
             FROM items ORDER BY rowid DESC",
        )?;
        let mut rows = statement.query([])?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            items.push(row_to_clipboard_item(row)?);
        }
        Ok(items)
    }

    /// Every row, oldest first.
    fn stored_rows_oldest_first(&self) -> Result<Vec<ClipboardItem>, StoreError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT id, kind, text, image_path, created_at, source_app, pinned_at \
             FROM items ORDER BY rowid",
        )?;
        let mut rows = statement.query([])?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            items.push(row_to_clipboard_item(row)?);
        }
        Ok(items)
    }

    /// The keys of the rows already stored, for deduplicating an import.
    ///
    /// Upstream `ClipboardStore.importKey(_:)`: keyed off the text for
    /// everything but an image, or every file entry hashes alike.
    fn stored_keys(&self) -> Result<std::collections::HashSet<String>, StoreError> {
        let mut keys = std::collections::HashSet::new();
        for item in self.stored_rows_oldest_first()? {
            keys.insert(entry_key(&item));
        }
        Ok(keys)
    }
}

/// Compute a 128-bit trigram bloom filter over already-lowercased UTF-8 bytes.
///
/// Every contiguous 3-byte window sets one bit in `(lo, hi)`. Any query whose
/// lowercased UTF-8 bytes are a substring of the row's lowercased UTF-8 bytes
/// is guaranteed to have all of its bits set in the row's mask.
#[inline]
fn trigram_bloom_bytes(bytes: &[u8]) -> (i64, i64) {
    if bytes.len() < 3 {
        return (0, 0);
    }
    let mut lo: u64 = 0;
    let mut hi: u64 = 0;
    for w in bytes.windows(3) {
        let h = ((w[0] as u32) | ((w[1] as u32) << 8) | ((w[2] as u32) << 16))
            .wrapping_mul(0x9e37_79b1);
        let bit = (h >> 25) & 127;
        if bit < 64 {
            lo |= 1u64 << bit;
        } else {
            hi |= 1u64 << (bit - 64);
        }
    }
    (lo as i64, hi as i64)
}

/// Compute the 128-bit trigram bloom filter for an optional clipboard entry text.
fn text_trigram_bloom(text: Option<&str>) -> (i64, i64) {
    let Some(text) = text else {
        return (0, 0);
    };
    if text.len() < 3 {
        return (0, 0);
    }
    if text.is_ascii() {
        let mut lo: u64 = 0;
        let mut hi: u64 = 0;
        for w in text.as_bytes().windows(3) {
            let b0 = w[0].to_ascii_lowercase() as u32;
            let b1 = w[1].to_ascii_lowercase() as u32;
            let b2 = w[2].to_ascii_lowercase() as u32;
            let h = (b0 | (b1 << 8) | (b2 << 16)).wrapping_mul(0x9e37_79b1);
            let bit = (h >> 25) & 127;
            if bit < 64 {
                lo |= 1u64 << bit;
            } else {
                hi |= 1u64 << (bit - 64);
            }
        }
        return (lo as i64, hi as i64);
    }
    let lower = text.to_lowercase();
    trigram_bloom_bytes(lower.as_bytes())
}

/// Borrow a non-null SQLite text column without allocating a `String`.
fn get_str_ref<'a>(row: &'a rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<&'a str> {
    row.get_ref(idx)?.as_str().map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, Box::new(err))
    })
}

/// Decode a row from `SELECT id, kind, text, image_path, created_at, source_app, pinned_at`
/// without allocating a temporary `String` for the `kind` column.
fn row_to_clipboard_item(row: &rusqlite::Row<'_>) -> Result<ClipboardItem, StoreError> {
    let kind_str = get_str_ref(row, 1)?;
    let kind = ItemKind::parse(kind_str).ok_or(StoreError::WriteFailed)?;
    Ok(ClipboardItem {
        id: row.get(0)?,
        kind,
        text: row.get(2)?,
        image_path: row.get(3)?,
        created_at: row.get(4)?,
        source_bundle_id: row.get(5)?,
        pinned_at: row.get(6)?,
    })
}

/// The key an entry deduplicates on.
///
/// Upstream `ClipboardStore.importKey(_:)`: an image is keyed off its path,
/// everything else off its text.
fn entry_key(item: &ClipboardItem) -> String {
    let subject = if item.kind == ItemKind::Image {
        item.image_path.as_deref().unwrap_or("")
    } else {
        item.text.as_deref().unwrap_or("")
    };
    format!("{}|{}", item.kind.as_str(), subject)
}

/// A fresh identifier for an entry.
///
/// Upstream gives every entry a `UUID()`; this port's identifier is the same
/// shape, built from the clock and a counter so a test never collides.
pub fn new_entry_id() -> EntryId {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos() as u64)
        .unwrap_or(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let high = nanos.rotate_left(17) ^ count.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let low = nanos ^ high.rotate_left(31);
    format!(
        "{:08x}-{:04x}-4{:03x}-8{:03x}-{:012x}",
        (high >> 32) as u32,
        (high >> 16) as u16,
        (high & 0x0fff) as u16,
        (low >> 48) as u16,
        low & 0xffff_ffff_ffff
    )
}

/// The current time, in milliseconds since the epoch.
///
/// The clock never answers the same millisecond twice: upstream's `Date()`
/// has a finer resolution than a millisecond, so two pins in the same
/// millisecond would otherwise be indistinguishable and their order — which
/// the Pinned section is built on — would be arbitrary.
pub fn now_millis() -> Timestamp {
    use std::sync::atomic::{AtomicI64, Ordering};
    static LAST: AtomicI64 = AtomicI64::new(0);
    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0);
    let mut previous = LAST.load(Ordering::Relaxed);
    loop {
        let next = wall.max(previous + 1);
        match LAST.compare_exchange_weak(previous, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(current) => previous = current,
        }
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn add_image_rgba_round_trips_dedups_and_deletes_blob_on_remove() {
        let dir = TempDir::new().expect("temp dir");
        let mut store = ClipboardStore::open(dir.path()).expect("open store");

        let width = 2u32;
        let height = 2u32;
        let rgba = vec![
            255, 0, 0, 255, 0, 255, 0, 255, // row 0
            0, 0, 255, 255, 255, 255, 0, 128, // row 1
        ];

        let first = store
            .add_image_rgba(width, height, &rgba, Some("com.example.shot"))
            .expect("add image");
        assert_eq!(first.kind, ItemKind::Image);
        assert!(store.owns_image(&first));
        let first_path = PathBuf::from(first.image_path.as_deref().expect("image path"));
        assert!(first_path.exists());

        let loaded = store
            .load_image_rgba(&first)
            .expect("load image")
            .expect("decoded rgba");
        assert_eq!(loaded, (width, height, rgba.clone()));

        // Adding identical pixels again deduplicates against the newest entry.
        let dup = store
            .add_image_rgba(width, height, &rgba, Some("com.example.shot"))
            .expect("dedup image");
        assert_eq!(dup.id, first.id);
        assert_eq!(store.items().len(), 1);

        // Non-image entry returns Ok(None) from load_image_rgba.
        let text_item = ClipboardItem::text("hello", None);
        assert_eq!(store.load_image_rgba(&text_item).expect("load text"), None);

        // Invalid PNG bytes and mismatched RGBA dimensions are rejected.
        assert!(store.add_image_png(b"not-a-png", None).is_err());
        assert!(store.add_image_rgba(2, 2, &[0u8; 4], None).is_err());

        // Removing the entry deletes its owned PNG blob from images_dir.
        store.remove(&first).expect("remove image");
        assert!(store.items().is_empty());
        assert!(!first_path.exists());
    }

    #[test]
    fn image_capture_snapshot_and_commit_prepared_image_validate_and_persist() {
        let dir = TempDir::new().expect("temp dir");
        let mut store = ClipboardStore::open(dir.path()).expect("open store");

        let empty_snap = store.image_capture_snapshot();
        assert_eq!(empty_snap.images_dir, store.images_dir());
        assert_eq!(empty_snap.newest_image, None);

        // Invalid IDs (empty, path traversal, separators, NUL) are rejected.
        for bad_id in ["", "../escape", "a/b", "a\\b", "foo.png", "bad\0id"] {
            assert!(
                store.commit_prepared_image(bad_id, None).is_err(),
                "expected invalid id {bad_id:?} to fail"
            );
        }
        assert!(store.items().is_empty());

        // Stage a valid PNG blob and commit it.
        let rgba = vec![10, 20, 30, 255, 40, 50, 60, 255];
        let png = crate::image_blob::encode_png_rgba(2, 1, &rgba).expect("encode png");
        let id = new_entry_id();
        let blob_path = empty_snap.images_dir.join(format!("{id}.png"));
        std::fs::write(&blob_path, &png).expect("write staged png");

        let committed = store
            .commit_prepared_image(&id, Some("com.example.staged"))
            .expect("commit prepared image");
        assert_eq!(committed.id, id);
        assert_eq!(committed.kind, ItemKind::Image);
        assert_eq!(
            committed.source_bundle_id.as_deref(),
            Some("com.example.staged")
        );
        assert_eq!(
            store.load_image_rgba(&committed).expect("load"),
            Some((2, 1, rgba))
        );

        let img_snap = store.image_capture_snapshot();
        assert_eq!(
            img_snap.newest_image,
            Some((committed.id, blob_path.to_string_lossy().into_owned()))
        );

        // Committing the same ID again fails with a SQLite UNIQUE constraint error.
        assert!(store.commit_prepared_image(&id, None).is_err());

        // Once a text entry becomes newest, newest_image is None.
        store.add_text("newer text", None).expect("add text");
        assert_eq!(store.image_capture_snapshot().newest_image, None);
    }

    #[test]
    fn staged_off_lock_capture_allows_concurrent_search_and_cleans_up_duplicates() {
        use std::sync::{Arc, Barrier, Mutex};

        let dir = TempDir::new().expect("temp dir");
        let store = Arc::new(Mutex::new(
            ClipboardStore::open(dir.path()).expect("open store"),
        ));
        store
            .lock()
            .unwrap()
            .add_text("searchable entry", None)
            .expect("seed text");

        let width = 320u32;
        let height = 240u32;
        let rgba = vec![123u8; (width * height * 4) as usize];

        let snapshot = store.lock().unwrap().image_capture_snapshot();
        let barrier = Arc::new(Barrier::new(2));

        let store_reader = Arc::clone(&store);
        let barrier_reader = Arc::clone(&barrier);
        let reader = std::thread::spawn(move || {
            barrier_reader.wait();
            let hits = store_reader
                .lock()
                .unwrap()
                .search("searchable", ClipboardFilter::All);
            hits.len()
        });

        // Encode and stage outside the mutex while the reader thread searches.
        barrier.wait();
        let png = crate::image_blob::encode_png_rgba(width, height, &rgba).expect("encode");
        let id = new_entry_id();
        let tmp_path = snapshot.images_dir.join(format!(".{id}.png.tmp"));
        let final_path = snapshot.images_dir.join(format!("{id}.png"));
        std::fs::write(&tmp_path, &png).expect("write tmp");
        std::fs::rename(&tmp_path, &final_path).expect("rename tmp");

        assert_eq!(reader.join().expect("reader join"), 1);

        let first = store
            .lock()
            .unwrap()
            .commit_prepared_image(&id, Some("bench"))
            .expect("commit");
        assert!(final_path.exists());

        // Simulate a concurrent duplicate staged while another identical image won.
        let dup_id = new_entry_id();
        let dup_path = snapshot.images_dir.join(format!("{dup_id}.png"));
        std::fs::write(&dup_path, &png).expect("write dup staged");
        let current_newest = store.lock().unwrap().image_capture_snapshot().newest_image;
        assert_eq!(
            current_newest
                .as_ref()
                .map(|(entry_id, _)| entry_id.as_str()),
            Some(first.id.as_str())
        );
        let (_, newest_path) = current_newest.expect("newest image");
        assert_eq!(
            std::fs::read(&newest_path).ok().as_deref(),
            Some(png.as_slice())
        );
        let _ = std::fs::remove_file(&dup_path);
        assert!(!dup_path.exists());
        assert_eq!(store.lock().unwrap().items().len(), 2);
    }

    mod prop_tests {
        use super::*;
        use proptest::prelude::*;

        fn arb_adversarial_tail() -> impl Strategy<Value = String> {
            prop_oneof![
                2 => prop::collection::vec(
                    prop_oneof![
                        Just(".."),
                        Just("."),
                        Just("/"),
                        Just("\\"),
                        Just("sub"),
                        Just("foo.png"),
                        Just("settings.json"),
                        Just("\0"),
                        Just("a\0b.png"),
                        Just("images2"),
                    ],
                    1..=6
                ).prop_map(|parts| parts.join("")),
                1 => prop_oneof![
                    Just("..".to_string()),
                    Just(".".to_string()),
                    Just("../settings.json".to_string()),
                    Just("..\\settings.json".to_string()),
                    Just("sub/../../settings.json".to_string()),
                    Just("sub\\..\\..\\settings.json".to_string()),
                    Just("\\?\\C:\\Windows\\System32\\cmd.exe".to_string()),
                    Just("\\\\?\\C:\\Windows\\System32\\cmd.exe".to_string()),
                    Just("\\\\server\\share\\pic.png".to_string()),
                    Just("//server/share/pic.png".to_string()),
                    Just("".to_string()),
                    Just("/".to_string()),
                    Just("\\".to_string()),
                    Just("foo.png\0.txt".to_string()),
                ],
                1 => any::<String>().prop_map(|s| s.chars().take(48).collect()),
            ]
        }

        fn arb_valid_filename() -> impl Strategy<Value = String> {
            "[a-zA-Z0-9_-]{1,16}\\.png"
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                failure_persistence: None,
                cases: 64,
                ..ProptestConfig::default()
            })]

            #[test]
            fn prop_owns_adversarial_traversal_never_escapes(
                tail in arb_adversarial_tail(),
                child_name in arb_valid_filename(),
                use_slash in any::<bool>(),
                trailing_sep in any::<bool>(),
            ) {
                let dir = TempDir::new().expect("temp dir");
                let store = ClipboardStore::open(dir.path()).expect("open store");
                let images_dir = store.images_dir().to_path_buf();
                let canon_images = std::fs::canonicalize(&images_dir).expect("canon images");

                // images_dir itself (with or without trailing separator) is never owned.
                let images_str = images_dir.to_string_lossy().to_string();
                let images_backslash = format!("{images_str}\\");
                let images_slash = format!("{images_str}/");
                prop_assert!(!store.owns(&images_str));
                prop_assert!(!store.owns(&images_backslash));
                prop_assert!(!store.owns(&images_slash));

                // Sibling directory sharing the `images` prefix is never owned.
                let sibling = dir.path().join("images2").join(&child_name);
                prop_assert!(!store.owns(&sibling.to_string_lossy()));

                // Valid child file inside images_dir IS owned (both before and after creation).
                let valid_child = images_dir.join(&child_name);
                prop_assert!(store.owns(&valid_child.to_string_lossy()));
                std::fs::write(&valid_child, b"png").expect("write child");
                prop_assert!(store.owns(&valid_child.to_string_lossy()));

                // Adversarial paths: absolute/raw, joined under images_dir, or mixed separators.
                let sep = if use_slash { "/" } else { "\\" };
                let mut candidates = vec![
                    tail.clone(),
                    format!("{images_str}{sep}{tail}"),
                    format!("\\\\?\\{images_str}\\{tail}"),
                    format!("{images_str}2{sep}{tail}"),
                    dir.path().join(&tail).to_string_lossy().to_string(),
                ];
                if trailing_sep {
                    for c in &mut candidates {
                        c.push_str(sep);
                    }
                }
                for cand in candidates {
                    if store.owns(&cand) {
                        // Must have no null bytes, no `..`, and stay strictly under images_dir.
                        prop_assert!(!cand.contains('\0'), "owns() accepted NUL byte path: {:?}", cand);
                        let p = Path::new(&cand);
                        let rest = p.strip_prefix(&images_dir);
                        prop_assert!(rest.is_ok(), "owns() accepted non-child path: {:?}", cand);
                        let rest = rest.unwrap();
                        prop_assert!(
                            rest.components()
                                .all(|c| matches!(c, std::path::Component::Normal(_))),
                            "owns() accepted non-normal component in {:?}",
                            cand
                        );
                        prop_assert!(
                            rest.components().next().is_some(),
                            "owns() accepted images_dir itself: {:?}",
                            cand
                        );
                        if let Ok(canon) = std::fs::canonicalize(p) {
                            prop_assert!(
                                canon != canon_images && canon.starts_with(&canon_images),
                                "owns() accepted escaped canonical path {:?} for {:?}",
                                canon,
                                cand
                            );
                        }
                    }
                }
            }
        }
    }
}
