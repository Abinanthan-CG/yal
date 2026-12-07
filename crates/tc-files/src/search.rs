//! The search over the index.
//!
//! Upstream's rules:
//!
//! - **Every word you type must appear in the file name, in any order.**
//! - **The best matches come first**: an exact name, then names that start
//!   with what you typed.
//! - **Files in the home folder rank above hidden files** and the contents of
//!   the program folders.
//! - **At most 200 results are shown.**
//! - **With nothing typed**, the list is the files in the home folder that
//!   changed most recently.

use std::borrow::Cow;
use std::path::Path;

use unicode_normalization::UnicodeNormalization;

use crate::index::Entry;

/// The most results the palette shows.
pub const RESULT_LIMIT: usize = 200;

/// How many recent files the empty list shows.
pub const RECENT_LIMIT: usize = 20;

/// Fold a single Latin-1 (`U+0080..=U+00FF`) character the same way
/// `text.to_lowercase().nfkd()` followed by stripping combining marks does.
/// Returns `None` for characters whose NFKD expansion is multi-char or special
/// (e.g. `µ`, `ª`, `º`, `¼`, `½`, `¾`, `²`, `³`, `¹`, `¨`, `¯`, `´`, `¸`, ` `).
#[inline]
fn fold_latin1_simple(ch: char) -> Option<char> {
    let code = ch as u32;
    let mapped = match code {
        0xC0..=0xC5 | 0xE0..=0xE5 => 'a',
        0xC7 | 0xE7 => 'c',
        0xC8..=0xCB | 0xE8..=0xEB => 'e',
        0xCC..=0xCF | 0xEC..=0xEF => 'i',
        0xD1 | 0xF1 => 'n',
        0xD2..=0xD6 | 0xF2..=0xF6 => 'o',
        0xD9..=0xDC | 0xF9..=0xFC => 'u',
        0xDD | 0xFD | 0xFF => 'y',
        0xC6 | 0xE6 => 'æ',
        0xD0 | 0xF0 => 'ð',
        0xD8 | 0xF8 => 'ø',
        0xDE | 0xFE => 'þ',
        0xDF => 'ß',
        0xA1..=0xA7
        | 0xA9
        | 0xAB..=0xAE
        | 0xB0..=0xB1
        | 0xB6..=0xB7
        | 0xBB
        | 0xBF
        | 0xD7
        | 0xF7 => ch,
        _ => return None,
    };
    Some(mapped)
}

/// Fold a name for matching: lower case, and without the accents.
///
/// Upstream's matching ignores case and accents, so `cafe` finds `café` and
/// the other way round.
pub fn fold(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    // Fast single-pass path for ASCII + simple Latin-1 (covers Western European
    // accented filenames like `café`, `résumé`, `énergie`, `Été` with zero
    // intermediate `to_lowercase()` String and zero NFKD iterator overhead).
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_ascii() {
            out.push(ch.to_ascii_lowercase());
        } else if let Some(simple) = fold_latin1_simple(ch) {
            out.push(simple);
        } else {
            return text
                .to_lowercase()
                .nfkd()
                .filter(|character| !unicode_normalization::char::is_combining_mark(*character))
                .collect();
        }
    }
    out
}

#[inline]
fn fold_into<'a>(text: &'a str, buf: &'a mut String) -> &'a str {
    if text
        .bytes()
        .all(|b| b.is_ascii() && !b.is_ascii_uppercase())
    {
        return text;
    }
    buf.clear();
    if text.is_ascii() {
        buf.reserve(text.len());
        for b in text.bytes() {
            buf.push(b.to_ascii_lowercase() as char);
        }
        return buf.as_str();
    }
    buf.reserve(text.len());
    for ch in text.chars() {
        if ch.is_ascii() {
            buf.push(ch.to_ascii_lowercase());
        } else if let Some(simple) = fold_latin1_simple(ch) {
            buf.push(simple);
        } else {
            buf.clear();
            for c in text
                .to_lowercase()
                .nfkd()
                .filter(|character| !unicode_normalization::char::is_combining_mark(*character))
            {
                buf.push(c);
            }
            return buf.as_str();
        }
    }
    buf.as_str()
}

