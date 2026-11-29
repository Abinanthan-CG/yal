//! Per-step onboarding stage renderers (Welcome, Hotkey, Appearance, Tour, Ready) and confetti.

use windows::Win32::Graphics::Direct2D::{
    Common::D2D_RECT_F, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ELLIPSE, D2D1_ROUNDED_RECT,
};
use windows_numerics::{Matrix3x2, Vector2};

use crate::theme::{Appearance, Color, Theme};

use super::renderer::WizardRenderer;
use super::{
    default_tour_items, ConfettiBurst, DipRect, HitTarget, OnboardingAppearance, OnboardingState,
    OnboardingWindowMode, TourFeatureItem, APPEARANCE_CARD_RECTS, HOTKEY_BANNER_RECT,
    LAUNCH_AT_LOGIN_RECT, RECORDER_BOX_RECT, RESET_HOTKEY_RECT, TOUR_GRID_RECTS,
    WINDOW_MODE_CARD_RECTS, WIZARD_WIDTH_DIP,
};

impl WizardRenderer {
    pub(super) fn draw_step_welcome(&mut self, _state: &OnboardingState, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;
        let cx = WIZARD_WIDTH_DIP * 0.5;
        let cy = 228.0_f32;

        // Subtle architectural concentric orbital rings radiating from YAL's Launch Ring jewel.
        let ring_col = if is_dark {
            Color::rgb(0xFF, 0xFF, 0xFF)
        } else {
            Color::rgb(0x1E, 0x29, 0x3B)
        };
        for &(r, alpha) in &[(108.0_f32, 0.08_f32), (168.0, 0.045), (236.0, 0.025)] {
            self.stroke_circle(cx, cy, r, 1.0, ring_col.with_alpha(alpha));
        }

        // Monumental `118 × 118` DIP sculpted `assets/yal.svg` glass squircle floating in open dark space.
        self.draw_yal_squircle_hero(cx, cy, 118.0, theme);

        // Lower-anchored editorial cinema typography (no pill-box clutter).
        let title_fmt = self.hero_title_format.clone();
        self.draw_text_in_rect(
            "Welcome to YAL",
            &title_fmt,
            DipRect::new(140.0, 368.0, 900.0, 420.0),
            Self::primary_text(theme),
            true,
        );

        let sub_fmt = self.subtitle_format.clone();
        self.draw_text_in_rect(
            "Your pure-native shortcut to everything on Windows.\nBuilt in Rust + Direct2D — zero WebView2, zero bloat.",
            &sub_fmt,
            DipRect::new(220.0, 428.0, 820.0, 486.0),
            Self::muted_text(theme),
            false,
        );

        let cap_fmt = self.caption_center_format.clone();
        self.draw_text_in_rect(
            "Press Enter or click Get Started to set up in 20 seconds",
            &cap_fmt,
            DipRect::new(240.0, 510.0, 800.0, 536.0),
            Self::muted_text(theme).with_alpha(0.68),
            true,
        );
    }

