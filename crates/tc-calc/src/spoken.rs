//! Math asked in words: `is 97 prime`, `5 choose 3`, `6 is to 600 as 8 is to what`.
//!
//! Mirrors upstream `CalcSpokenMath.swift`.
//!
//! The phrases are read in upstream's order - the remainder, the primality,
//! the clamp, the root, the proportion, the combinations and permutations, the
//! logarithm and the multiplier - and each one is a shape the query has to
//! have.

use crate::catalog::Catalog;
use crate::helpers::{
    first_pat_match, money_or_number_payload, operands_of_pat, scalar_of, value_of, wrap_binary,
    Pat, MAX_EXACT_INTEGER,
};
use crate::math::Math;
use crate::result::{CalcResult, Payload};
use crate::token::{Operator, Token};
use crate::value::UnsupportedArea;

/// The card of a phrase of math asked in words.
pub fn evaluate(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    if !tokens.iter().any(|token| {
        matches!(
            token,
            Token::Ident(name)
                if matches_words!(
                    name.as_str();
                    "remainder" "prime" "clamp" "root" "to" "choose"
                    "combination" "combinations" "permutation" "permutations"
                    "logarithm" "log" "what" "multiplier"
                )
        )
    }) {
        return Ok(None);
    }
    if let Some(result) = remainder(tokens, query, catalog)? {
        return Ok(Some(result));
    }
    if let Some(result) = prime(tokens, query, catalog)? {
        return Ok(Some(result));
    }
    if let Some(result) = clamp(tokens, query, catalog)? {
        return Ok(Some(result));
    }
    if let Some(result) = root(tokens, query, catalog)? {
        return Ok(Some(result));
    }
    if let Some(result) = proportion(tokens, query, catalog)? {
        return Ok(Some(result));
    }
    if let Some(result) = combinatorics(tokens, query, catalog)? {
        return Ok(Some(result));
    }
    if let Some(result) = logarithm(tokens, query, catalog)? {
        return Ok(Some(result));
    }
    multiplier(tokens, query, catalog)
}

/// The remainder of a division: `remainder of 20 divided by 3`.
fn remainder(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let Some(parts) = operands_of_pat(tokens, pat!["remainder" "of" _ / _]) else {
        return Ok(None);
    };
    let Some(dividend) = scalar_of(&parts[0], catalog) else {
        return Ok(None);
    };
    let Some(divisor) = scalar_of(&parts[1], catalog) else {
        return Ok(None);
    };
    if divisor == 0.0 {
        return Ok(None);
    }
    let result = dividend % divisor;
    if !result.is_finite() {
        return Ok(None);
    }
    Ok(Some(CalcResult::phrase(
        query,
        Payload::number(result),
        "Remainder",
    )))
}

/// Whether a whole number is prime: `is 97 prime`.
fn prime(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    const PATTERNS: &[&[Pat]] = &[
        pat!["is" _ "a" "prime" "number"],
        pat!["is" _ "a" "prime"],
        pat!["is" _ "prime"],
        pat!["is" "prime" _],
    ];
    let Some(parts) = first_pat_match(tokens, PATTERNS) else {
        return Ok(None);
    };
    let Some(value) = scalar_of(&parts[0], catalog) else {
        return Ok(None);
    };
    if value < 0.0 || value.round() != value || value > MAX_EXACT_INTEGER {
        return Ok(None);
    }
    let text = if is_prime(value as u64) {
        "true"
    } else {
        "false"
    };
    Ok(Some(
        CalcResult::phrase(query, Payload::text(text), "Prime Number").unchained(),
    ))
}

/// Whether a whole number is prime, as upstream's `CalcSpokenMath.isPrime`.
///
/// Miller-Rabin with the bases that are deterministic for every 64-bit
/// whole number.
fn is_prime(number: u64) -> bool {
    const BASES: [u64; 12] = [2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37];
    if number < 2 {
        return false;
    }
    for base in BASES {
        if number.is_multiple_of(base) {
            return number == base;
        }
    }
    let mut odd = number - 1;
    let mut twos = 0u32;
    while odd.is_multiple_of(2) {
        odd /= 2;
        twos += 1;
    }
    'bases: for base in BASES {
        let mut x = power(base, odd, number);
        if x == 1 || x == number - 1 {
            continue;
        }
        for _ in 1..twos {
            x = multiply(x, x, number);
            if x == number - 1 {
                continue 'bases;
            }
        }
        return false;
    }
    true
}

/// A number times another, modulo a third, without overflowing.
fn multiply(left: u64, right: u64, modulo: u64) -> u64 {
    ((left as u128 * right as u128) % modulo as u128) as u64
}

