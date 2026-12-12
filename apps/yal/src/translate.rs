//! Pure-Rust batched screen translation engine backed by WinHTTP (`tc-platform-win`).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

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
const MAX_CONCURRENT_TRANSLATE_REQUESTS: usize = 4;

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

fn run_bounded_parallel<T, R, F>(items: &[T], max_workers: usize, work: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    if items.is_empty() {
        return Vec::new();
    }
    let worker_count = max_workers.max(1).min(items.len());
    if worker_count == 1 {
        return items.iter().map(work).collect();
    }

    let next_idx = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<R>>> = Mutex::new((0..items.len()).map(|_| None).collect());

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| loop {
                let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                if idx >= items.len() {
                    break;
                }
                let outcome = work(&items[idx]);
                let mut slots = match results.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                slots[idx] = Some(outcome);
            });
        }
    });

    let slots = match results.into_inner() {
        Ok(vec) => vec,
        Err(poisoned) => poisoned.into_inner(),
    };
    slots.into_iter().flatten().collect()
}

fn run_bounded_parallel_try<T, R, F>(
    items: &[T],
    max_workers: usize,
    work: F,
) -> Result<Vec<R>, String>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> Result<R, String> + Sync,
{
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let worker_count = max_workers.max(1).min(items.len());
    if worker_count == 1 {
        return items.iter().map(work).collect();
    }

    let next_idx = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let results: Mutex<Vec<Option<Result<R, String>>>> =
        Mutex::new((0..items.len()).map(|_| None).collect());

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| loop {
                if failed.load(Ordering::Relaxed) {
                    break;
                }
                let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                if idx >= items.len() {
                    break;
                }
                let outcome = work(&items[idx]);
                if outcome.is_err() {
                    failed.store(true, Ordering::Relaxed);
                }
                let mut slots = match results.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                slots[idx] = Some(outcome);
            });
        }
    });

    let slots = match results.into_inner() {
        Ok(vec) => vec,
        Err(poisoned) => poisoned.into_inner(),
    };
    let mut out = Vec::with_capacity(items.len());
    let mut first_err: Option<String> = None;
    for slot in slots {
        match slot {
            Some(Ok(val)) if first_err.is_none() => out.push(val),
            Some(Err(err)) if first_err.is_none() => first_err = Some(err),
            _ => {}
        }
    }
    if let Some(err) = first_err {
        return Err(err);
    }
    if out.len() != items.len() {
        return Err("translation worker did not produce all results".to_string());
    }
    Ok(out)
}

fn google_sentinel(idx: usize) -> String {
    format!("[[YAL_{idx}]]")
}

struct GoogleBatch {
    start: usize,
    len: usize,
    payload: String,
}

fn build_google_batches(blocks: &[String]) -> Vec<GoogleBatch> {
    let mut batches = Vec::new();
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
        batches.push(GoogleBatch {
            start,
            len: end - start,
            payload,
        });
        start = end;
    }
    batches
}

fn translate_google_free_blocks(
    blocks: &[String],
    target_code: &str,
) -> Result<Vec<String>, String> {
    translate_google_free_blocks_with(blocks, target_code, google_gtx_single)
}

