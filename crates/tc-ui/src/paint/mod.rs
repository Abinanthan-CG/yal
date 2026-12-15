//! The palette's paint: Direct2D shapes, GPU-cached Windows app icons, and
//! DirectWrite typography in pure 1:1 DIP coordinates.

mod detail;
mod emoji_atlas;
mod grid;
mod overlay;
mod rows;
#[cfg(test)]
mod tests;

pub use detail::{
    detail_preview_text, detail_text_fingerprint, utf16_slice, word_bounds_utf16, DetailTextState,
};

use std::borrow::Borrow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::hash::{Hash, Hasher};

use windows::core::Interface;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::{
    Common::{
        D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_RECT_F,
        D2D_SIZE_U,
    },
    ID2D1Bitmap, ID2D1HwndRenderTarget, ID2D1LinearGradientBrush, ID2D1PathGeometry,
    ID2D1RadialGradientBrush, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_PROPERTIES, D2D1_EXTEND_MODE_CLAMP,
    D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout, IDWriteTypography, DWRITE_FONT_FEATURE,
    DWRITE_FONT_FEATURE_TAG_SLASHED_ZERO, DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TEXT_RANGE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
use windows_numerics::{Matrix3x2, Vector2};

use crate::d2d_shared::{
    apply_ellipsis_trimming, create_hwnd_render_target, create_round_stroke_style, d2d_rect,
    d2d_rounded, draw_line_d2d, draw_text_d2d, draw_vertical_fade_d2d, end_draw_ok,
    fill_ellipse_d2d, fill_rect_d2d, fill_rounded_d2d, resolved_display_font_family,
    resolved_mono_font_family, resolved_ui_font_family, shared_d2d_factory, shared_dwrite_factory,
    stroke_ellipse_d2d, stroke_rounded_d2d, DipRect,
};
pub(crate) use crate::d2d_shared::{
    build_launch_ring_geometry_scaled, dwrite_format, dwrite_format_wrapped, measure_height,
    measure_width, shortcut_keycap_tokens, to_d2d, EMOJI_FONT_FAMILY,
};
use crate::model::{IconBitmap, IconKind, Model, MASTER_SPLIT_RATIO};
use crate::theme::{Appearance, Color, Theme};

/// Maximum GPU-cached application icon bitmaps to keep RAM strictly bounded.
const MAX_CACHED_BITMAPS: usize = 128;

/// Maximum pixel dimension for GPU bitmaps retained across palette hides
/// (keeps small app/file icons warm while releasing large clipboard/detail previews).
const MAX_IDLE_BITMAP_EDGE_PX: u32 = 64;

/// Maximum small icon bitmaps retained across palette hides.
const MAX_IDLE_CACHED_BITMAPS: usize = 48;

/// Maximum cached DirectWrite text layouts per renderer (cleared cleanly at cap or on DPI change).
const MAX_TEXT_LAYOUT_CACHE: usize = 256;

/// Maximum cached DirectWrite text layouts retained across palette hides.
const MAX_IDLE_TEXT_LAYOUTS: usize = 192;

#[inline]
pub(super) fn should_retain_bitmap_on_hide(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && width <= MAX_IDLE_BITMAP_EDGE_PX && height <= MAX_IDLE_BITMAP_EDGE_PX
}

/// Maximum text byte length eligible for `IDWriteTextLayout` caching.
const MAX_CACHED_TEXT_BYTES: usize = 8192;

const LAYOUT_STYLE_PLAIN: u8 = 0;
const LAYOUT_STYLE_TABULAR: u8 = 1;
const LAYOUT_STYLE_KEYCAP: u8 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
struct TextLayoutCacheKey {
    format_ptr: usize,
    style_tag: u8,
    max_w_bits: u32,
    max_h_bits: u32,
    text: String,
}

trait LayoutCacheKeyRef {
    fn key_parts(&self) -> (usize, u8, u32, u32, &str);
}

impl LayoutCacheKeyRef for TextLayoutCacheKey {
    #[inline]
    fn key_parts(&self) -> (usize, u8, u32, u32, &str) {
        (
            self.format_ptr,
            self.style_tag,
            self.max_w_bits,
            self.max_h_bits,
            self.text.as_str(),
        )
    }
}

struct BorrowedLayoutKey<'a> {
    format_ptr: usize,
    style_tag: u8,
    max_w_bits: u32,
    max_h_bits: u32,
    text: &'a str,
}

impl LayoutCacheKeyRef for BorrowedLayoutKey<'_> {
    #[inline]
    fn key_parts(&self) -> (usize, u8, u32, u32, &str) {
        (
            self.format_ptr,
            self.style_tag,
            self.max_w_bits,
            self.max_h_bits,
            self.text,
        )
    }
}

impl<'a> Borrow<dyn LayoutCacheKeyRef + 'a> for TextLayoutCacheKey {
    fn borrow(&self) -> &(dyn LayoutCacheKeyRef + 'a) {
        self
    }
}

impl PartialEq for dyn LayoutCacheKeyRef + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.key_parts() == other.key_parts()
    }
}

impl Eq for dyn LayoutCacheKeyRef + '_ {}

impl Hash for dyn LayoutCacheKeyRef + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key_parts().hash(state);
    }
}

impl Hash for TextLayoutCacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key_parts().hash(state);
    }
}

/// Cache key for the window surface's static vertical linear gradient brush:
/// `(top_rgba_bits, bottom_rgba_bits, header_h_bits, height_bits)`.
type SurfaceGradientKey = ([u32; 4], [u32; 4], u32, u32);

#[inline]
fn color_key_bits(c: Color) -> [u32; 4] {
    [
        c.red.to_bits(),
        c.green.to_bits(),
        c.blue.to_bits(),
        c.alpha.to_bits(),
    ]
}

