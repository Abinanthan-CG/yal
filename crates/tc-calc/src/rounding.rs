//! The rounding and fraction phrasings, such as `1/3 to 2 dp` and `0.75 as fraction`.
//!
//! Mirrors upstream `CalcRounding.swift`.

use crate::catalog::Catalog;
use crate::helpers::{first_pat_match, scalar_of, value_of, Pat};
use crate::result::{CalcResult, Payload};
use crate::token::Token;
use crate::value::UnsupportedArea;

/// The patterns a fraction query matches, as upstream's `CalcRounding.fractionTargets`.
const FRACTION_TARGETS: &[&[Pat]] = &[
    pat![_ "as" "fraction"],
    pat![_ "as" "a" "fraction"],
    pat![_ "as" "frac"],
    pat![_ "to" "fraction"],
    pat![_ "to" "a" "fraction"],
    pat![_ "to" "frac"],
    pat![_ "in" "fraction"],
    pat![_ "in" "a" "fraction"],
    pat![_ "in" "frac"],
];

/// The words that stand for a step, as upstream's `CalcRounding.stepWords`.
fn step_word(name: &str) -> Option<f64> {
    match_map!(name;
        "ten" => 10.0,
        "hundred" => 100.0,
        "thousand" => 1_000.0,
        "million" => 1_000_000.0,
        "half" => 0.5,
        "third" => 1.0 / 3.0,
        "quarter" => 0.25,
        "tenth" => 0.1,
        "hundredth" => 0.01,
        "thousandth" => 0.001,
    )
}

/// The direction a value is rounded in, as Swift's `FloatingPointRoundingRule`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// `.toNearestOrAwayFromZero`
    Nearest,
    /// `.up`, towards positive infinity.
    Up,
    /// `.down`, towards negative infinity.
    Down,
}

impl Rule {
    /// Rounds `value` the way this rule says.
    fn apply(self, value: f64) -> f64 {
        match self {
            Self::Nearest => value.round(),
            Self::Up => value.ceil(),
            Self::Down => value.floor(),
        }
    }
}

/// The step or the number of decimal places a value is rounded to.
#[derive(Debug, Clone, Copy)]
enum Precision {
    /// A multiple of the step.
    Step(f64),
    /// A number of decimal places.
    Decimals(i32),
}

impl Precision {
    /// Rounds `amount`, as upstream's `CalcRounding.Precision.apply`.
    fn apply(self, amount: f64, rule: Rule) -> f64 {
        match self {
            Self::Step(step) => rule.apply(amount / step) * step,
            Self::Decimals(places) => {
                let scale = 10.0_f64.powi(places);
                rule.apply(amount * scale) / scale
            }
        }
    }
}

/// The card of a rounding or fraction query.
///
/// Upstream answers `nil` when the query is not a rounding or fraction query.
pub fn evaluate(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let mentions_rounding = tokens.iter().any(|token| {
        matches!(
            token,
            Token::Ident(name)
                if matches_words!(
                    name.as_str();
                    "round" "rounded" "nearest" "dp" "decimal" "decimals"
                    "digit" "digits" "places" "fraction" "frac"
                )
        )
    });
    if !mentions_rounding {
        return Ok(None);
    }
    if let Some(result) = fraction(tokens, query, catalog)? {
        return Ok(Some(result));
    }
    rounded(tokens, query, catalog)
}

/// The card of a rounded query, as upstream's `CalcRounding.rounded`.
fn rounded(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let mut rest = tokens;
    let mut rule: Option<Rule> = None;
    let leads_with_round = rest.first().is_some_and(|t| t.is_ident("round"));
    if leads_with_round {
        rest = &rest[1..];
        rule = direction(&mut rest);
    }
    let Some(end) = rest.iter().position(|token| {
        token.is_ident("rounded")
            || token.is_ident("to")
            || (leads_with_round && (token.is_ident("up") || token.is_ident("down")))
    }) else {
        return Ok(None);
    };
    let Some(mut value) = value_of(&rest[..end], catalog)? else {
        return Ok(None);
    };
    if value.is_percent {
        return Ok(None);
    }
    rest = &rest[end..];
    let named = rest.first().is_some_and(|t| t.is_ident("rounded"));
    if named || (leads_with_round && !rest.first().is_some_and(|t| t.is_ident("to"))) {
        if rule.is_some() {
            return Ok(None);
        }
        if named {
            rest = &rest[1..];
        }
        rule = direction(&mut rest);
    }
    let precision = if rest.is_empty() {
        if rule.is_none() && !named {
            return Ok(None);
        }
        Precision::Step(1.0)
    } else {
        if !rest.first().is_some_and(|t| t.is_ident("to")) {
            return Ok(None);
        }
        match precision(&rest[1..], &mut rule, catalog) {
            Some(precision) => precision,
            None => return Ok(None),
        }
    };
    value.amount = precision.apply(value.amount, rule.unwrap_or(Rule::Nearest));
    if !value.amount.is_finite() {
        return Ok(None);
    }
    Ok(Some(CalcResult::phrase(
        query,
        Payload::number(value.effective()),
        "Rounded",
    )))
}
/// The direction a query rounds in, as upstream's `CalcRounding.direction`.
fn direction(rest: &mut &[Token]) -> Option<Rule> {
    match rest.first() {
        Some(token) if token.is_ident("up") => {
            *rest = &rest[1..];
            Some(Rule::Up)
        }
        Some(token) if token.is_ident("down") => {
            *rest = &rest[1..];
            Some(Rule::Down)
        }
        _ => None,
    }
}

