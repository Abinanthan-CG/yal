//! The palette's colours, surface hierarchy, contrast solver, and measurements.
//!
//! All measurements are in device-independent pixels (DIPs). Direct2D sets the
//! render target DPI to match the window's monitor so coordinates stay 1:1 DIPs
//! while rasterizing crisply at native hardware resolution.

/// A colour, with alpha, in the 0..1 range.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub red: f32,
    pub green: f32,
    pub blue: f32,
    pub alpha: f32,
}

impl Color {
    /// An opaque colour from three bytes.
    pub const fn rgb(red: u8, green: u8, blue: u8) -> Self {
        Self {
            red: red as f32 / 255.0,
            green: green as f32 / 255.0,
            blue: blue as f32 / 255.0,
            alpha: 1.0,
        }
    }

    /// A colour from three bytes and an alpha byte.
    pub const fn rgba(red: u8, green: u8, blue: u8, alpha: u8) -> Self {
        Self {
            red: red as f32 / 255.0,
            green: green as f32 / 255.0,
            blue: blue as f32 / 255.0,
            alpha: alpha as f32 / 255.0,
        }
    }

    /// Same RGB with a custom opacity (`0.0..=1.0`).
    pub const fn with_alpha(self, alpha: f32) -> Self {
        Self {
            red: self.red,
            green: self.green,
            blue: self.blue,
            alpha,
        }
    }

    /// Clamp a single channel to `0.0..=1.0`, mapping `NaN` to `0.0`.
    #[inline]
    fn sanitize_unit(v: f32) -> f32 {
        if v.is_nan() {
            0.0
        } else {
            v.clamp(0.0, 1.0)
        }
    }

    /// Return a copy of `self` with every channel finite and clamped to `0.0..=1.0`.
    #[inline]
    fn sanitized(self) -> Color {
        Color {
            red: Self::sanitize_unit(self.red),
            green: Self::sanitize_unit(self.green),
            blue: Self::sanitize_unit(self.blue),
            alpha: Self::sanitize_unit(self.alpha),
        }
    }

    /// Porter-Duff source-over composite of `self` onto `background`.
    pub fn blend_over(self, background: Color) -> Color {
        let fg = self.sanitized();
        let bg = background.sanitized();
        let a_fg = fg.alpha;
        let a_bg = bg.alpha;
        let out_a = a_fg + a_bg * (1.0 - a_fg);
        if out_a <= 1e-6 {
            return Color {
                red: 0.0,
                green: 0.0,
                blue: 0.0,
                alpha: 0.0,
            };
        }
        let inv = 1.0 - a_fg;
        Color {
            red: Self::sanitize_unit((fg.red * a_fg + bg.red * a_bg * inv) / out_a),
            green: Self::sanitize_unit((fg.green * a_fg + bg.green * a_bg * inv) / out_a),
            blue: Self::sanitize_unit((fg.blue * a_fg + bg.blue * a_bg * inv) / out_a),
            alpha: Self::sanitize_unit(out_a),
        }
    }

