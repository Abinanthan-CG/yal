//! The percentage phrasings the plain arithmetic misses: `15% tip on 42`,
//! `20% off 100`, `50 as % of 200`, `30 is 20% what is 40`.
//!
//! Mirrors upstream `CalcPercent.swift`.
//!
//! The rules, in upstream's own order:
//!
//! - **A word between the percentage and of, on or off only names it.** So
//!   `20% discount off 100` is `20% off 100` - except `tip`, which has a
//!   meaning of its own, and so do `tax in`, `vat in` and `gst in`, which are
//!   the tax already inside a price.
//! - **A tip is the tip on its own**; a tax is added to the amount; a
//!   discount is taken off it.
//! - **The card labels the answer** - `Tip`, `Discounted`, `Total`,
//!   `Increased`, `Result`, `Percentage`, `Percent Change`, `Proportion`,
//!   `Ratio` - instead of a generic one.
//!
//! The order the phrases are tried in is upstream's: an amount scaled by a
//! percentage first, then the rule of three, then a trailing tax, then the
//! percentages, then the rule of three that answers a percentage, and last
//! the ratio.

use crate::catalog::Catalog;
use crate::formatter::Formatter;
use crate::helpers::{
    amount_payload, gcd_u64, operands_of_pat, scalar_of, value_of, wrap_binary, Pat,
};
use crate::result::{CalcResult, Payload};
use crate::token::{Operator, Token};
use crate::value::{UnsupportedArea, Value};

/// The words that name a percentage without changing it: `20% discount off 100`
/// is `20% off 100`.
const KEPT_WORDS: [&str; 11] = [
    "tip", "of", "on", "off", "is", "what", "with", "change", "increase", "decrease", "after",
];

/// The words that name a tax.
const TAX_WORDS: [&str; 3] = ["tax", "vat", "gst"];

/// The relations a comment word may stand between.
const RELATIONS: [&str; 4] = ["of", "on", "off", "in"];

/// The card of a percentage query.
///
/// Upstream answers `nil` when the query is not a percentage query.
pub fn evaluate(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let tokens = without_comment(tokens, catalog);
    if let Some(result) = adjusted(&tokens, query, catalog)? {
        return Ok(Some(result));
    }
    if let Some(result) = rule_of_three_amount(&tokens, query, catalog)? {
        return Ok(Some(result));
    }
    if let Some(result) = with_tax(&tokens, query, catalog)? {
        return Ok(Some(result));
    }
    if let Some(result) = percentage(&tokens, query, catalog)? {
        return Ok(Some(result));
    }
    if let Some(result) = rule_of_three_percentage(&tokens, query, catalog)? {
        return Ok(Some(result));
    }
    parse_ratio(&tokens, query, catalog)
}

/// Removes the words that only name a percentage.
///
/// `20% discount off 100` is `20% off 100`, and `20% sales tax on 100` is
/// `20% tax on 100`. The words with a meaning of their own are kept: `tip`,
/// and a tax that is `in` a price. A word the catalog names as a unit or a
/// currency is kept as well, so a unit is never mistaken for a comment.
fn without_comment(tokens: &[Token], catalog: &dyn Catalog) -> Vec<Token> {
    let mut tokens = tokens.to_vec();
    // "sales tax" is one name: the "sales" is the comment.
    if let Some(sales) = tokens.iter().position(|token| token.is_ident("sales")) {
        if tokens.get(sales + 1).is_some_and(|t| t.is_ident("tax")) {
            tokens.remove(sales);
        }
    }
    let Some(index) = tokens
        .iter()
        .position(|token| *token == Token::Op(Operator::Percent))
    else {
        return tokens;
    };
    if index + 2 >= tokens.len() {
        return tokens;
    }
    let Token::Ident(ref name) = tokens[index + 1] else {
        return tokens;
    };
    if KEPT_WORDS.contains(&name.as_str())
        || catalog.unit(name).is_some()
        || catalog.currency(name).is_some()
    {
        return tokens;
    }
    let relation = &tokens[index + 2];
    if TAX_WORDS.contains(&name.as_str()) && relation.is_ident("in") {
        return tokens;
    }
    if !RELATIONS.iter().any(|text| relation.is_ident(text)) {
        return tokens;
    }
    tokens.remove(index + 1);
    tokens
}

/// An amount scaled by a percentage.
struct Adjustment {
    /// The shape the query has to have.
    pattern: &'static [Pat],
    /// The label the card carries.
    badge: &'static str,
    /// Which of the two operands is the amount.
    amount_index: usize,
    /// What the percentage does to the amount.
    factor: fn(f64) -> f64,
}

