use crate::paint::shortcut_keycap_tokens;

use super::*;

fn sample_config() -> OnboardingConfig {
    OnboardingConfig {
        hotkey_label: "Alt+Space".to_string(),
        appearance: OnboardingAppearance::System,
        window_mode: OnboardingWindowMode::Compact,
        launch_at_login: false,
        portable_mode: false,
        animations_enabled: true,
        hotkey_service_available: true,
        tour_items: default_tour_items("Alt+Space"),
        is_replay: false,
    }
}

#[test]
fn keycap_tokenization_splits_chords_and_preserves_tap_phrases() {
    assert_eq!(
        shortcut_keycap_tokens("Alt+Space"),
        vec!["Alt".to_string(), "Space".to_string()]
    );
    assert_eq!(
        shortcut_keycap_tokens("Double-Tap Ctrl"),
        vec!["Double-Tap Ctrl".to_string()]
    );
    assert_eq!(
        shortcut_keycap_tokens("Ctrl+Alt+T"),
        vec!["Ctrl".to_string(), "Alt".to_string(), "T".to_string()]
    );
    assert_eq!(
        shortcut_keycap_tokens("Double Alt"),
        vec!["Double Alt".to_string()]
    );
    assert_eq!(
        shortcut_keycap_tokens("Disabled"),
        vec!["Disabled".to_string()]
    );
}

#[test]
fn onboarding_state_step_transitions_and_dirty_flag_tracking() {
    let mut state = OnboardingState::new(sample_config());
    assert_eq!(state.step, OnboardingStep::Welcome);
    assert_eq!(state.step.number(), 1);
    assert_eq!(state.primary_cta_label(), "Get Started →");
    assert_eq!(state.previous_step(), None);

    // Advance through all 5 steps
    assert_eq!(state.advance_step(), Some(OnboardingStep::Hotkey));
    assert_eq!(state.step.number(), 2);
    assert_eq!(state.primary_cta_label(), "Continue →");

    // While recording on Step 2, advancing is blocked
    state.recording = true;
    assert_eq!(state.advance_step(), None);
    assert_eq!(state.step, OnboardingStep::Hotkey);

    // Deliver a captured hotkey with a warning
    let updated = state.apply_captured_hotkey(
        Ok("Ctrl+Alt+T".to_string()),
        Some("Another app may use Ctrl+Alt+T".to_string()),
    );
    assert_eq!(updated.as_deref(), Some("Ctrl+Alt+T"));
    assert!(!state.recording);
    assert!(state.hotkey_changed());
    assert!(state.can_reset_hotkey());
    assert_eq!(
        state.hotkey_warning.as_deref(),
        Some("Another app may use Ctrl+Alt+T")
    );

    // Advance to Step 3 (Appearance & Window Mode)
    assert_eq!(state.advance_step(), Some(OnboardingStep::Appearance));
    assert!(state.select_appearance(OnboardingAppearance::Dark));
    assert!(state.appearance_changed());
    assert!(state.select_window_mode(OnboardingWindowMode::Expanded));
    assert!(state.window_mode_changed());

    // Advance to Step 4 (Tour + Launch at Login)
    assert_eq!(state.advance_step(), Some(OnboardingStep::Tour));
    assert!(state.toggle_launch_at_login());
    assert!(state.launch_at_login);
    assert!(state.autostart_changed());

    // Advance to Step 5 (Ready)
    assert_eq!(state.advance_step(), Some(OnboardingStep::Ready));
    assert_eq!(state.primary_cta_label(), "Open YAL →");
    assert_eq!(state.advance_step(), None);

    // Verify completed outcome carries all updated fields & dirty flags
    assert_eq!(
        state.completed_outcome(),
        OnboardingOutcome::Completed {
            hotkey_label: "Ctrl+Alt+T".to_string(),
            hotkey_changed: true,
            appearance: OnboardingAppearance::Dark,
            appearance_changed: true,
            window_mode: OnboardingWindowMode::Expanded,
            window_mode_changed: true,
            launch_at_login: true,
            autostart_changed: true,
        }
    );

    // Step backward cleanly
    assert_eq!(state.previous_step(), Some(OnboardingStep::Tour));
    assert_eq!(state.previous_step(), Some(OnboardingStep::Appearance));
    assert_eq!(state.previous_step(), Some(OnboardingStep::Hotkey));

    // Reset hotkey back to Alt+Space clears dirty flag
    assert!(state.reset_hotkey_to_default());
    assert!(!state.hotkey_changed());
    assert!(!state.can_reset_hotkey());
}

#[test]
fn portable_mode_blocks_autostart_and_replay_skip_is_non_destructive() {
    let mut cfg = sample_config();
    cfg.portable_mode = true;
    cfg.launch_at_login = true;
    cfg.is_replay = true;

    let mut state = OnboardingState::new(cfg);
    assert!(!state.launch_at_login);
    assert!(!state.toggle_launch_at_login());
    assert!(!state.launch_at_login);
    assert!(!state.autostart_changed());

    // Mutate preferences during replay, then verify Skipped outcome discards changes cleanly
    let _ = state.apply_captured_hotkey(Ok("Double-Tap Ctrl".to_string()), None);
    let _ = state.select_appearance(OnboardingAppearance::Light);
    assert_eq!(state.skipped_outcome(), OnboardingOutcome::Skipped);
}

