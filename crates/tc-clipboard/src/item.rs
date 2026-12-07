//! The clipboard entry record and the rules that classify one.
//!
//! Upstream oracle: `Features/Clipboard/Model/ClipboardStore.swift` (the
//! `ClipboardItem` struct) and `Features/Clipboard/Model/ClipboardFilter.swift`
//! (the `ClipboardItem.TextForm` extension).

use crate::color::ColorValue;
use crate::file_kind::ClipboardFileKind;

/// The identifier of a stored entry, in the canonical UUID form upstream uses.
///
/// Upstream stores `UUID.uuidString` in the database's `id` column and parses
/// it back with `UUID(uuidString:)`, which is strict about the 8-4-4-4-12
/// shape and tolerant about case.
pub type EntryId = String;

/// Milliseconds since the Unix epoch.
///
/// Upstream stores `Date` values as `timeIntervalSince1970` seconds; this port
/// keeps the same ordering semantics in milliseconds so sub-second timestamps
/// (the Raycast import's fractional `createdAt`) survive a round trip.
pub type Timestamp = i64;

/// What kind of thing an entry holds.
///
/// Upstream `ClipboardItem.Kind` has exactly three cases: `text`, `image` and
/// `file`. A colour is *not* a kind upstream: a colour is a text entry whose
/// contents happen to parse as one, and it is found through
/// [`ClipboardItem::text_form`] rather than through the kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemKind {
    /// Copied text. A colour, a link and an address are all text entries.
    Text,
    /// A captured image, held as a blob under the store's images directory.
    Image,
    /// A referenced file, whose absolute path is held in `text`.
    File,
}

impl ItemKind {
    /// The spelling upstream writes into the database's `kind` column.
    pub fn as_str(self) -> &'static str {
        match self {
            ItemKind::Text => "text",
            ItemKind::Image => "image",
            ItemKind::File => "file",
        }
    }

    /// Read the stored spelling back, rejecting anything upstream's
    /// `ClipboardItem.Kind(rawValue:)` would reject.
    pub fn parse(value: &str) -> Option<ItemKind> {
        match value {
            "text" => Some(ItemKind::Text),
            "image" => Some(ItemKind::Image),
            "file" => Some(ItemKind::File),
            _ => None,
        }
    }
}

/// What a text entry holds.
///
/// Upstream `ClipboardItem.TextForm`: `Kind` says how an entry is stored,
/// this says what it is. Derived and never persisted, so reclassifying is a
/// code change rather than a migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextForm {
    /// Prose, or anything that is not one of the narrower forms.
    Plain,
    /// A colour literal, in any notation the parser accepts.
    Color,
    /// A URL or a bare domain.
    Link,
    /// An email address.
    Email,
}

/// One entry in the clipboard history.
///
/// Mirrors upstream `ClipboardItem`: the id, the kind, the text (or, for a
/// `.file` entry, the absolute path), the image blob path, the creation time,
/// the bundle ID of the app that was frontmost when the copy was captured, and
/// the pin stamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardItem {
    /// The entry's stable identifier.
    pub id: EntryId,
    /// How the entry is stored.
    pub kind: ItemKind,
    /// The copied text, or for a `File` entry the absolute path.
    pub text: Option<String>,
    /// Absolute path on disk; only files under the store's images directory
    /// are ours to delete.
    pub image_path: Option<String>,
    /// When the copy was captured.
    pub created_at: Timestamp,
    /// Bundle ID of the app frontmost when the copy was captured.
    pub source_bundle_id: Option<String>,
    /// When the entry was pinned. Pins lead the list and are exempt from pruning.
    pub pinned_at: Option<Timestamp>,
}

impl ClipboardItem {
    /// A new text entry, stamped now.
    pub fn text(text: impl Into<String>, source_bundle_id: Option<String>) -> ClipboardItem {
        ClipboardItem {
            id: crate::store::new_entry_id(),
            kind: ItemKind::Text,
            text: Some(text.into()),
            image_path: None,
            created_at: crate::store::now_millis(),
            source_bundle_id,
            pinned_at: None,
        }
    }

    /// A new image entry pointing at a blob under the store's images directory.
    pub fn image(image_path: impl Into<String>, source_bundle_id: Option<String>) -> ClipboardItem {
        ClipboardItem {
            id: crate::store::new_entry_id(),
            kind: ItemKind::Image,
            text: None,
            image_path: Some(image_path.into()),
            created_at: crate::store::now_millis(),
            source_bundle_id,
            pinned_at: None,
        }
    }

