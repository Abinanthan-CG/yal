//! A shared amount: `85 + 20% split 3`, `split $120 between 4`, `120 / 4 people`.
//!
//! Mirrors upstream `CalcSplit.swift`.
//!
//! The amount is shared out before it is rounded and before any `to`, so
//! `$1 / 6 split 2` is the same as `$1 / 6 / 2`. The card says who the share is
//! for: `Per Person`.

use crate::catalog::Catalog;
use crate::formatter::Formatter;
use crate::helpers::money_or_number_payload;
use crate::percent;
use crate::result::CalcResult;
use crate::token::{Operator, Token};
use crate::value::{UnsupportedArea, Value};

/// The longest query the splitter looks at.
const MAX_QUERY_LENGTH: usize = 128;

/// The largest headcount it shares between.
const MAX_HEADCOUNT: u32 = 10_000;

/// Whether `word` joins an amount to its headcount.
fn is_joiner(word: &str) -> bool {
    matches_words!(word; "between" "among" "by" "into" "in")
}

/// Whether `word` names the people an amount is shared between.
fn is_headcount(word: &str) -> bool {
    matches_words!(word; "people" "persons" "person" "ways" "way" "guests" "friends" "diners")
}

/// Whether `word` marks a split phrase.
fn is_marker(word: &str) -> bool {
    matches_words!(word; "split" "between" "among")
}

/// A shared amount: the amount and the headcount it is shared between.
struct Phrase {
    /// The amount, as the user wrote it.
    amount: String,
    /// How many share it.
    count: u32,
}

/// Whether the tokens mention a split at all.
///
/// A query without these words pays nothing more than a scan of its tokens.
pub fn mentions(tokens: &[Token]) -> bool {
    tokens.iter().any(|token| {
        token.is_ident("split")
            || token.is_ident("between")
            || token.is_ident("among")
            || matches!(token, Token::Ident(name) if is_headcount(name))
    })
}

/// The card of a shared amount.
pub fn evaluate(query: &str, catalog: &dyn Catalog) -> Result<Option<CalcResult>, UnsupportedArea> {
    let Some(phrase) = parse(query) else {
        return Ok(None);
    };
    let Some(tokens) = crate::tokenizer::tokenize(&phrase.amount, catalog) else {
        return Ok(None);
    };
    if tokens.is_empty() {
        return Ok(None);
    }
    let count = f64::from(phrase.count);
    // A tip, a discount or a markup is shared out as it is.
    if let Some(amount) = percent::amount(&tokens, catalog)? {
        return Ok(Some(share_out(query, amount, count)));
    }
    // The rest is divided before it is rounded: `(85 + 20%) / 3`.
    let divided = divide(&tokens, count);
    let Some(each) = crate::engine::quantity_result(&divided, &phrase.amount, catalog, true)?
    else {
        return Ok(None);
    };
    if !each.can_chain {
        return Ok(None);
    }
    let mut result = each;
    result.expression = Formatter::collapsed(query);
    result.target_badge = Some("Per Person".to_string());
    Ok(Some(result))
}

/// The card of an amount shared out.
fn share_out(query: &str, mut amount: Value, count: f64) -> CalcResult {
    amount.amount /= count;
    CalcResult::phrase(query, money_or_number_payload(&amount), "Per Person")
}

/// The tokens of an amount with the headcount divided into it.
fn divide(tokens: &[Token], count: f64) -> Vec<Token> {
    let mut divided = Vec::with_capacity(tokens.len() + 4);
    divided.push(Token::Op(Operator::Open));
    divided.extend_from_slice(tokens);
    divided.extend([
        Token::Op(Operator::Close),
        Token::Op(Operator::Divide),
        Token::Number(count),
    ]);
    divided
}

/// The shared amount a query asks for.
fn parse(query: &str) -> Option<Phrase> {
    if query.chars().count() > MAX_QUERY_LENGTH {
        return None;
    }
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.len() < 3 {
        return None;
    }
    let lower: Vec<String> = words.iter().map(|word| word.to_lowercase()).collect();

    // `split 120 between 4`.
    if lower[0] == "split" {
        if let Some(joiner) = lower
            .iter()
            .enumerate()
            .skip(2)
            .find(|(_, word)| is_joiner(word))
            .map(|(index, _)| index)
        {
            return phrase(&words[1..joiner], &lower[joiner + 1..]);
        }
    }
    // `120 split 4`, `120 between 4`, `120 among 4`.
    if let Some(marker) = lower
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, word)| is_marker(word))
        .map(|(index, _)| index)
    {
        let mut tail = &lower[marker + 1..];
        if tail.first().is_some_and(|first| is_joiner(first)) {
            tail = &tail[1..];
        }
        return phrase(&words[..marker], tail);
    }
    // `120 / 4 people`: the divide is already there, so only the trailing noun is dropped.
    let last = lower.len() - 1;
    if is_headcount(&lower[last])
        && lower[last - 1].parse::<u32>().is_ok()
        && matches_words!(lower[last - 2].as_str(); "/" "÷")
    {
        return phrase(&words[..last - 2], &lower[last - 1..last]);
    }
    None
}

/// The phrase an amount and a headcount make.
fn phrase(amount: &[&str], mut tail: &[String]) -> Option<Phrase> {
    if tail.last().is_some_and(|last| is_headcount(last)) {
        tail = &tail[..tail.len() - 1];
    }
    if amount.is_empty() || tail.len() != 1 {
        return None;
    }
    let count: u32 = tail[0].parse().ok()?;
    if !(1..=MAX_HEADCOUNT).contains(&count) {
        return None;
    }
    Some(Phrase {
        amount: amount.join(" "),
        count,
    })
}
