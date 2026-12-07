//! The parsed catalog and the search over it.
//!
//! Mirrors upstream `Tinycast/Features/Emoji/Service/EmojiIndex.swift`.
//!
//! The search folds every entry once when the catalog loads, so a keystroke
//! folds only the query.

use std::collections::HashMap;

use tc_search::fuzzy::{self, Candidate, Query, Tier};

use crate::catalog::{EmojiCatalog, EmojiCategory, EmojiEntry};
use crate::stores::FrequentEmojiStore;

/// An entry's text folded once at load.
#[derive(Debug)]
struct FoldedEntry {
    name: Candidate,
    keywords: Candidate,
    keyword_list: Vec<Candidate>,
}

impl FoldedEntry {
    fn new(entry: &EmojiEntry) -> Self {
        let name = Candidate::new(&entry.name);
        let keywords = Candidate::new(&entry.keywords);
        let keyword_list: Vec<Candidate> = entry
            .keyword_list()
            .into_iter()
            .map(Candidate::new)
            .collect();
        Self {
            name,
            keywords,
            keyword_list,
        }
    }

    fn pair_mask(&self) -> u64 {
        let mut mask = word_pair_mask(self.name.text());
        for kw in &self.keyword_list {
            mask |= word_pair_mask(kw.text());
        }
        mask
    }
}

/// 64-bit ordered byte-pair presence mask within a single candidate string.
#[inline]
fn word_pair_mask(s: &str) -> u64 {
    let bytes = s.as_bytes();
    let mut mask = 0u64;
    for i in 0..bytes.len() {
        let b1 = bytes[i];
        let h1 = u32::from(b1).wrapping_mul(31);
        for &b2 in &bytes[i + 1..] {
            let h = (h1 ^ u32::from(b2).wrapping_mul(13)) & 63;
            mask |= 1u64 << h;
        }
    }
    mask
}

/// The parsed catalog: the sections in display order, and the search.
#[derive(Debug, Default)]
pub struct EmojiIndex {
    entries: Vec<EmojiEntry>,
    category_sections: Vec<(EmojiCategory, Vec<EmojiEntry>)>,
    by_glyph: HashMap<String, EmojiEntry>,
    folded_entries: Vec<FoldedEntry>,
    combined_masks: Vec<u64>,
    pair_masks: Vec<u64>,
}

impl EmojiIndex {
    /// Loads the catalog that ships with the crate.
    pub fn load() -> EmojiIndex {
        Self::load_raw(crate::data::RAW)
    }

    /// Loads a catalog from a table in upstream's format.
    pub fn load_raw(raw: &str) -> EmojiIndex {
        let entries = EmojiCatalog::parse(raw);
        let folded_entries: Vec<FoldedEntry> = entries.iter().map(FoldedEntry::new).collect();
        let combined_masks: Vec<u64> = folded_entries
            .iter()
            .map(|f| f.name.mask() | f.keywords.mask())
            .collect();
        let pair_masks: Vec<u64> = folded_entries.iter().map(FoldedEntry::pair_mask).collect();
        let mut grouped: Vec<(EmojiCategory, Vec<EmojiEntry>)> = Vec::new();
        for entry in &entries {
            match grouped
                .iter_mut()
                .find(|(category, _)| *category == entry.category)
            {
                Some((_, items)) => items.push(entry.clone()),
                None => grouped.push((entry.category, vec![entry.clone()])),
            }
        }
        // The sections are shown in the catalog's order, not in the order the
        // entries happen to arrive in.
        let mut category_sections: Vec<(EmojiCategory, Vec<EmojiEntry>)> = Vec::new();
        for category in EmojiCategory::ALL {
            if let Some(section) = grouped.iter().find(|(name, _)| *name == category) {
                category_sections.push(section.clone());
            }
        }
        let mut by_glyph: HashMap<String, EmojiEntry> = HashMap::with_capacity(entries.len());
        for entry in &entries {
            by_glyph
                .entry(entry.glyph.clone())
                .or_insert_with(|| entry.clone());
        }
        EmojiIndex {
            entries,
            category_sections,
            by_glyph,
            folded_entries,
            combined_masks,
            pair_masks,
        }
    }

    /// Every entry, in the catalog's order.
    pub fn entries(&self) -> &[EmojiEntry] {
        &self.entries
    }

    /// The sections, in display order.
    pub fn category_sections(&self) -> &[(EmojiCategory, Vec<EmojiEntry>)] {
        &self.category_sections
    }

    /// The entry a glyph names, if the catalog has it.
    pub fn entry(&self, glyph: &str) -> Option<&EmojiEntry> {
        self.by_glyph.get(glyph)
    }

