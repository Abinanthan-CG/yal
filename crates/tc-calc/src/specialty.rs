//! Clean-room Swiss-Army-Knife specialty calculators:
//!
//! - Natural-language question unwrapper (`what is ...`, `how many ...`, `convert ...`)
//! - Data transfer time (`transfer 1 TB at 100 Mbps`)
//! - Running / cycling pace (`5:00 min/km in km/h`, `13:24 min/mile in mph`)
//! - Musical pitch 12-TET (`c4 to hz`, `440 hz to note`)
//! - Chemistry molar mass with full 118-element IUPAC table (`molar mass of C6H12O6`)
//! - Physical constants (`speed of light in km/s`, `1 astronomical unit / speed of light in minutes`)
//! - CSS & print pixel density (`2rem in px`, `32px in rem`, `2 inches in px at 72 ppi`, `1920x1080 aspect ratio`)
//! - Prime/double-prime heights (`6'2" to m`, `5'10" in cm`)
//! - Cooking ingredient mass <-> volume (`1 cup flour in grams`, `200g flour in cups`)
//! - Quoted text utilities (`first 10 characters of "hello world"`, `length of "..."`, `words in "..."`)
//! - Minor currency units (`$12 in cents`, `£5 in pence`, `€2.50 in euro cents`)
//! - Extra specialized units & fraction forms (`30 dBm in watts`, `491.67 rankine in celsius`,
//!   `1 chain in yards`, `1 fortnight in days`, `1 nibble in bits`, `55h in workdays`,
//!   `1 L/s in gpm`, `1.75 as improper`, `7/4 as mixed`)

use crate::context::CalcContext;
use crate::datetime::format_timespan_seconds;
use crate::formatter::Formatter;
use crate::helpers::{
    collapse_ws_lower, finite_unit_card, fold_ascii, gcd_u64, parse_finite_f64, split_attached_qty,
    stack_lower, MAX_EXACT_INTEGER,
};
use crate::result::{CalcResult, Payload};

/// Strip natural-language question leads such as `"what is ..."` or `"convert ..."`.
pub fn unwrap_question(query: &str) -> Option<&str> {
    let trimmed = query.trim().trim_end_matches('?').trim();
    let bytes = trimmed.as_bytes();
    let first = *bytes.first()?;
    if !matches!(first | 0x20, b'w' | b'h' | b'c' | b'f') {
        return None;
    }
    const PREFIXES: &[&str] = &[
        "what is ",
        "what's ",
        "whats ",
        "how much is ",
        "how many ",
        "convert ",
        "calculate ",
        "compute ",
        "find ",
    ];
    for &prefix in PREFIXES {
        if bytes.len() > prefix.len()
            && bytes[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
        {
            let rest = trimmed[prefix.len()..].trim();
            if !rest.is_empty() {
                return Some(rest);
            }
        }
    }
    None
}

/// Evaluate all specialty Swiss-Army-Knife domains.
pub fn evaluate(query: &str, ctx: &CalcContext) -> Option<CalcResult> {
    let raw = query.trim().trim_end_matches('?').trim();
    if raw.is_empty() || raw.len() > 256 {
        return None;
    }

    if raw.contains('"') {
        if let Some(c) = eval_text_utility(raw) {
            return Some(c);
        }
    }

    let has_prime = raw.contains('\'') || raw.contains('′');
    if !has_prime && !may_be_specialty_query(raw) {
        return None;
    }

    let lower = collapse_ws_lower(raw);
    let conn = split_connector(&lower);

    // Order from most syntactically specific to most general.
    if lower.starts_with("distance ") {
        if let Some(c) = eval_city_distance(raw) {
            return Some(c);
        }
    }
    if lower.starts_with("molar ") || lower.starts_with("molecular ") {
        if let Some(c) = eval_molar_mass(raw) {
            return Some(c);
        }
    }
    if lower.contains(" at ") || lower.contains(" over ") || lower.contains(" @ ") {
        if let Some(c) = eval_transfer_time(raw, &lower) {
            return Some(c);
        }
    }
    if let Some((lhs, rhs)) = conn {
        if let Some(c) = eval_pace(raw, lhs, rhs) {
            return Some(c);
        }
        if let Some(c) = eval_pitch(raw, lhs, rhs) {
            return Some(c);
        }
    }
    if let Some(c) = eval_physical_constants(raw, &lower, conn) {
        return Some(c);
    }
    if let Some(c) = eval_pixel_density_and_css(raw, &lower, conn, ctx) {
        return Some(c);
    }
    if has_prime {
        if let Some(c) = eval_prime_height(raw, &lower, conn) {
            return Some(c);
        }
    }
    if let Some((lhs, rhs)) = conn {
        if let Some(c) = eval_cooking(raw, lhs, rhs) {
            return Some(c);
        }
        if let Some(c) = eval_minor_currency(raw, lhs, rhs) {
            return Some(c);
        }
        if let Some(c) = eval_fraction_forms(raw, lhs, rhs) {
            return Some(c);
        }
        if let Some(c) = eval_specialized_units(raw, lhs, rhs) {
            return Some(c);
        }
    }
    None
}

#[inline]
fn may_be_specialty_query(raw: &str) -> bool {
    if raw.contains(':') || raw.contains(" @ ") {
        return true;
    }
    for tok in raw.split_whitespace() {
        let w = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '/' && c != '°');
        if w.is_empty() {
            continue;
        }
        let b0 = w.as_bytes()[0];
        if b0.is_ascii_digit() {
            let suf_idx = w
                .find(|c: char| !c.is_ascii_digit() && c != '.' && c != '-')
                .unwrap_or(w.len());
            if suf_idx < w.len() && is_specialty_attached_suffix(&w[suf_idx..]) {
                return true;
            }
        } else if is_specialty_trigger_word(w) {
            return true;
        }
    }
    false
}

#[inline]
fn is_specialty_attached_suffix(s: &str) -> bool {
    let Some(low) = stack_lower::<16>(s) else {
        return false;
    };
    matches_words!(low.as_str();
        "rem" "em" "px" "ppi" "dpi" "dbm"
        "g" "kg" "oz" "lb" "lbs"
        "ml" "l" "tsp" "tbsp" "cup" "cups" "floz"
        "h" "hr" "hrs" "d" "w" "wk" "wks"
    )
}

#[inline]
fn is_specialty_trigger_word(w: &str) -> bool {
    if w.eq_ignore_ascii_case("°r") {
        return true;
    }
    let Some(low) = stack_lower::<16>(w) else {
        return false;
    };
    matches_words!(low.as_str();
        "at" "over" "distance" "molar" "molecular" "transfer" "download" "upload"
        "min/km" "/km" "min/mile" "min/mi" "/mi" "/mile"
        "hz" "hertz" "note" "pitch"
        "speed" "light" "astronomical" "planck" "plancks" "avogadro" "gravity" "golden"
        "aspect" "ppi" "dpi" "px" "pixel" "pixels" "rem" "em"
        "water" "milk" "flour" "sugar" "butter" "oil" "honey" "salt" "oats" "rice" "cocoa" "baking"
        "cent" "cents" "pence" "penny" "paise" "paisa"
        "improper" "mixed" "dbm" "r" "rankine"
        "chain" "chains" "furlong" "furlongs"
        "fortnight" "fortnights" "workday" "workdays" "workweek" "workweeks"
        "nibble" "nibbles" "l/s" "l/min" "gpm" "cfm"
    )
}

// ---------------------------------------------------------------------------
// 1. Quoted Text Utilities
// ---------------------------------------------------------------------------

fn extract_quoted(s: &str) -> Option<(&str, &str)> {
    let start = s.find('"')?;
    let rest = &s[start + 1..];
    let end = rest.rfind('"')?;
    let prefix = s[..start].trim();
    let content = &rest[..end];
    if !rest[end + 1..].trim().is_empty() {
        return None;
    }
    Some((prefix, content))
}

