//! Reductions over a spoken list: `average of 10, 20 and 30`, `median of 3, 1, 2`.
//!
//! Mirrors upstream `CalcStatistics.swift`.
//!
//! The phrase is lowered to the function call it names, so a list is reduced by
//! the same arithmetic as `median(3, 1, 2)` - and the badge says which
//! reduction ran, so `min` and `max` are told apart on the card.

use crate::catalog::Catalog;
use crate::helpers::{amount_payload, value_of};
use crate::result::CalcResult;
use crate::token::{Operator, Token};
use crate::value::UnsupportedArea;

macro_rules! stats_table {
    ($([$($w:literal),+] => $func:literal, $badge:literal;)*) => {
        &[$((&[$($w),+], $func, $badge)),*]
    };
}

/// The reductions, in upstream's order.
const STATS: &[(&[&str], &str, &str)] = stats_table! {
    ["average", "of"] => "average", "Average";
    ["avg", "of"] => "average", "Average";
    ["mean", "of"] => "average", "Average";
    ["midpoint", "between"] => "average", "Average";
    ["midpoint", "of"] => "average", "Average";
    ["halfway", "between"] => "average", "Average";
    ["sum", "of"] => "sum", "Sum";
    ["total", "of"] => "sum", "Sum";
    ["min", "of"] => "min", "Minimum";
    ["smaller", "of"] => "min", "Minimum";
    ["lesser", "of"] => "min", "Minimum";
    ["max", "of"] => "max", "Maximum";
    ["larger", "of"] => "max", "Maximum";
    ["greater", "of"] => "max", "Maximum";
    ["median", "of"] => "median", "Median";
    ["count", "of"] => "count", "Count";
    ["standard", "deviation", "of"] => "stddev", "Standard Deviation";
    ["std", "dev", "of"] => "stddev", "Standard Deviation";
    ["stddev", "of"] => "stddev", "Standard Deviation";
    ["gcd", "of"] => "gcd", "Result";
    ["gcf", "of"] => "gcd", "Result";
    ["greatest", "common", "divisor", "of"] => "gcd", "Result";
    ["greatest", "common", "factor", "of"] => "gcd", "Result";
    ["lcm", "of"] => "lcm", "Result";
    ["lowest", "common", "multiple", "of"] => "lcm", "Result";
    ["least", "common", "multiple", "of"] => "lcm", "Result";
};

/// The card of a reduction over a spoken list.
pub fn evaluate(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    if tokens.len() < 3 {
        return Ok(None);
    }
    let Some(Token::Ident(lead)) = tokens.first() else {
        return Ok(None);
    };
    if !STATS.iter().any(|(head, _, _)| head[0] == lead) {
        return Ok(None);
    }
    for &(head, function, badge) in STATS {
        if !Token::starts_with_idents(tokens, head) {
            continue;
        }
        let items = split_list(&tokens[head.len()..]);
        if items.len() < 2 {
            return Ok(None);
        }
        // Lowered to the function call, so a list is reduced exactly as `sum(…)` is.
        let mut call = vec![
            Token::Ident(function.to_string()),
            Token::Op(Operator::Open),
        ];
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                call.push(Token::Comma);
            }
            call.extend_from_slice(item);
        }
        call.push(Token::Op(Operator::Close));
        let Some(value) = value_of(&call, catalog)? else {
            return Ok(None);
        };
        return Ok(Some(CalcResult::phrase(
            query,
            amount_payload(&value, value.amount),
            badge,
        )));
    }
    Ok(None)
}

/// The items of a list, split on a top-level `,` or `and`.
///
/// So `sum of 2*3, 4` stays two operands.
fn split_list(tokens: &[Token]) -> Vec<Vec<Token>> {
    let mut items: Vec<Vec<Token>> = Vec::new();
    let mut current: Vec<Token> = Vec::new();
    let mut depth = 0i32;
    for token in tokens {
        if *token == Token::Op(Operator::Open) {
            depth += 1;
        }
        if *token == Token::Op(Operator::Close) {
            depth -= 1;
        }
        if depth == 0 && (*token == Token::Comma || token.is_ident("and")) {
            if current.is_empty() {
                return Vec::new();
            }
            items.push(current);
            current = Vec::new();
        } else {
            current.push(token.clone());
        }
    }
    if current.is_empty() {
        return Vec::new();
    }
    items.push(current);
    items
}
