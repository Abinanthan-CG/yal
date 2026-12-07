use super::state::*;
use crate::theme::ThemePreset;

#[test]
fn every_settings_category_builds_non_overlapping_controls_within_bounds() {
    let snap = SettingsSnapshot {
        translate_provider: "OpenAI-Compatible".to_string(),
        action_hotkeys: vec![
            ActionHotkeyEntry {
                entry_id: "command:clipboard-history".to_string(),
                label: "Clipboard History".to_string(),
                shortcut: "Alt+V".to_string(),
            },
            ActionHotkeyEntry {
                entry_id: "command:screen-translate".to_string(),
                label: "Translate Screen (Lens)".to_string(),
                shortcut: "Ctrl+Alt+L".to_string(),
            },
        ],
        ..SettingsSnapshot::default()
    };

    let vp = SettingsViewState::viewport_rect();
    for cat in SettingsCategory::ALL {
        let mut st = SettingsViewState::new(snap.clone());
        st.category = cat;
        let layout = st.build_content_layout();
        assert!(
            !layout.blocks.is_empty(),
            "category {:?} should produce layout blocks",
            cat
        );
        for (i, (r1, _)) in layout.hits.iter().enumerate() {
            assert!(
                r1.left >= vp.left && r1.right <= vp.right,
                "hit target {i} in {:?} escaped viewport X: {:?}",
                cat,
                r1
            );
            for (r2, _) in layout.hits.iter().skip(i + 1) {
                let overlap_x = r1.left < r2.right && r2.left < r1.right;
                let overlap_y = r1.top < r2.bottom && r2.top < r1.bottom;
                assert!(
                    !(overlap_x && overlap_y),
                    "overlapping hit targets in {:?}: {:?} vs {:?}",
                    cat,
                    r1,
                    r2
                );
            }
        }
    }
}

#[test]
fn global_search_filters_across_all_categories_and_handles_empty_results() {
    let mut st = SettingsViewState::new(SettingsSnapshot::default());
    st.category = SettingsCategory::General;
    st.search_query = "deepl".to_string();
    let layout = st.build_content_layout();
    assert!(
        layout.hits.iter().any(|(_, t)| matches!(
            t,
            SettingsHitTarget::Action(SettingsEvent::SetTranslateProvider(_))
        )),
        "searching 'deepl' from General tab should surface Screen Translate provider control"
    );

    st.search_query = "zzz-definitely-no-setting-matches".to_string();
    let empty = st.build_content_layout();
    assert!(empty
        .blocks
        .iter()
        .any(|b| matches!(b, SettingsBlock::EmptySearch { .. })));
}

#[test]
fn hit_testing_resolves_close_sidebar_and_scrolled_controls() {
    let mut st = SettingsViewState::new(SettingsSnapshot::default());
    let layout = st.build_content_layout();

    let close = SettingsViewState::close_btn_rect();
    assert_eq!(
        st.hit_test((close.left + close.right) * 0.5, 20.0, &layout),
        Some(SettingsHitTarget::CloseWindow)
    );

    let sidebar = SettingsViewState::sidebar_item_rects();
    let (cat, rect) = sidebar[3];
    assert_eq!(cat, SettingsCategory::OcrColor);
    assert_eq!(
        st.hit_test(
            (rect.left + rect.right) * 0.5,
            (rect.top + rect.bottom) * 0.5,
            &layout
        ),
        Some(SettingsHitTarget::SidebarCategory(
            SettingsCategory::OcrColor
        ))
    );

    // Hit test a theme swatch card after scrolling down.
    st.scroll_offset = 24.0;
    let vp = SettingsViewState::viewport_rect();
    let (nordic_rect, _) = layout
        .hits
        .iter()
        .find(|(_, t)| *t == SettingsHitTarget::ThemeCard(ThemePreset::Nordic))
        .expect("Nordic theme card");
    let screen_y = vp.top + (nordic_rect.top + nordic_rect.bottom) * 0.5 - st.scroll_offset;
    assert_eq!(
        st.hit_test(
            (nordic_rect.left + nordic_rect.right) * 0.5,
            screen_y,
            &layout
        ),
        Some(SettingsHitTarget::ThemeCard(ThemePreset::Nordic))
    );

    let search_r = SettingsViewState::sidebar_search_rect();
    assert_eq!(
        st.hit_test(
            (search_r.left + search_r.right) * 0.5,
            (search_r.top + search_r.bottom) * 0.5,
            &layout
        ),
        Some(SettingsHitTarget::SidebarSearchFocus)
    );
}