fn eval_text_utility(raw: &str) -> Option<CalcResult> {
    let (prefix_raw, text) = extract_quoted(raw)?;
    let prefix = collapse_ws_lower(prefix_raw);

    // `first|last <n> characters/chars/letters of "..."`
    if let Some((from_end, rest)) = prefix
        .strip_prefix("first ")
        .map(|r| (false, r))
        .or_else(|| prefix.strip_prefix("last ").map(|r| (true, r)))
    {
        let mut parts = rest.split_whitespace();
        let n_str = parts.next()?;
        let unit = parts.next()?;
        if matches_words!(unit; "character" "characters" "char" "chars" "letter" "letters") {
            let n = n_str.parse::<usize>().ok()?;
            let out: String = if from_end {
                let chars: Vec<char> = text.chars().collect();
                chars[chars.len().saturating_sub(n)..].iter().collect()
            } else {
                text.chars().take(n).collect()
            };
            return Some(CalcResult::unchained_badges(
                raw,
                "Text",
                "Substring",
                Payload::text(&out),
            ));
        }
    }

    let (badge, payload) = match prefix.as_str() {
        "length of" | "length" | "len of" | "len" | "characters in" | "characters of"
        | "chars in" | "chars of" => ("Characters", Payload::number(text.chars().count() as f64)),
        "words in" | "words of" | "word count" | "word count of" => (
            "Words",
            Payload::number(text.split_whitespace().count() as f64),
        ),
        "uppercase" | "upper" | "uppercase of" => {
            ("Uppercase", Payload::text(&text.to_uppercase()))
        }
        "lowercase" | "lower" | "lowercase of" => {
            ("Lowercase", Payload::text(&text.to_lowercase()))
        }
        "reverse" | "reverse of" => {
            let rev: String = text.chars().rev().collect();
            ("Reversed", Payload::text(&rev))
        }
        _ => return None,
    };
    Some(CalcResult::unchained_badges(raw, "Text", badge, payload))
}

// ---------------------------------------------------------------------------
// 1b. Great-Circle Distance Between World Cities (Haversine formula)
// ---------------------------------------------------------------------------

fn eval_city_distance(raw: &str) -> Option<CalcResult> {
    let folded = fold_ascii(raw, false);
    let rest = folded
        .strip_prefix("distance between ")
        .or_else(|| folded.strip_prefix("distance from "))
        .or_else(|| folded.strip_prefix("distance "))?;

    // Optional trailing target unit: `in miles`, `to km`, `in nm`, `in meters`.
    let (places_part, target_unit) = if let Some((l, r)) = rest
        .rsplit_once(" in ")
        .or_else(|| rest.rsplit_once(" to "))
    {
        let rt = r.trim();
        if matches_words!(rt;
            "km" "kilometers" "kilometres" "mi" "mile" "miles"
            "m" "meters" "nm" "nmi" "nautical miles"
        ) {
            (l.trim(), Some(rt))
        } else {
            (rest.trim(), None)
        }
    } else {
        (rest.trim(), None)
    };

    let (a_str, b_str) = places_part
        .split_once(" to ")
        .or_else(|| places_part.split_once(" and "))
        .or_else(|| places_part.split_once(" - "))?;
    let a = lookup_city_coords(a_str.trim())?;
    let b = lookup_city_coords(b_str.trim())?;

    let km = haversine_km(a.1, a.2, b.1, b.2);
    let (val, sym) = match target_unit {
        Some("mi" | "mile" | "miles") => (km / 1.609_344, "mi"),
        Some("m" | "meters") => (km * 1000.0, "m"),
        Some("nm" | "nmi" | "nautical miles") => (km / 1.852, "nmi"),
        _ => (km, "km"),
    };
    let rounded = (val * 100.0).round() / 100.0;
    finite_unit_card(
        format!("{} → {}", a.0, b.0),
        "Distance",
        sym,
        rounded,
        sym,
        true,
    )
}

fn haversine_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    const R_KM: f64 = 6_371.008_8;
    let dlat = (lat2 - lat1).to_radians();
    let dlon = (lon2 - lon1).to_radians();
    let lat1_r = lat1.to_radians();
    let lat2_r = lat2.to_radians();
    let a = (dlat / 2.0).sin().powi(2) + lat1_r.cos() * lat2_r.cos() * (dlon / 2.0).sin().powi(2);
    let c = 2.0 * a.sqrt().atan2((1.0 - a).sqrt());
    R_KM * c
}

/// Curated WGS84 coordinates `(display_name, lat_deg, lon_deg)` for major world cities.
fn lookup_city_coords(key: &str) -> Option<(&'static str, f64, f64)> {
    match_map!(key;
        "london" | "ldn" | "lhr" => ("London", 51.5074, -0.1278),
        "paris" | "cdg" => ("Paris", 48.8566, 2.3522),
        "chamonix" => ("Chamonix", 45.9237, 6.8694),
        "tokyo" | "nrt" | "hnd" => ("Tokyo", 35.6762, 139.6503),
        "new york" | "nyc" | "jfk" => ("New York", 40.7128, -74.0060),
        "san francisco" | "sf" | "sfo" => ("San Francisco", 37.7749, -122.4194),
        "los angeles" | "la" | "lax" => ("Los Angeles", 34.0522, -118.2437),
        "chicago" | "chi" | "ord" => ("Chicago", 41.8781, -87.6298),
        "seattle" | "sea" => ("Seattle", 47.6062, -122.3321),
        "boston" | "bos" => ("Boston", 42.3601, -71.0589),
        "miami" | "mia" => ("Miami", 25.7617, -80.1918),
        "austin" => ("Austin", 30.2672, -97.7431),
        "dallas" | "dfw" => ("Dallas", 32.7767, -96.7970),
        "denver" | "den" => ("Denver", 39.7392, -104.9903),
        "washington" | "dc" => ("Washington, D.C.", 38.9072, -77.0369),
        "honolulu" => ("Honolulu", 21.3069, -157.8583),
        "toronto" | "yyz" => ("Toronto", 43.6532, -79.3832),
        "vancouver" | "yvr" => ("Vancouver", 49.2827, -123.1207),
        "montreal" => ("Montreal", 45.5017, -73.5673),
        "mexico city" | "mex" => ("Mexico City", 19.4326, -99.1332),
        "sao paulo" | "gru" => ("São Paulo", -23.5505, -46.6333),
        "rio de janeiro" | "rio" => ("Rio de Janeiro", -22.9068, -43.1729),
        "buenos aires" => ("Buenos Aires", -34.6037, -58.3816),
        "santiago" => ("Santiago", -33.4489, -70.6693),
        "lima" => ("Lima", -12.0464, -77.0428),
        "bogota" => ("Bogotá", 4.7110, -74.0721),
        "berlin" => ("Berlin", 52.5200, 13.4050),
        "munich" | "munchen" => ("Munich", 48.1351, 11.5820),
        "frankfurt" | "fra" => ("Frankfurt", 50.1109, 8.6821),
        "amsterdam" | "ams" => ("Amsterdam", 52.3676, 4.9041),
        "madrid" => ("Madrid", 40.4168, -3.7038),
        "barcelona" => ("Barcelona", 41.3874, 2.1686),
        "rome" => ("Rome", 41.9028, 12.4964),
        "milan" => ("Milan", 45.4642, 9.1900),
        "zurich" => ("Zurich", 47.3769, 8.5417),
        "geneva" => ("Geneva", 46.2044, 6.1432),
        "vienna" => ("Vienna", 48.2082, 16.3738),
        "prague" => ("Prague", 50.0755, 14.4378),
        "warsaw" => ("Warsaw", 52.2297, 21.0122),
        "dublin" => ("Dublin", 53.3498, -6.2603),
        "lisbon" => ("Lisbon", 38.7223, -9.1393),
        "stockholm" => ("Stockholm", 59.3293, 18.0686),
        "oslo" => ("Oslo", 59.9139, 10.7522),
        "copenhagen" => ("Copenhagen", 55.6761, 12.5683),
        "helsinki" => ("Helsinki", 60.1699, 24.9384),
        "athens" => ("Athens", 37.9838, 23.7275),
        "istanbul" => ("Istanbul", 41.0082, 28.9784),
        "moscow" => ("Moscow", 55.7558, 37.6173),
        "reykjavik" => ("Reykjavik", 64.1466, -21.9426),
        "dubai" | "dxb" => ("Dubai", 25.2048, 55.2708),
        "riyadh" => ("Riyadh", 24.7136, 46.6753),
        "doha" => ("Doha", 25.2854, 51.5310),
        "cairo" => ("Cairo", 30.0444, 31.2357),
        "johannesburg" => ("Johannesburg", -26.2041, 28.0473),
        "cape town" => ("Cape Town", -33.9249, 18.4241),
        "nairobi" => ("Nairobi", -1.2921, 36.8219),
        "lagos" => ("Lagos", 6.5244, 3.3792),
        "mumbai" | "bom" => ("Mumbai", 19.0760, 72.8777),
        "delhi" | "new delhi" | "del" => ("New Delhi", 28.6139, 77.2090),
        "bengaluru" | "bangalore" | "blr" => ("Bengaluru", 12.9716, 77.5946),
        "chennai" | "maa" => ("Chennai", 13.0827, 80.2707),
        "kochi" | "cochin" | "cok" => ("Kochi", 9.9312, 76.2673),
        "kolkata" => ("Kolkata", 22.5726, 88.3639),
        "hyderabad" => ("Hyderabad", 17.3850, 78.4867),
        "pune" => ("Pune", 18.5204, 73.8567),
        "colombo" => ("Colombo", 6.9271, 79.8612),
        "kathmandu" => ("Kathmandu", 27.7172, 85.3240),
        "karachi" => ("Karachi", 24.8607, 67.0011),
        "dhaka" => ("Dhaka", 23.8103, 90.4125),
        "bangkok" => ("Bangkok", 13.7563, 100.5018),
        "singapore" | "sin" => ("Singapore", 1.3521, 103.8198),
        "kuala lumpur" => ("Kuala Lumpur", 3.1390, 101.6869),
        "jakarta" => ("Jakarta", -6.2088, 106.8456),
        "manila" => ("Manila", 14.5995, 120.9842),
        "hong kong" | "hkg" => ("Hong Kong", 22.3193, 114.1694),
        "taipei" => ("Taipei", 25.0330, 121.5654),
        "shanghai" => ("Shanghai", 31.2304, 121.4737),
        "beijing" => ("Beijing", 39.9042, 116.4074),
        "seoul" | "icn" => ("Seoul", 37.5665, 126.9780),
        "osaka" => ("Osaka", 34.6937, 135.5023),
        "sydney" | "syd" => ("Sydney", -33.8688, 151.2093),
        "melbourne" | "mel" => ("Melbourne", -37.8136, 144.9631),
        "brisbane" | "bne" => ("Brisbane", -27.4705, 153.0260),
        "perth" => ("Perth", -31.9505, 115.8605),
        "auckland" => ("Auckland", -36.8485, 174.7633),
    )
}