/// Cached footer button hit-test box populated during `Renderer::draw_footer`
/// so hover highlights, `WM_NCHITTEST`, and clicks match painted buttons 1:1 on every screen.
#[derive(Clone, Debug)]
pub(crate) struct FooterHitBox {
    pub(crate) index: usize,
    pub(crate) left: f32,
    pub(crate) right: f32,
    pub(crate) keycap: String,
}

/// Draws the palette onto a window in crisp 1:1 DIPs.
pub struct Renderer {
    target: ID2D1HwndRenderTarget,
    dwrite: IDWriteFactory,
    dpi: f32,
    tnum_typography: Option<IDWriteTypography>,
    keycap_typography: Option<IDWriteTypography>,
    name_format: IDWriteTextFormat,
    detail_format: IDWriteTextFormat,
    accessory_format: IDWriteTextFormat,
    section_format: IDWriteTextFormat,
    pill_format: IDWriteTextFormat,
    footer_format: IDWriteTextFormat,
    footer_primary_format: IDWriteTextFormat,
    keycap_format: IDWriteTextFormat,
    icon_format: IDWriteTextFormat,
    calc_expr_format: IDWriteTextFormat,
    calc_expr_med_format: IDWriteTextFormat,
    calc_expr_sm_format: IDWriteTextFormat,
    calc_answer_format: IDWriteTextFormat,
    calc_answer_med_format: IDWriteTextFormat,
    calc_answer_sm_format: IDWriteTextFormat,
    emoji_glyph_format: IDWriteTextFormat,
    emoji_label_format: IDWriteTextFormat,
    detail_body_format: IDWriteTextFormat,
    detail_mono_format: IDWriteTextFormat,
    meta_label_format: IDWriteTextFormat,
    meta_value_format: IDWriteTextFormat,
    ramp_label_format: IDWriteTextFormat,
    action_title_format: IDWriteTextFormat,
    editor_title_format: IDWriteTextFormat,
    round_stroke: Option<ID2D1StrokeStyle>,
    logo_ring: Option<ID2D1PathGeometry>,
    logo_arrow: Option<ID2D1PathGeometry>,
    solid_brush: ID2D1SolidColorBrush,
    effect_brush: ID2D1SolidColorBrush,
    bitmaps: HashMap<String, (ID2D1Bitmap, u32, u32)>,
    emoji_atlas: Option<emoji_atlas::EmojiGlyphAtlas>,
    text_layouts: RefCell<HashMap<TextLayoutCacheKey, IDWriteTextLayout>>,
    surface_gradient: Option<(SurfaceGradientKey, ID2D1LinearGradientBrush)>,
    footer_hit_boxes: Vec<FooterHitBox>,
    last_pixel_size: (u32, u32),
}

