//! The template engine: the placeholders a snippet's text may contain.
//!
//! Mirrors upstream `Features/Snippets/Model/SnippetTemplateEngine.swift`.
//!
//! A template is plain text with `{…}` placeholders in it. A placeholder
//! either names a built-in value (`{clipboard}`, `{selection}`, `{date}`,
//! `{time}`, `{datetime}`, `{day}`, `{uuid}`, `{cursor}`), asks the user for
//! a value (`{argument name="…"}`), or pulls in another snippet
//! (`{snippet:Name}`). A placeholder that is malformed, or that names
//! something unknown, stays in the text as it was written.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;

use jiff::civil::{Date as CivilDate, DateTime as CivilDateTime};
use jiff::tz::Offset as TzOffset;
use jiff::{SignedDuration, Timestamp};
use unicode_segmentation::UnicodeSegmentation;

use crate::locale::{for_identifier, LocaleData};
use crate::snippet::StoredSnippet;

/// How deep a `{snippet:…}` reference may nest before it stops expanding.
///
/// Mirrors upstream's `maximumReferenceDepth`.
pub const MAXIMUM_REFERENCE_DEPTH: usize = 5;

/// Everything a template needs to know about the world it is expanded in.
///
/// Mirrors upstream's `SnippetTemplateEngine.ExpansionContext`.
pub struct ExpansionContext {
    /// The clipboard history, most recent first: `{clipboard}` is offset 0.
    pub clipboard_history: Vec<String>,
    /// The text the user has selected.
    pub selection: String,
    /// The moment the expansion happens.
    pub now: Timestamp,
    /// The locale the date and time tokens format in.
    pub locale: String,
    /// The time zone the date and time tokens format in.
    pub time_zone: TzOffset,
    /// Where `{uuid}` gets its value; injected so it is reproducible in tests.
    uuid_factory: Box<dyn Fn() -> String + Send + Sync>,
}

impl std::fmt::Debug for ExpansionContext {
    /// Shows the context without the closure it holds.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExpansionContext")
            .field("clipboard_history", &self.clipboard_history)
            .field("selection", &self.selection)
            .field("now", &self.now)
            .field("locale", &self.locale)
            .field("time_zone", &self.time_zone)
            .finish()
    }
}

impl ExpansionContext {
    /// A context with an injected clock, locale, time zone and clipboard.
    ///
    /// Mirrors upstream's `ExpansionContext.init(clipboardHistory:selection:now:calendar:locale:timeZone:makeUUID:)`.
    pub fn new(
        clipboard_history: Vec<String>,
        selection: impl Into<String>,
        now: Timestamp,
        locale: impl Into<String>,
        time_zone: TzOffset,
    ) -> Self {
        Self {
            clipboard_history,
            selection: selection.into(),
            now,
            locale: locale.into(),
            time_zone,
            uuid_factory: Box::new(default_uuid),
        }
    }

    /// A context that only knows the current clipboard.
    ///
    /// Mirrors upstream's convenience initializer.
    pub fn with_clipboard(
        clipboard: impl Into<String>,
        selection: impl Into<String>,
        now: Timestamp,
        locale: impl Into<String>,
        time_zone: TzOffset,
    ) -> Self {
        Self::new(vec![clipboard.into()], selection, now, locale, time_zone)
    }

    /// Replace where `{uuid}` gets its value.
    ///
    /// Mirrors upstream's injected `makeUUID`.
    pub fn with_uuid_factory<F>(mut self, factory: F) -> Self
    where
        F: Fn() -> String + Send + Sync + 'static,
    {
        self.uuid_factory = Box::new(factory);
        self
    }
}

/// An `{argument}` still waiting for a value, with the options it offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingArgument {
    /// The argument's name.
    pub name: String,
    /// The choices the argument offers, if it declared any.
    pub options: Vec<String>,
}

/// An `{argument}` a form has to ask for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredArgument {
    /// The argument's name.
    pub name: String,
    /// The choices the argument offers, if it declared any.
    pub options: Vec<String>,
    /// Whether the argument still resolves when it is left empty.
    pub is_optional: bool,
}

/// The result of expanding a template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpansionResult {
    /// The expanded text.
    pub text: String,
    /// Where the cursor goes, counted back from the end of the text.
    pub cursor_offset_from_end: Option<usize>,
    /// The arguments that still need a value.
    pub missing_arguments: Vec<MissingArgument>,
    /// Whether the template reads the user's selection, nested snippets included.
    pub reads_selection: bool,
}

/// How a value that is substituted into a template is formatted.
///
/// Mirrors upstream's `SnippetTemplateEngine.ValueEncoding`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ValueEncoding {
    /// The value is inserted as it is.
    #[default]
    None,
    /// The value is percent-encoded, for a value that goes into a URL.
    PercentEncoding,
}

/// Expands snippet templates.
///
/// Mirrors upstream's `SnippetTemplateEngine`.
pub struct SnippetTemplateEngine;

