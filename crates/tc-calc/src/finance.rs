//! Compound growth, loans and returns: `$1,000 after 3 years at 7%`.
//!
//! Mirrors upstream `CalcFinance.swift`.
//!
//! The phrase carries three things: the **principal**, the **term** and the
//! **rate**. They come in either order - `for 3 years at 7%` or
//! `at 7% for 3 years` - and `after` and `over` both read as `for`.
//!
//! What is asked for comes first: the interest, the present value, a payment
//! and how often it is made, or the capital an investment needs.

use crate::catalog::Catalog;
use crate::duration;
use crate::helpers::{
    first_pat_match, money_or_number_payload, operands_of_pat, scalar_of, value_of, Pat,
};
use crate::result::{CalcResult, Payload};
use crate::token::{Operator, Token};
use crate::value::{UnsupportedArea, Value};

/// Patterns matching principal, term, and rate (`bool` is `true` when term comes first).
const TERM_PATS: &[(&[Pat], bool)] = &[
    (pat![_ "for" _ "at" _ %], true),
    (pat![_ "after" _ "at" _ %], true),
    (pat![_ "over" _ "at" _ %], true),
    (pat![_ "at" _ % "for" _], false),
    (pat![_ "at" _ % "after" _], false),
    (pat![_ "at" _ % "over" _], false),
];

/// The card of a money phrase about growth, loans and returns.
pub fn evaluate(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    if let Some(result) = investment_return(tokens, query, catalog)? {
        return Ok(Some(result));
    }
    if !Token::has_ident(tokens, "at") || !tokens.contains(&Token::Op(Operator::Percent)) {
        return Ok(None);
    }
    if let Some(result) = investment_required(tokens, query, catalog)? {
        return Ok(Some(result));
    }
    terms_answer(tokens, query, catalog)
}

/// What the phrase asks for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Question {
    /// What the amount will be.
    FutureValue,
    /// What the amount will have earned.
    Interest,
    /// What the amount is worth now.
    PresentValue,
    /// What has to be paid, and how often.
    Payment(Frequency),
    /// What the payments will have earned.
    LoanInterest(Frequency),
}

/// How often a payment is made.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Frequency {
    /// Every month.
    Monthly,
    /// Every year.
    Annual,
    /// All of it at once.
    Total,
}

impl Frequency {
    /// The months the payments cover, as upstream's `CalcFinance.Frequency.months`.
    fn months(self, term: f64) -> f64 {
        match self {
            Self::Monthly => 1.0,
            Self::Annual => 12.0,
            Self::Total => term,
        }
    }

    /// The badge the card wears.
    fn badge(self) -> &'static str {
        match self {
            Self::Monthly => "Monthly Payment",
            Self::Annual => "Annual Payment",
            Self::Total => "Total Payment",
        }
    }

    /// The badge a card about the interest wears.
    fn interest_badge(self) -> &'static str {
        match self {
            Self::Monthly => "Monthly Interest",
            Self::Annual => "Annual Interest",
            Self::Total => "Total Interest",
        }
    }
}

/// The principal, the term and the rate.
struct Terms {
    /// The amount the phrase is about.
    principal: Value,
    /// How many years the term runs for.
    years: f64,
    /// The yearly rate, as a fraction.
    rate: f64,
}

/// The answer to a phrase about terms.
fn terms_answer(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let mut rest = tokens.to_vec();
    let ask = question(&mut rest);
    let periods_per_year = compounding(&mut rest);
    let Some(terms) = terms(&rest, catalog)? else {
        return Ok(None);
    };

    let mut answer = terms.principal;
    let badge: &str;
    match ask {
        Question::FutureValue | Question::Interest | Question::PresentValue => {
            let growth = (1.0 + terms.rate / periods_per_year).powf(periods_per_year * terms.years);
            match ask {
                Question::Interest => {
                    answer.amount *= growth - 1.0;
                    badge = "Interest";
                }
                Question::PresentValue => {
                    answer.amount /= growth;
                    badge = "Present Value";
                }
                _ => {
                    answer.amount *= growth;
                    badge = "Future Value";
                }
            }
        }
        Question::Payment(frequency) | Question::LoanInterest(frequency) => {
            let months = terms.years * 12.0;
            if months <= 0.0 {
                return Ok(None);
            }
            let monthly_rate = terms.rate / 12.0;
            let monthly = if monthly_rate == 0.0 {
                1.0 / months
            } else {
                monthly_rate / (1.0 - (1.0 + monthly_rate).powf(-months))
            };
            if ask == Question::LoanInterest(frequency) {
                // Interest is what the payments add over the principal, spread like the
                // payments are.
                answer.amount *= (monthly * months - 1.0) * frequency.months(months) / months;
                badge = frequency.interest_badge();
            } else {
                answer.amount *= monthly * frequency.months(months);
                badge = frequency.badge();
            }
        }
    }
    if !answer.amount.is_finite() {
        return Ok(None);
    }
    Ok(Some(CalcResult::phrase(
        query,
        money_or_number_payload(&answer),
        badge,
    )))
}