#[test]
fn compute_centered_rect_clamps_cleanly_inside_high_dpi_work_area() {
    use windows::Win32::Foundation::RECT;

    // 1080p @ 100% DPI fits full 920x620 centered.
    let work_1080 = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    let (x, y, w, h) = super::compute_centered_rect_for_work_area(work_1080, 96.0);
    assert_eq!((w, h), (920, 620));
    assert_eq!((x, y), (500, 210));

    // Compact laptop 1366x728 @ 150% DPI (unclamped 1380x930) clamps inside margins.
    let work_small = RECT {
        left: 1920,
        top: 0,
        right: 1920 + 1366,
        bottom: 728,
    };
    let (sx, sy, sw, sh) = super::compute_centered_rect_for_work_area(work_small, 144.0);
    assert!(sw <= 1366 - 24 && sh <= 728 - 24);
    assert!(sx >= work_small.left && sx + sw <= work_small.right);
    assert!(sy >= work_small.top && sy + sh <= work_small.bottom);
}

#[test]
fn inline_edit_slots_resolve_focus_hits_for_translate_providers() {
    let snap = SettingsSnapshot {
        translate_provider: "OpenAI-Compatible".to_string(),
        ..SettingsSnapshot::default()
    };
    let mut st = SettingsViewState::new(snap);
    st.category = SettingsCategory::Translate;
    let layout = st.build_content_layout();
    assert_eq!(layout.edit_slots.len(), 3);
    let vp = SettingsViewState::viewport_rect();
    for slot in &layout.edit_slots {
        let sx = (slot.rect.left + slot.rect.right) * 0.5;
        let sy = vp.top + (slot.rect.top + slot.rect.bottom) * 0.5;
        if sy <= vp.bottom {
            assert_eq!(
                st.hit_test(sx, sy, &layout),
                Some(SettingsHitTarget::InlineEditFocus(slot.kind))
            );
        }
    }
}

mod prop_tests {
    use super::*;
    use proptest::prelude::*;

    fn assert_rect_in_bounds(rect: DipRect, vp: DipRect, content_height: f32, ctx: &str) {
        assert!(
            rect.left.is_finite()
                && rect.top.is_finite()
                && rect.right.is_finite()
                && rect.bottom.is_finite(),
            "{ctx}: non-finite rect {rect:?}"
        );
        assert!(
            rect.left <= rect.right && rect.top <= rect.bottom,
            "{ctx}: inverted rect {rect:?}"
        );
        assert!(
            rect.left >= vp.left && rect.right <= vp.right,
            "{ctx}: rect {rect:?} escaped viewport X ({}..={})",
            vp.left,
            vp.right
        );
        assert!(
            rect.top >= 0.0 && rect.bottom <= content_height,
            "{ctx}: rect {rect:?} escaped content Y (0.0..={content_height})"
        );
    }