    /// WCAG 2.1 relative luminance (`0.0` black .. `1.0` white).
    pub fn relative_luminance(self) -> f32 {
        fn linearize(c: f32) -> f32 {
            let v = Color::sanitize_unit(c);
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linearize(self.red)
            + 0.7152 * linearize(self.green)
            + 0.0722 * linearize(self.blue)
    }

    /// WCAG 2.1 contrast ratio (`1.0..=21.0`) of `self` composited over opaque `background`.
    pub fn contrast_ratio(self, background: Color) -> f32 {
        let fg = self.blend_over(background);
        let l1 = fg.relative_luminance();
        let l2 = background.relative_luminance();
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// Adjusts HSL lightness toward dark or light so `self` achieves at least `min_ratio`
    /// WCAG contrast against every background in `backgrounds`, picking the smallest shift
    /// that meets the target while preserving hue.
    pub fn contrast_adjust(self, backgrounds: &[Color], min_ratio: f32) -> Color {
        let base = self.sanitized();
        if backgrounds.is_empty() {
            return base;
        }
        let target = if min_ratio.is_nan() {
            1.0
        } else {
            min_ratio.clamp(1.0, 21.0)
        };
        let min_cr = |c: Color| -> f32 {
            backgrounds
                .iter()
                .map(|&bg| c.contrast_ratio(bg))
                .fold(
                    f32::INFINITY,
                    |acc, cr| {
                        if cr.is_nan() {
                            acc
                        } else {
                            acc.min(cr)
                        }
                    },
                )
        };
        let initial_cr = min_cr(base);
        if initial_cr >= target {
            return base;
        }

        let (h, s, l) = rgb_to_hsl(base.red, base.green, base.blue);
        let mut best_any = (base, initial_cr);
        let mut best_passing: Option<(Color, f32)> = None;

        for end_l in [0.0_f32, 1.0_f32] {
            let dir = if end_l > l { 1.0_f32 } else { -1.0_f32 };
            let steps = ((end_l - l).abs() * 10.0).ceil().max(1.0) as usize;
            let mut prev_l = l;
            for step in 1..=steps {
                let cand_l = (l + dir * (step as f32) * 0.1).clamp(0.0, 1.0);
                let cand = hsl_to_color(h, s, cand_l, base.alpha);
                let cr = min_cr(cand);
                if cr > best_any.1 {
                    best_any = (cand, cr);
                }
                if cr >= target {
                    // 6-iteration binary search inside [prev_l, cand_l] for minimal lightness shift.
                    let mut lo = prev_l;
                    let mut hi = cand_l;
                    let mut winner = cand;
                    for _ in 0..6 {
                        let mid = (lo + hi) * 0.5;
                        let mid_col = hsl_to_color(h, s, mid, base.alpha);
                        if min_cr(mid_col) >= target {
                            hi = mid;
                            winner = mid_col;
                        } else {
                            lo = mid;
                        }
                    }
                    let dist = (hi - l).abs();
                    if best_passing.is_none_or(|(_, d)| dist < d) {
                        best_passing = Some((winner, dist));
                    }
                    break;
                }
                prev_l = cand_l;
            }
        }

        best_passing.map(|(c, _)| c).unwrap_or(best_any.0)
    }
}

fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d <= 1e-6 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let mut h = if (max - r).abs() <= 1e-6 {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if (max - g).abs() <= 1e-6 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h /= 6.0;
    (h.clamp(0.0, 1.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

fn hsl_to_color(h: f32, s: f32, l: f32, alpha: f32) -> Color {
    if s <= 1e-6 {
        return Color {
            red: l,
            green: l,
            blue: l,
            alpha,
        };
    }
    fn hue_to_rgb(p: f32, q: f32, mut t: f32) -> f32 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            return p + (q - p) * 6.0 * t;
        }
        if t < 0.5 {
            return q;
        }
        if t < 2.0 / 3.0 {
            return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
        }
        p
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    Color {
        red: hue_to_rgb(p, q, h + 1.0 / 3.0).clamp(0.0, 1.0),
        green: hue_to_rgb(p, q, h).clamp(0.0, 1.0),
        blue: hue_to_rgb(p, q, h - 1.0 / 3.0).clamp(0.0, 1.0),
        alpha,
    }
}

/// Which of the two appearances the palette is wearing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Appearance {
    Light,
    Dark,
}

/// Built-in curated mood palettes (each automatically contrast-calibrated).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ThemePreset {
    /// Follow Windows system Dark / Light preference with neutral Obsidian / Porcelain.
    #[default]
    Auto,
    /// Pure neutral smoked charcoal (default Dark).
    Obsidian,
    /// Pure neutral frosted porcelain (default Light).
    Porcelain,
    /// Deep arctic slate-to-teal dark gradient.
    Nordic,
    /// Warm volcanic umber-to-deep-teal dark gradient.
    Ember,
    /// Deep cosmos indigo dark gradient.
    Midnight,
    /// Soft rose-to-lavender light gradient.
    RoseMist,
    /// Crisp ice-sky light gradient.
    Glacier,
    /// Warm apricot-peach light gradient.
    AmberDusk,
}

impl ThemePreset {
    /// Canonical `settings.json` key storing the active mood preset.
    pub const SETTING_KEY: &'static str = "palette.themePreset";

    /// All selectable theme presets in cycle order.
    pub const ALL: [Self; 9] = [
        Self::Auto,
        Self::Obsidian,
        Self::Porcelain,
        Self::Nordic,
        Self::Ember,
        Self::Midnight,
        Self::RoseMist,
        Self::Glacier,
        Self::AmberDusk,
    ];

    /// Whether this preset renders a dark appearance (falling back to `system_dark` for `Auto`).
    pub fn is_dark(self, system_dark: bool) -> bool {
        match self {
            Self::Auto => system_dark,
            Self::Obsidian | Self::Nordic | Self::Ember | Self::Midnight => true,
            Self::Porcelain | Self::RoseMist | Self::Glacier | Self::AmberDusk => false,
        }
    }

    /// Stable storage slug for `settings.json`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Obsidian => "obsidian",
            Self::Porcelain => "porcelain",
            Self::Nordic => "nordic",
            Self::Ember => "ember",
            Self::Midnight => "midnight",
            Self::RoseMist => "rose-mist",
            Self::Glacier => "glacier",
            Self::AmberDusk => "amber-dusk",
        }
    }