impl SnippetTemplateEngine {
    /// Expand a stored snippet's template.
    ///
    /// Mirrors upstream's `expand(_:snippets:context:userArguments:)`.
    pub fn expand(
        record: &StoredSnippet,
        snippets: &[StoredSnippet],
        context: &ExpansionContext,
        user_arguments: &BTreeMap<String, String>,
    ) -> ExpansionResult {
        let mut sorted: Vec<(String, &StoredSnippet)> = Vec::new();
        let mut visited_ids: Vec<String> = Vec::new();
        if record.snippet.text.contains('{') && snippets.iter().any(|s| s.snippet.is_enabled) {
            sorted.reserve(snippets.len());
            let mut rec_id: Option<String> = None;
            for snippet in snippets {
                let id = snippet.id();
                if rec_id.is_none() && snippet.file_url == record.file_url {
                    rec_id = Some(id.clone());
                }
                sorted.push((id, snippet));
            }
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            visited_ids.push(rec_id.unwrap_or_else(|| record.id()));
        }

        let expansion = expand_text(
            &record.snippet.text,
            &sorted,
            context,
            user_arguments,
            ValueEncoding::None,
            0,
            &mut visited_ids,
        );
        result_of(expansion)
    }

    /// Expand a template that is not a snippet.
    ///
    /// Mirrors upstream's `expand(text:context:userArguments:encoding:)`: a
    /// `{snippet:…}` reference has nothing to resolve against and stays as text.
    pub fn expand_text(
        text: &str,
        context: &ExpansionContext,
        user_arguments: &BTreeMap<String, String>,
        encoding: ValueEncoding,
    ) -> ExpansionResult {
        let mut visited_ids = Vec::new();
        let expansion = expand_text(
            text,
            &[],
            context,
            user_arguments,
            encoding,
            0,
            &mut visited_ids,
        );
        result_of(expansion)
    }

    /// The `{argument}`s a template declares, in the order they are written.
    ///
    /// Mirrors upstream's `declaredArguments(in:)`.
    pub fn declared_arguments(text: &str) -> Vec<DeclaredArgument> {
        let mut tokens: Vec<ArgumentToken<'_>> = Vec::new();
        for_each_segment(text, |segment| {
            if let Segment::Argument { token, .. } = segment {
                tokens.push(token);
            }
        });

        // Expansion falls back per occurrence, so one without a `default=` leaves the field owed.
        let owed: HashSet<String> = tokens
            .iter()
            .filter(|token| token.default_value.is_none())
            .map(|token| token.name.to_string())
            .collect();

        let mut seen: HashSet<String> = HashSet::new();
        tokens
            .into_iter()
            .filter(|token| seen.insert(token.name.to_string()))
            .map(|token| DeclaredArgument {
                is_optional: !owed.contains(token.name.as_ref()),
                name: token.name.into_owned(),
                options: token.options,
            })
            .collect()
    }
}

/// The work-in-progress of an expansion.
struct Expansion {
    text: String,
    cursor_byte_offset: Option<usize>,
    missing_arguments: Vec<MissingArgument>,
    reads_selection: bool,
}

impl Expansion {
    /// Append literal text.
    #[inline]
    fn append(&mut self, value: &str) {
        self.text.push_str(value);
    }

    /// Append another expansion, carrying its cursor and its missing arguments.
    fn append_nested(&mut self, nested: Expansion) {
        let insertion_offset = self.text.len();
        if self.cursor_byte_offset.is_none() {
            if let Some(nested_cursor) = nested.cursor_byte_offset {
                self.cursor_byte_offset = Some(insertion_offset + nested_cursor);
            }
        }
        self.text.push_str(&nested.text);
        self.reads_selection = self.reads_selection || nested.reads_selection;
        for argument in nested.missing_arguments {
            self.add_missing_argument(argument);
        }
    }

    /// Remember where the cursor goes, if it is not already known.
    fn mark_cursor(&mut self) {
        if self.cursor_byte_offset.is_none() {
            self.cursor_byte_offset = Some(self.text.len());
        }
    }

    /// Remember an argument that still needs a value.
    fn add_missing_argument(&mut self, argument: MissingArgument) {
        if !self
            .missing_arguments
            .iter()
            .any(|existing| existing.name == argument.name)
        {
            self.missing_arguments.push(argument);
        }
    }
}

/// Turn an expansion into the result a caller sees.
fn result_of(expansion: Expansion) -> ExpansionResult {
    let cursor_offset_from_end = expansion.cursor_byte_offset.map(|byte_offset| {
        if byte_offset == expansion.text.len() {
            0
        } else {
            let total = grapheme_count(&expansion.text);
            let before = grapheme_count(&expansion.text[..byte_offset]);
            total.saturating_sub(before)
        }
    });
    ExpansionResult {
        cursor_offset_from_end,
        text: expansion.text,
        missing_arguments: expansion.missing_arguments,
        reads_selection: expansion.reads_selection,
    }
}

/// Compact stack-backed modifier list (up to 4 inline modifiers with zero heap allocation).
struct ModifierList {
    inline: [Modifier; 4],
    extra: Vec<Modifier>,
    len: usize,
}

