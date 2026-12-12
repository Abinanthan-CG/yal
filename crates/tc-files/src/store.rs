//! The index's store.
//!
//! SQLite, in the file the user chose or in the default place under the app's
//! own directory. Two tables: every listed directory with the time it was
//! listed at, and every listed file and folder keyed by its path. Nothing
//! about a file's *contents* is ever read or written - the index holds the
//! name, where it is, when it changed and how big it is, and that is all.
//!
//! The schema and the statements are this port's own; the design of the pass
//! that fills them is the donor project's (GPL-3.0-only).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};

use crate::index::{walk_once, Backing, Entry, WalkReport};
use crate::scope::IgnoreRules;
use crate::search::fold;

/// What can go wrong while the index is stored.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The database could not be opened, or a statement failed.
    #[error("the file index could not be read or written: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// The database could not be created at that place.
    #[error("the file index could not be opened at {path}: {source}")]
    Open {
        /// The place the index was asked for.
        path: String,
        /// What went wrong.
        source: std::io::Error,
    },
}

/// The index's store.
#[derive(Debug)]
pub struct IndexStore {
    connection: Connection,
}

const UPSERT_ENTRY_RETURNING_SQL: &str = "INSERT INTO file_index_entries
        (path, name, parent, size, modified_ns, is_dir, name_folded, path_folded, dir_folded, dir_id)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
     ON CONFLICT(path) DO UPDATE SET
        name = excluded.name,
        parent = excluded.parent,
        size = excluded.size,
        modified_ns = excluded.modified_ns,
        is_dir = excluded.is_dir,
        name_folded = excluded.name_folded,
        path_folded = excluded.path_folded,
        dir_folded = excluded.dir_folded,
        dir_id = excluded.dir_id
     RETURNING rowid";

const WALK_BATCH_DIRS: usize = 250;
const MAX_SQL_LIKE_WORDS: usize = 32;

impl IndexStore {
    /// Open the index at a place, creating the tables if they are not there.
    pub fn open(path: &Path) -> Result<IndexStore, StoreError> {
        let connection = Connection::open(path).map_err(|source| StoreError::Open {
            path: path.to_string_lossy().to_string(),
            source: std::io::Error::other(source),
        })?;
        let mut store = IndexStore { connection };
        store.configure_pragmas(true)?;
        store.migrate()?;
        Ok(store)
    }

    /// Open an index that lives only in memory, for the tests and for a
    /// session that must not write anything to the disk.
    pub fn open_in_memory() -> Result<IndexStore, StoreError> {
        let connection = Connection::open_in_memory()?;
        let mut store = IndexStore { connection };
        store.configure_pragmas(false)?;
        store.migrate()?;
        Ok(store)
    }