    /// The ranked matches over the names and the keywords.
    ///
    /// An empty query matches nothing.
    pub fn search(
        &self,
        query: &str,
        frequent: &FrequentEmojiStore,
        limit: usize,
    ) -> Vec<&EmojiEntry> {
        if limit == 0 {
            return Vec::new();
        }
        let folded_q = fuzzy::normalized(query);
        let trimmed = folded_q.trim();
        let trimmed = if trimmed.len() > 2
            && trimmed.starts_with(':')
            && trimmed.ends_with(':')
            && trimmed[1..trimmed.len() - 1].chars().next().is_some()
        {
            &trimmed[1..trimmed.len() - 1]
        } else {
            trimmed
        };
        let words: Vec<&str> = trimmed.split_whitespace().collect();
        if words.is_empty() {
            return Vec::new();
        }
        let joined_buf: String;
        let joined_str: &str = if words.len() == 1 {
            words[0]
        } else {
            joined_buf = words.join(" ");
            &joined_buf
        };
        let query = Query::new(joined_str);
        let terms: &[&str] = if words.len() > 1 { &words } else { &[] };
        let query_nonspace_mask = query.nonspace_mask();
        let query_pair_mask = if terms.is_empty() {
            word_pair_mask(query.text())
        } else {
            0
        };

        let mut scored: Vec<(i64, usize, &EmojiEntry)> = Vec::new();
        for order in 0..self.entries.len() {
            if (self.combined_masks[order] & query_nonspace_mask) != query_nonspace_mask {
                continue;
            }
            if (self.pair_masks[order] & query_pair_mask) != query_pair_mask {
                continue;
            }
            let folded = &self.folded_entries[order];
            let Some(score) = text_score(&query, terms, folded) else {
                continue;
            };
            scored.push((score, order, &self.entries[order]));
        }

        if !scored.is_empty() && !frequent.records().is_empty() {
            let frequent_glyphs = frequent.top_borrowed(FREQUENCY_LIMIT);
            if !frequent_glyphs.is_empty() {
                for (score, _, entry) in &mut scored {
                    let glyph = entry.glyph.as_str();
                    if let Some(idx) = frequent_glyphs.iter().position(|&g| g == glyph) {
                        *score += (FREQUENCY_LIMIT - idx) as i64;
                    }
                }
            }
        }

        let cmp = |left: &(i64, usize, &EmojiEntry), right: &(i64, usize, &EmojiEntry)| {
            right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1))
        };
        if scored.len() > limit {
            scored.select_nth_unstable_by(limit - 1, cmp);
            scored.truncate(limit);
        }
        scored.sort_unstable_by(cmp);
        scored.into_iter().map(|(_, _, entry)| entry).collect()
    }
}

/// Just under half a tier, so an equal-quality name match always wins.
const KEYWORD_PENALTY: i64 = 500;
/// How many of the most-used characters weigh on the ranking.
const FREQUENCY_LIMIT: usize = 100;
/// A complete leading name word: above an exact keyword, below the exact name.
const LEADING_WORD_SCORE: i64 = 95_000;
/// Scattered query words rank below every literal phrase, name-only words first.
const NAME_WORDS_SCORE: i64 = 60_000;
/// The same, for a query that reached into the keywords as well.
const MIXED_WORDS_SCORE: i64 = 50_000;

/// The score of one entry for one query.
fn text_score(query: &Query, terms: &[&str], folded: &FoldedEntry) -> Option<i64> {
    let q_mask = query.mask();
    let name_has_mask = (folded.name.mask() & q_mask) == q_mask;
    let kw_has_mask =
        !folded.keyword_list.is_empty() && (folded.keywords.mask() & q_mask) == q_mask;
    if terms.is_empty() && !name_has_mask && !kw_has_mask {
        return None;
    }

    let mut name_only = true;
    for &term in terms {
        if contains_word_start(term, folded.name.text()) {
            continue;
        }
        if term.contains(',') || !contains_word_start(term, folded.keywords.text()) {
            return None;
        }
        name_only = false;
    }

    let name_match = if name_has_mask {
        fuzzy::match_query(query, &folded.name)
    } else {
        None
    };
    if let Some(matched) = &name_match {
        if matched.tier == Tier::Exact {
            return Some(fuzzy::raw_score(matched));
        }
    }
    let mut best = name_match.as_ref().map(fuzzy::raw_score);
    if let Some(matched) = &name_match {
        if matched.tier == Tier::Prefix {
            let name_text = folded.name.text();
            let next = if name_text.is_ascii() {
                name_text
                    .as_bytes()
                    .get(matched.query_length)
                    .map(|&b| b as char)
            } else {
                name_text.chars().nth(matched.query_length)
            };
            if let Some(next) = next {
                if !next.is_alphabetic() && !next.is_numeric() {
                    best = Some(LEADING_WORD_SCORE - matched.candidate_length as i64);
                }
            }
        }
    }
    if !terms.is_empty() {
        let ordered = match &name_match {
            Some(matched) if matched.tier == Tier::Subsequence => fuzzy::raw_score(matched),
            _ => 0,
        };
        let base = if name_only {
            NAME_WORDS_SCORE
        } else {
            MIXED_WORDS_SCORE
        };
        best = Some(best.unwrap_or(i64::MIN).max(base + ordered));
    }
    if !kw_has_mask {
        return best;
    }
    for keyword in &folded.keyword_list {
        if (keyword.mask() & q_mask) != q_mask {
            continue;
        }
        let Some(matched) = fuzzy::match_query(query, keyword) else {
            continue;
        };
        let score = fuzzy::raw_score(&matched);
        best = Some(
            best.unwrap_or(i64::MIN)
                .max(score.min(LEADING_WORD_SCORE) - KEYWORD_PENALTY),
        );
        if matched.tier == Tier::Exact {
            break;
        }
    }
    best
}

/// Whether the term begins a word inside the candidate.
fn contains_word_start(term: &str, candidate: &str) -> bool {
    let mut start = 0usize;
    while let Some(found) = candidate[start..].find(term) {
        let at = start + found;
        if at == 0 {
            return true;
        }
        let previous = candidate[..at].chars().next_back().unwrap_or(' ');
        if !previous.is_alphabetic() && !previous.is_numeric() {
            return true;
        }
        start = at + 1;
        if start > candidate.len() {
            break;
        }
    }
    false
}
