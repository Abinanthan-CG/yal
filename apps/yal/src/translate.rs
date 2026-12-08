//! Pure-Rust batched screen translation engine backed by WinHTTP (`tc-platform-win`).

use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::{json, Value};
use tc_platform::Settings;

pub const KEY_TRANSLATE_PROVIDER: &str = "translate.provider";
pub const KEY_TRANSLATE_TARGET: &str = "translate.targetLanguage";
pub const KEY_TRANSLATE_OPENAI_URL: &str = "translate.openai.baseUrl";
pub const KEY_TRANSLATE_OPENAI_MODEL: &str = "translate.openai.model";

pub const SECRET_DEEPL_API_KEY: &str = "translate.deepl.apiKey";
pub const SECRET_OPENAI_API_KEY: &str = "translate.openai.apiKey";

pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_OPENAI_MODEL: &str = "gpt-4o-mini";

const TRANSLATE_TIMEOUT_MS: i32 = 20_000;
const GOOGLE_BATCH_MAX_ENCODED_CHARS: usize = 1_600;
const DEEPL_MAX_TEXTS_PER_BATCH: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TranslateProvider {
    #[default]
    GoogleFree,
    DeepL,
    OpenAiCompat,
}

impl TranslateProvider {
    pub fn key(self) -> &'static str {
        match self {
            Self::GoogleFree => "google",
            Self::DeepL => "deepl",
            Self::OpenAiCompat => "openai",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let t = raw.trim();
        if t.eq_ignore_ascii_case("google") || t.eq_ignore_ascii_case("google-free") {
            Some(Self::GoogleFree)
        } else if t.eq_ignore_ascii_case("deepl") {
            Some(Self::DeepL)
        } else if t.eq_ignore_ascii_case("openai") || t.eq_ignore_ascii_case("openai-compat") {
            Some(Self::OpenAiCompat)
        } else {
            None
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::GoogleFree => Self::DeepL,
            Self::DeepL => Self::OpenAiCompat,
            Self::OpenAiCompat => Self::GoogleFree,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::GoogleFree => "Google (Free)",
            Self::DeepL => "DeepL (API)",
            Self::OpenAiCompat => "OpenAI-Compatible",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::GoogleFree => "Google",
            Self::DeepL => "DeepL",
            Self::OpenAiCompat => "OpenAI-Compat",
        }
    }

    pub fn secret_key(self) -> Option<&'static str> {
        match self {
            Self::GoogleFree => None,
            Self::DeepL => Some(SECRET_DEEPL_API_KEY),
            Self::OpenAiCompat => Some(SECRET_OPENAI_API_KEY),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetLanguage {
    pub code: &'static str,
    pub label: &'static str,
    pub deepl_code: &'static str,
}

macro_rules! target_langs {
    ($($code:literal => $label:literal, $deepl:literal;)*) => {
        &[$(TargetLanguage { code: $code, label: $label, deepl_code: $deepl }),*]
    };
}

pub const TARGET_LANGUAGES: &[TargetLanguage] = target_langs! {
    "en" => "English", "EN-US"; "es" => "Spanish", "ES"; "fr" => "French", "FR";
    "de" => "German", "DE"; "ja" => "Japanese", "JA"; "zh-CN" => "Chinese", "ZH-HANS";
    "ta" => "Tamil", "TA"; "hi" => "Hindi", "HI"; "ko" => "Korean", "KO";
    "ar" => "Arabic", "AR"; "pt" => "Portuguese", "PT-BR"; "ru" => "Russian", "RU";
};

pub fn find_target_language(code: &str) -> &'static TargetLanguage {
    let trimmed = code.trim();
    TARGET_LANGUAGES
        .iter()
        .find(|t| t.code.eq_ignore_ascii_case(trimmed))
        .unwrap_or(&TARGET_LANGUAGES[0])
}

pub fn target_language_index(code: &str) -> usize {
    let trimmed = code.trim();
    TARGET_LANGUAGES
        .iter()
        .position(|t| t.code.eq_ignore_ascii_case(trimmed))
        .unwrap_or(0)
}

pub fn configured_provider(settings: &impl Settings) -> TranslateProvider {
    settings
        .get(KEY_TRANSLATE_PROVIDER)
        .and_then(|v| TranslateProvider::parse(&v))
        .unwrap_or(TranslateProvider::GoogleFree)
}

pub fn cycle_provider(settings: &impl Settings) -> TranslateProvider {
    let next = configured_provider(settings).next();
    let _ = settings.set(KEY_TRANSLATE_PROVIDER, next.key());
    next
}

pub fn configured_target_language(settings: &impl Settings) -> &'static TargetLanguage {
    settings
        .get(KEY_TRANSLATE_TARGET)
        .map(|code| find_target_language(&code))
        .unwrap_or(&TARGET_LANGUAGES[0])
}

