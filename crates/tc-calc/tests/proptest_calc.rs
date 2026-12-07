use std::sync::Arc;

use jiff::tz::TimeZone;
use jiff::Timestamp;
use proptest::prelude::*;
use tc_calc::{
    evaluate_with_context, swap_units_query, CalcContext, CalcOutcome, ExchangeRates, Formatter,
    FullCatalog, Payload,
};

fn pinned_context(last_answer: Option<f64>) -> CalcContext {
    let ts: Timestamp = "2026-11-22T15:39:00Z".parse().expect("valid timestamp");
    let tz = TimeZone::get("Asia/Kolkata").expect("valid tz");
    CalcContext::fixed(ts, tz)
        .with_rates(Some(Arc::new(ExchangeRates::bundled())))
        .with_last_answer(last_answer)
}

/// Checks whether a calculator card's display or copy_text leaked a numeric `NaN` or `Inf`.
fn has_nan_or_inf_leak(text: &str, source_badge: Option<&str>) -> bool {
    // Quoted-text utility cards (`Text` source badge) echo user-quoted text verbatim.
    if source_badge == Some("Text") {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    for raw_tok in lower.split(|c: char| {
        c.is_whitespace() || matches!(c, '(' | ')' | ',' | '/' | ':' | ';' | '[' | ']')
    }) {
        let tok =
            raw_tok.trim_matches(|c: char| matches!(c, '+' | '-' | '$' | '€' | '£' | '₹' | '%'));
        if matches!(
            tok,
            "nan" | "inf" | "infinity" | "infpx" | "nanpx" | "infrem" | "infin"
        ) || tok.starts_with("inf") && !tok.chars().all(|c| c.is_ascii_alphabetic())
            || tok.starts_with("nan") && !tok.chars().all(|c| c.is_ascii_alphabetic())
        {
            return true;
        }
    }
    lower.contains("nan") || lower.contains("inf")
}

fn adversarial_calc_token() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![
        "0",
        "1",
        "-1",
        "42",
        "3.14159",
        "1e100",
        "1e308",
        "1e-308",
        "0xff",
        "0b1010",
        "nan",
        "inf",
        "-inf",
        "NaN",
        "Infinity",
        "ans",
        "ANS",
        "+",
        "-",
        "*",
        "/",
        "^",
        "%",
        "(",
        ")",
        "×",
        "÷",
        "→",
        "->",
        "=",
        ";",
        ",",
        "km",
        "mm",
        "kg",
        "lb",
        "c",
        "f",
        "k",
        "rankine",
        "dbm",
        "watts",
        "chain",
        "fortnight",
        "nibble",
        "bits",
        "l/s",
        "gpm",
        "rem",
        "px",
        "ppi",
        "min/km",
        "km/h",
        "mph",
        "hz",
        "note",
        "usd",
        "eur",
        "inr",
        "btc",
        "cents",
        "pence",
        "to",
        "in",
        "as",
        "into",
        "of",
        "on",
        "off",
        "at",
        "for",
        "every",
        "from",
        "until",
        "till",
        "since",
        "between",
        "and",
        "split",
        "people",
        "ago",
        "today",
        "tomorrow",
        "now",
        "unix",
        "timespan",
        "improper",
        "mixed",
        "fraction",
        "nearest",
        "dp",
        "#ff6347",
        "#12F999",
        "rgb(255, 0, 128)",
        "oklch(0.7 0.2 150)",
        "hsl(120, 50%, 50%)",
        "molar mass of",
        "C6H12O6",
        "H999999999",
        "transfer",
        "1 TB",
        "100 Mbps",
        "time in",
        "tokyo",
        "london",
        "utc+5:30",
        "monday",
        "weeks",
        "days",
        "hours",
        "minutes",
        "business days",
        "workdays",
        "cup",
        "flour",
        "grams",
        "6'2\"",
        "2026-12-25",
        " Café ",
        " 微信 ",
        " 🚀 ",
        "\u{200B}",
    ])
}

