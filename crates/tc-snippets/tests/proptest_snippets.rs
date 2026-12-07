use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use jiff::tz::Offset as TzOffset;
use jiff::Timestamp;
use proptest::prelude::*;
use tc_snippets::keyword::{Input, Keyword, SnippetKeywordPolicy, MAXIMUM_BUFFER_LENGTH, TIMEOUT};
use tc_snippets::markdown::SnippetMarkdownSerializer;
use tc_snippets::raycast::RaycastSnippetImport;
use tc_snippets::snippet::{Snippet, StoredSnippet};
use tc_snippets::template::{
    ExpansionContext, SnippetTemplateEngine, ValueEncoding, MAXIMUM_REFERENCE_DEPTH,
};
use unicode_segmentation::UnicodeSegmentation;

fn pinned_context(clipboard_history: Vec<String>, selection: String) -> ExpansionContext {
    let now: Timestamp = "2026-11-22T15:39:00Z".parse().expect("valid timestamp");
    let tz = TzOffset::from_seconds(5 * 3600 + 30 * 60).expect("valid offset");
    ExpansionContext::new(clipboard_history, selection, now, "en_US", tz)
        .with_uuid_factory(|| "00000000-0000-4000-8000-000000000000".to_string())
}

fn grapheme_count(text: &str) -> usize {
    text.graphemes(true).count()
}

fn rich_utf8_piece() -> impl Strategy<Value = String> {
    prop_oneof![
        proptest::collection::vec(any::<char>(), 0..=16)
            .prop_map(|chars| chars.into_iter().collect::<String>()),
        prop::sample::select(vec![
            "".to_string(),
            "---".to_string(),
            "---\r\nname: \"injected\"\r\n---".to_string(),
            "\r\n".to_string(),
            "\u{0301}\u{0308}".to_string(),
            "👨‍👩‍👧‍👦".to_string(),
            "🏳️‍🌈".to_string(),
            "微信 Café Телеграм 한글".to_string(),
            "\"quoted\" \\backslash \t tab".to_string(),
            "{".to_string(),
            "}".to_string(),
            "{unclosed".to_string(),
        ]),
    ]
}