    /// Human-readable display label shown in Settings.
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (System)",
            Self::Obsidian => "Obsidian (Dark)",
            Self::Porcelain => "Porcelain (Light)",
            Self::Nordic => "Nordic (Dark)",
            Self::Ember => "Ember (Dark)",
            Self::Midnight => "Midnight (Dark)",
            Self::RoseMist => "Rose Mist (Light)",
            Self::Glacier => "Glacier (Light)",
            Self::AmberDusk => "Amber Dusk (Light)",
        }
    }

    /// Parse a stored preset id or label (falling back to `Auto`).
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "obsidian" | "obsidian (dark)" | "dark" => Self::Obsidian,
            "porcelain" | "porcelain (light)" | "light" => Self::Porcelain,
            "nordic" | "nordic (dark)" | "sky" => Self::Nordic,
            "ember" | "ember (dark)" | "sunset" => Self::Ember,
            "midnight" | "midnight (dark)" => Self::Midnight,
            "rose-mist" | "rose mist" | "rose mist (light)" | "dawn" => Self::RoseMist,
            "glacier" | "glacier (light)" | "overcast" => Self::Glacier,
            "amber-dusk" | "amber dusk" | "amber dusk (light)" | "noon" => Self::AmberDusk,
            _ => Self::Auto,
        }
    }

    /// Next preset in cycle order.
    pub fn next(self) -> Self {
        let pos = Self::ALL.iter().position(|&p| p == self).unwrap_or(0);
        Self::ALL[(pos + 1) % Self::ALL.len()]
    }
}

/// The measurements the palette draws with, in device-independent pixels.
#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    /// The width of the palette window.
    pub width: f32,
    /// The reference height of the palette window.
    pub height: f32,
    /// Horizontal outer inset for list rows and footer content.
    pub padding: f32,
    /// The height of the top search header bar (`66px` Windows launcher proportion).
    pub field_height: f32,
    /// Left inset from window edge to the search text (leaves room for search icon).
    pub field_inset: f32,
    /// The height of one standard result row.
    pub row_height: f32,
    /// The size of the icon / badge that leads a row.
    pub icon_size: f32,
    /// The font size of a row's primary title.
    pub name_size: f32,
    /// The font size of a row's secondary detail text.
    pub detail_size: f32,
    /// The font size of the footer line.
    pub footer_size: f32,
    /// The font size of the glyph inside a fallback badge.
    pub icon_text_size: f32,
    /// The corner radius of rounded pills and cards.
    pub radius: f32,
    /// Breathing space between the header divider and list, and between list and footer.
    pub list_gap: f32,
    /// The height of the bottom footer bar.
    pub footer_height: f32,
    /// Maximum visible rows before scrolling.
    pub max_rows: usize,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            width: 750.0,
            height: 475.0,
            padding: 8.0,
            field_height: 66.0,
            field_inset: 48.0,
            row_height: 38.0,
            icon_size: 22.0,
            name_size: 13.0,
            detail_size: 13.0,
            footer_size: 12.0,
            icon_text_size: 12.0,
            radius: 6.0,
            list_gap: 6.0,
            footer_height: 42.0,
            max_rows: 9,
        }
    }
}