// ---------------------------------------------------------------------------
// 2. Chemistry Molar Mass (full 118-element IUPAC atomic weights)
// ---------------------------------------------------------------------------

fn eval_molar_mass(raw: &str) -> Option<CalcResult> {
    // Use `raw.to_ascii_lowercase()` for slice offset alignment when raw has multiple spaces.
    let raw_lower = raw.to_ascii_lowercase();
    const PREFIXES: &[&str] = &[
        "molar mass of ",
        "molar mass ",
        "molecular weight of ",
        "molecular mass of ",
    ];
    let pos = PREFIXES.iter().find_map(|&p| raw_lower.strip_prefix(p))?;
    let formula = raw[raw.len() - pos.len()..].trim();
    if formula.is_empty() {
        return None;
    }

    let mass = parse_chemical_formula(formula)?;
    let rounded = (mass * 1000.0).round() / 1000.0;
    if !mass.is_finite() || !rounded.is_finite() || rounded <= 0.0 {
        return None;
    }
    finite_unit_card(formula, "Chemistry", "Molar Mass", rounded, "g/mol", true)
}

fn parse_chemical_formula(formula: &str) -> Option<f64> {
    // Support hydration dot `·` or `*` (e.g., `CuSO4·5H2O`).
    let mut total = 0.0;
    for part in formula.split(['·', '*', '•']) {
        let p = part.trim();
        if p.is_empty() {
            return None;
        }
        let chars: Vec<char> = p.chars().collect();
        let mut idx = 0usize;
        // Optional leading stoichiometric multiplier (`5H2O`).
        let mult = parse_leading_uint(&chars, &mut idx).unwrap_or(1) as f64;
        let sub = parse_formula_group(&chars, &mut idx, None)?;
        if idx != chars.len() {
            return None;
        }
        total += mult * sub;
    }
    if total > 0.0 {
        Some(total)
    } else {
        None
    }
}

fn parse_formula_group(chars: &[char], idx: &mut usize, closing: Option<char>) -> Option<f64> {
    let mut sum = 0.0;
    let mut saw_item = false;
    while *idx < chars.len() {
        let ch = chars[*idx];
        if Some(ch) == closing {
            *idx += 1;
            return if saw_item { Some(sum) } else { None };
        }
        if ch == '(' || ch == '[' {
            let expected = if ch == '(' { ')' } else { ']' };
            *idx += 1;
            let inner = parse_formula_group(chars, idx, Some(expected))?;
            let count = parse_leading_uint(chars, idx).unwrap_or(1) as f64;
            sum += inner * count;
            saw_item = true;
            continue;
        }
        if ch.is_ascii_uppercase() {
            let start = *idx;
            *idx += 1;
            if *idx < chars.len() && chars[*idx].is_ascii_lowercase() {
                *idx += 1;
            }
            let sym: String = chars[start..*idx].iter().collect();
            let weight = atomic_weight(&sym)?;
            let count = parse_leading_uint(chars, idx).unwrap_or(1) as f64;
            sum += weight * count;
            saw_item = true;
            continue;
        }
        return None;
    }
    if closing.is_some() || !saw_item {
        None
    } else {
        Some(sum)
    }
}

fn parse_leading_uint(chars: &[char], idx: &mut usize) -> Option<u32> {
    let start = *idx;
    while *idx < chars.len() && chars[*idx].is_ascii_digit() {
        *idx += 1;
    }
    if *idx == start {
        return None;
    }
    let s: String = chars[start..*idx].iter().collect();
    s.parse::<u32>().ok()
}

/// Standard IUPAC atomic weights (g/mol) for all 118 elements.
fn atomic_weight(symbol: &str) -> Option<f64> {
    match_map!(symbol;
        "H" => 1.008, "He" => 4.0026, "Li" => 6.94, "Be" => 9.0122, "B" => 10.81,
        "C" => 12.011, "N" => 14.007, "O" => 15.999, "F" => 18.998, "Ne" => 20.180,
        "Na" => 22.990, "Mg" => 24.305, "Al" => 26.982, "Si" => 28.085, "P" => 30.974,
        "S" => 32.06, "Cl" => 35.45, "Ar" => 39.948, "K" => 39.098, "Ca" => 40.078,
        "Sc" => 44.956, "Ti" => 47.867, "V" => 50.942, "Cr" => 51.996, "Mn" => 54.938,
        "Fe" => 55.845, "Co" => 58.933, "Ni" => 58.693, "Cu" => 63.546, "Zn" => 65.38,
        "Ga" => 69.723, "Ge" => 72.630, "As" => 74.922, "Se" => 78.971, "Br" => 79.904,
        "Kr" => 83.798, "Rb" => 85.468, "Sr" => 87.62, "Y" => 88.906, "Zr" => 91.224,
        "Nb" => 92.906, "Mo" => 95.95, "Tc" => 98.0, "Ru" => 101.07, "Rh" => 102.91,
        "Pd" => 106.42, "Ag" => 107.87, "Cd" => 112.41, "In" => 114.82, "Sn" => 118.71,
        "Sb" => 121.76, "Te" => 127.60, "I" => 126.90, "Xe" => 131.29, "Cs" => 132.91,
        "Ba" => 137.33, "La" => 138.91, "Ce" => 140.12, "Pr" => 140.91, "Nd" => 144.24,
        "Pm" => 145.0, "Sm" => 150.36, "Eu" => 151.96, "Gd" => 157.25, "Tb" => 158.93,
        "Dy" => 162.50, "Ho" => 164.93, "Er" => 167.26, "Tm" => 168.93, "Yb" => 173.05,
        "Lu" => 174.97, "Hf" => 178.49, "Ta" => 180.95, "W" => 183.84, "Re" => 186.21,
        "Os" => 190.23, "Ir" => 192.22, "Pt" => 195.08, "Au" => 196.97, "Hg" => 200.59,
        "Tl" => 204.38, "Pb" => 207.2, "Bi" => 208.98, "Po" => 209.0, "At" => 210.0,
        "Rn" => 222.0, "Fr" => 223.0, "Ra" => 226.0, "Ac" => 227.0, "Th" => 232.04,
        "Pa" => 231.04, "U" => 238.03, "Np" => 237.0, "Pu" => 244.0, "Am" => 243.0,
        "Cm" => 247.0, "Bk" => 247.0, "Cf" => 251.0, "Es" => 252.0, "Fm" => 257.0,
        "Md" => 258.0, "No" => 259.0, "Lr" => 266.0, "Rf" => 267.0, "Db" => 268.0,
        "Sg" => 269.0, "Bh" => 270.0, "Hs" => 277.0, "Mt" => 278.0, "Ds" => 281.0,
        "Rg" => 282.0, "Cn" => 285.0, "Nh" => 286.0, "Fl" => 289.0, "Mc" => 290.0,
        "Lv" => 293.0, "Ts" => 294.0, "Og" => 294.0,
    )
}

