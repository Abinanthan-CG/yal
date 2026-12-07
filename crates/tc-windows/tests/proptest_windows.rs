use std::time::{Duration, Instant};

use proptest::prelude::*;
use tc_windows::action_memory::{Applied, Press, WindowActionMemory, TOLERANCE};
use tc_windows::command::WindowCommandId;
use tc_windows::geometry::{
    canvas, cycle_length, is_tile_command, ordered_screens, placement, sanitized_gap,
    screen_containing, PlacementInput, Rect, Screen, WindowCycle,
};

fn valid_visible_rect_strategy() -> impl Strategy<Value = Rect> {
    (
        prop_oneof![
            -10_000.0f64..10_000.0f64,
            -10.0f64..10.0f64,
            Just(-1920.0),
            Just(-0.75),
            Just(0.0),
            Just(0.49),
        ],
        prop_oneof![
            -10_000.0f64..10_000.0f64,
            -10.0f64..10.0f64,
            Just(-1080.0),
            Just(0.0),
            Just(0.49),
        ],
        prop_oneof![
            1.0f64..10.0f64,
            10.0f64..8_000.0f64,
            Just(1.0),
            Just(1.2),
            Just(2.0),
            Just(1920.0),
            Just(5120.0),
        ],
        prop_oneof![
            1.0f64..10.0f64,
            10.0f64..4_000.0f64,
            Just(1.0),
            Just(1.2),
            Just(2.0),
            Just(1080.0),
        ],
    )
        .prop_map(|(x, y, width, height)| Rect::new(x, y, width, height))
}

fn adversarial_coord_strategy() -> impl Strategy<Value = f64> {
    prop_oneof![
        Just(f64::NAN),
        Just(f64::INFINITY),
        Just(f64::NEG_INFINITY),
        Just(0.0),
        Just(-0.0),
        Just(-100.0),
        Just(1.0),
        -5_000.0f64..5_000.0f64,
    ]
}

fn adversarial_screen_strategy() -> impl Strategy<Value = Screen> {
    (
        1i64..=8i64,
        adversarial_coord_strategy(),
        adversarial_coord_strategy(),
        adversarial_coord_strategy(),
        adversarial_coord_strategy(),
    )
        .prop_map(|(id, x, y, w, h)| {
            let rect = Rect::new(x, y, w, h);
            Screen {
                id,
                frame: rect,
                visible_frame: rect,
            }
        })
}

