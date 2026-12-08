//! Per-step onboarding stage renderers (Welcome, Hotkey, Appearance, Tour, Ready) and confetti.

use windows::Win32::Graphics::Direct2D::{
    Common::D2D_RECT_F, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ELLIPSE,
};
use windows_numerics::{Matrix3x2, Vector2};

use crate::d2d_shared::d2d_rounded;
use crate::theme::{Appearance, Color, Theme};

use super::renderer::WizardRenderer;
use super::{
    default_tour_items, ConfettiBurst, DipRect, HitTarget, OnboardingAppearance, OnboardingState,
    OnboardingWindowMode, TourFeatureItem, APPEARANCE_CARD_RECTS, HOTKEY_BANNER_RECT,
    LAUNCH_AT_LOGIN_RECT, RECORDER_BOX_RECT, RESET_HOTKEY_RECT, TOUR_GRID_RECTS,
    WINDOW_MODE_CARD_RECTS, WIZARD_WIDTH_DIP,
};

impl WizardRenderer {
    #[allow(clippy::too_many_arguments)]
    fn draw_editorial_column(
        &mut self,
        eyebrow: &str,
        eyebrow_y: f32,
        title: &str,
        title_y: (f32, f32),
        body: &str,
        body_y: (f32, f32),
        theme: &Theme,
    ) {
        let sec_fmt = self.section_format.clone();
        let ed_title = self.editorial_title_format.clone();
        let ed_body = self.editorial_body_format.clone();
        self.text_box(
            eyebrow,
            &sec_fmt,
            [56.0, eyebrow_y, 384.0, eyebrow_y + 20.0],
            Self::brand_cyan(),
            true,
        );
        self.text_box(
            title,
            &ed_title,
            [56.0, title_y.0, 384.0, title_y.1],
            Self::primary_text(theme),
            false,
        );
        self.text_box(
            body,
            &ed_body,
            [56.0, body_y.0, 380.0, body_y.1],
            Self::muted_text(theme),
            false,
        );
    }

    pub(super) fn draw_step_welcome(&mut self, _state: &OnboardingState, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;
        let (cx, cy) = (WIZARD_WIDTH_DIP * 0.5, 228.0_f32);

        let ring_col = if is_dark {
            Color::rgb(0xFF, 0xFF, 0xFF)
        } else {
            Color::rgb(0x1E, 0x29, 0x3B)
        };
        for &(r, alpha) in &[(108.0_f32, 0.08_f32), (168.0, 0.045), (236.0, 0.025)] {
            self.stroke_circle(cx, cy, r, 1.0, ring_col.with_alpha(alpha));
        }

        self.draw_yal_squircle_hero(cx, cy, 118.0, theme);

        let title_fmt = self.hero_title_format.clone();
        let sub_fmt = self.subtitle_format.clone();
        let cap_fmt = self.caption_center_format.clone();
        self.text_box(
            "Welcome to YAL",
            &title_fmt,
            [140.0, 368.0, 900.0, 420.0],
            Self::primary_text(theme),
            true,
        );
        self.text_box(
            "Your pure-native shortcut to everything on Windows.\nBuilt in Rust + Direct2D — zero WebView2, zero bloat.",
            &sub_fmt,
            [220.0, 428.0, 820.0, 486.0],
            Self::muted_text(theme),
            false,
        );
        self.text_box(
            "Press Enter or click Get Started to set up in 20 seconds",
            &cap_fmt,
            [240.0, 510.0, 800.0, 536.0],
            Self::muted_text(theme).with_alpha(0.68),
            true,
        );
    }