pub fn set_target_language(settings: &impl Settings, code: &str) -> &'static TargetLanguage {
    let lang = find_target_language(code);
    let _ = settings.set(KEY_TRANSLATE_TARGET, lang.code);
    lang
}

pub fn cycle_target_language(settings: &impl Settings) -> &'static TargetLanguage {
    let cur = configured_target_language(settings);
    let next = &TARGET_LANGUAGES[(target_language_index(cur.code) + 1) % TARGET_LANGUAGES.len()];
    let _ = settings.set(KEY_TRANSLATE_TARGET, next.code);
    next
}

pub fn configured_openai_base_url(settings: &impl Settings) -> String {
    settings
        .get(KEY_TRANSLATE_OPENAI_URL)
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_OPENAI_BASE_URL.to_string())
}

pub fn configured_openai_model(settings: &impl Settings) -> String {
    settings
        .get(KEY_TRANSLATE_OPENAI_MODEL)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_OPENAI_MODEL.to_string())
}

#[derive(Clone)]
pub struct TranslateConfig {
    pub provider: TranslateProvider,
    pub deepl_api_key: Option<String>,
    pub openai_base_url: String,
    pub openai_model: String,
    pub openai_api_key: Option<String>,
}

impl std::fmt::Debug for TranslateConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranslateConfig")
            .field("provider", &self.provider)
            .field(
                "deepl_api_key",
                &self.deepl_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("openai_base_url", &self.openai_base_url)
            .field("openai_model", &self.openai_model)
            .field(
                "openai_api_key",
                &self.openai_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl Drop for TranslateConfig {
    fn drop(&mut self) {
        if let Some(ref mut key) = self.deepl_api_key {
            tc_platform_win::secrets::zeroize_string(key);
        }
        if let Some(ref mut key) = self.openai_api_key {
            tc_platform_win::secrets::zeroize_string(key);
        }
    }
}

impl TranslateConfig {
    pub fn from_settings(settings: &impl Settings) -> Self {
        Self {
            provider: configured_provider(settings),
            deepl_api_key: tc_platform_win::secrets::get_secret(SECRET_DEEPL_API_KEY),
            openai_base_url: configured_openai_base_url(settings),
            openai_model: configured_openai_model(settings),
            openai_api_key: tc_platform_win::secrets::get_secret(SECRET_OPENAI_API_KEY),
        }
    }
}

pub fn translate_blocks(
    blocks: &[String],
    target: &TargetLanguage,
    config: &TranslateConfig,
) -> Result<Vec<String>, String> {
    if blocks.is_empty() {
        return Ok(Vec::new());
    }
    match config.provider {
        TranslateProvider::GoogleFree => translate_google_free_blocks(blocks, target.code),
        TranslateProvider::DeepL => translate_deepl_blocks(blocks, target, config),
        TranslateProvider::OpenAiCompat => translate_openai_blocks(blocks, target, config),
    }
}

fn google_sentinel(idx: usize) -> String {
    format!("[[YAL_{idx}]]")
}

fn translate_google_free_blocks(
    blocks: &[String],
    target_code: &str,
) -> Result<Vec<String>, String> {
    if blocks.len() == 1 {
        return Ok(vec![google_gtx_single(&blocks[0], target_code)?]);
    }
    let mut out = vec![String::new(); blocks.len()];
    let mut start = 0usize;

    while start < blocks.len() {
        let mut end = start;
        let mut payload = String::new();
        let mut encoded_len = 0usize;
        while end < blocks.len() {
            let chunk = format!("{}\n{}\n", google_sentinel(end - start), blocks[end]);
            let chunk_encoded = utf8_percent_encode(&chunk, NON_ALPHANUMERIC)
                .map(str::len)
                .sum::<usize>();
            if end > start && encoded_len + chunk_encoded > GOOGLE_BATCH_MAX_ENCODED_CHARS {
                break;
            }
            payload.push_str(&chunk);
            encoded_len += chunk_encoded;
            end += 1;
        }

        let batch_len = end - start;
        if batch_len == 1 {
            out[start] = google_gtx_single(&blocks[start], target_code)?;
        } else if let Ok(raw_translated) = google_gtx_single(&payload, target_code) {
            let parsed = split_google_sentinel_batch(&raw_translated, batch_len);
            for offset in 0..batch_len {
                out[start + offset] = match parsed.get(offset).and_then(|v| v.as_ref()) {
                    Some(piece) => piece.clone(),
                    None => google_gtx_single(&blocks[start + offset], target_code)?,
                };
            }
        } else {
            for offset in 0..batch_len {
                out[start + offset] = google_gtx_single(&blocks[start + offset], target_code)?;
            }
        }
        start = end;
    }
    Ok(out)
}

fn google_gtx_single(text: &str, target_code: &str) -> Result<String, String> {
    let encoded_q = utf8_percent_encode(text, NON_ALPHANUMERIC);
    let encoded_tl = utf8_percent_encode(target_code, NON_ALPHANUMERIC);
    let url = format!(
        "https://translate.googleapis.com/translate_a/single?client=gtx&sl=auto&tl={encoded_tl}&dt=t&q={encoded_q}"
    );
    let body = tc_platform_win::https_get(&url, TRANSLATE_TIMEOUT_MS)?;
    parse_google_gtx_response(&body)
}

fn parse_google_gtx_response(body: &str) -> Result<String, String> {
    let root: Value =
        serde_json::from_str(body).map_err(|e| format!("invalid Google Translate JSON: {e}"))?;
    let segments = root
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(Value::as_array)
        .ok_or_else(|| "unexpected Google Translate response shape".to_string())?;
    let mut joined = String::new();
    for seg in segments {
        if let Some(piece) = seg
            .as_array()
            .and_then(|a| a.first())
            .and_then(Value::as_str)
        {
            joined.push_str(piece);
        }
    }
    Ok(joined)
}

fn find_sentinel_from(haystack: &str, idx: usize, from: usize) -> Option<(usize, usize)> {
    let slice = haystack.get(from..)?;
    [
        format!("[[YAL_{idx}]]"),
        format!("[[ YAL_{idx} ]]"),
        format!("[[YAL {idx}]]"),
        format!("【【YAL_{idx}】】"),
        format!("【【 YAL_{idx} 】】"),
        format!("［［YAL_{idx}］］"),
        format!("［［ YAL_{idx} ］］"),
    ]
    .into_iter()
    .filter_map(|cand| {
        slice
            .find(&cand)
            .map(|rel| (from + rel, from + rel + cand.len()))
    })
    .min_by_key(|&(start, _)| start)
}

fn split_google_sentinel_batch(translated: &str, count: usize) -> Vec<Option<String>> {
    let mut positions: Vec<Option<(usize, usize)>> = vec![None; count];
    let mut cursor = 0usize;
    for (idx, slot) in positions.iter_mut().enumerate() {
        if let Some((start, end)) = find_sentinel_from(translated, idx, cursor) {
            *slot = Some((start, end));
            cursor = end;
        }
    }

    let mut result = vec![None; count];
    for idx in 0..count {
        let Some((_, body_start)) = positions[idx] else {
            continue;
        };
        let next_start = if idx + 1 < count {
            let Some((ns, _)) = positions[idx + 1] else {
                continue;
            };
            ns
        } else {
            translated.len()
        };
        if next_start >= body_start {
            let piece = translated[body_start..next_start].trim();
            if !piece.is_empty() {
                result[idx] = Some(piece.to_string());
            }
        }
    }
    result
}

fn deepl_endpoint_for_key(api_key: &str) -> &'static str {
    if api_key.trim().ends_with(":fx") {
        "https://api-free.deepl.com/v2/translate"
    } else {
        "https://api.deepl.com/v2/translate"
    }
}

fn translate_deepl_blocks(
    blocks: &[String],
    target: &TargetLanguage,
    config: &TranslateConfig,
) -> Result<Vec<String>, String> {
    let Some(api_key) = config
        .deepl_api_key
        .as_deref()
        .filter(|k| !k.trim().is_empty())
    else {
        return Err("DeepL API key not set (configure in Settings → Screen Translate)".to_string());
    };
    let endpoint = deepl_endpoint_for_key(api_key);
    let auth_header = format!("DeepL-Auth-Key {}", api_key.trim());
    let mut all_out = Vec::with_capacity(blocks.len());
    for chunk in blocks.chunks(DEEPL_MAX_TEXTS_PER_BATCH) {
        let payload = json!({ "text": chunk, "target_lang": target.deepl_code }).to_string();
        let body = tc_platform_win::https_post_json(
            endpoint,
            &[("Authorization", &auth_header)],
            &payload,
            TRANSLATE_TIMEOUT_MS,
        )?;
        all_out.extend(parse_deepl_response(&body, chunk.len())?);
    }
    Ok(all_out)
}

fn parse_deepl_response(body: &str, expected: usize) -> Result<Vec<String>, String> {
    let root: Value = serde_json::from_str(body).map_err(|e| format!("invalid DeepL JSON: {e}"))?;
    let items = root
        .get("translations")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing `translations` array in DeepL response".to_string())?;
    if items.len() != expected {
        return Err(format!(
            "DeepL returned {} items, expected {expected}",
            items.len()
        ));
    }
    items
        .iter()
        .map(|item| {
            item.get("text")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| "DeepL translation entry missing `text`".to_string())
        })
        .collect()
}