// ---------------------------------------------------------------------------
// 3. Data Transfer / Download / Upload Time
// ---------------------------------------------------------------------------

fn eval_transfer_time(raw: &str, lower: &str) -> Option<CalcResult> {
    const PREFIXES: &[&str] = &[
        "how long to download ",
        "how long to upload ",
        "how long to transfer ",
        "time to download ",
        "time to upload ",
        "time to transfer ",
        "download time for ",
        "upload time for ",
        "transfer time for ",
        "transfer ",
        "download ",
        "upload ",
    ];
    let body = PREFIXES
        .iter()
        .find_map(|&p| lower.strip_prefix(p))
        .unwrap_or(lower);
    let (size_part, speed_part) = body
        .split_once(" at ")
        .or_else(|| body.split_once(" over "))
        .or_else(|| body.split_once(" @ "))?;

    let bits = parse_data_bits(size_part.trim())?;
    let bps = parse_bitrate_bps(speed_part.trim())?;
    if !bits.is_finite() || !bps.is_finite() || bits < 0.0 || bps <= 0.0 {
        return None;
    }
    let seconds = bits / bps;
    if !seconds.is_finite() || !(0.0..=MAX_EXACT_INTEGER).contains(&seconds) {
        return None;
    }
    Some(CalcResult::unchained_badges(
        raw,
        "Transfer",
        "Duration",
        Payload::text(&format_timespan_seconds(seconds)),
    ))
}

fn parse_data_bits(s: &str) -> Option<f64> {
    let (val, unit) = parse_qty_unit(s)?;
    let bits_per = match_map!(unit;
        "b" | "bit" | "bits" => 1.0,
        "byte" | "bytes" => 8.0,
        "kb" | "kilobyte" | "kilobytes" => 8.0 * 1e3,
        "mb" | "megabyte" | "megabytes" => 8.0 * 1e6,
        "gb" | "gigabyte" | "gigabytes" => 8.0 * 1e9,
        "tb" | "terabyte" | "terabytes" => 8.0 * 1e12,
        "pb" | "petabyte" | "petabytes" => 8.0 * 1e15,
        "kib" => 8.0 * 1024.0,
        "mib" => 8.0 * 1024.0_f64.powi(2),
        "gib" => 8.0 * 1024.0_f64.powi(3),
        "tib" => 8.0 * 1024.0_f64.powi(4),
    )?;
    Some(val * bits_per)
}

fn parse_bitrate_bps(s: &str) -> Option<f64> {
    let (val, unit) = parse_qty_unit(s)?;
    let bps_per = match_map!(unit;
        "bps" | "b/s" | "bit/s" | "bits/s" => 1.0,
        "kbps" => 1e3,
        "mbps" => 1e6,
        "gbps" => 1e9,
        "tbps" => 1e12,
        "kb/s" => 8.0 * 1e3,
        "mb/s" => 8.0 * 1e6,
        "gb/s" => 8.0 * 1e9,
        "kib/s" => 8.0 * 1024.0,
        "mib/s" => 8.0 * 1024.0_f64.powi(2),
        "gib/s" => 8.0 * 1024.0_f64.powi(3),
    )?;
    Some(val * bps_per)
}

// ---------------------------------------------------------------------------
// 4. Running / Cycling Pace Conversions
// ---------------------------------------------------------------------------

fn eval_pace(raw: &str, lhs: &str, rhs: &str) -> Option<CalcResult> {
    let rhs_is_pace = matches_words!(rhs; "min/km" "min/mile" "min/mi");
    if !lhs.contains(':') && !rhs_is_pace {
        return None;
    }

    // Pace -> Speed or Pace: `5:00 min/km in km/h`, `13:24 min/mile in mph`
    if let Some((pace_mins, is_mile)) = parse_pace_expr(lhs) {
        let kmh = (60.0 / pace_mins) * if is_mile { 1.609_344 } else { 1.0 };
        let mph = kmh / 1.609_344;
        if !kmh.is_finite() || !mph.is_finite() || kmh <= 0.0 || mph <= 0.0 {
            return None;
        }
        return match rhs {
            "km/h" | "kph" | "kmh" => finite_unit_card(raw, "Pace", "Speed", kmh, "km/h", true),
            "mph" | "mi/h" => finite_unit_card(raw, "Pace", "Speed", mph, "mph", true),
            "min/km" | "min/mile" | "min/mi" => {
                let (mins, label) = if rhs == "min/km" {
                    (60.0 / kmh, "min/km")
                } else {
                    (60.0 / mph, "min/mi")
                };
                pace_card(raw, "Pace", mins, label)
            }
            _ => None,
        };
    }

    // Speed -> Pace: `10 km/h in min/km`, `6 mph in min/mile`
    if rhs_is_pace {
        let (speed, unit) = parse_qty_unit(lhs)?;
        if speed <= 0.0 {
            return None;
        }
        let kmh = match_map!(unit;
            "km/h" | "kph" | "kmh" => speed,
            "mph" | "mi/h" => speed * 1.609_344,
            "m/s" => speed * 3.6,
        )?;
        if !kmh.is_finite() || kmh <= 0.0 {
            return None;
        }
        let (mins, label) = if rhs == "min/km" {
            (60.0 / kmh, "min/km")
        } else {
            (60.0 / (kmh / 1.609_344), "min/mi")
        };
        return pace_card(raw, "Speed", mins, label);
    }

    None
}

fn pace_card(raw: &str, src_badge: &str, mins: f64, label: &str) -> Option<CalcResult> {
    if !mins.is_finite() || !(0.0..=1e12).contains(&mins) {
        return None;
    }
    Some(CalcResult::with_badges(
        raw.to_string(),
        src_badge,
        "Pace",
        Payload::text(&format_pace_mmss(mins, label)),
    ))
}