    pub(super) fn draw_step_hotkey(&mut self, state: &OnboardingState, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;
        let cx = WIZARD_WIDTH_DIP * 0.5;

        let title_fmt = self.step_title_format.clone();
        let sub_fmt = self.subtitle_format.clone();
        self.text_box(
            "Set your launcher hotkey",
            &title_fmt,
            [120.0, 54.0, 920.0, 98.0],
            Self::primary_text(theme),
            true,
        );
        self.text_box(
            "Press this shortcut anywhere in Windows to open YAL instantaneously.",
            &sub_fmt,
            [160.0, 102.0, 880.0, 134.0],
            Self::muted_text(theme),
            true,
        );

        self.draw_machined_hardware_keys(
            &state.hotkey_label,
            (cx, 286.0),
            840.0,
            state.recording,
            state.recording,
            theme,
        );

        let rec_hovered = state.hovered == Some(HitTarget::RecorderBox);
        let amber = Color::rgb(0xF5, 0x9E, 0x0B);

        if state.recording {
            self.fill_rounded(
                RECORDER_BOX_RECT,
                12.0,
                amber.with_alpha(if is_dark { 0.14 } else { 0.12 }),
            );
            self.stroke_rounded(RECORDER_BOX_RECT, 12.0, 1.4, amber.with_alpha(0.75));
        } else {
            let bg = match (rec_hovered, is_dark) {
                (true, true) => Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.085),
                (true, false) => Color::rgb(0xFF, 0xFF, 0xFF),
                (false, true) => Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.05),
                (false, false) => Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.85),
            };
            self.fill_rounded(RECORDER_BOX_RECT, 12.0, bg);
            self.stroke_rounded(
                RECORDER_BOX_RECT,
                12.0,
                1.0,
                Self::card_border_color(theme, false, rec_hovered),
            );
        }

        let (left_title, left_sub) = if state.recording {
            (
                "● Recording… Press your shortcut",
                "Chords (Alt+Space, Ctrl+Alt+T) or Double-Tap · Esc to cancel",
            )
        } else {
            (
                "Customize launcher shortcut",
                "Click Record or press R on your keyboard",
            )
        };
        let left_title_col = if state.recording {
            if is_dark {
                Color::rgb(0xFD, 0xBA, 0x74)
            } else {
                Color::rgb(0xB4, 0x53, 0x09)
            }
        } else {
            Self::primary_text(theme)
        };
        let ct_fmt = self.card_title_format.clone();
        let cs_fmt = self.card_sub_format.clone();
        let rbox = RECORDER_BOX_RECT;
        self.text_box(
            left_title,
            &ct_fmt,
            [
                rbox.left + 18.0,
                rbox.top + 11.0,
                rbox.right - 156.0,
                rbox.top + 31.0,
            ],
            left_title_col,
            true,
        );
        self.text_box(
            left_sub,
            &cs_fmt,
            [
                rbox.left + 18.0,
                rbox.top + 32.0,
                rbox.right - 156.0,
                rbox.bottom - 9.0,
            ],
            Self::muted_text(theme),
            true,
        );

        let action_pill = [
            rbox.right - 144.0,
            rbox.top + 13.0,
            rbox.right - 14.0,
            rbox.bottom - 13.0,
        ];
        let pill_bg = if state.recording {
            amber.with_alpha(0.24)
        } else if is_dark {
            Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(if rec_hovered { 0.18 } else { 0.12 })
        } else {
            Color::rgb(0x0F, 0x17, 0x2A).with_alpha(if rec_hovered { 0.14 } else { 0.09 })
        };
        self.fill_box(action_pill, 8.0, pill_bg);
        let btn_fmt = self.button_format.clone();
        self.text_box(
            if state.recording {
                "Cancel"
            } else {
                "Record Hotkey"
            },
            &btn_fmt,
            action_pill,
            if state.recording {
                left_title_col
            } else {
                Self::primary_text(theme)
            },
            true,
        );

        self.draw_focus_ring_if_focused(
            state,
            HitTarget::RecorderBox,
            RECORDER_BOX_RECT,
            12.0,
            theme,
        );

        let banner = if let Some(err) = state.hotkey_error.as_deref() {
            Some((
                err,
                Color::rgba(0xEF, 0x44, 0x44, 0x1A),
                Color::rgba(0xEF, 0x44, 0x44, 0x68),
                if is_dark {
                    Color::rgb(0xFC, 0xA5, 0xA5)
                } else {
                    Color::rgb(0xDC, 0x26, 0x26)
                },
            ))
        } else {
            state.hotkey_warning.as_deref().map(|warn| {
                (
                    warn,
                    Color::rgba(0xF5, 0x9E, 0x0B, 0x18),
                    Color::rgba(0xF5, 0x9E, 0x0B, 0x68),
                    if is_dark {
                        Color::rgb(0xFD, 0xBA, 0x74)
                    } else {
                        Color::rgb(0xB4, 0x53, 0x09)
                    },
                )
            })
        };
        if let Some((msg, bg, border, fg)) = banner {
            self.fill_rounded(HOTKEY_BANNER_RECT, 8.0, bg);
            self.stroke_rounded(HOTKEY_BANNER_RECT, 8.0, 1.0, border);
            let pill_fmt = self.pill_format.clone();
            self.draw_text_in_rect(msg, &pill_fmt, HOTKEY_BANNER_RECT, fg, true);
        }

        if state.can_reset_hotkey() {
            let reset_hovered = state.hovered == Some(HitTarget::ResetHotkey);
            if reset_hovered {
                self.fill_rounded(
                    RESET_HOTKEY_RECT,
                    7.0,
                    if is_dark {
                        Color::rgba(0xFF, 0xFF, 0xFF, 0x0B)
                    } else {
                        Color::rgba(0x0F, 0x17, 0x2A, 0x08)
                    },
                );
            }
            let pill_fmt = self.pill_format.clone();
            self.draw_text_in_rect(
                "Reset to Alt+Space",
                &pill_fmt,
                RESET_HOTKEY_RECT,
                if reset_hovered {
                    Self::brand_cyan()
                } else {
                    Self::muted_text(theme)
                },
                true,
            );
            self.draw_focus_ring_if_focused(
                state,
                HitTarget::ResetHotkey,
                RESET_HOTKEY_RECT,
                7.0,
                theme,
            );
        }
    }

    fn draw_mini_desktop_preview(&mut self, box_rect: DipRect, dark_mode: bool, expanded: bool) {
        let (wp_top, wp_bot) = if dark_mode {
            (Color::rgb(0x16, 0x1B, 0x33), Color::rgb(0x0A, 0x0B, 0x12))
        } else {
            (Color::rgb(0xDC, 0xE7, 0xFC), Color::rgb(0xEF, 0xF3, 0xFB))
        };
        self.fill_rounded_linear(
            box_rect,
            7.0,
            (box_rect.left, box_rect.top),
            (box_rect.right, box_rect.bottom),
            &[(0.0, wp_top), (1.0, wp_bot)],
        );
        self.stroke_rounded(
            box_rect,
            7.0,
            0.9,
            if dark_mode {
                Color::rgba(0xFF, 0xFF, 0xFF, 0x14)
            } else {
                Color::rgba(0x0F, 0x17, 0x2A, 0x14)
            },
        );

        let (win_bg, win_rim, muted) = if dark_mode {
            (
                Color::rgb(0x17, 0x18, 0x1F),
                Color::rgba(0xFF, 0xFF, 0xFF, 0x20),
                Color::rgba(0xFF, 0xFF, 0xFF, 0x22),
            )
        } else {
            (
                Color::rgb(0xFF, 0xFF, 0xFF),
                Color::rgba(0x0F, 0x17, 0x2A, 0x1A),
                Color::rgba(0x0F, 0x17, 0x2A, 0x18),
            )
        };
        let sh_col = Color::rgb(0x00, 0x00, 0x00).with_alpha(if dark_mode { 0.45 } else { 0.12 });

        if !expanded {
            let cy = box_rect.center_y();
            let (pl, pt, pr, pb) = (
                box_rect.left + 12.0,
                cy - 9.5,
                box_rect.right - 12.0,
                cy + 9.5,
            );
            self.fill_box([pl, pt + 2.0, pr, pb + 2.5], 5.5, sh_col);
            self.fill_box([pl, pt, pr, pb], 5.5, win_bg);
            self.stroke_box([pl, pt, pr, pb], 5.5, 1.0, win_rim);
            self.fill_circle(pl + 8.5, cy, 3.0, Self::brand_cyan());
            self.draw_line(pl + 16.0, cy, pr - 14.0, cy, 2.0, muted);
        } else {
            let (wl, wt, wr, wb) = (
                box_rect.left + 10.0,
                box_rect.top + 8.0,
                box_rect.right - 10.0,
                box_rect.bottom - 8.0,
            );
            self.fill_box([wl, wt + 2.0, wr, wb + 2.5], 6.0, sh_col);
            self.fill_box([wl, wt, wr, wb], 6.0, win_bg);
            self.stroke_box([wl, wt, wr, wb], 6.0, 1.0, win_rim);
            self.fill_circle(wl + 8.5, wt + 9.0, 2.6, Self::brand_cyan());
            self.draw_line(wl + 15.0, wt + 9.0, wr - 16.0, wt + 9.0, 1.8, muted);
            self.draw_line(wl + 2.0, wt + 17.0, wr - 2.0, wt + 17.0, 0.8, win_rim);

            for (row_i, icon_col) in [
                Self::brand_periwinkle(),
                Color::rgb(0xF5, 0x9E, 0x0B),
                Color::rgb(0x10, 0xB9, 0x81),
            ]
            .into_iter()
            .enumerate()
            {
                let ry = wt + 21.0 + (row_i as f32) * 14.5;
                if ry + 11.0 > wb - 3.0 {
                    break;
                }
                let (rl, rr, rcy) = (wl + 4.0, wr - 4.0, ry + 5.75);
                if row_i == 0 {
                    self.fill_box(
                        [rl, ry, rr, ry + 11.5],
                        3.5,
                        Self::brand_indigo().with_alpha(if dark_mode { 0.30 } else { 0.16 }),
                    );
                }
                self.fill_box(
                    [rl + 3.0, rcy - 3.2, rl + 9.4, rcy + 3.2],
                    2.0,
                    icon_col.with_alpha(0.85),
                );
                let line_col = if row_i == 0 {
                    if dark_mode {
                        Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.85)
                    } else {
                        Color::rgb(0x1E, 0x29, 0x3B)
                    }
                } else {
                    muted
                };
                self.draw_line(
                    rl + 13.5,
                    rcy,
                    rr - 10.0 - (row_i as f32) * 9.0,
                    rcy,
                    1.8,
                    line_col,
                );
            }
        }
    }

    pub(super) fn draw_step_appearance(&mut self, state: &OnboardingState, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;

        self.draw_editorial_column(
            "APPEARANCE & MODE",
            178.0,
            "Make it feel\nlike home",
            (204.0, 296.0),
            "Preview pure obsidian dark or crisp daylight live, and choose how YAL opens over your desktop.",
            (308.0, 390.0),
            theme,
        );
        let cs_fmt = self.card_sub_format.clone();
        let ct_fmt = self.card_title_format.clone();
        let kc_fmt = self.keycap_sm_format.clone();
        let csw_fmt = self.card_sub_wrap_format.clone();
        self.text_box(
            "Keys 1 · 2 · 3 for theme  ·  Tab to switch focus",
            &cs_fmt,
            [56.0, 412.0, 384.0, 434.0],
            Self::muted_text(theme).with_alpha(0.72),
            true,
        );

        for ((variant, title, caption, key_hint), &rect) in [
            (
                OnboardingAppearance::System,
                "System",
                "Follows Windows",
                "1",
            ),
            (OnboardingAppearance::Dark, "Dark", "Pure obsidian", "2"),
            (OnboardingAppearance::Light, "Light", "Crisp daylight", "3"),
        ]
        .into_iter()
        .zip(APPEARANCE_CARD_RECTS.iter())
        {
            let target = HitTarget::AppearanceCard(variant);
            let selected = state.appearance == variant;
            let hovered = state.hovered == Some(target);

            self.draw_glass_card(rect, 14.0, selected, hovered, theme);

            let thumb = DipRect::new(
                rect.left + 12.0,
                rect.top + 12.0,
                rect.right - 12.0,
                rect.bottom - 62.0,
            );
            match variant {
                OnboardingAppearance::Dark => self.draw_mini_desktop_preview(thumb, true, true),
                OnboardingAppearance::Light => self.draw_mini_desktop_preview(thumb, false, true),
                OnboardingAppearance::System => {
                    self.draw_mini_desktop_preview(thumb, true, true);
                    let right_clip = D2D_RECT_F {
                        left: thumb.center_x(),
                        top: thumb.top,
                        right: thumb.right + 1.0,
                        bottom: thumb.bottom + 1.0,
                    };
                    unsafe {
                        self.target
                            .PushAxisAlignedClip(&right_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    }
                    self.draw_mini_desktop_preview(thumb, false, true);
                    unsafe {
                        self.target.PopAxisAlignedClip();
                    }
                    self.draw_line(
                        thumb.center_x(),
                        thumb.top + 2.0,
                        thumb.center_x(),
                        thumb.bottom - 2.0,
                        1.0,
                        Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.35),
                    );
                }
            }

            self.text_box(
                title,
                &ct_fmt,
                [
                    rect.left + 14.0,
                    rect.bottom - 52.0,
                    rect.right - 56.0,
                    rect.bottom - 32.0,
                ],
                Self::primary_text(theme),
                true,
            );
            self.text_box(
                caption,
                &cs_fmt,
                [
                    rect.left + 14.0,
                    rect.bottom - 32.0,
                    rect.right - 56.0,
                    rect.bottom - 13.0,
                ],
                Self::muted_text(theme),
                true,
            );

            let key_rect = [
                rect.right - 34.0,
                rect.bottom - 44.0,
                rect.right - 14.0,
                rect.bottom - 24.0,
            ];
            let key_bg = if is_dark {
                Color::rgba(0xFF, 0xFF, 0xFF, 0x0C)
            } else {
                Color::rgba(0x0F, 0x17, 0x2A, 0x08)
            };
            self.fill_box(key_rect, 5.0, key_bg);
            self.stroke_box(key_rect, 5.0, 0.9, Self::hairline_border(theme));
            self.text_box(key_hint, &kc_fmt, key_rect, Self::muted_text(theme), true);

            if selected {
                self.draw_check_badge(
                    rect.right - 22.0,
                    rect.top + 22.0,
                    9.0,
                    Self::brand_periwinkle(),
                    Color::rgb(0xFF, 0xFF, 0xFF),
                );
            }
            self.draw_focus_ring_if_focused(state, target, rect, 14.0, theme);
        }

        for ((mode, title, desc), &rect) in [
            (
                OnboardingWindowMode::Compact,
                "Compact",
                "Minimal floating search bar that unfolds as you type.",
            ),
            (
                OnboardingWindowMode::Expanded,
                "Expanded",
                "Full palette showing pinned & recent apps immediately.",
            ),
        ]
        .into_iter()
        .zip(WINDOW_MODE_CARD_RECTS.iter())
        {
            let target = HitTarget::WindowModeCard(mode);
            let selected = state.window_mode == mode;
            let hovered = state.hovered == Some(target);

            self.draw_glass_card(rect, 14.0, selected, hovered, theme);
            self.draw_mini_desktop_preview(
                DipRect::new(
                    rect.left + 14.0,
                    rect.top + 14.0,
                    rect.right - 14.0,
                    rect.bottom - 76.0,
                ),
                is_dark,
                mode == OnboardingWindowMode::Expanded,
            );

            if selected {
                self.draw_check_badge(
                    rect.right - 24.0,
                    rect.top + 24.0,
                    9.0,
                    Self::brand_periwinkle(),
                    Color::rgb(0xFF, 0xFF, 0xFF),
                );
            }

            self.text_box(
                title,
                &ct_fmt,
                [
                    rect.left + 16.0,
                    rect.bottom - 66.0,
                    rect.right - 16.0,
                    rect.bottom - 44.0,
                ],
                Self::primary_text(theme),
                true,
            );
            self.text_box(
                desc,
                &csw_fmt,
                [
                    rect.left + 16.0,
                    rect.bottom - 44.0,
                    rect.right - 16.0,
                    rect.bottom - 10.0,
                ],
                Self::muted_text(theme),
                false,
            );
            self.draw_focus_ring_if_focused(state, target, rect, 14.0, theme);
        }
    }

    fn draw_tour_vignette(&mut self, idx: usize, area: DipRect, accent: Color, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;
        let (panel_bg, surface, muted) = if is_dark {
            (
                Color::rgb(0x0B, 0x0C, 0x10),
                Color::rgb(0x16, 0x18, 0x20),
                Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.18),
            )
        } else {
            (
                Color::rgb(0xF1, 0xF4, 0xFA),
                Color::rgb(0xFF, 0xFF, 0xFF),
                Color::rgb(0x0F, 0x17, 0x2A).with_alpha(0.16),
            )
        };
        let rim = Self::hairline_border(theme);

        self.fill_rounded(area, 8.0, panel_bg);
        self.stroke_rounded(area, 8.0, 0.8, rim);

        match idx {
            0 => {
                let split_x = area.left + area.width() * 0.44;
                self.draw_line(
                    split_x,
                    area.top + 6.0,
                    split_x,
                    area.bottom - 6.0,
                    0.8,
                    rim,
                );
                for r in 0..3 {
                    let y = area.top + 10.0 + (r as f32) * 20.0;
                    let (rl, rr) = (area.left + 8.0, split_x - 7.0);
                    if r == 0 {
                        self.fill_box([rl, y, rr, y + 16.0], 4.0, accent.with_alpha(0.24));
                    }
                    self.fill_box(
                        [rl + 4.0, y + 4.0, rl + 12.0, y + 12.0],
                        2.0,
                        if r == 0 { accent } else { muted },
                    );
                    let lcol = if r == 0 {
                        Self::primary_text(theme).with_alpha(0.8)
                    } else {
                        muted
                    };
                    self.draw_line(
                        rl + 17.0,
                        y + 8.0,
                        rr - 8.0 - (r as f32) * 8.0,
                        y + 8.0,
                        2.0,
                        lcol,
                    );
                }
                let (pvl, pvt, pvr, pvb) = (
                    split_x + 8.0,
                    area.top + 10.0,
                    area.right - 10.0,
                    area.bottom - 10.0,
                );
                self.fill_box([pvl, pvt, pvr, pvb], 5.0, surface);
                self.fill_box(
                    [pvl + 8.0, pvt + 8.0, pvr - 22.0, pvt + 18.0],
                    2.5,
                    accent.with_alpha(0.32),
                );
                for ln in 0..3 {
                    let ly = pvt + 25.0 + (ln as f32) * 10.0;
                    self.draw_line(
                        pvl + 8.0,
                        ly,
                        pvr - 18.0 - (ln as f32) * 14.0,
                        ly,
                        2.0,
                        muted,
                    );
                }
                self.fill_box([pvr - 5.0, pvt + 8.0, pvr - 2.5, pvt + 32.0], 1.2, muted);
            }
            1 => {
                let (cl, ct, cr, cb) = (
                    area.left + 14.0,
                    area.top + 12.0,
                    area.right - 86.0,
                    area.bottom - 12.0,
                );
                self.fill_box([cl, ct, cr, cb], 5.0, accent.with_alpha(0.10));
                self.stroke_box([cl, ct, cr, cb], 5.0, 1.3, accent.with_alpha(0.85));
                for ln in 0..3 {
                    let ly = ct + 14.0 + (ln as f32) * 13.0;
                    self.draw_line(
                        cl + 10.0,
                        ly,
                        cr - 12.0 - (ln as f32) * 18.0,
                        ly,
                        2.4,
                        Self::primary_text(theme).with_alpha(0.75),
                    );
                }
                let (qrl, qrt) = (area.right - 72.0, area.top + 13.0);
                self.fill_box(
                    [qrl, qrt, area.right - 16.0, area.top + 69.0],
                    5.0,
                    Color::rgb(0xFF, 0xFF, 0xFF),
                );
                let fg = Color::rgb(0x11, 0x13, 0x1A);
                let (cell, ox, oy) = (7.0_f32, qrl + 7.0, qrt + 7.0);
                for &(fx, fy) in &[(0.0, 0.0), (4.0, 0.0), (0.0, 4.0)] {
                    self.stroke_box(
                        [
                            ox + fx * cell,
                            oy + fy * cell,
                            ox + (fx + 2.0) * cell,
                            oy + (fy + 2.0) * cell,
                        ],
                        1.0,
                        1.8,
                        fg,
                    );
                }
                for &(mx, my) in &[(2.5, 2.5), (3.5, 3.5), (4.5, 4.5), (2.5, 4.5), (4.5, 2.5)] {
                    self.fill_box(
                        [
                            ox + mx * cell,
                            oy + my * cell,
                            ox + (mx + 0.85) * cell,
                            oy + (my + 0.85) * cell,
                        ],
                        0.8,
                        fg,
                    );
                }
            }
            2 => {
                let (lcx, lcy, lr) = (area.left + 44.0, area.center_y(), 27.0_f32);
                self.fill_circle(lcx, lcy, lr, surface);
                let px_cols = [
                    Color::rgb(0x3B, 0x82, 0xF6),
                    Color::rgb(0x63, 0x66, 0xF1),
                    Color::rgb(0xA8, 0x55, 0xF7),
                    Color::rgb(0x38, 0xBD, 0xF8),
                    accent,
                    Color::rgb(0xF4, 0x3F, 0x5E),
                    Color::rgb(0x10, 0xB9, 0x81),
                    Color::rgb(0xF5, 0x9E, 0x0B),
                    Color::rgb(0xEC, 0x48, 0x99),
                ];
                let step = 11.0_f32;
                for r in 0..3 {
                    for c in 0..3 {
                        self.fill_box(
                            [
                                lcx - 16.5 + (c as f32) * step,
                                lcy - 16.5 + (r as f32) * step,
                                lcx - 16.5 + ((c + 1) as f32) * step - 1.0,
                                lcy - 16.5 + ((r + 1) as f32) * step - 1.0,
                            ],
                            1.5,
                            px_cols[r * 3 + c],
                        );
                    }
                }
                self.stroke_box(
                    [lcx - 5.5, lcy - 5.5, lcx + 5.5, lcy + 5.5],
                    1.0,
                    1.5,
                    Color::rgb(0xFF, 0xFF, 0xFF),
                );
                self.stroke_circle(lcx, lcy, lr, 2.0, accent.with_alpha(0.85));

                let (bl, bt, br, bb) = (
                    area.left + 84.0,
                    area.top + 14.0,
                    area.right - 14.0,
                    area.top + 38.0,
                );
                self.fill_box([bl, bt, br, bb], 5.0, surface);
                self.fill_box([bl + 6.0, bt + 5.0, bl + 20.0, bb - 5.0], 3.0, accent);
                let sm = self.keycap_sm_format.clone();
                self.text_box(
                    "#EC4899 · OKLCH",
                    &sm,
                    [bl + 24.0, bt, br - 6.0, bb],
                    Self::primary_text(theme),
                    true,
                );
                let ramp = [
                    Color::rgb(0xFC, 0xE7, 0xF3),
                    Color::rgb(0xF9, 0xA8, 0xD4),
                    accent,
                    Color::rgb(0xBE, 0x18, 0x5D),
                    Color::rgb(0x83, 0x18, 0x43),
                ];
                let sw_w = ((br - bl) - 16.0) / 5.0;
                for (i, &c) in ramp.iter().enumerate() {
                    let sx = bl + (i as f32) * (sw_w + 4.0);
                    self.fill_box([sx, area.top + 46.0, sx + sw_w, area.bottom - 12.0], 4.0, c);
                }
            }
            3 => {
                let card = area.expand(-12.0);
                self.fill_rounded(card, 7.0, surface);
                self.stroke_rounded(card, 7.0, 0.9, rim);
                let mid = card.center_x();
                self.draw_line(mid, card.top + 10.0, mid, card.bottom - 10.0, 0.8, rim);
                let pill_f = self.pill_format.clone();
                let btn_f = self.button_format.clone();
                self.text_box(
                    "10kg + 500g",
                    &pill_f,
                    [
                        card.left + 4.0,
                        card.top + 6.0,
                        mid - 4.0,
                        card.bottom - 6.0,
                    ],
                    Self::muted_text(theme),
                    true,
                );
                self.text_box(
                    "10,500 g",
                    &btn_f,
                    [
                        mid + 4.0,
                        card.top + 6.0,
                        card.right - 4.0,
                        card.bottom - 6.0,
                    ],
                    accent,
                    true,
                );
            }
            4 => {
                let cs_f = self.card_sub_format.clone();
                for (i, (icol, label)) in [
                    (Color::rgb(0xF5, 0x9E, 0x0B), "projects / yal"),
                    (Self::brand_cyan(), "README.md"),
                ]
                .into_iter()
                .enumerate()
                {
                    let y = area.top + 10.0 + (i as f32) * 21.0;
                    let (rl, rr) = (area.left + 10.0, area.right - 10.0);
                    if i == 0 {
                        self.fill_box([rl, y, rr, y + 17.0], 4.0, surface);
                    }
                    self.fill_box([rl + 5.0, y + 4.0, rl + 14.0, y + 13.0], 2.0, icol);
                    self.text_box(
                        label,
                        &cs_f,
                        [rl + 20.0, y, rr - 8.0, y + 17.0],
                        Self::primary_text(theme).with_alpha(0.85),
                        true,
                    );
                }
                let snip = [
                    area.left + 10.0,
                    area.bottom - 26.0,
                    area.right - 10.0,
                    area.bottom - 8.0,
                ];
                self.fill_box(snip, 4.5, accent.with_alpha(0.18));
                self.stroke_box(snip, 4.5, 0.8, accent.with_alpha(0.45));
                let sm = self.keycap_sm_format.clone();
                self.text_box("!sig  →  Thanks & best regards!", &sm, snip, accent, true);
            }
            _ => {
                let mon = DipRect::new(
                    area.left + 18.0,
                    area.top + 10.0,
                    area.right - 18.0,
                    area.bottom - 10.0,
                );
                self.fill_rounded(mon, 6.0, surface);
                self.stroke_rounded(mon, 6.0, 1.0, rim);
                let left_pane = [
                    mon.left + 6.0,
                    mon.top + 6.0,
                    mon.center_x() - 3.0,
                    mon.bottom - 6.0,
                ];
                self.fill_box(left_pane, 4.0, accent.with_alpha(0.24));
                self.stroke_box(left_pane, 4.0, 1.1, accent.with_alpha(0.75));
                self.fill_box(
                    [
                        mon.center_x() + 3.0,
                        mon.top + 6.0,
                        mon.right - 6.0,
                        mon.center_y() - 2.0,
                    ],
                    4.0,
                    muted.with_alpha(0.55),
                );
                self.fill_box(
                    [
                        mon.center_x() + 3.0,
                        mon.center_y() + 2.0,
                        mon.right - 6.0,
                        mon.bottom - 6.0,
                    ],
                    4.0,
                    muted.with_alpha(0.35),
                );
            }
        }
    }

    pub(super) fn draw_step_tour(&mut self, state: &OnboardingState, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;

        self.draw_editorial_column(
            "BUILT-IN POWER TOOLS",
            134.0,
            "Everything built\nright in",
            (160.0, 252.0),
            "No browser runtimes or plugin setup required. Your daily clipboard, OCR, color, math, file & window tools live one shortcut away.",
            (264.0, 362.0),
            theme,
        );

        let portable = state.config.portable_mode;
        let strip_hovered = !portable && state.hovered == Some(HitTarget::LaunchAtLogin);
        self.draw_glass_card(LAUNCH_AT_LOGIN_RECT, 13.0, false, strip_hovered, theme);

        let ct_fmt = self.card_title_format.clone();
        let cs_fmt = self.card_sub_format.clone();
        let lr = LAUNCH_AT_LOGIN_RECT;
        self.text_box(
            "Launch at Login",
            &ct_fmt,
            [
                lr.left + 16.0,
                lr.top + 13.0,
                lr.right - 82.0,
                lr.top + 34.0,
            ],
            if portable {
                Self::muted_text(theme)
            } else {
                Self::primary_text(theme)
            },
            true,
        );
        self.text_box(
            if portable {
                "Portable mode — disabled"
            } else {
                "Start hidden in tray · Space to toggle"
            },
            &cs_fmt,
            [
                lr.left + 16.0,
                lr.top + 35.0,
                lr.right - 82.0,
                lr.bottom - 11.0,
            ],
            Self::muted_text(theme),
            true,
        );

        let (track_w, track_h) = (50.0_f32, 26.0_f32);
        let track = DipRect::new(
            lr.right - 16.0 - track_w,
            lr.center_y() - track_h * 0.5,
            lr.right - 16.0,
            lr.center_y() + track_h * 0.5,
        );
        let toggle_on = !portable && state.launch_at_login;
        if toggle_on {
            self.fill_rounded_linear(
                track,
                track_h * 0.5,
                (track.left, track.top),
                (track.right, track.bottom),
                &[(0.0, Self::brand_indigo()), (1.0, Self::brand_cyan())],
            );
        } else {
            let off_bg = if is_dark {
                Color::rgba(0xFF, 0xFF, 0xFF, 0x16)
            } else {
                Color::rgba(0x0F, 0x17, 0x2A, 0x18)
            };
            self.fill_rounded(track, track_h * 0.5, off_bg);
            self.stroke_rounded(track, track_h * 0.5, 1.0, Self::hairline_border(theme));
        }
        let knob_r = 9.5_f32;
        let knob_cx = if toggle_on {
            track.right - knob_r - 3.5
        } else {
            track.left + knob_r + 3.5
        };
        let knob_cy = track.center_y();
        self.fill_circle(
            knob_cx,
            knob_cy + 1.0,
            knob_r,
            Color::rgb(0x00, 0x00, 0x00).with_alpha(0.28),
        );
        self.fill_circle(
            knob_cx,
            knob_cy,
            knob_r,
            Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(if portable { 0.45 } else { 1.0 }),
        );
        if !portable {
            self.draw_focus_ring_if_focused(state, HitTarget::LaunchAtLogin, lr, 13.0, theme);
        }

        let fallback_items;
        let items: &[TourFeatureItem] = if state.config.tour_items.is_empty() {
            fallback_items = default_tour_items(&state.hotkey_label);
            &fallback_items
        } else {
            &state.config.tour_items
        };

        for (idx, (item, &card)) in items.iter().take(6).zip(TOUR_GRID_RECTS.iter()).enumerate() {
            self.draw_glass_card(card, 13.0, false, false, theme);

            if let Some(brush) = self.radial_gradient(
                (card.left + 32.0, card.top + 22.0),
                (120.0, 82.0),
                &[
                    (
                        0.0,
                        item.accent.with_alpha(if is_dark { 0.14 } else { 0.08 }),
                    ),
                    (1.0, item.accent.with_alpha(0.0)),
                ],
            ) {
                unsafe {
                    self.target
                        .FillRoundedRectangle(&card.to_rounded(13.0), &brush);
                }
            }

            let badge = DipRect::new(
                card.left + 12.0,
                card.top + 12.0,
                card.left + 38.0,
                card.top + 38.0,
            );
            self.fill_rounded_linear(
                badge,
                7.5,
                (badge.left, badge.top),
                (badge.right, badge.bottom),
                &[
                    (
                        0.0,
                        item.accent.with_alpha(if is_dark { 0.24 } else { 0.16 }),
                    ),
                    (
                        1.0,
                        item.accent.with_alpha(if is_dark { 0.10 } else { 0.07 }),
                    ),
                ],
            );
            self.stroke_rounded(badge, 7.5, 0.9, item.accent.with_alpha(0.45));
            self.draw_tour_vector_icon(idx, badge, item.accent);

            self.text_box(
                &item.title,
                &ct_fmt,
                [
                    card.left + 46.0,
                    card.top + 13.0,
                    card.right - 92.0,
                    card.top + 37.0,
                ],
                Self::primary_text(theme),
                true,
            );
            self.draw_mini_keycaps_right(&item.shortcut, card.right - 12.0, card.top + 25.0, theme);
            self.text_box(
                &item.subtitle,
                &cs_fmt,
                [
                    card.left + 12.0,
                    card.top + 43.0,
                    card.right - 12.0,
                    card.top + 61.0,
                ],
                Self::muted_text(theme),
                true,
            );
            self.draw_tour_vignette(
                idx,
                DipRect::new(
                    card.left + 12.0,
                    card.top + 66.0,
                    card.right - 12.0,
                    card.bottom - 12.0,
                ),
                item.accent,
                theme,
            );
        }
    }

    pub(super) fn draw_step_ready(
        &mut self,
        state: &OnboardingState,
        theme: &Theme,
        confetti: Option<&ConfettiBurst>,
    ) {
        let is_dark = theme.appearance == Appearance::Dark;
        let cx = WIZARD_WIDTH_DIP * 0.5;

        if state.celebrating {
            let elapsed = confetti.map_or(0.5, |b| b.elapsed);
            let badge_alpha = confetti.map_or(1.0, ConfettiBurst::badge_opacity);
            let cy = 266.0_f32;

            if elapsed < 0.55 && state.config.animations_enabled {
                let t = (elapsed / 0.55).clamp(0.0, 1.0);
                self.stroke_circle(
                    cx,
                    cy,
                    42.0 + t * 230.0,
                    2.6 * (1.0 - t * 0.6),
                    Self::brand_cyan().with_alpha((1.0 - t).powi(2) * 0.55),
                );
            }

            if badge_alpha > 0.01 {
                let emerald = Color::rgb(0x10, 0xB9, 0x81);
                self.fill_radial_glow(
                    (cx, cy),
                    (160.0, 160.0),
                    emerald.with_alpha(0.30 * badge_alpha),
                    Self::brand_cyan().with_alpha(0.11 * badge_alpha),
                    emerald.with_alpha(0.0),
                );
                if let Some(brush) = self.linear_gradient(
                    (cx - 42.0, cy - 42.0),
                    (cx + 42.0, cy + 42.0),
                    &[
                        (0.0, emerald.with_alpha(badge_alpha)),
                        (1.0, Self::brand_cyan().with_alpha(badge_alpha)),
                    ],
                ) {
                    let ellipse = D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: cy },
                        radiusX: 42.0,
                        radiusY: 42.0,
                    };
                    unsafe {
                        self.target.FillEllipse(&ellipse, &brush);
                    }
                }
                self.stroke_circle(
                    cx,
                    cy,
                    42.0,
                    1.6,
                    Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.38 * badge_alpha),
                );
                let check_col = Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(badge_alpha);
                self.draw_line(cx - 14.0, cy + 1.0, cx - 3.5, cy + 12.0, 4.2, check_col);
                self.draw_line(cx - 3.5, cy + 12.0, cx + 16.0, cy - 11.0, 4.2, check_col);

                let hero_fmt = self.hero_title_format.clone();
                let sub_fmt = self.subtitle_format.clone();
                self.text_box(
                    "You're all set!",
                    &hero_fmt,
                    [160.0, 338.0, 880.0, 392.0],
                    Self::primary_text(theme).with_alpha(badge_alpha),
                    true,
                );
                self.text_box(
                    "Launching YAL…",
                    &sub_fmt,
                    [220.0, 398.0, 820.0, 432.0],
                    Self::muted_text(theme).with_alpha(badge_alpha),
                    true,
                );
            }
            return;
        }

        let title_fmt = self.step_title_format.clone();
        let sub_fmt = self.subtitle_format.clone();
        let pill_fmt = self.pill_format.clone();
        let cap_fmt = self.caption_center_format.clone();

        self.text_box(
            "You're ready to fly",
            &title_fmt,
            [140.0, 68.0, 900.0, 114.0],
            Self::primary_text(theme),
            true,
        );
        self.text_box(
            if state.config.hotkey_service_available {
                "Press your assigned shortcut to celebrate and launch YAL."
            } else {
                "Global hotkey hook is unavailable — click Open YAL below to launch."
            },
            &sub_fmt,
            [160.0, 118.0, 880.0, 150.0],
            Self::muted_text(theme),
            true,
        );

        self.draw_machined_hardware_keys(
            &state.hotkey_label,
            (cx, 314.0),
            840.0,
            false,
            false,
            theme,
        );

        let hint = if state.config.hotkey_service_available {
            format!("● Listening for {}…", state.hotkey_label)
        } else {
            "Ready to launch — click Open YAL below".to_string()
        };
        self.text_box(
            &hint,
            &pill_fmt,
            [240.0, 426.0, 800.0, 454.0],
            if is_dark {
                Self::brand_cyan()
            } else {
                Self::brand_indigo()
            },
            true,
        );
        self.text_box(
            "Or press Enter / click Open YAL in the bar below",
            &cap_fmt,
            [240.0, 462.0, 800.0, 488.0],
            Self::muted_text(theme).with_alpha(0.75),
            true,
        );
    }

    pub(super) fn draw_confetti(&mut self, burst: &ConfettiBurst) {
        if !burst.animations_enabled || burst.particles.is_empty() {
            return;
        }
        for p in &burst.particles {
            if p.alpha <= 0.01 {
                continue;
            }
            let col = p.color.with_alpha(p.alpha);
            if p.is_circle {
                self.fill_circle(p.x, p.y, p.width * 0.52, col);
            } else if let Some(brush) = self.brush(col) {
                let flutter = (p.angle * 1.7).cos().abs().clamp(0.32, 1.0);
                let (hw, hh) = (p.width * 0.55, (p.height * 0.55) * flutter);
                let (sin, cos) = p.angle.sin_cos();
                let transform = Matrix3x2 {
                    M11: cos,
                    M12: sin,
                    M21: -sin,
                    M22: cos,
                    M31: p.x - p.x * cos + p.y * sin,
                    M32: p.y - p.x * sin - p.y * cos,
                };
                let rr = d2d_rounded(p.x - hw, p.y - hh, p.x + hw, p.y + hh, 1.8);
                unsafe {
                    self.target.SetTransform(&transform);
                    self.target.FillRoundedRectangle(&rr, &brush);
                    self.target.SetTransform(&Matrix3x2::identity());
                }
            }
        }
    }
}