impl ModifierList {
    #[inline]
    fn new() -> Self {
        Self {
            inline: [Modifier::Raw; 4],
            extra: Vec::new(),
            len: 0,
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    fn push(&mut self, m: Modifier) {
        if self.len < 4 {
            self.inline[self.len] = m;
            self.len += 1;
        } else {
            if self.extra.is_empty() {
                self.extra.extend_from_slice(&self.inline);
            }
            self.extra.push(m);
            self.len += 1;
        }
    }

    #[inline]
    fn as_slice(&self) -> &[Modifier] {
        if self.len <= 4 {
            &self.inline[..self.len]
        } else {
            &self.extra
        }
    }
}

/// Compact stack-backed offset list (up to 4 inline offsets with zero heap allocation).
struct OffsetList {
    inline: [Offset; 4],
    extra: Vec<Offset>,
    len: usize,
}

impl OffsetList {
    #[inline]
    fn new() -> Self {
        Self {
            inline: [
                Offset {
                    component: OffsetComponent::Day,
                    value: 0,
                },
                Offset {
                    component: OffsetComponent::Day,
                    value: 0,
                },
                Offset {
                    component: OffsetComponent::Day,
                    value: 0,
                },
                Offset {
                    component: OffsetComponent::Day,
                    value: 0,
                },
            ],
            extra: Vec::new(),
            len: 0,
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    fn push(&mut self, o: Offset) {
        if self.len < 4 {
            self.inline[self.len] = o;
            self.len += 1;
        } else {
            if self.extra.is_empty() {
                self.extra.extend_from_slice(&self.inline);
            }
            self.extra.push(o);
            self.len += 1;
        }
    }

    #[inline]
    fn as_slice(&self) -> &[Offset] {
        if self.len <= 4 {
            &self.inline[..self.len]
        } else {
            &self.extra
        }
    }
}

/// One piece of a template.
enum Segment<'a> {
    Literal(&'a str),
    Clipboard {
        offset: usize,
        modifiers: ModifierList,
    },
    Selection {
        modifiers: ModifierList,
    },
    DateTime {
        token: DateTimeToken<'a>,
        modifiers: ModifierList,
    },
    Uuid {
        modifiers: ModifierList,
    },
    Argument {
        token: ArgumentToken<'a>,
        source: &'a str,
        modifiers: ModifierList,
    },
    Cursor,
    SnippetReference {
        key: Cow<'a, str>,
        source: &'a str,
    },
}

/// A date or time token and the offsets it asks for.
struct DateTimeToken<'a> {
    kind: DateTimeKind,
    offsets: OffsetList,
    format: Option<Cow<'a, str>>,
    locale_identifier: Option<Cow<'a, str>>,
}

/// Which date or time a token renders.
#[derive(Clone, Copy)]
enum DateTimeKind {
    Date,
    Time,
    DateTime,
    Weekday,
}

/// A signed calendar offset.
#[derive(Clone, Copy)]
struct Offset {
    component: OffsetComponent,
    value: i64,
}

/// The calendar component an offset moves.
#[derive(Clone, Copy)]
enum OffsetComponent {
    Minute,
    Hour,
    Day,
    Month,
    Year,
}

/// An `{argument}` token.
struct ArgumentToken<'a> {
    name: Cow<'a, str>,
    options: Vec<String>,
    default_value: Option<Cow<'a, str>>,
}

/// Post-processing applied to a placeholder's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Modifier {
    Uppercase,
    Lowercase,
    Trim,
    PercentEncode,
    JsonStringify,
    Raw,
}

impl Modifier {
    /// The modifier a raw name names.
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "uppercase" => Some(Self::Uppercase),
            "lowercase" => Some(Self::Lowercase),
            "trim" => Some(Self::Trim),
            "percent-encode" => Some(Self::PercentEncode),
            "json-stringify" => Some(Self::JsonStringify),
            "raw" => Some(Self::Raw),
            _ => None,
        }
    }
}

/// Expand a template's text.
fn expand_text(
    text: &str,
    snippets: &[(String, &StoredSnippet)],
    context: &ExpansionContext,
    user_arguments: &BTreeMap<String, String>,
    encoding: ValueEncoding,
    depth: usize,
    visited_ids: &mut Vec<String>,
) -> Expansion {
    let mut expansion = Expansion {
        text: String::with_capacity(text.len() + 32),
        cursor_byte_offset: None,
        missing_arguments: Vec::new(),
        reads_selection: false,
    };

    for_each_segment(text, |segment| match segment {
        Segment::Literal(value) => expansion.append(value),
        Segment::Clipboard { offset, modifiers } => {
            let value = context
                .clipboard_history
                .get(offset)
                .map(String::as_str)
                .unwrap_or("");
            expansion.append(&apply_modifiers(modifiers.as_slice(), value, encoding));
        }
        Segment::Selection { modifiers } => {
            expansion.reads_selection = true;
            expansion.append(&apply_modifiers(
                modifiers.as_slice(),
                &context.selection,
                encoding,
            ));
        }
        Segment::DateTime { token, modifiers } => {
            if modifiers.is_empty() && encoding == ValueEncoding::None {
                format_token_into(&mut expansion.text, &token, context);
            } else {
                let mut formatted = String::with_capacity(32);
                format_token_into(&mut formatted, &token, context);
                expansion.append(&apply_modifiers(modifiers.as_slice(), &formatted, encoding));
            }
        }
        Segment::Uuid { modifiers } => {
            let uuid_val = (context.uuid_factory)();
            expansion.append(&apply_modifiers(modifiers.as_slice(), &uuid_val, encoding));
        }
        Segment::Argument {
            token,
            source,
            modifiers,
        } => {
            let resolved: Option<&str> = user_arguments
                .get(token.name.as_ref())
                .map(String::as_str)
                .or(token.default_value.as_deref());
            match resolved {
                Some(value) => {
                    expansion.append(&apply_modifiers(modifiers.as_slice(), value, encoding))
                }
                None => {
                    expansion.append(source);
                    expansion.add_missing_argument(MissingArgument {
                        name: token.name.into_owned(),
                        options: token.options,
                    });
                }
            }
        }
        Segment::Cursor => expansion.mark_cursor(),
        Segment::SnippetReference { key, source } => {
            let resolved = if depth < MAXIMUM_REFERENCE_DEPTH {
                resolve_reference(&key, snippets)
                    .filter(|(target_id, _)| !visited_ids.iter().any(|id| id == target_id))
            } else {
                None
            };
            match resolved {
                Some((target_id, target)) => {
                    visited_ids.push(target_id.to_string());
                    let nested = expand_text(
                        &target.snippet.text,
                        snippets,
                        context,
                        user_arguments,
                        encoding,
                        depth + 1,
                        visited_ids,
                    );
                    visited_ids.pop();
                    expansion.append_nested(nested);
                }
                None => expansion.append(source),
            }
        }
    });
    expansion
}