/// A number to a power, modulo a third.
fn power(base: u64, exponent: u64, modulo: u64) -> u64 {
    let mut result = 1u64;
    let mut base = base % modulo;
    let mut exponent = exponent;
    while exponent > 0 {
        if exponent & 1 == 1 {
            result = multiply(result, base, modulo);
        }
        base = multiply(base, base, modulo);
        exponent >>= 1;
    }
    result
}
/// A value held between two bounds: `clamp 20 between 5 and 15`.
fn clamp(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    if !tokens.first().is_some_and(|t| t.is_ident("clamp")) {
        return Ok(None);
    }
    const PATTERNS: &[&[Pat]] = &[
        pat!["clamp" _ "between" _ "and" _],
        pat!["clamp" _ "from" _ "to" _],
    ];
    let parts = if let Some(matched) = first_pat_match(tokens, PATTERNS) {
        matched
    } else if tokens.len() == 4 && tokens[1..].iter().all(|t| t.number_value().is_some()) {
        tokens[1..]
            .iter()
            .map(|token| vec![token.clone()])
            .collect()
    } else {
        return Ok(None);
    };
    let Some(span) = value_of(
        &wrap_binary(&parts[2], Operator::Subtract, &parts[1]),
        catalog,
    )?
    else {
        return Ok(None);
    };
    if span.amount < 0.0 {
        return Ok(None);
    }
    let mut call = Vec::with_capacity(parts[0].len() + parts[1].len() + parts[2].len() + 7);
    call.push(Token::Ident("max".to_string()));
    call.push(Token::Op(Operator::Open));
    call.extend_from_slice(&parts[1]);
    call.push(Token::Comma);
    call.push(Token::Ident("min".to_string()));
    call.push(Token::Op(Operator::Open));
    call.extend_from_slice(&parts[0]);
    call.push(Token::Comma);
    call.extend_from_slice(&parts[2]);
    call.push(Token::Op(Operator::Close));
    call.push(Token::Op(Operator::Close));
    let Some(clamped) = value_of(&call, catalog)? else {
        return Ok(None);
    };
    Ok(Some(CalcResult::phrase(
        query,
        money_or_number_payload(&clamped),
        "Clamped",
    )))
}

/// A root: `5 root of 32` is the fifth root.
fn root(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let Some(parts) = operands_of_pat(tokens, pat![_ "root" "of" _]) else {
        return Ok(None);
    };
    let Some(degree) = scalar_of(&parts[0], catalog) else {
        return Ok(None);
    };
    if degree < 2.0 || degree.round() != degree {
        return Ok(None);
    }
    let Some(value) = scalar_of(&parts[1], catalog) else {
        return Ok(None);
    };
    let Some(result) = Math::evaluate("root", &[value, degree]) else {
        return Ok(None);
    };
    Ok(Some(CalcResult::phrase(
        query,
        Payload::number(result),
        "Root",
    )))
}

/// A proportion, solved for the missing term: `6 is to 600 as 8 is to what`.
fn proportion(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    const MISSING_THIRD: &[&[Pat]] = &[
        pat![_ "is" "to" _ "as" "what" "is" "to" _],
        pat![_ "to" _ "as" "what" "to" _],
        pat![_ "to" _ "is" "what" "to" _],
    ];
    const MISSING_FOURTH: &[&[Pat]] = &[
        pat![_ "is" "to" _ "as" _ "is" "to" "what"],
        pat![_ "to" _ "as" _ "to" "what"],
        pat![_ "to" _ "is" _ "to" "what"],
    ];
    let product = if let Some(parts) = first_pat_match(tokens, MISSING_THIRD) {
        wrap_binary(
            &wrap_binary(&parts[0], Operator::Multiply, &parts[2]),
            Operator::Divide,
            &parts[1],
        )
    } else if let Some(parts) = first_pat_match(tokens, MISSING_FOURTH) {
        wrap_binary(
            &wrap_binary(&parts[1], Operator::Multiply, &parts[2]),
            Operator::Divide,
            &parts[0],
        )
    } else {
        return Ok(None);
    };
    let Some(value) = value_of(&product, catalog)? else {
        return Ok(None);
    };
    if !value.amount.is_finite() {
        return Ok(None);
    }
    Ok(Some(CalcResult::phrase(
        query,
        money_or_number_payload(&value),
        "Proportion",
    )))
}

/// The combinations and permutations: `5 choose 3`.
fn combinatorics(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    const SHAPES: &[(&[Pat], bool, bool)] = &[
        (pat![_ "combinations" "of" _], true, true),
        (pat![_ "combination" "of" _], true, true),
        (pat![_ "permutations" "of" _], false, true),
        (pat![_ "permutation" "of" _], false, true),
        (pat![_ "choose" _], true, false),
        (pat![_ "combination" _], true, false),
        (pat![_ "permutation" _], false, false),
    ];
    for &(pattern, combination, count_first) in SHAPES {
        let Some(parts) = operands_of_pat(tokens, pattern) else {
            continue;
        };
        let (n_tokens, k_tokens) = if count_first {
            (&parts[1], &parts[0])
        } else {
            (&parts[0], &parts[1])
        };
        let Some(n) = scalar_of(n_tokens, catalog) else {
            return Ok(None);
        };
        let Some(k) = scalar_of(k_tokens, catalog) else {
            return Ok(None);
        };
        let Some(count) = arrangements(n, k, combination) else {
            return Ok(None);
        };
        let badge = if combination {
            "Combinations"
        } else {
            "Permutations"
        };
        return Ok(Some(CalcResult::phrase(
            query,
            Payload::number(count),
            badge,
        )));
    }
    Ok(None)
}
/// `nCk` or `nPk` by running the product, so neither ever forms a factorial
/// larger than its answer.
fn arrangements(n: f64, k: f64, combination: bool) -> Option<f64> {
    if n.round() != n || k.round() != k || k < 0.0 || n < k || n > 1e15 {
        return None;
    }
    let steps = if combination { k.min(n - k) } else { k };
    let mut result = 1.0;
    let mut step = 0.0;
    while step < steps {
        result *= n - step;
        if combination {
            result /= step + 1.0;
        }
        if !result.is_finite() {
            return None;
        }
        step += 1.0;
    }
    Some(if combination { result.round() } else { result })
}