fn parse_pace_expr(s: &str) -> Option<(f64, bool)> {
    let mut parts = s.split_whitespace();
    let (time_str, unit) = (parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let (m_str, s_str) = time_str.split_once(':')?;
    let mins = parse_finite_f64(m_str)?;
    let secs = parse_finite_f64(s_str)?;
    if mins < 0.0 || !(0.0..60.0).contains(&secs) {
        return None;
    }
    let total = mins + secs / 60.0;
    if !total.is_finite() || total <= 0.0 {
        return None;
    }
    let is_mile = match_map!(unit;
        "min/km" | "/km" => false,
        "min/mile" | "min/mi" | "/mi" | "/mile" => true,
    )?;
    Some((total, is_mile))
}

fn format_pace_mmss(total_mins: f64, suffix: &str) -> String {
    let total_secs = (total_mins * 60.0).round() as u64;
    let m = total_secs / 60;
    let s = total_secs % 60;
    format!("{m}:{s:02} {suffix}")
}

// ---------------------------------------------------------------------------
// 5. Musical Pitch <-> Frequency (12-TET, A4 = 440 Hz)
// ---------------------------------------------------------------------------

fn eval_pitch(raw: &str, lhs: &str, rhs: &str) -> Option<CalcResult> {
    if matches_words!(rhs; "hz" "hertz") {
        let (canonical, midi) = parse_musical_note(lhs)?;
        let freq = 440.0 * 2.0_f64.powf((midi as f64 - 69.0) / 12.0);
        return finite_unit_card(canonical, "Pitch", "Frequency", freq, "Hz", true);
    }

    if matches_words!(rhs; "note" "pitch") {
        let (freq, unit) = parse_qty_unit(lhs)?;
        if !matches_words!(unit; "hz" "hertz") || !freq.is_finite() || freq <= 0.0 {
            return None;
        }
        let midi_f = 69.0 + 12.0 * (freq / 440.0).log2();
        if !midi_f.is_finite() {
            return None;
        }
        let midi = midi_f.round() as i32;
        if !(0..=127).contains(&midi) {
            return None;
        }
        const NAMES: [&str; 12] = [
            "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
        ];
        let out = format!("{}{}", NAMES[midi.rem_euclid(12) as usize], (midi / 12) - 1);
        return Some(CalcResult::with_badges(
            raw.to_string(),
            "Frequency",
            "Pitch",
            Payload::text(&out),
        ));
    }
    None
}

fn parse_musical_note(s: &str) -> Option<(String, i32)> {
    let chars: Vec<char> = s.trim().chars().collect();
    if chars.len() < 2 || chars.len() > 4 {
        return None;
    }
    let letter = chars[0].to_ascii_uppercase();
    let base_semi: i32 = match letter {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };
    let mut idx = 1usize;
    let mut acc_str = "";
    let acc: i32 = match chars[idx] {
        '#' | '♯' => {
            idx += 1;
            acc_str = "#";
            1
        }
        'b' | '♭' => {
            idx += 1;
            acc_str = "b";
            -1
        }
        _ => 0,
    };
    let oct_str: String = chars[idx..].iter().collect();
    let octave: i32 = oct_str.parse().ok()?;
    if !(-1..=9).contains(&octave) {
        return None;
    }
    let midi = (octave + 1) * 12 + base_semi + acc;
    Some((format!("{letter}{acc_str}{octave}"), midi))
}

// ---------------------------------------------------------------------------
// 6. Physical Constants & Constant Expressions
// ---------------------------------------------------------------------------

fn eval_physical_constants(
    raw: &str,
    lower: &str,
    conn: Option<(&str, &str)>,
) -> Option<CalcResult> {
    const C_MPS: f64 = 299_792_458.0;
    const AU_M: f64 = 149_597_870_700.0;

    // `<n> astronomical unit(s) / speed of light in <time_unit>`
    if lower.contains("astronomical unit")
        && lower.contains("speed of light")
        && lower.contains('/')
    {
        let (expr_part, target) = conn.unwrap_or((lower, "minutes"));
        let (lhs, rhs) = expr_part.split_once('/')?;
        if rhs.trim() != "speed of light" {
            return None;
        }
        let mult_str = lhs
            .replace("astronomical units", "")
            .replace("astronomical unit", "");
        let mult = if mult_str.trim().is_empty() {
            1.0
        } else {
            parse_finite_f64(mult_str.trim())?
        };
        let seconds = (mult * AU_M) / C_MPS;
        if !seconds.is_finite() {
            return None;
        }
        let (val, sym) = match_map!(target;
            "s" | "sec" | "secs" | "second" | "seconds" => (seconds, "s"),
            "min" | "mins" | "minute" | "minutes" => (seconds / 60.0, "min"),
            "h" | "hr" | "hrs" | "hour" | "hours" => (seconds / 3600.0, "hr"),
        )?;
        return finite_unit_card(raw, "Physics", "Light Time", val, sym, true);
    }

    // `speed of light [in <speed_unit>]`
    if lower == "speed of light" {
        return finite_unit_card("Speed of Light", "Constant", "m/s", C_MPS, "m/s", true);
    }
    if let Some(("speed of light", rhs)) = conn {
        let (val, sym) = match_map!(rhs;
            "m/s" => (C_MPS, "m/s"),
            "km/s" => (C_MPS / 1000.0, "km/s"),
            "km/h" | "kph" => (C_MPS * 3.6, "km/h"),
            "mph" | "mi/h" => (C_MPS * 2.236_936_292_054_4, "mph"),
            "mi/s" | "miles/s" => (C_MPS / 1609.344, "mi/s"),
        )?;
        return finite_unit_card("Speed of Light", "Constant", sym, val, sym, true);
    }

    let (badge, payload) = match_map!(lower;
        "planck constant" | "plancks constant" => ("J·s", Payload::text("6.62607015e-34 J·s")),
        "avogadro" | "avogadro constant" | "avogadro number" => ("1/mol", Payload::text("6.02214076e23 /mol")),
        "standard gravity" => ("m/s²", Payload::text("9.80665 m/s²")),
        "golden ratio" => ("φ", Payload::number(std::f64::consts::GOLDEN_RATIO)),
    )?;
    Some(CalcResult::with_badges(
        raw.to_string(),
        "Constant",
        badge,
        payload,
    ))
}

// ---------------------------------------------------------------------------
// 7. CSS Units, PPI / Print Pixel Density, and Aspect Ratio
// ---------------------------------------------------------------------------

fn eval_pixel_density_and_css(
    raw: &str,
    lower: &str,
    conn: Option<(&str, &str)>,
    ctx: &CalcContext,
) -> Option<CalcResult> {
    // Aspect ratio: `1920x1080 aspect ratio` / `aspect ratio of 1920x1080`
    if lower.contains("aspect ratio") {
        let cleaned = lower
            .replace("aspect ratio of", "")
            .replace("aspect ratio", "");
        let cleaned = cleaned.trim();
        let (ws, hs) = cleaned
            .split_once('x')
            .or_else(|| cleaned.split_once('×'))
            .or_else(|| cleaned.split_once(' '))?;
        let w = ws.trim().parse::<u64>().ok()?;
        let h = hs.trim().parse::<u64>().ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        let g = gcd_u64(w, h);
        let ratio = format!("{}:{}", w / g, h / g);
        return Some(CalcResult::unchained_badges(
            format!("{w}×{h}"),
            "Resolution",
            "Aspect Ratio",
            Payload::text(&ratio),
        ));
    }

    // Physical <-> Pixels at PPI/DPI: `2 inches in px at 72 ppi`, `300 px in inches at 300 dpi`
    if let Some((conv_part, ppi_part)) =
        lower.split_once(" at ").or_else(|| lower.split_once(" @ "))
    {
        let (ppi, ppi_u) = parse_qty_unit(ppi_part.trim())?;
        if !matches_words!(ppi_u; "ppi" "dpi") || ppi <= 0.0 {
            return None;
        }
        let (lhs, rhs) = split_connector(conv_part.trim())?;
        let (val, src_u) = parse_qty_unit(lhs)?;
        let ppi_badge = format!("{} {ppi_u}", Formatter::display(ppi));
        if matches_words!(rhs; "px" "pixel" "pixels") {
            let (per_in, _) = physical_per_inch(src_u)?;
            return finite_unit_card(raw, &ppi_badge, "Pixels", (val / per_in) * ppi, "px", false);
        }
        if matches_words!(src_u; "px" "pixel" "pixels") {
            let (per_in, sym) = physical_per_inch(rhs)?;
            return finite_unit_card(raw, &ppi_badge, sym, (val / ppi) * per_in, sym, true);
        }
    }

    // CSS `rem` / `em` <-> `px` using `ctx.rem_px` (default 16px).
    if let Some((lhs, rhs)) = conn {
        if !matches_words!(rhs; "px" "pixel" "pixels" "rem" "em") {
            return None;
        }
        let (val, src_u) = parse_qty_unit(lhs)?;
        if matches_words!(src_u; "rem" "em") && matches_words!(rhs; "px" "pixel" "pixels") {
            return finite_unit_card(raw, src_u, "Pixels", val * ctx.rem_px, "px", false);
        }
        if matches_words!(src_u; "px" "pixel" "pixels") && matches_words!(rhs; "rem" "em") {
            return finite_unit_card(raw, "Pixels", rhs, val / ctx.rem_px, rhs, false);
        }
    }

    None
}

fn physical_per_inch(u: &str) -> Option<(f64, &'static str)> {
    match_map!(u;
        "in" | "inch" | "inches" => (1.0, "in"),
        "cm" | "centimeter" | "centimeters" => (2.54, "cm"),
        "mm" | "millimeter" | "millimeters" => (25.4, "mm"),
        "pt" | "point" | "points" => (72.0, "pt"),
    )
}

// ---------------------------------------------------------------------------
// 8. Height Prime / Double-Prime Notation (`6'2" to m`, `6′2″ to m`, `5'10"`)
// ---------------------------------------------------------------------------

fn eval_prime_height(_raw: &str, lower: &str, conn: Option<(&str, &str)>) -> Option<CalcResult> {
    let (lhs, target) = conn.unwrap_or((lower, "m"));
    let lhs = lhs.trim();

    let prime_idx = lhs.find(['\'', '′'])?;
    let feet = parse_finite_f64(lhs[..prime_idx].trim())?;
    let after = lhs[prime_idx + lhs[prime_idx..].chars().next()?.len_utf8()..].trim();
    let inches_str = after.trim_end_matches(['"', '″']).trim();
    let inches = if inches_str.is_empty() {
        0.0
    } else {
        parse_finite_f64(inches_str)?
    };

    let meters = feet * 0.3048 + inches * 0.0254;
    if !meters.is_finite() {
        return None;
    }
    let (val, sym, badge) = match_map!(target;
        "m" | "meter" | "meters" | "metre" | "metres" => (meters, "m", "Meters"),
        "cm" | "centimeter" | "centimeters" => (meters * 100.0, "cm", "Centimeters"),
        "mm" | "millimeter" | "millimeters" => (meters * 1000.0, "mm", "Millimeters"),
        "in" | "inch" | "inches" => (meters / 0.0254, "in", "Inches"),
        "ft" | "foot" | "feet" => (meters / 0.3048, "ft", "Feet"),
    )?;
    finite_unit_card(lhs, "Height", badge, val, sym, true)
}

// ---------------------------------------------------------------------------
// 9. Cooking Ingredient Mass <-> Volume
// ---------------------------------------------------------------------------

fn eval_cooking(raw: &str, lhs: &str, rhs: &str) -> Option<CalcResult> {
    // Parse `<qty> <unit> [of] <ingredient>`
    let parts: Vec<&str> = lhs.split_whitespace().collect();
    if parts.len() < 2 {
        return None;
    }
    let (qty, src_unit, ing_start) = if let Some(v) = parse_finite_f64(parts[0]) {
        if parts.len() < 3 {
            return None;
        }
        (v, parts[1], 2usize)
    } else if let Some((v, u)) = split_attached_qty(parts[0], true) {
        (v, u, 1usize)
    } else {
        return None;
    };

    let mut ing_tokens = &parts[ing_start..];
    if ing_tokens.first() == Some(&"of") {
        ing_tokens = &ing_tokens[1..];
    }
    if ing_tokens.is_empty() {
        return None;
    }
    let ing_name = ing_tokens.join(" ");
    let (density_g_per_ml, label) = cooking_density(&ing_name)?;

    // Volume -> Mass
    if let (Some((src_ml, _)), Some((dst_g, dst_sym))) =
        (cooking_volume(src_unit), cooking_mass_grams(rhs))
    {
        let out = (qty * src_ml * density_g_per_ml) / dst_g;
        return finite_unit_card(raw, label, dst_sym, out, dst_sym, true);
    }

    // Mass -> Volume
    if let (Some((src_g, _)), Some((dst_ml, dst_sym))) =
        (cooking_mass_grams(src_unit), cooking_volume(rhs))
    {
        let out = (qty * src_g) / density_g_per_ml / dst_ml;
        return finite_unit_card(raw, label, dst_sym, out, dst_sym, true);
    }

    None
}

fn cooking_density(name: &str) -> Option<(f64, &'static str)> {
    // Standard culinary densities (g/mL).
    match_map!(name;
        "water" => (1.0, "Water"),
        "milk" => (1.03, "Milk"),
        "flour" | "all purpose flour" | "all-purpose flour" | "wheat flour" => (0.593, "Flour"),
        "bread flour" => (0.537, "Bread Flour"),
        "sugar" | "white sugar" | "granulated sugar" => (0.845, "Sugar"),
        "brown sugar" => (0.93, "Brown Sugar"),
        "powdered sugar" | "icing sugar" => (0.507, "Powdered Sugar"),
        "butter" => (0.959, "Butter"),
        "oil" | "olive oil" | "vegetable oil" => (0.916, "Oil"),
        "honey" => (1.42, "Honey"),
        "salt" | "table salt" => (1.217, "Salt"),
        "oats" | "rolled oats" => (0.38, "Oats"),
        "rice" | "white rice" => (0.782, "Rice"),
        "cocoa" | "cocoa powder" => (0.423, "Cocoa Powder"),
        "baking powder" => (0.90, "Baking Powder"),
        "baking soda" => (0.93, "Baking Soda"),
    )
}

fn cooking_volume(u: &str) -> Option<(f64, &'static str)> {
    match_map!(u;
        "ml" | "milliliter" | "milliliters" => (1.0, "mL"),
        "l" | "liter" | "liters" => (1000.0, "L"),
        "tsp" | "teaspoon" | "teaspoons" => (4.928_921_593_75, "tsp"),
        "tbsp" | "tablespoon" | "tablespoons" => (14.786_764_781_25, "tbsp"),
        "cup" | "cups" => (236.588_236_5, "cups"),
        "fl oz" | "floz" => (29.573_529_562_5, "fl oz"),
    )
}

fn cooking_mass_grams(u: &str) -> Option<(f64, &'static str)> {
    match_map!(u;
        "g" | "gram" | "grams" => (1.0, "g"),
        "kg" | "kilogram" | "kilograms" => (1000.0, "kg"),
        "oz" | "ounce" | "ounces" => (28.349_523_125, "oz"),
        "lb" | "lbs" | "pound" | "pounds" => (453.592_37, "lb"),
    )
}

// ---------------------------------------------------------------------------
// 10. Minor Currency Units (`$12 in cents`, `£5 in pence`, `€2.50 in euro cents`)
// ---------------------------------------------------------------------------

fn eval_minor_currency(raw: &str, lhs: &str, rhs: &str) -> Option<CalcResult> {
    // Major -> Minor (`$12 in cents`, `12 usd in cents`, `£5 in pence`, `€2.50 in euro cents`, `₹10 in paise`)
    if matches_words!(rhs; "cent" "cents" "euro cent" "euro cents" "pence" "penny" "paise" "paisa")
    {
        let minor = parse_major_currency_amount(lhs)? * 100.0;
        let unit = match rhs {
            "pence" | "penny" => "pence",
            "paise" | "paisa" => "paise",
            _ => "cents",
        };
        let mut card = finite_unit_card(raw, "Currency", "Minor Unit", minor, unit, true)?;
        card.is_currency = true;
        return Some(card);
    }

    // Minor -> Major (`1200 cents in usd`, `500 pence in gbp`)
    if !lhs.ends_with("cent")
        && !lhs.ends_with("cents")
        && !lhs.ends_with("pence")
        && !lhs.ends_with("paise")
    {
        return None;
    }
    let (amt, unit) = parse_qty_unit(lhs)?;
    if !matches_words!(unit; "cent" "cents" "pence" "paise") {
        return None;
    }
    let code = match_map!(rhs;
        "usd" | "dollar" | "dollars" | "$" => "USD",
        "eur" | "euro" | "euros" | "€" => "EUR",
        "gbp" | "pound" | "pounds" | "£" => "GBP",
        "inr" | "rupee" | "rupees" | "₹" => "INR",
    )?;
    let major = amt / 100.0;
    if !major.is_finite() {
        return None;
    }
    let mut card = CalcResult::with_badges(
        raw.to_string(),
        "Minor Unit",
        code,
        Payload::money(major, code),
    );
    card.is_currency = true;
    Some(card)
}

fn parse_major_currency_amount(s: &str) -> Option<f64> {
    let t = s.trim();
    for sym in ['$', '£', '€', '₹'] {
        if let Some(rest) = t.strip_prefix(sym) {
            let rest = rest.trim();
            return if rest.contains(',') {
                parse_finite_f64(&rest.replace(',', ""))
            } else {
                parse_finite_f64(rest)
            };
        }
    }
    let (v, u) = parse_qty_unit(t)?;
    matches_words!(u;
        "usd" "dollar" "dollars" "eur" "euro" "euros"
        "gbp" "pound" "pounds" "inr" "rupee" "rupees"
    )
    .then_some(v)
}

// ---------------------------------------------------------------------------
// 11. Fraction Forms (`1.75 as improper`, `7/4 as mixed`, `1.75 as fraction`)
// ---------------------------------------------------------------------------

fn eval_fraction_forms(raw: &str, lhs: &str, rhs: &str) -> Option<CalcResult> {
    if !matches_words!(rhs; "improper" "improper fraction" "mixed" "mixed number" "mixed fraction")
    {
        return None;
    }

    let val = parse_simple_number_or_ratio(lhs)?;
    let (num, den) = approximate_fraction(val.abs(), 1000)?;
    let sign = if val < 0.0 { "-" } else { "" };
    let is_improper = rhs.starts_with("improper");

    let out = if is_improper {
        format!("{sign}{num}/{den}")
    } else {
        let (whole, rem) = (num / den, num % den);
        if rem == 0 {
            format!("{sign}{whole}")
        } else if whole == 0 {
            format!("{sign}{}", format_vulgar_or_slash(rem, den))
        } else {
            format!("{sign}{whole} {}", format_vulgar_or_slash(rem, den))
        }
    };

    Some(CalcResult::with_badges(
        raw.to_string(),
        "Number",
        if is_improper {
            "Improper Fraction"
        } else {
            "Mixed Number"
        },
        Payload::text(&out),
    ))
}

fn parse_simple_number_or_ratio(s: &str) -> Option<f64> {
    if let Some((a, b)) = s.split_once('/') {
        let n = parse_finite_f64(a)?;
        let d = parse_finite_f64(b)?;
        if d == 0.0 {
            return None;
        }
        let q = n / d;
        return q.is_finite().then_some(q);
    }
    parse_finite_f64(s)
}

fn approximate_fraction(x: f64, max_den: u64) -> Option<(u64, u64)> {
    if !x.is_finite() {
        return None;
    }
    let mut best_n = x.round() as u64;
    let mut best_d = 1u64;
    let mut best_err = (x - best_n as f64).abs();
    for d in 1..=max_den {
        let n = (x * d as f64).round() as u64;
        let err = (x - n as f64 / d as f64).abs();
        if err < best_err - 1e-12 {
            best_err = err;
            best_n = n;
            best_d = d;
            if best_err < 1e-9 {
                break;
            }
        }
    }
    let g = gcd_u64(best_n, best_d);
    Some((best_n / g, best_d / g))
}

fn format_vulgar_or_slash(n: u64, d: u64) -> String {
    const VULGAR: &[(u64, u64, &str)] = &[
        (1, 2, "½"),
        (1, 3, "⅓"),
        (2, 3, "⅔"),
        (1, 4, "¼"),
        (3, 4, "¾"),
        (1, 5, "⅕"),
        (2, 5, "⅖"),
        (3, 5, "⅗"),
        (4, 5, "⅘"),
        (1, 6, "⅙"),
        (5, 6, "⅚"),
        (1, 8, "⅛"),
        (3, 8, "⅜"),
        (5, 8, "⅝"),
        (7, 8, "⅞"),
    ];
    VULGAR
        .iter()
        .find(|&&(vn, vd, _)| vn == n && vd == d)
        .map_or_else(|| format!("{n}/{d}"), |&(_, _, s)| s.to_string())
}

// ---------------------------------------------------------------------------
// 12. Specialized Units (`dBm`, `Rankine`, `chain`, `fortnight`, `nibble`, `workdays`, `L/s -> gpm`)
// ---------------------------------------------------------------------------

struct SpecGroup {
    badge: &'static str,
    triggers: &'static [&'static str],
    require_both: bool,
    units: &'static [(&'static [&'static str], f64, &'static str)],
}