#[inline]
fn fold_cow(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut first_special = None;
    for (i, &b) in bytes.iter().enumerate() {
        if b >= 0x80 || b.is_ascii_uppercase() {
            first_special = Some(i);
            break;
        }
    }
    let Some(pos) = first_special else {
        return Cow::Borrowed(text);
    };
    if bytes[pos] < 0x80 && bytes[pos..].is_ascii() {
        let mut out = String::with_capacity(text.len());
        out.push_str(&text[..pos]);
        for &b in &bytes[pos..] {
            out.push(b.to_ascii_lowercase() as char);
        }
        return Cow::Owned(out);
    }
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..pos]);
    for ch in text[pos..].chars() {
        if ch.is_ascii() {
            out.push(ch.to_ascii_lowercase());
        } else if let Some(simple) = fold_latin1_simple(ch) {
            out.push(simple);
        } else {
            return Cow::Owned(
                text.to_lowercase()
                    .nfkd()
                    .filter(|character| !unicode_normalization::char::is_combining_mark(*character))
                    .collect(),
            );
        }
    }
    Cow::Owned(out)
}

#[inline]
fn lowercase_cow(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut first_special = None;
    for (i, &b) in bytes.iter().enumerate() {
        if b >= 0x80 || b.is_ascii_uppercase() {
            first_special = Some(i);
            break;
        }
    }
    let Some(pos) = first_special else {
        return Cow::Borrowed(text);
    };
    if bytes[pos] < 0x80 && bytes[pos..].is_ascii() {
        let mut out = String::with_capacity(text.len());
        out.push_str(&text[..pos]);
        for &b in &bytes[pos..] {
            out.push(b.to_ascii_lowercase() as char);
        }
        return Cow::Owned(out);
    }
    // Fast check: ASCII lowercase/non-alpha and Latin-1 lowercase (`0xDF..=0xFF`,
    // which are all unchanged by `str::to_lowercase()`) need no allocation.
    let mut already_lower = true;
    for ch in text[pos..].chars() {
        let code = ch as u32;
        if code < 0x80 {
            if (code as u8).is_ascii_uppercase() {
                already_lower = false;
                break;
            }
        } else if (0xDF..=0xFF).contains(&code) {
            continue;
        } else if code == 0x03A3 || !ch.to_lowercase().eq(std::iter::once(ch)) {
            already_lower = false;
            break;
        }
    }
    if already_lower {
        return Cow::Borrowed(text);
    }
    Cow::Owned(text.to_lowercase())
}

/// How well a name or path matched. Lower is better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchTier {
    /// The name is exactly what was typed.
    Exact,
    /// The name starts with what was typed.
    Prefix,
    /// The name contains every word, somewhere.
    Contains,
    /// Every word appears in the path relative to the user's home folder
    /// (e.g., files inside a matching folder like `AIStudio2API\runtime\...`).
    PathContains,
}

/// The words of a query, case- and accent-folded, dropping words that fold to empty
/// (such as standalone combining diacritical marks).
pub fn query_words(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(fold)
        .filter(|word| !word.is_empty())
        .collect()
}

/// Whether every word of the query appears in the name.
pub fn matches_words(name: &str, words: &[String]) -> bool {
    if words.is_empty() {
        return false;
    }
    let lowered = fold_cow(name);
    words.iter().all(|word| lowered.contains(word.as_str()))
}

/// Relative path text used for fallback path-segment matching.
///
/// Strips `home` first so queries matching the user's profile folder name
/// (e.g. `users` or the username) never spuriously match every file on disk.
#[cfg(test)]
fn relative_path_for_search<'a>(path: &'a str, home: &Path) -> &'a str {
    let home_str = home.to_string_lossy();
    let home_trimmed = home_str.trim_end_matches(['\\', '/']);
    relative_path_for_home_trimmed(path, home_trimmed)
}

#[inline]
fn relative_path_for_home_trimmed<'a>(path: &'a str, home_trimmed: &str) -> &'a str {
    let home_len = home_trimmed.len();
    if home_len > 0
        && path.len() > home_len
        && path.is_char_boundary(home_len)
        && path
            .as_bytes()
            .get(..home_len)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(home_trimmed.as_bytes()))
    {
        let rest = &path[home_len..];
        if let Some(stripped) = rest.strip_prefix('\\').or_else(|| rest.strip_prefix('/')) {
            return stripped;
        }
    }
    path
}

