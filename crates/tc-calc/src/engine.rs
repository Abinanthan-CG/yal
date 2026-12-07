//! The engine: a query in, a card out.
//!
//! Mirrors upstream `CalcEngine.swift` for the part of the calculator this crate
//! implements: the tokenizer, the expression parser and the number formatting.
//!
//! Upstream's engine is a dispatcher over many features - dates, currency, units,
//! percentages, finance and more. Those live outside this crate, so the engine answers
//! either a card or [`CalcOutcome::Unsupported`], and never a made-up answer.

use std::collections::HashSet;
use std::sync::OnceLock;

use crate::catalog::Catalog;
use crate::color;
use crate::context::CalcContext;
use crate::datetime;
use crate::finance;
use crate::formatter::Formatter;
use crate::fx;
use crate::growth;
use crate::math::Math;
use crate::measure::Measurement;
use crate::parser::Parser;
use crate::percent;
use crate::result::{CalcResult, Payload};
use crate::rounding;
use crate::specialty;
use crate::split;
use crate::spoken;
use crate::statistics;
use crate::timezone;
use crate::token::{NumberBase, Operator, Token};
use crate::tokenizer::tokenize;
use crate::units;
use crate::value::{ParseError, UnsupportedArea};

/// Every integer up to 2^53 is exactly representable as a double.
const MAX_EXACT_INTEGER: f64 = 9_007_199_254_740_992.0;

/// The longest query the calculator answers.
const MAX_QUERY_LENGTH: usize = 256;

/// The answer of a query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalcOutcome {
    /// The card the calculator shows.
    Card(CalcResult),
    /// The query is not a calculation, so upstream answers `nil` and shows no card.
    NoCard,
    /// The query needs an area this crate does not implement.
    Unsupported(UnsupportedArea),
}

impl CalcOutcome {
    /// The card, if there is one.
    pub fn card(&self) -> Option<&CalcResult> {
        match self {
            Self::Card(result) => Some(result),
            _ => None,
        }
    }

    /// The text the card shows, if there is a card.
    pub fn display(&self) -> Option<&str> {
        match self.card()?.payload {
            Payload::Value { ref display, .. } => Some(display),
            Payload::Error { .. } => None,
        }
    }

    /// The text that lands on the pasteboard, if there is a card.
    pub fn copy_text(&self) -> Option<&str> {
        match self.card()?.payload {
            Payload::Value { ref copy_text, .. } => Some(copy_text),
            Payload::Error { .. } => None,
        }
    }
}

/// Evaluates a query using the default clock/zone and no exchange rates
/// (preserving strict backward compatibility with rate-free callers).
pub fn evaluate(query: &str, catalog: &dyn Catalog) -> CalcOutcome {
    let ctx = CalcContext::live().with_rates(None);
    evaluate_with_context(query, catalog, &ctx)
}

/// Evaluates a query across the full Swiss-Army-Knife calculator pipeline using
/// an injected [`CalcContext`] (clock, local time zone, live/bundled exchange
/// rates, and CSS `rem` pixel base).
pub fn evaluate_with_context(query: &str, catalog: &dyn Catalog, ctx: &CalcContext) -> CalcOutcome {
    let trimmed = without_question_mark(query);
    if trimmed.is_empty()
        || (trimmed.len() > MAX_QUERY_LENGTH && trimmed.chars().count() > MAX_QUERY_LENGTH)
    {
        return CalcOutcome::NoCard;
    }

    if trimmed.as_bytes()[0] == b'#' && !trimmed.contains(';') {
        return match color::evaluate(trimmed) {
            Some(card) => CalcOutcome::Card(card),
            None => CalcOutcome::NoCard,
        };
    }

    let mut has_alpha = false;
    let mut has_non_alpha_space = false;
    let mut has_semi = false;
    let mut has_colon = false;
    let mut has_prime_or_quote = false;
    let mut date_sep_count = 0u8;
    for &b in trimmed.as_bytes() {
        if b.is_ascii_alphabetic() {
            has_alpha = true;
        } else if b != b' ' && b != b'\t' {
            has_non_alpha_space = true;
            match b {
                b';' => has_semi = true,
                b':' => has_colon = true,
                b'\'' | b'"' => has_prime_or_quote = true,
                b'-' | b'/' | b'.' => date_sep_count = date_sep_count.saturating_add(1),
                _ => {}
            }
        }
    }

    // Fast-reject plain ASCII word queries (app/command names like `"chrome"`,
    // `"visual studio code"`, `"settings"`, `"clipboard history"`, `"notepad"`)
    // that contain no digits, no operator/currency/color punctuation, and no
    // calculator trigger keywords — in O(1) with ZERO heap allocations.
    if !has_non_alpha_space && is_definitely_not_calc_words(trimmed, catalog) {
        return CalcOutcome::NoCard;
    }

    // Fast-path pure numeric/operator expressions (`2 + 2 * 10`) that have no
    // letters, no semicolons, no colons, no quotes/primes, and no `#` prefix.
    if !has_alpha
        && !has_semi
        && !has_colon
        && !has_prime_or_quote
        && date_sep_count < 2
        && !trimmed.contains('′')
    {
        if let Some(card) = try_fast_pure_arithmetic(trimmed) {
            return CalcOutcome::Card(card);
        }
        let Some(tokens) = tokenize(trimmed, catalog) else {
            return CalcOutcome::NoCard;
        };
        if tokens.is_empty() {
            return CalcOutcome::NoCard;
        }
        return match evaluate_tokens(&tokens, trimmed, catalog, ctx) {
            Ok(Some(result)) => CalcOutcome::Card(result),
            Ok(None) => CalcOutcome::NoCard,
            Err(area) => CalcOutcome::Unsupported(area),
        };
    }

    // 0. Inline variable assignments (`x = 42; x * 2`, `price = 120; tax = 1.18; price * tax`)
    //    and `ans` previous-answer substitution (`ans * 1.18`).
    if has_semi || (has_alpha && ctx.last_answer.is_some()) {
        if let Some(outcome) = try_eval_variables_or_ans(trimmed, catalog, ctx) {
            return outcome;
        }
    }

    // 1. Unwrap natural-language question leads (`what is ...`, `how many ...`, `convert ...`).
    if has_alpha {
        if let Some(inner) = specialty::unwrap_question(trimmed) {
            if let CalcOutcome::Card(card) = evaluate_with_context(inner, catalog, ctx) {
                return CalcOutcome::Card(card);
            }
        }
    }

    // 2. Color preview & conversions (hex, rgb, hsl, hwb, hsv, lab, lch, oklab, oklch, cmyk).
    if let Some(card) = color::evaluate(trimmed) {
        return CalcOutcome::Card(card);
    }

    // Fast path for `<num>% of <num>` (`15% of 2400`) and standard 4-token unit/currency
    // conversions (`100 usd in eur`, `42 km to miles`).
    if has_alpha && catalog.is_standard_catalog() {
        if let Some(card) = try_fast_percent_of(trimmed, ctx)
            .or_else(|| try_fast_simple_conversion(trimmed, catalog, ctx))
        {
            return CalcOutcome::Card(card);
        }
    }

    // 3. Date, calendar, workdays, ISO weeks, holidays, clock spans, timespans, timestamps.
    if let Some(card) = datetime::evaluate(trimmed, ctx) {
        return CalcOutcome::Card(card);
    }

    // 4. DST-aware world clocks, time zone conversions, and time differences.
    if has_alpha {
        if let Some(card) = timezone::evaluate(trimmed, ctx) {
            return CalcOutcome::Card(card);
        }
    }

    // 5. Specialty domains: transfer time, pace, musical pitch, chemistry molar mass,
    //    physical constants, CSS/PPI, prime heights, cooking, quoted text, minor currencies,
    //    improper/mixed fractions, and specialized engineering units (dBm, Rankine, etc.).
    if let Some(card) = specialty::evaluate(trimmed, ctx) {
        return CalcOutcome::Card(card);
    }

    // 6. Tokenized arithmetic, units, live FX currency/crypto, percentages, finance, growth, stats.
    let Some(tokens) = tokenize(trimmed, catalog) else {
        return CalcOutcome::NoCard;
    };
    if tokens.is_empty() {
        return CalcOutcome::NoCard;
    }
    match evaluate_tokens(&tokens, trimmed, catalog, ctx) {
        Ok(Some(result)) => CalcOutcome::Card(result),
        Ok(None) => CalcOutcome::NoCard,
        Err(area) => CalcOutcome::Unsupported(area),
    }
}