    /// A new file entry, referenced where it lies: `image_path` stays `None`,
    /// keeping an unowned file from ever being deleted.
    pub fn file(file_path: impl Into<String>, source_bundle_id: Option<String>) -> ClipboardItem {
        ClipboardItem {
            id: crate::store::new_entry_id(),
            kind: ItemKind::File,
            text: Some(file_path.into()),
            image_path: None,
            created_at: crate::store::now_millis(),
            source_bundle_id,
            pinned_at: None,
        }
    }

    /// Whether the entry is pinned. A pin is a deliberate keep, so it outlives
    /// the bulk clear and the retention cut.
    pub fn is_pinned(&self) -> bool {
        self.pinned_at.is_some()
    }

    /// The referenced path, so no call site re-derives a file entry's meaning
    /// from `text`.
    pub fn file_path(&self) -> Option<&str> {
        match self.kind {
            ItemKind::File => self.text.as_deref(),
            _ => None,
        }
    }

    /// What "Paste as Plain Text" writes: the text, or a file's path in place
    /// of the file. An image has no plain text.
    pub fn plain_text(&self) -> Option<&str> {
        match self.kind {
            ItemKind::Image => None,
            _ => self.text.as_deref(),
        }
    }

    /// Whether "Copy Text" applies: a captured image, or an image file copied
    /// in the file manager. Never text, never a PDF.
    pub fn offers_text_extraction(&self) -> bool {
        match self.kind {
            ItemKind::Image => self.image_path.is_some(),
            ItemKind::File => self
                .file_path()
                .map(|path| ClipboardFileKind::of(path, false) == ClipboardFileKind::Image)
                .unwrap_or(false),
            ItemKind::Text => false,
        }
    }

    /// The colour the entry holds, when it holds one.
    ///
    /// Upstream `ClipboardItem.colorValue`: only a text entry can be a colour,
    /// and the text must parse as one.
    pub fn color_value(&self) -> Option<ColorValue> {
        if self.kind != ItemKind::Text {
            return None;
        }
        ColorValue::parse(self.text.as_deref()?)
    }

    /// What the entry is, when it is text at all.
    ///
    /// Upstream `ClipboardItem.textForm`: derived, never persisted.
    pub fn text_form(&self) -> Option<TextForm> {
        if self.kind != ItemKind::Text {
            return None;
        }
        Some(classify(self.text.as_deref()?))
    }

    /// Case-insensitive substring match: how the store filters without FTS.
    ///
    /// Upstream `ClipboardItem.matches(_:)` uses
    /// `localizedCaseInsensitiveContains`, so the match folds case but not
    /// accents.
    pub fn matches(&self, query: &str) -> bool {
        match self.text.as_deref() {
            Some(text) => contains_case_insensitive(text, query),
            None => false,
        }
    }

    /// Copy with the two fields the store rewrites; the pin is always stated
    /// outright. Upstream `ClipboardItem.with(createdAt:pinnedAt:)`.
    pub fn with(
        &self,
        created_at: Option<Timestamp>,
        pinned_at: Option<Timestamp>,
    ) -> ClipboardItem {
        ClipboardItem {
            created_at: created_at.unwrap_or(self.created_at),
            pinned_at,
            ..self.clone()
        }
    }
}

/// Case-insensitive substring match, folding case but not accents.
///
/// This is the Rust counterpart of Swift's
/// `String.localizedCaseInsensitiveContains`, which upstream uses both for the
/// in-memory filter and as the expectation the FTS search is compared against.
pub fn contains_case_insensitive(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    QueryMatcher::new(needle).matches_text(haystack)
}

/// Pre-lowercased text representation for resident clipboard entries.
///
/// Avoids allocating a separate lowercased `String` when the stored text is
/// already lowercase (the common case for URLs, paths, and identifiers).
#[derive(Debug, Clone)]
pub(crate) enum LoweredText {
    None,
    SameAsItem,
    Owned(String),
}

impl LoweredText {
    pub(crate) fn from_option(text: Option<&str>) -> Self {
        let Some(text) = text else {
            return Self::None;
        };
        if is_already_lowercased(text) {
            Self::SameAsItem
        } else {
            Self::Owned(text.to_lowercase())
        }
    }

    #[inline]
    pub(crate) fn as_str<'a>(&'a self, raw: Option<&'a str>) -> Option<&'a str> {
        match self {
            Self::None => None,
            Self::SameAsItem => raw,
            Self::Owned(lower) => Some(lower.as_str()),
        }
    }
}