/// The snippet a `{snippet:…}` reference names.
///
/// Mirrors upstream's `resolveReference(_:snippets:)`: a disabled snippet is
/// not expandable, and a name is matched before a keyword.
fn resolve_reference<'a>(
    key: &str,
    snippets: &'a [(String, &'a StoredSnippet)],
) -> Option<(&'a str, &'a StoredSnippet)> {
    if key.is_ascii() {
        for (id, s) in snippets {
            if s.snippet.is_enabled && s.snippet.name.eq_ignore_ascii_case(key) {
                return Some((id.as_str(), *s));
            }
        }
        for (id, s) in snippets {
            if s.snippet.is_enabled
                && s.snippet
                    .keyword
                    .as_ref()
                    .is_some_and(|kw| kw.eq_ignore_ascii_case(key))
            {
                return Some((id.as_str(), *s));
            }
        }
        return None;
    }

    let normalized_key = key.to_lowercase();
    for (id, s) in snippets {
        if s.snippet.is_enabled && s.snippet.name.to_lowercase() == normalized_key {
            return Some((id.as_str(), *s));
        }
    }
    for (id, s) in snippets {
        if s.snippet.is_enabled
            && s.snippet
                .keyword
                .as_ref()
                .is_some_and(|kw| kw.to_lowercase() == normalized_key)
        {
            return Some((id.as_str(), *s));
        }
    }
    None
}

/// Apply a placeholder's modifiers to its value.
fn apply_modifiers<'a>(
    modifiers: &[Modifier],
    value: &'a str,
    encoding: ValueEncoding,
) -> Cow<'a, str> {
    let mut modified: Cow<'a, str> = Cow::Borrowed(value);
    for modifier in modifiers {
        modified = match modifier {
            Modifier::Uppercase => Cow::Owned(modified.to_uppercase()),
            Modifier::Lowercase => Cow::Owned(modified.to_lowercase()),
            Modifier::Trim => match modified {
                Cow::Borrowed(s) => Cow::Borrowed(s.trim()),
                Cow::Owned(s) => {
                    let trimmed = s.trim();
                    if trimmed.len() == s.len() {
                        Cow::Owned(s)
                    } else {
                        Cow::Owned(trimmed.to_string())
                    }
                }
            },
            Modifier::PercentEncode => Cow::Owned(percent_encoded(&modified)),
            Modifier::JsonStringify => Cow::Owned(json_escaped(&modified)),
            Modifier::Raw => modified,
        };
    }
    // Last, so `| uppercase` can't rewrite the `%xx`; skipped when the template spoke first.
    if encoding == ValueEncoding::PercentEncoding
        && !modifiers.contains(&Modifier::Raw)
        && !modifiers.contains(&Modifier::PercentEncode)
    {
        return Cow::Owned(percent_encoded(&modified));
    }
    modified
}

/// Percent-encode everything outside RFC 3986's unreserved set.
fn percent_encoded(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        let character = *byte as char;
        if character.is_ascii_alphanumeric() || "-._~".contains(character) {
            encoded.push(character);
        } else {
            encoded.push('%');
            encoded.push_str(&format!("{byte:02X}"));
        }
    }
    encoded
}

/// Escape a value for use inside a JSON string.
fn json_escaped(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            other if (other as u32) < 0x20 => {
                escaped.push_str(&format!("\\u{:04x}", other as u32));
            }
            other => escaped.push(other),
        }
    }
    escaped
}

/// Format a date or time token directly into `out`.
///
/// Mirrors upstream's `format(_:context:)`.
fn format_token_into(out: &mut String, token: &DateTimeToken<'_>, context: &ExpansionContext) {
    let locale = for_identifier(
        token
            .locale_identifier
            .as_deref()
            .unwrap_or(context.locale.as_str()),
    );
    let date = apply_offsets(
        context.time_zone.to_datetime(context.now),
        token.offsets.as_slice(),
    );

    let pattern = match token.format.as_deref() {
        Some(format) => format,
        None => match token.kind {
            DateTimeKind::Date => locale.medium_date,
            DateTimeKind::Time => locale.short_time,
            DateTimeKind::DateTime => locale.medium_datetime,
            DateTimeKind::Weekday => "EEEE",
        },
    };
    format_pattern_into(out, pattern, date, locale);
}