/// Zero-allocation fast path for `<num>% of <num>` queries (e.g., `15% of 2400`).
fn try_fast_percent_of(trimmed: &str, ctx: &CalcContext) -> Option<CalcResult> {
    if !trimmed.as_bytes().first()?.is_ascii_digit() {
        return None;
    }
    let mut iter = trimmed.split_ascii_whitespace();
    let pct_tok = iter.next()?;
    let of_tok = iter.next()?;
    let amt_tok = iter.next()?;
    if iter.next().is_some() {
        return None;
    }
    let pct_num_str = pct_tok.strip_suffix('%')?;
    if !of_tok.eq_ignore_ascii_case("of") {
        return None;
    }
    if ctx.last_answer.is_some() && amt_tok.eq_ignore_ascii_case("ans") {
        return None;
    }
    if !pct_num_str.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        || !amt_tok.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return None;
    }
    let pct: f64 = pct_num_str.parse().ok()?;
    let amt: f64 = amt_tok.parse().ok()?;
    let result = (pct / 100.0) * amt;
    if !result.is_finite() {
        return None;
    }
    Some(CalcResult::with_badges(
        Formatter::expression(trimmed),
        "Expression",
        "Result",
        Payload::number(result),
    ))
}

/// Zero-allocation stack evaluator for plain binary arithmetic (`2 + 2 * 10`) containing
/// only ASCII numbers and `+`, `-`, `*`, `/` operators (no parentheses, no unary signs,
/// no trailing operators).
fn try_fast_pure_arithmetic(trimmed: &str) -> Option<CalcResult> {
    let bytes = trimmed.as_bytes();
    let mut nums = [0.0f64; 16];
    let mut ops = [0u8; 16];
    let mut num_count = 0usize;
    let mut op_count = 0usize;
    let mut i = 0usize;
    let mut expect_num = true;

    while i < bytes.len() {
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if expect_num {
            if !bytes[i].is_ascii_digit() {
                return None;
            }
            if bytes[i] == b'0'
                && i + 1 < bytes.len()
                && !bytes[i + 1].is_ascii_digit()
                && bytes[i + 1] != b'.'
                && bytes[i + 1] != b' '
                && bytes[i + 1] != b'\t'
                && !matches!(bytes[i + 1], b'+' | b'-' | b'*' | b'/')
            {
                return None;
            }
            let start = i;
            let mut int_acc = 0u64;
            let mut seen_dot = false;
            while i < bytes.len() {
                let b = bytes[i];
                if b.is_ascii_digit() {
                    if !seen_dot && (i - start) < 15 {
                        int_acc = int_acc * 10 + u64::from(b - b'0');
                    }
                    i += 1;
                } else if b == b'.' && !seen_dot {
                    seen_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            let digits_len = i - start;
            if digits_len == 0 || (seen_dot && digits_len == 1) || num_count >= 16 {
                return None;
            }
            let val = if !seen_dot && digits_len <= 15 {
                int_acc as f64
            } else {
                trimmed[start..i].parse::<f64>().ok()?
            };
            if !val.is_finite() {
                return None;
            }
            nums[num_count] = val;
            num_count += 1;
            expect_num = false;
        } else {
            let b = bytes[i];
            if !matches!(b, b'+' | b'-' | b'*' | b'/') || op_count >= 15 {
                return None;
            }
            // Reject `**` (power) or `->` (arrow)
            if (b == b'*' && bytes.get(i + 1) == Some(&b'*'))
                || (b == b'-' && bytes.get(i + 1) == Some(&b'>'))
            {
                return None;
            }
            ops[op_count] = b;
            op_count += 1;
            i += 1;
            expect_num = true;
        }
    }

    // Must end on a number and have at least one binary operator.
    if expect_num || op_count == 0 || num_count != op_count + 1 {
        return None;
    }

    // Pass 1: evaluate `*` and `/` left-to-right.
    let mut acc_add = 0.0f64;
    let mut cur_term = nums[0];
    let mut cur_sign = 1.0f64;

    for k in 0..op_count {
        let rhs = nums[k + 1];
        match ops[k] {
            b'*' => {
                cur_term *= rhs;
                if !cur_term.is_finite() {
                    return None;
                }
            }
            b'/' => {
                if rhs == 0.0 {
                    return None;
                }
                cur_term /= rhs;
                if !cur_term.is_finite() {
                    return None;
                }
            }
            b'+' => {
                acc_add += cur_sign * cur_term;
                cur_term = rhs;
                cur_sign = 1.0;
            }
            b'-' => {
                acc_add += cur_sign * cur_term;
                cur_term = rhs;
                cur_sign = -1.0;
            }
            _ => return None,
        }
    }
    let total = acc_add + cur_sign * cur_term;
    if !total.is_finite() {
        return None;
    }

    Some(CalcResult::with_badges(
        Formatter::expression(trimmed),
        "Expression",
        "Result",
        Payload::number(total),
    ))
}

/// Zero-tokenization fast path for 4-word `<plain_number> <from> (to|in|as|into|->) <to>`
/// unit and currency conversions on standard catalogs.
fn try_fast_simple_conversion(
    trimmed: &str,
    catalog: &dyn Catalog,
    ctx: &CalcContext,
) -> Option<CalcResult> {
    let first_byte = *trimmed.as_bytes().first()?;
    if !first_byte.is_ascii_digit() {
        return None;
    }
    let mut iter = trimmed.split_ascii_whitespace();
    let num_str = iter.next()?;
    let from_str = iter.next()?;
    let conn_str = iter.next()?;
    let to_str = iter.next()?;
    if iter.next().is_some() {
        return None;
    }

    if !(conn_str.eq_ignore_ascii_case("to")
        || conn_str.eq_ignore_ascii_case("in")
        || conn_str.eq_ignore_ascii_case("as")
        || conn_str.eq_ignore_ascii_case("into")
        || conn_str == "->")
    {
        return None;
    }

    // Only plain numbers `< 9` bytes (not unix timestamps, not clock times, not dates, not radix literals).
    if num_str.len() >= 9
        || num_str.starts_with("0x")
        || num_str.starts_with("0X")
        || num_str.starts_with("0b")
        || num_str.starts_with("0B")
        || num_str.starts_with("0o")
        || num_str.starts_with("0O")
        || !num_str.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return None;
    }

    if !from_str.bytes().all(|b| b.is_ascii_alphabetic())
        || !to_str.bytes().all(|b| b.is_ascii_alphabetic())
    {
        return None;
    }

    if ctx.last_answer.is_some()
        && (from_str.eq_ignore_ascii_case("ans") || to_str.eq_ignore_ascii_case("ans"))
    {
        return None;
    }

    let mut from_low_buf = [0u8; 24];
    let mut to_low_buf = [0u8; 24];
    if from_str.len() > 24 || to_str.len() > 24 {
        return None;
    }
    for (i, &b) in from_str.as_bytes().iter().enumerate() {
        from_low_buf[i] = b.to_ascii_lowercase();
    }
    for (i, &b) in to_str.as_bytes().iter().enumerate() {
        to_low_buf[i] = b.to_ascii_lowercase();
    }
    let from_low = std::str::from_utf8(&from_low_buf[..from_str.len()]).ok()?;
    let to_low = std::str::from_utf8(&to_low_buf[..to_str.len()]).ok()?;

    // Exclude words handled by specialty, datetime, or base conversion layers.
    if is_excluded_fast_conv_word(from_low) || is_excluded_fast_conv_word(to_low) {
        return None;
    }

    let input: f64 = num_str.parse().ok()?;
    if !input.is_finite() {
        return None;
    }

    // 1. Check standard unit conversion (`42 km to miles`).
    let from_unit = catalog.unit_ref(from_str).or_else(|| {
        if from_str != from_low {
            catalog.unit_ref(from_low)
        } else {
            None
        }
    });
    let to_unit = catalog.unit_ref(to_str).or_else(|| {
        if to_str != to_low {
            catalog.unit_ref(to_low)
        } else {
            None
        }
    });
    if let (Some(from_u), Some(to_u)) = (from_unit, to_unit) {
        return units::make_conversion_card(input, from_u, to_u, trimmed);
    }

    // 2. Check standard FX currency conversion (`100 usd in eur`).
    if from_unit.is_none() && to_unit.is_none() {
        if let Some(rates) = ctx.rates.as_deref() {
            if let (Some(from_c), Some(to_c)) = (
                crate::currency::by_name(from_low),
                crate::currency::by_name(to_low),
            ) {
                if let Some(converted) = rates.convert(input, from_c.code, to_c.code) {
                    let mut card = CalcResult::with_badges(
                        format!("{} {}", Formatter::display(input), from_c.code),
                        from_c.name,
                        to_c.name,
                        fx::money_payload(converted, to_c.code),
                    );
                    card.is_currency = true;
                    return Some(card);
                }
            }
        }
    }

    None
}

#[inline]
fn is_excluded_fast_conv_word(w: &str) -> bool {
    matches!(
        w,
        "rem"
            | "em"
            | "px"
            | "pixel"
            | "pixels"
            | "ppi"
            | "dpi"
            | "dbm"
            | "r"
            | "rankine"
            | "chain"
            | "chains"
            | "furlong"
            | "furlongs"
            | "fortnight"
            | "fortnights"
            | "workday"
            | "workdays"
            | "workweek"
            | "workweeks"
            | "nibble"
            | "nibbles"
            | "gpm"
            | "cfm"
            | "cent"
            | "cents"
            | "pence"
            | "penny"
            | "paise"
            | "paisa"
            | "hz"
            | "hertz"
            | "note"
            | "pitch"
            | "improper"
            | "mixed"
            | "fraction"
            | "frac"
            | "timespan"
            | "duration"
            | "human"
            | "date"
            | "datetime"
            | "hex"
            | "hexadecimal"
            | "oct"
            | "octal"
            | "bin"
            | "binary"
            | "dec"
            | "decimal"
    )
}

/// Returns `true` when `trimmed` (already verified to contain only ASCII letters and spaces)
/// contains no word that can ever trigger a calculator evaluation.
#[inline]
fn is_definitely_not_calc_words(trimmed: &str, catalog: &dyn Catalog) -> bool {
    let trigger_set = calc_trigger_words();
    let is_std = catalog.is_standard_catalog();
    let mut lower_buf = [0u8; 32];

    for raw_word in trimmed.split_ascii_whitespace() {
        let len = raw_word.len();
        if len > lower_buf.len() {
            continue;
        }
        for (i, &b) in raw_word.as_bytes().iter().enumerate() {
            lower_buf[i] = b.to_ascii_lowercase();
        }
        let lower_word = std::str::from_utf8(&lower_buf[..len]).unwrap_or("");
        if trigger_set.contains(lower_word) {
            return false;
        }
        if !is_std
            && (catalog.has_unit(raw_word)
                || catalog.has_unit(lower_word)
                || catalog.has_currency(lower_word))
        {
            return false;
        }
    }
    true
}

fn calc_trigger_words() -> &'static HashSet<Box<str>> {
    static TRIGGERS: OnceLock<HashSet<Box<str>>> = OnceLock::new();
    TRIGGERS.get_or_init(|| {
        let mut set: HashSet<Box<str>> = HashSet::with_capacity(1024);
        let mut insert_word = |w: &str| {
            let lower = w.to_ascii_lowercase();
            for sub in lower.split_whitespace() {
                if !sub.is_empty() {
                    set.insert(sub.into());
                }
            }
            if !lower.is_empty() {
                set.insert(lower.into());
            }
        };

        for key in crate::units::table_keys() {
            insert_word(key);
        }
        for key in crate::currency::table_keys() {
            insert_word(key);
        }

        const EXTRA_TRIGGERS: &[&str] = &[
            // Variables & question leads
            "ans",
            "what",
            "whats",
            "how",
            "convert",
            "calculate",
            "compute",
            "find",
            // Connectors
            "to",
            "in",
            "as",
            "into",
            // Color targets & functions
            "hex",
            "hexa",
            "hex8",
            "alpha",
            "rgb",
            "rgba",
            "hsl",
            "hsla",
            "hwb",
            "hsv",
            "hsb",
            "lab",
            "cielab",
            "lch",
            "cielch",
            "oklab",
            "oklch",
            "cmyk",
            "lighten",
            "darken",
            "saturate",
            "desaturate",
            "invert",
            "mix",
            // Datetime & timezone triggers
            "now",
            "time",
            "today",
            "tomorrow",
            "yesterday",
            "end",
            "start",
            "next",
            "last",
            "this",
            "month",
            "months",
            "mos",
            "year",
            "years",
            "yr",
            "yrs",
            "week",
            "weeks",
            "wk",
            "wks",
            "day",
            "days",
            "hour",
            "hours",
            "hr",
            "hrs",
            "minute",
            "minutes",
            "min",
            "mins",
            "second",
            "seconds",
            "sec",
            "secs",
            "workday",
            "workdays",
            "workweek",
            "workweeks",
            "workhours",
            "business",
            "moon",
            "lunar",
            "phase",
            "unix",
            "timestamp",
            "iso",
            "until",
            "till",
            "til",
            "before",
            "since",
            "between",
            "from",
            "ago",
            "when",
            "weekday",
            "weekdays",
            "monday",
            "mon",
            "tuesday",
            "tue",
            "tues",
            "wednesday",
            "wed",
            "weds",
            "thursday",
            "thu",
            "thur",
            "thurs",
            "friday",
            "fri",
            "saturday",
            "sat",
            "sunday",
            "sun",
            "jan",
            "january",
            "feb",
            "february",
            "mar",
            "march",
            "apr",
            "april",
            "may",
            "jun",
            "june",
            "jul",
            "july",
            "aug",
            "august",
            "sep",
            "sept",
            "september",
            "oct",
            "october",
            "nov",
            "november",
            "dec",
            "december",
            "christmas",
            "xmas",
            "thanksgiving",
            "easter",
            "halloween",
            "valentine",
            "valentines",
            "nye",
            "independence",
            "patricks",
            "fools",
            "timespan",
            "duration",
            "mixed",
            "human",
            "diff",
            "difference",
            "utc",
            "gmt",
            "zulu",
            // Specialty domains
            "distance",
            "molar",
            "molecular",
            "transfer",
            "download",
            "upload",
            "speed",
            "light",
            "astronomical",
            "planck",
            "plancks",
            "avogadro",
            "gravity",
            "golden",
            "ratio",
            "aspect",
            "improper",
            "fraction",
            "frac",
            "rankine",
            "fortnight",
            "fortnights",
            "nibble",
            "nibbles",
            "chain",
            "chains",
            "furlong",
            "furlongs",
            "dbm",
            "gpm",
            "cfm",
            // Math constants, functions, bases, spoken/stat/rounding/percent/finance/growth/split
            "pi",
            "e",
            "tau",
            "phi",
            "half",
            "third",
            "quarter",
            "ten",
            "hundred",
            "thousand",
            "million",
            "billion",
            "trillion",
            "quadrillion",
            "tenth",
            "hundredth",
            "thousandth",
            "sqrt",
            "cbrt",
            "root",
            "square",
            "squared",
            "cube",
            "cubed",
            "log",
            "log2",
            "log10",
            "ln",
            "sin",
            "cos",
            "tan",
            "cot",
            "sec",
            "csc",
            "asin",
            "acos",
            "atan",
            "arcsin",
            "arccos",
            "arctan",
            "sinh",
            "cosh",
            "tanh",
            "asinh",
            "acosh",
            "atanh",
            "abs",
            "floor",
            "ceil",
            "round",
            "rounded",
            "nearest",
            "trunc",
            "sign",
            "exp",
            "hypot",
            "gcd",
            "gcf",
            "lcm",
            "atan2",
            "pow",
            "fmod",
            "min",
            "max",
            "sum",
            "avg",
            "mean",
            "average",
            "median",
            "count",
            "stddev",
            "stdev",
            "mod",
            "power",
            "xor",
            "plus",
            "minus",
            "times",
            "divided",
            "multiplied",
            "per",
            "percent",
            "percentage",
            "exponent",
            "raised",
            "remainder",
            "prime",
            "clamp",
            "choose",
            "combination",
            "combinations",
            "permutation",
            "permutations",
            "logarithm",
            "multiplier",
            "tip",
            "tax",
            "vat",
            "gst",
            "discount",
            "increase",
            "decrease",
            "change",
            "split",
            "people",
            "person",
            "persons",
            "guests",
            "friends",
            "diners",
            "interest",
            "present",
            "payment",
            "payments",
            "repayment",
            "repayments",
            "invested",
            "returned",
            "grew",
            "investment",
            "growth",
            "decay",
            "midpoint",
            "halfway",
            "binary",
            "bin",
            "octal",
            "oct",
            "decimal",
            "dec",
            "hexadecimal",
            "base",
            "dp",
        ];
        for &w in EXTRA_TRIGGERS {
            set.insert(w.into());
        }
        set
    })
}