#[inline]
fn is_already_lowercased(text: &str) -> bool {
    if text
        .bytes()
        .all(|b| b.is_ascii() && !b.is_ascii_uppercase())
    {
        return true;
    }
    if text.is_ascii() {
        return false;
    }
    !text.contains('\u{03A3}')
        && text
            .chars()
            .all(|ch| ch.to_lowercase().eq(std::iter::once(ch)))
}

/// Pre-processed case-insensitive query matcher that avoids repeated allocations
/// when scanning many entries against the same query.
pub(crate) enum QueryMatcher {
    Empty,
    Ascii {
        lower: String,
        first_lower: u8,
        first_is_alpha: bool,
        last_lower: u8,
        last_is_alpha: bool,
        has_i: bool,
        has_k: bool,
    },
    Unicode {
        lower: String,
    },
}

impl QueryMatcher {
    pub(crate) fn new(needle: &str) -> Self {
        if needle.is_empty() {
            return Self::Empty;
        }
        if needle.is_ascii() {
            let lower = needle.to_ascii_lowercase();
            let bytes = lower.as_bytes();
            let first_lower = bytes[0];
            let first_is_alpha = first_lower.is_ascii_lowercase();
            let last_lower = bytes[bytes.len() - 1];
            let last_is_alpha = last_lower.is_ascii_lowercase();
            let has_i = bytes.contains(&b'i');
            let has_k = bytes.contains(&b'k');
            Self::Ascii {
                lower,
                first_lower,
                first_is_alpha,
                last_lower,
                last_is_alpha,
                has_i,
                has_k,
            }
        } else {
            Self::Unicode {
                lower: needle.to_lowercase(),
            }
        }
    }

    #[inline]
    pub(crate) fn lower_str(&self) -> &str {
        match self {
            Self::Empty => "",
            Self::Ascii { lower, .. } | Self::Unicode { lower } => lower.as_str(),
        }
    }

    #[inline]
    pub(crate) fn matches_text(&self, haystack: &str) -> bool {
        match self {
            Self::Empty => true,
            Self::Ascii {
                lower,
                first_lower,
                first_is_alpha,
                last_lower,
                last_is_alpha,
                has_i,
                has_k,
            } => {
                let h = haystack.as_bytes();
                let n = lower.as_bytes();
                let n_len = n.len();
                if h.len() >= n_len {
                    let end = h.len() - n_len;
                    let first = *first_lower;
                    if n_len == 1 {
                        if *first_is_alpha {
                            if h.iter().any(|&b| (b | 0x20) == first) {
                                return true;
                            }
                        } else if h.contains(&first) {
                            return true;
                        }
                    } else {
                        let last = *last_lower;
                        let last_off = n_len - 1;
                        let mid = &n[1..last_off];
                        let last_mask = if *last_is_alpha { 0x20 } else { 0x00 };
                        let mut i = 0;
                        if *first_is_alpha {
                            while i <= end {
                                if (h[i] | 0x20) == first
                                    && (h[i + last_off] | last_mask) == last
                                    && ascii_eq_lower(&h[i + 1..i + last_off], mid)
                                {
                                    return true;
                                }
                                i += 1;
                            }
                        } else {
                            while i <= end {
                                if h[i] == first
                                    && (h[i + last_off] | last_mask) == last
                                    && ascii_eq_lower(&h[i + 1..i + last_off], mid)
                                {
                                    return true;
                                }
                                i += 1;
                            }
                        }
                    }
                }
                // Only two non-ASCII Unicode scalar values lowercase to ASCII
                // characters: U+0130 ('İ' -> "i\u{0307}") and U+212A ('K' -> "k").
                if !haystack.is_ascii()
                    && ((*has_i && haystack.contains('\u{0130}'))
                        || (*has_k && haystack.contains('\u{212A}')))
                {
                    return haystack.to_lowercase().contains(lower.as_str());
                }
                false
            }
            Self::Unicode { lower } => haystack.to_lowercase().contains(lower.as_str()),
        }
    }
}

#[inline]
fn ascii_eq_lower(haystack_slice: &[u8], needle_lower: &[u8]) -> bool {
    haystack_slice
        .iter()
        .zip(needle_lower.iter())
        .all(|(&h, &n)| h.to_ascii_lowercase() == n)
}

/// A link or an address is one short token, so anything longer is prose by
/// definition. Upstream `ClipboardItem.detectionLimit`.
const DETECTION_LIMIT: usize = 2048;

