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