macro_rules! adjustments {
    ($([$($tok:tt)+] => $badge:literal, $idx:expr, $factor:expr;)*) => {
        &[$(Adjustment {
            pattern: pat![$($tok)+],
            badge: $badge,
            amount_index: $idx,
            factor: $factor,
        }),*]
    };
}

/// The adjustments, in upstream's order.
const ADJUSTMENTS: &[Adjustment] = adjustments! {
    [_ % "tip" "on" _] => "Tip", 1, |p| p / 100.0;
    [_ % "tip" "of" _] => "Tip", 1, |p| p / 100.0;
    [_ % "off" _] => "Discounted", 1, |p| 1.0 - p / 100.0;
    [_ % "decrease" "from" _] => "Discounted", 1, |p| 1.0 - p / 100.0;
    [_ % "increase" "from" _] => "Increased", 1, |p| 1.0 + p / 100.0;
    [_ % "off" "of" _] => "Discounted", 1, |p| 1.0 - p / 100.0;
    ["take" _ % "off" _] => "Discounted", 1, |p| 1.0 - p / 100.0;
    [_ % "of" _] => "Result", 1, |p| p / 100.0;
    [_ % "from" _] => "Result", 1, |p| p / 100.0;
    [_ % "on" _] => "Increased", 1, |p| 1.0 + p / 100.0;
    [_ "is" _ % "of" "what"] => "Total", 0, |p| 100.0 / p;
    [_ "is" _ % "off" "what"] => "Total", 0, |p| 1.0 / (1.0 - p / 100.0);
    [_ "is" _ % "on" "what"] => "Total", 0, |p| 1.0 / (1.0 + p / 100.0);
    [_ % "of" "what" "is" _] => "Total", 1, |p| 100.0 / p;
    [_ % "off" "what" "is" _] => "Total", 1, |p| 1.0 / (1.0 - p / 100.0);
    [_ % "on" "what" "is" _] => "Total", 1, |p| 1.0 / (1.0 + p / 100.0);
    // The tax already inside a price: `20% vat in 120` is 20.
    [_ % "tax" "in" _] => "Tax", 1, |p| p / (100.0 + p);
    [_ % "vat" "in" _] => "Tax", 1, |p| p / (100.0 + p);
    [_ % "gst" "in" _] => "Tax", 1, |p| p / (100.0 + p);
};
/// The card of a query whose amount is scaled by a percentage.
fn adjusted(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let Some((value, badge)) = adjusted_value(tokens, catalog)? else {
        return Ok(None);
    };
    Ok(Some(CalcResult::phrase(
        query,
        amount_payload(&value, value.amount),
        badge,
    )))
}

/// The amount of a discount, tip or markup phrase, unrounded.
///
/// Upstream's `CalcPercent.amount`, for a caller that shares it out.
pub fn amount(tokens: &[Token], catalog: &dyn Catalog) -> Result<Option<Value>, UnsupportedArea> {
    let tokens = without_comment(tokens, catalog);
    Ok(adjusted_value(&tokens, catalog)?.map(|(value, _)| value))
}

/// The scaled amount of a discount, tip or markup phrase, and the badge it earns.
fn adjusted_value(
    tokens: &[Token],
    catalog: &dyn Catalog,
) -> Result<Option<(Value, &'static str)>, UnsupportedArea> {
    for adjustment in ADJUSTMENTS {
        let Some(parts) = operands_of_pat(tokens, adjustment.pattern) else {
            continue;
        };
        if parts.len() <= adjustment.amount_index {
            continue;
        }
        let Some(amount) = value_of(&parts[adjustment.amount_index], catalog)? else {
            continue;
        };
        if amount.is_percent {
            continue;
        }
        let Some(percentage) = scalar_of(&parts[1 - adjustment.amount_index], catalog) else {
            continue;
        };
        let scaled = amount.amount * (adjustment.factor)(percentage);
        if !scaled.is_finite() {
            continue;
        }
        let mut value = amount;
        value.amount = scaled;
        value.is_percent = false;
        return Ok(Some((value, adjustment.badge)));
    }
    Ok(None)
}

/// The card of a query that ends in a tax: `100 + 10% tax` is 110.
fn with_tax(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    if tokens.len() < 4 {
        return Ok(None);
    }
    let Some(Token::Ident(name)) = tokens.last() else {
        return Ok(None);
    };
    if !TAX_WORDS.contains(&name.as_str()) {
        return Ok(None);
    }
    if tokens[tokens.len() - 2] != Token::Op(Operator::Percent) {
        return Ok(None);
    }
    let Some(value) = value_of(&tokens[..tokens.len() - 1], catalog)? else {
        return Ok(None);
    };
    if value.is_percent {
        return Ok(None);
    }
    Ok(Some(CalcResult::phrase(
        query,
        amount_payload(&value, value.amount),
        "Total",
    )))
}