/// Move a date by the offsets a token asks for, in the order they are written.
fn apply_offsets(mut date: CivilDateTime, offsets: &[Offset]) -> CivilDateTime {
    for offset in offsets {
        date = match offset.component {
            OffsetComponent::Minute => offset
                .value
                .checked_mul(60)
                .map(SignedDuration::from_secs)
                .and_then(|d| date.checked_add(d).ok())
                .unwrap_or(date),
            OffsetComponent::Hour => offset
                .value
                .checked_mul(3_600)
                .map(SignedDuration::from_secs)
                .and_then(|d| date.checked_add(d).ok())
                .unwrap_or(date),
            OffsetComponent::Day => offset
                .value
                .checked_mul(86_400)
                .map(SignedDuration::from_secs)
                .and_then(|d| date.checked_add(d).ok())
                .unwrap_or(date),
            OffsetComponent::Month | OffsetComponent::Year => shift_months(date.date(), offset)
                .map(|day| day.to_datetime(date.time()))
                .unwrap_or(date),
        };
    }
    date
}

/// Move a date by whole months or years, clamping the day to the month.
fn shift_months(date: CivilDate, offset: &Offset) -> Option<CivilDate> {
    let (months, years) = match offset.component {
        OffsetComponent::Year => (0, offset.value),
        OffsetComponent::Month => (offset.value, 0),
        _ => return Some(date),
    };

    let base_months = i64::from(date.year()) * 12 + i64::from(date.month() - 1);
    let total_months = base_months.checked_add(months)?;
    let year = total_months.div_euclid(12).checked_add(years)?;
    let month = total_months.rem_euclid(12) as u32 + 1;
    if !(1..=9999).contains(&year) {
        return None;
    }
    let year = year as i32;
    let day = (date.day() as u32).min(days_in_month(year, month));
    CivilDate::new(year as i16, month as i8, day as i8).ok()
}

/// The number of days in a month.
fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Format a date with a date pattern directly into `formatted`.
///
/// The pattern is the subset of the Unicode date pattern language the port
/// supports: the year, month, day, weekday, hour, minute and second fields,
/// the AM/PM marker, and text in single quotes.
fn format_pattern_into(
    formatted: &mut String,
    pattern: &str,
    date: CivilDateTime,
    locale: &LocaleData,
) {
    let bytes = pattern.as_bytes();
    let mut index = 0usize;

    while index < bytes.len() {
        let b = bytes[index];
        if b == b'\'' {
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'\'' {
                    if bytes.get(index + 1) == Some(&b'\'') {
                        formatted.push('\'');
                        index += 2;
                        continue;
                    }
                    index += 1;
                    break;
                }
                let ch = pattern[index..].chars().next().unwrap_or('\0');
                formatted.push(ch);
                index += ch.len_utf8();
            }
            continue;
        }

        if !b.is_ascii_alphabetic() {
            let ch = pattern[index..].chars().next().unwrap_or('\0');
            formatted.push(ch);
            index += ch.len_utf8();
            continue;
        }

        let mut count = 1usize;
        while index + count < bytes.len() && bytes[index + count] == b {
            count += 1;
        }
        index += count;
        write_field(formatted, b as char, count, date, locale);
    }
}

/// Format one field of a date pattern directly into `out`.
fn write_field(
    out: &mut String,
    field: char,
    count: usize,
    date: CivilDateTime,
    locale: &LocaleData,
) {
    match field {
        'y' => match count {
            1 => {
                let _ = write!(out, "{}", date.year());
            }
            2 => {
                let _ = write!(out, "{:02}", i32::from(date.year()).rem_euclid(100));
            }
            _ => {
                let _ = write!(out, "{:04}", date.year());
            }
        },
        'M' => match count {
            1 => {
                let _ = write!(out, "{}", date.month());
            }
            2 => {
                let _ = write!(out, "{:02}", date.month());
            }
            3 => out.push_str(locale.months_abbreviated[(date.month() - 1) as usize]),
            _ => out.push_str(locale.months_full[(date.month() - 1) as usize]),
        },
        'd' => match count {
            1 => {
                let _ = write!(out, "{}", date.day());
            }
            _ => {
                let _ = write!(out, "{:02}", date.day());
            }
        },
        'E' => {
            let weekday = date.weekday().to_sunday_zero_offset() as usize;
            match count {
                1..=3 => out.push_str(locale.weekdays_abbreviated[weekday]),
                _ => out.push_str(locale.weekdays_full[weekday]),
            }
        }
        'H' => match count {
            1 => {
                let _ = write!(out, "{}", date.hour());
            }
            _ => {
                let _ = write!(out, "{:02}", date.hour());
            }
        },
        'h' => {
            let hour = date.hour() % 12;
            let hour = if hour == 0 { 12 } else { hour };
            match count {
                1 => {
                    let _ = write!(out, "{hour}");
                }
                _ => {
                    let _ = write!(out, "{hour:02}");
                }
            }
        }
        'm' => match count {
            1 => {
                let _ = write!(out, "{}", date.minute());
            }
            _ => {
                let _ = write!(out, "{:02}", date.minute());
            }
        },
        's' => match count {
            1 => {
                let _ = write!(out, "{}", date.second());
            }
            _ => {
                let _ = write!(out, "{:02}", date.second());
            }
        },
        'a' => {
            if date.hour() < 12 {
                out.push_str(locale.am);
            } else {
                out.push_str(locale.pm);
            }
        }
        _ => {
            for _ in 0..count {
                out.push(field);
            }
        }
    }
}