    pub(super) fn draw_step_hotkey(&mut self, state: &OnboardingState, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;
        let cx = WIZARD_WIDTH_DIP * 0.5;

        let title_fmt = self.step_title_format.clone();
        self.draw_text_in_rect(
            "Set your launcher hotkey",
            &title_fmt,
            DipRect::new(120.0, 54.0, 920.0, 98.0),
            Self::primary_text(theme),
            true,
        );

        let sub_fmt = self.subtitle_format.clone();
        self.draw_text_in_rect(
            "Press this shortcut anywhere in Windows to open YAL instantaneously.",
            &sub_fmt,
            DipRect::new(160.0, 102.0, 880.0, 134.0),
            Self::muted_text(theme),
            true,
        );

        // Monumental floating `96×96` + `360×96` machined hardware keys on pure obsidian space!
        self.draw_machined_hardware_keys(
            &state.hotkey_label,
            (cx, 286.0),
            840.0,
            state.recording,
            state.recording,
            theme,
        );

        // Compact Raycast-style bottom glass control banner (`520 × 60` DIPs).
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
            let bg = if rec_hovered {
                if is_dark {
                    Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.085)
                } else {
                    Color::rgb(0xFF, 0xFF, 0xFF)
                }
            } else if is_dark {
                Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.05)
            } else {
                Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.85)
            };
            self.fill_rounded(RECORDER_BOX_RECT, 12.0, bg);
            self.stroke_rounded(
                RECORDER_BOX_RECT,
                12.0,
                1.0,
                Self::card_border_color(theme, false, rec_hovered),
            );
        }

        let left_title = if state.recording {
            "● Recording… Press your shortcut"
        } else {
            "Customize launcher shortcut"
        };
        let left_sub = if state.recording {
            "Chords (Alt+Space, Ctrl+Alt+T) or Double-Tap · Esc to cancel"
        } else {
            "Click Record or press R on your keyboard"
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
        self.draw_text_in_rect(
            left_title,
            &ct_fmt,
            DipRect::new(
                RECORDER_BOX_RECT.left + 18.0,
                RECORDER_BOX_RECT.top + 11.0,
                RECORDER_BOX_RECT.right - 156.0,
                RECORDER_BOX_RECT.top + 31.0,
            ),
            left_title_col,
            true,
        );
        self.draw_text_in_rect(
            left_sub,
            &cs_fmt,
            DipRect::new(
                RECORDER_BOX_RECT.left + 18.0,
                RECORDER_BOX_RECT.top + 32.0,
                RECORDER_BOX_RECT.right - 156.0,
                RECORDER_BOX_RECT.bottom - 9.0,
            ),
            Self::muted_text(theme),
            true,
        );

        // Right pill button inside control banner.
        let action_pill = DipRect::new(
            RECORDER_BOX_RECT.right - 144.0,
            RECORDER_BOX_RECT.top + 13.0,
            RECORDER_BOX_RECT.right - 14.0,
            RECORDER_BOX_RECT.bottom - 13.0,
        );
        let pill_bg = if state.recording {
            amber.with_alpha(0.24)
        } else if is_dark {
            Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(if rec_hovered { 0.18 } else { 0.12 })
        } else {
            Color::rgb(0x0F, 0x17, 0x2A).with_alpha(if rec_hovered { 0.14 } else { 0.09 })
        };
        self.fill_rounded(action_pill, 8.0, pill_bg);
        let btn_fmt = self.button_format.clone();
        self.draw_text_in_rect(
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

        // Inline feedback banner (error or warning) beneath control bar.
        if let Some(err) = state.hotkey_error.as_deref() {
            let bg = Color::rgba(0xEF, 0x44, 0x44, 0x1A);
            let border = Color::rgba(0xEF, 0x44, 0x44, 0x68);
            let fg = if is_dark {
                Color::rgb(0xFC, 0xA5, 0xA5)
            } else {
                Color::rgb(0xDC, 0x26, 0x26)
            };
            self.fill_rounded(HOTKEY_BANNER_RECT, 8.0, bg);
            self.stroke_rounded(HOTKEY_BANNER_RECT, 8.0, 1.0, border);
            let pill_fmt = self.pill_format.clone();
            self.draw_text_in_rect(err, &pill_fmt, HOTKEY_BANNER_RECT, fg, true);
        } else if let Some(warn) = state.hotkey_warning.as_deref() {
            let bg = Color::rgba(0xF5, 0x9E, 0x0B, 0x18);
            let border = Color::rgba(0xF5, 0x9E, 0x0B, 0x68);
            let fg = if is_dark {
                Color::rgb(0xFD, 0xBA, 0x74)
            } else {
                Color::rgb(0xB4, 0x53, 0x09)
            };
            self.fill_rounded(HOTKEY_BANNER_RECT, 8.0, bg);
            self.stroke_rounded(HOTKEY_BANNER_RECT, 8.0, 1.0, border);
            let pill_fmt = self.pill_format.clone();
            self.draw_text_in_rect(warn, &pill_fmt, HOTKEY_BANNER_RECT, fg, true);
        }

        // Subtle "Reset to Alt+Space" link when hotkey != "Alt+Space".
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
            let fg = if reset_hovered {
                Self::brand_cyan()
            } else {
                Self::muted_text(theme)
            };
            let pill_fmt = self.pill_format.clone();
            self.draw_text_in_rect("Reset to Alt+Space", &pill_fmt, RESET_HOTKEY_RECT, fg, true);
            self.draw_focus_ring_if_focused(
                state,
                HitTarget::ResetHotkey,
                RESET_HOTKEY_RECT,
                7.0,
                theme,
            );
        }
    }

    /// Draws a miniature realistic YAL palette inside a desktop preview thumbnail.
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

        let win_bg = if dark_mode {
            Color::rgb(0x17, 0x18, 0x1F)
        } else {
            Color::rgb(0xFF, 0xFF, 0xFF)
        };
        let win_rim = if dark_mode {
            Color::rgba(0xFF, 0xFF, 0xFF, 0x20)
        } else {
            Color::rgba(0x0F, 0x17, 0x2A, 0x1A)
        };
        let muted = if dark_mode {
            Color::rgba(0xFF, 0xFF, 0xFF, 0x22)
        } else {
            Color::rgba(0x0F, 0x17, 0x2A, 0x18)
        };

        if !expanded {
            let pill = DipRect::new(
                box_rect.left + 12.0,
                box_rect.center_y() - 9.5,
                box_rect.right - 12.0,
                box_rect.center_y() + 9.5,
            );
            self.fill_rounded(
                DipRect::new(pill.left, pill.top + 2.0, pill.right, pill.bottom + 2.5),
                5.5,
                Color::rgb(0x00, 0x00, 0x00).with_alpha(if dark_mode { 0.45 } else { 0.12 }),
            );
            self.fill_rounded(pill, 5.5, win_bg);
            self.stroke_rounded(pill, 5.5, 1.0, win_rim);
            self.fill_circle(pill.left + 8.5, pill.center_y(), 3.0, Self::brand_cyan());
            self.draw_line(
                pill.left + 16.0,
                pill.center_y(),
                pill.right - 14.0,
                pill.center_y(),
                2.0,
                muted,
            );
        } else {
            let win = DipRect::new(
                box_rect.left + 10.0,
                box_rect.top + 8.0,
                box_rect.right - 10.0,
                box_rect.bottom - 8.0,
            );
            self.fill_rounded(
                DipRect::new(win.left, win.top + 2.0, win.right, win.bottom + 2.5),
                6.0,
                Color::rgb(0x00, 0x00, 0x00).with_alpha(if dark_mode { 0.45 } else { 0.12 }),
            );
            self.fill_rounded(win, 6.0, win_bg);
            self.stroke_rounded(win, 6.0, 1.0, win_rim);
            self.fill_circle(win.left + 8.5, win.top + 9.0, 2.6, Self::brand_cyan());
            self.draw_line(
                win.left + 15.0,
                win.top + 9.0,
                win.right - 16.0,
                win.top + 9.0,
                1.8,
                muted,
            );
            self.draw_line(
                win.left + 2.0,
                win.top + 17.0,
                win.right - 2.0,
                win.top + 17.0,
                0.8,
                win_rim,
            );

            let row_colors = [
                Self::brand_periwinkle(),
                Color::rgb(0xF5, 0x9E, 0x0B),
                Color::rgb(0x10, 0xB9, 0x81),
            ];
            for (row_i, &icon_col) in row_colors.iter().enumerate() {
                let ry = win.top + 21.0 + (row_i as f32) * 14.5;
                if ry + 11.0 > win.bottom - 3.0 {
                    break;
                }
                let row_rect = DipRect::new(win.left + 4.0, ry, win.right - 4.0, ry + 11.5);
                if row_i == 0 {
                    self.fill_rounded(
                        row_rect,
                        3.5,
                        Self::brand_indigo().with_alpha(if dark_mode { 0.30 } else { 0.16 }),
                    );
                }
                let icon_box = DipRect::new(
                    row_rect.left + 3.0,
                    row_rect.center_y() - 3.2,
                    row_rect.left + 9.4,
                    row_rect.center_y() + 3.2,
                );
                self.fill_rounded(icon_box, 2.0, icon_col.with_alpha(0.85));
                self.draw_line(
                    row_rect.left + 13.5,
                    row_rect.center_y(),
                    row_rect.right - 10.0 - (row_i as f32) * 9.0,
                    row_rect.center_y(),
                    1.8,
                    if row_i == 0 {
                        if dark_mode {
                            Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.85)
                        } else {
                            Color::rgb(0x1E, 0x29, 0x3B)
                        }
                    } else {
                        muted
                    },
                );
            }
        }
    }

    pub(super) fn draw_step_appearance(&mut self, state: &OnboardingState, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;

        // Left 40% Editorial Column (`x = 56..392`, vertically centered, left-aligned).
        let sec_fmt = self.section_format.clone();
        self.draw_text_in_rect(
            "APPEARANCE & MODE",
            &sec_fmt,
            DipRect::new(56.0, 178.0, 384.0, 198.0),
            Self::brand_cyan(),
            true,
        );
        let ed_title = self.editorial_title_format.clone();
        self.draw_text_in_rect(
            "Make it feel\nlike home",
            &ed_title,
            DipRect::new(56.0, 204.0, 384.0, 296.0),
            Self::primary_text(theme),
            false,
        );
        let ed_body = self.editorial_body_format.clone();
        self.draw_text_in_rect(
            "Preview pure obsidian dark or crisp daylight live, and choose how YAL opens over your desktop.",
            &ed_body,
            DipRect::new(56.0, 308.0, 378.0, 390.0),
            Self::muted_text(theme),
            false,
        );
        let cs_fmt = self.card_sub_format.clone();
        self.draw_text_in_rect(
            "Keys 1 · 2 · 3 for theme  ·  Tab to switch focus",
            &cs_fmt,
            DipRect::new(56.0, 412.0, 384.0, 434.0),
            Self::muted_text(theme).with_alpha(0.72),
            true,
        );

        // Right 60% Studio Panel — Top Row: 3 Tall Appearance Scene Cards.
        let appearances = [
            (
                OnboardingAppearance::System,
                "System",
                "Follows Windows",
                "1",
            ),
            (OnboardingAppearance::Dark, "Dark", "Pure obsidian", "2"),
            (OnboardingAppearance::Light, "Light", "Crisp daylight", "3"),
        ];

        for ((variant, title, caption, key_hint), &rect) in
            appearances.iter().zip(APPEARANCE_CARD_RECTS.iter())
        {
            let target = HitTarget::AppearanceCard(*variant);
            let selected = state.appearance == *variant;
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

            let ct_fmt = self.card_title_format.clone();
            self.draw_text_in_rect(
                title,
                &ct_fmt,
                DipRect::new(
                    rect.left + 14.0,
                    rect.bottom - 52.0,
                    rect.right - 56.0,
                    rect.bottom - 32.0,
                ),
                Self::primary_text(theme),
                true,
            );
            self.draw_text_in_rect(
                caption,
                &cs_fmt,
                DipRect::new(
                    rect.left + 14.0,
                    rect.bottom - 32.0,
                    rect.right - 56.0,
                    rect.bottom - 13.0,
                ),
                Self::muted_text(theme),
                true,
            );

            let key_rect = DipRect::new(
                rect.right - 34.0,
                rect.bottom - 44.0,
                rect.right - 14.0,
                rect.bottom - 24.0,
            );
            let key_bg = if is_dark {
                Color::rgba(0xFF, 0xFF, 0xFF, 0x0C)
            } else {
                Color::rgba(0x0F, 0x17, 0x2A, 0x08)
            };
            self.fill_rounded(key_rect, 5.0, key_bg);
            self.stroke_rounded(key_rect, 5.0, 0.9, Self::hairline_border(theme));
            let kc_fmt = self.keycap_sm_format.clone();
            self.draw_text_in_rect(key_hint, &kc_fmt, key_rect, Self::muted_text(theme), true);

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

        // Right 60% Studio Panel — Bottom Row: 2 Wide Window Mode Cards.
        let modes = [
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
        ];

        for ((mode, title, desc), &rect) in modes.iter().zip(WINDOW_MODE_CARD_RECTS.iter()) {
            let target = HitTarget::WindowModeCard(*mode);
            let selected = state.window_mode == *mode;
            let hovered = state.hovered == Some(target);

            self.draw_glass_card(rect, 14.0, selected, hovered, theme);

            let preview_box = DipRect::new(
                rect.left + 14.0,
                rect.top + 14.0,
                rect.right - 14.0,
                rect.bottom - 76.0,
            );
            self.draw_mini_desktop_preview(
                preview_box,
                is_dark,
                *mode == OnboardingWindowMode::Expanded,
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

            let ct_fmt = self.card_title_format.clone();
            self.draw_text_in_rect(
                title,
                &ct_fmt,
                DipRect::new(
                    rect.left + 16.0,
                    rect.bottom - 66.0,
                    rect.right - 16.0,
                    rect.bottom - 44.0,
                ),
                Self::primary_text(theme),
                true,
            );
            let csw_fmt = self.card_sub_wrap_format.clone();
            self.draw_text_in_rect(
                desc,
                &csw_fmt,
                DipRect::new(
                    rect.left + 16.0,
                    rect.bottom - 44.0,
                    rect.right - 16.0,
                    rect.bottom - 10.0,
                ),
                Self::muted_text(theme),
                false,
            );

            self.draw_focus_ring_if_focused(state, target, rect, 14.0, theme);
        }
    }

    /// Hand-drawn live Direct2D miniature UI vignette rendered inside each Step 4 Bento card.
    fn draw_tour_vignette(&mut self, idx: usize, area: DipRect, accent: Color, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;
        let panel_bg = if is_dark {
            Color::rgb(0x0B, 0x0C, 0x10)
        } else {
            Color::rgb(0xF1, 0xF4, 0xFA)
        };
        let surface = if is_dark {
            Color::rgb(0x16, 0x18, 0x20)
        } else {
            Color::rgb(0xFF, 0xFF, 0xFF)
        };
        let muted = if is_dark {
            Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.18)
        } else {
            Color::rgb(0x0F, 0x17, 0x2A).with_alpha(0.16)
        };
        let rim = Self::hairline_border(theme);

        self.fill_rounded(area, 8.0, panel_bg);
        self.stroke_rounded(area, 8.0, 0.8, rim);

        match idx {
            0 => {
                // Clipboard History: mini split-view list (left) + preview card (right)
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
                    let row = DipRect::new(area.left + 8.0, y, split_x - 7.0, y + 16.0);
                    if r == 0 {
                        self.fill_rounded(row, 4.0, accent.with_alpha(0.24));
                    }
                    self.fill_rounded(
                        DipRect::new(
                            row.left + 4.0,
                            row.top + 4.0,
                            row.left + 12.0,
                            row.bottom - 4.0,
                        ),
                        2.0,
                        if r == 0 { accent } else { muted },
                    );
                    self.draw_line(
                        row.left + 17.0,
                        row.center_y(),
                        row.right - 8.0 - (r as f32) * 8.0,
                        row.center_y(),
                        2.0,
                        if r == 0 {
                            Self::primary_text(theme).with_alpha(0.8)
                        } else {
                            muted
                        },
                    );
                }
                // Right preview lines + scrollbar
                let pv = DipRect::new(
                    split_x + 8.0,
                    area.top + 10.0,
                    area.right - 10.0,
                    area.bottom - 10.0,
                );
                self.fill_rounded(pv, 5.0, surface);
                self.fill_rounded(
                    DipRect::new(pv.left + 8.0, pv.top + 8.0, pv.right - 22.0, pv.top + 18.0),
                    2.5,
                    accent.with_alpha(0.32),
                );
                for ln in 0..3 {
                    let ly = pv.top + 25.0 + (ln as f32) * 10.0;
                    self.draw_line(
                        pv.left + 8.0,
                        ly,
                        pv.right - 18.0 - (ln as f32) * 14.0,
                        ly,
                        2.0,
                        muted,
                    );
                }
                self.fill_rounded(
                    DipRect::new(pv.right - 5.0, pv.top + 8.0, pv.right - 2.5, pv.top + 32.0),
                    1.2,
                    muted,
                );
            }
            1 => {
                // Screen OCR & QR: dimmed crop + glowing amber cutout + crisp mini 5x5 QR matrix!
                let crop = DipRect::new(
                    area.left + 14.0,
                    area.top + 12.0,
                    area.right - 86.0,
                    area.bottom - 12.0,
                );
                self.fill_rounded(crop, 5.0, accent.with_alpha(0.10));
                self.stroke_rounded(crop, 5.0, 1.3, accent.with_alpha(0.85));
                for ln in 0..3 {
                    let ly = crop.top + 14.0 + (ln as f32) * 13.0;
                    self.draw_line(
                        crop.left + 10.0,
                        ly,
                        crop.right - 12.0 - (ln as f32) * 18.0,
                        ly,
                        2.4,
                        Self::primary_text(theme).with_alpha(0.75),
                    );
                }
                // Mini QR code matrix on right
                let qr = DipRect::new(
                    area.right - 72.0,
                    area.top + 13.0,
                    area.right - 16.0,
                    area.top + 69.0,
                );
                self.fill_rounded(qr, 5.0, Color::rgb(0xFF, 0xFF, 0xFF));
                let fg = Color::rgb(0x11, 0x13, 0x1A);
                let cell = 7.0_f32;
                let ox = qr.left + 7.0;
                let oy = qr.top + 7.0;
                // 3 QR finder squares + inner data modules
                for &(fx, fy) in &[(0.0, 0.0), (4.0, 0.0), (0.0, 4.0)] {
                    self.stroke_rounded(
                        DipRect::new(
                            ox + fx * cell,
                            oy + fy * cell,
                            ox + (fx + 2.0) * cell,
                            oy + (fy + 2.0) * cell,
                        ),
                        1.0,
                        1.8,
                        fg,
                    );
                }
                for &(mx, my) in &[(2.5, 2.5), (3.5, 3.5), (4.5, 4.5), (2.5, 4.5), (4.5, 2.5)] {
                    self.fill_rounded(
                        DipRect::new(
                            ox + mx * cell,
                            oy + my * cell,
                            ox + (mx + 0.85) * cell,
                            oy + (my + 0.85) * cell,
                        ),
                        0.8,
                        fg,
                    );
                }
            }
            2 => {
                // Color Picker: mini circular pixel-grid magnifier loupe + 5-step color ramp!
                let lcx = area.left + 44.0;
                let lcy = area.center_y();
                let lr = 27.0_f32;
                self.fill_circle(lcx, lcy, lr, surface);
                // Crisp 3x3 magnified pixels inside loupe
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
                        let px_r = DipRect::new(
                            lcx - 16.5 + (c as f32) * step,
                            lcy - 16.5 + (r as f32) * step,
                            lcx - 16.5 + ((c + 1) as f32) * step - 1.0,
                            lcy - 16.5 + ((r + 1) as f32) * step - 1.0,
                        );
                        self.fill_rounded(px_r, 1.5, px_cols[r * 3 + c]);
                    }
                }
                self.stroke_rounded(
                    DipRect::new(lcx - 5.5, lcy - 5.5, lcx + 5.5, lcy + 5.5),
                    1.0,
                    1.5,
                    Color::rgb(0xFF, 0xFF, 0xFF),
                );
                self.stroke_circle(lcx, lcy, lr, 2.0, accent.with_alpha(0.85));

                // Right side: mini `#EC4899` badge + 5-step shade ramp
                let badge = DipRect::new(
                    area.left + 84.0,
                    area.top + 14.0,
                    area.right - 14.0,
                    area.top + 38.0,
                );
                self.fill_rounded(badge, 5.0, surface);
                self.fill_rounded(
                    DipRect::new(
                        badge.left + 6.0,
                        badge.top + 5.0,
                        badge.left + 20.0,
                        badge.bottom - 5.0,
                    ),
                    3.0,
                    accent,
                );
                let sm = self.keycap_sm_format.clone();
                self.draw_text_in_rect(
                    "#EC4899 · OKLCH",
                    &sm,
                    DipRect::new(
                        badge.left + 24.0,
                        badge.top,
                        badge.right - 6.0,
                        badge.bottom,
                    ),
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
                let sw_w = ((area.right - 14.0 - (area.left + 84.0)) - 16.0) / 5.0;
                for (i, &c) in ramp.iter().enumerate() {
                    let sx = area.left + 84.0 + (i as f32) * (sw_w + 4.0);
                    self.fill_rounded(
                        DipRect::new(sx, area.top + 46.0, sx + sw_w, area.bottom - 12.0),
                        4.0,
                        c,
                    );
                }
            }
            3 => {
                // Calculator & Units: mini Raycast-style split hero card (`10kg + 500g` -> `10,500 g`)
                let card = DipRect::new(
                    area.left + 12.0,
                    area.top + 12.0,
                    area.right - 12.0,
                    area.bottom - 12.0,
                );
                self.fill_rounded(card, 7.0, surface);
                self.stroke_rounded(card, 7.0, 0.9, rim);
                let mid = card.center_x();
                self.draw_line(mid, card.top + 10.0, mid, card.bottom - 10.0, 0.8, rim);
                let pill_f = self.pill_format.clone();
                let btn_f = self.button_format.clone();
                self.draw_text_in_rect(
                    "10kg + 500g",
                    &pill_f,
                    DipRect::new(
                        card.left + 4.0,
                        card.top + 6.0,
                        mid - 4.0,
                        card.bottom - 6.0,
                    ),
                    Self::muted_text(theme),
                    true,
                );
                self.draw_text_in_rect(
                    "10,500 g",
                    &btn_f,
                    DipRect::new(
                        mid + 4.0,
                        card.top + 6.0,
                        card.right - 4.0,
                        card.bottom - 6.0,
                    ),
                    accent,
                    true,
                );
            }
            4 => {
                // Files & Snippets: mini FTS5 file rows + glowing `!sig` snippet expansion badge
                let rows = [
                    (Color::rgb(0xF5, 0x9E, 0x0B), "projects / yal"),
                    (Self::brand_cyan(), "README.md"),
                ];
                let cs_f = self.card_sub_format.clone();
                for (i, &(icol, label)) in rows.iter().enumerate() {
                    let y = area.top + 10.0 + (i as f32) * 21.0;
                    let rr = DipRect::new(area.left + 10.0, y, area.right - 10.0, y + 17.0);
                    if i == 0 {
                        self.fill_rounded(rr, 4.0, surface);
                    }
                    self.fill_rounded(
                        DipRect::new(rr.left + 5.0, rr.top + 4.0, rr.left + 14.0, rr.bottom - 4.0),
                        2.0,
                        icol,
                    );
                    self.draw_text_in_rect(
                        label,
                        &cs_f,
                        DipRect::new(rr.left + 20.0, rr.top, rr.right - 8.0, rr.bottom),
                        Self::primary_text(theme).with_alpha(0.85),
                        true,
                    );
                }
                let snip = DipRect::new(
                    area.left + 10.0,
                    area.bottom - 26.0,
                    area.right - 10.0,
                    area.bottom - 8.0,
                );
                self.fill_rounded(snip, 4.5, accent.with_alpha(0.18));
                self.stroke_rounded(snip, 4.5, 0.8, accent.with_alpha(0.45));
                let sm = self.keycap_sm_format.clone();
                self.draw_text_in_rect("!sig  →  Thanks & best regards!", &sm, snip, accent, true);
            }
            _ => {
                // Window Manager: mini monitor frame with snapped luminous left/right tiled panes
                let mon = DipRect::new(
                    area.left + 18.0,
                    area.top + 10.0,
                    area.right - 18.0,
                    area.bottom - 10.0,
                );
                self.fill_rounded(mon, 6.0, surface);
                self.stroke_rounded(mon, 6.0, 1.0, rim);
                let left_pane = DipRect::new(
                    mon.left + 6.0,
                    mon.top + 6.0,
                    mon.center_x() - 3.0,
                    mon.bottom - 6.0,
                );
                let right_top = DipRect::new(
                    mon.center_x() + 3.0,
                    mon.top + 6.0,
                    mon.right - 6.0,
                    mon.center_y() - 2.0,
                );
                let right_bot = DipRect::new(
                    mon.center_x() + 3.0,
                    mon.center_y() + 2.0,
                    mon.right - 6.0,
                    mon.bottom - 6.0,
                );
                self.fill_rounded(left_pane, 4.0, accent.with_alpha(0.24));
                self.stroke_rounded(left_pane, 4.0, 1.1, accent.with_alpha(0.75));
                self.fill_rounded(right_top, 4.0, muted.with_alpha(0.55));
                self.fill_rounded(right_bot, 4.0, muted.with_alpha(0.35));
            }
        }
    }

    pub(super) fn draw_step_tour(&mut self, state: &OnboardingState, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;

        // Left 40% Editorial Column (`x = 56..388`, vertically balanced with Launch-at-Login switch below).
        let sec_fmt = self.section_format.clone();
        self.draw_text_in_rect(
            "BUILT-IN POWER TOOLS",
            &sec_fmt,
            DipRect::new(56.0, 134.0, 384.0, 154.0),
            Self::brand_cyan(),
            true,
        );
        let ed_title = self.editorial_title_format.clone();
        self.draw_text_in_rect(
            "Everything built\nright in",
            &ed_title,
            DipRect::new(56.0, 160.0, 384.0, 252.0),
            Self::primary_text(theme),
            false,
        );
        let ed_body = self.editorial_body_format.clone();
        self.draw_text_in_rect(
            "No browser runtimes or plugin setup required. Your daily clipboard, OCR, color, math, file & window tools live one shortcut away.",
            &ed_body,
            DipRect::new(56.0, 264.0, 380.0, 362.0),
            Self::muted_text(theme),
            false,
        );

        // Spacious Launch-at-Login studio switch card in left column.
        let portable = state.config.portable_mode;
        let strip_hovered = !portable && state.hovered == Some(HitTarget::LaunchAtLogin);
        self.draw_glass_card(LAUNCH_AT_LOGIN_RECT, 13.0, false, strip_hovered, theme);

        let ct_fmt = self.card_title_format.clone();
        let cs_fmt = self.card_sub_format.clone();
        let label_fg = if portable {
            Self::muted_text(theme)
        } else {
            Self::primary_text(theme)
        };
        self.draw_text_in_rect(
            "Launch at Login",
            &ct_fmt,
            DipRect::new(
                LAUNCH_AT_LOGIN_RECT.left + 16.0,
                LAUNCH_AT_LOGIN_RECT.top + 13.0,
                LAUNCH_AT_LOGIN_RECT.right - 82.0,
                LAUNCH_AT_LOGIN_RECT.top + 34.0,
            ),
            label_fg,
            true,
        );
        self.draw_text_in_rect(
            if portable {
                "Portable mode — disabled"
            } else {
                "Start hidden in tray · Space to toggle"
            },
            &cs_fmt,
            DipRect::new(
                LAUNCH_AT_LOGIN_RECT.left + 16.0,
                LAUNCH_AT_LOGIN_RECT.top + 35.0,
                LAUNCH_AT_LOGIN_RECT.right - 82.0,
                LAUNCH_AT_LOGIN_RECT.bottom - 11.0,
            ),
            Self::muted_text(theme),
            true,
        );

        // Tactile `52 × 26` DIP Raycast pill toggle switch.
        let track_w = 50.0_f32;
        let track_h = 26.0_f32;
        let track = DipRect::new(
            LAUNCH_AT_LOGIN_RECT.right - 16.0 - track_w,
            LAUNCH_AT_LOGIN_RECT.center_y() - track_h * 0.5,
            LAUNCH_AT_LOGIN_RECT.right - 16.0,
            LAUNCH_AT_LOGIN_RECT.center_y() + track_h * 0.5,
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
            if portable {
                Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.45)
            } else {
                Color::rgb(0xFF, 0xFF, 0xFF)
            },
        );
        if !portable {
            self.draw_focus_ring_if_focused(
                state,
                HitTarget::LaunchAtLogin,
                LAUNCH_AT_LOGIN_RECT,
                13.0,
                theme,
            );
        }

        // Right 60% 2×3 Bento Feature Showcase Grid with live Direct2D miniature UI vignettes!
        let fallback_items;
        let items: &[TourFeatureItem] = if state.config.tour_items.is_empty() {
            fallback_items = default_tour_items(&state.hotkey_label);
            &fallback_items
        } else {
            &state.config.tour_items
        };

        for (idx, (item, &card)) in items.iter().take(6).zip(TOUR_GRID_RECTS.iter()).enumerate() {
            self.draw_glass_card(card, 13.0, false, false, theme);

            // Soft top radial accent tint inside each bento card.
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
                let rr = card.to_rounded(13.0);
                unsafe {
                    self.target.FillRoundedRectangle(&rr, &brush);
                }
            }

            // Header row: tinted squircle vector icon + title + right-aligned live shortcut keycaps.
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

            self.draw_text_in_rect(
                &item.title,
                &ct_fmt,
                DipRect::new(
                    card.left + 46.0,
                    card.top + 13.0,
                    card.right - 92.0,
                    card.top + 37.0,
                ),
                Self::primary_text(theme),
                true,
            );
            self.draw_mini_keycaps_right(&item.shortcut, card.right - 12.0, card.top + 25.0, theme);

            self.draw_text_in_rect(
                &item.subtitle,
                &cs_fmt,
                DipRect::new(
                    card.left + 12.0,
                    card.top + 43.0,
                    card.right - 12.0,
                    card.top + 61.0,
                ),
                Self::muted_text(theme),
                true,
            );

            // Live miniature Direct2D UI vignette filling the lower half of the bento card!
            let vignette = DipRect::new(
                card.left + 12.0,
                card.top + 66.0,
                card.right - 12.0,
                card.bottom - 12.0,
            );
            self.draw_tour_vignette(idx, vignette, item.accent, theme);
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

            // Expanding celebratory shockwave ring flash across the 1040×640 cinema stage.
            if elapsed < 0.55 && state.config.animations_enabled {
                let t = (elapsed / 0.55).clamp(0.0, 1.0);
                let ring_r = 42.0 + t * 230.0;
                let ring_alpha = (1.0 - t).powi(2) * 0.55;
                self.stroke_circle(
                    cx,
                    cy,
                    ring_r,
                    2.6 * (1.0 - t * 0.6),
                    Self::brand_cyan().with_alpha(ring_alpha),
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
                self.draw_text_in_rect(
                    "You're all set!",
                    &hero_fmt,
                    DipRect::new(160.0, 338.0, 880.0, 392.0),
                    Self::primary_text(theme).with_alpha(badge_alpha),
                    true,
                );
                let sub_fmt = self.subtitle_format.clone();
                self.draw_text_in_rect(
                    "Launching YAL…",
                    &sub_fmt,
                    DipRect::new(220.0, 398.0, 820.0, 432.0),
                    Self::muted_text(theme).with_alpha(badge_alpha),
                    true,
                );
            }
            return;
        }

        let title_fmt = self.step_title_format.clone();
        self.draw_text_in_rect(
            "You're ready to fly",
            &title_fmt,
            DipRect::new(140.0, 68.0, 900.0, 114.0),
            Self::primary_text(theme),
            true,
        );

        let sub_text = if state.config.hotkey_service_available {
            "Press your assigned shortcut to celebrate and launch YAL."
        } else {
            "Global hotkey hook is unavailable — click Open YAL below to launch."
        };
        let sub_fmt = self.subtitle_format.clone();
        self.draw_text_in_rect(
            sub_text,
            &sub_fmt,
            DipRect::new(160.0, 118.0, 880.0, 150.0),
            Self::muted_text(theme),
            true,
        );

        // Monumental floating `96×96` + `360×96` machined hardware keys on open obsidian space (zero enclosing box!).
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
        let pill_fmt = self.pill_format.clone();
        self.draw_text_in_rect(
            &hint,
            &pill_fmt,
            DipRect::new(240.0, 426.0, 800.0, 454.0),
            if is_dark {
                Self::brand_cyan()
            } else {
                Self::brand_indigo()
            },
            true,
        );

        let cap_fmt = self.caption_center_format.clone();
        self.draw_text_in_rect(
            "Or press Enter / click Open YAL in the bar below",
            &cap_fmt,
            DipRect::new(240.0, 462.0, 800.0, 488.0),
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
            let Some(brush) = self.brush(col) else {
                continue;
            };

            if p.is_circle {
                let r = p.width * 0.52;
                let ellipse = D2D1_ELLIPSE {
                    point: Vector2 { X: p.x, Y: p.y },
                    radiusX: r,
                    radiusY: r,
                };
                unsafe {
                    self.target.FillEllipse(&ellipse, &brush);
                }
            } else {
                // Perspective 3D ribbon flutter (oscillating ribbon thickness from spin angle).
                let flutter = (p.angle * 1.7).cos().abs().clamp(0.32, 1.0);
                let hw = p.width * 0.55;
                let hh = (p.height * 0.55) * flutter;
                let (sin, cos) = p.angle.sin_cos();
                let transform = Matrix3x2 {
                    M11: cos,
                    M12: sin,
                    M21: -sin,
                    M22: cos,
                    M31: p.x - p.x * cos + p.y * sin,
                    M32: p.y - p.x * sin - p.y * cos,
                };
                let rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: p.x - hw,
                        top: p.y - hh,
                        right: p.x + hw,
                        bottom: p.y + hh,
                    },
                    radiusX: 1.8,
                    radiusY: 1.8,
                };
                unsafe {
                    self.target.SetTransform(&transform);
                    self.target.FillRoundedRectangle(&rr, &brush);
                    self.target.SetTransform(&Matrix3x2::identity());
                }
            }
        }
    }
}