/// Evaluates a tokenized query across all math, unit, currency, finance, and
/// spoken-math layers.
fn evaluate_tokens(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
    ctx: &CalcContext,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let mut unsupported: Option<UnsupportedArea> = None;
    let has_ident = tokens.iter().any(|t| matches!(t, Token::Ident(_)));

    // A shared amount, before the partial result: `85 + 20% split 3`.
    if has_ident && split::mentions(tokens) {
        if let Some(result) = layer(split::evaluate(query, catalog), &mut unsupported) {
            return Ok(Some(result));
        }
    }

    // A trailing operator keeps the last complete prefix on the card while the user
    // still types.
    if let Some(result) = layer(
        partial_result(tokens, query, catalog, ctx),
        &mut unsupported,
    ) {
        return Ok(Some(result));
    }

    // A lone literal reads as an app search, so no card - except a radix one ("0xff").
    if tokens.len() == 1 {
        return Ok(lone_literal(tokens, query));
    }

    if has_ident {
        // "255 to hex": an expression on the left, like a unit conversion.
        if let Some(result) = layer(base_conversion(tokens, query, catalog), &mut unsupported) {
            return Ok(Some(result));
        }

        // The unit conversions, before the typed arithmetic: a unit makes the plain
        // parser stop, and the conversions are what a query with a unit is asking for.
        if let Some(result) = units::evaluate(tokens, query, catalog) {
            return Ok(Some(result));
        }

        // The conversion of a calculation into a unit: `10kg + 500g to lb`.
        if let Some(result) = layer(expression_conversion(tokens, catalog), &mut unsupported) {
            return Ok(Some(result));
        }

        // Live fiat & crypto conversions and mixed-currency sums (when rates are present).
        if let Some(result) = fx::evaluate(tokens, query, catalog, ctx) {
            return Ok(Some(result));
        }
    }

    // Typed arithmetic.
    if let Some(result) = layer(
        quantity_result(tokens, query, catalog, false),
        &mut unsupported,
    ) {
        return Ok(Some(result));
    }

    if has_ident {
        // The percentage phrasings: `15% tip on 42`, `50 as % of 200`, `20% off 500`.
        if let Some(result) = layer(percent::evaluate(tokens, query, catalog), &mut unsupported) {
            return Ok(Some(result));
        }

        // Rounding and fraction phrasings.
        if let Some(result) = layer(rounding::evaluate(tokens, query, catalog), &mut unsupported) {
            return Ok(Some(result));
        }

        // The money phrases about growth, loans and returns.
        if let Some(result) = layer(finance::evaluate(tokens, query, catalog), &mut unsupported) {
            return Ok(Some(result));
        }

        // The phrases about a steady rate.
        if let Some(result) = layer(growth::evaluate(tokens, query, catalog), &mut unsupported) {
            return Ok(Some(result));
        }

        // The reductions over a spoken list.
        if let Some(result) = layer(
            statistics::evaluate(tokens, query, catalog),
            &mut unsupported,
        ) {
            return Ok(Some(result));
        }

        // The math asked in words.
        if let Some(result) = layer(spoken::evaluate(tokens, query, catalog), &mut unsupported) {
            return Ok(Some(result));
        }
    }

    match unsupported {
        Some(area) => Err(area),
        None => Ok(None),
    }
}