#[inline]
fn tier_of_folded(lowered_name: &str, folded_query: &str) -> MatchTier {
    if !folded_query.is_empty() {
        if lowered_name == folded_query {
            return MatchTier::Exact;
        }
        if lowered_name.starts_with(folded_query) {
            return MatchTier::Prefix;
        }
    }
    MatchTier::Contains
}

/// How well a name matched.
pub fn tier_of(name: &str, query: &str) -> MatchTier {
    let lowered = fold_cow(name);
    let folded_query = fold_cow(query.trim());
    tier_of_folded(&lowered, &folded_query)
}

/// Whether a path is hidden: a dot-file, or something inside one.
pub fn is_hidden(path: &Path) -> bool {
    if let Some(s) = path.to_str() {
        return is_hidden_str(s, path);
    }
    path.components()
        .any(|component| component.as_os_str().as_encoded_bytes().starts_with(b"."))
}

#[inline]
fn is_hidden_str(s: &str, path: &Path) -> bool {
    let bytes = s.as_bytes();
    let mut has_leading_dot = bytes.first() == Some(&b'.');
    if !has_leading_dot {
        let mut i = 0;
        while i + 1 < bytes.len() {
            let b = bytes[i];
            if (b == b'\\' || b == b'/') && bytes[i + 1] == b'.' {
                has_leading_dot = true;
                break;
            }
            i += 1;
        }
    }
    if !has_leading_dot {
        return false;
    }
    path.components()
        .any(|component| component.as_os_str().as_encoded_bytes().starts_with(b"."))
}

#[inline]
fn eq_ascii_lower(slice: &[u8], needle_lower: &[u8]) -> bool {
    slice.len() >= needle_lower.len()
        && slice[..needle_lower.len()]
            .iter()
            .zip(needle_lower)
            .all(|(&h, &n)| h.to_ascii_lowercase() == n)
}

/// Single-pass ASCII case-insensitive check for Windows program/system folders.
/// Falls back to full Unicode `to_lowercase()` only if `U+0130` (`İ`, UTF-8 `C4 B0`)
/// appears in the path.
#[inline]
fn is_program_area_str(s: &str) -> bool {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut has_dotted_cap_i = false;
    let mut i = 0;
    while i < len {
        match bytes[i] {
            b'\\' => {
                if i + 1 < len {
                    match bytes[i + 1] | 0x20 {
                        b'p' if eq_ascii_lower(&bytes[i + 1..], b"program files")
                            || eq_ascii_lower(&bytes[i + 1..], b"programdata") =>
                        {
                            return true;
                        }
                        b'a' if eq_ascii_lower(&bytes[i + 1..], b"appdata") => return true,
                        b'w' if eq_ascii_lower(&bytes[i + 1..], b"windows\\") => return true,
                        _ => {}
                    }
                }
            }
            b'$' if eq_ascii_lower(&bytes[i..], b"$recycle.bin") => return true,
            0xC4 if i + 1 < len && bytes[i + 1] == 0xB0 => {
                has_dotted_cap_i = true;
            }
            _ => {}
        }
        i += 1;
    }
    if has_dotted_cap_i {
        let lower = s.to_lowercase();
        return lower.contains("\\program files")
            || lower.contains("\\appdata")
            || lower.contains("\\programdata")
            || lower.contains("\\windows\\")
            || lower.contains("$recycle.bin");
    }
    false
}

/// Whether a path is inside one of the program folders.
///
/// Upstream leaves the contents of application bundles and the busiest parts
/// of the system folders out of the ranking; on Windows those are the program
/// folders and the app data.
pub fn is_program_area(path: &Path) -> bool {
    let text = path.to_string_lossy();
    is_program_area_str(&text)
}