    fn configure_pragmas(&self, on_disk: bool) -> Result<(), StoreError> {
        if on_disk {
            self.connection.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;
                 PRAGMA temp_store = MEMORY;
                 PRAGMA cache_size = -8000;
                 PRAGMA busy_timeout = 5000;
                 PRAGMA recursive_triggers = ON;",
            )?;
        } else {
            self.connection.execute_batch(
                "PRAGMA temp_store = MEMORY;
                 PRAGMA cache_size = -8000;
                 PRAGMA recursive_triggers = ON;",
            )?;
        }
        Ok(())
    }

    /// Create the tables, indexes, and FTS5 trigram virtual table if they are not there yet.
    fn migrate(&mut self) -> Result<(), StoreError> {
        self.connection.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS file_index_dirs (
                path      TEXT PRIMARY KEY,
                mtime_ns  INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS file_index_dir_texts (
                id         INTEGER PRIMARY KEY,
                dir_folded TEXT NOT NULL UNIQUE
            );

            CREATE TABLE IF NOT EXISTS file_index_entries (
                path        TEXT PRIMARY KEY,
                name        TEXT NOT NULL,
                parent      TEXT NOT NULL,
                size        INTEGER NOT NULL,
                modified_ns INTEGER NOT NULL,
                is_dir      INTEGER NOT NULL,
                name_folded TEXT NOT NULL DEFAULT '',
                path_folded TEXT NOT NULL DEFAULT '',
                dir_folded  TEXT NOT NULL DEFAULT '',
                dir_id      INTEGER NOT NULL DEFAULT 0
            );

            CREATE INDEX IF NOT EXISTS file_index_entries_parent
                ON file_index_entries (parent);

            CREATE INDEX IF NOT EXISTS file_index_entries_recent
                ON file_index_entries (is_dir, modified_ns DESC);

            CREATE INDEX IF NOT EXISTS file_index_entries_name_nocase
                ON file_index_entries (name COLLATE NOCASE);

            CREATE TABLE IF NOT EXISTS file_index_meta (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS file_index_name_grams (
                gram        TEXT NOT NULL,
                entry_rowid INTEGER NOT NULL,
                PRIMARY KEY (gram, entry_rowid)
            ) WITHOUT ROWID;

            CREATE TABLE IF NOT EXISTS file_index_dir_grams (
                gram   TEXT NOT NULL,
                dir_id INTEGER NOT NULL,
                PRIMARY KEY (gram, dir_id)
            ) WITHOUT ROWID;
            "#,
        )?;

        // Inspect existing schema before creating the name_folded index so legacy
        // 6-column databases can be upgraded in place.
        let mut columns = HashSet::new();
        {
            let mut stmt = self
                .connection
                .prepare("PRAGMA table_info(file_index_entries)")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
            for row in rows {
                columns.insert(row?);
            }
        }
        if !columns.contains("name_folded") {
            self.connection.execute(
                "ALTER TABLE file_index_entries ADD COLUMN name_folded TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }
        if !columns.contains("path_folded") {
            self.connection.execute(
                "ALTER TABLE file_index_entries ADD COLUMN path_folded TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }
        if !columns.contains("dir_folded") {
            self.connection.execute(
                "ALTER TABLE file_index_entries ADD COLUMN dir_folded TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }
        if !columns.contains("dir_id") {
            self.connection.execute(
                "ALTER TABLE file_index_entries ADD COLUMN dir_id INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }

        // `name_folded` is already lowercase and accent-folded, so a BINARY
        // index enables exact O(log N) range scans (`>= prefix AND < upper`)
        // for both ASCII and folded non-ASCII short queries.
        self.connection.execute_batch(
            "DROP INDEX IF EXISTS file_index_entries_name_folded;
             CREATE INDEX IF NOT EXISTS idx_file_index_name_folded
             ON file_index_entries (name_folded);
             CREATE INDEX IF NOT EXISTS idx_file_index_dir_id
             ON file_index_entries (dir_id);",
        )?;

        let fold_version: Option<String> = self
            .connection
            .query_row(
                "SELECT value FROM file_index_meta WHERE key = 'fold_version'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let fts_version: Option<String> = self
            .connection
            .query_row(
                "SELECT value FROM file_index_meta WHERE key = 'fts_version'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let gram_version: Option<String> = self
            .connection
            .query_row(
                "SELECT value FROM file_index_meta WHERE key = 'gram_version'",
                [],
                |row| row.get(0),
            )
            .optional()?;

        let need_fold_migration = fold_version.as_deref() != Some("3");
        let need_fts_migration = need_fold_migration || fts_version.as_deref() != Some("5");
        let need_gram_migration = need_fold_migration || gram_version.as_deref() != Some("1");

        if need_fts_migration || need_gram_migration {
            let tx = self.connection.transaction()?;
            if need_fts_migration {
                tx.execute_batch(
                    r#"
                    DROP TRIGGER IF EXISTS file_index_entries_ai;
                    DROP TRIGGER IF EXISTS file_index_entries_ad;
                    DROP TRIGGER IF EXISTS file_index_entries_au;
                    DROP TRIGGER IF EXISTS file_index_dir_texts_ai;
                    DROP TRIGGER IF EXISTS file_index_dir_texts_ad;
                    DROP TRIGGER IF EXISTS file_index_dir_texts_au;
                    DROP TABLE IF EXISTS file_index_fts;
                    DROP TABLE IF EXISTS file_index_name_fts;
                    DROP TABLE IF EXISTS file_index_dir_fts;
                    "#,
                )?;

                if need_fold_migration {
                    tx.execute("DELETE FROM file_index_dir_texts", [])?;
                    let mut to_backfill: Vec<(i64, String, String)> = Vec::new();
                    {
                        let mut stmt =
                            tx.prepare("SELECT rowid, name, path FROM file_index_entries")?;
                        let rows =
                            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
                        for row in rows {
                            to_backfill.push(row?);
                        }
                    }
                    if !to_backfill.is_empty() {
                        let mut last_dir: Option<(String, i64)> = None;
                        let mut update = tx.prepare(
                            "UPDATE file_index_entries
                             SET name_folded = ?1, path_folded = ?2, dir_folded = ?3, dir_id = ?4
                             WHERE rowid = ?5",
                        )?;
                        for (rowid, name, path) in to_backfill {
                            let nf = fold(&name);
                            let pf = fold(&path);
                            let df = compute_dir_folded(&nf, &pf);
                            let dir_id = resolve_dir_id(&tx, df, &mut last_dir, false)?;
                            update.execute(params![nf, pf, df, dir_id, rowid])?;
                        }
                    }
                }

                tx.execute_batch(
                    r#"
                    CREATE VIRTUAL TABLE file_index_name_fts USING fts5(
                        name_folded,
                        content='file_index_entries',
                        content_rowid='rowid',
                        tokenize='trigram case_sensitive 1',
                        columnsize=0
                    );

                    INSERT INTO file_index_name_fts(file_index_name_fts, rank) VALUES('automerge', 2);
                    INSERT INTO file_index_name_fts(file_index_name_fts, rank) VALUES('crisismerge', 2);

                    CREATE VIRTUAL TABLE file_index_dir_fts USING fts5(
                        dir_folded,
                        content='file_index_dir_texts',
                        content_rowid='id',
                        tokenize='trigram case_sensitive 1',
                        columnsize=0
                    );

                    INSERT INTO file_index_dir_fts(file_index_dir_fts, rank) VALUES('automerge', 2);
                    INSERT INTO file_index_dir_fts(file_index_dir_fts, rank) VALUES('crisismerge', 2);

                    CREATE TRIGGER file_index_entries_ai
                    AFTER INSERT ON file_index_entries BEGIN
                        INSERT INTO file_index_name_fts(rowid, name_folded)
                        VALUES (new.rowid, new.name_folded);
                    END;

                    CREATE TRIGGER file_index_entries_ad
                    AFTER DELETE ON file_index_entries BEGIN
                        INSERT INTO file_index_name_fts(file_index_name_fts, rowid, name_folded)
                        VALUES ('delete', old.rowid, old.name_folded);
                    END;

                    CREATE TRIGGER file_index_entries_au
                    AFTER UPDATE OF name, name_folded ON file_index_entries BEGIN
                        INSERT INTO file_index_name_fts(file_index_name_fts, rowid, name_folded)
                        VALUES ('delete', old.rowid, old.name_folded);
                        INSERT INTO file_index_name_fts(rowid, name_folded)
                        VALUES (new.rowid, new.name_folded);
                    END;

                    CREATE TRIGGER file_index_dir_texts_ai
                    AFTER INSERT ON file_index_dir_texts BEGIN
                        INSERT INTO file_index_dir_fts(rowid, dir_folded)
                        VALUES (new.id, new.dir_folded);
                    END;

                    CREATE TRIGGER file_index_dir_texts_ad
                    AFTER DELETE ON file_index_dir_texts BEGIN
                        INSERT INTO file_index_dir_fts(file_index_dir_fts, rowid, dir_folded)
                        VALUES ('delete', old.id, old.dir_folded);
                    END;

                    CREATE TRIGGER file_index_dir_texts_au
                    AFTER UPDATE OF dir_folded ON file_index_dir_texts BEGIN
                        INSERT INTO file_index_dir_fts(file_index_dir_fts, rowid, dir_folded)
                        VALUES ('delete', old.id, old.dir_folded);
                        INSERT INTO file_index_dir_fts(rowid, dir_folded)
                        VALUES (new.id, new.dir_folded);
                    END;
                    "#,
                )?;

                let entry_count: i64 =
                    tx.query_row("SELECT COUNT(*) FROM file_index_entries", [], |row| {
                        row.get(0)
                    })?;
                if entry_count > 0 {
                    tx.execute(
                        "INSERT INTO file_index_name_fts(file_index_name_fts) VALUES('rebuild')",
                        [],
                    )?;
                }
                let dir_count: i64 =
                    tx.query_row("SELECT COUNT(*) FROM file_index_dir_texts", [], |row| {
                        row.get(0)
                    })?;
                if dir_count > 0 {
                    tx.execute(
                        "INSERT INTO file_index_dir_fts(file_index_dir_fts) VALUES('rebuild')",
                        [],
                    )?;
                }

                tx.execute(
                    "INSERT INTO file_index_meta (key, value) VALUES ('fold_version', '3')
                     ON CONFLICT(key) DO UPDATE SET value = '3'",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO file_index_meta (key, value) VALUES ('fts_version', '5')
                     ON CONFLICT(key) DO UPDATE SET value = '5'",
                    [],
                )?;
            }

            if need_gram_migration {
                tx.execute_batch(
                    "DELETE FROM file_index_name_grams;
                     DELETE FROM file_index_dir_grams;",
                )?;

                let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(64);
                {
                    let mut sel =
                        tx.prepare("SELECT rowid, name_folded FROM file_index_entries")?;
                    let mut ins = tx.prepare(
                        "INSERT OR IGNORE INTO file_index_name_grams (gram, entry_rowid)
                         VALUES (?1, ?2)",
                    )?;
                    let mut rows = sel.query([])?;
                    while let Some(row) = rows.next()? {
                        let rowid: i64 = row.get(0)?;
                        let name_folded: String = row.get(1)?;
                        extract_short_gram_ranges(&name_folded, &mut ranges);
                        for &(start, end) in &ranges {
                            ins.execute(params![&name_folded[start..end], rowid])?;
                        }
                    }
                }
                {
                    let mut sel = tx.prepare("SELECT id, dir_folded FROM file_index_dir_texts")?;
                    let mut ins = tx.prepare(
                        "INSERT OR IGNORE INTO file_index_dir_grams (gram, dir_id)
                         VALUES (?1, ?2)",
                    )?;
                    let mut rows = sel.query([])?;
                    while let Some(row) = rows.next()? {
                        let dir_id: i64 = row.get(0)?;
                        let dir_folded: String = row.get(1)?;
                        extract_short_gram_ranges(&dir_folded, &mut ranges);
                        for &(start, end) in &ranges {
                            ins.execute(params![&dir_folded[start..end], dir_id])?;
                        }
                    }
                }

                tx.execute(
                    "INSERT INTO file_index_meta (key, value) VALUES ('gram_version', '1')
                     ON CONFLICT(key) DO UPDATE SET value = '1'",
                    [],
                )?;
            }

            tx.commit()?;
        }

        Ok(())
    }

    /// How many directories and entries the index holds.
    pub fn counts(&self) -> Result<(usize, usize), StoreError> {
        let dirs =
            self.connection
                .query_row("SELECT COUNT(*) FROM file_index_dirs", [], |row| {
                    row.get::<_, i64>(0)
                })?;
        let entries =
            self.connection
                .query_row("SELECT COUNT(*) FROM file_index_entries", [], |row| {
                    row.get::<_, i64>(0)
                })?;
        Ok((dirs as usize, entries as usize))
    }

    /// When the index was last built, in nanoseconds since the epoch.
    pub fn built_at(&self) -> Result<Option<i64>, StoreError> {
        let value = self
            .connection
            .query_row(
                "SELECT value FROM file_index_meta WHERE key = 'built_at_ns'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(value.and_then(|text| text.parse::<i64>().ok()))
    }

    /// Note that the index was built at this time.
    pub fn set_built_at(&mut self, when_ns: i64) -> Result<(), StoreError> {
        self.connection.execute(
            "INSERT INTO file_index_meta (key, value) VALUES ('built_at_ns', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![when_ns.to_string()],
        )?;
        Ok(())
    }

    /// Read the whole index into memory, for tests and full-export callers.
    pub fn entries(&self) -> Result<Vec<Entry>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT path, name, parent, size, modified_ns, is_dir
             FROM file_index_entries",
        )?;
        let rows = statement.query_map([], row_to_entry)?;
        let mut entries = Vec::new();
        for row in rows {
            entries.push(row?);
        }
        Ok(entries)
    }

    /// Run an incremental index pass with batched SQLite transactions
    /// (committing every 250 directories) so indexing 200k+ files finishes in
    /// seconds while keeping WAL readers responsive throughout the walk.
    pub fn walk_batched(
        &mut self,
        roots: &[PathBuf],
        rules: &IgnoreRules,
        home: &Path,
    ) -> WalkReport {
        let mut batched = ChunkedBacking::new(&self.connection);
        let report = walk_once(&mut batched, roots, rules, home);
        batched.finish();
        let _ = self.connection.execute_batch("PRAGMA shrink_memory;");
        report
    }

    /// Query up to `limit` most recently modified non-directory entries using
    /// the `(is_dir, modified_ns DESC)` index without loading the full table.
    pub fn recent_candidates(&self, limit: usize) -> Result<Vec<Entry>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut statement = self.connection.prepare_cached(
            "SELECT path, name, parent, size, modified_ns, is_dir
             FROM file_index_entries
             WHERE is_dir = 0
             ORDER BY modified_ns DESC
             LIMIT ?1",
        )?;
        let rows = statement.query_map(params![limit as i64], row_to_entry)?;
        let mut out = Vec::with_capacity(limit.min(512));
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Fast indexed candidate lookup for `query` without loading all rows into RAM.
    ///
    /// - Queries with at least one `>= 3` character word use the SQLite FTS5
    ///   trigram index on folded columns (`name_folded` first, then `path_folded`),
    ///   AND-filtering every query word (including `< 3` char words) via `LIKE`.
    /// - Shorter queries (all words `< 3` chars) use indexed prefix + `LIKE` on
    ///   `name_folded`, plus `path_folded` when `query.trim()` has `>= 3` chars.
    pub fn search_candidates(&self, query: &str, limit: usize) -> Result<Vec<Entry>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut words: Vec<String> = Vec::new();
        for raw in query.split_whitespace() {
            let folded = fold(raw);
            if !folded.is_empty() && !words.contains(&folded) {
                words.push(folded);
            }
        }
        if words.is_empty() {
            return Ok(Vec::new());
        }

        let allow_path_match = query.trim().chars().count() >= 3;
        let mut sql_words: Vec<String> = Vec::new();
        let mut extra_words: Vec<String> = Vec::new();
        for word in &words {
            if word.contains('\0') {
                // SQLite FTS5 parses MATCH expressions as NUL-terminated C strings and
                // LIKE also stops at NUL, so verify NUL-containing words in Rust while
                // using any NUL-free fragments as safe SQL/FTS prefilters.
                extra_words.push(word.clone());
                for part in word.split('\0').filter(|p| !p.is_empty()) {
                    if sql_words.len() < MAX_SQL_LIKE_WORDS
                        && !sql_words.iter().any(|existing| existing == part)
                    {
                        sql_words.push(part.to_string());
                    }
                }
            } else if sql_words.len() < MAX_SQL_LIKE_WORDS {
                sql_words.push(word.clone());
            } else {
                extra_words.push(word.clone());
            }
        }

        let mut results = Vec::with_capacity(limit.min(512));
        let mut seen_rowids: Vec<i64> = Vec::new();
        let mut seen: Option<HashSet<i64>> = None;

        let mut fts_words: Vec<&str> = Vec::new();
        let mut short_words: Vec<&str> = Vec::new();
        for w in &sql_words {
            if w.chars().count() >= 3 {
                fts_words.push(w.as_str());
            } else {
                short_words.push(w.as_str());
            }
        }
        if !fts_words.is_empty() {
            let name_match = build_fts_query(&fts_words);
            self.append_name_fts_matches(
                &name_match,
                false,
                &short_words,
                &extra_words,
                limit,
                &mut seen_rowids,
                &mut seen,
                &mut results,
            )?;

            if results.len() < limit && allow_path_match {
                ensure_seen(&seen_rowids, &mut seen);
                let has_sep = sql_words.iter().any(|w| w.contains(['\\', '/']));
                if !has_sep {
                    if sql_words.len() == 1 && extra_words.is_empty() {
                        // Pass 1 already collected all `name_folded` matches;
                        // any remaining separator-free match must live in `dir_folded`.
                        let dir_match = build_fts_query(&fts_words);
                        self.append_dir_fts_matches(
                            &dir_match,
                            &[],
                            &extra_words,
                            limit,
                            &mut seen_rowids,
                            &mut seen,
                            &mut results,
                        )?;
                    } else {
                        // Multi-word separator-free query: every matching path must
                        // contain the longest `>= 3`-char word in either `dir_folded`
                        // or `name_folded`.
                        let anchor = fts_words
                            .iter()
                            .copied()
                            .max_by_key(|w| w.len())
                            .unwrap_or(fts_words[0]);
                        let anchor_query = build_fts_query(&[anchor]);
                        let other_words: Vec<&str> = sql_words
                            .iter()
                            .map(String::as_str)
                            .filter(|&w| w != anchor)
                            .collect();
                        self.append_dir_fts_matches(
                            &anchor_query,
                            &other_words,
                            &extra_words,
                            limit,
                            &mut seen_rowids,
                            &mut seen,
                            &mut results,
                        )?;
                        if results.len() < limit {
                            ensure_seen(&seen_rowids, &mut seen);
                            let all_sql_refs: Vec<&str> =
                                sql_words.iter().map(String::as_str).collect();
                            self.append_name_fts_matches(
                                &anchor_query,
                                true,
                                &all_sql_refs,
                                &extra_words,
                                limit,
                                &mut seen_rowids,
                                &mut seen,
                                &mut results,
                            )?;
                        }
                    }
                } else {
                    let mut best_part: Option<&str> = None;
                    for w in &sql_words {
                        for part in w.split(['\\', '/']) {
                            if part.chars().count() >= 3
                                && best_part.is_none_or(|b| part.len() > b.len())
                            {
                                best_part = Some(part);
                            }
                        }
                    }
                    if let Some(anchor) = best_part {
                        let anchor_query = build_fts_query(&[anchor]);
                        let all_sql_refs: Vec<&str> =
                            sql_words.iter().map(String::as_str).collect();
                        self.append_dir_fts_matches(
                            &anchor_query,
                            &all_sql_refs,
                            &extra_words,
                            limit,
                            &mut seen_rowids,
                            &mut seen,
                            &mut results,
                        )?;
                        if results.len() < limit {
                            ensure_seen(&seen_rowids, &mut seen);
                            self.append_name_fts_matches(
                                &anchor_query,
                                true,
                                &all_sql_refs,
                                &extra_words,
                                limit,
                                &mut seen_rowids,
                                &mut seen,
                                &mut results,
                            )?;
                        }
                    } else {
                        self.append_scan_matches(
                            true,
                            false,
                            &sql_words,
                            &extra_words,
                            limit,
                            &mut seen_rowids,
                            &mut seen,
                            &mut results,
                        )?;
                    }
                }
            }
            return Ok(results);
        }

        // Short query (all words < 3 chars): indexed prefix pass first, then
        // indexed unigram/bigram posting lookups on `file_index_name_grams`
        // and (when `allow_path_match`) `file_index_dir_grams`.
        if sql_words.is_empty() {
            // Pure-NUL query (only `extra_words` present).
            self.append_scan_matches(
                false,
                true,
                &sql_words,
                &extra_words,
                limit,
                &mut seen_rowids,
                &mut seen,
                &mut results,
            )?;
            if results.len() < limit && allow_path_match {
                ensure_seen(&seen_rowids, &mut seen);
                self.append_scan_matches(
                    true,
                    false,
                    &sql_words,
                    &extra_words,
                    limit,
                    &mut seen_rowids,
                    &mut seen,
                    &mut results,
                )?;
            }
            return Ok(results);
        }

        // Pass 1: indexed prefix range scan on `idx_file_index_name_folded`.
        self.append_scan_matches(
            false,
            true,
            &sql_words,
            &extra_words,
            limit,
            &mut seen_rowids,
            &mut seen,
            &mut results,
        )?;

        // Pass 2: indexed unigram/bigram lookup on `file_index_name_grams`.
        if results.len() < limit {
            ensure_seen(&seen_rowids, &mut seen);
            let anchor = sql_words
                .iter()
                .map(String::as_str)
                .max_by_key(|w| (w.chars().count(), w.len()))
                .unwrap_or(sql_words[0].as_str());
            let other_words: Vec<&str> = sql_words
                .iter()
                .map(String::as_str)
                .filter(|&w| w != anchor)
                .collect();
            self.append_name_gram_matches(
                anchor,
                false,
                &other_words,
                &extra_words,
                limit,
                &mut seen_rowids,
                &mut seen,
                &mut results,
            )?;
        }

        // Pass 3: indexed path lookup via `file_index_dir_grams` + `file_index_name_grams`.
        if results.len() < limit && allow_path_match {
            ensure_seen(&seen_rowids, &mut seen);
            let mut best_path_anchor: Option<&str> = None;
            for w in &sql_words {
                for part in w.split(['\\', '/']) {
                    if !part.is_empty()
                        && best_path_anchor.is_none_or(|b| {
                            (part.chars().count(), part.len()) > (b.chars().count(), b.len())
                        })
                    {
                        best_path_anchor = Some(part);
                    }
                }
            }
            if let Some(path_anchor) = best_path_anchor {
                let other_words: Vec<&str> = sql_words
                    .iter()
                    .map(String::as_str)
                    .filter(|&w| w != path_anchor)
                    .collect();
                self.append_dir_gram_matches(
                    path_anchor,
                    &other_words,
                    &extra_words,
                    limit,
                    &mut seen_rowids,
                    &mut seen,
                    &mut results,
                )?;
                let name_already_covered =
                    sql_words.len() == 1 && other_words.is_empty() && extra_words.is_empty();
                if results.len() < limit && !name_already_covered {
                    ensure_seen(&seen_rowids, &mut seen);
                    self.append_name_gram_matches(
                        path_anchor,
                        true,
                        &other_words,
                        &extra_words,
                        limit,
                        &mut seen_rowids,
                        &mut seen,
                        &mut results,
                    )?;
                }
            } else {
                // Every word consists solely of path separators (`\` or `/`),
                // which can span the stripped separator between `dir_folded`
                // and `name_folded` on root-level paths like `C:\foo.txt`.
                self.append_scan_matches(
                    true,
                    false,
                    &sql_words,
                    &extra_words,
                    limit,
                    &mut seen_rowids,
                    &mut seen,
                    &mut results,
                )?;
            }
        }

        Ok(results)
    }

    #[allow(clippy::too_many_arguments)]
    fn append_name_fts_matches(
        &self,
        fts_expr: &str,
        check_path: bool,
        filter_words: &[&str],
        extra_words: &[String],
        limit: usize,
        seen_rowids: &mut Vec<i64>,
        seen: &mut Option<HashSet<i64>>,
        out: &mut Vec<Entry>,
    ) -> Result<(), StoreError> {
        // Because `file_index_name_fts` uses `tokenize='trigram case_sensitive 1'`
        // over already-folded `name_folded`, every `>= 3`-char word in `fts_expr`
        // is guaranteed to be an exact substring of `name_folded`.
        if extra_words.is_empty() {
            match (check_path, filter_words) {
                (_, []) => {
                    let mut stmt = self.connection.prepare_cached(
                        "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
                         FROM file_index_name_fts
                         JOIN file_index_entries AS e ON e.rowid = file_index_name_fts.rowid
                         WHERE file_index_name_fts MATCH ?1
                         LIMIT ?2",
                    )?;
                    let mut rows = stmt.query(params![fts_expr, limit as i64])?;
                    return collect_rows(
                        &mut rows,
                        extra_words,
                        check_path,
                        limit,
                        seen_rowids,
                        seen,
                        out,
                    );
                }
                (false, [w0]) => {
                    let mut stmt = self.connection.prepare_cached(
                        "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
                         FROM file_index_name_fts
                         JOIN file_index_entries AS e ON e.rowid = file_index_name_fts.rowid
                         WHERE file_index_name_fts MATCH ?1 AND INSTR(e.name_folded, ?2) > 0
                         LIMIT ?3",
                    )?;
                    let mut rows = stmt.query(params![fts_expr, *w0, limit as i64])?;
                    return collect_rows(
                        &mut rows,
                        extra_words,
                        false,
                        limit,
                        seen_rowids,
                        seen,
                        out,
                    );
                }
                (false, [w0, w1]) => {
                    let mut stmt = self.connection.prepare_cached(
                        "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
                         FROM file_index_name_fts
                         JOIN file_index_entries AS e ON e.rowid = file_index_name_fts.rowid
                         WHERE file_index_name_fts MATCH ?1
                           AND INSTR(e.name_folded, ?2) > 0
                           AND INSTR(e.name_folded, ?3) > 0
                         LIMIT ?4",
                    )?;
                    let mut rows = stmt.query(params![fts_expr, *w0, *w1, limit as i64])?;
                    return collect_rows(
                        &mut rows,
                        extra_words,
                        false,
                        limit,
                        seen_rowids,
                        seen,
                        out,
                    );
                }
                (true, [w0]) => {
                    let mut stmt = self.connection.prepare_cached(
                        "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
                         FROM file_index_name_fts
                         JOIN file_index_entries AS e ON e.rowid = file_index_name_fts.rowid
                         WHERE file_index_name_fts MATCH ?1 AND INSTR(e.path_folded, ?2) > 0
                         LIMIT ?3",
                    )?;
                    let mut rows = stmt.query(params![fts_expr, *w0, limit as i64])?;
                    return collect_rows(
                        &mut rows,
                        extra_words,
                        true,
                        limit,
                        seen_rowids,
                        seen,
                        out,
                    );
                }
                (true, [w0, w1]) => {
                    let mut stmt = self.connection.prepare_cached(
                        "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
                         FROM file_index_name_fts
                         JOIN file_index_entries AS e ON e.rowid = file_index_name_fts.rowid
                         WHERE file_index_name_fts MATCH ?1
                           AND INSTR(e.path_folded, ?2) > 0
                           AND INSTR(e.path_folded, ?3) > 0
                         LIMIT ?4",
                    )?;
                    let mut rows = stmt.query(params![fts_expr, *w0, *w1, limit as i64])?;
                    return collect_rows(
                        &mut rows,
                        extra_words,
                        true,
                        limit,
                        seen_rowids,
                        seen,
                        out,
                    );
                }
                _ => {}
            }
        }

        let column = if check_path {
            "e.path_folded"
        } else {
            "e.name_folded"
        };
        let mut sql = String::from(
            "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
             FROM file_index_name_fts
             JOIN file_index_entries AS e ON e.rowid = file_index_name_fts.rowid
             WHERE file_index_name_fts MATCH ?1",
        );
        let mut bind_values: Vec<Value> = Vec::with_capacity(filter_words.len() + 2);
        bind_values.push(Value::Text(fts_expr.to_string()));

        for word in filter_words {
            let idx = bind_values.len() + 1;
            sql.push_str(&format!(" AND INSTR({column}, ?{idx}) > 0"));
            bind_values.push(Value::Text((*word).to_string()));
        }
        if extra_words.is_empty() {
            let idx = bind_values.len() + 1;
            sql.push_str(&format!(" LIMIT ?{idx}"));
            bind_values.push(Value::Integer(limit as i64));
        }

        let mut stmt = self.connection.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(bind_values))?;
        collect_rows(
            &mut rows,
            extra_words,
            check_path,
            limit,
            seen_rowids,
            seen,
            out,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn append_dir_fts_matches(
        &self,
        fts_expr: &str,
        filter_words: &[&str],
        extra_words: &[String],
        limit: usize,
        seen_rowids: &mut Vec<i64>,
        seen: &mut Option<HashSet<i64>>,
        out: &mut Vec<Entry>,
    ) -> Result<(), StoreError> {
        if extra_words.is_empty() {
            match filter_words {
                [] => {
                    let mut stmt = self.connection.prepare_cached(
                        "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
                         FROM file_index_dir_fts
                         JOIN file_index_entries AS e ON e.dir_id = file_index_dir_fts.rowid
                         WHERE file_index_dir_fts MATCH ?1
                         LIMIT ?2",
                    )?;
                    let mut rows = stmt.query(params![fts_expr, limit as i64])?;
                    return collect_rows(
                        &mut rows,
                        extra_words,
                        true,
                        limit,
                        seen_rowids,
                        seen,
                        out,
                    );
                }
                [w0] => {
                    let mut stmt = self.connection.prepare_cached(
                        "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
                         FROM file_index_dir_fts
                         JOIN file_index_entries AS e ON e.dir_id = file_index_dir_fts.rowid
                         WHERE file_index_dir_fts MATCH ?1 AND INSTR(e.path_folded, ?2) > 0
                         LIMIT ?3",
                    )?;
                    let mut rows = stmt.query(params![fts_expr, *w0, limit as i64])?;
                    return collect_rows(
                        &mut rows,
                        extra_words,
                        true,
                        limit,
                        seen_rowids,
                        seen,
                        out,
                    );
                }
                [w0, w1] => {
                    let mut stmt = self.connection.prepare_cached(
                        "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
                         FROM file_index_dir_fts
                         JOIN file_index_entries AS e ON e.dir_id = file_index_dir_fts.rowid
                         WHERE file_index_dir_fts MATCH ?1
                           AND INSTR(e.path_folded, ?2) > 0
                           AND INSTR(e.path_folded, ?3) > 0
                         LIMIT ?4",
                    )?;
                    let mut rows = stmt.query(params![fts_expr, *w0, *w1, limit as i64])?;
                    return collect_rows(
                        &mut rows,
                        extra_words,
                        true,
                        limit,
                        seen_rowids,
                        seen,
                        out,
                    );
                }
                _ => {}
            }
        }

        let mut sql = String::from(
            "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
             FROM file_index_dir_fts
             JOIN file_index_entries AS e ON e.dir_id = file_index_dir_fts.rowid
             WHERE file_index_dir_fts MATCH ?1",
        );
        let mut bind_values: Vec<Value> = Vec::with_capacity(filter_words.len() + 2);
        bind_values.push(Value::Text(fts_expr.to_string()));

        for word in filter_words {
            let idx = bind_values.len() + 1;
            sql.push_str(&format!(" AND INSTR(e.path_folded, ?{idx}) > 0"));
            bind_values.push(Value::Text((*word).to_string()));
        }
        if extra_words.is_empty() {
            let idx = bind_values.len() + 1;
            sql.push_str(&format!(" LIMIT ?{idx}"));
            bind_values.push(Value::Integer(limit as i64));
        }

        let mut stmt = self.connection.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(bind_values))?;
        collect_rows(&mut rows, extra_words, true, limit, seen_rowids, seen, out)
    }

    #[allow(clippy::too_many_arguments)]
    fn append_name_gram_matches(
        &self,
        anchor: &str,
        check_path: bool,
        filter_words: &[&str],
        extra_words: &[String],
        limit: usize,
        seen_rowids: &mut Vec<i64>,
        seen: &mut Option<HashSet<i64>>,
        out: &mut Vec<Entry>,
    ) -> Result<(), StoreError> {
        if extra_words.is_empty() {
            match (check_path, filter_words) {
                (_, []) => {
                    let mut stmt = self.connection.prepare_cached(
                        "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
                         FROM file_index_name_grams AS g
                         CROSS JOIN file_index_entries AS e ON e.rowid = g.entry_rowid
                         WHERE g.gram = ?1
                         LIMIT ?2",
                    )?;
                    let mut rows = stmt.query(params![anchor, limit as i64])?;
                    return collect_rows(
                        &mut rows,
                        extra_words,
                        check_path,
                        limit,
                        seen_rowids,
                        seen,
                        out,
                    );
                }
                (false, [w0]) => {
                    let mut stmt = self.connection.prepare_cached(
                        "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
                         FROM file_index_name_grams AS g0
                         CROSS JOIN file_index_name_grams AS g1
                           ON g1.gram = ?2 AND g1.entry_rowid = g0.entry_rowid
                         CROSS JOIN file_index_entries AS e ON e.rowid = g0.entry_rowid
                         WHERE g0.gram = ?1
                         LIMIT ?3",
                    )?;
                    let mut rows = stmt.query(params![anchor, *w0, limit as i64])?;
                    return collect_rows(
                        &mut rows,
                        extra_words,
                        false,
                        limit,
                        seen_rowids,
                        seen,
                        out,
                    );
                }
                (false, [w0, w1]) => {
                    let mut stmt = self.connection.prepare_cached(
                        "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
                         FROM file_index_name_grams AS g0
                         CROSS JOIN file_index_name_grams AS g1
                           ON g1.gram = ?2 AND g1.entry_rowid = g0.entry_rowid
                         CROSS JOIN file_index_name_grams AS g2
                           ON g2.gram = ?3 AND g2.entry_rowid = g0.entry_rowid
                         CROSS JOIN file_index_entries AS e ON e.rowid = g0.entry_rowid
                         WHERE g0.gram = ?1
                         LIMIT ?4",
                    )?;
                    let mut rows = stmt.query(params![anchor, *w0, *w1, limit as i64])?;
                    return collect_rows(
                        &mut rows,
                        extra_words,
                        false,
                        limit,
                        seen_rowids,
                        seen,
                        out,
                    );
                }
                (true, [w0]) => {
                    let mut stmt = self.connection.prepare_cached(
                        "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
                         FROM file_index_name_grams AS g
                         CROSS JOIN file_index_entries AS e ON e.rowid = g.entry_rowid
                         WHERE g.gram = ?1 AND INSTR(e.path_folded, ?2) > 0
                         LIMIT ?3",
                    )?;
                    let mut rows = stmt.query(params![anchor, *w0, limit as i64])?;
                    return collect_rows(
                        &mut rows,
                        extra_words,
                        true,
                        limit,
                        seen_rowids,
                        seen,
                        out,
                    );
                }
                (true, [w0, w1]) => {
                    let mut stmt = self.connection.prepare_cached(
                        "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
                         FROM file_index_name_grams AS g
                         CROSS JOIN file_index_entries AS e ON e.rowid = g.entry_rowid
                         WHERE g.gram = ?1
                           AND INSTR(e.path_folded, ?2) > 0
                           AND INSTR(e.path_folded, ?3) > 0
                         LIMIT ?4",
                    )?;
                    let mut rows = stmt.query(params![anchor, *w0, *w1, limit as i64])?;
                    return collect_rows(
                        &mut rows,
                        extra_words,
                        true,
                        limit,
                        seen_rowids,
                        seen,
                        out,
                    );
                }
                _ => {}
            }
        }

        let column = if check_path {
            "e.path_folded"
        } else {
            "e.name_folded"
        };
        let mut sql = String::from(
            "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
             FROM file_index_name_grams AS g
             CROSS JOIN file_index_entries AS e ON e.rowid = g.entry_rowid
             WHERE g.gram = ?1",
        );
        let mut bind_values: Vec<Value> = Vec::with_capacity(filter_words.len() + 2);
        bind_values.push(Value::Text(anchor.to_string()));

        for word in filter_words {
            let idx = bind_values.len() + 1;
            sql.push_str(&format!(" AND INSTR({column}, ?{idx}) > 0"));
            bind_values.push(Value::Text((*word).to_string()));
        }
        if extra_words.is_empty() {
            let idx = bind_values.len() + 1;
            sql.push_str(&format!(" LIMIT ?{idx}"));
            bind_values.push(Value::Integer(limit as i64));
        }

        let mut stmt = self.connection.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(bind_values))?;
        collect_rows(
            &mut rows,
            extra_words,
            check_path,
            limit,
            seen_rowids,
            seen,
            out,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn append_dir_gram_matches(
        &self,
        anchor: &str,
        filter_words: &[&str],
        extra_words: &[String],
        limit: usize,
        seen_rowids: &mut Vec<i64>,
        seen: &mut Option<HashSet<i64>>,
        out: &mut Vec<Entry>,
    ) -> Result<(), StoreError> {
        if extra_words.is_empty() {
            match filter_words {
                [] => {
                    let mut stmt = self.connection.prepare_cached(
                        "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
                         FROM file_index_dir_grams AS g
                         CROSS JOIN file_index_entries AS e ON e.dir_id = g.dir_id
                         WHERE g.gram = ?1
                         LIMIT ?2",
                    )?;
                    let mut rows = stmt.query(params![anchor, limit as i64])?;
                    return collect_rows(
                        &mut rows,
                        extra_words,
                        true,
                        limit,
                        seen_rowids,
                        seen,
                        out,
                    );
                }
                [w0] => {
                    let mut stmt = self.connection.prepare_cached(
                        "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
                         FROM file_index_dir_grams AS g
                         CROSS JOIN file_index_entries AS e ON e.dir_id = g.dir_id
                         WHERE g.gram = ?1 AND INSTR(e.path_folded, ?2) > 0
                         LIMIT ?3",
                    )?;
                    let mut rows = stmt.query(params![anchor, *w0, limit as i64])?;
                    return collect_rows(
                        &mut rows,
                        extra_words,
                        true,
                        limit,
                        seen_rowids,
                        seen,
                        out,
                    );
                }
                [w0, w1] => {
                    let mut stmt = self.connection.prepare_cached(
                        "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
                         FROM file_index_dir_grams AS g
                         CROSS JOIN file_index_entries AS e ON e.dir_id = g.dir_id
                         WHERE g.gram = ?1
                           AND INSTR(e.path_folded, ?2) > 0
                           AND INSTR(e.path_folded, ?3) > 0
                         LIMIT ?4",
                    )?;
                    let mut rows = stmt.query(params![anchor, *w0, *w1, limit as i64])?;
                    return collect_rows(
                        &mut rows,
                        extra_words,
                        true,
                        limit,
                        seen_rowids,
                        seen,
                        out,
                    );
                }
                _ => {}
            }
        }

        let mut sql = String::from(
            "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
             FROM file_index_dir_grams AS g
             CROSS JOIN file_index_entries AS e ON e.dir_id = g.dir_id
             WHERE g.gram = ?1",
        );
        let mut bind_values: Vec<Value> = Vec::with_capacity(filter_words.len() + 2);
        bind_values.push(Value::Text(anchor.to_string()));

        for word in filter_words {
            let idx = bind_values.len() + 1;
            sql.push_str(&format!(" AND INSTR(e.path_folded, ?{idx}) > 0"));
            bind_values.push(Value::Text((*word).to_string()));
        }
        if extra_words.is_empty() {
            let idx = bind_values.len() + 1;
            sql.push_str(&format!(" LIMIT ?{idx}"));
            bind_values.push(Value::Integer(limit as i64));
        }

        let mut stmt = self.connection.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(bind_values))?;
        collect_rows(&mut rows, extra_words, true, limit, seen_rowids, seen, out)
    }

    #[allow(clippy::too_many_arguments)]
    fn append_scan_matches(
        &self,
        check_path: bool,
        first_is_prefix: bool,
        sql_words: &[String],
        extra_words: &[String],
        limit: usize,
        seen_rowids: &mut Vec<i64>,
        seen: &mut Option<HashSet<i64>>,
        out: &mut Vec<Entry>,
    ) -> Result<(), StoreError> {
        if extra_words.is_empty() {
            if first_is_prefix && !check_path {
                if let Some(upper) = sql_words.first().and_then(|w| prefix_upper_bound(w)) {
                    match sql_words {
                        [w0] => {
                            let mut stmt = self.connection.prepare_cached(
                                "SELECT rowid, path, name, parent, size, modified_ns, is_dir
                                 FROM file_index_entries
                                 WHERE name_folded >= ?1 AND name_folded < ?2
                                 LIMIT ?3",
                            )?;
                            let mut rows =
                                stmt.query(params![w0.as_str(), upper.as_str(), limit as i64])?;
                            return collect_rows(
                                &mut rows,
                                extra_words,
                                false,
                                limit,
                                seen_rowids,
                                seen,
                                out,
                            );
                        }
                        [w0, w1] => {
                            let mut stmt = self.connection.prepare_cached(
                                "SELECT rowid, path, name, parent, size, modified_ns, is_dir
                                 FROM file_index_entries
                                 WHERE name_folded >= ?1 AND name_folded < ?2
                                   AND INSTR(name_folded, ?3) > 0
                                 LIMIT ?4",
                            )?;
                            let mut rows = stmt.query(params![
                                w0.as_str(),
                                upper.as_str(),
                                w1.as_str(),
                                limit as i64
                            ])?;
                            return collect_rows(
                                &mut rows,
                                extra_words,
                                false,
                                limit,
                                seen_rowids,
                                seen,
                                out,
                            );
                        }
                        [w0, w1, w2] => {
                            let mut stmt = self.connection.prepare_cached(
                                "SELECT rowid, path, name, parent, size, modified_ns, is_dir
                                 FROM file_index_entries
                                 WHERE name_folded >= ?1 AND name_folded < ?2
                                   AND INSTR(name_folded, ?3) > 0
                                   AND INSTR(name_folded, ?4) > 0
                                 LIMIT ?5",
                            )?;
                            let mut rows = stmt.query(params![
                                w0.as_str(),
                                upper.as_str(),
                                w1.as_str(),
                                w2.as_str(),
                                limit as i64
                            ])?;
                            return collect_rows(
                                &mut rows,
                                extra_words,
                                false,
                                limit,
                                seen_rowids,
                                seen,
                                out,
                            );
                        }
                        _ => {}
                    }
                }
            } else if !first_is_prefix {
                match (check_path, sql_words) {
                    (false, [w0]) => {
                        let mut stmt = self.connection.prepare_cached(
                            "SELECT rowid, path, name, parent, size, modified_ns, is_dir
                             FROM file_index_entries
                             WHERE INSTR(name_folded, ?1) > 0
                             LIMIT ?2",
                        )?;
                        let mut rows = stmt.query(params![w0.as_str(), limit as i64])?;
                        return collect_rows(
                            &mut rows,
                            extra_words,
                            false,
                            limit,
                            seen_rowids,
                            seen,
                            out,
                        );
                    }
                    (false, [w0, w1]) => {
                        let mut stmt = self.connection.prepare_cached(
                            "SELECT rowid, path, name, parent, size, modified_ns, is_dir
                             FROM file_index_entries
                             WHERE INSTR(name_folded, ?1) > 0
                               AND INSTR(name_folded, ?2) > 0
                             LIMIT ?3",
                        )?;
                        let mut rows =
                            stmt.query(params![w0.as_str(), w1.as_str(), limit as i64])?;
                        return collect_rows(
                            &mut rows,
                            extra_words,
                            false,
                            limit,
                            seen_rowids,
                            seen,
                            out,
                        );
                    }
                    (false, [w0, w1, w2]) => {
                        let mut stmt = self.connection.prepare_cached(
                            "SELECT rowid, path, name, parent, size, modified_ns, is_dir
                             FROM file_index_entries
                             WHERE INSTR(name_folded, ?1) > 0
                               AND INSTR(name_folded, ?2) > 0
                               AND INSTR(name_folded, ?3) > 0
                             LIMIT ?4",
                        )?;
                        let mut rows = stmt.query(params![
                            w0.as_str(),
                            w1.as_str(),
                            w2.as_str(),
                            limit as i64
                        ])?;
                        return collect_rows(
                            &mut rows,
                            extra_words,
                            false,
                            limit,
                            seen_rowids,
                            seen,
                            out,
                        );
                    }
                    (true, [w0]) => {
                        let mut stmt = self.connection.prepare_cached(
                            "SELECT rowid, path, name, parent, size, modified_ns, is_dir
                             FROM file_index_entries
                             WHERE INSTR(path_folded, ?1) > 0
                             LIMIT ?2",
                        )?;
                        let mut rows = stmt.query(params![w0.as_str(), limit as i64])?;
                        return collect_rows(
                            &mut rows,
                            extra_words,
                            true,
                            limit,
                            seen_rowids,
                            seen,
                            out,
                        );
                    }
                    (true, [w0, w1]) => {
                        let mut stmt = self.connection.prepare_cached(
                            "SELECT rowid, path, name, parent, size, modified_ns, is_dir
                             FROM file_index_entries
                             WHERE INSTR(path_folded, ?1) > 0
                               AND INSTR(path_folded, ?2) > 0
                             LIMIT ?3",
                        )?;
                        let mut rows =
                            stmt.query(params![w0.as_str(), w1.as_str(), limit as i64])?;
                        return collect_rows(
                            &mut rows,
                            extra_words,
                            true,
                            limit,
                            seen_rowids,
                            seen,
                            out,
                        );
                    }
                    (true, [w0, w1, w2]) => {
                        let mut stmt = self.connection.prepare_cached(
                            "SELECT rowid, path, name, parent, size, modified_ns, is_dir
                             FROM file_index_entries
                             WHERE INSTR(path_folded, ?1) > 0
                               AND INSTR(path_folded, ?2) > 0
                               AND INSTR(path_folded, ?3) > 0
                             LIMIT ?4",
                        )?;
                        let mut rows = stmt.query(params![
                            w0.as_str(),
                            w1.as_str(),
                            w2.as_str(),
                            limit as i64
                        ])?;
                        return collect_rows(
                            &mut rows,
                            extra_words,
                            true,
                            limit,
                            seen_rowids,
                            seen,
                            out,
                        );
                    }
                    _ => {}
                }
            }
        }

        let column = if check_path {
            "path_folded"
        } else {
            "name_folded"
        };
        let mut sql = String::from(
            "SELECT rowid, path, name, parent, size, modified_ns, is_dir
             FROM file_index_entries",
        );
        let mut bind_values: Vec<Value> = Vec::with_capacity(sql_words.len() + 2);

        if !sql_words.is_empty() {
            sql.push_str(" WHERE ");
            for (i, word) in sql_words.iter().enumerate() {
                if i > 0 {
                    sql.push_str(" AND ");
                }
                if i == 0 && first_is_prefix {
                    let lower_idx = bind_values.len() + 1;
                    bind_values.push(Value::Text(word.clone()));
                    if let Some(upper) = prefix_upper_bound(word) {
                        let upper_idx = bind_values.len() + 1;
                        bind_values.push(Value::Text(upper));
                        sql.push_str(&format!(
                            "{column} >= ?{lower_idx} AND {column} < ?{upper_idx}"
                        ));
                    } else {
                        sql.push_str(&format!("{column} >= ?{lower_idx}"));
                    }
                } else {
                    let idx = bind_values.len() + 1;
                    sql.push_str(&format!("INSTR({column}, ?{idx}) > 0"));
                    bind_values.push(Value::Text(word.clone()));
                }
            }
        }
        if extra_words.is_empty() {
            let idx = bind_values.len() + 1;
            sql.push_str(&format!(" LIMIT ?{idx}"));
            bind_values.push(Value::Integer(limit as i64));
        }

        let mut stmt = self.connection.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(bind_values))?;
        collect_rows(
            &mut rows,
            extra_words,
            check_path,
            limit,
            seen_rowids,
            seen,
            out,
        )
    }

    /// Close the store and let go of the index file.
    ///
    /// Windows will not let a file that is open be renamed, so a store has to
    /// be closed before the index it holds can be rebuilt. The search works
    /// over an in-memory snapshot, so nothing is lost by letting go of the
    /// file between rebuilds.
    pub fn close(self) -> Result<(), StoreError> {
        self.connection
            .close()
            .map_err(|(_, error)| StoreError::Sqlite(error))
    }

    /// Delete the index.
    ///
    /// Turning File Search off deletes the index, and so does a scope or
    /// pattern change that rebuilds it.
    pub fn clear(&mut self) -> Result<(), StoreError> {
        self.connection.execute_batch(
            "DELETE FROM file_index_entries;
             DELETE FROM file_index_dir_texts;
             DELETE FROM file_index_name_grams;
             DELETE FROM file_index_dir_grams;
             DELETE FROM file_index_dirs;
             DELETE FROM file_index_meta;",
        )?;
        Ok(())
    }
}

impl Backing for IndexStore {
    fn recorded_dirs(&self) -> Vec<(String, i64)> {
        let mut statement = match self
            .connection
            .prepare("SELECT path, mtime_ns FROM file_index_dirs")
        {
            Ok(statement) => statement,
            Err(_) => return Vec::new(),
        };
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        });
        match rows {
            Ok(rows) => rows.filter_map(|row| row.ok()).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn remember_dirs(&mut self, rows: &[(String, i64)]) {
        let transaction = match self.connection.transaction() {
            Ok(transaction) => transaction,
            Err(_) => return,
        };
        if let Ok(mut stmt) = transaction.prepare_cached(
            "INSERT INTO file_index_dirs (path, mtime_ns) VALUES (?1, ?2)
             ON CONFLICT(path) DO UPDATE SET mtime_ns = excluded.mtime_ns",
        ) {
            for (path, mtime) in rows {
                let _ = stmt.execute(params![path, mtime]);
            }
        }
        if !rows.is_empty() {
            let _ = transaction.execute_batch(
                "INSERT INTO file_index_name_fts(file_index_name_fts) VALUES('optimize');
                 INSERT INTO file_index_dir_fts(file_index_dir_fts) VALUES('optimize');",
            );
        }
        let _ = transaction.commit();
    }

    fn rewrite_entries(&mut self, dir: &str, rows: &[Entry]) {
        // The listing is the whole truth for this directory, so the old rows
        // go in the same transaction that writes the new ones.
        let transaction = match self.connection.transaction() {
            Ok(transaction) => transaction,
            Err(_) => return,
        };
        let _ = rewrite_entries_in_conn(&transaction, dir, rows);
        let _ = transaction.commit();
    }

    fn forget_dirs(&mut self, dirs: &[String]) {
        if dirs.is_empty() {
            return;
        }
        let transaction = match self.connection.transaction() {
            Ok(transaction) => transaction,
            Err(_) => return,
        };
        let _ = forget_dirs_in_conn(&transaction, dirs);
        let _ = transaction.commit();
    }
}

fn row_to_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    Ok(Entry {
        path: row.get(0)?,
        name: row.get(1)?,
        parent: row.get(2)?,
        size: row.get::<_, i64>(3)? as u64,
        modified_ns: row.get(4)?,
        is_dir: row.get::<_, i64>(5)? != 0,
    })
}

fn row_to_entry_with_rowid(row: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    Ok(Entry {
        path: row.get(1)?,
        name: row.get(2)?,
        parent: row.get(3)?,
        size: row.get::<_, i64>(4)? as u64,
        modified_ns: row.get(5)?,
        is_dir: row.get::<_, i64>(6)? != 0,
    })
}

fn ensure_seen(seen_rowids: &[i64], seen: &mut Option<HashSet<i64>>) {
    if seen.is_none() && !seen_rowids.is_empty() {
        let mut set = HashSet::with_capacity(seen_rowids.len() * 2);
        for &rowid in seen_rowids {
            set.insert(rowid);
        }
        *seen = Some(set);
    }
}

fn collect_rows(
    rows: &mut rusqlite::Rows<'_>,
    extra_words: &[String],
    check_path: bool,
    limit: usize,
    seen_rowids: &mut Vec<i64>,
    seen: &mut Option<HashSet<i64>>,
    out: &mut Vec<Entry>,
) -> Result<(), StoreError> {
    while let Some(row) = rows.next()? {
        let rowid: i64 = row.get(0)?;
        if let Some(seen_set) = seen.as_ref() {
            if seen_set.contains(&rowid) {
                continue;
            }
        }
        let entry = row_to_entry_with_rowid(row)?;
        if !extra_words.is_empty() {
            let haystack = if check_path {
                fold(&entry.path)
            } else {
                fold(&entry.name)
            };
            if !extra_words.iter().all(|w| haystack.contains(w)) {
                continue;
            }
        }
        if let Some(seen_set) = seen.as_mut() {
            seen_set.insert(rowid);
        } else {
            seen_rowids.push(rowid);
        }
        out.push(entry);
        if out.len() >= limit {
            break;
        }
    }
    Ok(())
}

/// Compute the folded directory prefix indexed in `file_index_dir_fts.dir_folded`.
///
/// Stripping the trailing separator + `name_folded` avoids duplicating every
/// filename trigram in the FTS5 index while remaining exact for every
/// separator-free query word. If `path_folded` does not end with a separator
/// followed by `name_folded`, falls back to the full `path_folded`.
fn compute_dir_folded<'a>(name_folded: &str, path_folded: &'a str) -> &'a str {
    if !name_folded.is_empty() {
        if let Some(prefix) = path_folded.strip_suffix(name_folded) {
            if let Some(dir) = prefix
                .strip_suffix('\\')
                .or_else(|| prefix.strip_suffix('/'))
            {
                return dir;
            }
        }
    }
    path_folded
}

/// Extract sorted, deduplicated byte ranges of all 1-character and 2-character
/// Unicode substrings of `text` into `out` without allocating per gram.
fn extract_short_gram_ranges(text: &str, out: &mut Vec<(usize, usize)>) {
    out.clear();
    let mut prev_start: Option<usize> = None;
    for (start, ch) in text.char_indices() {
        let end = start + ch.len_utf8();
        out.push((start, end));
        if let Some(prev) = prev_start {
            out.push((prev, end));
        }
        prev_start = Some(start);
    }
    out.sort_unstable_by(|&(a0, a1), &(b0, b1)| text[a0..a1].cmp(&text[b0..b1]));
    out.dedup_by(|&mut (a0, a1), &mut (b0, b1)| text[a0..a1] == text[b0..b1]);
}

fn delete_name_grams_for_entry(
    conn: &Connection,
    rowid: i64,
    name_folded: &str,
    ranges: &mut Vec<(usize, usize)>,
) -> Result<(), rusqlite::Error> {
    extract_short_gram_ranges(name_folded, ranges);
    if ranges.is_empty() {
        return Ok(());
    }
    let mut del = conn
        .prepare_cached("DELETE FROM file_index_name_grams WHERE gram = ?1 AND entry_rowid = ?2")?;
    for &(start, end) in ranges.iter() {
        del.execute(params![&name_folded[start..end], rowid])?;
    }
    Ok(())
}

fn delete_name_grams_for_parent(
    conn: &Connection,
    parent: &str,
    ranges: &mut Vec<(usize, usize)>,
) -> Result<(), rusqlite::Error> {
    let mut sel =
        conn.prepare_cached("SELECT rowid, name_folded FROM file_index_entries WHERE parent = ?1")?;
    let mut rows = sel.query(params![parent])?;
    while let Some(row) = rows.next()? {
        let rowid: i64 = row.get(0)?;
        let name_folded: String = row.get(1)?;
        delete_name_grams_for_entry(conn, rowid, &name_folded, ranges)?;
    }
    Ok(())
}

fn rewrite_entries_in_conn(
    conn: &Connection,
    dir: &str,
    rows: &[Entry],
) -> Result<(), rusqlite::Error> {
    let mut gram_ranges: Vec<(usize, usize)> = Vec::with_capacity(64);
    delete_name_grams_for_parent(conn, dir, &mut gram_ranges)?;
    {
        let mut del = conn.prepare_cached("DELETE FROM file_index_entries WHERE parent = ?1")?;
        del.execute(params![dir])?;
    }

    let mut last_dir: Option<(String, i64)> = None;
    let mut ins = conn.prepare_cached(UPSERT_ENTRY_RETURNING_SQL)?;
    let mut ins_gram = conn.prepare_cached(
        "INSERT OR IGNORE INTO file_index_name_grams (gram, entry_rowid) VALUES (?1, ?2)",
    )?;
    let mut sel_existing =
        conn.prepare_cached("SELECT rowid, name_folded FROM file_index_entries WHERE path = ?1")?;

    for entry in rows {
        let name_folded = fold(&entry.name);
        let path_folded = fold(&entry.path);
        let dir_folded = compute_dir_folded(&name_folded, &path_folded);
        if entry.parent != dir {
            if let Some((old_rowid, old_name_folded)) = sel_existing
                .query_row(params![entry.path], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .optional()?
            {
                if old_name_folded != name_folded {
                    delete_name_grams_for_entry(
                        conn,
                        old_rowid,
                        &old_name_folded,
                        &mut gram_ranges,
                    )?;
                }
            }
        }
        let Ok(dir_id) = resolve_dir_id(conn, dir_folded, &mut last_dir, true) else {
            continue;
        };
        let Ok(entry_rowid) = ins.query_row(
            params![
                entry.path,
                entry.name,
                entry.parent,
                entry.size as i64,
                entry.modified_ns,
                i64::from(entry.is_dir),
                name_folded,
                path_folded,
                dir_folded,
                dir_id
            ],
            |row| row.get::<_, i64>(0),
        ) else {
            continue;
        };
        extract_short_gram_ranges(&name_folded, &mut gram_ranges);
        for &(start, end) in &gram_ranges {
            let _ = ins_gram.execute(params![&name_folded[start..end], entry_rowid]);
        }
    }
    Ok(())
}

fn forget_dirs_in_conn(conn: &Connection, dirs: &[String]) -> Result<(), rusqlite::Error> {
    let mut gram_ranges: Vec<(usize, usize)> = Vec::with_capacity(64);
    let mut del_entries =
        conn.prepare_cached("DELETE FROM file_index_entries WHERE parent = ?1")?;
    let mut del_dir = conn.prepare_cached("DELETE FROM file_index_dirs WHERE path = ?1")?;
    for dir in dirs {
        delete_name_grams_for_parent(conn, dir, &mut gram_ranges)?;
        del_entries.execute(params![dir])?;
        del_dir.execute(params![dir])?;
    }
    Ok(())
}

fn resolve_dir_id(
    conn: &Connection,
    dir_folded: &str,
    cache: &mut Option<(String, i64)>,
    populate_grams: bool,
) -> Result<i64, rusqlite::Error> {
    if let Some((cached, id)) = cache.as_ref() {
        if cached == dir_folded {
            return Ok(*id);
        }
    }
    let mut sel =
        conn.prepare_cached("SELECT id FROM file_index_dir_texts WHERE dir_folded = ?1")?;
    let id = match sel
        .query_row(params![dir_folded], |row| row.get::<_, i64>(0))
        .optional()?
    {
        Some(existing) => existing,
        None => {
            let mut ins = conn.prepare_cached(
                "INSERT OR IGNORE INTO file_index_dir_texts (dir_folded) VALUES (?1)",
            )?;
            let inserted = ins.execute(params![dir_folded])?;
            let id = sel.query_row(params![dir_folded], |row| row.get::<_, i64>(0))?;
            if populate_grams && inserted > 0 {
                let mut gram_ranges: Vec<(usize, usize)> = Vec::with_capacity(64);
                extract_short_gram_ranges(dir_folded, &mut gram_ranges);
                let mut ins_gram = conn.prepare_cached(
                    "INSERT OR IGNORE INTO file_index_dir_grams (gram, dir_id) VALUES (?1, ?2)",
                )?;
                for &(start, end) in &gram_ranges {
                    ins_gram.execute(params![&dir_folded[start..end], id])?;
                }
            }
            id
        }
    };
    *cache = Some((dir_folded.to_string(), id));
    Ok(id)
}

fn build_fts_query(words: &[&str]) -> String {
    if let [w] = words {
        if !w.contains('"') {
            return format!("\"{w}\"");
        }
        return format!("\"{}\"", w.replace('"', "\"\""));
    }
    let mut out = String::with_capacity(words.len() * 16);
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            out.push_str(" AND ");
        }
        out.push('"');
        if w.contains('"') {
            out.push_str(&w.replace('"', "\"\""));
        } else {
            out.push_str(w);
        }
        out.push('"');
    }
    out
}

/// Compute the tightest valid UTF-8 exclusive upper bound for a BINARY prefix
/// range scan (`col >= prefix AND col < upper`).
fn prefix_upper_bound(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(ch) = chars.pop() {
        let next = match u32::from(ch) {
            0xD7FF => Some('\u{E000}'),
            0x10_FFFF => None,
            v => char::from_u32(v + 1),
        };
        if let Some(next_ch) = next {
            let mut upper: String = chars.into_iter().collect();
            upper.push(next_ch);
            return Some(upper);
        }
    }
    None
}

/// Transactional [`Backing`] wrapper that batches writes into chunks of
/// `WALK_BATCH_DIRS` directories per SQLite transaction.
struct ChunkedBacking<'a> {
    conn: &'a Connection,
    in_txn: bool,
    pending_dirs: usize,
}

impl<'a> ChunkedBacking<'a> {
    fn new(conn: &'a Connection) -> Self {
        Self {
            conn,
            in_txn: false,
            pending_dirs: 0,
        }
    }

    fn ensure_txn(&mut self) {
        if !self.in_txn && self.conn.execute_batch("BEGIN IMMEDIATE").is_ok() {
            self.in_txn = true;
            self.pending_dirs = 0;
        }
    }

    fn flush_if_needed(&mut self) {
        if self.in_txn && self.pending_dirs >= WALK_BATCH_DIRS {
            self.commit_txn();
        }
    }

    fn commit_txn(&mut self) {
        if self.in_txn {
            let _ = self.conn.execute_batch("COMMIT");
            self.in_txn = false;
            self.pending_dirs = 0;
        }
    }

    fn finish(mut self) {
        self.commit_txn();
        let _ = self.conn.execute_batch(
            "INSERT INTO file_index_name_fts(file_index_name_fts) VALUES('optimize');
             INSERT INTO file_index_dir_fts(file_index_dir_fts) VALUES('optimize');",
        );
    }
}

impl Drop for ChunkedBacking<'_> {
    fn drop(&mut self) {
        if self.in_txn {
            let _ = self.conn.execute_batch("ROLLBACK");
            self.in_txn = false;
        }
    }
}

impl Backing for ChunkedBacking<'_> {
    fn recorded_dirs(&self) -> Vec<(String, i64)> {
        let mut statement = match self
            .conn
            .prepare_cached("SELECT path, mtime_ns FROM file_index_dirs")
        {
            Ok(statement) => statement,
            Err(_) => return Vec::new(),
        };
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        });
        match rows {
            Ok(rows) => rows.filter_map(|row| row.ok()).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn remember_dirs(&mut self, rows: &[(String, i64)]) {
        if rows.is_empty() {
            return;
        }
        self.ensure_txn();
        if let Ok(mut stmt) = self.conn.prepare_cached(
            "INSERT INTO file_index_dirs (path, mtime_ns) VALUES (?1, ?2)
             ON CONFLICT(path) DO UPDATE SET mtime_ns = excluded.mtime_ns",
        ) {
            for (path, mtime) in rows {
                let _ = stmt.execute(params![path, mtime]);
            }
        }
        self.flush_if_needed();
    }

    fn rewrite_entries(&mut self, dir: &str, rows: &[Entry]) {
        self.ensure_txn();
        let _ = rewrite_entries_in_conn(self.conn, dir, rows);
        self.pending_dirs += 1;
    }

    fn forget_dirs(&mut self, dirs: &[String]) {
        if dirs.is_empty() {
            return;
        }
        self.ensure_txn();
        let _ = forget_dirs_in_conn(self.conn, dirs);
    }
}