const SPEC_GROUPS: &[SpecGroup] = &[
    // Surveying length: `chain` (22 yd), `furlong` (220 yd); base = meters
    SpecGroup {
        badge: "Length",
        triggers: &["chain", "chains", "furlong", "furlongs"],
        require_both: false,
        units: &[
            (&["chain", "chains"], 20.1168, "ch"),
            (&["furlong", "furlongs"], 201.168, "fur"),
            (&["yd", "yard", "yards"], 0.9144, "yd"),
            (&["ft", "foot", "feet"], 0.3048, "ft"),
            (&["m", "meter", "meters"], 1.0, "m"),
            (&["mi", "mile", "miles"], 1609.344, "mi"),
        ],
    },
    // `fortnight` (14 days) and `workday` (8 hours); base = hours
    SpecGroup {
        badge: "Time",
        triggers: &[
            "fortnight",
            "fortnights",
            "workday",
            "workdays",
            "workweek",
            "workweeks",
        ],
        require_both: false,
        units: &[
            (&["h", "hr", "hrs", "hour", "hours"], 1.0, "hours"),
            (&["d", "day", "days"], 24.0, "days"),
            (&["w", "wk", "wks", "week", "weeks"], 168.0, "weeks"),
            (&["fortnight", "fortnights"], 336.0, "fortnights"),
            (&["workday", "workdays"], 8.0, "workdays"),
            (&["workweek", "workweeks"], 40.0, "workweeks"),
        ],
    },
    // `nibble` (4 bits); base = bits
    SpecGroup {
        badge: "Data",
        triggers: &["nibble", "nibbles"],
        require_both: false,
        units: &[
            (&["nibble", "nibbles"], 4.0, "nibbles"),
            (&["b", "bit", "bits"], 1.0, "bit"),
            (&["byte", "bytes"], 8.0, "B"),
        ],
    },
    // Volumetric flow rate: `L/s` <-> `gpm` <-> `L/min` <-> `cfm`; base = L/s
    SpecGroup {
        badge: "Flow Rate",
        triggers: &["l/s", "l/min", "gpm", "cfm"],
        require_both: true,
        units: &[
            (&["l/s"], 1.0, "L/s"),
            (&["l/min"], 1.0 / 60.0, "L/min"),
            (&["gpm"], 0.063_090_196_4, "gpm"),
            (&["cfm"], 0.471_947_443_2, "cfm"),
        ],
    },
];