/// Combined single-pass check for hidden segments (`/.` or `\.`) and Windows
/// program/system folders over a path slice.
#[inline]
fn is_hidden_or_program_area_tail(tail: &str, full_path: &Path) -> bool {
    let bytes = tail.as_bytes();
    let len = bytes.len();
    let mut has_leading_dot = bytes.first() == Some(&b'.');
    let mut has_dotted_cap_i = false;
    let mut i = 0;
    while i < len {
        match bytes[i] {
            b'\\' => {
                if i + 1 < len {
                    let next = bytes[i + 1];
                    if next == b'.' {
                        has_leading_dot = true;
                    } else {
                        match next | 0x20 {
                            b'p' if eq_ascii_lower(&bytes[i + 1..], b"program files")
                                || eq_ascii_lower(&bytes[i + 1..], b"programdata") =>
                            {
                                return true;
                            }
                            b'a' if eq_ascii_lower(&bytes[i + 1..], b"appdata") => return true,
                            b'w' if eq_ascii_lower(&bytes[i + 1..], b"windows\\") => return true,
                            _ => {}
                        }
                    }
                }
            }
            b'/' => {
                if i + 1 < len && bytes[i + 1] == b'.' {
                    has_leading_dot = true;
                }
            }
            b'$' => {
                if eq_ascii_lower(&bytes[i..], b"$recycle.bin") {
                    return true;
                }
            }
            0xC4 if i + 1 < len && bytes[i + 1] == 0xB0 => {
                has_dotted_cap_i = true;
            }
            _ => {}
        }
        i += 1;
    }
    if has_leading_dot
        && full_path
            .components()
            .any(|component| component.as_os_str().as_encoded_bytes().starts_with(b"."))
    {
        return true;
    }
    if has_dotted_cap_i {
        let lower = tail.to_lowercase();
        return lower.contains("\\program files")
            || lower.contains("\\appdata")
            || lower.contains("\\programdata")
            || lower.contains("\\windows\\")
            || lower.contains("$recycle.bin");
    }
    false
}

struct HomeInfo<'a> {
    path: &'a Path,
    trimmed: &'a str,
    simple_clean: bool,
}

impl<'a> HomeInfo<'a> {
    fn new(path: &'a Path, trimmed: &'a str) -> Self {
        let simple_clean =
            is_simple_home_prefix(trimmed) && !is_hidden(path) && !is_program_area(path);
        Self {
            path,
            trimmed,
            simple_clean,
        }
    }

    #[inline]
    fn is_own_file(&self, entry: &Entry) -> bool {
        let path_str = entry.path.as_str();
        let path = Path::new(path_str);
        if self.simple_clean {
            let hb = self.trimmed.as_bytes();
            let pb = path_str.as_bytes();
            if pb.len() >= hb.len() && pb[..hb.len()] == *hb {
                if pb.len() == hb.len() {
                    return true;
                }
                if matches!(pb[hb.len()], b'\\' | b'/') {
                    return !is_hidden_or_program_area_tail(&path_str[hb.len()..], path);
                }
            }
        }
        path.starts_with(self.path)
            && !is_hidden_str(path_str, path)
            && !is_program_area_str(path_str)
    }
}

#[inline]
fn is_simple_home_prefix(home_trimmed: &str) -> bool {
    !home_trimmed.is_empty()
        && !home_trimmed.contains(".")
        && !home_trimmed.contains("\\\\")
        && !home_trimmed.contains("//")
        && !home_trimmed.contains('/')
}

/// Whether an entry belongs in the user's own files: under the home folder,
/// not hidden, and not in a program folder.
pub fn is_own_file(entry: &Entry, home: &Path) -> bool {
    let path = Path::new(&entry.path);
    path.starts_with(home) && !is_hidden_str(&entry.path, path) && !is_program_area_str(&entry.path)
}

struct ScoredMatch<'a> {
    tier: MatchTier,
    not_own: bool,
    name_lower: Cow<'a, str>,
    entry: &'a Entry,
    idx: usize,
}

#[inline]
fn compare_scored(a: &ScoredMatch<'_>, b: &ScoredMatch<'_>) -> std::cmp::Ordering {
    a.tier
        .cmp(&b.tier)
        .then_with(|| a.not_own.cmp(&b.not_own))
        .then_with(|| a.name_lower.as_ref().cmp(b.name_lower.as_ref()))
        .then_with(|| a.entry.path.cmp(&b.entry.path))
        .then_with(|| a.idx.cmp(&b.idx))
}