/// The card a layer produced, keeping the area it could not answer.
///
/// The first area is kept: it is the one the query met first, and it is the one
/// worth reporting when no layer answers.
fn layer(
    result: Result<Option<CalcResult>, UnsupportedArea>,
    unsupported: &mut Option<UnsupportedArea>,
) -> Option<CalcResult> {
    match result {
        Ok(Some(card)) => Some(card),
        Ok(None) => None,
        Err(area) => {
            if unsupported.is_none() {
                *unsupported = Some(area);
            }
            None
        }
    }
}

/// The card of a lone literal, as upstream's `CalcEngine.evaluate` shows it.
fn lone_literal(tokens: &[Token], query: &str) -> Option<CalcResult> {
    match &tokens[0] {
        Token::IntLiteral(value, base) if *base != NumberBase::Decimal => {
            let text = value.to_string();
            Some(CalcResult::with_badges(
                query.to_string(),
                base.name(),
                "Decimal",
                Payload::Value {
                    display: Formatter::grouped(&text),
                    copy_text: text,
                },
            ))
        }
        Token::CompactNumber(value) => Some(CalcResult::with_badges(
            query.to_string(),
            "Expression",
            "Result",
            Payload::number(*value),
        )),
        _ => None,
    }
}

/// The card of a trailing operator, as upstream's `CalcEngine.partialResult`.
fn partial_result(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
    ctx: &CalcContext,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let Some(trailing) = tokens.last() else {
        return Ok(None);
    };
    let Some(operator_text) = partial_operator_text(trailing) else {
        return Ok(None);
    };
    let prefix = &tokens[..tokens.len() - 1];
    if prefix.is_empty() {
        return Ok(None);
    }
    let prefix_query = token_query(prefix);
    if prefix.len() == 1 {
        if let Some(value) = decimal_literal(&prefix[0]) {
            return Ok(Some(CalcResult::with_badges(
                Formatter::expression(query),
                "Expression",
                "Result",
                Payload::number(value),
            )));
        }
    }
    if let Some(result) = quantity_result(prefix, &prefix_query, catalog, true)? {
        return Ok(Some(result.with_expression(format!(
            "{} {operator_text}",
            result.expression
        ))));
    }
    // A conversion's echo drops its target, so echo the typed text; the badges name both.
    if let Some(result) = evaluate_tokens(prefix, &prefix_query, catalog, ctx)? {
        return Ok(Some(result.with_expression(Formatter::expression(query))));
    }
    let mut parser = Parser::new(prefix);
    match parser.parse(catalog) {
        Ok(value) if !value.is_boolean => Ok(Some(CalcResult::with_badges(
            Formatter::expression(query),
            "Expression",
            "Result",
            match value.currency {
                Some(currency) => Payload::money(value.amount, currency.code),
                None => Payload::number(value.effective()),
            },
        ))),
        Ok(_) => Ok(None),
        Err(ParseError::NotACalculation) => Ok(None),
        Err(ParseError::Unsupported(area)) => Err(area),
    }
}

/// The text a trailing operator is echoed with, as upstream's
/// `CalcEngine.partialOperatorText`.
fn partial_operator_text(token: &Token) -> Option<&'static str> {
    match token {
        Token::Op(Operator::Multiply) => Some("×"),
        Token::Op(Operator::Divide) => Some("÷"),
        Token::Op(Operator::Add) => Some("+"),
        Token::Op(Operator::Subtract) => Some("-"),
        Token::Op(Operator::Power) => Some("^"),
        _ => None,
    }
}