fn eval_specialized_units(raw: &str, lhs: &str, rhs: &str) -> Option<CalcResult> {
    if !is_possible_specialized_target_or_source(lhs, rhs) {
        return None;
    }
    let (val, src) = parse_qty_unit(lhs)?;

    // dBm <-> Watts / mW (logarithmic power scale: P_W = 10^((dBm - 30) / 10))
    if src == "dbm" {
        let watts = 10.0_f64.powf((val - 30.0) / 10.0);
        let (out, sym) = match_map!(rhs;
            "w" | "watt" | "watts" => (watts, "W"),
            "mw" | "milliwatt" | "milliwatts" => (watts * 1000.0, "mW"),
        )?;
        return finite_unit_card(raw, "dBm", sym, out, sym, true);
    }
    if rhs == "dbm" && matches_words!(src; "w" "watt" "watts" "mw" "milliwatt" "milliwatts") {
        let watts = if src.starts_with("mw") || src.starts_with("milli") {
            val / 1000.0
        } else {
            val
        };
        if watts <= 0.0 || !watts.is_finite() {
            return None;
        }
        let dbm = 10.0 * watts.log10() + 30.0;
        return finite_unit_card(raw, "Power", "dBm", dbm, "dBm", true);
    }

    // Rankine <-> Celsius / Fahrenheit / Kelvin
    if matches_words!(src; "r" "rankine" "°r") || matches_words!(rhs; "r" "rankine" "°r") {
        let kelvin = match_map!(src;
            "r" | "rankine" | "°r" => val * 5.0 / 9.0,
            "c" | "celsius" | "°c" => val + 273.15,
            "f" | "fahrenheit" | "°f" => (val + 459.67) * 5.0 / 9.0,
            "k" | "kelvin" => val,
        )?;
        let (out, sym) = match_map!(rhs;
            "r" | "rankine" | "°r" => (kelvin * 9.0 / 5.0, "°R"),
            "c" | "celsius" | "°c" => (kelvin - 273.15, "°C"),
            "f" | "fahrenheit" | "°f" => (kelvin * 9.0 / 5.0 - 459.67, "°F"),
            "k" | "kelvin" => (kelvin, "K"),
        )?;
        if !out.is_finite() {
            return None;
        }
        let clean = if out.abs() < 1e-9 { 0.0 } else { out };
        return finite_unit_card(raw, "Temperature", sym, clean, sym, true);
    }

    // Linear specialty unit groups (Length, Time, Data, Flow Rate).
    for group in SPEC_GROUPS {
        let triggered = if group.require_both {
            group.triggers.contains(&src) && group.triggers.contains(&rhs)
        } else {
            group.triggers.contains(&src) || group.triggers.contains(&rhs)
        };
        if triggered {
            let &(_, src_factor, _) = group.units.iter().find(|u| u.0.contains(&src))?;
            let &(_, dst_factor, sym) = group.units.iter().find(|u| u.0.contains(&rhs))?;
            let out = (val * src_factor) / dst_factor;
            return finite_unit_card(raw, group.badge, sym, out, sym, true);
        }
    }

    None
}

