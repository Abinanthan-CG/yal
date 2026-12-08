//! Shared crate-internal macros, pattern matching, and parsing helpers.

use crate::catalog::Catalog;
use crate::parser::Parser;
use crate::result::{CalcResult, Payload};
use crate::token::{Operator, Token};
use crate::value::{ParseError, UnsupportedArea, Value};

/// Every integer up to 2^53 is exactly representable as a double.
pub(crate) const MAX_EXACT_INTEGER: f64 = 9_007_199_254_740_992.0;

/// Compact zero-allocation match over whitespace-separated string literals.
macro_rules! matches_words {
    ($val:expr; $($w:literal)+) => {
        matches!($val, $($w)|+)
    };
}

/// Compact `match` arm table returning `Option<_>`.
macro_rules! match_map {
    ($v:expr; $($($k:literal)|+ => $val:expr),* $(,)?) => {
        match $v {
            $($($k)|+ => Some($val),)*
            _ => None,
        }
    };
}

/// Compact static `&[(K, V)]` table from `key => val` pairs.
macro_rules! pairs {
    ($($k:literal => $v:expr),* $(,)?) => {
        &[$(($k, $v)),*]
    };
}

/// Build a `&'static [Pat]` token pattern from `_`, `%`, `^`, `/`, or word literals.
macro_rules! pat {
    (@one _) => { $crate::helpers::Pat::Hole };
    (@one %) => { $crate::helpers::Pat::Op($crate::token::Operator::Percent) };
    (@one ^) => { $crate::helpers::Pat::Op($crate::token::Operator::Power) };
    (@one /) => { $crate::helpers::Pat::Op($crate::token::Operator::Divide) };
    (@one $w:literal) => { $crate::helpers::Pat::Word($w) };
    ($($tok:tt)+) => { &[$(pat!(@one $tok)),+] };
}

/// A static token-pattern element for zero-allocation phrase matching.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pat {
    Hole,
    Word(&'static str),
    Op(Operator),
}

impl Pat {
    pub(crate) fn matches(self, token: &Token) -> bool {
        match self {
            Self::Hole => false,
            Self::Word(w) => token.is_ident(w),
            Self::Op(op) => matches!(token, Token::Op(t) if *t == op),
        }
    }
}

/// Zero-allocation counterpart to `token::operands_of` for static `&[Pat]` slices.
pub(crate) fn operands_of_pat(tokens: &[Token], pattern: &[Pat]) -> Option<Vec<Vec<Token>>> {
    let mut operands: Vec<Vec<Token>> = Vec::new();
    let mut cursor = 0usize;
    for (index, &part) in pattern.iter().enumerate() {
        if part != Pat::Hole {
            if cursor >= tokens.len() || !part.matches(&tokens[cursor]) {
                return None;
            }
            cursor += 1;
            continue;
        }
        let mut end = tokens.len();
        if index + 1 < pattern.len() {
            let next = pattern[index + 1];
            if next == Pat::Hole {
                return None;
            }
            let found = if cursor < tokens.len() {
                tokens
                    .iter()
                    .skip(cursor + 1)
                    .position(|token| next.matches(token))
                    .map(|offset| offset + cursor + 1)
            } else {
                None
            };
            end = found?;
        }
        if end <= cursor {
            return None;
        }
        operands.push(tokens[cursor..end].to_vec());
        cursor = end;
    }
    if cursor == tokens.len() {
        Some(operands)
    } else {
        None
    }
}

/// First static pattern in `patterns` that matches `tokens`.
pub(crate) fn first_pat_match(tokens: &[Token], patterns: &[&[Pat]]) -> Option<Vec<Vec<Token>>> {
    patterns.iter().find_map(|p| operands_of_pat(tokens, p))
}

/// Parse a run of tokens into a non-boolean `Value`.
pub(crate) fn value_of(
    tokens: &[Token],
    catalog: &dyn Catalog,
) -> Result<Option<Value>, UnsupportedArea> {
    let mut parser = Parser::new(tokens);
    match parser.parse(catalog) {
        Ok(value) if !value.is_boolean => Ok(Some(value)),
        Ok(_) => Ok(None),
        Err(ParseError::NotACalculation) => Ok(None),
        Err(ParseError::Unsupported(area)) => Err(area),
    }
}

/// Parse a run of tokens into a plain non-boolean scalar `f64`.
pub(crate) fn scalar_of(tokens: &[Token], catalog: &dyn Catalog) -> Option<f64> {
    let mut parser = Parser::new(tokens);
    match parser.parse(catalog) {
        Ok(value) if !value.is_boolean && value.is_scalar() => Some(value.effective()),
        _ => None,
    }
}