/// The card of a calculation, as upstream's `CalcQuantity.evaluate` shows it for a
/// scalar or a boolean.
///
/// `preserve_standalone` is upstream's `preserveStandaloneUnit`: a lone value that is
/// not a calculation only earns a card when it is asked for.
pub(crate) fn quantity_result(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
    preserve_standalone: bool,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let mut parser = Parser::new(tokens);
    let value = match parser.parse(catalog) {
        Ok(value) => value,
        Err(ParseError::NotACalculation) => return Ok(None),
        Err(ParseError::Unsupported(area)) => return Err(area),
    };
    if !value.is_boolean {
        if value.unit.is_none() && value.currency.is_none() {
            // A plain amount is a calculation only when something was done to it.
            if parser.operation_count() == 0 && (preserve_standalone || tokens.len() <= 1) {
                return Ok(None);
            }
            return Ok(Some(CalcResult::with_badges(
                Formatter::expression(query),
                "Expression",
                "Result",
                Payload::number(value.effective()),
            )));
        }
        if let Some(currency) = value.currency {
            return Ok(Some(CalcResult::with_badges(
                Formatter::expression(query),
                "Expression",
                currency.name,
                Payload::money(value.amount, currency.code),
            )));
        }
        if let Some(unit) = value.unit {
            // A bare `50cm` auto-converts into its counterpart; with an operator the
            // unit that was typed is kept.
            if !preserve_standalone
                && parser.operation_count() == 0
                && parser.dimension_count() == 1
                && ends_with_a_unit(tokens, catalog)
            {
                return Ok(None);
            }
            if parser.operation_count() == 0
                && parser.dimension_count() <= 1
                && !preserve_standalone
            {
                return Ok(None);
            }
            return Ok(Some(CalcResult::with_badges(
                expression_text(tokens, catalog),
                "Expression",
                unit.name,
                Payload::measured(value.amount, &unit),
            )));
        }
    }
    let text = if value.amount == 0.0 { "false" } else { "true" };
    Ok(Some(CalcResult {
        expression: expression_text(tokens, catalog),
        source_badge: Some("Expression".to_string()),
        target_badge: Some("Boolean".to_string()),
        payload: Payload::Value {
            display: text.to_string(),
            copy_text: text.to_string(),
        },
        can_chain: false,
        is_currency: false,
        color_swatch: None,
    }))
}

/// The card of a base conversion, as upstream's `CalcEngine.baseConversion`.
fn base_conversion(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let Some((start, radix, prefix, name)) = radix_target(tokens) else {
        return Ok(None);
    };
    let value_tokens = &tokens[..start];
    let literal_text = query.split_whitespace().next().unwrap_or(query).to_string();

    let (source, source_badge, source_text) = match value_tokens {
        [Token::IntLiteral(value, base)] => (*value, base.name().to_string(), literal_text),
        [token] => match decimal_literal(token) {
            Some(value) if is_source_value(value) => {
                (value as u64, "Decimal".to_string(), literal_text)
            }
            _ => {
                let Some((value, text)) = source_expression(value_tokens, catalog)? else {
                    return Ok(None);
                };
                (value, "Decimal".to_string(), text)
            }
        },
        _ => {
            let Some((value, text)) = source_expression(value_tokens, catalog)? else {
                return Ok(None);
            };
            (value, "Decimal".to_string(), text)
        }
    };

    let output = if radix == 10 {
        Formatter::grouped(&source.to_string())
    } else {
        format!("{prefix}{}", to_radix(source, radix, true))
    };
    Ok(Some(CalcResult::with_badges(
        source_text,
        &source_badge,
        &name,
        Payload::Value {
            display: output.clone(),
            copy_text: output.replace(',', ""),
        },
    )))
}

/// The value and the echo of an expression that is converted to another base.
///
/// Upstream answers `nil` when the expression is not a whole number.
fn source_expression(
    tokens: &[Token],
    catalog: &dyn Catalog,
) -> Result<Option<(u64, String)>, UnsupportedArea> {
    let mut parser = Parser::new(tokens);
    let value = match parser.parse(catalog) {
        Ok(value) if !value.is_boolean => value.effective(),
        Ok(_) => return Ok(None),
        Err(ParseError::NotACalculation) => return Ok(None),
        Err(ParseError::Unsupported(area)) => return Err(area),
    };
    if !is_source_value(value) {
        return Ok(None);
    }
    let source = value as u64;
    Ok(Some((source, Formatter::grouped(&source.to_string()))))
}

/// Whether a value can be shown in another base, as upstream's `CalcEngine.baseConversion`.
fn is_source_value(value: f64) -> bool {
    value >= 0.0 && value.round() == value && value <= MAX_EXACT_INTEGER
}

/// The base a query converts to, as upstream's `CalcEngine.radixTarget`.
fn radix_target(tokens: &[Token]) -> Option<(usize, u32, &'static str, String)> {
    let count = tokens.len();
    if count >= 3 && is_connector(&tokens[count - 2]) {
        if let Token::Ident(name) = &tokens[count - 1] {
            if let Some(base) = NumberBase::from_name(name) {
                return Some((
                    count - 2,
                    base.radix(),
                    base.prefix(),
                    base.name().to_string(),
                ));
            }
        }
    }
    if count >= 4
        && is_connector(&tokens[count - 3])
        && tokens[count - 2] == Token::Ident("base".to_string())
    {
        if let Some(radix) = tokens[count - 1].number_value().and_then(exact_integer) {
            if (2..=36).contains(&radix) {
                let radix = radix as u32;
                return Some(match NumberBase::from_radix(radix) {
                    Some(base) => (count - 3, radix, base.prefix(), base.name().to_string()),
                    None => (count - 3, radix, "", format!("Base {radix}")),
                });
            }
        }
    }
    None
}

/// Whether a token connects a value to a target, as upstream's `CalcUnits.isConnector`.
fn is_connector(token: &Token) -> bool {
    match token {
        Token::Arrow => true,
        Token::Ident(name) => matches!(name.as_str(), "to" | "in" | "as" | "into"),
        _ => false,
    }
}

/// A number a token carries, as upstream's `CalcEngine.decimalLiteral`.
fn decimal_literal(token: &Token) -> Option<f64> {
    match token {
        Token::Number(value) | Token::CompactNumber(value) => Some(*value),
        _ => None,
    }
}

/// A double that is an exact integer.
fn exact_integer(value: f64) -> Option<i64> {
    if value.round() != value || value.abs() >= 9.2e18 {
        return None;
    }
    Some(value as i64)
}

/// The query the tokens stand for, as upstream's `CalcEngine.tokenQuery`.
fn token_query(tokens: &[Token]) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(tokens.len());
    for token in tokens {
        parts.push(match token {
            Token::Number(value) | Token::CompactNumber(value) => number_text(*value),
            Token::IntLiteral(value, base) => {
                format!("{}{}", base.prefix(), to_radix(*value, base.radix(), false))
            }
            Token::Ident(name) => name.clone(),
            Token::Op(op) => op.text(),
            Token::Arrow => "->".to_string(),
            Token::Comma => ",".to_string(),
        });
    }
    parts.join(" ")
}

/// The number as upstream's `String` spells it.
fn number_text(value: f64) -> String {
    if value.round() == value && value.abs() < 9.2e18 {
        return (value as i64).to_string();
    }
    Formatter::number_text(value)
}

/// A number written in another base.
fn to_radix(value: u64, radix: u32, uppercase: bool) -> String {
    const LOWER: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    const UPPER: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let digits = if uppercase { UPPER } else { LOWER };
    if value == 0 {
        return "0".to_string();
    }
    let mut output: Vec<u8> = Vec::new();
    let mut remaining = value;
    while remaining > 0 {
        output.push(digits[(remaining % u64::from(radix)) as usize]);
        remaining /= u64::from(radix);
    }
    output.reverse();
    String::from_utf8(output).unwrap_or_default()
}