#[test]
fn confetti_burst_deterministic_physics_dt_clamping_and_completion() {
    let mut burst_a = ConfettiBurst::with_seed(42, true);
    let burst_b = ConfettiBurst::with_seed(42, true);

    assert_eq!(burst_a.particles.len(), CONFETTI_PARTICLE_COUNT);
    assert_eq!(burst_a.particles, burst_b.particles);
    assert!(!burst_a.is_finished());
    assert_eq!(burst_a.badge_opacity(), 0.0);

    let initial_p0 = burst_a.particles[0];

    // Huge delta time (e.g. 0.50s lag spike) must be clamped to CONFETTI_MAX_DT_SECS (0.05s)
    assert!(!burst_a.step(0.50));
    assert!((burst_a.elapsed - CONFETTI_MAX_DT_SECS).abs() < 1e-5);
    assert_ne!(burst_a.particles[0].x, initial_p0.x);
    assert_ne!(burst_a.particles[0].y, initial_p0.y);

    // Advance past 0.30s so celebratory badge begins fading in
    for _ in 0..7 {
        let _ = burst_a.step(0.05);
    }
    assert!(burst_a.elapsed > 0.30);
    assert!(burst_a.badge_opacity() > 0.0);
    assert!(!burst_a.is_finished());

    // Advance to full 1.35s completion
    let mut completed = false;
    for _ in 0..30 {
        if burst_a.step(0.05) {
            completed = true;
            break;
        }
    }
    assert!(completed);
    assert!(burst_a.is_finished());
    assert!((burst_a.badge_opacity() - 1.0).abs() < 1e-5);
    assert!(burst_a.particles.iter().all(|p| p.alpha <= 0.05));
}

#[test]
fn confetti_reduced_motion_fallback_completes_at_600ms_with_zero_particles() {
    let mut burst = ConfettiBurst::new(false);
    assert!(burst.particles.is_empty());
    assert!(!burst.animations_enabled);
    assert_eq!(burst.badge_opacity(), 1.0);
    assert!((burst.duration - REDUCED_MOTION_DURATION_SECS).abs() < 1e-5);

    // 11 steps of 0.05s = 0.55s (not finished yet)
    for _ in 0..11 {
        assert!(!burst.step(0.05));
    }
    // 12th step of 0.05s reaches 0.60s -> finished!
    assert!(burst.step(0.05));
    assert!(burst.is_finished());
}

#[test]
fn hit_test_geometry_on_all_five_steps_has_zero_overlaps_within_1040x640() {
    let canvas = DipRect::new(0.0, 0.0, WIZARD_WIDTH_DIP, WIZARD_HEIGHT_DIP);
    let mut state = OnboardingState::new(sample_config());
    // Set non-default hotkey so Step 2 includes ResetHotkey alongside RecorderBox
    state.hotkey_label = "Ctrl+Space".to_string();

    for step in OnboardingStep::ALL {
        state.step = step;
        let targets = state.interactive_targets();
        assert!(
            !targets.is_empty(),
            "step {step:?} should expose interactive targets"
        );

        for (i, (target_a, rect_a)) in targets.iter().enumerate() {
            assert!(
                rect_a.left >= canvas.left
                    && rect_a.top >= canvas.top
                    && rect_a.right <= canvas.right
                    && rect_a.bottom <= canvas.bottom
                    && rect_a.width() > 0.0
                    && rect_a.height() > 0.0,
                "step {step:?} target {target_a:?} rect {rect_a:?} exceeds 1040x640 canvas"
            );
            assert_eq!(
                state.hit_test(rect_a.center_x(), rect_a.center_y()),
                Some(*target_a),
                "center hit-test failed for {target_a:?} on step {step:?}"
            );

            for (target_b, rect_b) in targets.iter().skip(i + 1) {
                assert!(
                    !rect_a.intersects(*rect_b),
                    "step {step:?} has overlapping targets {target_a:?} ({rect_a:?}) and {target_b:?} ({rect_b:?})"
                );
            }
        }
    }

    // Also verify Step 4 2x3 feature grid cards and Launch at Login strip never overlap
    let mut step4_rects: Vec<DipRect> = TOUR_GRID_RECTS.to_vec();
    step4_rects.push(LAUNCH_AT_LOGIN_RECT);
    step4_rects.push(STEP_PILL_RECT);
    step4_rects.push(SKIP_BTN_RECT);
    step4_rects.push(BACK_BTN_RECT);
    step4_rects.push(PRIMARY_BTN_RECT);

    for (i, a) in step4_rects.iter().enumerate() {
        assert!(
            a.left >= 0.0
                && a.top >= 0.0
                && a.right <= WIZARD_WIDTH_DIP
                && a.bottom <= WIZARD_HEIGHT_DIP
        );
        for b in step4_rects.iter().skip(i + 1) {
            assert!(
                !a.intersects(*b),
                "Step 4 layout rects overlap: {a:?} vs {b:?}"
            );
        }
    }
}