/// What the phrase asks for, and the words it asked it with.
fn question(rest: &mut Vec<Token>) -> Question {
    let leads: [(&[&str], Question); 3] = [
        (&["interest", "on"], Question::Interest),
        (&["present", "value", "of"], Question::PresentValue),
        (
            &["interest", "repayment", "on"],
            Question::LoanInterest(Frequency::Total),
        ),
    ];
    for (lead, question) in leads {
        if Token::starts_with_idents(rest, lead) {
            rest.drain(0..lead.len());
            return question;
        }
    }
    let Some(Token::Ident(name)) = rest.first() else {
        return Question::FutureValue;
    };
    let Some(frequency) = match_map!(name.as_str();
        "monthly" => Frequency::Monthly,
        "annual" | "yearly" => Frequency::Annual,
        "total" => Frequency::Total,
    ) else {
        return Question::FutureValue;
    };
    if rest.len() <= 3 {
        return Question::FutureValue;
    }
    let Some(Token::Ident(noun)) = rest.get(1) else {
        return Question::FutureValue;
    };
    if matches_words!(noun.as_str(); "payment" "payments" "repayment" "repayments") {
        if rest.get(2).is_some_and(|t| t.is_ident("on")) {
            rest.drain(0..3);
            return Question::Payment(frequency);
        }
        return Question::FutureValue;
    }
    if noun != "interest" {
        return Question::FutureValue;
    }
    let tail = usize::from(rest.get(2).is_some_and(|t| t.is_ident("repayment")));
    if !rest.get(2 + tail).is_some_and(|t| t.is_ident("on")) {
        return Question::FutureValue;
    }
    rest.drain(0..3 + tail);
    Question::LoanInterest(frequency)
}

/// How often the interest is added.
///
/// A trailing `compounding quarterly` sets it; yearly otherwise.
fn compounding(rest: &mut Vec<Token>) -> f64 {
    if rest.len() <= 2 {
        return 1.0;
    }
    let Some(Token::Ident(name)) = rest.last() else {
        return 1.0;
    };
    let Some(count) = match_map!(name.as_str();
        "daily" => 365.0,
        "weekly" => 52.0,
        "monthly" => 12.0,
        "quarterly" => 4.0,
        "yearly" | "annually" => 1.0,
    ) else {
        return 1.0;
    };
    let before = &rest[rest.len() - 2];
    if !before.is_ident("compounding") && !before.is_ident("compounded") {
        return 1.0;
    }
    rest.truncate(rest.len() - 2);
    count
}

/// The principal, the term and the rate.
fn terms(tokens: &[Token], catalog: &dyn Catalog) -> Result<Option<Terms>, UnsupportedArea> {
    let Some((parts, term_first)) = TERM_PATS
        .iter()
        .find_map(|&(pat, tf)| operands_of_pat(tokens, pat).map(|parts| (parts, tf)))
    else {
        return Ok(None);
    };
    let (principal, term, rate) = if term_first {
        (&parts[0], &parts[1], &parts[2])
    } else {
        (&parts[0], &parts[2], &parts[1])
    };
    let Some(amount) = value_of(principal, catalog)? else {
        return Ok(None);
    };
    if amount.is_percent {
        return Ok(None);
    }
    let Some(years) = years_of(term, catalog) else {
        return Ok(None);
    };
    if years <= 0.0 || years > 1000.0 {
        return Ok(None);
    }
    let Some(percent) = scalar_of(rate, catalog) else {
        return Ok(None);
    };
    Ok(Some(Terms {
        principal: amount,
        years,
        rate: percent / 100.0,
    }))
}

/// The term in years.
fn years_of(tokens: &[Token], catalog: &dyn Catalog) -> Option<f64> {
    let duration = duration::read(tokens, catalog)?;
    let year = duration::year(catalog)?;
    Some(duration.years(&year))
}