// ---------------------------------------------------------------------------
// Shared parsing helpers
// ---------------------------------------------------------------------------

#[inline]
fn is_special_unit(u: &str) -> bool {
    matches_words!(u;
        "dbm" "r" "rankine" "°r"
        "chain" "chains" "furlong" "furlongs"
        "fortnight" "fortnights" "workday" "workdays" "workweek" "workweeks"
        "nibble" "nibbles" "l/s" "l/min" "gpm" "cfm"
    )
}

#[inline]
fn is_possible_specialized_target_or_source(lhs: &str, rhs: &str) -> bool {
    if is_special_unit(rhs) {
        return true;
    }
    let tail = lhs
        .rsplit_once(char::is_whitespace)
        .map(|(_, u)| u)
        .unwrap_or_else(|| {
            lhs.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == '-' || c == ',')
        });
    is_special_unit(tail)
}

fn split_connector(s: &str) -> Option<(&str, &str)> {
    for sep in [" to ", " in ", " into ", " as ", " -> "] {
        if let Some((l, r)) = s.rsplit_once(sep) {
            let l = l.trim();
            let r = r.trim();
            if !l.is_empty() && !r.is_empty() {
                return Some((l, r));
            }
        }
    }
    None
}

fn parse_qty_unit(s: &str) -> Option<(f64, &str)> {
    let mut parts = s.split_whitespace();
    let first = parts.next()?;
    match (parts.next(), parts.next()) {
        (None, _) => split_attached_qty(first, true),
        (Some(unit), None) => {
            let v = if first.contains(',') {
                parse_finite_f64(&first.replace(',', ""))?
            } else {
                parse_finite_f64(first)?
            };
            Some((v, unit))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disp(q: &str) -> Option<String> {
        let card = evaluate(q, &CalcContext::default())?;
        match card.payload {
            Payload::Value { display, .. } => Some(display),
            Payload::Error { .. } => None,
        }
    }

    #[test]
    fn unwraps_natural_language_questions() {
        assert_eq!(unwrap_question("what is 15% of 240?"), Some("15% of 240"));
        assert_eq!(
            unwrap_question("How many days until Dec 25?"),
            Some("days until Dec 25")
        );
        assert_eq!(unwrap_question("Convert 10ft in m"), Some("10ft in m"));
        assert_eq!(unwrap_question("2+2"), None);
    }

    #[test]
    fn computes_transfer_time_pace_and_pitch() {
        assert_eq!(
            disp("transfer 1 TB at 100 Mbps").as_deref(),
            Some("22 hours 13 min 20 s")
        );
        assert_eq!(disp("5:00 min/km in km/h").as_deref(), Some("12 km/h"));
        assert!(disp("13:24 min/mile in mph").unwrap().starts_with("4.4776"));
        assert_eq!(disp("10 km/h in min/km").as_deref(), Some("6:00 min/km"));
        assert!(disp("c4 to hz").unwrap().starts_with("261.6255"));
        assert_eq!(disp("a4 to hz").as_deref(), Some("440 Hz"));
        assert_eq!(disp("440 hz to note").as_deref(), Some("A4"));
        assert_eq!(disp("261.63 hz to note").as_deref(), Some("C4"));
    }

    #[test]
    fn computes_chemistry_molar_mass_with_groups_and_hydrates() {
        assert_eq!(
            disp("molar mass of C6H12O6").as_deref(),
            Some("180.156 g/mol")
        );
        assert_eq!(disp("molar mass of H2O").as_deref(), Some("18.015 g/mol"));
        assert_eq!(
            disp("molar mass of Ca(OH)2").as_deref(),
            Some("74.092 g/mol")
        );
        assert_eq!(
            disp("molecular weight of NaCl").as_deref(),
            Some("58.44 g/mol")
        );
    }

    #[test]
    fn computes_physical_constants_css_ppi_aspect_ratio_and_heights() {
        assert_eq!(
            disp("speed of light in km/s").as_deref(),
            Some("299,792.458 km/s")
        );
        assert!(disp("1 astronomical unit / speed of light in minutes")
            .unwrap()
            .starts_with("8.3167"));
        assert_eq!(disp("2rem in px").as_deref(), Some("32px"));
        assert_eq!(disp("32px in rem").as_deref(), Some("2rem"));
        assert_eq!(disp("2 inches in px at 72 ppi").as_deref(), Some("144px"));
        assert_eq!(disp("1920x1080 aspect ratio").as_deref(), Some("16:9"));
        assert_eq!(disp("6'2\" to m").as_deref(), Some("1.8796 m"));
        assert_eq!(disp("6′2″ to m").as_deref(), Some("1.8796 m"));
    }

    #[test]
    fn computes_cooking_text_minor_currency_fractions_and_specialty_units() {
        assert!(disp("1 cup flour in grams").unwrap().starts_with("140.29"));
        assert_eq!(
            disp(r#"first 10 characters of "hello world""#).as_deref(),
            Some("hello worl")
        );
        assert_eq!(disp(r#"length of "hello world""#).as_deref(), Some("11"));
        assert_eq!(disp(r#"words in "one two three""#).as_deref(), Some("3"));
        assert_eq!(disp("$12 in cents").as_deref(), Some("1,200 cents"));
        assert_eq!(disp("£5 in pence").as_deref(), Some("500 pence"));
        assert_eq!(disp("1200 cents in usd").as_deref(), Some("12.00 USD"));
        assert_eq!(disp("1.75 as improper").as_deref(), Some("7/4"));
        assert_eq!(disp("7/4 as mixed").as_deref(), Some("1 ¾"));
        assert_eq!(disp("30 dBm in watts").as_deref(), Some("1 W"));
        assert_eq!(disp("491.67 rankine in celsius").as_deref(), Some("0 °C"));
        assert_eq!(disp("1 chain in yards").as_deref(), Some("22 yd"));
        assert_eq!(disp("1 fortnight in days").as_deref(), Some("14 days"));
        assert_eq!(disp("1 nibble in bits").as_deref(), Some("4 bit"));
        assert_eq!(disp("55h in workdays").as_deref(), Some("6.875 workdays"));
        assert!(disp("1 L/s in gpm").unwrap().starts_with("15.8503"));
    }

    #[test]
    fn rejects_nan_and_infinite_inputs_in_specialty_evaluators() {
        for query in [
            "nan hz to note",
            "inf hz to note",
            "nan:00 min/km in km/h",
            "5:nan min/km in km/h",
            "nan km/h in min/km",
            "transfer nan TB at 100 Mbps",
            "transfer 1 TB at nan Mbps",
            "nan inches in px at 72 ppi",
            "2 inches in px at nan ppi",
        ] {
            assert!(
                disp(query).is_none(),
                "expected None for non-finite query `{query}`"
            );
        }
    }
}