fn template_fragment_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        rich_utf8_piece(),
        (-5i64..=10i64).prop_map(|off| format!("{{clipboard offset=\"{off}\"}}")),
        Just("{clipboard | uppercase | trim}".to_string()),
        Just("{selection | json-stringify}".to_string()),
        Just("{selection | percent-encode}".to_string()),
        Just("{uuid | lowercase}".to_string()),
        Just("{cursor}".to_string()),
        (
            any::<i64>(),
            prop::sample::select(vec!["m", "h", "d", "M", "y"]),
        )
            .prop_map(|(v, u)| format!("{{date offset=\"{v}{u}\"}}")),
        (
            any::<i64>(),
            any::<i64>(),
            prop::sample::select(vec!["date", "time", "datetime", "day"]),
        )
            .prop_map(|(v1, v2, kind)| format!("{{{kind} offset=\"{v1}y {v2}M\"}}")),
        rich_utf8_piece().prop_map(|fmt| format!("{{date format=\"{fmt}\"}}")),
        rich_utf8_piece().prop_map(|name| format!("{{argument name=\"{name}\"}}")),
        (rich_utf8_piece(), rich_utf8_piece())
            .prop_map(|(name, def)| format!("{{argument name=\"{name}\" default=\"{def}\"}}")),
        (0usize..8usize).prop_map(|idx| format!("{{snippet:node_{idx}}}")),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        cases: 256,
        ..ProptestConfig::default()
    })]

    // 1. Arbitrary template strings mixing placeholders, extreme i64 date offsets,
    //    combining marks, CRLF, and ZWJ emoji never panic and always maintain valid cursor offsets.
    #[test]
    fn template_expand_text_never_panics_and_cursor_offset_stays_in_bounds(
        fragments in proptest::collection::vec(template_fragment_strategy(), 0..=12),
        clip0 in rich_utf8_piece(),
        clip1 in rich_utf8_piece(),
        selection in rich_utf8_piece(),
        arg_val in rich_utf8_piece(),
        use_percent_encoding in any::<bool>(),
    ) {
        let template = fragments.join("");
        let ctx = pinned_context(vec![clip0, clip1], selection);
        let mut args = BTreeMap::new();
        args.insert("arg".to_string(), arg_val);
        let encoding = if use_percent_encoding {
            ValueEncoding::PercentEncoding
        } else {
            ValueEncoding::None
        };

        let _ = SnippetTemplateEngine::declared_arguments(&template);
        let result = SnippetTemplateEngine::expand_text(&template, &ctx, &args, encoding);
        if let Some(offset_from_end) = result.cursor_offset_from_end {
            let total_graphemes = grapheme_count(&result.text);
            prop_assert!(
                offset_from_end <= total_graphemes,
                "cursor_offset_from_end ({offset_from_end}) > grapheme_count ({total_graphemes})"
            );
        }
    }

    // 2. Random nested snippet reference graphs (including cycles of length 1..5 and chains
    //    deeper than MAXIMUM_REFERENCE_DEPTH) always terminate, never panic, and keep cursor
    //    grapheme offsets valid even when combining marks merge across snippet boundaries.
    #[test]
    fn nested_snippet_reference_graphs_with_cycles_and_deep_chains_always_terminate(
        edges in proptest::collection::vec((0usize..8usize, 0usize..8usize), 8..=16),
        prefixes in proptest::collection::vec(
            prop::sample::select(vec![
                "a".to_string(),
                "e\u{0301}".to_string(),
                "\r".to_string(),
                "\n".to_string(),
                "👨\u{200D}".to_string(),
                "💻".to_string(),
                "{cursor}".to_string(),
                "{selection}".to_string(),
            ]),
            8
        ),
        enabled_flags in proptest::collection::vec(any::<bool>(), 8),
        start_idx in 0usize..8usize,
    ) {
        let node_count = MAXIMUM_REFERENCE_DEPTH + 3;
        let mut snippets = Vec::with_capacity(node_count);
        for i in 0..8 {
            let (t1, t2) = edges[i];
            let body = format!(
                "{}{{snippet:node_{t1}}}{{cursor}}{{snippet:node_{t2}}}\u{0301}",
                prefixes[i]
            );
            let s = Snippet::with_options(
                format!("node_{i}"),
                body.clone(),
                Some(format!("!k{i}")),
                enabled_flags[i],
                false,
            );
            let path = format!("snippets/node_{i}.md");
            snippets.push(StoredSnippet::for_content(path, s, &body));
        }

        let ctx = pinned_context(vec!["clip\r".to_string()], "\nsel\u{0301}".to_string());
        let args = BTreeMap::new();
        let result = SnippetTemplateEngine::expand(&snippets[start_idx], &snippets, &ctx, &args);
        let total_graphemes = grapheme_count(&result.text);
        if let Some(offset_from_end) = result.cursor_offset_from_end {
            prop_assert!(
                offset_from_end <= total_graphemes,
                "nested cursor_offset_from_end ({offset_from_end}) > grapheme_count ({total_graphemes})"
            );
        }
    }

    // 3. Markdown frontmatter serialize -> parse round-trip on arbitrary valid Snippet
    //    names, keywords, flags, and bodies (including `---`, quotes, `\r\n`, Unicode)
    //    preserves every field cleanly without key injection.
    #[test]
    fn markdown_frontmatter_serialize_parse_round_trip(
        name_core in rich_utf8_piece(),
        keyword in proptest::option::of(rich_utf8_piece()),
        body_pieces in proptest::collection::vec(rich_utf8_piece(), 0..=6),
        is_enabled in any::<bool>(),
        shows_confirmation in any::<bool>(),
    ) {
        // Ensure the name has at least one non-whitespace character so it is a valid
        // non-blank snippet name (blank names fall back to filename by design).
        let name = if name_core.trim_matches(char::is_whitespace).is_empty() {
            format!("S{}", name_core)
        } else {
            name_core
        };
        let body = body_pieces.join("\n");
        let original = Snippet::with_options(
            name.clone(),
            body.clone(),
            keyword.clone(),
            is_enabled,
            shows_confirmation,
        );

        let serialized = SnippetMarkdownSerializer::serialize(&original);
        let parsed = SnippetMarkdownSerializer::parse(&serialized, Path::new("fallback-file.md"))
            .expect("serialized snippet must always parse back cleanly");

        prop_assert_eq!(&parsed.name, &name);
        prop_assert_eq!(&parsed.keyword, &keyword);
        prop_assert_eq!(parsed.is_enabled, is_enabled);
        prop_assert_eq!(parsed.shows_confirmation, shows_confirmation);
        prop_assert_eq!(&parsed.text, &body);
        prop_assert_eq!(parsed, original);
    }

    // 4. Arbitrary/corrupt Markdown input and slug generation never panic, and slug
    //    always produces a valid non-empty lowercase alphanumeric-and-hyphen stem.
    #[test]
    fn arbitrary_markdown_parse_and_slug_never_panic(
        raw in proptest::collection::vec(any::<char>(), 0..=160)
            .prop_map(|chars| chars.into_iter().collect::<String>()),
    ) {
        let _ = SnippetMarkdownSerializer::parse(&raw, Path::new("test-snippet.md"));
        let slug = SnippetMarkdownSerializer::slug(&raw);
        prop_assert!(!slug.is_empty());
        prop_assert!(!slug.starts_with('-'));
        prop_assert!(!slug.ends_with('-'));
        prop_assert!(!slug.contains("--"));
        prop_assert!(slug.chars().all(|c| c.is_alphanumeric() || c == '-'));
    }

    // 5. SnippetKeywordPolicy (KeywordBuffer): longest-match wins, reset() clears state,
    //    DeleteBackward handles multi-byte UTF-8 cleanly, and buffer is bounded.
    #[test]
    fn keyword_policy_longest_match_wins_and_reset_clears_state(
        stem_chars in proptest::collection::vec(
            prop::sample::select(('a'..='z').collect::<Vec<char>>()),
            2..=12
        ),
        lead_chars in proptest::collection::vec(
            prop::sample::select(('a'..='z').collect::<Vec<char>>()),
            1..=8
        ),
        noise in rich_utf8_piece(),
    ) {
        let short_kw: String = stem_chars.into_iter().collect();
        let lead: String = lead_chars.into_iter().collect();
        let long_kw = format!("{lead}{short_kw}");

        let mut policy = SnippetKeywordPolicy::new(vec![
            Keyword::new("short_id", &short_kw),
            Keyword::new("long_id", &long_kw),
        ]);

        let now = Duration::from_secs(10);

        // Typing noise then DeleteBackward then Reset leaves the buffer empty.
        let _ = policy.process(&Input::Text(noise), now);
        prop_assert!(policy.buffer().chars().count() <= MAXIMUM_BUFFER_LENGTH);
        let _ = policy.process(&Input::DeleteBackward, now);
        let _ = policy.process(&Input::Reset, now);
        prop_assert_eq!(policy.buffer(), "");

        // Typing the longer keyword in one shot matches the longest keyword (`long_id`)
        // even though `short_kw` is also a suffix of `long_kw`, and resets the buffer.
        let matched = policy
            .process(&Input::Text(long_kw.to_uppercase()), now)
            .expect("typing long_kw matches");
        prop_assert_eq!(matched.snippet_id, "long_id");
        prop_assert_eq!(&matched.keyword, &long_kw);
        prop_assert_eq!(matched.deletion_count, long_kw.chars().count());
        prop_assert_eq!(policy.buffer(), "");

        // Typing a prefix, waiting past TIMEOUT, and typing the rest does NOT match the full keyword.
        let _ = policy.process(&Input::Text(lead), now);
        let after_timeout = now + TIMEOUT + Duration::from_secs(1);
        let matched_after_timeout = policy
            .process(&Input::Text(short_kw), after_timeout)
            .expect("short_kw alone matches short_id after timeout reset");
        prop_assert_eq!(matched_after_timeout.snippet_id, "short_id");
    }

    // 6. RaycastSnippetImport never panics on arbitrary JSON values and preserves valid entries.
    #[test]
    fn raycast_import_never_panics_and_parses_valid_json(
        raw in rich_utf8_piece(),
        name_core in rich_utf8_piece(),
        text in rich_utf8_piece(),
        kw_core in rich_utf8_piece(),
    ) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
            let _ = RaycastSnippetImport::parse(&val);
        }

        let name = if name_core.trim_matches(char::is_whitespace).is_empty() {
            "ValidName".to_string()
        } else {
            name_core
        };
        let kw_trimmed = kw_core.trim_matches(char::is_whitespace).to_string();
        let val = serde_json::json!([
            {
                "title": name,
                "text": text,
                "keyword": kw_core,
            }
        ]);

        let parsed = RaycastSnippetImport::parse(&val);
        prop_assert_eq!(parsed.len(), 1);
        prop_assert_eq!(&parsed[0].name, &name);
        prop_assert_eq!(&parsed[0].text, &text);
        let expected_kw = if kw_trimmed.is_empty() {
            None
        } else {
            Some(kw_trimmed)
        };
        prop_assert_eq!(&parsed[0].keyword, &expected_kw);
    }
}
