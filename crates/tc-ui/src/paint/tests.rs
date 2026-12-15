use super::detail::{
    color_ramp_border, compute_color_ramp_rects, COLOR_RAMP_LABEL_GAP, COLOR_RAMP_TILE_GAP,
    COLOR_RAMP_TILE_HEIGHT,
};
use super::rows::format_calc_expression_spans;
use super::*;

#[test]
fn calc_expression_dims_connectors_and_formats_operators() {
    let (text, ranges) = format_calc_expression_spans("hours till 27 nov");
    assert_eq!(text, "hours till 27 nov");
    assert_eq!(ranges, vec![(6, 4)]); // "till"

    let (math, math_ranges) = format_calc_expression_spans("25 * 4 - 10 / 2");
    assert_eq!(math, "25 × 4 − 10 ÷ 2");
    assert_eq!(math_ranges.len(), 3);

    // Date slashes and hyphens stay untouched and bright.
    let (date, date_ranges) = format_calc_expression_spans("days till 2026-11-27");
    assert_eq!(date, "days till 2026-11-27");
    assert_eq!(date_ranges, vec![(5, 4)]); // only "till"
}

#[test]
fn color_ramp_rects_handle_empty_single_and_nine_step_ramps() {
    assert!(compute_color_ramp_rects(16.0, 100.0, 400.0, 0).is_empty());
    assert!(compute_color_ramp_rects(16.0, 100.0, 0.0, 9).is_empty());
    assert!(compute_color_ramp_rects(16.0, 100.0, -10.0, 3).is_empty());

    let single = compute_color_ramp_rects(16.0, 100.0, 320.0, 1);
    assert_eq!(single.len(), 1);
    assert!((single[0].left - 16.0).abs() < 1e-4);
    assert!((single[0].right - 336.0).abs() < 1e-4);
    assert!((single[0].bottom - single[0].top - COLOR_RAMP_TILE_HEIGHT).abs() < 1e-4);
    assert!((single[0].label_top - (single[0].bottom + COLOR_RAMP_LABEL_GAP)).abs() < 1e-4);

    let left = 16.0_f32;
    let top = 120.0_f32;
    let width = 392.0_f32;
    let tiles = compute_color_ramp_rects(left, top, width, 9);
    assert_eq!(tiles.len(), 9);
    let expected_w = (width - 8.0 * COLOR_RAMP_TILE_GAP) / 9.0;
    for (i, tile) in tiles.iter().enumerate() {
        assert!(tile.left >= left - 1e-4);
        assert!(tile.right <= left + width + 1e-4);
        assert!((tile.right - tile.left - expected_w).abs() < 1e-3);
        assert!((tile.top - top).abs() < 1e-4);
        assert!((tile.bottom - (top + COLOR_RAMP_TILE_HEIGHT)).abs() < 1e-4);
        assert!((tile.label_top - (tile.bottom + COLOR_RAMP_LABEL_GAP)).abs() < 1e-4);
        if i > 0 {
            let gap = tile.left - tiles[i - 1].right;
            assert!((gap - COLOR_RAMP_TILE_GAP).abs() < 1e-3);
        }
    }
    assert!((tiles[0].left - left).abs() < 1e-4);
    assert!((tiles[8].right - (left + width)).abs() < 1e-4);
}

#[test]
fn color_ramp_border_adapts_contrast_for_light_and_dark_swatches() {
    let light_swatch = [250, 250, 250, 255];
    let dark_swatch = [18, 18, 22, 255];

    for appearance in [Appearance::Dark, Appearance::Light] {
        let on_light = color_ramp_border(light_swatch, appearance);
        let on_dark = color_ramp_border(dark_swatch, appearance);
        let on_light_luma =
            0.2126 * on_light.red + 0.7152 * on_light.green + 0.0722 * on_light.blue;
        let on_dark_luma = 0.2126 * on_dark.red + 0.7152 * on_dark.green + 0.0722 * on_dark.blue;

        assert!(on_light.alpha > 0.0 && on_light.alpha < 0.5);
        assert!(on_dark.alpha > 0.0 && on_dark.alpha < 0.5);
        assert!(
            on_light_luma < 0.2,
            "bright swatch should use dark hairline border"
        );
        assert!(
            on_dark_luma > 0.8,
            "dark swatch should use light hairline border"
        );
    }
}