fn translate_google_free_blocks_with<F>(
    blocks: &[String],
    target_code: &str,
    translate_single: F,
) -> Result<Vec<String>, String>
where
    F: Fn(&str, &str) -> Result<String, String> + Sync,
{
    if blocks.len() == 1 {
        return Ok(vec![translate_single(&blocks[0], target_code)?]);
    }
    let batches = build_google_batches(blocks);
    let batch_results =
        run_bounded_parallel(&batches, MAX_CONCURRENT_TRANSLATE_REQUESTS, |batch| {
            if batch.len == 1 {
                translate_single(&blocks[batch.start], target_code)
            } else {
                translate_single(&batch.payload, target_code)
            }
        });

    let mut out = vec![String::new(); blocks.len()];
    let mut fallback_indices = Vec::new();

    for (batch, result) in batches.iter().zip(batch_results) {
        if batch.len == 1 {
            out[batch.start] = result?;
        } else if let Ok(raw_translated) = result {
            let parsed = split_google_sentinel_batch(&raw_translated, batch.len);
            for offset in 0..batch.len {
                match parsed.get(offset).and_then(|v| v.as_ref()) {
                    Some(piece) => out[batch.start + offset] = piece.clone(),
                    None => fallback_indices.push(batch.start + offset),
                }
            }
        } else {
            for offset in 0..batch.len {
                fallback_indices.push(batch.start + offset);
            }
        }
    }

    if !fallback_indices.is_empty() {
        let fallback_results = run_bounded_parallel_try(
            &fallback_indices,
            MAX_CONCURRENT_TRANSLATE_REQUESTS,
            |&idx| translate_single(&blocks[idx], target_code),
        )?;
        for (idx, translated) in fallback_indices.into_iter().zip(fallback_results) {
            out[idx] = translated;
        }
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
    translate_deepl_blocks_with(
        blocks,
        target.deepl_code,
        endpoint,
        &auth_header,
        |url, headers, payload| {
            tc_platform_win::https_post_json(url, headers, payload, TRANSLATE_TIMEOUT_MS)
        },
    )
}

fn translate_deepl_blocks_with<F>(
    blocks: &[String],
    target_deepl_code: &str,
    endpoint: &str,
    auth_header: &str,
    post_json: F,
) -> Result<Vec<String>, String>
where
    F: Fn(&str, &[(&str, &str)], &str) -> Result<String, String> + Sync,
{
    let chunks: Vec<&[String]> = blocks.chunks(DEEPL_MAX_TEXTS_PER_BATCH).collect();
    let chunk_results =
        run_bounded_parallel_try(&chunks, MAX_CONCURRENT_TRANSLATE_REQUESTS, |chunk| {
            let payload = json!({ "text": chunk, "target_lang": target_deepl_code }).to_string();
            let body = post_json(endpoint, &[("Authorization", auth_header)], &payload)?;
            parse_deepl_response(&body, chunk.len())
        })?;
    let mut all_out = Vec::with_capacity(blocks.len());
    for translated_chunk in chunk_results {
        all_out.extend(translated_chunk);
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

    fn make_multi_batch_google_blocks(batch_count: usize, blocks_per_batch: usize) -> Vec<String> {
        let mut blocks = Vec::new();
        for b in 0..batch_count {
            for i in 0..blocks_per_batch {
                // ~550 ASCII chars -> ~600+ encoded chars with sentinel, so 2 blocks fit in 1600
                // and 3 blocks spill into the next batch.
                let pad = "x".repeat(520);
                blocks.push(format!("B{b:02}_I{i:02}_{pad}"));
            }
        }
        blocks
    }

    #[test]
    fn google_parallel_preserves_order_across_multi_batch_partial_and_full_fallback() {
        use std::time::Duration;

        // 6 batches of 2 blocks each = 12 blocks.
        let blocks = make_multi_batch_google_blocks(6, 2);
        let batches = build_google_batches(&blocks);
        assert_eq!(batches.len(), 6, "expected 6 pre-computed Google batches");

        // 1. Multi-batch success with inverted completion delays so later batches finish first.
        let ok_res = translate_google_free_blocks_with(&blocks, "en", |text, tl| {
            let batch_num = text
                .find("_I00_")
                .and_then(|pos| text[pos.saturating_sub(2)..pos].parse::<u64>().ok())
                .unwrap_or(0);
            std::thread::sleep(Duration::from_millis((6 - batch_num) * 5));
            let translated = text
                .lines()
                .map(|line| {
                    if line.starts_with("[[YAL_") {
                        line.to_string()
                    } else {
                        format!("{tl}:{line}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(translated)
        })
        .expect("multi-batch success");
        let expected: Vec<String> = blocks.iter().map(|b| format!("en:{b}")).collect();
        assert_eq!(ok_res, expected);

        // 2. Partial sentinel fallback: drop [[YAL_1]] in batch 1 and batch 4.
        let partial_res = translate_google_free_blocks_with(&blocks, "ja", |text, tl| {
            if text.contains("[[YAL_0]]")
                && (text.contains("B01_I00_") || text.contains("B04_I00_"))
            {
                let mut lines = Vec::new();
                for line in text.lines() {
                    if line == "[[YAL_1]]" {
                        lines.push("CORRUPTED_MARKER".to_string());
                    } else if line.starts_with("[[YAL_") {
                        lines.push(line.to_string());
                    } else {
                        lines.push(format!("{tl}:{line}"));
                    }
                }
                return Ok(lines.join("\n"));
            }
            if text.contains("[[YAL_0]]") {
                let lines = text
                    .lines()
                    .map(|line| {
                        if line.starts_with("[[YAL_") {
                            line.to_string()
                        } else {
                            format!("{tl}:{line}")
                        }
                    })
                    .collect::<Vec<_>>();
                Ok(lines.join("\n"))
            } else {
                Ok(format!("{tl}:{text}"))
            }
        })
        .expect("partial sentinel fallback");
        let expected_ja: Vec<String> = blocks.iter().map(|b| format!("ja:{b}")).collect();
        assert_eq!(partial_res, expected_ja);

        // 3. Full batch failure fallback: batch 2 and batch 5 fail, single-block fallbacks succeed.
        let full_fallback_res = translate_google_free_blocks_with(&blocks, "de", |text, tl| {
            if text.contains("[[YAL_0]]")
                && (text.contains("B02_I00_") || text.contains("B05_I00_"))
            {
                return Err("HTTP status 500".to_string());
            }
            if text.contains("[[YAL_0]]") {
                let lines = text
                    .lines()
                    .map(|line| {
                        if line.starts_with("[[YAL_") {
                            line.to_string()
                        } else {
                            format!("{tl}:{line}")
                        }
                    })
                    .collect::<Vec<_>>();
                Ok(lines.join("\n"))
            } else {
                Ok(format!("{tl}:{text}"))
            }
        })
        .expect("full batch failure fallback");
        let expected_de: Vec<String> = blocks.iter().map(|b| format!("de:{b}")).collect();
        assert_eq!(full_fallback_res, expected_de);
    }

    #[test]
    fn deepl_parallel_chunks_preserve_exact_order_and_empty_single_equivalence() {
        use std::time::Duration;

        // 125 blocks -> 3 DeepL chunks (50, 50, 25).
        let blocks: Vec<String> = (0..125).map(|i| format!("block-{i:03}")).collect();
        let translated = translate_deepl_blocks_with(
            &blocks,
            "EN-US",
            "https://api-free.deepl.com/v2/translate",
            "DeepL-Auth-Key test:fx",
            |_url, _headers, payload| {
                let req: Value = serde_json::from_str(payload).expect("valid DeepL request JSON");
                let texts = req["text"].as_array().expect("text array");
                let first = texts[0].as_str().unwrap_or_default();
                let delay_ms = if first == "block-000" {
                    30
                } else if first == "block-050" {
                    15
                } else {
                    0
                };
                std::thread::sleep(Duration::from_millis(delay_ms));
                let items: Vec<Value> = texts
                    .iter()
                    .map(|v| json!({ "text": format!("TR:{}", v.as_str().unwrap_or_default()) }))
                    .collect();
                Ok(json!({ "translations": items }).to_string())
            },
        )
        .expect("3-chunk DeepL translation");

        let expected: Vec<String> = (0..125).map(|i| format!("TR:block-{i:03}")).collect();
        assert_eq!(translated, expected);

        // Empty input equivalence via public translate_blocks.
        let cfg = TranslateConfig {
            provider: TranslateProvider::GoogleFree,
            deepl_api_key: None,
            openai_base_url: DEFAULT_OPENAI_BASE_URL.to_string(),
            openai_model: DEFAULT_OPENAI_MODEL.to_string(),
            openai_api_key: None,
        };
        assert!(translate_blocks(&[], &TARGET_LANGUAGES[0], &cfg)
            .expect("empty blocks")
            .is_empty());

        // Single-block equivalence.
        let single = translate_google_free_blocks_with(&["hello".to_string()], "es", |t, tl| {
            Ok(format!("{tl}:{t}"))
        })
        .expect("single block");
        assert_eq!(single, vec!["es:hello".to_string()]);
    }

    #[test]
    fn concurrency_regression_runs_in_parallel_and_respects_worker_cap() {
        use std::time::Duration;

        // 1. 6-batch Google Free capture: must run in parallel and never exceed cap (4).
        let blocks = make_multi_batch_google_blocks(6, 2);
        let in_flight = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);

        let _ = translate_google_free_blocks_with(&blocks, "en", |text, _| {
            let cur = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(cur, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(40));
            in_flight.fetch_sub(1, Ordering::SeqCst);
            Ok(text.to_string())
        })
        .expect("6-batch Google parallel");

        let google_peak = peak.load(Ordering::SeqCst);
        assert!(
            google_peak >= 2,
            "multi-batch Google translation ran sequentially (peak={google_peak})"
        );
        assert!(
            google_peak <= MAX_CONCURRENT_TRANSLATE_REQUESTS,
            "Google translation exceeded worker cap: peak={google_peak}, cap={MAX_CONCURRENT_TRANSLATE_REQUESTS}"
        );

        // 2. 6-block fallback case: batch fails, all 6 single-block fallbacks run bounded parallel.
        let fb_blocks: Vec<String> = (0..6).map(|i| format!("fb-{i}")).collect();
        let fb_in_flight = AtomicUsize::new(0);
        let fb_peak = AtomicUsize::new(0);
        let fb_res = translate_google_free_blocks_with(&fb_blocks, "en", |text, _| {
            if text.contains("[[YAL_0]]") {
                return Err("batch failed".to_string());
            }
            let cur = fb_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            fb_peak.fetch_max(cur, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(40));
            fb_in_flight.fetch_sub(1, Ordering::SeqCst);
            Ok(format!("ok:{text}"))
        })
        .expect("6-block fallback");
        assert_eq!(fb_res.len(), 6);
        let fallback_peak = fb_peak.load(Ordering::SeqCst);
        assert!(
            fallback_peak >= 2,
            "fallback dispatch ran sequentially (peak={fallback_peak})"
        );
        assert!(
            fallback_peak <= MAX_CONCURRENT_TRANSLATE_REQUESTS,
            "fallback dispatch exceeded worker cap: peak={fallback_peak}"
        );

        // 3. 6-chunk DeepL capture (260 blocks): must run parallel and never exceed cap (4).
        let deepl_blocks: Vec<String> = (0..260).map(|i| format!("d-{i}")).collect();
        let dl_in_flight = AtomicUsize::new(0);
        let dl_peak = AtomicUsize::new(0);
        let dl_res = translate_deepl_blocks_with(
            &deepl_blocks,
            "EN-US",
            "https://api-free.deepl.com/v2/translate",
            "DeepL-Auth-Key k:fx",
            |_url, _headers, payload| {
                let cur = dl_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                dl_peak.fetch_max(cur, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(40));
                dl_in_flight.fetch_sub(1, Ordering::SeqCst);
                let req: Value = serde_json::from_str(payload).expect("valid json");
                let items: Vec<Value> = req["text"]
                    .as_array()
                    .expect("text array")
                    .iter()
                    .map(|v| json!({ "text": v.as_str().unwrap_or_default() }))
                    .collect();
                Ok(json!({ "translations": items }).to_string())
            },
        )
        .expect("6-chunk DeepL");
        assert_eq!(dl_res.len(), 260);
        let deepl_peak = dl_peak.load(Ordering::SeqCst);
        assert!(
            deepl_peak >= 2,
            "multi-chunk DeepL ran sequentially (peak={deepl_peak})"
        );
        assert!(
            deepl_peak <= MAX_CONCURRENT_TRANSLATE_REQUESTS,
            "DeepL exceeded worker cap: peak={deepl_peak}"
        );
    }

    #[test]
    fn loopback_80ms_delay_parallel_dispatch_beats_sequential_and_reuses_connections() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        fn read_request(stream: &mut TcpStream, stop: &AtomicBool) -> Option<(String, String)> {
            use std::io::ErrorKind;

            let mut buf = Vec::new();
            let mut chunk = [0u8; 2048];
            let header_end = loop {
                if stop.load(Ordering::Relaxed) {
                    return None;
                }
                match stream.read(&mut chunk) {
                    Ok(0) => return None,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    }
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                        continue;
                    }
                    Err(_) => return None,
                }
            };
            let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
            let path = head
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            let content_length = head
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    if k.eq_ignore_ascii_case("content-length") {
                        v.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            let mut body = buf[header_end..].to_vec();
            while body.len() < content_length {
                let to_read = (content_length - body.len()).min(chunk.len());
                match stream.read(&mut chunk[..to_read]) {
                    Ok(0) => break,
                    Ok(n) => body.extend_from_slice(&chunk[..n]),
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                        if stop.load(Ordering::Relaxed) {
                            return None;
                        }
                    }
                    Err(_) => break,
                }
            }
            Some((path, String::from_utf8_lossy(&body).into_owned()))
        }

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback bench server");
        let addr = listener.local_addr().expect("local addr");
        let stop = Arc::new(AtomicBool::new(false));
        let tcp_connections = Arc::new(AtomicUsize::new(0));
        let stop_srv = Arc::clone(&stop);
        let conn_srv = Arc::clone(&tcp_connections);

        let server = std::thread::spawn(move || {
            let mut workers = Vec::new();
            while let Ok((mut stream, _)) = listener.accept() {
                if stop_srv.load(Ordering::Relaxed) {
                    break;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
                conn_srv.fetch_add(1, Ordering::Relaxed);
                let stop_worker = Arc::clone(&stop_srv);
                workers.push(std::thread::spawn(move || {
                    while let Some((path, body)) = read_request(&mut stream, &stop_worker) {
                        std::thread::sleep(Duration::from_millis(80));
                        let (status, resp_body) = if path.starts_with("/deepl") {
                            let req: Value =
                                serde_json::from_str(&body).unwrap_or_else(|_| json!({}));
                            let items: Vec<Value> = req["text"]
                                .as_array()
                                .cloned()
                                .unwrap_or_default()
                                .into_iter()
                                .map(|v| {
                                    json!({ "text": format!("DL:{}", v.as_str().unwrap_or_default()) })
                                })
                                .collect();
                            ("200 OK", json!({ "translations": items }).to_string())
                        } else if path.starts_with("/google-fail-batch") {
                            let q = path.split_once("?q=").map(|(_, q)| q).unwrap_or("");
                            let decoded = percent_encoding::percent_decode_str(q)
                                .decode_utf8_lossy()
                                .into_owned();
                            if decoded.contains("[[YAL_0]]") {
                                ("500 Internal Server Error", "fail".to_string())
                            } else {
                                ("200 OK", json!([[[format!("G:{decoded}"), decoded]]]).to_string())
                            }
                        } else {
                            let q = path.split_once("?q=").map(|(_, q)| q).unwrap_or("");
                            let decoded = percent_encoding::percent_decode_str(q)
                                .decode_utf8_lossy()
                                .into_owned();
                            ("200 OK", json!([[[decoded, decoded]]]).to_string())
                        };
                        let resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                            resp_body.len(),
                            resp_body
                        );
                        if stream.write_all(resp.as_bytes()).is_err() {
                            break;
                        }
                    }
                }));
            }
            for worker in workers {
                let _ = worker.join();
            }
        });

        // 1. 6-batch Google capture: sequential would take >= 480ms, 4-worker parallel takes ~160ms.
        let google_blocks = make_multi_batch_google_blocks(6, 2);
        let t0 = Instant::now();
        let google_out = translate_google_free_blocks_with(&google_blocks, "en", |text, _| {
            let encoded = utf8_percent_encode(text, NON_ALPHANUMERIC);
            let url = format!("http://{addr}/google?q={encoded}");
            let body = tc_platform_win::https_get(&url, 5_000)?;
            parse_google_gtx_response(&body)
        })
        .expect("loopback 6-batch Google");
        let google_ms = t0.elapsed().as_millis();
        assert_eq!(google_out, google_blocks);
        assert!(
            google_ms < 420,
            "6-batch Google parallel took {google_ms}ms (expected well below 480ms sequential floor)"
        );

        // 2. 4-block fallback case: 1 failed batch (80ms) + 4 parallel fallbacks (80ms) ~= 160ms vs 400ms sequential.
        let fb_blocks: Vec<String> = (0..4).map(|i| format!("fb_block_{i}")).collect();
        let t1 = Instant::now();
        let fb_out = translate_google_free_blocks_with(&fb_blocks, "en", |text, _| {
            let encoded = utf8_percent_encode(text, NON_ALPHANUMERIC);
            let url = format!("http://{addr}/google-fail-batch?q={encoded}");
            let body = tc_platform_win::https_get(&url, 5_000)?;
            parse_google_gtx_response(&body)
        })
        .expect("loopback 4-block fallback");
        let fb_ms = t1.elapsed().as_millis();
        let expected_fb: Vec<String> = fb_blocks.iter().map(|b| format!("G:{b}")).collect();
        assert_eq!(fb_out, expected_fb);
        assert!(
            fb_ms < 340,
            "4-block fallback took {fb_ms}ms (expected well below 400ms sequential floor)"
        );

        // 3. 3-chunk DeepL capture (125 blocks): 3 parallel chunks ~= 80ms vs 240ms sequential.
        let deepl_blocks: Vec<String> = (0..125).map(|i| format!("dl_{i}")).collect();
        let deepl_url = format!("http://{addr}/deepl");
        let t2 = Instant::now();
        let deepl_out = translate_deepl_blocks_with(
            &deepl_blocks,
            "EN-US",
            &deepl_url,
            "DeepL-Auth-Key bench:fx",
            |url, headers, payload| tc_platform_win::https_post_json(url, headers, payload, 5_000),
        )
        .expect("loopback 3-chunk DeepL");
        let deepl_ms = t2.elapsed().as_millis();
        let expected_dl: Vec<String> = deepl_blocks.iter().map(|b| format!("DL:{b}")).collect();
        assert_eq!(deepl_out, expected_dl);
        assert!(
            deepl_ms < 200,
            "3-chunk DeepL took {deepl_ms}ms (expected well below 240ms sequential floor)"
        );

        stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(addr);
        let _ = server.join();

        // Total requests across all 3 scenarios: 6 + 5 + 3 = 14 requests.
        // With connection pooling across up to 4 concurrent workers, TCP connections stay well below 14.
        let accepted = tcp_connections.load(Ordering::Relaxed);
        assert!(
            accepted < 14,
            "expected pooled TCP connections across 14 loopback requests, got {accepted}"
        );
    }
}