fn translate_openai_blocks(
    blocks: &[String],
    target: &TargetLanguage,
    config: &TranslateConfig,
) -> Result<Vec<String>, String> {
    let base = config.openai_base_url.trim().trim_end_matches('/');
    let endpoint = if base.ends_with("/chat/completions") {
        base.to_string()
    } else {
        format!("{base}/chat/completions")
    };

    let system_prompt = format!(
        "You are a precise screen translator. Translate every string in the input JSON array `blocks` into {}. Return ONLY a valid JSON object of the exact form {{\"translations\": [\"...\"]}} with the exact same number of elements and in the exact same order. Preserve code identifiers, numbers, and URLs faithfully.",
        target.label
    );
    let req_body = json!({
        "model": config.openai_model,
        "temperature": 0.1,
        "response_format": { "type": "json_object" },
        "messages": [
            { "role": "system", "content": system_prompt },
            { "role": "user", "content": json!({ "blocks": blocks }).to_string() },
        ],
    })
    .to_string();

    let auth_owned = config
        .openai_api_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(|k| format!("Bearer {k}"));
    if auth_owned.is_none() && !endpoint.starts_with("http://") {
        return Err(
            "OpenAI-compatible API key not set (configure in Settings → Screen Translate)"
                .to_string(),
        );
    }
    let mut headers: Vec<(&str, &str)> = Vec::new();
    if let Some(ref auth) = auth_owned {
        headers.push(("Authorization", auth.as_str()));
    }
    let body =
        tc_platform_win::https_post_json(&endpoint, &headers, &req_body, TRANSLATE_TIMEOUT_MS)?;
    parse_openai_response(&body, blocks.len())
}

