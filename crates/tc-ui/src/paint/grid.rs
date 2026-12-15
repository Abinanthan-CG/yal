//! 2D emoji/symbol grid with double-inset contrast selection rings and hover-widening overlay scrollbar.

use crate::model::{GridModel, GRID_CELL_HEIGHT};
use crate::theme::Theme;

use super::Renderer;

impl Renderer {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_emoji_grid(
        &mut self,
        grid: &GridModel,
        theme: &Theme,
        left: f32,
        list_top: f32,
        right: f32,
        list_bottom: f32,
        scroll: f32,
    ) {
        let cols = grid.cols();
        let cell_w = ((right - left) / cols as f32).max(28.0);
        let first_row = (scroll / GRID_CELL_HEIGHT).floor().max(0.0) as usize;
        let visible_rows = (((list_bottom - list_top) / GRID_CELL_HEIGHT).ceil() as usize) + 2;
        let end_row = (first_row + visible_rows).min(grid.row_count());

        let mut visible_glyphs: Vec<&str> = Vec::with_capacity((end_row - first_row) * cols);
        for r in first_row..end_row {
            let cell_top = list_top + r as f32 * GRID_CELL_HEIGHT - scroll;
            if cell_top + GRID_CELL_HEIGHT < list_top || cell_top > list_bottom {
                continue;
            }
            for c in 0..cols {
                let idx = r * cols + c;
                let Some(cell) = grid.cells.get(idx) else {
                    break;
                };
                visible_glyphs.push(cell.glyph.as_str());
            }
        }
        self.ensure_emoji_batch(&visible_glyphs, theme.text);

        for r in first_row..end_row {
            let cell_top = list_top + r as f32 * GRID_CELL_HEIGHT - scroll;
            if cell_top + GRID_CELL_HEIGHT < list_top || cell_top > list_bottom {
                continue;
            }
            for c in 0..cols {
                let idx = r * cols + c;
                let Some(cell) = grid.cells.get(idx) else {
                    break;
                };
                let cell_left = left + c as f32 * cell_w;
                let (tl, tt, tr, tb) = (
                    cell_left + 3.0,
                    cell_top + 3.0,
                    cell_left + cell_w - 3.0,
                    cell_top + GRID_CELL_HEIGHT - 3.0,
                );
                let is_selected = idx == grid.selected;
                let is_hovered = grid.hovered == Some(idx) && !is_selected;

                if is_selected {
                    self.fill_round(tl, tt, tr, tb, 8.0, theme.selection);
                    self.stroke_round(
                        tl + 2.5,
                        tt + 2.5,
                        tr - 2.5,
                        tb - 2.5,
                        5.5,
                        1.0,
                        theme.background.with_alpha(0.75),
                    );
                    self.stroke_round(
                        tl + 1.0,
                        tt + 1.0,
                        tr - 1.0,
                        tb - 1.0,
                        7.0,
                        1.8,
                        theme.fg_alpha(0.80),
                    );
                } else if is_hovered {
                    self.fill_round(tl, tt, tr, tb, 8.0, theme.hover);
                    self.stroke_round(
                        tl + 0.75,
                        tt + 0.75,
                        tr - 0.75,
                        tb - 0.75,
                        7.25,
                        1.2,
                        theme.fg_alpha(0.28),
                    );
                } else {
                    self.fill_round(tl, tt, tr, tb, 8.0, theme.fg_alpha(0.03));
                }

                if !self.draw_emoji_sprite(
                    &cell.glyph,
                    cell_left + cell_w * 0.5,
                    cell_top + 5.0,
                    theme.text,
                ) {
                    if let Some(glyph_layout) =
                        self.layout(&cell.glyph, &self.emoji_glyph_format, cell_w - 6.0, 34.0)
                    {
                        self.draw_layout_color_font(
                            &glyph_layout,
                            cell_left + 3.0,
                            cell_top + 6.0,
                            theme.text,
                        );
                    }
                }

                if let Some(label_layout) =
                    self.layout(&cell.name, &self.emoji_label_format, cell_w - 10.0, 14.0)
                {
                    self.draw_layout(
                        &label_layout,
                        cell_left + 5.0,
                        cell_top + GRID_CELL_HEIGHT - 19.0,
                        if is_selected {
                            theme.text
                        } else {
                            theme.text_dim
                        },
                    );
                }

                if cell.pinned {
                    self.fill_ellipse(
                        cell_left + cell_w - 10.0,
                        cell_top + 10.0,
                        2.8,
                        2.8,
                        theme.accent,
                    );
                }
            }
        }
    }

    pub(super) fn draw_scrollbar(
        &mut self,
        layout: &crate::model::PaletteLayout,
        scroll: f32,
        width: f32,
        theme: &Theme,
        hovered: bool,
    ) {
        let track_h = layout.viewport_height() - 8.0;
        if track_h <= 20.0 {
            return;
        }
        let bar_w = if hovered { 9.0_f32 } else { 5.0_f32 };
        let bar_r = bar_w * 0.5;
        let right = width - 2.5;
        let left = right - bar_w;

        if hovered {
            self.fill_round(
                left,
                layout.list_top + 4.0,
                right,
                layout.list_top + 4.0 + track_h,
                bar_r,
                theme.fg_alpha(0.06),
            );
        }

        let ratio = (layout.viewport_height() / layout.content_height).clamp(0.12, 1.0);
        let thumb_h = (track_h * ratio).max(24.0);
        let progress = (scroll / layout.max_scroll()).clamp(0.0, 1.0);
        let thumb_top = layout.list_top + 4.0 + progress * (track_h - thumb_h);
        self.fill_round(
            left,
            thumb_top,
            right,
            thumb_top + thumb_h,
            bar_r,
            theme.fg_alpha(if hovered { 0.52 } else { 0.34 }),
        );
    }
}