/// Stream a template's segments to `visit` without allocating a `Vec<Segment>`.
///
/// Mirrors upstream's `parseSegments(_:)`: a `{` without a `}` and everything
/// after it is literal text.
fn for_each_segment<'a>(source: &'a str, mut visit: impl FnMut(Segment<'a>)) {
    let mut position = 0usize;

    while position < source.len() {
        let Some(rel_open) = source[position..].find('{') else {
            break;
        };
        let opening = position + rel_open;
        if position < opening {
            visit(Segment::Literal(&source[position..opening]));
        }

        let Some(rel_close) = source[opening + 1..].find('}') else {
            visit(Segment::Literal(&source[opening..]));
            return;
        };
        let closing = opening + 1 + rel_close;
        let raw_token = &source[opening..=closing];
        let body = &source[opening + 1..closing];

        match segment_for(body, raw_token) {
            Some(segment) => {
                visit(segment);
                position = closing + 1;
            }
            None => {
                visit(Segment::Literal("{"));
                position = opening + 1;
            }
        }
    }

    if position < source.len() {
        visit(Segment::Literal(&source[position..]));
    }
}

/// The piece a token body names, if it names one at all.
fn segment_for<'a>(body: &'a str, source: &'a str) -> Option<Segment<'a>> {
    let (head, modifiers) = split_head_and_modifiers(body)?;

    // Structural tokens produce no text, so a modifier on one is malformed.
    if head == "cursor" {
        return if modifiers.is_empty() {
            Some(Segment::Cursor)
        } else {
            None
        };
    }
    if let Some(key) = head.strip_prefix("snippet:") {
        let key = key.trim_matches(|c: char| c.is_whitespace());
        if key.is_empty() || !modifiers.is_empty() {
            return None;
        }
        return Some(Segment::SnippetReference {
            key: Cow::Borrowed(key),
            source,
        });
    }

    let token = parse_token(head)?;
    let cmd = token.command;
    if cmd.eq_ignore_ascii_case("clipboard") {
        let offset = int_parameter(&token, "offset", 0)?;
        if offset < 0 || !token.has_only(&["offset"]) {
            return None;
        }
        Some(Segment::Clipboard {
            offset: offset as usize,
            modifiers,
        })
    } else if cmd.eq_ignore_ascii_case("selection") || cmd.eq_ignore_ascii_case("selectedtext") {
        // `selectedText` is Raycast's spelling, accepted on the way in but never written out.
        if !token.is_empty_params() {
            return None;
        }
        Some(Segment::Selection { modifiers })
    } else if cmd.eq_ignore_ascii_case("uuid") {
        if !token.is_empty_params() {
            return None;
        }
        Some(Segment::Uuid { modifiers })
    } else if cmd.eq_ignore_ascii_case("date")
        || cmd.eq_ignore_ascii_case("time")
        || cmd.eq_ignore_ascii_case("datetime")
        || cmd.eq_ignore_ascii_case("day")
    {
        let date_time = parse_date_time(&token)?;
        Some(Segment::DateTime {
            token: date_time,
            modifiers,
        })
    } else if cmd.eq_ignore_ascii_case("argument") || cmd.eq_ignore_ascii_case("query") {
        // `query` is Raycast's spelling of the same token.
        let argument = parse_argument(&token)?;
        Some(Segment::Argument {
            token: argument,
            source,
            modifiers,
        })
    } else if cmd.eq_ignore_ascii_case("snippet") {
        let name = token.find_param("name").map(|value| match value {
            Cow::Borrowed(s) => Cow::Borrowed(s.trim_matches(|c: char| c.is_whitespace())),
            Cow::Owned(s) => Cow::Owned(s.trim_matches(|c: char| c.is_whitespace()).to_string()),
        })?;
        if name.is_empty() || !token.has_only(&["name"]) || !modifiers.is_empty() {
            return None;
        }
        Some(Segment::SnippetReference { key: name, source })
    } else {
        None
    }
}

/// A token's command and its parameters (stored inline on the stack; valid tokens have <= 3 params).
struct ParsedToken<'a> {
    command: &'a str,
    parameters: [(&'a str, Cow<'a, str>); 4],
    param_len: usize,
}

impl<'a> ParsedToken<'a> {
    #[inline]
    fn is_empty_params(&self) -> bool {
        self.param_len == 0
    }

    #[inline]
    fn params(&self) -> &[(&'a str, Cow<'a, str>)] {
        &self.parameters[..self.param_len]
    }