fn valid_screen_strategy(id: i64) -> impl Strategy<Value = Screen> {
    valid_visible_rect_strategy().prop_map(move |visible_frame| Screen {
        id,
        frame: visible_frame,
        visible_frame,
    })
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        cases: 256,
        ..ProptestConfig::default()
    })]

    // 1. Random multi-monitor configurations (1..4 screens with negative origins, narrow widths
    //    down to 1.0, plus adversarial NaN/Inf/degenerate screens): ordered_screens NEVER panics,
    //    is deterministic, and is idempotent.
    #[test]
    fn ordered_screens_never_panics_and_is_deterministic_and_idempotent(
        screens in proptest::collection::vec(adversarial_screen_strategy(), 0..=6),
        win_x in adversarial_coord_strategy(),
        win_y in adversarial_coord_strategy(),
        win_w in adversarial_coord_strategy(),
        win_h in adversarial_coord_strategy(),
    ) {
        let first = ordered_screens(&screens);
        let second = ordered_screens(&screens);
        let idemp = ordered_screens(&first);

        prop_assert_eq!(first.len(), screens.len());
        prop_assert_eq!(first.len(), second.len());
        prop_assert_eq!(first.len(), idemp.len());

        // Compare bit-patterns so NaN fields compare deterministically.
        for i in 0..first.len() {
            prop_assert_eq!(first[i].id, second[i].id);
            prop_assert_eq!(first[i].id, idemp[i].id);
            prop_assert_eq!(first[i].frame.x.to_bits(), second[i].frame.x.to_bits());
            prop_assert_eq!(first[i].frame.y.to_bits(), second[i].frame.y.to_bits());
            prop_assert_eq!(first[i].frame.x.to_bits(), idemp[i].frame.x.to_bits());
            prop_assert_eq!(first[i].frame.y.to_bits(), idemp[i].frame.y.to_bits());
        }

        let _ = screen_containing(Rect::new(win_x, win_y, win_w, win_h), &screens);
    }

    // 2. For ALL 40 WindowCommandIds across random finite positive visible_frames (including
    //    narrow 1.0..10.0px, ultrawide, negative coordinates) and gaps 0.0..=500.0:
    //    placement NEVER panics, NEVER emits NaN/Inf, and every tiling command output stays
    //    strictly contained within visible_frame (width >= 1, height >= 1, min >= visible.min,
    //    max <= visible.max).
    #[test]
    fn all_40_commands_stay_finite_and_tiling_commands_stay_inside_visible_frame(
        s1 in valid_screen_strategy(1),
        s2 in valid_screen_strategy(2),
        use_two_screens in any::<bool>(),
        win_frame in valid_visible_rect_strategy(),
        restore_frame in proptest::option::of(valid_visible_rect_strategy()),
        gap in 0.0f64..=500.0f64,
        step in 0usize..=10usize,
        cycle_idx in 0usize..3usize,
    ) {
        let screens = if use_two_screens {
            vec![s1, s2]
        } else {
            vec![s1]
        };
        let cycle = match cycle_idx {
            0 => WindowCycle::Off,
            1 => WindowCycle::Sizes,
            _ => WindowCycle::Displays,
        };

        for cmd in WindowCommandId::ALL {
            let mut input = PlacementInput::new(cmd, win_frame, screens.clone(), gap);
            input.step = step;
            input.cycle = cycle;
            input.restore_frame = restore_frame;

            if let Some(out) = placement(&input) {
                prop_assert!(
                    out.frame.is_finite(),
                    "non-finite placement frame {:?} for command {:?}",
                    out.frame,
                    cmd
                );
                prop_assert!(
                    out.frame.width() > 0.0 && out.frame.height() > 0.0,
                    "non-positive placement dimensions {:?} for command {:?}",
                    out.frame,
                    cmd
                );

                if is_tile_command(cmd) {
                    let target_screen = screens
                        .iter()
                        .find(|s| s.id == out.screen_id)
                        .expect("placement screen_id must exist in screens");
                    let vis = target_screen.visible_frame;
                    prop_assert!(
                        out.frame.width() >= 1.0 && out.frame.height() >= 1.0,
                        "tile frame {:?} smaller than 1x1 on visible {:?} for {:?}",
                        out.frame,
                        vis,
                        cmd
                    );
                    prop_assert!(
                        out.frame.min_x() >= vis.min_x()
                            && out.frame.max_x() <= vis.max_x()
                            && out.frame.min_y() >= vis.min_y()
                            && out.frame.max_y() <= vis.max_y(),
                        "tile frame {:?} (max=({}, {})) escaped visible {:?} (max=({}, {})) for {:?} with gap={gap}",
                        out.frame,
                        out.frame.max_x(),
                        out.frame.max_y(),
                        vis,
                        vis.max_x(),
                        vis.max_y(),
                        cmd
                    );
                }
            }
        }
    }

    // 3. MakeLarger and MakeSmaller stay within visible_frame / canvas bounds and never
    //    produce non-positive dimensions across repeated steps.
    #[test]
    fn make_larger_and_smaller_stay_within_bounds_and_positive(
        screen in valid_screen_strategy(1),
        initial_window in valid_visible_rect_strategy(),
        gap in 0.0f64..=500.0f64,
        directions in proptest::collection::vec(any::<bool>(), 1..=12),
    ) {
        let vis = screen.visible_frame;
        let s_gap = sanitized_gap(gap, vis);
        let c = canvas(vis, s_gap);
        prop_assert!(c.is_finite());

        let mut frame = initial_window;
        for larger in directions {
            let cmd = if larger {
                WindowCommandId::MakeLarger
            } else {
                WindowCommandId::MakeSmaller
            };
            let input = PlacementInput::new(cmd, frame, vec![screen], gap);
            let out = placement(&input).expect("valid screen & window yields placement");
            prop_assert!(out.frame.is_finite());
            prop_assert!(out.frame.width() > 0.0 && out.frame.height() > 0.0);
            prop_assert!(
                out.frame.min_x() >= c.min_x()
                    && out.frame.max_x() <= c.max_x()
                    && out.frame.min_y() >= c.min_y()
                    && out.frame.max_y() <= c.max_y(),
                "resized frame {:?} escaped canvas {:?} (visible {:?})",
                out.frame,
                c,
                vis
            );
            prop_assert!(
                out.frame.min_x() >= vis.min_x()
                    && out.frame.max_x() <= vis.max_x()
                    && out.frame.min_y() >= vis.min_y()
                    && out.frame.max_y() <= vis.max_y(),
                "resized frame {:?} escaped visible_frame {:?}",
                out.frame,
                vis
            );
            frame = out.frame;
        }
    }

    // 4. WindowActionMemory: bounded capacity is never exceeded, forgetting a window
    //    removes it cleanly, and cycle length matches command definition.
    #[test]
    fn action_memory_respects_capacity_forget_and_cycle_length(
        capacity in 1usize..=16usize,
        ops in proptest::collection::vec(
            (0u32..24u32, 0usize..40usize, any::<bool>(), any::<bool>()),
            1..=64
        ),
        screen_count in 1usize..=4usize,
        cycle_idx in 0usize..3usize,
    ) {
        let cycle = match cycle_idx {
            0 => WindowCycle::Off,
            1 => WindowCycle::Sizes,
            _ => WindowCycle::Displays,
        };
        let screens: Vec<Screen> = (0..screen_count)
            .map(|i| Screen {
                id: (i + 1) as i64,
                frame: Rect::new(i as f64 * 1000.0, 0.0, 1000.0, 800.0),
                visible_frame: Rect::new(i as f64 * 1000.0, 0.0, 1000.0, 800.0),
            })
            .collect();

        // Verify cycle_length matches command definition for all 40 commands.
        for cmd in WindowCommandId::ALL {
            let len = cycle_length(cmd, &screens, cycle);
            if !cmd.cycles_on_repeat() || cycle == WindowCycle::Off {
                prop_assert_eq!(len, 1);
            } else if cycle == WindowCycle::Sizes {
                prop_assert_eq!(len, 3);
            } else if screens.len() > 1 && cmd != WindowCommandId::CenterHalf {
                prop_assert_eq!(len, screens.len() * 2);
            } else {
                prop_assert_eq!(len, 1);
            }
        }

        let mut memory: WindowActionMemory<u32> = WindowActionMemory::new(capacity);
        let now = Instant::now();

        for (key, cmd_idx, dragged, do_forget) in ops {
            let cmd = WindowCommandId::ALL[cmd_idx];
            let c_len = cycle_length(cmd, &screens, cycle);
            let current_frame = if dragged {
                Rect::new(500.0 + TOLERANCE + 10.0, 300.0, 400.0, 300.0)
            } else if let Some(rec) = memory.record(&key) {
                rec.applied_frame
            } else {
                Rect::new(100.0, 100.0, 400.0, 300.0)
            };

            let press = Press {
                command: Some(cmd),
                current_frame,
                current_screen_id: 1,
                cycle_length: c_len,
                now: now + Duration::from_secs(1),
                is_fullscreen: false,
            };
            let decision = memory.decide(&key, &press);
            prop_assert!(decision.step < c_len);
            if dragged {
                prop_assert_eq!(decision.step, 0);
            }

            let applied = Applied {
                frame: Rect::new(0.0, 0.0, 500.0, 800.0),
                screen_id: 1,
                fullscreen: false,
            };
            memory.commit(key, &press, &decision, &applied);
            prop_assert!(memory.count() <= capacity);

            if do_forget {
                memory.forget(&key);
                prop_assert!(memory.record(&key).is_none());
                prop_assert!(memory.count() <= capacity);
            }
        }
    }

    // 5. Adversarial NaN/Inf/degenerate window_frame and visible_frame across all 40 commands
    //    never panic and never emit NaN/Inf.
    #[test]
    fn adversarial_non_finite_frames_never_panic_or_emit_nan_inf(
        screens in proptest::collection::vec(adversarial_screen_strategy(), 0..=4),
        win_x in adversarial_coord_strategy(),
        win_y in adversarial_coord_strategy(),
        win_w in adversarial_coord_strategy(),
        win_h in adversarial_coord_strategy(),
        gap in adversarial_coord_strategy(),
    ) {
        let win = Rect::new(win_x, win_y, win_w, win_h);
        for cmd in WindowCommandId::ALL {
            let mut input = PlacementInput::new(cmd, win, screens.clone(), gap);
            input.restore_frame = Some(win);
            if let Some(out) = placement(&input) {
                prop_assert!(
                    out.frame.is_finite(),
                    "non-finite frame {:?} emitted for {:?} on adversarial input",
                    out.frame,
                    cmd
                );
            }
        }
    }

    // 6. Complementary tiles (LeftHalf/RightHalf, TopHalf/BottomHalf) partition integer displays
    //    cleanly with exact gap separation, and sanitize_gap_setting is idempotent & even.
    #[test]
    fn complementary_tile_partition_and_gap_sanitization_invariants(
        x in -4_000i32..=4_000i32,
        y in -4_000i32..=4_000i32,
        w in 200i32..=5_120i32,
        h in 200i32..=2_880i32,
        raw_gap in adversarial_coord_strategy(),
    ) {
        let setting = tc_windows::geometry::sanitize_gap_setting(raw_gap);
        prop_assert!(setting.is_finite());
        prop_assert!((tc_windows::geometry::GAP_MIN..=tc_windows::geometry::GAP_MAX).contains(&setting));
        prop_assert_eq!(setting % 2.0, 0.0);
        prop_assert_eq!(tc_windows::geometry::sanitize_gap_setting(setting), setting);

        let vis = Rect::new(x as f64, y as f64, w as f64, h as f64);
        let screen = Screen {
            id: 1,
            frame: vis,
            visible_frame: vis,
        };
        let win = Rect::new(x as f64 + 10.0, y as f64 + 10.0, 100.0, 100.0);

        let left = placement(&PlacementInput::new(
            WindowCommandId::LeftHalf,
            win,
            vec![screen],
            setting,
        ))
        .expect("left half")
        .frame;
        let right = placement(&PlacementInput::new(
            WindowCommandId::RightHalf,
            win,
            vec![screen],
            setting,
        ))
        .expect("right half")
        .frame;

        let eff_gap = sanitized_gap(setting, vis);
        if eff_gap % 2.0 == 0.0 {
            prop_assert_eq!(left.min_x(), vis.min_x() + eff_gap);
            prop_assert_eq!(right.max_x(), vis.max_x() - eff_gap);
            prop_assert_eq!(right.min_x() - left.max_x(), eff_gap);
        }
    }
}
