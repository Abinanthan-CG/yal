use std::cmp::Ordering;
use std::collections::BTreeSet;

use proptest::prelude::*;
use tc_search::entry_naming::{EntryNaming, Sources};
use tc_search::fuzzy::{self, Candidate, Query as FuzzyQuery, Tier};
use tc_search::matcher::{self, Outcome, SearchSensitivity, SearchText};
use tc_search::order::{self, CategoryQuery, Entry, LauncherOrder, Query as OrderQuery, Signals};
use tc_search::ranking::{self, LauncherRankingStore, LauncherUsage, LauncherVisit};
use tc_search::relevance::{Role, SearchAlias, SearchFields, SearchRelevance};
use tc_search::romanization;

fn multilingual_char_strategy() -> impl Strategy<Value = char> {
    prop_oneof![
        3 => any::<char>(),
        3 => prop::sample::select(vec![
            'a', 'Z', '0', '9', ' ', '-', '_', '.', '/', '(', ')', '[', ']',
            'é', 'Ü', 'ñ', 'ß', 'å', 'ø', '\u{0301}', '\u{0308}',
            '微', '信', '网', '易', '云', '音', '乐', '系', '统',
            'メ', 'モ', '帳', 'っ', 'ゃ', 'ア', 'イ',
            'Т', 'е', 'л', 'г', 'р', 'а', 'м', 'Ж', 'Щ',
            'α', 'β', 'γ', 'δ', 'Ω', 'Σ',
            '한', '글', '가', '나', '다',
            'Ａ', 'Ｂ', 'Ｃ', '１', '２', '　',
            '\u{00AD}', '\u{200B}', '\u{200E}', '\u{FEFF}',
            '🚀', '🔥', '👨', '\u{200D}', '💻',
        ]),
    ]
}

fn multilingual_string(max_len: usize) -> impl Strategy<Value = String> {
    proptest::collection::vec(multilingual_char_strategy(), 0..=max_len)
        .prop_map(|chars| chars.into_iter().collect())
}

fn adversarial_frecency() -> impl Strategy<Value = f64> {
    prop_oneof![
        Just(f64::NAN),
        Just(f64::INFINITY),
        Just(f64::NEG_INFINITY),
        Just(0.0),
        Just(-0.0),
        Just(1.0),
        Just(-100.0),
        Just(1e100),
        0.0f64..10_000.0f64,
    ]
}

#[derive(Debug, Clone)]
struct GeneratedItem {
    name: String,
    alternates: Vec<String>,
    subtitle: Option<String>,
    keywords: Vec<String>,
    alias: Option<String>,
    frecency: f64,
    search_terms: Vec<String>,
    priority: i32,
    boosted_terms: BTreeSet<String>,
}

impl GeneratedItem {
    fn to_entry(&self, distinct_id: usize) -> Entry {
        let unique_title = format!("{}#{distinct_id}", self.name);
        let mut sources = Sources::new(&unique_title);
        sources.alternate_titles = self.alternates.clone();
        sources.subtitle = self.subtitle.clone();
        sources.keywords = self.keywords.clone();
        let profile = EntryNaming::profile(&sources);
        let signals = Signals {
            alias: self
                .alias
                .as_ref()
                .map(|alias| SearchText::new(alias, false)),
            usage: LauncherUsage {
                frecency: self.frecency,
                search_terms: self.search_terms.clone(),
            },
            priority: self.priority,
            title: unique_title,
            boosted_terms: self.boosted_terms.clone(),
        };
        Entry::new(profile, signals)
    }
}