/// Everything the palette draws with, for one appearance.
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub appearance: Appearance,
    /// Top surface colour of the palette's vertical 2-layer gradient.
    pub background: Color,
    /// Bottom surface colour of the palette's vertical 2-layer gradient.
    pub background_secondary: Color,
    /// The background of the search input control (matches top header surface seamlessly).
    pub field: Color,
    /// Primary text colour (`fg @ 100%`).
    pub text: Color,
    /// Muted secondary text colour (`fg @ 60%`).
    pub text_dim: Color,
    /// Text/symbol colour drawn on opaque icon badges.
    pub on_icon: Color,
    /// Fill of the currently selected row pill (`selection @ 10%`).
    pub selection: Color,
    /// Fill of the row under the pointer (`selection @ 5%`).
    pub hover: Color,
    /// Accent colour for selection indicator, active badges, and highlights.
    pub accent: Color,
    /// Busy/loader accent colour.
    pub loader: Color,
    /// Hairline divider and subtle border colour (`fg @ 10%`).
    pub border: Color,
    /// Seven-colour semantic palette (`red, orange, yellow, green, blue, purple, magenta`).
    pub palette: [Color; 7],
    pub metrics: Metrics,
}

/// How many colours a palette holds.
pub const PALETTE: usize = 7;

impl Theme {
    /// Neutral smoked-charcoal Dark appearance (`Obsidian`).
    pub fn dark() -> Self {
        Self {
            appearance: Appearance::Dark,
            background: Color::rgb(0x1b, 0x1b, 0x1c),
            background_secondary: Color::rgb(0x15, 0x15, 0x16),
            field: Color::rgb(0x1b, 0x1b, 0x1c),
            text: Color::rgb(0xff, 0xff, 0xff),
            text_dim: Color::rgba(0xff, 0xff, 0xff, 0x99),
            on_icon: Color::rgb(0xff, 0xff, 0xff),
            selection: Color::rgba(0xff, 0xff, 0xff, 0x1a),
            hover: Color::rgba(0xff, 0xff, 0xff, 0x0d),
            accent: Color::rgb(0x4f, 0xa3, 0xf8),
            loader: Color::rgb(0xff, 0xff, 0xff),
            border: Color::rgba(0xff, 0xff, 0xff, 0x1a),
            palette: [
                Color::rgb(0xff, 0x63, 0x63),
                Color::rgb(0xff, 0x92, 0x17),
                Color::rgb(0xff, 0xc5, 0x31),
                Color::rgb(0x59, 0xd4, 0x99),
                Color::rgb(0x56, 0xc2, 0xff),
                Color::rgb(0xa4, 0x85, 0xff),
                Color::rgb(0xcf, 0x2f, 0x98),
            ],
            metrics: Metrics::default(),
        }
    }

    /// Neutral frosted-porcelain Light appearance (`Porcelain`).
    pub fn light() -> Self {
        Self {
            appearance: Appearance::Light,
            background: Color::rgb(0xf7, 0xf7, 0xf8),
            background_secondary: Color::rgb(0xef, 0xef, 0xf1),
            field: Color::rgb(0xf7, 0xf7, 0xf8),
            text: Color::rgb(0x00, 0x00, 0x00),
            text_dim: Color::rgba(0x00, 0x00, 0x00, 0x99),
            on_icon: Color::rgb(0xff, 0xff, 0xff),
            selection: Color::rgba(0x00, 0x00, 0x00, 0x17),
            hover: Color::rgba(0x00, 0x00, 0x00, 0x0d),
            accent: Color::rgb(0x13, 0x8a, 0xf2),
            loader: Color::rgb(0x00, 0x00, 0x00),
            border: Color::rgba(0x00, 0x00, 0x00, 0x1a),
            palette: [
                Color::rgb(0xb1, 0x24, 0x24),
                Color::rgb(0xc7, 0x5d, 0x07),
                Color::rgb(0xc2, 0x7d, 0x00),
                Color::rgb(0x00, 0x6b, 0x4f),
                Color::rgb(0x13, 0x8a, 0xf2),
                Color::rgb(0x6a, 0x3d, 0xec),
                Color::rgb(0x9a, 0x1b, 0x6e),
            ],
            metrics: Metrics::default(),
        }
    }

