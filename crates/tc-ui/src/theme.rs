//! The palette's colours, surface hierarchy, contrast solver, and measurements.
//!
//! All measurements are in device-independent pixels (DIPs). Direct2D sets the
//! render target DPI to match the window's monitor so coordinates stay 1:1 DIPs
//! while rasterizing crisply at native hardware resolution.

/// 257-entry piecewise-linear sRGB-to-linear LUT (`0..=255` plus sentinel `1.0`).
/// Exact at every 8-bit sRGB value and within `< 6.5e-6` everywhere on `[0.0, 1.0]`.
#[allow(clippy::excessive_precision)]
#[rustfmt::skip]
const SRGB_TO_LINEAR_LUT: [f32; 257] = [
    0.000000000e+00_f32, 3.035269835e-04_f32, 6.070539671e-04_f32, 9.105809506e-04_f32,
    1.214107934e-03_f32, 1.517634918e-03_f32, 1.821161901e-03_f32, 2.124688885e-03_f32,
    2.428215868e-03_f32, 2.731742852e-03_f32, 3.035269835e-03_f32, 3.346535764e-03_f32,
    3.676507324e-03_f32, 4.024717018e-03_f32, 4.391442037e-03_f32, 4.776953481e-03_f32,
    5.181516702e-03_f32, 5.605391624e-03_f32, 6.048833023e-03_f32, 6.512090793e-03_f32,
    6.995410187e-03_f32, 7.499032043e-03_f32, 8.023192985e-03_f32, 8.568125618e-03_f32,
    9.134058702e-03_f32, 9.721217320e-03_f32, 1.032982303e-02_f32, 1.096009401e-02_f32,
    1.161224518e-02_f32, 1.228648836e-02_f32, 1.298303234e-02_f32, 1.370208305e-02_f32,
    1.444384360e-02_f32, 1.520851442e-02_f32, 1.599629337e-02_f32, 1.680737575e-02_f32,
    1.764195449e-02_f32, 1.850022013e-02_f32, 1.938236096e-02_f32, 2.028856306e-02_f32,
    2.121901038e-02_f32, 2.217388479e-02_f32, 2.315336618e-02_f32, 2.415763245e-02_f32,
    2.518685963e-02_f32, 2.624122189e-02_f32, 2.732089164e-02_f32, 2.842603950e-02_f32,
    2.955683444e-02_f32, 3.071344373e-02_f32, 3.189603307e-02_f32, 3.310476657e-02_f32,
    3.433980681e-02_f32, 3.560131488e-02_f32, 3.688945040e-02_f32, 3.820437160e-02_f32,
    3.954623528e-02_f32, 4.091519691e-02_f32, 4.231141062e-02_f32, 4.373502926e-02_f32,
    4.518620439e-02_f32, 4.666508634e-02_f32, 4.817182423e-02_f32, 4.970656598e-02_f32,
    5.126945837e-02_f32, 5.286064702e-02_f32, 5.448027644e-02_f32, 5.612849005e-02_f32,
    5.780543019e-02_f32, 5.951123816e-02_f32, 6.124605423e-02_f32, 6.301001765e-02_f32,
    6.480326669e-02_f32, 6.662593864e-02_f32, 6.847816984e-02_f32, 7.036009570e-02_f32,
    7.227185068e-02_f32, 7.421356838e-02_f32, 7.618538148e-02_f32, 7.818742181e-02_f32,
    8.021982031e-02_f32, 8.228270713e-02_f32, 8.437621154e-02_f32, 8.650046204e-02_f32,
    8.865558629e-02_f32, 9.084171118e-02_f32, 9.305896285e-02_f32, 9.530746663e-02_f32,
    9.758734714e-02_f32, 9.989872825e-02_f32, 1.022417331e-01_f32, 1.046164841e-01_f32,
    1.070231030e-01_f32, 1.094617108e-01_f32, 1.119324278e-01_f32, 1.144353738e-01_f32,
    1.169706678e-01_f32, 1.195384280e-01_f32, 1.221387722e-01_f32, 1.247718176e-01_f32,
    1.274376804e-01_f32, 1.301364767e-01_f32, 1.328683216e-01_f32, 1.356333297e-01_f32,
    1.384316150e-01_f32, 1.412632911e-01_f32, 1.441284709e-01_f32, 1.470272665e-01_f32,
    1.499597898e-01_f32, 1.529261520e-01_f32, 1.559264637e-01_f32, 1.589608351e-01_f32,
    1.620293756e-01_f32, 1.651321945e-01_f32, 1.682694002e-01_f32, 1.714411007e-01_f32,
    1.746474037e-01_f32, 1.778884160e-01_f32, 1.811642442e-01_f32, 1.844749945e-01_f32,
    1.878207723e-01_f32, 1.912016827e-01_f32, 1.946178304e-01_f32, 1.980693196e-01_f32,
    2.015562538e-01_f32, 2.050787364e-01_f32, 2.086368701e-01_f32, 2.122307574e-01_f32,
    2.158605001e-01_f32, 2.195261997e-01_f32, 2.232279573e-01_f32, 2.269658735e-01_f32,
    2.307400485e-01_f32, 2.345505822e-01_f32, 2.383975738e-01_f32, 2.422811225e-01_f32,
    2.462013267e-01_f32, 2.501582847e-01_f32, 2.541520943e-01_f32, 2.581828529e-01_f32,
    2.622506575e-01_f32, 2.663556048e-01_f32, 2.704977910e-01_f32, 2.746773121e-01_f32,
    2.788942635e-01_f32, 2.831487404e-01_f32, 2.874408377e-01_f32, 2.917706498e-01_f32,
    2.961382708e-01_f32, 3.005437944e-01_f32, 3.049873141e-01_f32, 3.094689228e-01_f32,
    3.139887134e-01_f32, 3.185467781e-01_f32, 3.231432091e-01_f32, 3.277780981e-01_f32,
    3.324515363e-01_f32, 3.371636150e-01_f32, 3.419144249e-01_f32, 3.467040564e-01_f32,
    3.515325995e-01_f32, 3.564001441e-01_f32, 3.613067798e-01_f32, 3.662525956e-01_f32,
    3.712376805e-01_f32, 3.762621230e-01_f32, 3.813260114e-01_f32, 3.864294338e-01_f32,
    3.915724777e-01_f32, 3.967552307e-01_f32, 4.019777798e-01_f32, 4.072402119e-01_f32,
    4.125426135e-01_f32, 4.178850708e-01_f32, 4.232676700e-01_f32, 4.286904966e-01_f32,
    4.341536362e-01_f32, 4.396571738e-01_f32, 4.452011945e-01_f32, 4.507857828e-01_f32,
    4.564110232e-01_f32, 4.620769997e-01_f32, 4.677837961e-01_f32, 4.735314961e-01_f32,
    4.793201831e-01_f32, 4.851499401e-01_f32, 4.910208498e-01_f32, 4.969329951e-01_f32,
    5.028864580e-01_f32, 5.088813209e-01_f32, 5.149176654e-01_f32, 5.209955732e-01_f32,
    5.271151257e-01_f32, 5.332764040e-01_f32, 5.394794890e-01_f32, 5.457244614e-01_f32,
    5.520114015e-01_f32, 5.583403896e-01_f32, 5.647115057e-01_f32, 5.711248295e-01_f32,
    5.775804404e-01_f32, 5.840784179e-01_f32, 5.906188409e-01_f32, 5.972017884e-01_f32,
    6.038273389e-01_f32, 6.104955708e-01_f32, 6.172065624e-01_f32, 6.239603917e-01_f32,
    6.307571363e-01_f32, 6.375968740e-01_f32, 6.444796820e-01_f32, 6.514056374e-01_f32,
    6.583748173e-01_f32, 6.653872983e-01_f32, 6.724431570e-01_f32, 6.795424696e-01_f32,
    6.866853124e-01_f32, 6.938717613e-01_f32, 7.011018919e-01_f32, 7.083757799e-01_f32,
    7.156935005e-01_f32, 7.230551289e-01_f32, 7.304607401e-01_f32, 7.379104088e-01_f32,
    7.454042095e-01_f32, 7.529422168e-01_f32, 7.605245047e-01_f32, 7.681511472e-01_f32,
    7.758222183e-01_f32, 7.835377915e-01_f32, 7.912979403e-01_f32, 7.991027380e-01_f32,
    8.069522577e-01_f32, 8.148465722e-01_f32, 8.227857544e-01_f32, 8.307698768e-01_f32,
    8.387990117e-01_f32, 8.468732315e-01_f32, 8.549926081e-01_f32, 8.631572135e-01_f32,
    8.713671192e-01_f32, 8.796223969e-01_f32, 8.879231179e-01_f32, 8.962693534e-01_f32,
    9.046611744e-01_f32, 9.130986518e-01_f32, 9.215818563e-01_f32, 9.301108584e-01_f32,
    9.386857285e-01_f32, 9.473065367e-01_f32, 9.559733532e-01_f32, 9.646862479e-01_f32,
    9.734452904e-01_f32, 9.822505503e-01_f32, 9.911020971e-01_f32, 1.000000000e+00_f32,
    1.0_f32,
];