fn generated_item_strategy() -> impl Strategy<Value = GeneratedItem> {
    (
        prop_oneof![
            multilingual_string(24),
            prop::sample::select(vec![
                "Safari".to_string(),
                "Slack".to_string(),
                "System Settings".to_string(),
                "Visual Studio Code".to_string(),
                "微信".to_string(),
                "Телеграм".to_string(),
                "Café 2".to_string(),
                "Café 10".to_string(),
            ]),
        ],
        proptest::collection::vec(multilingual_string(16), 0..=2),
        proptest::option::of(multilingual_string(16)),
        proptest::collection::vec(multilingual_string(16), 0..=2),
        proptest::option::of(multilingual_string(12)),
        adversarial_frecency(),
        proptest::collection::vec(
            prop_oneof![
                multilingual_string(12),
                prop::sample::select(vec![
                    "s".to_string(),
                    "sa".to_string(),
                    "saf".to_string(),
                    "safari".to_string(),
                    "sys".to_string(),
                    "wei".to_string(),
                    "cafe".to_string(),
                ]),
            ],
            0..=3,
        ),
        -5i32..=10i32,
        proptest::collection::btree_set(
            prop::sample::select(vec![
                "s".to_string(),
                "sa".to_string(),
                "saf".to_string(),
                "safari".to_string(),
                "sys".to_string(),
                "cafe".to_string(),
            ]),
            0..=2,
        ),
    )
        .prop_map(
            |(
                name,
                alternates,
                subtitle,
                keywords,
                alias,
                frecency,
                search_terms,
                priority,
                boosted_terms,
            )| GeneratedItem {
                name,
                alternates,
                subtitle,
                keywords,
                alias,
                frecency,
                search_terms,
                priority,
                boosted_terms,
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        cases: 384,
        ..ProptestConfig::default()
    })]

    // 1. Arbitrary multilingual UTF-8 strings never panic across fold, romanization,
    //    Query::new, EntryNaming, fuzzy::match_query, matcher::match_text, and natural_compare.
    #[test]
    fn utf8_multilingual_pipeline_never_panics(
        raw_query in multilingual_string(48),
        raw_candidate in multilingual_string(64),
        raw_sub in proptest::option::of(multilingual_string(32)),
        raw_alts in proptest::collection::vec(multilingual_string(24), 0..=3),
        raw_kws in proptest::collection::vec(multilingual_string(24), 0..=3),
    ) {
        let folded_q = fuzzy::normalized(&raw_query);
        let folded_c = fuzzy::normalized(&raw_candidate);
        // Folding is idempotent.
        prop_assert_eq!(&folded_q, &fuzzy::normalized(&folded_q));
        prop_assert_eq!(&folded_c, &fuzzy::normalized(&folded_c));

        let _ = romanization::latin(&raw_query);
        let _ = romanization::latin(&raw_candidate);

        let fq = FuzzyQuery::new(&raw_query);
        let fc = Candidate::new(&raw_candidate);
        let _ = fuzzy::match_query(&fq, &fc);
        let _ = fuzzy::score(&fq, &fc);

        let sq_latin = SearchText::new(&raw_query, true);
        let sq_typed = SearchText::new(&raw_query, false);
        let sc_latin = SearchText::new(&raw_candidate, true);
        let sc_typed = SearchText::new(&raw_candidate, false);
        let _ = matcher::match_text(&sq_latin, &sc_latin);
        let _ = matcher::match_text(&sq_typed, &sc_typed);

        let mut sources = Sources::new(&raw_candidate)
            .with_alternate_titles(raw_alts)
            .with_keywords(raw_kws);
        sources.subtitle = raw_sub;
        let profile = EntryNaming::profile(&sources);
        let order_q = OrderQuery::new(&raw_query);
        let entry = Entry::new(profile, Signals::default());
        let _ = LauncherOrder::ranked(&[entry], &order_q, SearchSensitivity::Low, 10);

        let cat_q = CategoryQuery::new(&raw_query);
        let _ = cat_q.matches(&fc);

        let cmp_ab = order::natural_compare(&raw_query, &raw_candidate);
        let cmp_ba = order::natural_compare(&raw_candidate, &raw_query);
        prop_assert_eq!(cmp_ab, cmp_ba.reverse());
        prop_assert_eq!(order::natural_compare(&raw_query, &raw_query), Ordering::Equal);
    }

    // 2. natural_compare obeys strict weak ordering (irreflexivity, antisymmetry,
    //    transitivity, and transitivity of equivalence) on arbitrary UTF-8 & digit runs.
    #[test]
    fn natural_compare_obeys_strict_weak_ordering(
        a in multilingual_string(32),
        b in multilingual_string(32),
        c in multilingual_string(32),
    ) {
        prop_assert_eq!(order::natural_compare(&a, &a), Ordering::Equal);
        prop_assert_eq!(order::natural_compare(&b, &b), Ordering::Equal);
        prop_assert_eq!(order::natural_compare(&c, &c), Ordering::Equal);

        let ab = order::natural_compare(&a, &b);
        let ba = order::natural_compare(&b, &a);
        let bc = order::natural_compare(&b, &c);
        let cb = order::natural_compare(&c, &b);
        let ac = order::natural_compare(&a, &c);
        let ca = order::natural_compare(&c, &a);

        prop_assert_eq!(ab, ba.reverse());
        prop_assert_eq!(bc, cb.reverse());
        prop_assert_eq!(ac, ca.reverse());

        if ab == Ordering::Less && bc == Ordering::Less {
            prop_assert_eq!(ac, Ordering::Less);
        }
        if ab == Ordering::Greater && bc == Ordering::Greater {
            prop_assert_eq!(ac, Ordering::Greater);
        }
        if ab == Ordering::Equal && bc == Ordering::Equal {
            prop_assert_eq!(ac, Ordering::Equal);
        }
    }

    // 3. LauncherOrder::ranked & by_usage never panic, are deterministic, and are
    //    permutation-invariant (strict weak ordering across all 6 permutations of triples).
    #[test]
    fn launcher_order_ranked_and_by_usage_strict_weak_ordering(
        item_a in generated_item_strategy(),
        item_b in generated_item_strategy(),
        item_c in generated_item_strategy(),
        query_raw in prop_oneof![
            multilingual_string(16),
            prop::sample::select(vec![
                "s".to_string(),
                "sa".to_string(),
                "saf".to_string(),
                "safari".to_string(),
                "sys".to_string(),
                "wei".to_string(),
                "cafe".to_string(),
                "".to_string(),
            ]),
        ],
        sens_idx in 0usize..3usize,
    ) {
        let sensitivity = match sens_idx {
            0 => SearchSensitivity::Low,
            1 => SearchSensitivity::Medium,
            _ => SearchSensitivity::High,
        };
        let query = OrderQuery::new(&query_raw);

        // Give each entry a distinct suffix `#0`, `#1`, `#2` so `collate` never has an
        // unresolved tie that falls back to slice position.
        let a = item_a.to_entry(0);
        let b = item_b.to_entry(1);
        let c = item_c.to_entry(2);

        let perms = [
            vec![a.clone(), b.clone(), c.clone()],
            vec![a.clone(), c.clone(), b.clone()],
            vec![b.clone(), a.clone(), c.clone()],
            vec![b.clone(), c.clone(), a.clone()],
            vec![c.clone(), a.clone(), b.clone()],
            vec![c, b, a],
        ];

        let baseline_ranked: Vec<String> =
            LauncherOrder::ranked(&perms[0], &query, sensitivity, 10)
                .into_iter()
                .map(|e| e.signals.title.clone())
                .collect();
        let baseline_usage: Vec<String> = LauncherOrder::by_usage(&perms[0])
            .into_iter()
            .map(|e| e.signals.title.clone())
            .collect();

        for perm in &perms[1..] {
            let ranked_titles: Vec<String> =
                LauncherOrder::ranked(perm, &query, sensitivity, 10)
                    .into_iter()
                    .map(|e| e.signals.title.clone())
                    .collect();
            prop_assert_eq!(&ranked_titles, &baseline_ranked);

            let usage_titles: Vec<String> = LauncherOrder::by_usage(perm)
                .into_iter()
                .map(|e| e.signals.title.clone())
                .collect();
            prop_assert_eq!(&usage_titles, &baseline_usage);
        }
    }

    // 4. fuzzy::score & match_query: tier monotonicity (Exact > Prefix > WordStart > Substring),
    //    empty query matches everything, and query longer than candidate never matches.
    #[test]
    fn fuzzy_tier_monotonicity_and_length_bounds(
        token_chars in proptest::collection::vec(
            prop::sample::select(('a'..='z').collect::<Vec<char>>()),
            1..=12
        ),
        prefix_chars in proptest::collection::vec(
            prop::sample::select(('a'..='z').collect::<Vec<char>>()),
            1..=8
        ),
        suffix_chars in proptest::collection::vec(
            prop::sample::select(('a'..='z').collect::<Vec<char>>()),
            1..=8
        ),
    ) {
        let q_str: String = token_chars.into_iter().collect();
        let pre_str: String = prefix_chars.into_iter().collect();
        let suf_str: String = suffix_chars.into_iter().collect();

        // Ensure `pre_str` does not contain `q_str` so the first occurrence in word-start
        // and substring candidates lands where we expect.
        prop_assume!(!pre_str.contains(&q_str));
        prop_assume!(!format!("{pre_str}{q_str}").starts_with(&q_str));

        let q = FuzzyQuery::new(&q_str);

        // Empty query always matches with Tier::Exact and query_length == 0.
        let empty_q = FuzzyQuery::new("");
        let exact_cand = Candidate::new(&q_str);
        let empty_match = fuzzy::match_query(&empty_q, &exact_cand).expect("empty query matches");
        prop_assert_eq!(empty_match.tier, Tier::Exact);
        prop_assert_eq!(empty_match.query_length, 0);

        // Query longer than candidate never matches in fuzzy or matcher.
        let longer_q_str = format!("{q_str}{suf_str}");
        let longer_fq = FuzzyQuery::new(&longer_q_str);
        prop_assert!(fuzzy::match_query(&longer_fq, &exact_cand).is_none());
        prop_assert!(matcher::match_text(
            &SearchText::new(&longer_q_str, false),
            &SearchText::new(&q_str, false),
        )
        .is_none());

        // Construct candidates of identical length for Prefix, WordStart, and Substring,
        // plus the Exact candidate.
        let pad_len = pre_str.len() + 1 + suf_str.len();
        let pad: String = std::iter::repeat_n('z', pad_len).collect();
        let prefix_cand = Candidate::new(&format!("{q_str}{pad}"));
        let word_start_cand = Candidate::new(&format!("{pre_str} {q_str}{suf_str}"));
        let substring_cand = Candidate::new(&format!("{pre_str}x{q_str}{suf_str}"));

        // Only compare when `q_str` wasn't accidentally created inside `pre_str + "x"`.
        if !format!("{pre_str}x").contains(&q_str) {
            let m_exact = fuzzy::match_query(&q, &exact_cand).expect("exact match");
            let m_prefix = fuzzy::match_query(&q, &prefix_cand).expect("prefix match");
            let m_word = fuzzy::match_query(&q, &word_start_cand).expect("word-start match");
            let m_sub = fuzzy::match_query(&q, &substring_cand).expect("substring match");

            prop_assert_eq!(m_exact.tier, Tier::Exact);
            prop_assert_eq!(m_prefix.tier, Tier::Prefix);
            prop_assert_eq!(m_word.tier, Tier::WordStart);
            prop_assert_eq!(m_sub.tier, Tier::Substring);

            let s_exact = fuzzy::raw_score(&m_exact);
            let s_prefix = fuzzy::raw_score(&m_prefix);
            let s_word = fuzzy::raw_score(&m_word);
            let s_sub = fuzzy::raw_score(&m_sub);

            prop_assert!(s_exact > s_prefix);
            prop_assert!(s_prefix > s_word);
            prop_assert!(s_word > s_sub);
        }
    }

    // 5. matcher::match_text alignment score bounds and sensitivity monotonicity.
    #[test]
    fn matcher_score_bounds_and_sensitivity_monotonicity(
        q_raw in multilingual_string(24),
        t_raw in multilingual_string(48),
    ) {
        let q = SearchText::new(&q_raw, true);
        let t = SearchText::new(&t_raw, true);
        let outcome = matcher::match_text(&q, &t);

        if q.is_empty() {
            prop_assert!(outcome.is_none());
        } else if q.units() == t.units() {
            prop_assert_eq!(outcome, Some(Outcome::Exact));
        }

        if let Some(out) = outcome {
            let q_len = q.units().len();
            let low = SearchSensitivity::Low.accepts(&out, q_len);
            let med = SearchSensitivity::Medium.accepts(&out, q_len);
            let high = SearchSensitivity::High.accepts(&out, q_len);
            // High => Medium => Low
            if high {
                prop_assert!(med);
            }
            if med {
                prop_assert!(low);
            }
            if let Outcome::Scored { score, skipped } = out {
                let ceiling = 4 + 3 * (q_len.saturating_sub(1) as i64);
                prop_assert!(score >= 1 && score <= ceiling);
                prop_assert!(skipped <= q_len);
            }
        }
    }

    // 6. Ranking store: visit decay monotonicity (older anchor <= newer anchor,
    //    floors cleanly at 1.0, never produces NaN/Inf, term window & limit respected).
    #[test]
    fn ranking_store_decay_monotonicity_and_finiteness(
        base_time in -1e9f64..1e10f64,
        dt1 in 0.0f64..1e8f64,
        dt2 in 0.0f64..1e8f64,
        anchor_delta in 0.0f64..1e8f64,
        queries in proptest::collection::vec(multilingual_string(80), 1..=6),
    ) {
        let t0 = base_time;
        let t1 = t0 + dt1;
        let t2 = t1 + dt2;

        // Direct frecency(anchor, at) properties across extreme & normal anchors.
        let older_anchor = t0 + 50_000.0;
        let newer_anchor = older_anchor + anchor_delta;
        let f_older = ranking::frecency(older_anchor, t1);
        let f_newer = ranking::frecency(newer_anchor, t1);
        prop_assert!(f_older.is_finite() && f_older >= 1.0);
        prop_assert!(f_newer.is_finite() && f_newer >= 1.0);
        prop_assert!(f_older <= f_newer);

        // Time advancing monotonically decreases or maintains frecency down to 1.0.
        let f_at_t1 = ranking::frecency(newer_anchor, t1);
        let f_at_t2 = ranking::frecency(newer_anchor, t2);
        prop_assert!(f_at_t2 <= f_at_t1);
        prop_assert!(f_at_t2 >= 1.0);

        // Store visits never produce NaN/Inf and cap search_terms at TERM_LIMIT (3).
        let mut store = LauncherRankingStore::in_memory();
        let mut cur_time = t0;
        for q in &queries {
            store.visit("app:test", Some(q), cur_time);
            let usage = store.usage("app:test", cur_time);
            prop_assert!(usage.frecency.is_finite());
            prop_assert!(usage.frecency >= 1.0 + ranking::VISIT_WEIGHT - 1e-6);
            prop_assert!(usage.search_terms.len() <= ranking::TERM_LIMIT);
            for term in &usage.search_terms {
                prop_assert!(!term.is_empty());
                prop_assert!(term.chars().count() <= ranking::QUERY_LIMIT);
            }
            cur_time += 1000.0;
        }

        // Far future always floors cleanly at 1.0 and gates off search terms.
        let far_future = cur_time + 500.0 * 86_400.0;
        let usage_far = store.usage("app:test", far_future);
        prop_assert_eq!(usage_far.frecency, 1.0);
        prop_assert!(usage_far.search_terms.is_empty());

        // Extreme anchors never overflow to Inf or NaN.
        for extreme in [f64::MIN, -1e300, 0.0, 1e300, f64::MAX] {
            let f = ranking::frecency(extreme, t0);
            prop_assert!(f.is_finite() && f >= 1.0);
            let v = LauncherVisit {
                anchor: extreme,
                opened_at: t0,
                search_terms: vec!["x".to_string()],
            };
            let u = ranking::usage_of(Some(&v), t0);
            prop_assert!(u.frecency.is_finite() && u.frecency >= 1.0);
        }
    }

    // 7. SearchRelevance cell & shape bounds: shape stays within 0..=SHAPE_SPAN (99)
    //    so it never crosses cell boundaries.
    #[test]
    fn search_relevance_shape_never_escapes_cell(
        q_raw in multilingual_string(24),
        name_raw in multilingual_string(32),
        owner_raw in multilingual_string(32),
    ) {
        let fq = FuzzyQuery::new(&q_raw);
        let cand = Candidate::new(&name_raw);
        if let Some(m) = fuzzy::match_query(&fq, &cand) {
            let shape = SearchRelevance::shape(&m);
            prop_assert!((0..=SearchRelevance::SHAPE_SPAN).contains(&shape));
        }

        let fields = SearchFields::new(vec![
            SearchAlias::owner(owner_raw),
            SearchAlias::name(name_raw),
        ]);
        let quality = SearchRelevance::quality_folded(&fq, &fields);
        if fq.is_empty() {
            prop_assert_eq!(quality, Some(0));
        } else if let Some(q_score) = quality {
            prop_assert!(q_score >= SearchRelevance::cell(Role::Name, Tier::Subsequence).unwrap_or(0));
        }
    }
}