fn adversarial_query_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        // Free-form arbitrary Unicode up to 200 chars
        proptest::collection::vec(any::<char>(), 0..=200)
            .prop_map(|chars| chars.into_iter().collect::<String>()),
        // Structured adversarial token soup (1..=14 tokens)
        proptest::collection::vec(adversarial_calc_token(), 1..=14)
            .prop_map(|tokens| tokens.join(" ")),
        // Adversarial variable assignments & `ans` chains
        (
            adversarial_calc_token(),
            adversarial_calc_token(),
            adversarial_calc_token(),
        )
            .prop_map(|(a, b, c)| format!("x = {a} {b}; ans + x * {c}")),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        cases: 256,
        ..ProptestConfig::default()
    })]

    // 1. Arbitrary Unicode & adversarial token mixtures with last_answer: None and Some(10.0)
    //    never panic, never hang, and never emit NaN or Inf in display or copy_text.
    #[test]
    fn evaluate_with_context_never_panics_or_leaks_nan_inf(
        query in adversarial_query_strategy(),
    ) {
        for last_ans in [None, Some(10.0), Some(-0.0), Some(1e150)] {
            let ctx = pinned_context(last_ans);
            let outcome = evaluate_with_context(&query, &FullCatalog, &ctx);
            if let CalcOutcome::Card(card) = &outcome {
                if let Payload::Value { display, copy_text } = &card.payload {
                    prop_assert!(
                        !has_nan_or_inf_leak(display, card.source_badge.as_deref()),
                        "NaN/Inf leaked in display `{display}` for query `{query}` (last_answer={last_ans:?})"
                    );
                    prop_assert!(
                        !has_nan_or_inf_leak(copy_text, card.source_badge.as_deref()),
                        "NaN/Inf leaked in copy_text `{copy_text}` for query `{query}` (last_answer={last_ans:?})"
                    );
                }
            }
        }
        let _ = swap_units_query(&query);
    }

    // 2. Deeply nested parentheses up to n = 256 and extreme date/time/timezone/unit numbers
    //    never panic, never stack-overflow, and never emit NaN/Inf.
    #[test]
    fn extreme_nesting_dates_and_overflow_queries_stay_safe(
        depth in 1usize..=256usize,
        extreme_i64 in any::<i64>(),
        extreme_f64 in prop_oneof![
            Just(0.0),
            Just(-0.0),
            Just(1e-310),
            Just(1e-300),
            Just(1e100),
            Just(1e305),
            Just(1e307),
            Just(1e308),
            Just(f64::MAX),
            Just(f64::MIN),
            -1e308f64..1e308f64,
        ],
    ) {
        let ctx = pinned_context(Some(10.0));

        // Deeply nested parentheses (balanced and unbalanced)
        let balanced = format!("{}{}{}", "(".repeat(depth), "1+2", ")".repeat(depth));
        let unbalanced_open = format!("{}1+2", "(".repeat(depth));
        let unbalanced_close = format!("1+2{}", ")".repeat(depth));
        let nested_chem = format!(
            "molar mass of {}H999999999{}",
            "(".repeat(depth.min(40)),
            ")999999999".repeat(depth.min(40))
        );

        let queries = [
            balanced,
            unbalanced_open,
            unbalanced_close,
            nested_chem,
            format!("in {extreme_i64} days"),
            format!("in {extreme_i64} business days"),
            format!("in {extreme_i64} weeks"),
            format!("in {extreme_i64} months"),
            format!("in {extreme_i64} years"),
            format!("{extreme_i64} days ago"),
            format!("today + {extreme_i64} days"),
            format!("monday in {extreme_i64} weeks"),
            format!("unix {extreme_i64}"),
            format!("time in {extreme_i64} seconds"),
            format!("time in tokyo + {extreme_i64} hours"),
            format!("3:45pm + {extreme_f64} hours"),
            format!("{extreme_f64} mins to timespan"),
            format!("{extreme_f64} km + {extreme_f64} km to mm"),
            format!("{extreme_f64} usd + {extreme_f64} eur"),
            format!("${extreme_f64} in cents"),
            format!("{extreme_f64} dBm in watts"),
            format!("{extreme_f64} rankine in fahrenheit"),
            format!("{extreme_f64} chain in yards"),
            format!("{extreme_f64} fortnight in hours"),
            format!("{extreme_f64} byte in nibbles"),
            format!("{extreme_f64} l/s in l/min"),
            format!("{extreme_f64}rem in px"),
            format!("{extreme_f64} inches in px at {extreme_f64} ppi"),
            format!("{extreme_f64}'0\" to mm"),
            format!("{extreme_f64} cup flour in grams"),
            format!("0:{extreme_f64} min/km in km/h"),
            format!("{extreme_f64} km/h in min/km"),
            format!("transfer {extreme_f64} TB at 1 bps"),
            format!("ms from 1 to {extreme_f64} at 0.00001 every {extreme_f64} yr"),
        ];

        for q in &queries {
            let outcome = evaluate_with_context(q, &FullCatalog, &ctx);
            if let CalcOutcome::Card(card) = &outcome {
                if let Payload::Value { display, copy_text } = &card.payload {
                    prop_assert!(
                        !has_nan_or_inf_leak(display, card.source_badge.as_deref()),
                        "NaN/Inf leaked in display `{display}` for extreme query `{q}`"
                    );
                    prop_assert!(
                        !has_nan_or_inf_leak(copy_text, card.source_badge.as_deref()),
                        "NaN/Inf leaked in copy_text `{copy_text}` for extreme query `{q}`"
                    );
                }
            }
        }
    }

    // 3. Formatter::number_text & copy_text & display & currency invariants on finite f64:
    //    preserves negative sign for < 0.0, normalizes -0.0, and never emits NaN/Inf.
    #[test]
    fn formatter_number_text_preserves_sign_normalizes_neg_zero_and_stays_finite(
        value in prop_oneof![
            Just(0.0f64),
            Just(-0.0f64),
            Just(-1.0f64),
            Just(1.0f64),
            Just(f64::MIN_POSITIVE),
            Just(-f64::MIN_POSITIVE),
            Just(f64::MAX),
            Just(f64::MIN),
            -1e100f64..1e100f64,
            -1e-5f64..1e-5f64,
            any::<f64>().prop_filter("finite", |v| v.is_finite()),
        ],
    ) {
        prop_assert_eq!(Formatter::number_text(-0.0), "0.0");
        prop_assert_eq!(Formatter::number_text(0.0), "0.0");
        prop_assert_eq!(Formatter::copy_text(-0.0), "0");
        prop_assert_eq!(Formatter::currency(-0.0), "0.00");

        let num_text = Formatter::number_text(value);
        let copy_text = Formatter::copy_text(value);
        let disp_text = Formatter::display(value);
        let timespan_text = Formatter::timespan(value);

        for s in [&num_text, &copy_text, &disp_text, &timespan_text] {
            let lower = s.to_ascii_lowercase();
            prop_assert!(!lower.contains("nan"), "unexpected nan in `{s}` for {value}");
            prop_assert!(!lower.contains("inf"), "unexpected inf in `{s}` for {value}");
        }

        if value == 0.0 {
            prop_assert_eq!(num_text, "0.0");
            prop_assert!(!copy_text.starts_with('-'));
        } else if value < 0.0 {
            prop_assert!(
                num_text.starts_with('-'),
                "expected leading '-' in number_text({value}) = `{num_text}`"
            );
            let parsed: f64 = num_text.parse().expect("number_text parses back as f64");
            prop_assert!(parsed < 0.0 && parsed.is_finite());
        } else {
            prop_assert!(
                !num_text.starts_with('-'),
                "unexpected '-' in number_text({value}) = `{num_text}`"
            );
            let parsed: f64 = num_text.parse().expect("number_text parses back as f64");
            prop_assert!(parsed > 0.0 && parsed.is_finite());
        }
    }

    // 4. Color conversion round-trips & channel bounds across all CSS color formats.
    #[test]
    fn color_conversions_stay_in_bounds_and_round_trip(
        r in 0u8..=255u8,
        g in 0u8..=255u8,
        b in 0u8..=255u8,
        alpha_pct in 0u8..=100u8,
        delta_pct in 0u8..=100u8,
    ) {
        let ctx = pinned_context(None);
        let hex = format!("#{r:02X}{g:02X}{b:02X}");

        // Preview card has exact RGBA swatch.
        let preview = evaluate_with_context(&hex, &FullCatalog, &ctx);
        let card = preview.card().expect("valid hex always produces color card");
        prop_assert_eq!(card.color_swatch, Some([r, g, b, 255]));

        for target in [
            "hex", "hexa", "rgb", "rgba", "hsl", "hsla", "hwb", "hsv", "hsb", "lab", "lch",
            "oklab", "oklch", "cmyk",
        ] {
            let query = format!("{hex} as {target}");
            let out = evaluate_with_context(&query, &FullCatalog, &ctx);
            let disp = out.display().expect("conversion succeeds");
            prop_assert!(!has_nan_or_inf_leak(disp, None));
            let c = out.card().expect("card exists");
            prop_assert_eq!(c.color_swatch, Some([r, g, b, 255]));
        }

        // Perceptual spaces (oklch, oklab, lab) round-trip back to hex within 3/255 per channel.
        for space in ["oklch", "oklab", "lab"] {
            let intermediate = evaluate_with_context(&format!("{hex} as {space}"), &FullCatalog, &ctx)
                .display()
                .expect("space output")
                .to_string();
            let back = evaluate_with_context(&format!("{intermediate} as hex"), &FullCatalog, &ctx);
            let swatch = back
                .card()
                .and_then(|c| c.color_swatch)
                .expect("round-trip hex swatch");
            prop_assert!(
                (r as i32 - swatch[0] as i32).abs() <= 3
                    && (g as i32 - swatch[1] as i32).abs() <= 3
                    && (b as i32 - swatch[2] as i32).abs() <= 3,
                "{hex} -> {intermediate} ({space}) -> {swatch:?} drifted too far"
            );
        }

        // Alpha & manipulation functions never panic and always produce valid swatches.
        for expr in [
            format!("{hex} at {alpha_pct}%"),
            format!("lighten({hex}, {delta_pct}%)"),
            format!("darken({hex}, {delta_pct}%)"),
            format!("saturate({hex}, {delta_pct}%)"),
            format!("desaturate({hex}, {delta_pct}%)"),
            format!("invert({hex}) as hex"),
            format!("mix({hex}, #808080, {delta_pct}%) as rgb"),
        ] {
            let out = evaluate_with_context(&expr, &FullCatalog, &ctx);
            let disp = out.display().expect("transform produces card");
            prop_assert!(!has_nan_or_inf_leak(disp, None));
            prop_assert!(out.card().and_then(|c| c.color_swatch).is_some());
        }
    }

    // 5. Arithmetic identities: a + b == b + a, (a + b) - b ≈ a, a * 1 == a, a + 0 == a.
    #[test]
    fn arithmetic_identities_hold(
        a_cents in -1_000_000_000i64..=1_000_000_000i64,
        b_cents in -1_000_000_000i64..=1_000_000_000i64,
    ) {
        let ctx = pinned_context(None);
        let a = a_cents as f64 / 100.0;
        let b = b_cents as f64 / 100.0;
        let sa = format!("({a})");
        let sb = format!("({b})");

        let ab_out = evaluate_with_context(&format!("{sa} + {sb}"), &FullCatalog, &ctx);
        let ba_out = evaluate_with_context(&format!("{sb} + {sa}"), &FullCatalog, &ctx);
        prop_assert_eq!(ab_out.copy_text(), ba_out.copy_text());

        let mul_one = evaluate_with_context(&format!("{sa} * 1"), &FullCatalog, &ctx);
        let add_zero = evaluate_with_context(&format!("{sa} + 0"), &FullCatalog, &ctx);
        prop_assert_eq!(mul_one.copy_text(), add_zero.copy_text());

        let sub_b = evaluate_with_context(&format!("({sa} + {sb}) - {sb}"), &FullCatalog, &ctx);
        let got: f64 = sub_b
            .copy_text()
            .expect("valid evaluation")
            .parse()
            .expect("valid f64");
        prop_assert!(
            (got - a).abs() <= 1e-6,
            "({a} + {b}) - {b} evaluated to {got}, expected {a}"
        );
    }

    // 6. Unit conversion linearity & round-trip invariance across compatible pairs.
    #[test]
    fn unit_conversion_round_trip_and_linearity(
        amount in 0.001f64..1_000_000.0f64,
        pair_idx in 0usize..6usize,
    ) {
        let pairs = [
            ("m", "ft"),
            ("kg", "lb"),
            ("km/h", "mph"),
            ("L", "gal"),
            ("bar", "psi"),
            ("kW", "hp"),
        ];
        let (u1, u2) = pairs[pair_idx];
        let ctx = pinned_context(None);

        let q1 = format!("{amount} {u1} to {u2}");
        let out1 = evaluate_with_context(&q1, &FullCatalog, &ctx);
        let copy1 = out1.copy_text().expect("forward unit conversion succeeds");
        let num1_str = copy1.split_whitespace().next().expect("numeric prefix");
        let val1: f64 = num1_str.parse().expect("valid f64");

        let q2 = format!("{val1} {u2} to {u1}");
        let out2 = evaluate_with_context(&q2, &FullCatalog, &ctx);
        let copy2 = out2.copy_text().expect("reverse unit conversion succeeds");
        let num2_str = copy2.split_whitespace().next().expect("numeric prefix");
        let val2: f64 = num2_str.parse().expect("valid f64");

        let rel_err = ((val2 - amount) / amount).abs();
        prop_assert!(
            rel_err < 1e-6,
            "round-trip {amount} {u1} -> {val1} {u2} -> {val2} {u1} had rel_err={rel_err}"
        );
    }

    // 7. Inline variable assignments & `ans` chaining match direct evaluation and
    //    never treat non-finite text cards ("nan" / "inf") as numeric bindings.
    #[test]
    fn inline_variables_and_ans_chaining_invariants(
        x_val in -10_000i64..=10_000i64,
        y_val in -10_000i64..=10_000i64,
        ans_val in -10_000i64..=10_000i64,
    ) {
        let ctx = pinned_context(Some(ans_val as f64));
        let var_query = format!("x = {x_val}; y = {y_val}; x + y + ans");
        let direct_query = format!("({x_val}) + ({y_val}) + ({ans_val})");

        let var_out = evaluate_with_context(&var_query, &FullCatalog, &ctx);
        let direct_out = evaluate_with_context(&direct_query, &FullCatalog, &ctx);
        prop_assert_eq!(var_out.copy_text(), direct_out.copy_text());

        // Adversarial text cards yielding "nan" or "inf" must not bind as numeric variables.
        for bad in [
            r#"v = uppercase of "nan"; v + 1"#,
            r#"v = lowercase of "INF"; v * 2"#,
            r#"v = first 3 characters of "infinity"; v + 5"#,
        ] {
            let out = evaluate_with_context(bad, &FullCatalog, &ctx);
            prop_assert!(
                matches!(out, CalcOutcome::NoCard),
                "expected NoCard for `{bad}`, got {out:?}"
            );
        }
    }

    // 8. FX currency conversion reciprocity & finiteness across bundled currencies.
    #[test]
    fn fx_currency_conversion_reciprocity_and_finiteness(
        amount in 0.01f64..1_000_000.0f64,
        from_idx in 0usize..8usize,
        to_idx in 0usize..8usize,
    ) {
        let codes = ["USD", "EUR", "GBP", "JPY", "INR", "CAD", "AUD", "BTC"];
        let from = codes[from_idx];
        let to = codes[to_idx];
        let rates = ExchangeRates::bundled();

        let forward = rates.convert(amount, from, to).expect("forward rate exists");
        prop_assert!(forward.is_finite() && forward > 0.0);
        let back = rates.convert(forward, to, from).expect("reverse rate exists");
        prop_assert!(back.is_finite() && back > 0.0);
        let rel_err = ((back - amount) / amount).abs();
        prop_assert!(rel_err < 1e-9, "FX round-trip {from}->{to}->{from} rel_err={rel_err}");

        if from != to {
            let ctx = pinned_context(None);
            let q = format!("{amount:.2} {from} in {to}");
            let out = evaluate_with_context(&q, &FullCatalog, &ctx);
            let disp = out.display().expect("currency conversion produces card");
            prop_assert!(!has_nan_or_inf_leak(disp, None));
        }
    }
}