fn parse_openai_response(body: &str, expected: usize) -> Result<Vec<String>, String> {
    let root: Value =
        serde_json::from_str(body).map_err(|e| format!("invalid OpenAI-compatible JSON: {e}"))?;
    let content = root
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .ok_or_else(|| "missing choices[0].message.content in response".to_string())?;

    let inner: Value = serde_json::from_str(strip_json_code_fence(content))
        .map_err(|e| format!("model output was not valid JSON: {e}"))?;
    let items = inner
        .get("translations")
        .and_then(Value::as_array)
        .or_else(|| inner.as_array())
        .ok_or_else(|| "model JSON missing `translations` array".to_string())?;
    if items.len() != expected {
        return Err(format!(
            "model returned {} translations, expected {expected}",
            items.len()
        ));
    }
    items
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| "translation array element was not a string".to_string())
        })
        .collect()
}

fn strip_json_code_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest.split_once('\n').map(|(_, tail)| tail).unwrap_or(rest);
        if let Some(body) = after_lang.strip_suffix("```") {
            return body.trim();
        }
    }
    trimmed
}

#[cfg(test)]
mod tests {
    use super::*;
    use tc_platform::fakes::FakeSettings;

    #[test]
    fn google_gtx_response_parser_and_sentinel_split_preserve_alignment() {
        let json = r#"[
            [
                ["[[YAL_0]]\nHello world\n", "[[YAL_0]]\nこんにちは世界\n", null, null, 10],
                ["[[YAL_1]]\nSettings", "[[YAL_1]]\n設定", null, null, 10]
            ],
            null,
            "ja"
        ]"#;
        let parsed = parse_google_gtx_response(json).unwrap();
        let split = split_google_sentinel_batch(&parsed, 2);
        assert_eq!(
            split,
            vec![
                Some("Hello world".to_string()),
                Some("Settings".to_string())
            ]
        );

