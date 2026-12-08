//! Change at a steady rate: `20 after 5 years at 5% every year`.
//!
//! Mirrors upstream `CalcGrowth.swift`.
//!
//! A phrase about a steady rate names three things: the amount it starts from,
//! the **period** the rate applies to (`every year`, `every 2 years`) and how
//! long it runs. `growth` and `decay` say which way it goes.

use crate::catalog::Catalog;
use crate::duration;
use crate::helpers::{money_or_number_payload, operands_of_pat, scalar_of, value_of, Pat};
use crate::result::{CalcResult, Payload};
use crate::token::Token;
use crate::value::UnsupportedArea;

/// Compounded change patterns paired with direction (`0` = none, `1` = growth, `-1` = decay).
const COMPOUND_PATS: &[(i8, &[Pat])] = &[
    (0, pat![_ "after" _ "at" _ % "every" _]),
    (1, pat![_ "after" _ "at" _ % "growth" "every" _]),
    (-1, pat![_ "after" _ "at" _ % "decay" "every" _]),
];

/// Time-to-reach patterns paired with direction (`0` = none, `1` = growth, `-1` = decay).
const PERIOD_PATS: &[(i8, &[Pat])] = &[
    (0, pat![_ "to" _ "at" _ % "every" _]),
    (1, pat![_ "to" _ "at" _ % "growth" "every" _]),
    (-1, pat![_ "to" _ "at" _ % "decay" "every" _]),
];

/// The card of a phrase about a steady rate.
pub fn evaluate(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    if !Token::has_ident(tokens, "every") {
        return Ok(None);
    }
    if let Some(result) = compounded(tokens, query, catalog)? {
        return Ok(Some(result));
    }
    if let Some(result) = time_to_reach(tokens, query, catalog)? {
        return Ok(Some(result));
    }
    rate_over(tokens, query, catalog)
}

/// The card of a compounded change.
fn compounded(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    for &(dir, pat) in COMPOUND_PATS {
        let Some(parts) = operands_of_pat(tokens, pat) else {
            continue;
        };
        let Some(mut start) = value_of(&parts[0], catalog)? else {
            continue;
        };
        if start.is_percent {
            continue;
        }
        let Some(per_period) = rate(&parts[2], dir, catalog) else {
            continue;
        };
        let Some(periods) = duration_ratio(&parts[1], &parts[3], catalog) else {
            continue;
        };
        if periods < 0.0 {
            continue;
        }
        start.amount *= (1.0 + per_period).powf(periods);
        if !start.amount.is_finite() {
            return Ok(None);
        }
        return Ok(Some(CalcResult::phrase(
            query,
            money_or_number_payload(&start),
            "Future Value",
        )));
    }
    Ok(None)
}

/// The card of the time it takes to reach a value.
fn time_to_reach(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let Some(Token::Ident(lead)) = tokens.first() else {
        return Ok(None);
    };
    if !tokens.get(1).is_some_and(|t| t.is_ident("from")) {
        return Ok(None);
    }
    let unit = duration::time_unit(lead, catalog);
    if lead != "time" && unit.is_none() {
        return Ok(None);
    }
    let rest = &tokens[2..];
    let Some((periods, period)) =
        compounded_periods(rest, catalog).or_else(|| linear_periods(rest, catalog))
    else {
        return Ok(None);
    };
    if !periods.is_finite() || periods < 0.0 {
        return Ok(None);
    }
    let Some(duration) = duration::read(&period, catalog) else {
        return Ok(None);
    };
    let mut duration = duration;
    duration.amount *= periods;
    // The lead unit names the unit the answer is told in: `time from 20 to 30`
    // is told in years, because the period is a year.
    let unit = match unit {
        Some(unit) => unit,
        None => duration.unit.clone(),
    };
    let amount = if unit.symbol == duration.unit.symbol {
        duration.amount
    } else {
        crate::units::convert(duration.amount, &duration.unit, &unit)
    };
    if !amount.is_finite() {
        return Ok(None);
    }
    Ok(Some(CalcResult::phrase(
        query,
        Payload::measurement(amount, &unit),
        "Duration",
    )))
}