#[test]
fn utf16_slice_handles_ascii_reversed_empty_and_out_of_range() {
    assert_eq!(utf16_slice("hello world", 0, 5), "hello");
    assert_eq!(utf16_slice("hello world", 5, 0), "hello");
    assert_eq!(utf16_slice("hello world", 3, 3), "");
    assert_eq!(utf16_slice("", 0, 10), "");
    assert_eq!(utf16_slice("hello", 2, 999), "llo");
    assert_eq!(utf16_slice("hello", 100, 200), "");
}

#[test]
fn utf16_slice_is_safe_on_surrogate_pairs_and_mixed_cjk_emoji() {
    // "a😀b" => UTF-16 offsets: 'a'=0..1, '😀'=1..3, 'b'=3..4
    let s = "a😀b";
    assert_eq!(utf16_slice(s, 0, 1), "a");
    assert_eq!(utf16_slice(s, 1, 3), "😀");
    assert_eq!(utf16_slice(s, 3, 4), "b");
    assert_eq!(utf16_slice(s, 3, 1), "😀");
    // Mid-surrogate bounds include overlapping emoji cleanly without panicking.
    assert_eq!(utf16_slice(s, 1, 2), "😀");
    assert_eq!(utf16_slice(s, 2, 3), "😀");
    assert_eq!(utf16_slice(s, 2, 4), "😀b");

    // "🚀🔥✨" => '🚀'=0..2, '🔥'=2..4, '✨'=4..5
    let emojis = "🚀🔥✨";
    assert_eq!(utf16_slice(emojis, 0, 2), "🚀");
    assert_eq!(utf16_slice(emojis, 2, 4), "🔥");
    assert_eq!(utf16_slice(emojis, 1, 3), "🚀🔥");
    assert_eq!(utf16_slice(emojis, 4, 5), "✨");

    // "日本語😀test" => '日'=0..1, '本'=1..2, '語'=2..3, '😀'=3..5, "test"=5..9
    let mixed = "日本語😀test";
    assert_eq!(utf16_slice(mixed, 0, 3), "日本語");
    assert_eq!(utf16_slice(mixed, 3, 5), "😀");
    assert_eq!(utf16_slice(mixed, 4, 9), "😀test");
    assert_eq!(utf16_slice(mixed, 9, 4), "😀test");
    assert_eq!(utf16_slice(mixed, 0, 100), mixed);
}

#[test]
fn word_bounds_utf16_handles_words_whitespace_punct_cjk_and_surrogates() {
    assert_eq!(word_bounds_utf16("", 0), (0, 0));

    let ascii = "foo_bar   baz!!!";
    // "foo_bar" = 0..7, "   " = 7..10, "baz" = 10..13, "!!!" = 13..16
    assert_eq!(word_bounds_utf16(ascii, 0), (0, 7));
    assert_eq!(word_bounds_utf16(ascii, 4), (0, 7));
    assert_eq!(word_bounds_utf16(ascii, 8), (7, 10));
    assert_eq!(word_bounds_utf16(ascii, 11), (10, 13));
    assert_eq!(word_bounds_utf16(ascii, 14), (13, 16));
    // Out-of-bounds clamps to final run.
    assert_eq!(word_bounds_utf16(ascii, 999), (13, 16));

    // Surrogate pairs / emoji (Punct class): "hi 🚀🔥 ok"
    // "hi"=0..2, " "=2..3, "🚀"=3..5, "🔥"=5..7, " "=7..8, "ok"=8..10
    let with_emoji = "hi 🚀🔥 ok";
    assert_eq!(word_bounds_utf16(with_emoji, 3), (3, 7));
    // Mid-surrogate offset 4 inside '🚀' expands to the full emoji run without splitting.
    assert_eq!(word_bounds_utf16(with_emoji, 4), (3, 7));
    assert_eq!(word_bounds_utf16(with_emoji, 6), (3, 7));
    assert_eq!(utf16_slice(with_emoji, 3, 7), "🚀🔥");

    // CJK words are alphanumeric.
    let cjk = "日本語 テスト";
    assert_eq!(word_bounds_utf16(cjk, 1), (0, 3));
    assert_eq!(word_bounds_utf16(cjk, 3), (3, 4));
    assert_eq!(word_bounds_utf16(cjk, 5), (4, 7));
}