    #[inline]
    fn find_param(&self, target: &str) -> Option<&Cow<'a, str>> {
        self.params()
            .iter()
            .find(|(key, _)| *key == target)
            .map(|(_, val)| val)
    }

    /// Whether the token only carries the parameters it is allowed to carry.
    #[inline]
    fn has_only(&self, allowed: &[&str]) -> bool {
        self.params().iter().all(|(key, _)| allowed.contains(key))
    }
}

/// Read a token body: a command and its parameters.
fn parse_token(head: &str) -> Option<ParsedToken<'_>> {
    let mut index = skip_ws(head, 0);
    let command_start = index;
    while index < head.len() {
        let ch = head[index..].chars().next()?;
        if ch.is_whitespace() || ch == '=' {
            break;
        }
        index += ch.len_utf8();
    }
    if index == command_start {
        return None;
    }
    let command = &head[command_start..index];
    // Upstream lowercases `command`; non-ASCII commands never match any valid command anyway.
    if !command.is_ascii() {
        return None;
    }

    let mut parameters: [(&str, Cow<'_, str>); 4] = [
        ("", Cow::Borrowed("")),
        ("", Cow::Borrowed("")),
        ("", Cow::Borrowed("")),
        ("", Cow::Borrowed("")),
    ];
    let mut param_len = 0usize;
    loop {
        index = skip_ws(head, index);
        if index >= head.len() {
            break;
        }

        let key_start = index;
        while index < head.len() {
            let ch = head[index..].chars().next()?;
            if ch.is_whitespace() || ch == '=' {
                break;
            }
            index += ch.len_utf8();
        }
        if index == key_start {
            return None;
        }
        let key = &head[key_start..index];

        index = skip_ws(head, index);
        if !head[index..].starts_with('=') {
            return None;
        }
        index += 1;
        index = skip_ws(head, index);

        let value = if head[index..].starts_with('"') {
            index += 1;
            let (decoded, consumed) = decode_quoted(&head[index..])?;
            index += consumed;
            decoded
        } else {
            let (bare, consumed) = take_bare_value(&head[index..])?;
            index += consumed;
            Cow::Borrowed(bare)
        };

        if parameters[..param_len]
            .iter()
            .any(|(existing, _)| *existing == key)
            || param_len >= 4
        {
            return None;
        }
        parameters[param_len] = (key, value);
        param_len += 1;
    }

    Some(ParsedToken {
        command,
        parameters,
        param_len,
    })
}

#[inline]
fn skip_ws(s: &str, mut index: usize) -> usize {
    while index < s.len() {
        let b = s.as_bytes()[index];
        if b < 0x80 {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\x0B' | b'\x0C' | b'\r') {
                index += 1;
                continue;
            }
            break;
        }
        let Some(ch) = s[index..].chars().next() else {
            break;
        };
        if ch.is_whitespace() {
            index += ch.len_utf8();
        } else {
            break;
        }
    }
    index
}

/// Read an integer parameter, or the fallback when it is absent.
fn int_parameter(token: &ParsedToken<'_>, key: &str, fallback: i64) -> Option<i64> {
    match token.find_param(key) {
        Some(raw) => raw.parse::<i64>().ok(),
        None => Some(fallback),
    }
}

/// Split a token body into its head and modifiers without heap allocation.
fn split_head_and_modifiers(body: &str) -> Option<(&str, ModifierList)> {
    let mut modifiers = ModifierList::new();
    if !body.contains('|') && !body.contains('"') {
        let trimmed = body.trim_matches(is_whitespace);
        if trimmed.is_empty() {
            return None;
        }
        return Some((trimmed, modifiers));
    }

    let mut head: Option<&str> = None;
    let mut part_start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;

    for (idx, character) in body.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' if in_quotes => {
                escaped = true;
            }
            '"' => {
                in_quotes = !in_quotes;
            }
            '|' if !in_quotes => {
                let part = body[part_start..idx].trim_matches(is_whitespace);
                if part.is_empty() {
                    return None;
                }
                if head.is_none() {
                    head = Some(part);
                } else {
                    modifiers.push(Modifier::parse(part)?);
                }
                part_start = idx + 1;
            }
            _ => {}
        }
    }
    if in_quotes || escaped {
        return None;
    }
    let last = body[part_start..].trim_matches(is_whitespace);
    if last.is_empty() {
        return None;
    }
    match head {
        None => Some((last, modifiers)),
        Some(h) => {
            modifiers.push(Modifier::parse(last)?);
            Some((h, modifiers))
        }
    }
}

/// Read a quoted parameter value.
fn decode_quoted(rest: &str) -> Option<(Cow<'_, str>, usize)> {
    // Fast path: if the next quote comes before any backslash, borrow directly.
    if let Some(quote_pos) = rest.find('"') {
        if !rest[..quote_pos].contains('\\') {
            return Some((Cow::Borrowed(&rest[..quote_pos]), quote_pos + 1));
        }
    }

    let mut decoded = String::new();
    let mut escaped = false;

    for (idx, character) in rest.char_indices() {
        let next_idx = idx + character.len_utf8();
        if escaped {
            match character {
                '\\' => decoded.push('\\'),
                '"' => decoded.push('"'),
                'n' => decoded.push('\n'),
                'r' => decoded.push('\r'),
                't' => decoded.push('\t'),
                _ => return None,
            }
            escaped = false;
            continue;
        }
        match character {
            '\\' => escaped = true,
            '"' => return Some((Cow::Owned(decoded), next_idx)),
            other => decoded.push(other),
        }
    }
    None
}