    /// Build a contrast-calibrated `Theme` from a curated mood preset.
    pub fn from_preset(preset: ThemePreset, system_dark: bool) -> Self {
        match preset {
            ThemePreset::Auto => {
                if system_dark {
                    Self::dark()
                } else {
                    Self::light()
                }
            }
            ThemePreset::Obsidian => Self::dark(),
            ThemePreset::Porcelain => Self::light(),
            ThemePreset::Nordic => Self::from_mood(
                Appearance::Dark,
                Color::rgb(0x13, 0x1e, 0x2c),
                Color::rgb(0x16, 0x27, 0x2c),
                Color::rgb(0xe6, 0xf4, 0xf8),
                Color::rgb(0x5e, 0xa8, 0xff),
                Color::rgb(0x6e, 0x98, 0xff),
                Color::rgb(0x52, 0xf0, 0xff),
            ),
            ThemePreset::Ember => Self::from_mood(
                Appearance::Dark,
                Color::rgb(0x28, 0x19, 0x14),
                Color::rgb(0x13, 0x22, 0x26),
                Color::rgb(0xfb, 0xe8, 0xdf),
                Color::rgb(0xff, 0x96, 0x5c),
                Color::rgb(0xe0, 0x95, 0x76),
                Color::rgb(0x5c, 0xdf, 0xff),
            ),
            ThemePreset::Midnight => Self::from_mood(
                Appearance::Dark,
                Color::rgb(0x13, 0x10, 0x28),
                Color::rgb(0x1b, 0x13, 0x38),
                Color::rgb(0xf6, 0xf0, 0xff),
                Color::rgb(0xa7, 0x8b, 0xfa),
                Color::rgb(0xb4, 0xa2, 0xff),
                Color::rgb(0xe8, 0xbc, 0xff),
            ),
            ThemePreset::RoseMist => Self::from_mood(
                Appearance::Light,
                Color::rgb(0xfb, 0xf1, 0xf6),
                Color::rgb(0xeb, 0xe3, 0xfa),
                Color::rgb(0x18, 0x0a, 0x2e),
                Color::rgb(0x6d, 0x3b, 0xf0),
                Color::rgb(0x5e, 0x2e, 0xe8),
                Color::rgb(0x5e, 0x2e, 0xe8),
            ),
            ThemePreset::Glacier => Self::from_mood(
                Appearance::Light,
                Color::rgb(0xea, 0xf7, 0xfc),
                Color::rgb(0xdf, 0xeb, 0xfa),
                Color::rgb(0x08, 0x21, 0x47),
                Color::rgb(0x0d, 0x75, 0xe8),
                Color::rgb(0x0d, 0x75, 0xe8),
                Color::rgb(0x0d, 0x5a, 0xe8),
            ),
            ThemePreset::AmberDusk => Self::from_mood(
                Appearance::Light,
                Color::rgb(0xfc, 0xf0, 0xe0),
                Color::rgb(0xf7, 0xdd, 0xd1),
                Color::rgb(0x23, 0x0d, 0x2c),
                Color::rgb(0x82, 0x45, 0xe5),
                Color::rgb(0x7c, 0x43, 0xe5),
                Color::rgb(0x67, 0x2c, 0xe5),
            ),
        }
    }