/// A percentage of, between or as.
struct Ratio {
    /// The shape the query has to have.
    pattern: &'static [Pat],
    /// The label the card carries.
    badge: &'static str,
    /// What the two parts make.
    kind: RatioKind,
}

/// What a ratio pattern makes of its two parts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RatioKind {
    /// The first part's share of the second.
    Share,
    /// What is left of the whole once the first part is taken off it.
    Discounted,
    /// What the first part is of the second, more than the whole.
    MarkedUp,
    /// The second part's share of the first, less the whole.
    ChangeOf,
    /// The first part's share of the two together.
    Together,
    /// What adding the second part grew the first by.
    Growth,
    /// The first part, read as a percentage of itself.
    Scalar,
}

macro_rules! ratios {
    ($([$($tok:tt)+] => $badge:literal, $kind:ident;)*) => {
        &[$(Ratio {
            pattern: pat![$($tok)+],
            badge: $badge,
            kind: RatioKind::$kind,
        }),*]
    };
}

/// The ratio patterns, in upstream's order.
const RATIOS: &[Ratio] = ratios! {
    [_ "as" % "of" _] => "Percentage", Share;
    [_ "as" "a" % "of" _] => "Percentage", Share;
    [_ "is" "what" % "of" _] => "Percentage", Share;
    [_ "is" "what" % "off" _] => "Percent Change", Discounted;
    [_ "is" "what" % "on" _] => "Percent Change", MarkedUp;
    [_ "to" _ "is" "what" %] => "Percent Change", ChangeOf;
    [_ "to" _ "as" %] => "Percent Change", ChangeOf;
    ["what" % "is" _ "of" _] => "Percentage", Share;
    [_ "is" % "of" _] => "Percentage", Share;
    [_ "is" "what" % _] => "Percentage", Share;
    [_ "as" % _] => "Percentage", Share;
    [_ "is" "what" % "with" _] => "Percentage", Together;
    [_ "as" % "with" _] => "Percentage", Together;
    [_ "out" "of" _] => "Percentage", Share;
    [_ "as" "discount" "off" _] => "Percent Change", Discounted;
    [_ "is" "what" "discount" "off" _] => "Percent Change", Discounted;
    [% "change" "from" _ "to" _] => "Percent Change", ChangeOf;
    [% "increase" "from" _ "to" _] => "Percent Change", ChangeOf;
    [% "decrease" "from" _ "to" _] => "Percent Change", ChangeOf;
    ["what" % "change" "is" _ "to" _] => "Percent Change", ChangeOf;
    [_ "as" % "after" "adding" _] => "Percent Change", Growth;
    [_ "as" % "after" _] => "Percent Change", Growth;
    [_ "is" "what" % "after" "adding" _] => "Percent Change", Growth;
    [_ "is" "what" % "after" _] => "Percent Change", Growth;
    [_ "as" %] => "Percentage", Scalar;
    [_ "is" "what" %] => "Percentage", Scalar;
};
/// The card of a query that answers a percentage.
fn percentage(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    for ratio in RATIOS {
        let Some(parts) = operands_of_pat(tokens, ratio.pattern) else {
            continue;
        };
        let Some(value) = ratio_value(ratio, &parts, catalog) else {
            continue;
        };
        if !value.is_finite() {
            continue;
        }
        return Ok(Some(CalcResult::phrase(
            query,
            Payload::percentage(value),
            ratio.badge,
        )));
    }
    Ok(None)
}

/// What a ratio pattern makes of its two parts.
fn ratio_value(ratio: &Ratio, parts: &[Vec<Token>], catalog: &dyn Catalog) -> Option<f64> {
    // `0.125 as %` has only one part: the number itself, read as a percentage.
    if ratio.kind == RatioKind::Scalar {
        return scalar_of(parts.first()?, catalog).map(|value| value * 100.0);
    }
    if parts.len() < 2 {
        return None;
    }
    let share = |part: &[Token], whole: &[Token]| {
        scalar_of(&wrap_binary(part, Operator::Divide, whole), catalog).map(|value| value * 100.0)
    };
    match ratio.kind {
        RatioKind::Share => share(&parts[0], &parts[1]),
        RatioKind::Discounted => share(&parts[0], &parts[1]).map(|s| 100.0 - s),
        RatioKind::MarkedUp => share(&parts[0], &parts[1]).map(|s| s - 100.0),
        RatioKind::ChangeOf => share(&parts[1], &parts[0]).map(|s| s - 100.0),
        RatioKind::Together => {
            let sum = wrap_binary(&parts[0], Operator::Add, &parts[1]);
            share(&parts[0], &sum)
        }
        RatioKind::Growth => {
            let base = wrap_binary(&parts[0], Operator::Subtract, &parts[1]);
            share(&parts[1], &base)
        }
        RatioKind::Scalar => None,
    }
}