/// A scheme-less link needs a TLD people actually copy, or every `report.pdf`
/// reads as one. Upstream `ClipboardItem.commonTopLevelDomains`.
const COMMON_TOP_LEVEL_DOMAINS: &[&str] = &[
    "com", "org", "net", "edu", "gov", "io", "co", "ai", "app", "dev", "me", "info", "biz", "xyz",
    "tv", "ly", "gg", "to", "uk", "us", "eu", "de", "fr", "es", "it", "nl", "se", "no", "fi", "dk",
    "ch", "at", "be", "ie", "cz", "ru", "ua", "tr", "cn", "jp", "kr", "hk", "sg", "au", "nz", "ca",
    "mx", "br", "ar", "za",
];

/// Classify a piece of text into the form it holds.
///
/// Upstream `ClipboardItem.classify(_:)`: a colour is its own form and beats
/// the prose branch even when written with spaces; a link or an address is one
/// short token.
pub fn classify(text: &str) -> TextForm {
    // The byte count is O(1); a grapheme walk across a multi-MB copy is not.
    if text.len() > DETECTION_LIMIT {
        return TextForm::Plain;
    }
    let token = text.trim();
    if token.is_empty() {
        return TextForm::Plain;
    }
    // Before the whitespace reject: `rgb(255, 87, 51)` is one value written
    // with spaces.
    if ColorValue::parse(token).is_some() {
        return TextForm::Color;
    }
    if token.chars().any(char::is_whitespace) {
        return TextForm::Plain;
    }
    if let Some(form) = scheme_form(token) {
        return form;
    }
    if is_address(token) {
        return TextForm::Email;
    }
    if is_bare_domain(token) {
        TextForm::Link
    } else {
        TextForm::Plain
    }
}

/// `mailto:` is an address; any other `scheme://` is a link, so `vscode://`
/// needs no allowlist. Upstream `ClipboardItem.schemeForm(of:)`.
fn scheme_form(token: &str) -> Option<TextForm> {
    if token
        .as_bytes()
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"mailto:"))
    {
        return Some(TextForm::Email);
    }
    let separator = token.find("://")?;
    let scheme = &token[..separator];
    if scheme.is_empty() {
        return None;
    }
    let valid = scheme
        .chars()
        .all(|c| c.is_ascii() && (c.is_ascii_alphabetic() || c == '+' || c == '-' || c == '.'));
    if !valid {
        return None;
    }
    Some(TextForm::Link)
}

/// `local@domain.tld`: one `@`, a non-empty local part, and a host-shaped
/// domain. Upstream `ClipboardItem.isAddress(_:)`.
fn is_address(token: &str) -> bool {
    let mut parts = token.split('@');
    match parts.next() {
        Some(local) if !local.is_empty() => {}
        _ => return false,
    }
    let domain = match parts.next() {
        Some(domain) => domain,
        None => return false,
    };
    if parts.next().is_some() {
        return false;
    }
    top_level_label(domain).is_some()
}

/// A heuristic, and deliberately so: its worst case files a row under the
/// wrong type. Upstream `ClipboardItem.isBareDomain(_:)`.
fn is_bare_domain(token: &str) -> bool {
    let host: &str = token.split(|c| "/?#:".contains(c)).next().unwrap_or("");
    if host
        .as_bytes()
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"www."))
    {
        return true;
    }
    // Hosts are canonically lower case, which is what keeps `Safari.app` out
    // of the links.
    if host.chars().any(char::is_uppercase) {
        return false;
    }
    match top_level_label(host) {
        Some(label) => COMMON_TOP_LEVEL_DOMAINS.contains(&label),
        None => false,
    }
}

/// `None` unless every label is one, which rejects `@apple.com` before it
/// reads as a domain. Upstream `ClipboardItem.topLevelLabel(of:)`.
fn top_level_label(host: &str) -> Option<&str> {
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return None;
    }
    if !labels.iter().all(|label| is_host_label(label)) {
        return None;
    }
    let tld = labels[labels.len() - 1];
    if tld.len() < 2 || !tld.chars().all(|c| c.is_ascii() && c.is_ascii_alphabetic()) {
        return None;
    }
    Some(tld)
}

/// Upstream `ClipboardItem.isHostLabel(_:)`.
fn is_host_label(label: &str) -> bool {
    !label.is_empty()
        && label
            .chars()
            .all(|c| c.is_ascii() && (c.is_ascii_alphanumeric() || c == '-'))
}