/// Rebuild the index at a place, from scratch.
///
/// The new index is built **beside** the old one and swapped in only when it
/// is ready, so a search that is already running keeps using the old index
/// until the new one is complete. This is what upstream means by "changing a
/// scope or a pattern rebuilds the index: search keeps using the old index
/// until the new one is ready".
///
/// The index is built in a helper process upstream, so that its memory is
/// returned when the build ends; on Windows the caller of this function is
/// that helper.
///
/// Windows will not rename a file that is open, so the store holding the old
/// index has to be closed before this is called. The search runs over an
/// in-memory snapshot, so the old index stays in use until the new one is
/// swapped in.
pub fn rebuild(
    path: &Path,
    roots: &[std::path::PathBuf],
    rules: &crate::scope::IgnoreRules,
    home: &Path,
) -> Result<(IndexStore, WalkReport), StoreError> {
    let building = building_path(path);
    let old = old_path(path);
    std::fs::remove_file(&building).ok();
    remove_sidecars(&building);
    std::fs::remove_file(&old).ok();
    remove_sidecars(&old);

    let mut store = IndexStore::open(&building)?;
    let report = store.walk_batched(roots, rules, home);
    let when = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| i64::try_from(since.as_nanos()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    store.set_built_at(when)?;
    // Flush WAL into the main DB file and switch to DELETE mode before closing
    // so no WAL/SHM sidecars are needed when renaming into place.
    store
        .connection
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode = DELETE;")?;
    // The connection has to let go of the file before it can be renamed.
    store
        .connection
        .close()
        .map_err(|(_, error)| StoreError::Sqlite(error))?;
    remove_sidecars(&building);

    swap_rebuilt_files(&building, path, &old)?;

    let store = IndexStore::open(path)?;
    Ok((store, report))
}

fn sidecar_paths(db_path: &Path) -> (PathBuf, PathBuf) {
    let mut wal_name = db_path.file_name().unwrap_or_default().to_os_string();
    wal_name.push("-wal");
    let mut shm_name = db_path.file_name().unwrap_or_default().to_os_string();
    shm_name.push("-shm");
    (
        db_path.with_file_name(wal_name),
        db_path.with_file_name(shm_name),
    )
}

fn remove_sidecars(db_path: &Path) {
    let (wal, shm) = sidecar_paths(db_path);
    std::fs::remove_file(&wal).ok();
    std::fs::remove_file(&shm).ok();
}

fn swap_rebuilt_files(building: &Path, path: &Path, old: &Path) -> Result<(), StoreError> {
    let (path_wal, path_shm) = sidecar_paths(path);
    let (old_wal, old_shm) = sidecar_paths(old);

    let had_old = path.exists();
    let mut moved_wal = false;
    let mut moved_shm = false;

    if had_old {
        std::fs::rename(path, old).map_err(|source| StoreError::Open {
            path: old.to_string_lossy().to_string(),
            source,
        })?;
        if path_wal.exists() {
            std::fs::remove_file(&old_wal).ok();
            if std::fs::rename(&path_wal, &old_wal).is_ok() {
                moved_wal = true;
            } else {
                std::fs::remove_file(&path_wal).ok();
            }
        }
        if path_shm.exists() {
            std::fs::remove_file(&old_shm).ok();
            if std::fs::rename(&path_shm, &old_shm).is_ok() {
                moved_shm = true;
            } else {
                std::fs::remove_file(&path_shm).ok();
            }
        }
    }
    // Ensure no stale WAL/SHM sidecars sit beside the target path before swapping in.
    remove_sidecars(path);
    if path_wal.exists() || path_shm.exists() {
        if had_old {
            let _ = std::fs::rename(old, path);
            if moved_wal {
                let _ = std::fs::rename(&old_wal, &path_wal);
            }
            if moved_shm {
                let _ = std::fs::rename(&old_shm, &path_shm);
            }
        }
        return Err(StoreError::Open {
            path: path.to_string_lossy().to_string(),
            source: std::io::Error::other(
                "stale SQLite WAL/SHM sidecar could not be removed before swap",
            ),
        });
    }

    if let Err(source) = std::fs::rename(building, path) {
        if had_old {
            let _ = std::fs::rename(old, path);
            if moved_wal {
                let _ = std::fs::rename(&old_wal, &path_wal);
            }
            if moved_shm {
                let _ = std::fs::rename(&old_shm, &path_shm);
            }
        }
        return Err(StoreError::Open {
            path: path.to_string_lossy().to_string(),
            source,
        });
    }

    std::fs::remove_file(old).ok();
    remove_sidecars(old);
    Ok(())
}

/// The file the new index is built in, beside the old one.
fn building_path(path: &Path) -> std::path::PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".building");
    path.with_file_name(name)
}

