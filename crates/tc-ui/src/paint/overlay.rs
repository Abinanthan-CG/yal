//! Header chrome, footer bar, shortcut keycaps, badges/pills, and floating action menu.

use windows::Win32::Graphics::Direct2D::{
    Common::D2D_RECT_F, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE, D2D1_ROUNDED_RECT,
};
use windows_numerics::Vector2;

use crate::model::{ActionMenuModel, Model, ToastKind, ACTION_MENU_HEADER_H, ACTION_MENU_ROW_H};
use crate::theme::{Appearance, Color, Theme};

use super::{measure_width, shortcut_keycap_tokens, Renderer};

impl Renderer {
    pub(super) fn draw_footer(
        &mut self,
        model: &Model,
        theme: &Theme,
        top: f32,
        width: f32,
        height: f32,
    ) {
        let mid_y = top + height / 2.0;
        let left_x = 16.0;

        if let Some(toast) = model.toast.as_ref() {
            let dot_col = match toast.kind {
                ToastKind::Success => Color::rgb(0x59, 0xd4, 0x99),
                ToastKind::Info => theme.accent,
                ToastKind::Error => Color::rgb(0xff, 0x63, 0x63),
            };
            let halo = D2D1_ELLIPSE {
                point: Vector2 {
                    X: left_x + 5.0,
                    Y: mid_y,
                },
                radiusX: 6.0,
                radiusY: 6.0,
            };
            let dot = D2D1_ELLIPSE {
                point: Vector2 {
                    X: left_x + 5.0,
                    Y: mid_y,
                },
                radiusX: 3.2,
                radiusY: 3.2,
            };
            if let Some(b) = self.brush(dot_col.with_alpha(0.24)) {
                unsafe {
                    self.target.FillEllipse(&halo, &b);
                }
            }
            if let Some(b) = self.brush(dot_col) {
                unsafe {
                    self.target.FillEllipse(&dot, &b);
                }
            }
            if let Some(layout) = self.layout(&toast.message, &self.footer_format, 320.0, 18.0) {
                if let Some(brush) = self.brush(theme.text) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: left_x + 18.0,
                                Y: mid_y - 8.5,
                            },
                            &layout,
                            &brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }
            }
        } else if let Some(active_emoji) = model.grid.as_ref().and_then(|g| g.active_cell()) {
            let status = if active_emoji.pinned {
                format!("{}  {}  ·  Pinned", active_emoji.glyph, active_emoji.name)
            } else {
                format!("{}  {}", active_emoji.glyph, active_emoji.name)
            };
            if let Some(layout) = self.layout(&status, &self.footer_format, 300.0, 18.0) {
                if let Some(brush) = self.brush(theme.text_dim) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: left_x,
                                Y: mid_y - 8.5,
                            },
                            &layout,
                            &brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                        );
                    }
                }
            }
        } else {
            // Subtle minimal dual-bar footer mark matching Raycast's left-side menu icon.
            let bar_col = theme.text_dim.with_alpha(0.65);
            let top_bar = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: left_x,
                    top: mid_y - 3.5,
                    right: left_x + 13.0,
                    bottom: mid_y - 2.0,
                },
                radiusX: 0.75,
                radiusY: 0.75,
            };
            let bot_bar = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: left_x,
                    top: mid_y + 1.5,
                    right: left_x + 9.0,
                    bottom: mid_y + 3.0,
                },
                radiusX: 0.75,
                radiusY: 0.75,
            };
            if let Some(b) = self.brush(bar_col) {
                unsafe {
                    self.target.FillRoundedRectangle(&top_bar, &b);
                    self.target.FillRoundedRectangle(&bot_bar, &b);
                }
            }
        }

        // Right: exact Raycast action bar — `Copy Answer [↵]  |  Actions [Ctrl] [K]`.
        let mut cursor_right = width - 12.0;
        let sep_color = match theme.appearance {
            Appearance::Dark => Color::rgba(0xff, 0xff, 0xff, 0x33),
            Appearance::Light => Color::rgba(0x00, 0x00, 0x00, 0x26),
        };
        let total = model.footer_hints.len();
        for (rev_idx, (idx, (keycap, label))) in
            model.footer_hints.iter().enumerate().rev().enumerate()
        {
            if rev_idx > 0 {
                // Vertical 2×12px separator between action items.
                cursor_right -= 8.0;
                let sep = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cursor_right - 1.5,
                        top: mid_y - 6.0,
                        right: cursor_right,
                        bottom: mid_y + 6.0,
                    },
                    radiusX: 0.75,
                    radiusY: 0.75,
                };
                if let Some(b) = self.brush(sep_color) {
                    unsafe {
                        self.target.FillRoundedRectangle(&sep, &b);
                    }
                }
                cursor_right -= 11.5;
            }

            // 1. Separated individual framed keycaps (`Ctrl` + `K` or `↵`) on the right.
            let cap_total_w = self.draw_shortcut_keycaps(keycap, cursor_right, mid_y, theme);
            cursor_right -= cap_total_w + 8.0;

            // 2. Action label immediately to the left of its keycaps (Primary in bright white).
            let is_primary = idx == 0 && total >= 1;
            let fmt = if is_primary {
                &self.footer_primary_format
            } else {
                &self.footer_format
            };
            let label_col = if is_primary {
                theme.text
            } else {
                theme.text_dim
            };
            if let Some(label_layout) = self.layout(label, fmt, 150.0, 18.0) {
                let label_w = measure_width(&label_layout);
                let label_x = cursor_right - label_w;
                if let Some(brush) = self.brush(label_col) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: label_x,
                                Y: mid_y - 8.5,
                            },
                            &label_layout,
                            &brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }
                cursor_right = label_x - 2.0;
            }
        }
    }

    /// Draw Raycast-style separated framed keycaps (`"Ctrl+K"` -> `[Ctrl]` `2px` `[K]`),
    /// right-aligned at `right`, returning total width consumed.
    pub(super) fn draw_shortcut_keycaps(
        &mut self,
        shortcut: &str,
        right: f32,
        center_y: f32,
        theme: &Theme,
    ) -> f32 {
        let keys = shortcut_keycap_tokens(shortcut);
        if keys.is_empty() {
            return 0.0;
        }
        let border_col = match theme.appearance {
            Appearance::Dark => Color::rgba(0xff, 0xff, 0xff, 0x33),
            Appearance::Light => Color::rgba(0x00, 0x00, 0x00, 0x2b),
        };
        let fg_col = theme.text_dim;
        let mut cursor = right;
        let start_right = right;
        for (i, key) in keys.iter().rev().enumerate() {
            if i > 0 {
                cursor -= 3.0;
            }
            let cap_w = if let Some(probe) = self.layout(key, &self.keycap_format, 80.0, 16.0) {
                (measure_width(&probe) + 8.0).max(18.0)
            } else {
                18.0
            };
            let cap_h = 18.0_f32;
            let cap_left = cursor - cap_w;
            let cap_top = center_y - cap_h / 2.0;
            let cap_rect = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: cap_left,
                    top: cap_top,
                    right: cursor,
                    bottom: cap_top + cap_h,
                },
                radiusX: 4.0,
                radiusY: 4.0,
            };
            if let Some(border) = self.brush(border_col) {
                unsafe {
                    self.target
                        .DrawRoundedRectangle(&cap_rect, &border, 1.0, None);
                }
            }
            if let Some(centered) = self.layout(key, &self.keycap_format, cap_w, 16.0) {
                let y_nudge = if key.as_str() == "↵" { 1.0 } else { 2.0 };
                if let Some(fg) = self.brush(fg_col) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: cap_left,
                                Y: cap_top + y_nudge,
                            },
                            &centered,
                            &fg,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }
            }
            cursor = cap_left;
        }
        (start_right - cursor).max(0.0)
    }

    pub(super) fn draw_header_badge(&mut self, model: &Model, theme: &Theme, width: f32) {
        if let Some(badge) = model.header_badge.as_deref() {
            if !badge.is_empty() {
                let metrics = theme.metrics;
                let is_recording = badge.contains("Recording");
                let (badge_bg, badge_border, badge_fg) = if is_recording {
                    match theme.appearance {
                        Appearance::Dark => (
                            Color::rgba(0xf9, 0x73, 0x16, 0x2e),
                            Color::rgba(0xf9, 0x73, 0x16, 0xa8),
                            Color::rgb(0xfb, 0x92, 0x3c),
                        ),
                        Appearance::Light => (
                            Color::rgba(0xf9, 0x73, 0x16, 0x1e),
                            Color::rgba(0xea, 0x58, 0x0c, 0x88),
                            Color::rgb(0xc2, 0x41, 0x0c),
                        ),
                    }
                } else {
                    let bg = match theme.appearance {
                        Appearance::Dark => Color::rgba(0xff, 0xff, 0xff, 0x16),
                        Appearance::Light => Color::rgba(0x00, 0x00, 0x00, 0x10),
                    };
                    (bg, Color::rgba(0, 0, 0, 0), theme.text)
                };
                self.draw_pill_right(
                    badge,
                    width - 16.0,
                    metrics.field_height / 2.0,
                    badge_bg,
                    badge_border,
                    badge_fg,
                );
            }
        }
    }

    pub(super) fn draw_back_button(&mut self, theme: &Theme, left: f32, top: f32) {
        let size = 26.0_f32;
        let rect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left,
                top,
                right: left + size,
                bottom: top + size,
            },
            radiusX: 6.0,
            radiusY: 6.0,
        };
        let fill = match theme.appearance {
            Appearance::Dark => Color::rgba(0xff, 0xff, 0xff, 0x0d),
            Appearance::Light => Color::rgba(0x0f, 0x17, 0x2a, 0x0a),
        };
        if let Some(bg) = self.brush(fill) {
            unsafe {
                self.target.FillRoundedRectangle(&rect, &bg);
            }
        }
        if let Some(border) = self.brush(theme.border) {
            unsafe {
                self.target.DrawRoundedRectangle(&rect, &border, 1.0, None);
            }
        }
        if let Some(layout) = self.layout("←", &self.icon_format, size, size) {
            if let Some(fg) = self.brush(theme.text) {
                unsafe {
                    self.target.DrawTextLayout(
                        Vector2 {
                            X: left,
                            Y: top + 4.5,
                        },
                        &layout,
                        &fg,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
            }
        }
    }

    pub(super) fn draw_pill_left(
        &mut self,
        text: &str,
        left: f32,
        center_y: f32,
        bg: Color,
        border: Color,
        fg: Color,
    ) -> f32 {
        let Some(probe) = self.layout(text, &self.pill_format, 220.0, 18.0) else {
            return 0.0;
        };
        let text_w = measure_width(&probe);
        let pill_w = (text_w + 18.0).clamp(44.0, 210.0);
        let pill_h = 24.0;
        let top = center_y - pill_h / 2.0;
        self.paint_pill(text, left, top, pill_w, pill_h, bg, border, fg);
        pill_w
    }

    /// Paint the floating bottom-right Raycast-style `Ctrl+K` Action Panel Popover.
    pub(super) fn draw_action_menu(
        &mut self,
        menu: &ActionMenuModel,
        theme: &Theme,
        width: f32,
        height: f32,
    ) {
        let metrics = theme.metrics;
        // Soft backdrop scrim over the list so the Action Panel pops with depth.
        let scrim = match theme.appearance {
            Appearance::Dark => Color::rgba(0x00, 0x00, 0x00, 0x52),
            Appearance::Light => Color::rgba(0x0f, 0x17, 0x2a, 0x22),
        };
        self.fill_rect(
            0.0,
            metrics.field_height + 1.0,
            width,
            height - metrics.footer_height,
            scrim,
        );

        let (left, top, right, bottom) = menu.rect(metrics, height);
        let panel_w = right - left;
        let card = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left,
                top,
                right,
                bottom,
            },
            radiusX: 10.0,
            radiusY: 10.0,
        };
        let panel_bg = match theme.appearance {
            Appearance::Dark => Color::rgb(0x22, 0x22, 0x22),
            Appearance::Light => Color::rgb(0xff, 0xff, 0xff),
        };
        let panel_border = match theme.appearance {
            Appearance::Dark => Color::rgba(0xff, 0xff, 0xff, 0x24),
            Appearance::Light => Color::rgba(0x00, 0x00, 0x00, 0x1c),
        };
        if let Some(bg) = self.brush(panel_bg) {
            unsafe {
                self.target.FillRoundedRectangle(&card, &bg);
            }
        }
        if let Some(border) = self.brush(panel_border) {
            unsafe {
                self.target.DrawRoundedRectangle(&card, &border, 1.0, None);
            }
        }

        // Popover header bar: title or live filter query.
        let header_text = if menu.query.trim().is_empty() {
            if menu.title.is_empty() {
                "Actions — type to filter…".to_string()
            } else {
                format!("{} — Actions", menu.title)
            }
        } else {
            format!("Filter: {}", menu.query)
        };
        if let Some(hdr) = self.layout(&header_text, &self.section_format, panel_w - 24.0, 18.0) {
            let col = if menu.query.trim().is_empty() {
                theme.text_dim
            } else {
                theme.accent
            };
            if let Some(b) = self.brush(col) {
                unsafe {
                    self.target.DrawTextLayout(
                        Vector2 {
                            X: left + 12.0,
                            Y: top + 9.0,
                        },
                        &hdr,
                        &b,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
            }
        }
        self.fill_rect(
            left + 1.0,
            top + ACTION_MENU_HEADER_H,
            right - 1.0,
            top + ACTION_MENU_HEADER_H + 1.0,
            theme.border,
        );

        let filtered = menu.filtered_indices();
        let rows_top = top + ACTION_MENU_HEADER_H + 4.0;
        if filtered.is_empty() {
            if let Some(empty) = self.layout(
                "No matching actions",
                &self.footer_format,
                panel_w - 24.0,
                18.0,
            ) {
                if let Some(b) = self.brush(theme.text_dim) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: left + 12.0,
                                Y: rows_top + 6.0,
                            },
                            &empty,
                            &b,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }
            }
            return;
        }

        let slots = menu.visible_slots(metrics, height);
        let start = menu.scroll_start_for_slots(filtered.len(), slots);
        let visible = filtered.iter().enumerate().skip(start).take(slots);
        let mut last_sec: Option<&str> = None;

        let rows_clip = D2D_RECT_F {
            left: left + 1.0,
            top: rows_top,
            right: right - 1.0,
            bottom: (bottom - 4.0).max(rows_top),
        };
        unsafe {
            self.target
                .PushAxisAlignedClip(&rows_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        for (slot, (filtered_idx, &raw_idx)) in visible.enumerate() {
            let Some(item) = menu.items.get(raw_idx) else {
                continue;
            };
            let ry = rows_top + slot as f32 * ACTION_MENU_ROW_H;
            if slot > 0 && last_sec.is_some() && last_sec != Some(item.section.as_str()) {
                self.fill_rect(
                    left + 10.0,
                    ry,
                    right - 10.0,
                    ry + 1.0,
                    theme.border.with_alpha(0.6),
                );
            }
            last_sec = Some(item.section.as_str());

            let is_sel = filtered_idx == menu.selected;
            let is_hov = menu.hovered == Some(filtered_idx) && !is_sel;
            let row_rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: left + 6.0,
                    top: ry + 1.5,
                    right: right - 6.0,
                    bottom: ry + ACTION_MENU_ROW_H - 1.5,
                },
                radiusX: 6.0,
                radiusY: 6.0,
            };
            if is_sel {
                if let Some(b) = self.brush(theme.selection) {
                    unsafe {
                        self.target.FillRoundedRectangle(&row_rr, &b);
                    }
                }
            } else if is_hov {
                if let Some(b) = self.brush(theme.hover) {
                    unsafe {
                        self.target.FillRoundedRectangle(&row_rr, &b);
                    }
                }
            }

            let fg_col = if item.destructive {
                Color::rgb(0xf8, 0x71, 0x71)
            } else {
                theme.text
            };
            if let Some(gl) = self.layout(&item.glyph, &self.icon_format, 18.0, 18.0) {
                let gcol = if item.destructive {
                    Color::rgb(0xf8, 0x71, 0x71)
                } else {
                    theme.text_dim
                };
                if let Some(b) = self.brush(gcol) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: left + 12.0,
                                Y: ry + 7.5,
                            },
                            &gl,
                            &b,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }
            }

            let mut shortcut_reserve = 14.0_f32;
            if !item.shortcut.is_empty() {
                let sc_w = self.draw_shortcut_keycaps(
                    &item.shortcut,
                    right - 12.0,
                    ry + ACTION_MENU_ROW_H / 2.0,
                    theme,
                );
                shortcut_reserve = sc_w + 20.0;
            }
            let title_w = (panel_w - 36.0 - shortcut_reserve).max(40.0);
            if let Some(tl) = self.layout(&item.title, &self.action_title_format, title_w, 20.0) {
                if let Some(b) = self.brush(fg_col) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: left + 34.0,
                                Y: ry + 7.0,
                            },
                            &tl,
                            &b,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }
            }
        }

        unsafe {
            self.target.PopAxisAlignedClip();
        }
    }

    pub(super) fn draw_pill_right(
        &mut self,
        text: &str,
        right: f32,
        center_y: f32,
        bg: Color,
        border: Color,
        fg: Color,
    ) -> f32 {
        let Some(probe) = self.layout(text, &self.pill_format, 200.0, 18.0) else {
            return 0.0;
        };
        let text_w = measure_width(&probe);
        let pill_w = (text_w + 18.0).max(32.0);
        let pill_h = 22.0;
        let left = right - pill_w;
        let top = center_y - pill_h / 2.0;
        self.paint_pill(text, left, top, pill_w, pill_h, bg, border, fg);
        pill_w
    }

    pub(super) fn draw_pill_centered(
        &mut self,
        text: &str,
        center_x: f32,
        center_y: f32,
        bg: Color,
        border: Color,
        fg: Color,
    ) -> f32 {
        let Some(probe) = self.layout(text, &self.pill_format, 240.0, 18.0) else {
            return 0.0;
        };
        let text_w = measure_width(&probe);
        let pill_w = (text_w + 16.0).max(34.0);
        let pill_h = 20.0;
        let left = center_x - pill_w / 2.0;
        let top = center_y - pill_h / 2.0;
        self.paint_pill(text, left, top, pill_w, pill_h, bg, border, fg);
        pill_w
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_pill(
        &mut self,
        text: &str,
        left: f32,
        top: f32,
        width: f32,
        height: f32,
        bg: Color,
        border: Color,
        fg: Color,
    ) {
        let rect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left,
                top,
                right: left + width,
                bottom: top + height,
            },
            radiusX: 4.0,
            radiusY: 4.0,
        };
        if bg.alpha > 0.0 {
            if let Some(brush) = self.brush(bg) {
                unsafe {
                    self.target.FillRoundedRectangle(&rect, &brush);
                }
            }
        }
        if border.alpha > 0.0 {
            if let Some(brush) = self.brush(border) {
                unsafe {
                    self.target.DrawRoundedRectangle(&rect, &brush, 1.0, None);
                }
            }
        }
        if let Some(layout) = self.layout(text, &self.pill_format, width, height) {
            if let Some(brush) = self.brush(fg) {
                unsafe {
                    self.target.DrawTextLayout(
                        Vector2 {
                            X: left,
                            Y: top + (height - 15.0) / 2.0,
                        },
                        &layout,
                        &brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
            }
        }
    }
}