/// Payload of a value keeping its currency or measurement unit.
pub(crate) fn amount_payload(amount: &Value, scaled: f64) -> Payload {
    match (amount.currency, amount.unit) {
        (Some(currency), _) => Payload::money(scaled, currency.code),
        (None, Some(unit)) => Payload::measured(scaled, &unit),
        (None, None) => Payload::number(scaled),
    }
}

/// Payload of a value keeping currency (or falling back to plain number).
pub(crate) fn money_or_number_payload(amount: &Value) -> Payload {
    match amount.currency {
        Some(currency) => Payload::money(amount.amount, currency.code),
        None => Payload::number(amount.amount),
    }
}

/// Wrap two token slices as `(left) op (right)`.
pub(crate) fn wrap_binary(left: &[Token], op: Operator, right: &[Token]) -> Vec<Token> {
    let mut out = Vec::with_capacity(left.len() + right.len() + 5);
    out.push(Token::Op(Operator::Open));
    out.extend_from_slice(left);
    out.push(Token::Op(Operator::Close));
    out.push(Token::Op(op));
    out.push(Token::Op(Operator::Open));
    out.extend_from_slice(right);
    out.push(Token::Op(Operator::Close));
    out
}

pub(crate) fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

pub(crate) fn exact_integer(value: f64, limit: f64) -> Option<i64> {
    if value.round() != value || value.abs() >= limit {
        return None;
    }
    Some(value as i64)
}

pub(crate) fn parse_finite_f64(s: &str) -> Option<f64> {
    let v = s.trim().parse::<f64>().ok()?;
    v.is_finite().then_some(v)
}

pub(crate) fn finite_unit_card(
    expr: impl Into<String>,
    src: &str,
    tgt: &str,
    value: f64,
    sym: &str,
    spaced: bool,
) -> Option<CalcResult> {
    value.is_finite().then(|| {
        CalcResult::with_badges(
            expr.into(),
            src,
            tgt,
            Payload::unit_value(value, sym, spaced),
        )
    })
}

pub(crate) fn collapse_ws_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        for ch in word.chars() {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

pub(crate) fn fold_ascii(s: &str, map_eszett: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        for ch in word.chars() {
            let mapped = match ch {
                'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'Á' | 'À' | 'Â' | 'Ä' | 'Ã' | 'Å' => {
                    'a'
                }
                'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => 'e',
                'í' | 'ì' | 'î' | 'ï' | 'Í' | 'Ì' | 'Î' | 'Ï' => 'i',
                'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' | 'Ó' | 'Ò' | 'Ô' | 'Ö' | 'Õ' | 'Ø' => {
                    'o'
                }
                'ú' | 'ù' | 'û' | 'ü' | 'Ú' | 'Ù' | 'Û' | 'Ü' => 'u',
                'ñ' | 'Ñ' => 'n',
                'ç' | 'Ç' => 'c',
                'ß' if map_eszett => 's',
                other => other.to_ascii_lowercase(),
            };
            out.push(mapped);
        }
    }
    out
}

pub(crate) struct StackStr<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackStr<N> {
    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

#[inline]
pub(crate) fn stack_lower<const N: usize>(s: &str) -> Option<StackStr<N>> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > N {
        return None;
    }
    let mut buf = [0u8; N];
    for (i, &b) in bytes.iter().enumerate() {
        if b >= 0x80 {
            return None;
        }
        buf[i] = b.to_ascii_lowercase();
    }
    Some(StackStr {
        buf,
        len: bytes.len(),
    })
}

pub(crate) fn split_attached_qty(s: &str, allow_commas: bool) -> Option<(f64, &str)> {
    let idx = s.find(|c: char| {
        !c.is_ascii_digit() && c != '.' && c != '-' && (!allow_commas || c != ',')
    })?;
    if idx == 0 {
        return None;
    }
    let prefix = &s[..idx];
    let val = if allow_commas && prefix.contains(',') {
        parse_finite_f64(&prefix.replace(',', ""))?
    } else {
        parse_finite_f64(prefix)?
    };
    let unit = if allow_commas {
        s[idx..].trim()
    } else {
        &s[idx..]
    };
    if unit.is_empty() {
        None
    } else {
        Some((val, unit))
    }
}

pub(crate) fn time_unit_seconds(u: &str, allow_weeks: bool) -> Option<f64> {
    match u {
        "s" | "sec" | "secs" | "second" | "seconds" => Some(1.0),
        "m" | "min" | "mins" | "minute" | "minutes" => Some(60.0),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(3600.0),
        "d" | "day" | "days" => Some(86_400.0),
        "w" | "wk" | "wks" | "week" | "weeks" if allow_weeks => Some(604_800.0),
        _ => None,
    }
}

pub(crate) fn plural(n: i64, singular: &str, plural_word: &str) -> String {
    format!("{n} {}", if n.abs() == 1 { singular } else { plural_word })
}