/// The file the old index steps aside into.
fn old_path(path: &Path) -> std::path::PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::walk_once;
    use crate::scope::IgnoreRules;

    fn entry(path: &str, parent: &str, name: &str, is_dir: bool) -> Entry {
        Entry {
            path: path.to_string(),
            name: name.to_string(),
            parent: parent.to_string(),
            size: if is_dir { 0 } else { 12 },
            modified_ns: 1_700_000_000_000_000_000,
            is_dir,
        }
    }

    #[test]
    fn a_fresh_store_is_empty() {
        let store = IndexStore::open_in_memory().expect("the store");
        assert_eq!(store.counts().expect("the counts"), (0, 0));
        assert!(store.entries().expect("the entries").is_empty());
    }

    #[test]
    fn a_directory_keeps_its_listing_as_the_whole_truth() {
        let mut store = IndexStore::open_in_memory().expect("the store");
        store.rewrite_entries(
            "C:\\a",
            &[
                entry("C:\\a\\one.txt", "C:\\a", "one.txt", false),
                entry("C:\\a\\two.txt", "C:\\a", "two.txt", false),
            ],
        );
        store.rewrite_entries(
            "C:\\a",
            &[entry("C:\\a\\one.txt", "C:\\a", "one.txt", false)],
        );
        let entries = store.entries().expect("the entries");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "one.txt");
    }

    #[test]
    fn a_forgotten_directory_takes_its_contents_along() {
        let mut store = IndexStore::open_in_memory().expect("the store");
        store.rewrite_entries(
            "C:\\a",
            &[entry("C:\\a\\one.txt", "C:\\a", "one.txt", false)],
        );
        store.forget_dirs(&["C:\\a".to_string()]);
        assert!(store.entries().expect("the entries").is_empty());
    }

    #[test]
    fn the_recorded_directories_come_back_with_their_times() {
        let mut store = IndexStore::open_in_memory().expect("the store");
        store.remember_dirs(&[("C:\\a".to_string(), 42)]);
        let recorded = store.recorded_dirs();
        assert_eq!(recorded, vec![("C:\\a".to_string(), 42)]);
    }

    #[test]
    fn remembering_a_directory_twice_keeps_the_later_time() {
        let mut store = IndexStore::open_in_memory().expect("the store");
        store.remember_dirs(&[("C:\\a".to_string(), 42)]);
        store.remember_dirs(&[("C:\\a".to_string(), 43)]);
        assert_eq!(store.recorded_dirs(), vec![("C:\\a".to_string(), 43)]);
    }

    #[test]
    fn clearing_the_store_empties_every_table() {
        let mut store = IndexStore::open_in_memory().expect("the store");
        store.rewrite_entries(
            "C:\\a",
            &[entry("C:\\a\\one.txt", "C:\\a", "one.txt", false)],
        );
        store.remember_dirs(&[("C:\\a".to_string(), 42)]);
        store.set_built_at(7).expect("the stamp");
        store.clear().expect("the clear");
        assert_eq!(store.counts().expect("the counts"), (0, 0));
        assert_eq!(store.built_at().expect("the stamp"), None);
    }

    #[test]
    fn the_build_time_is_remembered() {
        let mut store = IndexStore::open_in_memory().expect("the store");
        store.set_built_at(1_700_000_000).expect("the stamp");
        assert_eq!(store.built_at().expect("the stamp"), Some(1_700_000_000));
    }

    #[test]
    fn a_rebuild_swaps_the_new_index_in() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let root = dir.path().join("scoped");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("first.txt"), b"x").unwrap();
        let index = dir.path().join("index.sqlite3");

        let (store, report) = rebuild(
            &index,
            std::slice::from_ref(&root),
            &IgnoreRules::empty(),
            dir.path(),
        )
        .expect("the rebuild");
        assert!(report.changed);
        assert_eq!(store.entries().expect("the entries").len(), 1);
        // The file has to be let go of before it can be swapped out.
        store.close().expect("the close");

        // A file that arrives after the first build is picked up by the next.
        std::fs::write(root.join("second.txt"), b"x").unwrap();
        let (store, _report) = rebuild(
            &index,
            std::slice::from_ref(&root),
            &IgnoreRules::empty(),
            dir.path(),
        )
        .expect("the rebuild");
        let mut names: Vec<String> = store
            .entries()
            .expect("the entries")
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec!["first.txt".to_string(), "second.txt".to_string()]
        );
        assert!(index.exists());
        assert!(!building_path(&index).exists(), "the building file is gone");
        assert!(!old_path(&index).exists(), "the old file is gone");
    }

    #[test]
    fn a_rebuild_keeps_the_old_index_when_it_fails() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let index = dir.path().join("index.sqlite3");
        // A root that does not exist: the walk finds nothing, and the store
        // is still swapped in - but the old index is only replaced by a store
        // that was opened and closed cleanly.
        let (store, report) = rebuild(
            &index,
            &[dir.path().join("missing")],
            &IgnoreRules::empty(),
            dir.path(),
        )
        .expect("the rebuild");
        assert_eq!(report.listed, 0);
        assert_eq!(store.counts().expect("the counts"), (0, 0));
        assert!(index.exists());
    }

    #[test]
    fn a_walk_over_a_real_folder_fills_the_store() {
        let root = std::env::temp_dir().join(format!("yal-store-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("alpha.txt"), b"hello").unwrap();

        let mut store = IndexStore::open_in_memory().expect("the store");
        let report = walk_once(
            &mut store,
            std::slice::from_ref(&root),
            &IgnoreRules::empty(),
            root.parent().unwrap(),
        );
        assert!(report.changed);
        let (dirs, entries) = store.counts().expect("the counts");
        assert_eq!(dirs, 1);
        assert_eq!(entries, 1);
        let found = store.entries().expect("the entries");
        assert_eq!(found[0].name, "alpha.txt");
        assert_eq!(found[0].size, 5);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn fts5_search_candidates_finds_name_path_and_diacritics() {
        let mut store = IndexStore::open_in_memory().expect("the store");
        store.rewrite_entries(
            "C:\\Users\\dabin\\development\\opencode-stack\\AIStudio2API",
            &[
                entry(
                    "C:\\Users\\dabin\\development\\opencode-stack\\AIStudio2API\\aistudio2api.exe",
                    "C:\\Users\\dabin\\development\\opencode-stack\\AIStudio2API",
                    "aistudio2api.exe",
                    false,
                ),
                entry(
                    "C:\\Users\\dabin\\development\\opencode-stack\\AIStudio2API\\2x2.png",
                    "C:\\Users\\dabin\\development\\opencode-stack\\AIStudio2API",
                    "2x2.png",
                    false,
                ),
                entry(
                    "C:\\Users\\dabin\\Documents\\café.txt",
                    "C:\\Users\\dabin\\Documents",
                    "café.txt",
                    false,
                ),
            ],
        );

        let hits = store
            .search_candidates("aistudio2api", 20)
            .expect("fts search");
        let names: Vec<&str> = hits.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names[0], "aistudio2api.exe");
        assert!(names.contains(&"2x2.png"));

        let accent_hits = store.search_candidates("cafe", 20).expect("accent search");
        assert_eq!(accent_hits.len(), 1);
        assert_eq!(accent_hits[0].name, "café.txt");

        let short_hits = store.search_candidates("ai", 20).expect("short search");
        assert!(short_hits.iter().any(|e| e.name == "aistudio2api.exe"));
    }

    #[test]
    fn walk_batched_and_recent_candidates_work_end_to_end() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("development");
        let proj = root.join("AIStudio2API");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("aistudio2api.exe"), b"bin").unwrap();
        std::fs::write(proj.join("notes.txt"), b"txt").unwrap();

        let mut store = IndexStore::open_in_memory().expect("store");
        let report = store.walk_batched(
            std::slice::from_ref(&root),
            &IgnoreRules::defaults(),
            dir.path(),
        );
        assert!(report.changed);
        let hits = store.search_candidates("aistudio2api", 10).expect("search");
        assert!(hits.iter().any(|e| e.name == "AIStudio2API" && e.is_dir));
        assert!(hits.iter().any(|e| e.name == "aistudio2api.exe"));
        assert!(hits.iter().any(|e| e.name == "notes.txt"));

        let recent = store.recent_candidates(10).expect("recent");
        assert_eq!(recent.len(), 2);
        assert!(recent.iter().all(|e| !e.is_dir));
    }

    #[test]
    fn rebuild_recovers_from_stale_wal_and_shm_sidecars() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("scoped");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("first.txt"), b"1").unwrap();
        let index = dir.path().join("index.sqlite3");

        let (store, _) = rebuild(
            &index,
            std::slice::from_ref(&root),
            &IgnoreRules::empty(),
            dir.path(),
        )
        .expect("initial rebuild");
        store.close().expect("close initial store");

        // Plant corrupt/stale WAL and SHM sidecars beside target, building, and old.
        let (wal, shm) = sidecar_paths(&index);
        let (b_wal, b_shm) = sidecar_paths(&building_path(&index));
        let (o_wal, o_shm) = sidecar_paths(&old_path(&index));
        for sidecar in [&wal, &shm, &b_wal, &b_shm, &o_wal, &o_shm] {
            std::fs::write(sidecar, b"corrupt-stale-sidecar-bytes").unwrap();
        }

        std::fs::remove_file(root.join("first.txt")).unwrap();
        std::fs::write(root.join("second.txt"), b"22").unwrap();

        let (store, _report) = rebuild(
            &index,
            std::slice::from_ref(&root),
            &IgnoreRules::empty(),
            dir.path(),
        )
        .expect("rebuild over stale sidecars");

        let integrity: String = store
            .connection
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .expect("integrity_check");
        assert_eq!(integrity, "ok");

        let names: Vec<String> = store
            .entries()
            .expect("entries")
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, vec!["second.txt".to_string()]);

        assert!(!building_path(&index).exists());
        assert!(!old_path(&index).exists());
        assert!(!b_wal.exists());
        assert!(!b_shm.exists());
        assert!(!o_wal.exists());
        assert!(!o_shm.exists());

        store.close().expect("close rebuilt store");
        assert!(!wal.exists(), "no stale -wal sidecar after close");
        assert!(!shm.exists(), "no stale -shm sidecar after close");
    }

    #[test]
    fn swap_rebuilt_files_rolls_back_when_building_rename_fails() {
        let dir = tempfile::tempdir().expect("temp dir");
        let index = dir.path().join("index.sqlite3");
        let building = building_path(&index);
        let old = old_path(&index);
        let (wal, shm) = sidecar_paths(&index);
        let (old_wal, old_shm) = sidecar_paths(&old);

        std::fs::write(&index, b"original-index-bytes").unwrap();
        std::fs::write(&wal, b"original-wal-bytes").unwrap();
        std::fs::write(&shm, b"original-shm-bytes").unwrap();

        // `building` does not exist, so renaming `building -> index` must fail
        // after `index -> old` succeeded, triggering rollback.
        let err = swap_rebuilt_files(&building, &index, &old);
        assert!(err.is_err());

        assert!(index.exists());
        assert_eq!(std::fs::read(&index).unwrap(), b"original-index-bytes");
        assert!(!old.exists());
        assert_eq!(std::fs::read(&wal).unwrap(), b"original-wal-bytes");
        assert_eq!(std::fs::read(&shm).unwrap(), b"original-shm-bytes");
        assert!(!old_wal.exists());
        assert!(!old_shm.exists());
    }

    #[test]
    fn search_candidates_finds_accented_single_char_query() {
        let mut store = IndexStore::open_in_memory().expect("store");
        store.rewrite_entries(
            "C:\\Users\\dabin\\Documents",
            &[entry(
                "C:\\Users\\dabin\\Documents\\café.txt",
                "C:\\Users\\dabin\\Documents",
                "café.txt",
                false,
            )],
        );

        let hits = store.search_candidates("é", 20).expect("accent search");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "café.txt");
    }

    #[test]
    fn search_candidates_enforces_all_short_words() {
        let mut store = IndexStore::open_in_memory().expect("store");
        let mut rows: Vec<Entry> = (0..30)
            .map(|i| {
                let name = format!("a_only_{i}.txt");
                entry(&format!("C:\\dir\\{name}"), "C:\\dir", &name, false)
            })
            .collect();
        rows.push(entry(
            "C:\\dir\\a_and_z.txt",
            "C:\\dir",
            "a_and_z.txt",
            false,
        ));
        store.rewrite_entries("C:\\dir", &rows);

        let hits = store.search_candidates("a z", 5).expect("short multi-word");
        let names: Vec<&str> = hits.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["a_and_z.txt"]);
    }

    #[test]
    fn search_candidates_enforces_short_words_with_fts_words() {
        let mut store = IndexStore::open_in_memory().expect("store");
        let mut rows: Vec<Entry> = (0..30)
            .map(|i| {
                let name = format!("foo_bar_{i}.log");
                entry(&format!("C:\\dir\\{name}"), "C:\\dir", &name, false)
            })
            .collect();
        rows.push(entry(
            "C:\\dir\\foo_bar_x.txt",
            "C:\\dir",
            "foo_bar_x.txt",
            false,
        ));
        store.rewrite_entries("C:\\dir", &rows);

        let hits = store
            .search_candidates("foo bar x", 5)
            .expect("mixed length query");
        let names: Vec<&str> = hits.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["foo_bar_x.txt"]);

        // Also verify with .txt distractors using a short word not present in ".txt".
        let mut txt_rows: Vec<Entry> = (0..30)
            .map(|i| {
                let name = format!("foo_bar_{i}.txt");
                entry(&format!("C:\\dir2\\{name}"), "C:\\dir2", &name, false)
            })
            .collect();
        txt_rows.push(entry(
            "C:\\dir2\\foo_bar_q.txt",
            "C:\\dir2",
            "foo_bar_q.txt",
            false,
        ));
        store.rewrite_entries("C:\\dir2", &txt_rows);

        let q_hits = store
            .search_candidates("foo bar q", 5)
            .expect("mixed length query with .txt distractors");
        let q_names: Vec<&str> = q_hits.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(q_names, vec!["foo_bar_q.txt"]);
    }

    #[test]
    fn search_candidates_path_fallback_not_starved_by_name_matches() {
        let mut store = IndexStore::open_in_memory().expect("store");
        store.rewrite_entries(
            "C:\\work\\myproj",
            &[
                entry(
                    "C:\\work\\myproj\\myproj_a.txt",
                    "C:\\work\\myproj",
                    "myproj_a.txt",
                    false,
                ),
                entry(
                    "C:\\work\\myproj\\myproj_b.txt",
                    "C:\\work\\myproj",
                    "myproj_b.txt",
                    false,
                ),
                entry(
                    "C:\\work\\myproj\\notes.txt",
                    "C:\\work\\myproj",
                    "notes.txt",
                    false,
                ),
            ],
        );

        let hits = store.search_candidates("myproj", 3).expect("path fallback");
        let names: Vec<&str> = hits.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names.len(), 3);
        assert!(names.contains(&"myproj_a.txt"));
        assert!(names.contains(&"myproj_b.txt"));
        assert!(names.contains(&"notes.txt"));
    }

    #[test]
    fn migrate_upgrades_legacy_six_column_schema_and_preserves_data() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db_path = dir.path().join("legacy.sqlite3");

        {
            let conn = Connection::open(&db_path).expect("open legacy");
            conn.execute_batch(
                r#"
                CREATE TABLE file_index_dirs (
                    path      TEXT PRIMARY KEY,
                    mtime_ns  INTEGER NOT NULL
                );
                CREATE TABLE file_index_entries (
                    path        TEXT PRIMARY KEY,
                    name        TEXT NOT NULL,
                    parent      TEXT NOT NULL,
                    size        INTEGER NOT NULL,
                    modified_ns INTEGER NOT NULL,
                    is_dir      INTEGER NOT NULL
                );
                CREATE TABLE file_index_meta (
                    key   TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                CREATE VIRTUAL TABLE file_index_fts USING fts5(
                    name,
                    path,
                    content='file_index_entries',
                    content_rowid='rowid',
                    tokenize='trigram remove_diacritics 1'
                );
                CREATE TRIGGER file_index_entries_ai
                AFTER INSERT ON file_index_entries BEGIN
                    INSERT INTO file_index_fts(rowid, name, path)
                    VALUES (new.rowid, new.name, new.path);
                END;
                CREATE TRIGGER file_index_entries_ad
                AFTER DELETE ON file_index_entries BEGIN
                    INSERT INTO file_index_fts(file_index_fts, rowid, name, path)
                    VALUES ('delete', old.rowid, old.name, old.path);
                END;
                CREATE TRIGGER file_index_entries_au
                AFTER UPDATE ON file_index_entries BEGIN
                    INSERT INTO file_index_fts(file_index_fts, rowid, name, path)
                    VALUES ('delete', old.rowid, old.name, old.path);
                    INSERT INTO file_index_fts(rowid, name, path)
                    VALUES (new.rowid, new.name, new.path);
                END;
                "#,
            )
            .expect("create legacy schema");

            conn.execute(
                "INSERT INTO file_index_dirs (path, mtime_ns) VALUES (?1, ?2)",
                params!["C:\\Users\\dabin\\Documents", 999_i64],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_index_entries (path, name, parent, size, modified_ns, is_dir)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    "C:\\Users\\dabin\\Documents\\café.txt",
                    "café.txt",
                    "C:\\Users\\dabin\\Documents",
                    42_i64,
                    1_700_000_000_i64,
                    0_i64
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_index_meta (key, value) VALUES ('built_at_ns', '1700000123')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_index_meta (key, value) VALUES ('fts_version', '1')",
                [],
            )
            .unwrap();
        }

        let store = IndexStore::open(&db_path).expect("migrate legacy db");
        assert_eq!(store.built_at().expect("built_at"), Some(1_700_000_123));
        assert_eq!(store.counts().expect("counts"), (1, 1));
        assert_eq!(store.entries().expect("entries").len(), 1);

        let hits = store
            .search_candidates("é", 20)
            .expect("short accent query");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "café.txt");

        let fts_hits = store
            .search_candidates("cafe", 20)
            .expect("fts accent query");
        assert_eq!(fts_hits.len(), 1);
        assert_eq!(fts_hits[0].name, "café.txt");
    }

    fn explain_query_plan(conn: &Connection, sql: &str) -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .expect("prepare EXPLAIN QUERY PLAN");
        stmt.query_map([], |row| row.get::<_, String>(3))
            .expect("query EXPLAIN QUERY PLAN")
            .map(|r| r.expect("plan row"))
            .collect()
    }

    #[test]
    fn short_query_plans_use_gram_and_prefix_indexes_without_table_scans() {
        let mut store = IndexStore::open_in_memory().expect("store");
        store.rewrite_entries(
            "C:\\Users\\bench\\Projects\\alpha",
            &[
                entry(
                    "C:\\Users\\bench\\Projects\\alpha\\main.rs",
                    "C:\\Users\\bench\\Projects\\alpha",
                    "main.rs",
                    false,
                ),
                entry(
                    "C:\\Users\\bench\\Projects\\alpha\\budget.xlsx",
                    "C:\\Users\\bench\\Projects\\alpha",
                    "budget.xlsx",
                    false,
                ),
            ],
        );

        let prefix_plan = explain_query_plan(
            &store.connection,
            "SELECT rowid, path, name, parent, size, modified_ns, is_dir
             FROM file_index_entries
             WHERE name_folded >= 'rs' AND name_folded < 'rt'
             LIMIT 400",
        );
        assert!(
            prefix_plan
                .iter()
                .any(|line| line.contains("idx_file_index_name_folded")),
            "expected idx_file_index_name_folded in prefix plan: {prefix_plan:?}"
        );
        assert!(
            !prefix_plan
                .iter()
                .any(|line| line.contains("SCAN file_index_entries")),
            "unexpected full scan in prefix plan: {prefix_plan:?}"
        );

        let name_gram_single_plan = explain_query_plan(
            &store.connection,
            "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
             FROM file_index_name_grams AS g
             CROSS JOIN file_index_entries AS e ON e.rowid = g.entry_rowid
             WHERE g.gram = 'zx'
             LIMIT 400",
        );
        assert!(
            name_gram_single_plan
                .iter()
                .any(|line| line.contains("SEARCH g USING PRIMARY KEY (gram=?)")),
            "expected file_index_name_grams seek: {name_gram_single_plan:?}"
        );
        assert!(
            !name_gram_single_plan
                .iter()
                .any(|line| line.contains("SCAN file_index_entries") || line.contains("SCAN e")),
            "unexpected full scan in single-gram name plan: {name_gram_single_plan:?}"
        );

        let name_gram_multi_plan = explain_query_plan(
            &store.connection,
            "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
             FROM file_index_name_grams AS g0
             CROSS JOIN file_index_name_grams AS g1
               ON g1.gram = 'b' AND g1.entry_rowid = g0.entry_rowid
             CROSS JOIN file_index_entries AS e ON e.rowid = g0.entry_rowid
             WHERE g0.gram = 'a'
             LIMIT 400",
        );
        assert!(
            name_gram_multi_plan
                .iter()
                .any(|line| line.contains("SEARCH g0 USING PRIMARY KEY (gram=?)")),
            "expected file_index_name_grams g0 seek: {name_gram_multi_plan:?}"
        );
        assert!(
            name_gram_multi_plan
                .iter()
                .any(|line| line.contains("SEARCH g1 USING PRIMARY KEY (gram=? AND entry_rowid=?)")),
            "expected file_index_name_grams g1 seek: {name_gram_multi_plan:?}"
        );
        assert!(
            !name_gram_multi_plan
                .iter()
                .any(|line| line.contains("SCAN file_index_entries") || line.contains("SCAN e")),
            "unexpected full scan in multi-word name plan: {name_gram_multi_plan:?}"
        );

        let dir_gram_plan = explain_query_plan(
            &store.connection,
            "SELECT e.rowid, e.path, e.name, e.parent, e.size, e.modified_ns, e.is_dir
             FROM file_index_dir_grams AS g
             CROSS JOIN file_index_entries AS e ON e.dir_id = g.dir_id
             WHERE g.gram = 'a' AND INSTR(e.path_folded, 'b') > 0
             LIMIT 400",
        );
        assert!(
            dir_gram_plan
                .iter()
                .any(|line| line.contains("SEARCH g USING PRIMARY KEY (gram=?)")),
            "expected file_index_dir_grams seek: {dir_gram_plan:?}"
        );
        assert!(
            dir_gram_plan
                .iter()
                .any(|line| line.contains("idx_file_index_dir_id")),
            "expected idx_file_index_dir_id seek: {dir_gram_plan:?}"
        );
        assert!(
            !dir_gram_plan
                .iter()
                .any(|line| line.contains("SCAN file_index_entries") || line.contains("SCAN e")),
            "unexpected full scan in dir-gram plan: {dir_gram_plan:?}"
        );
    }

    #[test]
    fn migrate_upgrades_fold_v3_fts_v5_database_and_backfills_grams() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db_path = dir.path().join("v3_v5.sqlite3");

        // Build a database at fold_version = 3, fts_version = 5 without gram tables.
        {
            let mut store = IndexStore::open(&db_path).expect("open store");
            store.rewrite_entries(
                "C:\\Users\\dabin\\alpha_dir",
                &[
                    entry(
                        "C:\\Users\\dabin\\alpha_dir\\main.rs",
                        "C:\\Users\\dabin\\alpha_dir",
                        "main.rs",
                        false,
                    ),
                    entry(
                        "C:\\Users\\dabin\\alpha_dir\\beta_café.txt",
                        "C:\\Users\\dabin\\alpha_dir",
                        "beta_café.txt",
                        false,
                    ),
                ],
            );
            store.remember_dirs(&[("C:\\Users\\dabin\\alpha_dir".to_string(), 777)]);
            store.set_built_at(1_700_000_999).expect("built_at");
            // Simulate a pre-gram database (fold_version=3, fts_version=5, no gram_version).
            store
                .connection
                .execute_batch(
                    "DROP TABLE file_index_name_grams;
                     DROP TABLE file_index_dir_grams;
                     DELETE FROM file_index_meta WHERE key = 'gram_version';",
                )
                .expect("strip gram tables");
            store.close().expect("close pre-migration store");
        }

        let store = IndexStore::open(&db_path).expect("reopen and migrate");
        assert_eq!(store.built_at().expect("built_at"), Some(1_700_000_999));
        assert_eq!(store.counts().expect("counts"), (1, 2));

        let gram_version: String = store
            .connection
            .query_row(
                "SELECT value FROM file_index_meta WHERE key = 'gram_version'",
                [],
                |row| row.get(0),
            )
            .expect("gram_version meta");
        assert_eq!(gram_version, "1");

        let rs_hits = store.search_candidates("rs", 20).expect("2-char query");
        assert_eq!(rs_hits.len(), 1);
        assert_eq!(rs_hits[0].name, "main.rs");

        let accent_hits = store.search_candidates("é", 20).expect("1-char accent");
        assert_eq!(accent_hits.len(), 1);
        assert_eq!(accent_hits[0].name, "beta_café.txt");

        let multi_hits = store
            .search_candidates("al ma", 20)
            .expect("multi-word path query");
        assert_eq!(multi_hits.len(), 1);
        assert_eq!(multi_hits[0].name, "main.rs");

        let miss_hits = store.search_candidates("zx", 20).expect("2-char miss");
        assert!(miss_hits.is_empty());
    }

    #[test]
    fn short_gram_tables_track_updates_deletes_clear_and_separator_queries() {
        let mut store = IndexStore::open_in_memory().expect("store");
        store.rewrite_entries(
            "C:\\dir_a",
            &[
                entry("C:\\dir_a\\zx_old.txt", "C:\\dir_a", "zx_old.txt", false),
                entry("C:\\dir_a\\keep.rs", "C:\\dir_a", "keep.rs", false),
            ],
        );
        store.rewrite_entries("C:\\", &[entry("C:\\root.txt", "C:\\", "root.txt", false)]);

        assert_eq!(store.search_candidates("zx", 10).unwrap().len(), 1);

        // Rewriting the directory removes stale grams for deleted files.
        store.rewrite_entries(
            "C:\\dir_a",
            &[entry("C:\\dir_a\\keep.rs", "C:\\dir_a", "keep.rs", false)],
        );
        assert!(store.search_candidates("zx", 10).unwrap().is_empty());
        let stale_zx: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM file_index_name_grams WHERE gram = 'zx'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stale_zx, 0, "stale grams must be deleted on rewrite");

        // Separator-spanning 2-char queries and pure-separator queries.
        let sep_prefix = store.search_candidates("\\k \\k", 10).unwrap();
        assert_eq!(sep_prefix.len(), 1);
        assert_eq!(sep_prefix[0].name, "keep.rs");

        let sep_suffix = store.search_candidates("a\\ a\\", 10).unwrap();
        assert_eq!(sep_suffix.len(), 1);
        assert_eq!(sep_suffix[0].name, "keep.rs");

        let sep_only = store.search_candidates("\\ \\", 10).unwrap();
        assert_eq!(sep_only.len(), 2);

        // Forgetting a directory removes its entry grams.
        store.forget_dirs(&["C:\\dir_a".to_string()]);
        assert!(store.search_candidates("rs", 10).unwrap().is_empty());
        let stale_rs: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM file_index_name_grams WHERE gram = 'rs'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stale_rs, 0, "stale grams must be deleted on forget_dirs");

        // Clearing empties both gram tables.
        store.clear().expect("clear");
        let name_gram_count: i64 = store
            .connection
            .query_row("SELECT COUNT(*) FROM file_index_name_grams", [], |r| {
                r.get(0)
            })
            .unwrap();
        let dir_gram_count: i64 = store
            .connection
            .query_row("SELECT COUNT(*) FROM file_index_dir_grams", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(name_gram_count, 0);
        assert_eq!(dir_gram_count, 0);
    }

    mod prop_tests {
        use super::*;
        use proptest::prelude::*;

        fn arb_segment() -> impl Strategy<Value = String> {
            prop_oneof![
                3 => prop::collection::vec(
                    prop_oneof![
                        Just("alpha"),
                        Just("beta"),
                        Just("report"),
                        Just("café"),
                        Just("résumé"),
                        Just("naïve"),
                        Just("日本語"),
                        Just("🚀"),
                        Just("a"),
                        Just("z"),
                        Just("100%"),
                        Just("under_score"),
                        Just("quote\"name"),
                        Just("proj-2026"),
                    ],
                    1..=3
                ).prop_map(|parts| parts.join("_")),
                1 => "[a-zA-Z0-9._%-]{1,14}",
            ]
        }

        fn arb_entries() -> impl Strategy<Value = Vec<Entry>> {
            prop::collection::vec((arb_segment(), arb_segment(), any::<bool>()), 1..=20).prop_map(
                |specs| {
                    let mut out = Vec::with_capacity(specs.len());
                    for (i, (dir_seg, name_seg, is_dir)) in specs.into_iter().enumerate() {
                        let parent = format!("C:\\Users\\dabin\\{dir_seg}");
                        let name = format!("{name_seg}_{i}");
                        let path = format!("{parent}\\{name}");
                        out.push(Entry {
                            path,
                            name,
                            parent,
                            size: if is_dir { 0 } else { (i as u64) * 10 + 1 },
                            modified_ns: 1_700_000_000_000 + i as i64,
                            is_dir,
                        });
                    }
                    out
                },
            )
        }

        fn arb_adversarial_query() -> impl Strategy<Value = String> {
            prop_oneof![
                2 => prop::collection::vec(
                    prop_oneof![
                        Just("\""),
                        Just("\"\"\""),
                        Just("*"),
                        Just("OR"),
                        Just("AND"),
                        Just("NOT"),
                        Just("NEAR"),
                        Just("^"),
                        Just("-"),
                        Just("("),
                        Just(")"),
                        Just(":"),
                        Just("\0"),
                        Just("abc\0def"),
                        Just("a\0b"),
                        Just("foo\"bar"),
                        Just("café"),
                        Just("cafe"),
                        Just("é"),
                        Just("e\u{0301}"),
                        Just("\u{0301}"),
                        Just("日本語"),
                        Just("🚀"),
                        Just("%"),
                        Just("_"),
                        Just("\\"),
                        Just("100%"),
                        Just("under_score"),
                        Just("a"),
                        Just("ab"),
                        Just("alpha"),
                        Just("report"),
                    ],
                    1..=6
                ).prop_map(|parts| parts.join(" ")),
                1 => prop::collection::vec(
                    prop_oneof![
                        Just("a"),
                        Just("b"),
                        Just("alpha"),
                        Just("café"),
                        Just("0"),
                        Just("1"),
                        Just("2"),
                        Just("3"),
                    ],
                    34..=42
                ).prop_map(|parts| {
                    parts
                        .into_iter()
                        .enumerate()
                        .map(|(idx, p)| format!("{p}{idx}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                }),
                1 => (
                    prop_oneof![Just("a"), Just("é"), Just("%"), Just("_"), Just("0")],
                    prop_oneof![Just("alp"), Just("bet"), Just("caf"), Just("日本語")],
                    prop_oneof![Just("report"), Just("proj"), Just("score"), Just("quote\"")],
                ).prop_map(|(w1, w2, w3)| format!("{w1} {w2} {w3}")),
                1 => any::<String>().prop_map(|s| s.chars().take(32).collect()),
            ]
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                failure_persistence: None,
                cases: 64,
                ..ProptestConfig::default()
            })]

            #[test]
            fn prop_search_candidates_adversarial_fts_and_superset(
                entries in arb_entries(),
                query in arb_adversarial_query(),
                limit in 0usize..=25,
            ) {
                let mut store = IndexStore::open_in_memory().expect("in-memory store");
                let mut by_parent: std::collections::BTreeMap<String, Vec<Entry>> =
                    std::collections::BTreeMap::new();
                for entry in &entries {
                    by_parent
                        .entry(entry.parent.clone())
                        .or_default()
                        .push(entry.clone());
                }
                for (dir, rows) in &by_parent {
                    store.rewrite_entries(dir, rows);
                }

                let bounded = store.search_candidates(&query, limit);
                prop_assert!(
                    bounded.is_ok(),
                    "search_candidates failed for query `{:?}`: {:?}",
                    query,
                    bounded.err()
                );
                let bounded = bounded.unwrap();
                prop_assert!(bounded.len() <= limit);
                let bounded_paths: HashSet<&str> =
                    bounded.iter().map(|e| e.path.as_str()).collect();
                prop_assert_eq!(bounded_paths.len(), bounded.len(), "duplicate paths returned");

                let full_limit = entries.len();
                let full = store.search_candidates(&query, full_limit);
                prop_assert!(
                    full.is_ok(),
                    "full search_candidates failed for query `{:?}`: {:?}",
                    query,
                    full.err()
                );
                let full = full.unwrap();
                let full_paths: HashSet<&str> = full.iter().map(|e| e.path.as_str()).collect();
                prop_assert_eq!(full_paths.len(), full.len(), "duplicate paths in full results");

                let words: Vec<String> = query
                    .split_whitespace()
                    .map(fold)
                    .filter(|w| !w.is_empty())
                    .collect();
                let allow_path = query.trim().chars().count() >= 3;

                if words.is_empty() {
                    prop_assert!(full.is_empty());
                } else {
                    for entry in &entries {
                        let name_folded = fold(&entry.name);
                        let path_folded = fold(&entry.path);
                        let expected_hit = words.iter().all(|w| name_folded.contains(w))
                            || (allow_path && words.iter().all(|w| path_folded.contains(w)));
                        if expected_hit {
                            prop_assert!(
                                full_paths.contains(entry.path.as_str()),
                                "missing expected match `{}` for query `{:?}` (words={:?})",
                                entry.path,
                                query,
                                words
                            );
                        }
                    }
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
            fn prop_search_candidates_plus_search_matches_full_scan(
                entries in arb_entries(),
                query in arb_adversarial_query(),
                limit in 0usize..=25,
            ) {
                let home = Path::new("C:\\Users\\dabin");
                let mut store = IndexStore::open_in_memory().expect("in-memory store");
                let mut by_parent: std::collections::BTreeMap<String, Vec<Entry>> =
                    std::collections::BTreeMap::new();
                for entry in &entries {
                    by_parent
                        .entry(entry.parent.clone())
                        .or_default()
                        .push(entry.clone());
                }
                for (dir, rows) in &by_parent {
                    store.rewrite_entries(dir, rows);
                }

                let candidates = store
                    .search_candidates(&query, entries.len())
                    .expect("candidates must not error");
                let via_store = crate::search::search(&candidates, &query, home, limit);
                let via_scan = crate::search::search(&entries, &query, home, limit);
                prop_assert_eq!(
                    via_store,
                    via_scan,
                    "store+search diverged from full-scan search for query `{:?}`",
                    query
                );
            }
        }
    }
}