    /// Synthesize a complete, contrast-checked `Theme` from a 2-stop surface gradient and key hues.
    pub fn from_mood(
        appearance: Appearance,
        bg_top: Color,
        bg_bottom: Color,
        fg: Color,
        accent: Color,
        selection_base: Color,
        loader: Color,
    ) -> Self {
        let base = match appearance {
            Appearance::Dark => Self::dark(),
            Appearance::Light => Self::light(),
        };
        let bgs = [bg_top, bg_bottom];
        let sel_alpha = match appearance {
            Appearance::Dark => 0.14,
            Appearance::Light => 0.11,
        };
        let hov_alpha = match appearance {
            Appearance::Dark => 0.07,
            Appearance::Light => 0.055,
        };
        let mut palette = base.palette;
        for slot in &mut palette {
            *slot = slot.contrast_adjust(&bgs, 3.2);
        }
        Self {
            appearance,
            background: bg_top,
            background_secondary: bg_bottom,
            field: bg_top,
            text: fg,
            text_dim: fg.with_alpha(0.62),
            on_icon: Color::rgb(0xff, 0xff, 0xff),
            selection: selection_base.with_alpha(sel_alpha),
            hover: selection_base.with_alpha(hov_alpha),
            accent: accent.contrast_adjust(&bgs, 3.2),
            loader,
            border: fg.with_alpha(0.11),
            palette,
            metrics: Metrics::default(),
        }
    }

    /// Foreground ink at a given opacity (`0.0..=1.0`), implementing the 8-step alpha ladder.
    pub const fn fg_alpha(&self, alpha: f32) -> Color {
        self.text.with_alpha(alpha)
    }

    /// Tertiary text colour (`fg @ 40%`) for placeholders, metadata labels, and subtle hints.
    pub const fn text_tertiary(&self) -> Color {
        self.text.with_alpha(0.40)
    }

    /// Subtle footer bar surface tint (`5%` white lift on Dark, `3%` darkening on Light)
    /// composited over `background_secondary`.
    pub fn footer_surface(&self) -> Color {
        let wash = match self.appearance {
            Appearance::Dark => Color::rgba(0xff, 0xff, 0xff, 0x0b),
            Appearance::Light => Color::rgba(0x00, 0x00, 0x00, 0x07),
        };
        wash.blend_over(self.background_secondary)
    }

    /// Elevated floating popover surface (Action Panel `Ctrl+K`, modal cards).
    pub fn popover_surface(&self) -> Color {
        let lift = match self.appearance {
            Appearance::Dark => Color::rgba(0xff, 0xff, 0xff, 0x14),
            Appearance::Light => Color::rgba(0xff, 0xff, 0xff, 0xd8),
        };
        lift.blend_over(self.background)
    }

    /// Native outer DWM border colour harmonized with the theme surface.
    pub fn window_border_rgb(&self) -> Color {
        let stroke = match self.appearance {
            Appearance::Dark => self.text.with_alpha(0.15),
            Appearance::Light => self.text.with_alpha(0.16),
        };
        stroke.blend_over(self.background)
    }

    /// Contrast-safe semantic destructive red (`palette[0]`) adjusted against the current surface.
    pub fn destructive_color(&self) -> Color {
        self.palette[0].contrast_adjust(&[self.background, self.popover_surface()], 4.2)
    }

    /// Contrast-safe semantic success green (`palette[3]`) adjusted against the current surface.
    pub fn success_color(&self) -> Color {
        self.palette[3].contrast_adjust(&[self.background, self.background_secondary], 3.5)
    }