impl Renderer {
    /// Binds a renderer to a window at the given monitor DPI.
    pub fn new(hwnd: HWND, dpi: f32) -> Result<Self, String> {
        let factory = shared_d2d_factory()?;
        let dwrite = shared_dwrite_factory()?;
        let dpi = dpi.max(96.0);
        let (target, solid_brush, last_pixel_size) =
            create_hwnd_render_target(&factory, hwnd, dpi, true)?;
        let effect_brush = unsafe {
            target
                .CreateSolidColorBrush(&to_d2d(Color::rgba(0, 0, 0, 0)), None)
                .map_err(|error| format!("effect brush could not be created: {error}"))?
        };

        let ui_family = resolved_ui_font_family(&dwrite);
        let display_family = resolved_display_font_family(&dwrite);
        let mono_family = resolved_mono_font_family(&dwrite);
        let body_size = if dpi <= 96.0 { 12.9 } else { 13.0 };

        let fmt = |fam, w, sz, al| dwrite_format(&dwrite, fam, w, sz, al);
        let name_format = fmt(
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            body_size,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let detail_format = fmt(
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            body_size,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let accessory_format = fmt(
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            12.0,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        )?;
        let section_format = fmt(
            ui_family,
            DWRITE_FONT_WEIGHT_MEDIUM,
            11.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let pill_format = fmt(
            ui_family,
            DWRITE_FONT_WEIGHT_MEDIUM,
            11.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let footer_format = fmt(
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            12.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let footer_primary_format = fmt(
            ui_family,
            DWRITE_FONT_WEIGHT_MEDIUM,
            12.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let keycap_format = fmt(
            ui_family,
            DWRITE_FONT_WEIGHT_MEDIUM,
            10.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let icon_format = fmt(
            ui_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            12.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let calc_expr_format = fmt(
            display_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            24.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let calc_expr_med_format = fmt(
            display_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            19.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let calc_expr_sm_format = fmt(
            ui_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            15.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let calc_answer_format = fmt(
            display_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            24.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let calc_answer_med_format = fmt(
            display_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            19.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let calc_answer_sm_format = fmt(
            ui_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            16.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let emoji_glyph_format = fmt(
            EMOJI_FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            24.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let emoji_label_format = fmt(
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            10.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let detail_body_format = dwrite_format_wrapped(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            body_size,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let detail_mono_format = dwrite_format_wrapped(
            &dwrite,
            mono_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            12.2,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let meta_label_format = fmt(
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            11.5,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let meta_value_format = fmt(
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            11.5,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        )?;
        let ramp_label_format = fmt(
            ui_family,
            DWRITE_FONT_WEIGHT_MEDIUM,
            9.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let action_title_format = fmt(
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            body_size,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let editor_title_format = fmt(
            display_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            16.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;

        apply_ellipsis_trimming(
            &dwrite,
            &[
                &name_format,
                &detail_format,
                &accessory_format,
                &section_format,
                &footer_format,
                &footer_primary_format,
                &calc_expr_format,
                &calc_expr_med_format,
                &calc_expr_sm_format,
                &calc_answer_format,
                &calc_answer_med_format,
                &calc_answer_sm_format,
                &emoji_label_format,
                &meta_label_format,
                &meta_value_format,
                &ramp_label_format,
                &action_title_format,
                &editor_title_format,
            ],
        )?;

        let tnum_typography = build_typography(&dwrite, &[DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES]);
        let keycap_typography = build_typography(
            &dwrite,
            &[
                DWRITE_FONT_FEATURE_TAG_SLASHED_ZERO,
                DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
            ],
        );
        let round_stroke = create_round_stroke_style(&factory);
        let (logo_ring, logo_arrow) = build_launch_ring_geometry_scaled(&factory, 0.85);

        Ok(Self {
            target,
            dwrite,
            dpi,
            tnum_typography,
            keycap_typography,
            name_format,
            detail_format,
            accessory_format,
            section_format,
            pill_format,
            footer_format,
            footer_primary_format,
            keycap_format,
            icon_format,
            calc_expr_format,
            calc_expr_med_format,
            calc_expr_sm_format,
            calc_answer_format,
            calc_answer_med_format,
            calc_answer_sm_format,
            emoji_glyph_format,
            emoji_label_format,
            detail_body_format,
            detail_mono_format,
            meta_label_format,
            meta_value_format,
            ramp_label_format,
            action_title_format,
            editor_title_format,
            round_stroke,
            logo_ring,
            logo_arrow,
            solid_brush,
            effect_brush,
            bitmaps: HashMap::new(),
            emoji_atlas: None,
            text_layouts: RefCell::new(HashMap::with_capacity(64)),
            surface_gradient: None,
            footer_hit_boxes: Vec::new(),
            last_pixel_size,
        })
    }

    pub fn set_dpi(&mut self, dpi: f32) {
        let dpi = dpi.max(96.0);
        if (self.dpi - dpi).abs() > f32::EPSILON {
            self.text_layouts.borrow_mut().clear();
            self.surface_gradient = None;
            self.emoji_atlas = None;
            self.dpi = dpi;
            unsafe {
                self.target.SetDpi(dpi, dpi);
            }
        }
    }

    /// Pre-warms a batch of emoji glyphs into the software-rasterized GPU sprite atlas
    /// while hidden so the very first Emoji Picker open is instant with zero stall.
    pub fn prewarm_emoji_batch(&mut self, glyphs: &[&str], theme: &Theme) {
        self.ensure_emoji_batch(glyphs, theme.text);
    }

    pub(super) fn ensure_emoji_batch(&mut self, glyphs: &[&str], text_color: Color) {
        if glyphs.is_empty() {
            return;
        }
        if self
            .emoji_atlas
            .as_ref()
            .is_none_or(|a| (a.dpi() - self.dpi).abs() > f32::EPSILON)
        {
            self.emoji_atlas =
                emoji_atlas::EmojiGlyphAtlas::new(&self.target, self.dpi, text_color);
        }
        if let Some(atlas) = self.emoji_atlas.as_mut() {
            atlas.ensure_glyphs_batch(&self.dwrite, &self.emoji_glyph_format, glyphs, text_color);
        }
    }

    pub(super) fn draw_emoji_sprite(
        &mut self,
        glyph: &str,
        center_x: f32,
        top_y: f32,
        text_color: Color,
    ) -> bool {
        if self
            .emoji_atlas
            .as_ref()
            .is_none_or(|a| (a.dpi() - self.dpi).abs() > f32::EPSILON)
        {
            self.emoji_atlas =
                emoji_atlas::EmojiGlyphAtlas::new(&self.target, self.dpi, text_color);
        }
        let Some(atlas) = self.emoji_atlas.as_mut() else {
            return false;
        };
        let (tile_w, tile_h) = atlas.tile_dip_size();
        let scale = self.dpi / 96.0;
        let left = ((center_x - tile_w * 0.5) * scale).round() / scale;
        let top = (top_y * scale).round() / scale;
        let dest = d2d_rect(left, top, left + tile_w, top + tile_h);
        atlas.draw_glyph(
            &self.target,
            &self.dwrite,
            &self.emoji_glyph_format,
            glyph,
            dest,
            text_color,
        )
    }

    pub(super) fn draw_emoji_sprite_sized(
        &mut self,
        glyph: &str,
        dest: DipRect,
        text_color: Color,
    ) -> bool {
        if self
            .emoji_atlas
            .as_ref()
            .is_none_or(|a| (a.dpi() - self.dpi).abs() > f32::EPSILON)
        {
            self.emoji_atlas =
                emoji_atlas::EmojiGlyphAtlas::new(&self.target, self.dpi, text_color);
        }
        let Some(atlas) = self.emoji_atlas.as_mut() else {
            return false;
        };
        atlas.draw_glyph(
            &self.target,
            &self.dwrite,
            &self.emoji_glyph_format,
            glyph,
            dest.to_d2d(),
            text_color,
        )
    }

    /// Releases large transient GPU textures (such as clipboard/detail image previews)
    /// and oversized layout caches when hiding the palette, while keeping the render
    /// target, text formats, brushes, and small launcher app icons warm for instant reveal.
    pub fn trim_for_hide(&mut self) {
        self.bitmaps
            .retain(|_, (_, w, h)| should_retain_bitmap_on_hide(*w, *h));
        if self.bitmaps.len() > MAX_IDLE_CACHED_BITMAPS {
            self.bitmaps.clear();
        }
        let mut layouts = self.text_layouts.borrow_mut();
        if layouts.len() > MAX_IDLE_TEXT_LAYOUTS {
            layouts.clear();
        }
    }

    #[inline]
    pub(super) fn hairline(&self) -> f32 {
        Theme::hairline(self.dpi)
    }

    pub(crate) fn footer_hit_at(&self, x_dip: f32) -> Option<(usize, &str)> {
        self.footer_hit_boxes
            .iter()
            .find(|b| x_dip >= b.left && x_dip <= b.right)
            .map(|b| (b.index, b.keycap.as_str()))
    }

    pub fn size(&self) -> (f32, f32) {
        let size = unsafe { self.target.GetSize() };
        (size.width, size.height)
    }

    pub fn resize(&mut self, width: u32, height: u32) -> bool {
        let clamped = (width.max(1), height.max(1));
        if self.last_pixel_size == clamped {
            return false;
        }
        let size = D2D_SIZE_U {
            width: clamped.0,
            height: clamped.1,
        };
        unsafe {
            if self.target.Resize(&size).is_ok() {
                self.last_pixel_size = clamped;
                return true;
            }
        }
        false
    }

    fn brush(&mut self, color: Color) -> Option<ID2D1SolidColorBrush> {
        unsafe {
            self.solid_brush.SetColor(&to_d2d(color));
        }
        Some(self.solid_brush.clone())
    }

    pub(super) fn effect_brush(&mut self, color: Color) -> Option<ID2D1SolidColorBrush> {
        unsafe {
            self.effect_brush.SetColor(&to_d2d(color));
        }
        Some(self.effect_brush.clone())
    }

    #[inline]
    pub(super) fn fill_rect(&mut self, left: f32, top: f32, right: f32, bottom: f32, color: Color) {
        fill_rect_d2d(
            &self.target,
            &self.solid_brush,
            DipRect::new(left, top, right, bottom),
            color,
        );
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_round(
        &mut self,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        radius: f32,
        color: Color,
    ) {
        fill_rounded_d2d(
            &self.target,
            &self.solid_brush,
            DipRect::new(left, top, right, bottom),
            radius,
            color,
        );
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn stroke_round(
        &mut self,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        radius: f32,
        width: f32,
        color: Color,
    ) {
        stroke_rounded_d2d(
            &self.target,
            &self.solid_brush,
            DipRect::new(left, top, right, bottom),
            radius,
            width,
            color,
            None,
        );
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn stroke_round_styled(
        &mut self,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        radius: f32,
        width: f32,
        color: Color,
    ) {
        stroke_rounded_d2d(
            &self.target,
            &self.solid_brush,
            DipRect::new(left, top, right, bottom),
            radius,
            width,
            color,
            self.round_stroke.as_ref(),
        );
    }

    #[inline]
    pub(super) fn fill_ellipse(&mut self, cx: f32, cy: f32, rx: f32, ry: f32, color: Color) {
        fill_ellipse_d2d(&self.target, &self.solid_brush, (cx, cy), (rx, ry), color);
    }

    #[inline]
    pub(super) fn stroke_ellipse(
        &mut self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        width: f32,
        color: Color,
    ) {
        stroke_ellipse_d2d(
            &self.target,
            &self.solid_brush,
            (cx, cy),
            (rx, ry),
            width,
            color,
            self.round_stroke.as_ref(),
        );
    }

    #[inline]
    pub(super) fn draw_line_seg(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        width: f32,
        color: Color,
    ) {
        draw_line_d2d(
            &self.target,
            &self.solid_brush,
            (x0, y0),
            (x1, y1),
            width,
            color,
            self.round_stroke.as_ref(),
        );
    }

    #[inline]
    pub(super) fn draw_layout(&mut self, layout: &IDWriteTextLayout, x: f32, y: f32, color: Color) {
        draw_text_d2d(
            &self.target,
            &self.solid_brush,
            layout,
            (x, y),
            color,
            false,
        );
    }

    #[inline]
    pub(super) fn draw_layout_color_font(
        &mut self,
        layout: &IDWriteTextLayout,
        x: f32,
        y: f32,
        color: Color,
    ) {
        draw_text_d2d(&self.target, &self.solid_brush, layout, (x, y), color, true);
    }

    fn cached_bitmap(&mut self, key: &str, image: &IconBitmap) -> Option<ID2D1Bitmap> {
        if let Some((existing, _, _)) = self.bitmaps.get(key) {
            return Some(existing.clone());
        }
        let (size, pitch) = validate_icon_bitmap(image)?;
        if self.bitmaps.len() >= MAX_CACHED_BITMAPS {
            self.bitmaps.clear();
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_R8G8B8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let bitmap = unsafe {
            self.target
                .CreateBitmap(
                    size,
                    Some(image.premultiplied_rgba.as_ptr() as *const c_void),
                    pitch,
                    &props,
                )
                .ok()?
        };
        self.bitmaps
            .insert(key.to_string(), (bitmap.clone(), size.width, size.height));
        Some(bitmap)
    }

    pub fn draw(
        &mut self,
        model: &Model,
        theme: &Theme,
        detail_state: &mut DetailTextState,
    ) -> bool {
        let metrics = theme.metrics;
        let size = unsafe { self.target.GetSize() };
        let (width, height) = (size.width, size.height);
        let layout = model.layout(metrics);
        let pad = metrics.padding;
        let hl = self.hairline();

        unsafe {
            self.target.BeginDraw();
            self.target.Clear(Some(&to_d2d(theme.background)));
        }
        self.draw_window_surface(theme, width, height);

        if let Some(editor) = model.editor.as_ref() {
            detail_state.reset();
            self.draw_back_button(theme, 14.0, (metrics.field_height - 24.0) / 2.0);
            let title = if editor.title.is_empty() {
                "Edit Text"
            } else {
                editor.title.as_str()
            };
            let title_max_w = (width
                - metrics.field_inset
                - if model.header_badge.is_some() {
                    136.0
                } else {
                    20.0
                })
            .max(40.0);
            if let Some(title_layout) =
                self.layout(title, &self.editor_title_format, title_max_w, 22.0)
            {
                self.draw_layout(
                    &title_layout,
                    metrics.field_inset,
                    (metrics.field_height - 22.0) / 2.0,
                    theme.text,
                );
            }
            self.draw_header_badge(model, theme, width);

            self.fill_rect(
                1.0,
                metrics.field_height,
                (width - 1.0).max(1.0),
                metrics.field_height + hl,
                theme.border,
            );

            let (cl, ct, cr, cb) = (
                pad + 4.0,
                layout.list_top + 4.0,
                (width - pad - 4.0).max(pad + 12.0),
                (layout.list_bottom - 4.0).max(layout.list_top + 12.0),
            );
            self.fill_round(cl, ct, cr, cb, 8.0, theme.field);
            self.stroke_round(cl, ct, cr, cb, 8.0, hl, theme.fg_alpha(0.18));

            let footer_top = height - metrics.footer_height;
            self.fill_rect(0.0, footer_top, width, height, theme.footer_surface());
            self.fill_rect(
                1.0,
                footer_top,
                (width - 1.0).max(1.0),
                footer_top + hl,
                theme.border,
            );
            self.draw_footer(model, theme, footer_top, width, metrics.footer_height);

            if let Some(menu) = model.action_menu.as_ref() {
                self.draw_action_menu(menu, theme, width, height);
            }
            return end_draw_ok(&self.target);
        }

        if model.back_button {
            self.draw_back_button(theme, 14.0, (metrics.field_height - 24.0) / 2.0);
        } else {
            self.draw_search_glyph(theme, 16.0, metrics.field_height / 2.0);
        }

        if let Some(arg) = model.inline_arg.as_ref() {
            let label = format!("{} ▸", arg.command_name);
            self.draw_pill_left(
                &label,
                metrics.field_inset,
                metrics.field_height / 2.0,
                theme.accent.with_alpha(0.16),
                theme.accent.with_alpha(0.38),
                theme.accent,
            );
        }

        self.draw_header_badge(model, theme, width);

        if model.compact
            && model.action_menu.is_none()
            && model.detail.is_none()
            && model.grid.is_none()
        {
            detail_state.reset();
            return end_draw_ok(&self.target);
        }

        self.fill_rect(
            1.0,
            metrics.field_height,
            (width - 1.0).max(1.0),
            metrics.field_height + hl,
            theme.border,
        );
        if model.loading {
            self.draw_header_loader_beam(theme, width, metrics.field_height);
        }

        let split_x = if model.detail.is_some() && model.grid.is_none() {
            (width * MASTER_SPLIT_RATIO).round()
        } else {
            width
        };

        let viewport_clip = d2d_rect(0.0, layout.list_top, split_x, layout.list_bottom);
        unsafe {
            self.target
                .PushAxisAlignedClip(&viewport_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        let mut scrolled_viewport = false;
        if let Some(grid) = model.grid.as_ref() {
            if grid.cells.is_empty() {
                if let Some(tl) = self.layout(
                    "No matching emoji or symbols",
                    &self.footer_format,
                    width - pad * 4.0,
                    20.0,
                ) {
                    self.draw_layout(&tl, pad + 12.0, layout.list_top + 18.0, theme.text_dim);
                }
            } else {
                let show_scrollbar = layout.max_scroll() > 1.0;
                scrolled_viewport = show_scrollbar;
                let right_margin = if show_scrollbar { pad + 9.0 } else { pad };
                self.draw_emoji_grid(
                    grid,
                    theme,
                    pad,
                    layout.list_top,
                    width - right_margin,
                    layout.list_bottom,
                    model.scroll_offset,
                );
                if show_scrollbar {
                    self.draw_scrollbar(
                        &layout,
                        model.scroll_offset,
                        width,
                        theme,
                        model.scrollbar_hovered,
                    );
                }
            }
        } else if model.rows.is_empty() {
            let empty_text = if model.query.trim().is_empty() {
                "Start typing to search apps, commands, or calculate…"
            } else {
                "No matching results"
            };
            if let Some(tl) =
                self.layout(empty_text, &self.footer_format, split_x - pad * 3.0, 20.0)
            {
                self.draw_layout(&tl, pad + 12.0, layout.list_top + 18.0, theme.text_dim);
            }
        } else {
            let scroll = model.scroll_offset;
            for section in &layout.sections {
                let top = layout.list_top + section.y - scroll;
                if top + section.height < layout.list_top || top > layout.list_bottom {
                    continue;
                }
                if let Some(tl) = self.layout(
                    &section.title,
                    &self.section_format,
                    (split_x - pad * 2.0 - 16.0).max(40.0),
                    section.height,
                ) {
                    self.draw_layout(&tl, pad + 8.0, top + 5.0, theme.text_dim);
                }
            }

            let show_scrollbar = layout.max_scroll() > 1.0;
            scrolled_viewport = show_scrollbar;
            let right_margin = if show_scrollbar { pad + 9.0 } else { pad };

            for item in &layout.rows {
                let top = layout.list_top + item.y - scroll;
                if top + item.height < layout.list_top || top > layout.list_bottom {
                    continue;
                }
                let Some(row) = model.rows.get(item.index) else {
                    continue;
                };
                let is_selected = item.index == model.selected;
                let is_hovered = model.hovered == Some(item.index) && !is_selected;

                if item.is_calculator {
                    self.draw_calculator_card(
                        row,
                        theme,
                        pad,
                        top,
                        split_x - right_margin,
                        item.height,
                        is_selected,
                    );
                } else {
                    self.draw_standard_row(
                        row,
                        theme,
                        pad,
                        top,
                        split_x - right_margin,
                        item.height,
                        is_selected,
                        is_hovered,
                        model.detail.is_some(),
                    );
                }
            }

            if show_scrollbar {
                self.draw_scrollbar(&layout, scroll, split_x, theme, model.scrollbar_hovered);
            }
        }

        if scrolled_viewport {
            let fade_right = (split_x - 10.0).max(0.0);
            if model.scroll_offset > 1.0 {
                self.draw_vertical_fade(
                    0.0,
                    layout.list_top,
                    fade_right,
                    layout.list_top + 18.0,
                    theme.background.with_alpha(0.84),
                    theme.background.with_alpha(0.0),
                );
            }
            if model.scroll_offset < layout.max_scroll() - 1.0 {
                self.draw_vertical_fade(
                    0.0,
                    (layout.list_bottom - 18.0).max(layout.list_top),
                    fade_right,
                    layout.list_bottom,
                    theme.background_secondary.with_alpha(0.0),
                    theme.background_secondary.with_alpha(0.84),
                );
            }
        }

        unsafe {
            self.target.PopAxisAlignedClip();
        }

        if let Some(detail) = model.detail.as_ref() {
            if model.grid.is_none() {
                let pane_top = metrics.field_height + hl;
                let pane_bottom = height - metrics.footer_height;
                self.fill_rect(split_x, pane_top, split_x + hl, pane_bottom, theme.border);
                self.draw_detail_pane(
                    detail,
                    theme,
                    detail_state,
                    split_x + hl,
                    pane_top,
                    width,
                    pane_bottom,
                );
            } else {
                detail_state.reset();
            }
        } else {
            detail_state.reset();
        }

        let footer_top = height - metrics.footer_height;
        self.fill_rect(0.0, footer_top, width, height, theme.footer_surface());
        self.fill_rect(
            1.0,
            footer_top,
            (width - 1.0).max(1.0),
            footer_top + hl,
            theme.border,
        );
        self.draw_footer(model, theme, footer_top, width, metrics.footer_height);

        if let Some(menu) = model.action_menu.as_ref() {
            self.draw_action_menu(menu, theme, width, height);
        }

        end_draw_ok(&self.target)
    }

    fn draw_window_surface(&mut self, theme: &Theme, width: f32, height: f32) {
        let header_h = theme.metrics.field_height.min(height);
        if theme.background != theme.background_secondary && height > header_h {
            let key: SurfaceGradientKey = (
                color_key_bits(theme.background),
                color_key_bits(theme.background_secondary),
                header_h.to_bits(),
                height.to_bits(),
            );
            let cache_hit = self
                .surface_gradient
                .as_ref()
                .is_some_and(|(cached_key, _)| *cached_key == key);
            if !cache_hit {
                let stops = [
                    D2D1_GRADIENT_STOP {
                        position: 0.0,
                        color: to_d2d(theme.background),
                    },
                    D2D1_GRADIENT_STOP {
                        position: 1.0,
                        color: to_d2d(theme.background_secondary),
                    },
                ];
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 {
                        X: 0.0,
                        Y: header_h,
                    },
                    endPoint: Vector2 { X: 0.0, Y: height },
                };
                let built = unsafe {
                    self.target
                        .CreateGradientStopCollection(
                            &stops,
                            D2D1_GAMMA_2_2,
                            D2D1_EXTEND_MODE_CLAMP,
                        )
                        .ok()
                        .and_then(|collection| {
                            self.target
                                .CreateLinearGradientBrush(&props, None, &collection)
                                .ok()
                        })
                };
                self.surface_gradient = built.map(|grad| (key, grad));
            }
            if let Some((_, grad)) = self.surface_gradient.as_ref() {
                unsafe {
                    self.target
                        .FillRectangle(&d2d_rect(0.0, header_h, width, height), grad);
                }
            }
        }
        let hl = self.hairline();
        let top_rim = match theme.appearance {
            Appearance::Dark => theme.fg_alpha(0.08),
            Appearance::Light => Color::rgba(0xff, 0xff, 0xff, 0xb0),
        };
        self.fill_rect(0.0, 0.0, width, hl, top_rim);
    }

    pub(super) fn draw_vertical_fade(
        &self,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        top_color: Color,
        bottom_color: Color,
    ) {
        draw_vertical_fade_d2d(
            &self.target,
            DipRect::new(left, top, right, bottom),
            top_color,
            bottom_color,
        );
    }

    fn draw_header_loader_beam(&self, theme: &Theme, width: f32, divider_y: f32) {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| (d.as_millis() % 1500) as f32)
            .unwrap_or(0.0);
        let t = (ms / 1500.0) * std::f32::consts::TAU;
        let center_frac = 0.5 + 0.35 * t.sin();
        let beam_w = width * 0.42;
        let start_x = width * center_frac - beam_w * 0.5;
        let end_x = start_x + beam_w;
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: to_d2d(theme.loader.with_alpha(0.0)),
            },
            D2D1_GRADIENT_STOP {
                position: 0.5,
                color: to_d2d(theme.loader.with_alpha(0.90)),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: to_d2d(theme.loader.with_alpha(0.0)),
            },
        ];
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: Vector2 {
                X: start_x,
                Y: divider_y,
            },
            endPoint: Vector2 {
                X: end_x,
                Y: divider_y,
            },
        };
        unsafe {
            if let Ok(collection) = self.target.CreateGradientStopCollection(
                &stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) {
                if let Ok(grad) = self
                    .target
                    .CreateLinearGradientBrush(&props, None, &collection)
                {
                    self.target.FillRectangle(
                        &d2d_rect(1.0, divider_y, (width - 1.0).max(1.0), divider_y + 1.5),
                        &grad,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_radial_glow(
        &self,
        clip_rect: D2D_RECT_F,
        center_x: f32,
        center_y: f32,
        radius_x: f32,
        radius_y: f32,
        center_color: Color,
    ) {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: to_d2d(center_color),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: to_d2d(center_color.with_alpha(0.0)),
            },
        ];
        let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
            center: Vector2 {
                X: center_x,
                Y: center_y,
            },
            gradientOriginOffset: Vector2 { X: 0.0, Y: 0.0 },
            radiusX: radius_x,
            radiusY: radius_y,
        };
        unsafe {
            if let Ok(collection) = self.target.CreateGradientStopCollection(
                &stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) {
                if let Ok(brush) = self
                    .target
                    .CreateRadialGradientBrush(&props, None, &collection)
                {
                    let _: &ID2D1RadialGradientBrush = &brush;
                    self.target.FillRectangle(&clip_rect, &brush);
                }
            }
        }
    }

    fn draw_search_glyph(&mut self, theme: &Theme, left: f32, middle: f32) {
        let (cx, cy) = (left + 9.2, middle);
        let (ring_col, arrow_col) = match theme.appearance {
            Appearance::Dark => (
                Color::rgba(0xff, 0xff, 0xff, 0x6c),
                Color::rgba(0xff, 0xff, 0xff, 0x98),
            ),
            Appearance::Light => (
                Color::rgba(0x00, 0x00, 0x00, 0x62),
                Color::rgba(0x00, 0x00, 0x00, 0x8a),
            ),
        };
        let stroke = self.round_stroke.clone();
        let ring_geo = self.logo_ring.clone();
        let arrow_geo = self.logo_arrow.clone();

        unsafe {
            self.target.SetTransform(&Matrix3x2::translation(cx, cy));
            if let (Some(geo), Some(brush)) = (ring_geo.as_ref(), self.brush(ring_col)) {
                self.target.DrawGeometry(geo, &brush, 1.8, stroke.as_ref());
            }
            if let (Some(geo), Some(brush)) = (arrow_geo.as_ref(), self.brush(arrow_col)) {
                self.target.DrawGeometry(geo, &brush, 1.8, stroke.as_ref());
            }
            self.target.SetTransform(&Matrix3x2::identity());
        }
    }

    pub(super) fn draw_vector_icon(
        &mut self,
        kind: IconKind,
        left: f32,
        top: f32,
        size: f32,
        color: Color,
    ) {
        let (cx, cy, sw) = (left + size * 0.5, top + size * 0.5, 1.45_f32);
        match kind {
            IconKind::Text => {
                self.draw_line_seg(cx - 5.0, cy - 3.6, cx + 5.0, cy - 3.6, sw, color);
                self.draw_line_seg(cx - 5.0, cy, cx + 5.0, cy, sw, color);
                self.draw_line_seg(cx - 5.0, cy + 3.6, cx + 1.5, cy + 3.6, sw, color);
            }
            IconKind::Link => {
                let Some(brush) = self.brush(color) else {
                    return;
                };
                let stroke = self.round_stroke.clone();
                let s = std::f32::consts::FRAC_1_SQRT_2;
                let transform = Matrix3x2 {
                    M11: s,
                    M12: -s,
                    M21: s,
                    M22: s,
                    M31: cx,
                    M32: cy,
                };
                unsafe {
                    self.target.SetTransform(&transform);
                    self.target.DrawRoundedRectangle(
                        &d2d_rounded(-5.6, -2.3, 1.0, 2.3, 2.3),
                        &brush,
                        sw,
                        stroke.as_ref(),
                    );
                    self.target.DrawRoundedRectangle(
                        &d2d_rounded(-1.0, -2.3, 5.6, 2.3, 2.3),
                        &brush,
                        sw,
                        stroke.as_ref(),
                    );
                    self.target.SetTransform(&Matrix3x2::identity());
                }
            }
            IconKind::Email => {
                self.stroke_round_styled(cx - 5.6, cy - 4.0, cx + 5.6, cy + 4.0, 1.5, sw, color);
                self.draw_line_seg(cx - 4.8, cy - 3.0, cx, cy + 0.6, sw, color);
                self.draw_line_seg(cx, cy + 0.6, cx + 4.8, cy - 3.0, sw, color);
            }
            IconKind::Image => {
                self.stroke_round_styled(cx - 5.5, cy - 4.8, cx + 5.5, cy + 4.8, 1.6, sw, color);
                self.fill_ellipse(cx - 2.3, cy - 1.8, 1.15, 1.15, color);
                self.draw_line_seg(cx - 4.2, cy + 3.4, cx - 0.6, cy - 0.2, sw, color);
                self.draw_line_seg(cx - 0.6, cy - 0.2, cx + 1.5, cy + 1.8, sw, color);
                self.draw_line_seg(cx + 1.5, cy + 1.8, cx + 4.2, cy - 0.8, sw, color);
            }
            IconKind::File => {
                self.stroke_round_styled(cx - 4.5, cy - 5.5, cx + 4.5, cy + 5.5, 1.3, sw, color);
                self.draw_line_seg(cx - 2.2, cy - 1.2, cx + 2.2, cy - 1.2, 1.2, color);
                self.draw_line_seg(cx - 2.2, cy + 2.0, cx + 1.2, cy + 2.0, 1.2, color);
            }
            IconKind::Code => {
                self.draw_line_seg(cx - 2.0, cy - 3.6, cx - 5.2, cy, sw, color);
                self.draw_line_seg(cx - 5.2, cy, cx - 2.0, cy + 3.6, sw, color);
                self.draw_line_seg(cx + 2.0, cy - 3.6, cx + 5.2, cy, sw, color);
                self.draw_line_seg(cx + 5.2, cy, cx + 2.0, cy + 3.6, sw, color);
            }
        }
    }

    fn layout_cached(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        width: f32,
        height: f32,
        style_tag: u8,
        typography: Option<&IDWriteTypography>,
    ) -> Option<IDWriteTextLayout> {
        if text.is_empty() || width <= 0.0 {
            return None;
        }
        let cacheable = text.len() <= MAX_CACHED_TEXT_BYTES;
        let format_ptr = format.as_raw() as usize;
        let max_w_bits = width.to_bits();
        let max_h_bits = height.to_bits();
        if cacheable {
            let lookup = BorrowedLayoutKey {
                format_ptr,
                style_tag,
                max_w_bits,
                max_h_bits,
                text,
            };
            if let Some(hit) = self
                .text_layouts
                .borrow()
                .get(&lookup as &dyn LayoutCacheKeyRef)
            {
                return Some(hit.clone());
            }
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        let layout = unsafe {
            self.dwrite
                .CreateTextLayout(&wide, format, width, height)
                .ok()?
        };
        if let Some(typo) = typography {
            let range = DWRITE_TEXT_RANGE {
                startPosition: 0,
                length: wide.len() as u32,
            };
            unsafe {
                let _ = layout.SetTypography(typo, range);
            }
        }
        if cacheable {
            let mut cache = self.text_layouts.borrow_mut();
            if cache.len() >= MAX_TEXT_LAYOUT_CACHE {
                cache.clear();
            }
            cache.insert(
                TextLayoutCacheKey {
                    format_ptr,
                    style_tag,
                    max_w_bits,
                    max_h_bits,
                    text: text.to_string(),
                },
                layout.clone(),
            );
        }
        Some(layout)
    }

    pub(super) fn layout(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        width: f32,
        height: f32,
    ) -> Option<IDWriteTextLayout> {
        self.layout_cached(text, format, width, height, LAYOUT_STYLE_PLAIN, None)
    }

    pub(super) fn layout_tabular(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        width: f32,
        height: f32,
    ) -> Option<IDWriteTextLayout> {
        self.layout_cached(
            text,
            format,
            width,
            height,
            LAYOUT_STYLE_TABULAR,
            self.tnum_typography.as_ref(),
        )
    }

    pub(super) fn layout_keycap(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        width: f32,
        height: f32,
    ) -> Option<IDWriteTextLayout> {
        self.layout_cached(
            text,
            format,
            width,
            height,
            LAYOUT_STYLE_KEYCAP,
            self.keycap_typography.as_ref(),
        )
    }
}

fn build_typography(
    dwrite: &IDWriteFactory,
    tags: &[windows::Win32::Graphics::DirectWrite::DWRITE_FONT_FEATURE_TAG],
) -> Option<IDWriteTypography> {
    unsafe {
        let typo = dwrite.CreateTypography().ok()?;
        for &name_tag in tags {
            let _ = typo.AddFontFeature(DWRITE_FONT_FEATURE {
                nameTag: name_tag,
                parameter: 1,
            });
        }
        Some(typo)
    }
}

/// Validates an [`IconBitmap`]'s dimensions and premultiplied RGBA buffer length
/// before passing its raw pointer to Direct2D `CreateBitmap`, returning `(D2D_SIZE_U, pitch)`.
pub(crate) fn validate_icon_bitmap(image: &IconBitmap) -> Option<(D2D_SIZE_U, u32)> {
    if image.width == 0 || image.height == 0 {
        return None;
    }
    let pitch = image.width.checked_mul(4)?;
    let needed = (image.height as usize).checked_mul(pitch as usize)?;
    if image.premultiplied_rgba.len() < needed {
        return None;
    }
    Some((
        D2D_SIZE_U {
            width: image.width,
            height: image.height,
        },
        pitch,
    ))
}

#[cfg(test)]
mod icon_validation_tests {
    use super::*;

    #[test]
    fn validate_icon_bitmap_rejects_zero_dims_overflow_and_truncated_buffers() {
        let valid = IconBitmap {
            width: 16,
            height: 16,
            premultiplied_rgba: vec![0u8; 16 * 16 * 4],
        };
        let (size, pitch) = validate_icon_bitmap(&valid).expect("valid 16x16 icon");
        assert_eq!(size.width, 16);
        assert_eq!(size.height, 16);
        assert_eq!(pitch, 64);

        let zero_w = IconBitmap {
            width: 0,
            height: 16,
            premultiplied_rgba: vec![0u8; 64],
        };
        assert!(validate_icon_bitmap(&zero_w).is_none());

        let zero_h = IconBitmap {
            width: 16,
            height: 0,
            premultiplied_rgba: vec![0u8; 64],
        };
        assert!(validate_icon_bitmap(&zero_h).is_none());

        let truncated = IconBitmap {
            width: 16,
            height: 16,
            premultiplied_rgba: vec![0u8; 16 * 16 * 4 - 1],
        };
        assert!(validate_icon_bitmap(&truncated).is_none());

        let pitch_overflow = IconBitmap {
            width: (u32::MAX / 4) + 1,
            height: 1,
            premultiplied_rgba: vec![0u8; 64],
        };
        assert!(validate_icon_bitmap(&pitch_overflow).is_none());
    }

    use proptest::prelude::*;

    fn arb_icon_dim() -> impl Strategy<Value = u32> {
        prop_oneof![
            2 => Just(0u32),
            6 => 1u32..=64u32,
            1 => Just(u32::MAX / 4),
            1 => Just((u32::MAX / 4) + 1),
            1 => Just(u32::MAX),
            2 => any::<u32>(),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            failure_persistence: None,
            cases: 512,
            ..ProptestConfig::default()
        })]

        #[test]
        fn validate_icon_bitmap_checks_dimensions_overflow_and_buffer_len(
            width in arb_icon_dim(),
            height in arb_icon_dim(),
            buf_len in 0usize..=1024usize,
        ) {
            let image = IconBitmap {
                width,
                height,
                premultiplied_rgba: vec![0u8; buf_len],
            };
            let result = validate_icon_bitmap(&image);
            let expected_pitch = width.checked_mul(4);
            let expected_needed =
                expected_pitch.and_then(|p| (height as usize).checked_mul(p as usize));
            let should_accept = width > 0
                && height > 0
                && expected_needed.is_some_and(|needed| needed <= buf_len);

            if should_accept {
                let (size, pitch) = result.expect("valid icon dimensions and buffer length");
                prop_assert_eq!(size.width, width);
                prop_assert_eq!(size.height, height);
                prop_assert_eq!(pitch, expected_pitch.unwrap());
            } else {
                prop_assert!(result.is_none());
            }
        }
    }
}