        let partial =
            split_google_sentinel_batch("[[YAL_0]]\nAlpha\nCorrupted\n[[YAL_2]]\nGamma", 3);
        assert_eq!(partial, vec![None, None, Some("Gamma".to_string())]);

        let fullwidth =
            split_google_sentinel_batch("【【YAL_0】】\nこんにちは\n【【YAL_1】】\n設定", 2);
        assert_eq!(
            fullwidth,
            vec![Some("こんにちは".to_string()), Some("設定".to_string())]
        );
    }

    #[test]
    fn deepl_endpoint_selects_free_vs_pro_and_parses_response() {
        assert_eq!(
            deepl_endpoint_for_key("abc-123:fx"),
            "https://api-free.deepl.com/v2/translate"
        );
        assert_eq!(
            deepl_endpoint_for_key("abc-123-pro"),
            "https://api.deepl.com/v2/translate"
        );

        let body = r#"{"translations":[{"text":"One"},{"text":"Two"}]}"#;
        assert_eq!(
            parse_deepl_response(body, 2).unwrap(),
            vec!["One".to_string(), "Two".to_string()]
        );
        assert!(parse_deepl_response(body, 3).is_err());
    }

    #[test]
    fn openai_compat_parser_strips_code_fences_and_validates_length() {
        let body = r#"{"choices":[{"message":{"content":"```json\n{\"translations\":[\"Hi\",\"Bye\"]}\n```"}}]}"#;
        assert_eq!(
            parse_openai_response(body, 2).unwrap(),
            vec!["Hi".to_string(), "Bye".to_string()]
        );
        assert!(parse_openai_response(body, 1).is_err());
    }

    #[test]
    fn translate_provider_and_target_language_settings_round_trip() {
        let settings = FakeSettings::new();
        assert_eq!(
            configured_provider(&settings),
            TranslateProvider::GoogleFree
        );
        assert_eq!(configured_target_language(&settings).code, "en");

        assert_eq!(cycle_provider(&settings), TranslateProvider::DeepL);
        assert_eq!(cycle_provider(&settings), TranslateProvider::OpenAiCompat);
        assert_eq!(cycle_provider(&settings), TranslateProvider::GoogleFree);

        let next = cycle_target_language(&settings);
        assert_eq!(next.code, "es");
        assert_eq!(configured_target_language(&settings).code, "es");
        assert_eq!(set_target_language(&settings, "ta").label, "Tamil");
    }

    #[test]
    fn translate_config_debug_redacts_api_keys() {
        let deepl_secret = "deepl-super-secret-key-9999:fx";
        let openai_secret = "sk-proj-openai-super-secret-8888";
        let cfg = TranslateConfig {
            provider: TranslateProvider::DeepL,
            deepl_api_key: Some(deepl_secret.to_string()),
            openai_base_url: DEFAULT_OPENAI_BASE_URL.to_string(),
            openai_model: DEFAULT_OPENAI_MODEL.to_string(),
            openai_api_key: Some(openai_secret.to_string()),
        };
        let formatted = format!("{cfg:?}");
        assert!(!formatted.contains(deepl_secret));
        assert!(!formatted.contains(openai_secret));
        assert!(formatted.contains("[REDACTED]"));
    }
}