/// The step or the number of decimal places, as upstream's `CalcRounding.precision`.
///
/// `nearest 5`, `next 10`, `nearest 8th` and `2 dp` are all read here; a bare `10` is a
/// step only after `up` or `down`.
fn precision(
    tokens: &[Token],
    rule: &mut Option<Rule>,
    catalog: &dyn Catalog,
) -> Option<Precision> {
    let mut target = tokens;
    if target.first().is_some_and(|t| t.is_ident("the")) {
        target = &target[1..];
    }
    match target.first() {
        Some(token) if token.is_ident("nearest") => {
            target = &target[1..];
        }
        Some(Token::Ident(name)) if name == "next" || name == "last" => {
            let implied = if name == "next" { Rule::Up } else { Rule::Down };
            if rule.is_some() && *rule != Some(implied) {
                return None;
            }
            *rule = Some(implied);
            target = &target[1..];
        }
        _ => {
            if rule.is_some() {
                if let Some(step) = scalar_of(target, catalog) {
                    if step > 0.0 {
                        return Some(Precision::Step(step));
                    }
                }
            }
            let places = target.first().and_then(Token::number_value)?;
            if places.round() != places || !(0..=15).contains(&(places as i32)) {
                return None;
            }
            let valid_place = match &target[1..] {
                [Token::Ident(w)] => {
                    matches_words!(w.as_str(); "dp" "digit" "digits" "decimal" "decimals" "places")
                }
                [Token::Ident(a), Token::Ident(b)] => {
                    a == "decimal" && matches_words!(b.as_str(); "places" "place" "point" "points")
                }
                _ => false,
            };
            if !valid_place {
                return None;
            }
            return Some(Precision::Decimals(places as i32));
        }
    }
    if let [Token::Ident(name)] = target {
        if let Some(step) = step_word(name) {
            return Some(Precision::Step(step));
        }
    }
    if let [first, Token::Ident(suffix)] = target {
        if let Some(denominator) = first.number_value() {
            if matches_words!(suffix.as_str(); "st" "nd" "rd" "th") && denominator >= 2.0 {
                return Some(Precision::Step(1.0 / denominator));
            }
        }
    }
    let step = scalar_of(target, catalog)?;
    if step <= 0.0 {
        return None;
    }
    Some(Precision::Step(step))
}

/// The card of a fraction query, as upstream's `CalcRounding.fraction`.
fn fraction(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let Some(parts) = first_pat_match(tokens, FRACTION_TARGETS) else {
        return Ok(None);
    };
    let Some(value) = value_of(&parts[0], catalog)? else {
        return Ok(None);
    };
    let Some((numerator, denominator)) = simplest_fraction(value.effective()) else {
        return Ok(None);
    };
    let text = if denominator == 1 {
        numerator.to_string()
    } else {
        format!("{numerator}/{denominator}")
    };
    Ok(Some(CalcResult::phrase(
        query,
        Payload::text(&text),
        "Fraction",
    )))
}

/// The simplest fraction within a billionth of `value`, as upstream's
/// `CalcRounding.simplestFraction`.
fn simplest_fraction(value: f64) -> Option<(i64, i64)> {
    if !value.is_finite() || value.abs() >= 1e9 {
        return None;
    }
    let target = value.abs();
    let mut previous_numerator = 0.0;
    let mut numerator = 1.0;
    let mut previous_denominator = 1.0;
    let mut denominator = 0.0;
    let mut remainder = target;
    for _ in 0..32 {
        let whole = remainder.floor();
        let next_numerator = whole * numerator + previous_numerator;
        previous_numerator = numerator;
        numerator = next_numerator;
        let next_denominator = whole * denominator + previous_denominator;
        previous_denominator = denominator;
        denominator = next_denominator;
        if denominator > 10_000.0 {
            return None;
        }
        if (numerator / denominator - target).abs() <= 1e-9 * target.max(1.0) {
            let signed = if value < 0.0 { -numerator } else { numerator };
            return Some((signed as i64, denominator as i64));
        }
        remainder = 1.0 / (remainder - whole);
        if !remainder.is_finite() {
            return None;
        }
    }
    None
}