    fn assert_layout_rects_valid(layout: &ContentLayout) {
        let vp = SettingsViewState::viewport_rect();
        assert!(
            layout.content_height.is_finite() && layout.content_height >= vp.height(),
            "invalid content_height: {}",
            layout.content_height
        );
        for (i, (rect, _)) in layout.hits.iter().enumerate() {
            assert_rect_in_bounds(*rect, vp, layout.content_height, &format!("hits[{i}]"));
        }
        for (i, slot) in layout.edit_slots.iter().enumerate() {
            assert_rect_in_bounds(
                slot.rect,
                vp,
                layout.content_height,
                &format!("edit_slots[{i}]"),
            );
        }
        for (i, block) in layout.blocks.iter().enumerate() {
            match block {
                SettingsBlock::SectionHeader { rect, .. } => {
                    assert_rect_in_bounds(
                        *rect,
                        vp,
                        layout.content_height,
                        &format!("block[{i}].header"),
                    );
                }
                SettingsBlock::CardFrame { rect, rows } => {
                    assert_rect_in_bounds(
                        *rect,
                        vp,
                        layout.content_height,
                        &format!("block[{i}].card"),
                    );
                    for (r_idx, row) in rows.iter().enumerate() {
                        assert_rect_in_bounds(
                            row.rect,
                            vp,
                            layout.content_height,
                            &format!("block[{i}].row[{r_idx}]"),
                        );
                        for ctrl in &row.controls {
                            match ctrl {
                                ControlVisual::ToggleSwitch { rect, .. }
                                | ControlVisual::PillButton { rect, .. }
                                | ControlVisual::Badge { rect, .. } => {
                                    assert_rect_in_bounds(
                                        *rect,
                                        vp,
                                        layout.content_height,
                                        &format!("block[{i}].ctrl"),
                                    );
                                }
                                ControlVisual::Segmented { outer, options } => {
                                    assert_rect_in_bounds(
                                        *outer,
                                        vp,
                                        layout.content_height,
                                        &format!("block[{i}].seg"),
                                    );
                                    for (_, sr, _, _) in options {
                                        assert_rect_in_bounds(
                                            *sr,
                                            vp,
                                            layout.content_height,
                                            &format!("block[{i}].seg_opt"),
                                        );
                                    }
                                }
                                ControlVisual::HotkeyRecorder {
                                    keycap_rect,
                                    clear_rect,
                                    ..
                                } => {
                                    assert_rect_in_bounds(
                                        *keycap_rect,
                                        vp,
                                        layout.content_height,
                                        &format!("block[{i}].keycap"),
                                    );
                                    if let Some(cr) = clear_rect {
                                        assert_rect_in_bounds(
                                            *cr,
                                            vp,
                                            layout.content_height,
                                            &format!("block[{i}].clear"),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                SettingsBlock::ThemeSwatchGrid { card_rect, cards } => {
                    assert_rect_in_bounds(
                        *card_rect,
                        vp,
                        layout.content_height,
                        &format!("block[{i}].theme_grid"),
                    );
                    for (_, cr, _) in cards {
                        assert_rect_in_bounds(
                            *cr,
                            vp,
                            layout.content_height,
                            &format!("block[{i}].theme_card"),
                        );
                    }
                }
                SettingsBlock::WindowModeCards {
                    card_rect,
                    compact_rect,
                    expanded_rect,
                    ..
                } => {
                    assert_rect_in_bounds(
                        *card_rect,
                        vp,
                        layout.content_height,
                        &format!("block[{i}].mode_card"),
                    );
                    assert_rect_in_bounds(
                        *compact_rect,
                        vp,
                        layout.content_height,
                        &format!("block[{i}].compact"),
                    );
                    assert_rect_in_bounds(
                        *expanded_rect,
                        vp,
                        layout.content_height,
                        &format!("block[{i}].expanded"),
                    );
                }
                SettingsBlock::InlineInputCard { card_rect, rows } => {
                    assert_rect_in_bounds(
                        *card_rect,
                        vp,
                        layout.content_height,
                        &format!("block[{i}].inline_card"),
                    );
                    for row in rows {
                        assert_rect_in_bounds(
                            row.rect,
                            vp,
                            layout.content_height,
                            &format!("block[{i}].inline_row"),
                        );
                        assert_rect_in_bounds(
                            row.edit_slot.rect,
                            vp,
                            layout.content_height,
                            &format!("block[{i}].inline_edit"),
                        );
                        for (_, br, _, _, _) in &row.buttons {
                            assert_rect_in_bounds(
                                *br,
                                vp,
                                layout.content_height,
                                &format!("block[{i}].inline_btn"),
                            );
                        }
                    }
                }
                SettingsBlock::AboutCard { card_rect, .. } => {
                    assert_rect_in_bounds(
                        *card_rect,
                        vp,
                        layout.content_height,
                        &format!("block[{i}].about"),
                    );
                }
                SettingsBlock::EmptySearch { rect, .. } => {
                    assert_rect_in_bounds(
                        *rect,
                        vp,
                        layout.content_height,
                        &format!("block[{i}].empty_search"),
                    );
                }
            }
        }
    }

    fn arb_f32_edge() -> impl Strategy<Value = f32> {
        prop_oneof![
            4 => 0.0_f32..=960.0_f32,
            2 => -1000.0_f32..=2000.0_f32,
            1 => -1e12_f32..=1e12_f32,
            1 => Just(0.0_f32),
            1 => Just(f32::NAN),
            1 => Just(f32::INFINITY),
            1 => Just(f32::NEG_INFINITY),
        ]
    }

    #[derive(Clone, Debug)]
    enum SettingsOp {
        SelectCategory(usize),
        SetSearchQuery(String),
        SetTranslateProvider(u8),
        ResizeActionHotkeys(Vec<(String, String)>),
        SetScrollOffset(f32),
        ClampScroll,
        HitTest(f32, f32),
        ToggleRecording(u8),
    }

    fn arb_settings_op() -> impl Strategy<Value = SettingsOp> {
        prop_oneof![
            (0usize..SettingsCategory::ALL.len()).prop_map(SettingsOp::SelectCategory),
            prop_oneof![
                Just(String::new()),
                Just("deepl".to_string()),
                Just("openai".to_string()),
                Just("theme".to_string()),
                Just("hotkey".to_string()),
                any::<String>(),
            ]
            .prop_map(SettingsOp::SetSearchQuery),
            (0u8..3).prop_map(SettingsOp::SetTranslateProvider),
            prop::collection::vec((".{0,20}", ".{0,16}"), 0..=20)
                .prop_map(SettingsOp::ResizeActionHotkeys),
            arb_f32_edge().prop_map(SettingsOp::SetScrollOffset),
            Just(SettingsOp::ClampScroll),
            (arb_f32_edge(), arb_f32_edge()).prop_map(|(x, y)| SettingsOp::HitTest(x, y)),
            (0u8..3).prop_map(SettingsOp::ToggleRecording),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            failure_persistence: None,
            cases: 256,
            ..ProptestConfig::default()
        })]

        #[test]
        fn stateful_settings_view_state_preserves_layout_and_scroll_invariants(
            ops in prop::collection::vec(arb_settings_op(), 1..=32),
        ) {
            let mut st = SettingsViewState::new(SettingsSnapshot::default());
            let mut layout = st.build_content_layout();
            assert_layout_rects_valid(&layout);

            for op in ops {
                match op {
                    SettingsOp::SelectCategory(idx) => {
                        st.category = SettingsCategory::ALL[idx];
                        layout = st.build_content_layout();
                        assert_layout_rects_valid(&layout);
                    }
                    SettingsOp::SetSearchQuery(q) => {
                        st.search_query = q;
                        layout = st.build_content_layout();
                        assert_layout_rects_valid(&layout);
                    }
                    SettingsOp::SetTranslateProvider(kind) => {
                        st.snapshot.translate_provider = match kind {
                            0 => "Google".to_string(),
                            1 => "DeepL".to_string(),
                            _ => "OpenAI-Compatible".to_string(),
                        };
                        layout = st.build_content_layout();
                        assert_layout_rects_valid(&layout);
                    }
                    SettingsOp::ResizeActionHotkeys(entries) => {
                        st.snapshot.action_hotkeys = entries
                            .into_iter()
                            .enumerate()
                            .map(|(i, (label, shortcut))| ActionHotkeyEntry {
                                entry_id: format!("cmd:{i}"),
                                label,
                                shortcut,
                            })
                            .collect();
                        layout = st.build_content_layout();
                        assert_layout_rects_valid(&layout);
                    }
                    SettingsOp::SetScrollOffset(offset) => {
                        st.scroll_offset = offset;
                    }
                    SettingsOp::ClampScroll => {
                        st.clamp_scroll(&layout);
                        let max_scroll = st.max_scroll(&layout);
                        prop_assert!(st.scroll_offset.is_finite());
                        prop_assert!(st.scroll_offset >= 0.0 && st.scroll_offset <= max_scroll);
                    }
                    SettingsOp::HitTest(x, y) => {
                        let _ = st.hit_test(x, y, &layout);
                    }
                    SettingsOp::ToggleRecording(mode) => {
                        st.recording = match mode {
                            0 => None,
                            1 => Some(SettingsRecordingTarget::Launcher),
                            _ => Some(SettingsRecordingTarget::Command {
                                entry_id: "cmd:0".to_string(),
                                label: "Command 0".to_string(),
                            }),
                        };
                        layout = st.build_content_layout();
                        assert_layout_rects_valid(&layout);
                    }
                }
            }
        }
    }
}