/// The number of periods it takes to reach a value, and the period itself.
fn compounded_periods(tokens: &[Token], catalog: &dyn Catalog) -> Option<(f64, Vec<Token>)> {
    for &(dir, pat) in PERIOD_PATS {
        let Some(mut parts) = operands_of_pat(tokens, pat) else {
            continue;
        };
        let per_period = rate(&parts[2], dir, catalog)?;
        if per_period <= -1.0 || per_period == 0.0 {
            continue;
        }
        let growth = scalar_ratio(&parts[1], &parts[0], catalog)?;
        if growth <= 0.0 {
            continue;
        }
        return Some((growth.ln() / (1.0 + per_period).ln(), parts.pop()?));
    }
    None
}

/// The number of steps it takes to reach a value at a steady amount.
fn linear_periods(tokens: &[Token], catalog: &dyn Catalog) -> Option<(f64, Vec<Token>)> {
    let mut parts = operands_of_pat(tokens, pat![_ "to" _ "at" _ "every" _])?;
    let start = scalar_of(&parts[0], catalog)?;
    let end = scalar_of(&parts[1], catalog)?;
    let step = scalar_of(&parts[2], catalog)?;
    if step == 0.0 {
        return None;
    }
    Some(((end - start) / step, parts.pop()?))
}

/// The card of the rate that explains a change.
fn rate_over(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let Some(Token::Ident(lead)) = tokens.first() else {
        return Ok(None);
    };
    let is_decay = match lead.as_str() {
        "growth" => false,
        "decay" => true,
        _ => return Ok(None),
    };
    let Some(parts) = operands_of_pat(&tokens[1..], pat!["every" _ "from" _ "to" _ "over" _])
    else {
        return Ok(None);
    };
    let Some(change) = scalar_ratio(&parts[2], &parts[1], catalog) else {
        return Ok(None);
    };
    if change <= 0.0 {
        return Ok(None);
    }
    let Some(periods) = duration_ratio(&parts[3], &parts[0], catalog) else {
        return Ok(None);
    };
    if periods <= 0.0 {
        return Ok(None);
    }
    let per_period = change.powf(1.0 / periods) - 1.0;
    let value = if is_decay { -per_period } else { per_period } * 100.0;
    if !value.is_finite() {
        return Ok(None);
    }
    Ok(Some(CalcResult::phrase(
        query,
        Payload::percentage(value),
        "Growth Rate",
    )))
}

/// The rate of one period, as a fraction.
///
/// `growth` makes it positive and `decay` makes it negative, so a rate written
/// the other way round still tells the right story.
fn rate(tokens: &[Token], dir: i8, catalog: &dyn Catalog) -> Option<f64> {
    let fraction = scalar_of(tokens, catalog)? / 100.0;
    match dir {
        0 => Some(fraction),
        1 => Some(fraction.abs()),
        -1 => Some(-fraction.abs()),
        _ => None,
    }
}

/// One duration as a multiple of another.
fn duration_ratio(
    numerator: &[Token],
    denominator: &[Token],
    catalog: &dyn Catalog,
) -> Option<f64> {
    let numerator = duration::read(numerator, catalog)?;
    let denominator = duration::read(denominator, catalog)?;
    duration::ratio(&numerator, &denominator)
}

/// One amount as a multiple of another.
fn scalar_ratio(numerator: &[Token], denominator: &[Token], catalog: &dyn Catalog) -> Option<f64> {
    let numerator = scalar_of(numerator, catalog)?;
    let denominator = scalar_of(denominator, catalog)?;
    if denominator == 0.0 {
        return None;
    }
    Some(numerator / denominator)
}