/// The normalized echo of a calculation, as upstream's `CalcQuantity.expressionText`.
/// The conversion of a calculation into a unit, as upstream's
/// `CalcQuantity.splitConversion` and `CalcExpressionParser.converted` answer it.
///
/// `10kg + 500g to lb` is `23.14853753 lb`: the calculation is made first, and the
/// answer is then told in the unit that was named.
fn expression_conversion(
    tokens: &[Token],
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let Some(index) = tokens.len().checked_sub(2) else {
        return Ok(None);
    };
    if !is_connector(&tokens[index]) {
        return Ok(None);
    }
    let Token::Ident(target_name) = &tokens[index + 1] else {
        return Ok(None);
    };
    let source = &tokens[..index];
    if source.is_empty() {
        return Ok(None);
    }
    // A plain amount before the connector is a simple conversion, and the conversion
    // layer answers it with its own badges.
    if is_simple_conversion_source(source) {
        return Ok(None);
    }
    let Some(target) = catalog.unit_ref(target_name) else {
        return Ok(None);
    };
    let mut parser = Parser::new(source);
    let value = match parser.parse(catalog) {
        Ok(value) => value,
        Err(_) => return Ok(None),
    };
    let Some(unit) = value.unit else {
        return Ok(None);
    };
    let target = Measurement::of(target);
    if !unit.is_compatible_with(&target) {
        return Ok(None);
    }
    let amount = unit.told_in(value.amount, &target);
    if !amount.is_finite() {
        return Ok(None);
    }
    Ok(Some(CalcResult::with_badges(
        expression_text(source, catalog),
        "Expression",
        target.name,
        Payload::measured(amount, &target),
    )))
}

/// Whether the tokens before a connector are a plain amount, as upstream's
/// `CalcQuantity.isSimpleConversionSource` asks.
///
/// A simple source is answered by the conversion layer, which shows the unit it came
/// from and the unit it went to; a calculation is answered here, with the expression
/// itself as the badge.
fn is_simple_conversion_source(tokens: &[Token]) -> bool {
    match tokens.len() {
        1 => matches!(tokens[0], Token::Ident(_)),
        2 => matches!(
            (&tokens[0], &tokens[1]),
            (Token::Number(_), Token::Ident(_))
                | (Token::CompactNumber(_), Token::Ident(_))
                | (Token::Ident(_), Token::Number(_))
                | (Token::Ident(_), Token::CompactNumber(_))
                | (Token::Ident(_), Token::Ident(_))
        ),
        _ => false,
    }
}

/// Whether the last token names a unit, as upstream's standalone-unit rule asks.
///
/// A bare `50cm` is read as a request to convert it; once something is done to it,
/// the unit that was typed is the unit of the answer.
fn ends_with_a_unit(tokens: &[Token], catalog: &dyn Catalog) -> bool {
    match tokens.last() {
        Some(Token::Ident(name)) => catalog.unit_ref(name).is_some(),
        _ => false,
    }
}

/// The expression a card echoes, as upstream's `CalcQuantity.expressionText`.
fn expression_text(tokens: &[Token], catalog: &dyn Catalog) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut attach_next = true;
    for (index, token) in tokens.iter().enumerate() {
        match token {
            Token::Number(value) | Token::CompactNumber(value) => add(
                &mut parts,
                &mut attach_next,
                &Formatter::copy_text(*value),
                false,
            ),
            Token::IntLiteral(value, _) => {
                add(&mut parts, &mut attach_next, &value.to_string(), false)
            }
            Token::Ident(name) => {
                let symbol = catalog
                    .unit(name)
                    .map(|unit| unit.symbol)
                    .or_else(|| catalog.currency(name).map(|currency| currency.code))
                    .unwrap_or_else(|| name.clone());
                add(&mut parts, &mut attach_next, &symbol, false);
                attach_next = index + 1 < tokens.len()
                    && tokens[index + 1] == Token::Op(Operator::Open)
                    && Math::is_function(name);
            }
            Token::Op(Operator::Open) => {
                add(&mut parts, &mut attach_next, "(", false);
                attach_next = true;
            }
            Token::Op(Operator::Close) => add(&mut parts, &mut attach_next, ")", true),
            Token::Op(Operator::Percent) => add(&mut parts, &mut attach_next, "%", true),
            Token::Op(Operator::Factorial) => add(&mut parts, &mut attach_next, "!", true),
            Token::Op(Operator::Multiply) => add(&mut parts, &mut attach_next, "×", false),
            Token::Op(Operator::Divide) => add(&mut parts, &mut attach_next, "÷", false),
            Token::Op(op) => {
                add(&mut parts, &mut attach_next, &op.text(), false);
                if *op == Operator::Subtract || *op == Operator::Add {
                    attach_next = is_sign(index, tokens, catalog);
                }
            }
            Token::Arrow => add(&mut parts, &mut attach_next, "→", false),
            Token::Comma => add(&mut parts, &mut attach_next, ",", true),
        }
    }
    parts.join(" ")
}

/// Adds a piece to the echo, as upstream's `CalcQuantity.expressionText` does.
fn add(parts: &mut Vec<String>, attach_next: &mut bool, piece: &str, attached: bool) {
    if (*attach_next || attached) && !parts.is_empty() {
        if let Some(last) = parts.last_mut() {
            last.push_str(piece);
        }
    } else {
        parts.push(piece.to_string());
    }
    *attach_next = false;
}

/// Whether a `+` or `-` negates the operand that follows rather than joining two of
/// them, as upstream's `CalcQuantity.isSign`.
fn is_sign(index: usize, tokens: &[Token], catalog: &dyn Catalog) -> bool {
    if index == 0 {
        return true;
    }
    match &tokens[index - 1] {
        Token::Op(previous) => {
            *previous != Operator::Close
                && *previous != Operator::Percent
                && *previous != Operator::Factorial
        }
        // A word operator (`of`, `mod`, `sqrt`) introduces an operand, so the sign
        // belongs to it.
        Token::Ident(name) => {
            !catalog.has_unit(name) && !catalog.has_currency(name) && Math::constant(name).is_none()
        }
        _ => false,
    }
}

/// Evaluates sequential `;`-separated variable assignments (`x = 42; x * 2`,
/// `price = 120; tax = 1.18; price * tax`) and/or `ans` referencing `ctx.last_answer`.
fn try_eval_variables_or_ans(
    trimmed: &str,
    catalog: &dyn Catalog,
    ctx: &CalcContext,
) -> Option<CalcOutcome> {
    let has_semi = trimmed.contains(';');
    let has_ans = ctx.last_answer.is_some() && contains_word_ci(trimmed, "ans");
    if !has_semi && !has_ans {
        return None;
    }

    let mut env: Vec<(String, String)> = Vec::new();
    if let Some(ans) = ctx.last_answer {
        env.push(("ans".to_string(), Formatter::copy_text(ans)));
    }

    // Avoid infinite recursion by clearing `last_answer` in inner evaluations.
    let inner_ctx = ctx.clone().with_last_answer(None);

    if !has_semi {
        let substituted = substitute_identifiers(trimmed, &env);
        if substituted == trimmed {
            return None;
        }
        let outcome = evaluate_with_context(&substituted, catalog, &inner_ctx);
        if let CalcOutcome::Card(mut card) = outcome {
            card.expression = trimmed.to_string();
            return Some(CalcOutcome::Card(card));
        }
        return None;
    }

    let segments: Vec<&str> = trimmed
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if segments.len() < 2 {
        return None;
    }

    let mut last_outcome: Option<CalcOutcome> = None;
    for (idx, seg) in segments.iter().enumerate() {
        let is_last = idx + 1 == segments.len();
        if let Some((lhs, rhs)) = seg.split_once('=') {
            let var_name = lhs.trim();
            if is_valid_var_name(var_name) && !rhs.trim().starts_with('=') {
                let expr_sub = substitute_identifiers(rhs.trim(), &env);
                if let Ok(direct_val) = expr_sub.trim().replace(',', "").parse::<f64>() {
                    if direct_val.is_finite() {
                        let num_token = Formatter::copy_text(direct_val);
                        if is_last {
                            last_outcome = Some(CalcOutcome::Card(CalcResult::new(
                                trimmed.to_string(),
                                Payload::Value {
                                    display: Formatter::grouped(&num_token),
                                    copy_text: num_token.clone(),
                                },
                            )));
                        }
                        env.retain(|(k, _)| !k.eq_ignore_ascii_case(var_name));
                        env.push((var_name.to_ascii_lowercase(), num_token));
                        continue;
                    }
                }
                let val_outcome = evaluate_with_context(&expr_sub, catalog, &inner_ctx);
                if let CalcOutcome::Card(card) = val_outcome {
                    if let Payload::Value { ref copy_text, .. } = card.payload {
                        // Extract numeric portion for arithmetic reuse.
                        let num_token = copy_text
                            .split_whitespace()
                            .next()
                            .unwrap_or(copy_text.as_str())
                            .replace(',', "");
                        if num_token.parse::<f64>().is_ok_and(|v| v.is_finite()) {
                            env.retain(|(k, _)| !k.eq_ignore_ascii_case(var_name));
                            env.push((var_name.to_ascii_lowercase(), num_token));
                            if is_last {
                                last_outcome = Some(CalcOutcome::Card(card));
                            }
                            continue;
                        }
                    }
                }
                return None;
            }
        }
        let expr_sub = substitute_identifiers(seg, &env);
        let outcome = evaluate_with_context(&expr_sub, catalog, &inner_ctx);
        if is_last {
            if let CalcOutcome::Card(mut card) = outcome {
                card.expression = trimmed.to_string();
                last_outcome = Some(CalcOutcome::Card(card));
            }
        }
    }
    last_outcome
}