/// Read an unquoted parameter value, which runs up to the next parameter.
fn take_bare_value(rest: &str) -> Option<(&str, usize)> {
    let mut index = 0usize;
    let mut end = 0usize;
    while index < rest.len() {
        let ch = rest[index..].chars().next()?;
        if ch.is_whitespace() {
            index = skip_ws(rest, index);
            if starts_parameter(&rest[index..]) {
                break;
            }
        } else {
            index += ch.len_utf8();
            end = index;
        }
    }
    if end == 0 {
        return None;
    }
    Some((&rest[..end], end))
}

/// Whether the text starts a `key=` parameter.
fn starts_parameter(rest: &str) -> bool {
    let mut index = 0usize;
    while index < rest.len() {
        let Some(ch) = rest[index..].chars().next() else {
            break;
        };
        if ch.is_whitespace() || ch == '=' {
            break;
        }
        index += ch.len_utf8();
    }
    if index == 0 {
        return false;
    }
    let after_ws = skip_ws(rest, index);
    rest[after_ws..].starts_with('=')
}

/// Read a date or time token's parameters.
fn parse_date_time<'a>(token: &ParsedToken<'a>) -> Option<DateTimeToken<'a>> {
    if !token.has_only(&["offset", "format", "locale"]) {
        return None;
    }
    let format = token.find_param("format").cloned();
    let locale_identifier = token.find_param("locale").cloned();

    // These are mutually exclusive; a template asking for both is ambiguous.
    if format.is_some() && locale_identifier.is_some() {
        return None;
    }
    if format.as_ref().is_some_and(|value| value.is_empty()) {
        return None;
    }
    if locale_identifier
        .as_ref()
        .is_some_and(|value| value.is_empty())
    {
        return None;
    }

    let offsets = match token.find_param("offset") {
        Some(raw) => parse_offsets(raw)?,
        None => OffsetList::new(),
    };

    let cmd = token.command;
    let kind = if cmd.eq_ignore_ascii_case("date") {
        DateTimeKind::Date
    } else if cmd.eq_ignore_ascii_case("time") {
        DateTimeKind::Time
    } else if cmd.eq_ignore_ascii_case("datetime") {
        DateTimeKind::DateTime
    } else {
        DateTimeKind::Weekday
    };

    Some(DateTimeToken {
        kind,
        offsets,
        format,
        locale_identifier,
    })
}

/// Read the offsets of a date token: `"+2y +5M"`, `"-3d"`.
fn parse_offsets(raw: &str) -> Option<OffsetList> {
    let mut offsets = OffsetList::new();
    for piece in raw.split_whitespace() {
        let unit = piece.chars().next_back()?;
        let component = match unit {
            'm' => OffsetComponent::Minute,
            'h' => OffsetComponent::Hour,
            'd' => OffsetComponent::Day,
            'M' => OffsetComponent::Month,
            'y' => OffsetComponent::Year,
            _ => return None,
        };
        let amount = &piece[..piece.len() - unit.len_utf8()];
        if amount.is_empty() {
            return None;
        }
        let value = amount.parse::<i64>().ok()?;
        offsets.push(Offset { component, value });
    }
    if offsets.is_empty() {
        None
    } else {
        Some(offsets)
    }
}

/// Read an argument token's parameters.
fn parse_argument<'a>(token: &ParsedToken<'a>) -> Option<ArgumentToken<'a>> {
    if !token.has_only(&["name", "default", "options"]) {
        return None;
    }
    let name: Cow<'a, str> = match token.find_param("name") {
        Some(Cow::Borrowed(s)) => Cow::Borrowed(s.trim_matches(is_whitespace)),
        Some(Cow::Owned(s)) => Cow::Owned(s.trim_matches(is_whitespace).to_string()),
        None => Cow::Borrowed("Argument"),
    };
    if name.is_empty() {
        return None;
    }

    let options: Vec<String> = match token.find_param("options") {
        Some(raw) => {
            let parsed: Vec<String> = raw
                .split(',')
                .map(|option| option.trim_matches(is_whitespace).to_string())
                .filter(|option| !option.is_empty())
                .collect();
            if parsed.is_empty() {
                return None;
            }
            parsed
        }
        None => Vec::new(),
    };

    let default_value = token.find_param("default").cloned();

    Some(ArgumentToken {
        name,
        options,
        default_value,
    })
}

/// Whether a character counts as whitespace inside a token body.
fn is_whitespace(character: char) -> bool {
    character.is_whitespace() && character != '\n' && character != '\r'
}

/// How many user-perceived characters a string has.
fn grapheme_count(text: &str) -> usize {
    if text.is_ascii() {
        let bytes = text.as_bytes();
        let mut crlf = 0usize;
        let mut i = 0usize;
        while i + 1 < bytes.len() {
            if bytes[i] == b'\r' && bytes[i + 1] == b'\n' {
                crlf += 1;
                i += 2;
            } else {
                i += 1;
            }
        }
        return bytes.len() - crlf;
    }
    text.graphemes(true).count()
}

/// The default source of `{uuid}` values.
fn default_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}