/// The card of a rule of three: `if 30 is 20%, what is 50%` is 75.
fn rule_of_three_amount(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let Some((known, known_percent, asked)) = rule_of_three_parts(tokens, true) else {
        return Ok(None);
    };
    let Some(value) = value_of(&known, catalog)? else {
        return Ok(None);
    };
    if value.is_percent {
        return Ok(None);
    }
    let Some(given) = scalar_of(&known_percent, catalog) else {
        return Ok(None);
    };
    if given == 0.0 {
        return Ok(None);
    }
    let Some(asked) = scalar_of(&asked, catalog) else {
        return Ok(None);
    };
    let scaled = value.amount * asked / given;
    if !scaled.is_finite() {
        return Ok(None);
    }
    Ok(Some(CalcResult::phrase(
        query,
        amount_payload(&value, scaled),
        "Proportion",
    )))
}

/// The card of a rule of three that answers a percentage.
fn rule_of_three_percentage(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let Some((known, known_percent, asked)) = rule_of_three_parts(tokens, false) else {
        return Ok(None);
    };
    let Some(ratio) = scalar_of(&wrap_binary(&asked, Operator::Divide, &known), catalog) else {
        return Ok(None);
    };
    let Some(given) = scalar_of(&known_percent, catalog) else {
        return Ok(None);
    };
    let value = ratio * given;
    if !value.is_finite() {
        return Ok(None);
    }
    Ok(Some(CalcResult::phrase(
        query,
        Payload::percentage(value),
        "Percentage",
    )))
}

/// The known amount, its percentage, and what is asked.
///
/// Upstream reads the two orders `30 is 20%` and `20% is 30` alike.
fn rule_of_three_parts(
    tokens: &[Token],
    asked_is_percent: bool,
) -> Option<(Vec<Token>, Vec<Token>, Vec<Token>)> {
    let slice = if tokens.first().is_some_and(|t| t.is_ident("if")) {
        &tokens[1..]
    } else {
        tokens
    };
    let words: Vec<Token> = slice
        .iter()
        .filter(|token| **token != Token::Comma)
        .cloned()
        .collect();
    let (first, second): (&[Pat], &[Pat]) = if asked_is_percent {
        (
            pat![_ "is" _ % "what" "is" _ %],
            pat![_ % "is" _ "what" "is" _ %],
        )
    } else {
        (
            pat![_ "is" _ % "what" "is" _],
            pat![_ % "is" _ "what" "is" _],
        )
    };
    if let Some(parts) = operands_of_pat(&words, first) {
        let mut it = parts.into_iter();
        if let (Some(a), Some(b), Some(c)) = (it.next(), it.next(), it.next()) {
            return Some((a, b, c));
        }
    }
    if let Some(parts) = operands_of_pat(&words, second) {
        let mut it = parts.into_iter();
        if let (Some(a), Some(b), Some(c)) = (it.next(), it.next(), it.next()) {
            return Some((b, a, c));
        }
    }
    None
}

/// The card of a ratio: `ratio of 3 to 4` is `3 : 4`.
fn parse_ratio(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    if tokens.len() < 5 || !tokens[0].is_ident("ratio") || !tokens[1].is_ident("of") {
        return Ok(None);
    }
    let Some(to_index) = tokens.iter().position(|token| token.is_ident("to")) else {
        return Ok(None);
    };
    if to_index < 2 || to_index + 1 >= tokens.len() {
        return Ok(None);
    }
    let Some(a) = scalar_of(&tokens[2..to_index], catalog) else {
        return Ok(None);
    };
    let Some(b) = scalar_of(&tokens[to_index + 1..], catalog) else {
        return Ok(None);
    };
    // Integers only, so the reduced pair stays exact.
    if a.round() != a
        || b.round() != b
        || a.abs() > 1e15
        || b.abs() > 1e15
        || (a == 0.0 && b == 0.0)
    {
        return Ok(None);
    }
    let divisor = gcd_u64(a.abs() as u64, b.abs() as u64) as f64;
    if divisor <= 0.0 {
        return Ok(None);
    }
    let text = format!(
        "{} : {}",
        Formatter::display(a / divisor),
        Formatter::display(b / divisor)
    );
    Ok(Some(
        CalcResult::phrase(query, Payload::text(&text), "Ratio").unchained(),
    ))
}

#[cfg(test)]
mod tests;