fn is_valid_var_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn contains_word_ci(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let needle_bytes = needle.as_bytes();
    let n = needle_bytes.len();
    if bytes.len() < n {
        return false;
    }
    for i in 0..=bytes.len() - n {
        if bytes[i..i + n].eq_ignore_ascii_case(needle_bytes) {
            let left_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let right_ok = i + n == bytes.len()
                || !(bytes[i + n].is_ascii_alphanumeric() || bytes[i + n] == b'_');
            if left_ok && right_ok {
                return true;
            }
        }
    }
    false
}

fn substitute_identifiers(expr: &str, env: &[(String, String)]) -> String {
    if env.is_empty() {
        return expr.to_string();
    }
    let mut out = String::with_capacity(expr.len());
    let chars: Vec<char> = expr.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_alphabetic() || chars[i] == '_' {
            let start = i;
            i += 1;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            if let Some((_, val)) = env.iter().find(|(k, _)| k.eq_ignore_ascii_case(&ident)) {
                out.push('(');
                out.push_str(val);
                out.push(')');
            } else {
                out.push_str(&ident);
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// Swap source and target units in a conversion query (`100 USD to INR` -> `100 INR to USD`,
/// `5 km in miles` -> `5 miles in km`, `72 F -> C` -> `72 C -> F`).
pub fn swap_units_query(query: &str) -> Option<String> {
    let trimmed = query.trim();
    let lower = trimmed.to_ascii_lowercase();
    for sep in [" into ", " to ", " in ", " as ", " -> "] {
        if let Some(pos) = lower.rfind(sep) {
            let lhs = trimmed[..pos].trim();
            let rhs = trimmed[pos + sep.len()..].trim();
            if lhs.is_empty() || rhs.is_empty() {
                continue;
            }
            // Split leading numeric expression from source unit (e.g. `100 USD` or `$100`).
            let bytes = lhs.as_bytes();
            let mut split_at = 0usize;
            while split_at < bytes.len()
                && (bytes[split_at].is_ascii_digit()
                    || matches!(bytes[split_at], b'.' | b',' | b'-' | b'+'))
            {
                split_at += 1;
            }
            if split_at > 0 && split_at < lhs.len() {
                let amount = lhs[..split_at].trim();
                let from_unit = lhs[split_at..].trim();
                if !from_unit.is_empty() {
                    return Some(format!("{amount} {rhs}{sep}{from_unit}"));
                }
            }
        }
    }
    None
}

/// The query without its question mark, as upstream's `CalcEngine.withoutQuestionMark`.
#[inline]
fn without_question_mark(text: &str) -> &str {
    let t = text.trim();
    match t.strip_suffix('?') {
        Some(stripped) => stripped.trim(),
        None => t,
    }
}

#[cfg(test)]
mod swiss_army_tests {
    use std::sync::Arc;

    use jiff::tz::TimeZone;
    use jiff::Timestamp;

    use super::*;
    use crate::catalog::FullCatalog;
    use crate::context::ExchangeRates;

    fn full_ctx() -> CalcContext {
        let ts: Timestamp = "2026-11-22T15:39:00Z".parse().unwrap();
        let tz = TimeZone::get("Asia/Kolkata").unwrap();
        let mut rates = ExchangeRates::bundled();
        rates.per_usd.insert("USD".into(), 1.0);
        rates.per_usd.insert("EUR".into(), 0.92);
        rates.per_usd.insert("GBP".into(), 0.79);
        rates.per_usd.insert("INR".into(), 86.5);
        rates.per_usd.insert("JPY".into(), 157.0);
        rates.per_usd.insert("BTC".into(), 0.00001);
        CalcContext::fixed(ts, tz).with_rates(Some(Arc::new(rates)))
    }

    fn eval_disp(q: &str) -> String {
        let out = evaluate_with_context(q, &FullCatalog, &full_ctx());
        out.display()
            .unwrap_or_else(|| panic!("expected card for query `{q}`, got {out:?}"))
            .to_string()
    }

    #[test]
    fn inline_variables_ans_color_transforms_and_unit_swapping() {
        let ctx = full_ctx();

        assert_eq!(
            evaluate_with_context("x = 42; x * 2", &FullCatalog, &ctx).display(),
            Some("84")
        );
        assert_eq!(
            evaluate_with_context("price = 100; tax = 1.18; price * tax", &FullCatalog, &ctx)
                .display(),
            Some("118")
        );

        let ctx_ans = ctx.clone().with_last_answer(Some(250.0));
        assert_eq!(
            evaluate_with_context("ans * 2 + 10", &FullCatalog, &ctx_ans).display(),
            Some("510")
        );

        let lightened = evaluate_with_context("lighten(#ff0000, 20%)", &FullCatalog, &ctx);
        assert!(
            lightened.display().is_some(),
            "lighten should produce output"
        );
        assert!(lightened.card().and_then(|c| c.color_swatch).is_some());

        let mixed = evaluate_with_context("mix(#ff0000, #0000ff) as hex", &FullCatalog, &ctx);
        assert_eq!(mixed.display(), Some("#800080"));

        let inverted = evaluate_with_context("invert(#000000) as hex", &FullCatalog, &ctx);
        assert_eq!(inverted.display(), Some("#FFFFFF"));

        assert_eq!(
            swap_units_query("100 USD to INR").as_deref(),
            Some("100 INR to USD")
        );
        assert_eq!(
            swap_units_query("5 km in miles").as_deref(),
            Some("5 miles in km")
        );
    }

    #[test]
    fn contains_word_ci_does_not_panic_on_multibyte_utf8_with_last_answer() {
        let ctx_ans = CalcContext::live().with_last_answer(Some(10.0));
        assert_eq!(
            evaluate_with_context("2 × 3", &FullCatalog, &ctx_ans).display(),
            Some("6")
        );
        assert_eq!(
            evaluate_with_context("ans × 3", &FullCatalog, &ctx_ans).display(),
            Some("30")
        );
    }

    #[test]
    fn swiss_army_knife_end_to_end_benchmark() {
        // Core arithmetic, percentages, tips, VAT, splits, finance
        assert_eq!(eval_disp("52% of 900"), "468");
        assert_eq!(eval_disp("20% off 80"), "64");
        assert_eq!(eval_disp("20% vat in 120"), "20");
        assert_eq!(eval_disp("25% off $60 split 3"), "15.00 USD");
        assert_eq!(eval_disp("15% decrease from 813"), "691.05");
        assert_eq!(eval_disp("what is 15% of 240?"), "36");
        assert_eq!(eval_disp("750 m as % of 3 km"), "25%");
        assert_eq!(eval_disp("1/8 is what %"), "12.5%");

        // Units, compound math, heights, specialized units
        assert_eq!(eval_disp("10ft in m"), "3.048 m");
        assert_eq!(eval_disp("6'2\" to m"), "1.8796 m");
        assert_eq!(eval_disp("23C to F"), "73.4 °F");
        assert_eq!(eval_disp("3 kg * 2 m"), "6 kg·m");
        assert_eq!(eval_disp("100 months in years and months"), "8 yr 4 mo");
        assert_eq!(eval_disp("1 fortnight in days"), "14 days");
        assert_eq!(eval_disp("1 chain in yards"), "22 yd");
        assert_eq!(eval_disp("491.67 rankine in celsius"), "0 °C");
        assert_eq!(eval_disp("30 dBm in watts"), "1 W");
        assert!(eval_disp("1 L/s in gpm").starts_with("15.8503"));
        assert_eq!(eval_disp("1 nibble in bits"), "4 bit");
        assert_eq!(eval_disp("55h in workdays"), "6.875 workdays");

        // Physics, transfer time, pace, pitch, chemistry, CSS/PPI, cooking, text
        assert_eq!(eval_disp("speed of light in km/s"), "299,792.458 km/s");
        assert!(eval_disp("1 astronomical unit / speed of light in minutes").starts_with("8.3167"));
        assert_eq!(
            eval_disp("transfer 1 TB at 100 Mbps"),
            "22 hours 13 min 20 s"
        );
        assert_eq!(eval_disp("5:00 min/km in km/h"), "12 km/h");
        assert!(eval_disp("13:24 min/mile in mph").starts_with("4.4776"));
        assert!(eval_disp("c4 to hz").starts_with("261.6255"));
        assert_eq!(eval_disp("molar mass of C6H12O6"), "180.156 g/mol");
        assert_eq!(eval_disp("2rem in px"), "32px");
        assert_eq!(eval_disp("32px in rem"), "2rem");
        assert_eq!(eval_disp("2 inches in px at 72 ppi"), "144px");
        assert_eq!(eval_disp("1920x1080 aspect ratio"), "16:9");
        assert!(eval_disp("1 cup flour in grams").starts_with("140.29"));
        assert_eq!(
            eval_disp(r#"first 10 characters of "hello world""#),
            "hello worl"
        );
        assert_eq!(eval_disp(r#"length of "hello world""#), "11");
        assert_eq!(eval_disp(r#"words in "one two three""#), "3");

        // Bases, fractions, rounding, lists with units
        assert_eq!(eval_disp("1.75 as improper"), "7/4");
        assert_eq!(eval_disp("7/4 as mixed"), "1 ¾");
        assert_eq!(eval_disp("3.14159 to nearest hundredth"), "3.14");
        assert_eq!(eval_disp("255 to base 7"), "513");
        assert_eq!(eval_disp("0xff"), "255");
        assert_eq!(eval_disp("1 << 10"), "1,024");
        assert_eq!(eval_disp("max(2 hours 30 min, 200 min)"), "3.333333333 hr");

        // Currency, crypto, minor units
        assert_eq!(eval_disp("100 usd in inr"), "8,650.00 INR");
        assert_eq!(eval_disp("0.5 btc in usd"), "50,000.00 USD");
        assert_eq!(eval_disp("$12 in cents"), "1,200 cents");
        assert_eq!(eval_disp("100 usd + 92 eur in gbp"), "158.00 GBP");

        // Dates, workdays, weeks, timestamps, world clocks, time zones
        assert_eq!(eval_disp("now"), "9:09 PM");
        assert_eq!(eval_disp("today"), "November 22, 2026");
        assert_eq!(eval_disp("tomorrow"), "November 23, 2026");
        assert_eq!(eval_disp("monday in 3 weeks"), "Monday, December 14, 2026");
        assert_eq!(eval_disp("35 days ago"), "October 18, 2026");
        assert_eq!(eval_disp("days until 25 Dec"), "33 days");
        assert_eq!(eval_disp("workhours in 2026"), "2,088 hours");
        assert_eq!(eval_disp("week 44 2026"), "Oct 26 – Nov 1, 2026");
        assert_eq!(eval_disp("10pm to 2am"), "4 hours");
        assert_eq!(eval_disp("145 mins to timespan"), "2 hours 25 min");
        assert_eq!(eval_disp("from 1700000000 to 1700003600"), "1 hour");
        assert_eq!(
            eval_disp("2024-03-15T14:30:00Z"),
            "2024-03-15T20:00:00+05:30"
        );
        assert_eq!(eval_disp("time in tokyo"), "12:39 AM");
        assert_eq!(eval_disp("5pm ldn in sf"), "9:00 AM");
        assert_eq!(eval_disp("4:00 PT in UTC"), "12:00 PM");
        assert_eq!(eval_disp("time diff Paris"), "-4.5 hours");
        assert_eq!(eval_disp("time in brisbane + 4 hours"), "5:39 AM");
        assert_eq!(eval_disp("time in JFK"), "10:39 AM");
        assert_eq!(eval_disp("time in São Paulo"), "12:39 PM");

        // Colors + live RGBA swatch
        let col = evaluate_with_context("#12F999 as rgb", &FullCatalog, &full_ctx());
        assert_eq!(col.display(), Some("rgb(18, 249, 153)"));
        assert_eq!(col.card().unwrap().color_swatch, Some([18, 249, 153, 255]));
        assert!(eval_disp("#12F999 as oklch").starts_with("oklch(0.86"));
        assert_eq!(eval_disp("tomato at 50%"), "#FF634780");
    }

    #[test]
    fn raycast_100_query_differential_audit() {
        let ctx = full_ctx();
        let queries = [
            "days till 29 nov",
            "days until 29 nov",
            "days until friday",
            "days till friday",
            "hours until 6pm",
            "minutes till 11:30pm",
            "Dec 25 - Nov 23",
            "2026-12-25 - 2026-11-23",
            "2026-12-25 - today",
            "today + 100 days",
            "2 weeks from friday",
            "3 months from today",
            "day of year",
            "days in Q1",
            "days in Q2 2026",
            "moon phase",
            "years since 1998",
            "days since 1998-05-14",
            "distance from Paris to Tokyo",
            "distance between London and New York",
            "distance from London to New York in miles",
            "half of 50",
            "5 multiplied by 3",
            "2 raised to 10",
            "2 to the power of 10",
            "100 rounded to nearest 5",
            "123.456 rounded to 2 decimal places",
            "50 + 20%",
            "50 - 20%",
            "50 is what % of 200",
            "50 / 200 as %",
            "$100 split 4 people",
            "$100 split between 4",
            "$100 + 18% gst",
            "$10000 at 7% for 5 years",
            "100f in c",
            "100c to f",
            "0c in f",
            "-40c to f",
            "180cm in ft",
            "180 cm to feet and inches",
            "6ft 2in in cm",
            "5 ft 10 in to cm",
            "5kg to lbs",
            "150 lbs in kg",
            "1 gal in l",
            "1 oz in g",
            "1 tbsp in ml",
            "1 tsp in ml",
            "1 acre in sqm",
            "1 hectare in acres",
            "100 sqm in sqft",
            "1000 sqft in sqm",
            "100 kw in hp",
            "1 bar in psi",
            "1 atm in kpa",
            "1 knot in km/h",
            "30 mpg in l/100km",
            "8 l/100km in mpg",
            "500 kcal in kj",
            "180 deg in rad",
            "1 gb in mb",
            "1 gib in mb",
            "1 tb in gib",
            "10k inr in usd",
            "100$ in inr",
            "usd to inr",
            "btc to usd",
            "0b11110000 to hex",
            "0o755 to dec",
            "0xFF to bin",
            "0xFF xor 0x0F",
            "100 mod 7",
            "10!",
            "gcd(48, 18)",
            "gcf(48, 18)",
            "lcm(12, 18)",
            "cot(45 deg)",
            "csc(30 deg)",
            "sinh(1)",
            "acos(0.5)",
            "avg(10, 20, 30)",
            "mean(10, 20, 30)",
            "sum(1, 2, 3, 4)",
            "median(1, 5, 9)",
            "sqrt(144)",
            "cbrt(27)",
            "log2(1024)",
            "log10(1000)",
            "time tokyo",
            "tokyo time",
            "5pm in tokyo",
            "5pm ist in est",
            "9am pst in ist",
            "time diff tokyo london",
            "now + 3 hours",
            "now - 30 min",
            "tomorrow + 5 days",
        ];

        let mut missing = Vec::new();
        for q in queries {
            let out = evaluate_with_context(q, &FullCatalog, &ctx);
            if out.display().is_none() {
                missing.push(format!("{q} => {out:?}"));
            }
        }
        if !missing.is_empty() {
            panic!(
                "Missing {}/{} Raycast-supported queries:\n  {}",
                missing.len(),
                queries.len(),
                missing.join("\n  ")
            );
        }
    }
}