#[inline]
fn srgb_to_linear_unit(v: f32) -> f32 {
    let scaled = v * 255.0;
    let idx = (scaled as usize).min(255);
    let frac = scaled - idx as f32;
    let lo = SRGB_TO_LINEAR_LUT[idx];
    let hi = SRGB_TO_LINEAR_LUT[idx + 1];
    lo + (hi - lo) * frac
}

#[inline]
fn luminance_sanitized(c: Color) -> f32 {
    0.2126 * srgb_to_linear_unit(c.red)
        + 0.7152 * srgb_to_linear_unit(c.green)
        + 0.0722 * srgb_to_linear_unit(c.blue)
}

#[inline]
fn contrast_from_luminances(l1: f32, l2: f32) -> f32 {
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

#[inline]
fn hue_factor(mut t: f32) -> f32 {
    if t < 0.0 {
        t += 1.0;
    }
    if t > 1.0 {
        t -= 1.0;
    }
    if t < 1.0 / 6.0 {
        6.0 * t
    } else if t < 0.5 {
        1.0
    } else if t < 2.0 / 3.0 {
        (2.0 / 3.0 - t) * 6.0
    } else {
        0.0
    }
}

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
    #[inline]
    pub fn relative_luminance(self) -> f32 {
        0.2126 * srgb_to_linear_unit(Self::sanitize_unit(self.red))
            + 0.7152 * srgb_to_linear_unit(Self::sanitize_unit(self.green))
            + 0.0722 * srgb_to_linear_unit(Self::sanitize_unit(self.blue))
    }

    /// WCAG 2.1 contrast ratio (`1.0..=21.0`) of `self` composited over opaque `background`.
    #[inline]
    pub fn contrast_ratio(self, background: Color) -> f32 {
        let fg = self.blend_over(background);
        let l1 = luminance_sanitized(fg);
        let l2 = background.relative_luminance();
        contrast_from_luminances(l1, l2)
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

        // Precompute sanitized backgrounds and their relative luminances once.
        let mut stack_bgs = [(Color::rgb(0, 0, 0), 0.0_f32); 4];
        let mut heap_bgs = Vec::new();
        let bg_entries: &[(Color, f32)] = if backgrounds.len() <= stack_bgs.len() {
            for (slot, &raw_bg) in stack_bgs.iter_mut().zip(backgrounds.iter()) {
                let bg = raw_bg.sanitized();
                *slot = (bg, luminance_sanitized(bg));
            }
            &stack_bgs[..backgrounds.len()]
        } else {
            heap_bgs.reserve(backgrounds.len());
            for &raw_bg in backgrounds {
                let bg = raw_bg.sanitized();
                heap_bgs.push((bg, luminance_sanitized(bg)));
            }
            &heap_bgs
        };

        let opaque = base.alpha >= 1.0;
        let min_cr_opaque = |lum: f32| -> f32 {
            let mut acc = f32::INFINITY;
            for &(_, bg_lum) in bg_entries {
                let cr = contrast_from_luminances(lum, bg_lum);
                if cr < acc {
                    acc = cr;
                }
            }
            acc
        };
        let min_cr_general = |c: Color| -> f32 {
            if opaque {
                return min_cr_opaque(luminance_sanitized(c));
            }
            let mut acc = f32::INFINITY;
            for &(bg, bg_lum) in bg_entries {
                let a_fg = c.alpha;
                let a_bg = bg.alpha;
                let out_a = a_fg + a_bg * (1.0 - a_fg);
                let fg_lum = if out_a <= 1e-6 {
                    0.0
                } else {
                    let inv = 1.0 - a_fg;
                    let inv_out = 1.0 / out_a;
                    luminance_sanitized(Color {
                        red: ((c.red * a_fg + bg.red * a_bg * inv) * inv_out).clamp(0.0, 1.0),
                        green: ((c.green * a_fg + bg.green * a_bg * inv) * inv_out).clamp(0.0, 1.0),
                        blue: ((c.blue * a_fg + bg.blue * a_bg * inv) * inv_out).clamp(0.0, 1.0),
                        alpha: 1.0,
                    })
                };
                let cr = contrast_from_luminances(fg_lum, bg_lum);
                if cr < acc {
                    acc = cr;
                }
            }
            acc
        };

        let base_lum = luminance_sanitized(base);
        let initial_cr = if opaque {
            min_cr_opaque(base_lum)
        } else {
            min_cr_general(base)
        };
        if initial_cr >= target {
            return base;
        }

        let (h, s, l) = rgb_to_hsl(base.red, base.green, base.blue);
        let s_eff = if s <= 1e-6 { 0.0 } else { s };
        let kr = hue_factor(h + 1.0 / 3.0);
        let kg = hue_factor(h);
        let kb = hue_factor(h - 1.0 / 3.0);
        let color_at_l = |cand_l: f32| -> Color {
            let q = if cand_l < 0.5 {
                cand_l * (1.0 + s_eff)
            } else {
                cand_l + s_eff - cand_l * s_eff
            };
            let p = 2.0 * cand_l - q;
            let span = q - p;
            Color {
                red: (p + span * kr).clamp(0.0, 1.0),
                green: (p + span * kg).clamp(0.0, 1.0),
                blue: (p + span * kb).clamp(0.0, 1.0),
                alpha: base.alpha,
            }
        };

        let mut best_any = (base, initial_cr);
        let mut best_passing: Option<(Color, f32)> = None;

        // Order directions so the higher-contrast endpoint is searched first.
        let dirs = if opaque {
            let cr_black = min_cr_opaque(0.0);
            let cr_white = min_cr_opaque(1.0);
            if cr_white >= cr_black {
                [1.0_f32, 0.0_f32]
            } else {
                [0.0_f32, 1.0_f32]
            }
        } else {
            [0.0_f32, 1.0_f32]
        };

        for end_l in dirs {
            if opaque {
                // `0.0` maps to black luminance `0.0` and `1.0` maps to white luminance `1.0`.
                let end_lum = end_l;
                // Quasiconvexity of contrast ratio: if even the theoretical upper bound
                // across `[min(base_lum, end_lum), max(base_lum, end_lum)]` cannot reach
                // `target` and we already have a passing solution, skip this direction.
                if best_passing.is_some() {
                    let mut upper = f32::INFINITY;
                    for &(_, bg_lum) in bg_entries {
                        let best_bg_cr = contrast_from_luminances(base_lum, bg_lum)
                            .max(contrast_from_luminances(end_lum, bg_lum));
                        if best_bg_cr < upper {
                            upper = best_bg_cr;
                        }
                    }
                    if upper < target {
                        continue;
                    }
                }
                // Monotonic fast path: when all backgrounds lie strictly on the opposite
                // side of `base_lum`, `min_cr` is monotonic along `[l, end_l]`.
                let monotonic = if end_l > 0.5 {
                    bg_entries.iter().all(|&(_, bg_lum)| bg_lum <= base_lum)
                } else {
                    bg_entries.iter().all(|&(_, bg_lum)| bg_lum >= base_lum)
                };
                if monotonic {
                    let end_cr = min_cr_opaque(end_lum);
                    if end_cr > best_any.1 {
                        best_any = (color_at_l(end_l), end_cr);
                    }
                    if end_cr >= target {
                        let mut lo = l;
                        let mut hi = end_l;
                        let mut winner = color_at_l(end_l);
                        for _ in 0..9 {
                            let mid = (lo + hi) * 0.5;
                            let mid_col = color_at_l(mid);
                            if min_cr_opaque(luminance_sanitized(mid_col)) >= target {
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
                    }
                    continue;
                }
            }

            let dir = if end_l > l { 1.0_f32 } else { -1.0_f32 };
            let steps = ((end_l - l).abs() * 10.0).ceil().max(1.0) as usize;
            let mut prev_l = l;
            for step in 1..=steps {
                let cand_l = (l + dir * (step as f32) * 0.1).clamp(0.0, 1.0);
                let cand = color_at_l(cand_l);
                let cr = min_cr_general(cand);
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
                        let mid_col = color_at_l(mid);
                        if min_cr_general(mid_col) >= target {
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

pub(crate) fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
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