/// A logarithm: `logarithm 81 base 3`.
fn logarithm(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    const VALUE_FIRST: &[&[Pat]] = &[
        pat!["logarithm" _ "base" _],
        pat!["logarithm" "of" _ "to" "base" _],
        pat!["logarithm" "of" _ "with" "base" _],
        pat![_ "is" _ ^ "what"],
        pat![_ "is" _ "to" "what" "power"],
    ];
    const BASE_FIRST: &[&[Pat]] = &[
        pat!["logarithm" "base" _ "of" _],
        pat!["log" "base" _ "of" _],
        pat!["logarithm" _ "of" _],
        pat![_ "to" "what" "power" "is" _],
        pat![_ "to" "what" ^ "is" _],
        pat![_ "with" "what" "power" "is" _],
        pat![_ "with" "what" ^ "is" _],
    ];
    let mut candidates: Vec<(Vec<Token>, Vec<Token>)> = Vec::new();
    for &pattern in VALUE_FIRST {
        if let Some(parts) = operands_of_pat(tokens, pattern) {
            let mut it = parts.into_iter();
            if let (Some(value), Some(base)) = (it.next(), it.next()) {
                candidates.push((value, base));
            }
        }
    }
    for &pattern in BASE_FIRST {
        if let Some(parts) = operands_of_pat(tokens, pattern) {
            let mut it = parts.into_iter();
            if let (Some(base), Some(value)) = (it.next(), it.next()) {
                candidates.push((value, base));
            }
        }
    }
    for (value_tokens, base_tokens) in candidates {
        let Some(value) = scalar_of(&value_tokens, catalog) else {
            continue;
        };
        let Some(base) = scalar_of(&base_tokens, catalog) else {
            continue;
        };
        let Some(result) = Math::evaluate("log", &[value, base]) else {
            continue;
        };
        return Ok(Some(CalcResult::phrase(
            query,
            Payload::number(result),
            "Logarithm",
        )));
    }
    Ok(None)
}

/// A multiplier: `5 as multiplier of 1` is `5x`.
fn multiplier(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    if !Token::has_ident(tokens, "multiplier") {
        return Ok(None);
    }
    type MultiplierPat = (&'static [Pat], bool, fn(f64) -> f64);
    const MULTIPLIER_PATS: &[MultiplierPat] = &[
        (pat![_ "as" "multiplier" "of" _], false, |r| r),
        (pat![_ "as" "multiplier" "on" _], false, |r| r - 1.0),
        (pat![_ "as" "multiplier" "off" _], false, |r| 1.0 - r),
        (pat![_ "to" _ "as" "multiplier"], true, |r| r),
        (pat![_ "as" "a" "multiplier" "of" _], false, |r| r),
        (pat![_ "as" "a" "multiplier" "on" _], false, |r| r - 1.0),
        (pat![_ "as" "a" "multiplier" "off" _], false, |r| 1.0 - r),
        (pat![_ "to" _ "as" "a" "multiplier"], true, |r| r),
        (pat![_ "is" "what" "multiplier" "of" _], false, |r| r),
        (pat![_ "is" "what" "multiplier" "on" _], false, |r| r - 1.0),
        (pat![_ "is" "what" "multiplier" "off" _], false, |r| 1.0 - r),
        (pat![_ "to" _ "is" "what" "multiplier"], true, |r| r),
    ];
    for &(pattern, invert, adjust) in MULTIPLIER_PATS {
        let Some(parts) = operands_of_pat(tokens, pattern) else {
            continue;
        };
        let (num, den) = if invert {
            (&parts[1], &parts[0])
        } else {
            (&parts[0], &parts[1])
        };
        let Some(ratio) = scalar_of(&wrap_binary(num, Operator::Divide, den), catalog) else {
            continue;
        };
        return Ok(multiplier_card(adjust(ratio), query));
    }
    Ok(None)
}

/// The card of a multiplier.
fn multiplier_card(value: f64, query: &str) -> Option<CalcResult> {
    value
        .is_finite()
        .then(|| CalcResult::phrase(query, Payload::suffixed(value, "x"), "Multiplier").unchained())
}