    /// Pixel-snapped hairline width: `0.5 DIP` at ≥2× HiDPI (`192 DPI+`), `1.0 DIP` at standard DPI.
    pub fn hairline(dpi: f32) -> f32 {
        if dpi >= 192.0 {
            0.5
        } else {
            1.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_colour_holds_its_channels() {
        let color = Color::rgb(0x20, 0x40, 0x80);
        assert!((color.red - 0.12549).abs() < 0.001);
        assert!((color.green - 0.25098).abs() < 0.001);
        assert!((color.blue - 0.50196).abs() < 0.001);
        assert_eq!(color.alpha, 1.0);
    }

    #[test]
    fn an_alpha_colour_keeps_its_opacity() {
        let color = Color::rgba(0xff, 0xff, 0xff, 0x40);
        assert!((color.alpha - 0.25098).abs() < 0.001);
        assert_eq!(color.red, 1.0);
    }

    #[test]
    fn both_appearances_answer_every_colour() {
        for theme in [Theme::dark(), Theme::light()] {
            assert!(theme.background.alpha > 0.0);
            assert!(theme.field.alpha > 0.0);
            assert!(theme.text.alpha > 0.0);
            assert!(theme.text_dim.alpha > 0.0);
            assert!(theme.selection.alpha > 0.0);
            assert!(theme.accent.alpha > 0.0);
        }
    }

    #[test]
    fn the_appearances_do_not_look_alike() {
        assert_ne!(Theme::dark().background, Theme::light().background);
        assert_ne!(Theme::dark().text, Theme::light().text);
    }

    #[test]
    fn contrast_solver_lifts_low_contrast_colours_above_target() {
        let dark_bg = Color::rgb(0x1b, 0x1b, 0x1c);
        let low_red = Color::rgb(0x55, 0x12, 0x12);
        assert!(low_red.contrast_ratio(dark_bg) < 3.0);

        let fixed = low_red.contrast_adjust(&[dark_bg], 4.5);
        assert!(
            fixed.contrast_ratio(dark_bg) >= 4.45,
            "expected >=4.5 contrast, got {}",
            fixed.contrast_ratio(dark_bg)
        );
    }

    #[test]
    fn all_theme_presets_produce_legible_high_contrast_surfaces() {
        for preset in ThemePreset::ALL {
            for sys_dark in [true, false] {
                let theme = Theme::from_preset(preset, sys_dark);
                let cr = theme.text.contrast_ratio(theme.background);
                assert!(
                    cr >= 10.0,
                    "preset {:?} text contrast too low: {cr}",
                    preset
                );
                assert!(
                    theme
                        .destructive_color()
                        .contrast_ratio(theme.popover_surface())
                        >= 4.0
                );
            }
        }
        assert_eq!(ThemePreset::parse("nordic"), ThemePreset::Nordic);
        assert_eq!(ThemePreset::parse("rose-mist"), ThemePreset::RoseMist);
        assert_eq!(ThemePreset::parse("unknown"), ThemePreset::Auto);
    }

    #[test]
    fn hairline_scales_to_half_pixel_on_hidpi() {
        assert_eq!(Theme::hairline(96.0), 1.0);
        assert_eq!(Theme::hairline(144.0), 1.0);
        assert_eq!(Theme::hairline(192.0), 0.5);
    }

    use proptest::prelude::*;

    fn arb_channel() -> impl Strategy<Value = f32> {
        prop_oneof![
            6 => 0.0_f32..=1.0_f32,
            1 => -2.0_f32..=3.0_f32,
            1 => Just(0.0_f32),
            1 => Just(f32::NAN),
            1 => Just(f32::INFINITY),
            1 => Just(f32::NEG_INFINITY),
        ]
    }

    fn arb_color() -> impl Strategy<Value = Color> {
        (arb_channel(), arb_channel(), arb_channel(), arb_channel()).prop_map(
            |(red, green, blue, alpha)| Color {
                red,
                green,
                blue,
                alpha,
            },
        )
    }

    fn arb_opaque_unit_color() -> impl Strategy<Value = Color> {
        (0.0_f32..=1.0_f32, 0.0_f32..=1.0_f32, 0.0_f32..=1.0_f32).prop_map(|(red, green, blue)| {
            Color {
                red,
                green,
                blue,
                alpha: 1.0,
            }
        })
    }

    fn arb_ratio() -> impl Strategy<Value = f32> {
        prop_oneof![
            6 => 1.0_f32..=21.0_f32,
            2 => -5.0_f32..=30.0_f32,
            1 => Just(f32::NAN),
            1 => Just(f32::INFINITY),
            1 => Just(f32::NEG_INFINITY),
        ]
    }

    fn is_unit_color(c: Color) -> bool {
        c.red.is_finite()
            && (0.0..=1.0).contains(&c.red)
            && c.green.is_finite()
            && (0.0..=1.0).contains(&c.green)
            && c.blue.is_finite()
            && (0.0..=1.0).contains(&c.blue)
            && c.alpha.is_finite()
            && (0.0..=1.0).contains(&c.alpha)
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            failure_persistence: None,
            cases: 512,
            ..ProptestConfig::default()
        })]