/// The files and folders that match a query.
///
/// Filename matches (`Exact` → `Prefix` → `Contains`) always rank strictly
/// above path-segment matches (`PathContains`), which activate for queries of
/// 3+ characters so searching a project/folder name also surfaces files inside it.
pub fn search(entries: &[Entry], query: &str, home: &Path, limit: usize) -> Vec<Entry> {
    if limit == 0 {
        return Vec::new();
    }
    let words = query_words(query);
    if words.is_empty() {
        return Vec::new();
    }
    let trimmed = query.trim();
    let allow_path_match = trimmed.chars().count() >= 3;
    let folded_query = fold_cow(trimmed);
    let home_str = home.to_string_lossy();
    let home_trimmed = home_str.trim_end_matches(['\\', '/']);
    let home_info = HomeInfo::new(home, home_trimmed);

    let mut fold_buf = String::with_capacity(128);
    let mut matches: Vec<ScoredMatch<'_>> = Vec::with_capacity(entries.len().min(limit * 2));
    for (idx, entry) in entries.iter().enumerate() {
        let name_folded = fold_into(&entry.name, &mut fold_buf);
        let name_already_ascii_lower = std::ptr::eq(name_folded.as_ptr(), entry.name.as_ptr());
        let tier = if words.iter().all(|w| name_folded.contains(w.as_str())) {
            Some(tier_of_folded(name_folded, &folded_query))
        } else if allow_path_match {
            let rel = relative_path_for_home_trimmed(&entry.path, home_trimmed);
            let path_folded = fold_into(rel, &mut fold_buf);
            if words.iter().all(|w| path_folded.contains(w.as_str())) {
                Some(MatchTier::PathContains)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(tier) = tier {
            let name_lower = if name_already_ascii_lower {
                Cow::Borrowed(entry.name.as_str())
            } else {
                lowercase_cow(&entry.name)
            };
            matches.push(ScoredMatch {
                tier,
                not_own: !home_info.is_own_file(entry),
                name_lower,
                entry,
                idx,
            });
        }
    }
    if matches.len() > limit {
        matches.select_nth_unstable_by(limit, compare_scored);
        matches.truncate(limit);
    }
    matches.sort_unstable_by(compare_scored);
    matches.into_iter().map(|m| m.entry.clone()).collect()
}

/// The files that changed most recently in the home folder.
///
/// Upstream: with nothing typed the list shows the twenty files in the home
/// folder that changed most recently, and hidden files and the contents of
/// application bundles are left out.
pub fn recent(entries: &[Entry], home: &Path, limit: usize) -> Vec<Entry> {
    if limit == 0 {
        return Vec::new();
    }
    let home_str = home.to_string_lossy();
    let home_trimmed = home_str.trim_end_matches(['\\', '/']);
    let home_info = HomeInfo::new(home, home_trimmed);
    let mut recent: Vec<(i64, Cow<'_, str>, usize, &Entry)> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| !entry.is_dir && home_info.is_own_file(entry))
        .map(|(idx, entry)| (entry.modified_ns, lowercase_cow(&entry.name), idx, entry))
        .collect();
    let cmp = |a: &(i64, Cow<'_, str>, usize, &Entry), b: &(i64, Cow<'_, str>, usize, &Entry)| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.as_ref().cmp(b.1.as_ref()))
            .then_with(|| a.2.cmp(&b.2))
    };
    if recent.len() > limit {
        recent.select_nth_unstable_by(limit, cmp);
        recent.truncate(limit);
    }
    recent.sort_unstable_by(cmp);
    recent
        .into_iter()
        .map(|(_, _, _, entry)| entry.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, name: &str, modified_ns: i64, is_dir: bool) -> Entry {
        Entry {
            path: path.to_string(),
            name: name.to_string(),
            parent: path
                .rsplit_once('\\')
                .map(|(parent, _)| parent)
                .unwrap_or("")
                .to_string(),
            size: 10,
            modified_ns,
            is_dir,
        }
    }

    fn sample() -> (Vec<Entry>, std::path::PathBuf) {
        let home = std::path::PathBuf::from("C:\\Users\\dabin");
        let entries = vec![
            entry(
                "C:\\Users\\dabin\\Documents\\annual report.pdf",
                "annual report.pdf",
                300,
                false,
            ),
            entry(
                "C:\\Users\\dabin\\Documents\\annual-report.txt",
                "annual-report.txt",
                200,
                false,
            ),
            entry(
                "C:\\Users\\dabin\\Documents\\report.md",
                "report.md",
                100,
                false,
            ),
            entry(
                "C:\\Users\\dabin\\Documents\\notes.txt",
                "notes.txt",
                400,
                false,
            ),
            entry(
                "C:\\Users\\dabin\\.hidden\\secret.pdf",
                "secret.pdf",
                500,
                false,
            ),
            entry(
                "C:\\Program Files\\App\\readme.txt",
                "readme.txt",
                600,
                false,
            ),
        ];
        (entries, home)
    }

    #[test]
    fn every_word_must_appear_in_the_name() {
        let words = query_words("annual report");
        assert_eq!(words, vec!["annual".to_string(), "report".to_string()]);
        assert!(matches_words("annual report.pdf", &words));
        assert!(matches_words("report annual.pdf", &words), "any order");
        assert!(!matches_words("annual.pdf", &words));
    }

    #[test]
    fn an_empty_query_matches_nothing() {
        assert!(query_words("   ").is_empty());
        assert!(!matches_words("anything", &query_words("")));
    }

    #[test]
    fn the_best_matches_come_first() {
        let (entries, home) = sample();
        let results = search(&entries, "annual report", &home, RESULT_LIMIT);
        assert_eq!(results[0].name, "annual report.pdf", "the exact name first");
        assert_eq!(results[1].name, "annual-report.txt");
    }

    #[test]
    fn a_name_that_starts_with_the_query_comes_before_one_that_only_contains_it() {
        let (entries, home) = sample();
        let results = search(&entries, "annual", &home, RESULT_LIMIT);
        assert_eq!(results[0].name, "annual report.pdf");
        assert_eq!(results[1].name, "annual-report.txt");
    }

    #[test]
    fn a_name_that_is_exactly_the_query_beats_a_longer_one() {
        let (entries, home) = sample();
        let results = search(&entries, "report.md", &home, RESULT_LIMIT);
        assert_eq!(results[0].name, "report.md");
    }

    #[test]
    fn the_users_own_files_come_before_the_rest() {
        let home = std::path::PathBuf::from("C:\\Users\\dabin");
        let entries = vec![
            entry("C:\\Program Files\\App\\notes.txt", "notes.txt", 100, false),
            entry(
                "C:\\Users\\dabin\\Documents\\notes.txt",
                "notes.txt",
                100,
                false,
            ),
        ];
        let results = search(&entries, "notes", &home, RESULT_LIMIT);
        assert_eq!(results[0].path, "C:\\Users\\dabin\\Documents\\notes.txt");
    }

    #[test]
    fn a_hidden_file_ranks_below_the_users_own() {
        let home = std::path::PathBuf::from("C:\\Users\\dabin");
        let entries = vec![
            entry(
                "C:\\Users\\dabin\\.hidden\\secret.pdf",
                "secret.pdf",
                100,
                false,
            ),
            entry(
                "C:\\Users\\dabin\\Documents\\secret.pdf",
                "secret.pdf",
                100,
                false,
            ),
        ];
        let results = search(&entries, "secret", &home, RESULT_LIMIT);
        assert_eq!(results[0].path, "C:\\Users\\dabin\\Documents\\secret.pdf");
    }

    #[test]
    fn a_file_in_a_program_folder_is_never_in_the_users_own_files() {
        let home = std::path::PathBuf::from("C:\\Users\\dabin");
        let program = entry(
            "C:\\Program Files\\App\\readme.txt",
            "readme.txt",
            100,
            false,
        );
        assert!(!is_own_file(&program, &home));
        let own = entry(
            "C:\\Users\\dabin\\Documents\\readme.txt",
            "readme.txt",
            100,
            false,
        );
        assert!(is_own_file(&own, &home));
    }

    #[test]
    fn the_limit_is_honoured() {
        let (entries, home) = sample();
        let results = search(&entries, "txt", &home, 1);
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn nothing_matches_the_empty_query() {
        let (entries, home) = sample();
        assert!(search(&entries, "", &home, RESULT_LIMIT).is_empty());
    }

    #[test]
    fn a_folder_is_found_as_well_as_a_file() {
        let home = std::path::PathBuf::from("C:\\Users\\dabin");
        let entries = vec![entry(
            "C:\\Users\\dabin\\Documents\\Projects",
            "Projects",
            100,
            true,
        )];
        let results = search(&entries, "projects", &home, RESULT_LIMIT);
        assert_eq!(results.len(), 1);
        assert!(results[0].is_dir);
    }

    #[test]
    fn the_recent_list_is_the_home_folders_newest_files() {
        let (entries, home) = sample();
        let results = recent(&entries, &home, RECENT_LIMIT);
        assert_eq!(results[0].name, "notes.txt", "the newest own file");
        assert_eq!(results[1].name, "annual report.pdf");
    }

    #[test]
    fn the_recent_list_leaves_out_hidden_and_program_files() {
        let (entries, home) = sample();
        let results = recent(&entries, &home, RECENT_LIMIT);
        let names: Vec<&str> = results.iter().map(|entry| entry.name.as_str()).collect();
        assert!(!names.contains(&"secret.pdf"), "hidden files are left out");
        assert!(!names.contains(&"readme.txt"), "program files are left out");
    }

    #[test]
    fn the_recent_list_honours_its_limit() {
        let (entries, home) = sample();
        assert_eq!(recent(&entries, &home, 1).len(), 1);
    }

    #[test]
    fn the_matching_ignores_the_accents() {
        let home = std::path::PathBuf::from("C:\\Users\\dabin");
        let entries = vec![entry(
            "C:\\Users\\dabin\\Documents\\café.txt",
            "café.txt",
            100,
            false,
        )];
        assert_eq!(search(&entries, "cafe", &home, RESULT_LIMIT).len(), 1);
        assert_eq!(search(&entries, "café", &home, RESULT_LIMIT).len(), 1);
    }

    #[test]
    fn path_matches_rank_below_filename_matches_and_ignore_home_prefix() {
        let home = std::path::PathBuf::from("C:\\Users\\dabin");
        let entries = vec![
            entry(
                "C:\\Users\\dabin\\development\\opencode-stack\\AIStudio2API\\runtime\\2x2.png",
                "2x2.png",
                300,
                false,
            ),
            entry(
                "C:\\Users\\dabin\\development\\opencode-stack\\AIStudio2API\\aistudio2api.exe",
                "aistudio2api.exe",
                200,
                false,
            ),
            entry(
                "C:\\Users\\dabin\\development\\opencode-stack\\AIStudio2API",
                "AIStudio2API",
                100,
                true,
            ),
        ];

        let results = search(&entries, "aistudio2api", &home, RESULT_LIMIT);
        let names: Vec<&str> = results.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["AIStudio2API", "aistudio2api.exe", "2x2.png"]);

        // Searching the username or "users" must NOT spuriously match files under C:\Users\dabin.
        assert!(search(&entries, "dabin", &home, RESULT_LIMIT).is_empty());
        assert!(search(&entries, "users", &home, RESULT_LIMIT).is_empty());
    }

    #[test]
    fn relative_path_for_search_handles_multibyte_utf8_boundaries() {
        let home = Path::new("C:\\Users\\dabin");
        let multibyte_path = "D:\\Project\\caé\\notes.txt";
        assert!(!multibyte_path.is_char_boundary(home.to_string_lossy().len()));
        assert_eq!(
            relative_path_for_search(multibyte_path, home),
            multibyte_path
        );

        let entries = vec![entry(multibyte_path, "notes.txt", 100, false)];
        let hits = search(&entries, "project", home, RESULT_LIMIT);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, multibyte_path);

        let accent_home = Path::new("C:\\Users\\café");
        assert_eq!(
            relative_path_for_search("C:\\Users\\café\\Documents\\notes.txt", accent_home),
            "Documents\\notes.txt"
        );
        assert_eq!(
            relative_path_for_search("c:\\users\\café\\Documents\\notes.txt", accent_home),
            "Documents\\notes.txt"
        );
    }

    mod prop_tests {
        use super::*;
        use proptest::prelude::*;

        fn arb_unicode_piece() -> impl Strategy<Value = String> {
            prop_oneof![
                3 => "[a-zA-Z0-9._ -]{0,16}",
                2 => prop::collection::vec(
                    prop_oneof![
                        Just("a"),
                        Just("é"),
                        Just("e\u{0301}"),
                        Just("\u{0301}"),
                        Just("ü"),
                        Just("ñ"),
                        Just("ß"),
                        Just("日本語"),
                        Just("파일"),
                        Just("🚀"),
                        Just(" "),
                        Just("\\"),
                        Just("/"),
                        Just("."),
                        Just("-"),
                    ],
                    0..=8
                ).prop_map(|parts| parts.concat()),
                1 => any::<String>().prop_map(|s| s.chars().take(24).collect()),
            ]
        }

        fn arb_home() -> impl Strategy<Value = std::path::PathBuf> {
            prop_oneof![
                Just(std::path::PathBuf::from("C:\\Users\\dabin")),
                Just(std::path::PathBuf::from("C:\\Users\\dabin\\")),
                Just(std::path::PathBuf::from("C:\\Users\\café")),
                Just(std::path::PathBuf::from("C:\\Users\\太郎")),
                Just(std::path::PathBuf::from("C:\\Users\\🚀dev")),
            ]
        }

        fn arb_entry() -> impl Strategy<Value = Entry> {
            (
                prop_oneof![
                    Just("C:\\Users\\dabin\\Documents"),
                    Just("C:\\Users\\dabin\\development\\AIStudio2API"),
                    Just("C:\\Users\\dabin\\.hidden"),
                    Just("C:\\Users\\dabin\\AppData\\Local"),
                    Just("C:\\Program Files\\Tool"),
                    Just("C:\\Windows\\System32"),
                    Just("C:\\$Recycle.Bin\\S-1"),
                    Just("C:\\Users\\café\\Proj"),
                    Just("C:\\Users\\太郎\\仕事"),
                    Just("D:\\External\\🚀"),
                ],
                arb_unicode_piece(),
                any::<i64>(),
                any::<bool>(),
            )
                .prop_map(|(parent, raw_name, modified_ns, is_dir)| {
                    let name = if raw_name.is_empty() {
                        "file.txt".to_string()
                    } else {
                        raw_name
                    };
                    let path = format!("{parent}\\{name}");
                    Entry {
                        path,
                        name,
                        parent: parent.to_string(),
                        size: if is_dir { 0 } else { 42 },
                        modified_ns,
                        is_dir,
                    }
                })
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                failure_persistence: None,
                cases: 384,
                ..ProptestConfig::default()
            })]

            #[test]
            fn prop_search_unicode_bounds_and_match_invariant(
                home in arb_home(),
                entries in prop::collection::vec(arb_entry(), 0..=25),
                query in arb_unicode_piece(),
                limit in 0usize..=35,
            ) {
                let results = search(&entries, &query, &home, limit);
                prop_assert!(results.len() <= limit);

                let words = query_words(&query);
                let non_empty_words: Vec<String> = words
                    .iter()
                    .filter(|w| !w.is_empty())
                    .cloned()
                    .collect();
                if non_empty_words.is_empty() {
                    prop_assert!(
                        results.is_empty(),
                        "query `{:?}` has no non-empty folded words but matched {} entries",
                        query,
                        results.len()
                    );
                }

                let allow_path = query.trim().chars().count() >= 3;
                let mut prev_tier: Option<MatchTier> = None;
                for item in &results {
                    let name_hit = matches_words(&item.name, &non_empty_words);
                    let path_hit = allow_path
                        && matches_words(relative_path_for_search(&item.path, &home), &non_empty_words);
                    prop_assert!(
                        name_hit || path_hit,
                        "returned entry `{}` ({}) did not match query `{:?}`",
                        item.name,
                        item.path,
                        query
                    );
                    let tier = if name_hit {
                        tier_of(&item.name, &query)
                    } else {
                        MatchTier::PathContains
                    };
                    if let Some(prev) = prev_tier {
                        prop_assert!(prev <= tier, "tiers out of order: {:?} before {:?}", prev, tier);
                    }
                    prev_tier = Some(tier);
                }
            }

            #[test]
            fn prop_recent_filters_and_sorts_descending(
                home in arb_home(),
                entries in prop::collection::vec(arb_entry(), 0..=30),
                limit in 0usize..=35,
            ) {
                let results = recent(&entries, &home, limit);
                prop_assert!(results.len() <= limit);
                for item in &results {
                    prop_assert!(!item.is_dir, "recent must exclude directories");
                    prop_assert!(is_own_file(item, &home), "recent must only include own files");
                    prop_assert!(!is_hidden(Path::new(&item.path)));
                    prop_assert!(!is_program_area(Path::new(&item.path)));
                }
                for pair in results.windows(2) {
                    prop_assert!(
                        pair[0].modified_ns >= pair[1].modified_ns,
                        "recent not sorted descending: {} < {}",
                        pair[0].modified_ns,
                        pair[1].modified_ns
                    );
                }
            }
        }
    }
}