#[test]
fn detail_text_state_scroll_clamping_and_sync_body() {
    let mut state = DetailTextState {
        viewport_rect: Some((10.0, 20.0, 210.0, 120.0)), // height 100
        content_height: 260.0,                           // max_scroll 160
        ..DetailTextState::default()
    };
    assert_eq!(state.viewport_height(), 100.0);
    assert_eq!(state.max_scroll(), 160.0);
    assert!(state.contains_point(10.0, 20.0));
    assert!(state.contains_point(210.0, 120.0));
    assert!(!state.contains_point(9.0, 50.0));

    state.scroll_by(50.0);
    assert_eq!(state.scroll_offset, 50.0);
    state.scroll_by(500.0);
    assert_eq!(state.scroll_offset, 160.0);
    state.scroll_by(-999.0);
    assert_eq!(state.scroll_offset, 0.0);

    state.sync_body("initial body");
    state.scroll_by(42.0);
    state.selection = Some((2, 8));
    state.dragging = true;
    assert_eq!(state.selected_range(), Some((2, 8)));

    // Same body preserves scroll and selection.
    state.sync_body("initial body");
    assert_eq!(state.scroll_offset, 42.0);
    assert_eq!(state.selection, Some((2, 8)));
    assert!(state.dragging);

    // Different body resets scroll, selection, and dragging.
    state.sync_body("updated body");
    assert_eq!(state.scroll_offset, 0.0);
    assert_eq!(state.selection, None);
    assert!(!state.dragging);
    assert_eq!(state.selected_range(), None);

    // Degenerate selection returns None.
    state.selection = Some((5, 5));
    assert_eq!(state.selected_range(), None);
}

#[test]
fn shortcut_keycap_tokens_splits_chords_and_preserves_single_phrases() {
    assert_eq!(
        shortcut_keycap_tokens("Alt+Space"),
        vec!["Alt".to_string(), "Space".to_string()]
    );
    assert_eq!(
        shortcut_keycap_tokens("Ctrl+Alt+T"),
        vec!["Ctrl".to_string(), "Alt".to_string(), "T".to_string()]
    );
    assert_eq!(
        shortcut_keycap_tokens("Double-Tap Ctrl"),
        vec!["Double-Tap Ctrl".to_string()]
    );
    assert_eq!(
        shortcut_keycap_tokens("Double Alt"),
        vec!["Double Alt".to_string()]
    );
    assert_eq!(
        shortcut_keycap_tokens("Disabled"),
        vec!["Disabled".to_string()]
    );
    assert!(shortcut_keycap_tokens("   ").is_empty());
}

#[test]
fn idle_bitmap_retention_keeps_small_app_icons_and_drops_large_previews() {
    assert!(should_retain_bitmap_on_hide(20, 20));
    assert!(should_retain_bitmap_on_hide(32, 32));
    assert!(should_retain_bitmap_on_hide(48, 48));
    assert!(should_retain_bitmap_on_hide(64, 64));

    assert!(!should_retain_bitmap_on_hide(0, 32));
    assert!(!should_retain_bitmap_on_hide(32, 0));
    assert!(!should_retain_bitmap_on_hide(65, 64));
    assert!(!should_retain_bitmap_on_hide(440, 260));
}