        #[test]
        fn prop_contrast_adjust_always_returns_finite_unit_channels_and_preserves_or_lifts_contrast(
            fg in arb_color(),
            bgs in prop::collection::vec(arb_color(), 0..=4),
            min_ratio in arb_ratio(),
        ) {
            let out = fg.contrast_adjust(&bgs, min_ratio);
            prop_assert!(is_unit_color(out), "invalid output color: {:?}", out);

            let all_valid_opaque = is_unit_color(fg)
                && fg.alpha == 1.0
                && !bgs.is_empty()
                && bgs.iter().all(|&bg| is_unit_color(bg) && bg.alpha == 1.0)
                && min_ratio.is_finite()
                && (1.0..=21.0).contains(&min_ratio);
            if all_valid_opaque {
                let initial_min = bgs
                    .iter()
                    .map(|&bg| fg.contrast_ratio(bg))
                    .fold(f32::INFINITY, f32::min);
                let adjusted_min = bgs
                    .iter()
                    .map(|&bg| out.contrast_ratio(bg))
                    .fold(f32::INFINITY, f32::min);
                prop_assert!(adjusted_min.is_finite());
                if initial_min >= min_ratio {
                    prop_assert!((adjusted_min - initial_min).abs() < 1e-4);
                } else {
                    prop_assert!(
                        adjusted_min + 1e-3 >= initial_min,
                        "contrast dropped from {} to {} (target {})",
                        initial_min,
                        adjusted_min,
                        min_ratio
                    );
                }
            }
        }

        #[test]
        fn prop_contrast_adjust_opaque_colors_preserve_or_lift_contrast(
            fg in arb_opaque_unit_color(),
            bgs in prop::collection::vec(arb_opaque_unit_color(), 1..=4),
            min_ratio in 1.0_f32..=21.0_f32,
        ) {
            let out = fg.contrast_adjust(&bgs, min_ratio);
            prop_assert!(is_unit_color(out), "invalid output color: {:?}", out);
            prop_assert_eq!(out.alpha, 1.0);

            let initial_min = bgs
                .iter()
                .map(|&bg| fg.contrast_ratio(bg))
                .fold(f32::INFINITY, f32::min);
            let adjusted_min = bgs
                .iter()
                .map(|&bg| out.contrast_ratio(bg))
                .fold(f32::INFINITY, f32::min);
            prop_assert!(adjusted_min.is_finite());

            if initial_min >= min_ratio {
                prop_assert!(
                    (adjusted_min - initial_min).abs() < 1e-4,
                    "expected contrast unchanged ({initial_min} -> {adjusted_min}) when already >= {min_ratio}"
                );
            } else {
                prop_assert!(
                    adjusted_min + 1e-3 >= initial_min,
                    "contrast dropped from {} to {} (target {})",
                    initial_min,
                    adjusted_min,
                    min_ratio
                );
            }

            if bgs.len() == 1 && min_ratio <= 4.5 {
                prop_assert!(
                    adjusted_min >= min_ratio - 0.15,
                    "single-bg contrast {} below target {} - 0.15 (fg={:?}, bg={:?}, out={:?})",
                    adjusted_min,
                    min_ratio,
                    fg,
                    bgs[0],
                    out
                );
            }
        }

        #[test]
        fn prop_theme_from_preset_all_channels_finite_and_unit(
            preset_idx in 0usize..ThemePreset::ALL.len(),
            system_dark in any::<bool>(),
        ) {
            let theme = Theme::from_preset(ThemePreset::ALL[preset_idx], system_dark);
            for c in [
                theme.background,
                theme.background_secondary,
                theme.field,
                theme.text,
                theme.text_dim,
                theme.on_icon,
                theme.selection,
                theme.hover,
                theme.accent,
                theme.loader,
                theme.border,
                theme.footer_surface(),
                theme.popover_surface(),
                theme.window_border_rgb(),
                theme.destructive_color(),
                theme.success_color(),
            ] {
                prop_assert!(is_unit_color(c), "invalid theme color: {:?}", c);
            }
            for c in theme.palette {
                prop_assert!(is_unit_color(c), "invalid palette color: {:?}", c);
            }
        }
    }
}