/// The return on an investment: `500 invested 1000 returned`.
fn investment_return(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    if !Token::has_ident(tokens, "invested") && !Token::has_ident(tokens, "grew") {
        return Ok(None);
    }
    let rest = match tokens {
        [head @ .., a, b, Token::Op(Operator::Percent)]
            if !head.is_empty() && a.is_ident("as") && b.is_ident("a") =>
        {
            head
        }
        [head @ .., a, Token::Op(Operator::Percent)] if !head.is_empty() && a.is_ident("as") => {
            head
        }
        _ => tokens,
    };
    if let Some(parts) = operands_of_pat(rest, pat![_ "invested" _ "returned"]) {
        let Some(gain) = ratio(&parts[1], &parts[0], catalog) else {
            return Ok(None);
        };
        return Ok(percent_card((gain - 1.0) * 100.0, query, "Return"));
    }
    if rest.len() <= 3 {
        return Ok(None);
    }
    let Some(Token::Ident(lead)) = rest.first() else {
        return Ok(None);
    };
    let Some(periods) = match_map!(lead.as_str();
        "annual" | "annualized" | "yearly" => 1.0,
        "quarterly" => 4.0,
        "monthly" => 12.0,
        "weekly" => 52.0,
        "daily" => 365.0,
    ) else {
        return Ok(None);
    };
    if !rest[1].is_ident("return") || !rest[2].is_ident("on") {
        return Ok(None);
    }
    const RETURN_PATS: &[&[Pat]] = &[
        pat![_ "invested" _ "returned" "after" _],
        pat![_ "invested" _ "returned" "over" _],
        pat![_ "that" "grew" "to" _ "after" _],
        pat![_ "that" "grew" "to" _ "over" _],
    ];
    let Some(parts) = first_pat_match(&rest[3..], RETURN_PATS) else {
        return Ok(None);
    };
    let Some(gain) = ratio(&parts[1], &parts[0], catalog) else {
        return Ok(None);
    };
    if gain <= 0.0 {
        return Ok(None);
    }
    let Some(years) = years_of(&parts[2], catalog) else {
        return Ok(None);
    };
    if years <= 0.0 {
        return Ok(None);
    }
    let rate = gain.powf(1.0 / (years * periods)) - 1.0;
    Ok(percent_card(rate * 100.0, query, "Return"))
}

/// The capital whose yield pays a rate: `investment required for $50,000/year at 4%`.
fn investment_required(
    tokens: &[Token],
    query: &str,
    catalog: &dyn Catalog,
) -> Result<Option<CalcResult>, UnsupportedArea> {
    let Some(parts) = operands_of_pat(tokens, pat!["investment" "required" "for" _ "at" _ %])
    else {
        return Ok(None);
    };
    let Some(rate) = scalar_of(&parts[1], catalog) else {
        return Ok(None);
    };
    if rate <= 0.0 {
        return Ok(None);
    }
    let Some(mut yearly) = yearly_amount(&parts[0], catalog)? else {
        return Ok(None);
    };
    if yearly.is_percent {
        return Ok(None);
    }
    yearly.amount /= rate / 100.0;
    if !yearly.amount.is_finite() {
        return Ok(None);
    }
    Ok(Some(CalcResult::phrase(
        query,
        money_or_number_payload(&yearly),
        "Investment",
    )))
}

/// The amount a year, as `investment required for $50,000/year at 4%` writes it.
///
/// Upstream divides the money by the year and multiplies it back by one, which
/// cancels; the year is read here and dropped, and the money is kept.
fn yearly_amount(
    tokens: &[Token],
    catalog: &dyn Catalog,
) -> Result<Option<Value>, UnsupportedArea> {
    let mut amount_tokens = tokens;
    if tokens.len() >= 3 {
        let split = tokens.len() - 2;
        if tokens[split] == Token::Op(Operator::Divide) {
            if let Token::Ident(name) = &tokens[split + 1] {
                if duration::time_unit(name, catalog).is_some() {
                    amount_tokens = &tokens[..split];
                }
            }
        }
    }
    value_of(amount_tokens, catalog)
}

/// One amount as a multiple of another.
fn ratio(numerator: &[Token], denominator: &[Token], catalog: &dyn Catalog) -> Option<f64> {
    let numerator = value_of(numerator, catalog).ok().flatten();
    let denominator = value_of(denominator, catalog).ok().flatten();
    let (Some(numerator), Some(denominator)) = (numerator, denominator) else {
        return None;
    };
    if denominator.amount == 0.0 {
        return None;
    }
    Some(numerator.amount / denominator.amount)
}

/// The card of a percentage answer.
fn percent_card(value: f64, query: &str, badge: &str) -> Option<CalcResult> {
    if !value.is_finite() {
        return None;
    }
    Some(CalcResult::phrase(query, Payload::percentage(value), badge))
}
