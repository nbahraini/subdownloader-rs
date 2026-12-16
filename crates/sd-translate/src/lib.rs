//! Free subtitle translation: MyMemory and LibreTranslate providers, with
//! formatting-tag masking, marker-verified chunking, a per-text disk cache
//! and glossary post-replacement.
//!
//! [`translate_texts`] is the entry point. It masks tags such as `<i>` and
//! `{\an8}` as `[[0]]`-style placeholders before sending text to a
//! provider, groups consecutive uncached cues into chunks under the
//! provider's per-request limit using `[[#n]]` numbered markers (verifying
//! marker count and order in the reply, falling back to per-cue requests
//! on mismatch), and restores tags afterwards.
//!
//! Cache: when [`TranslateOptions::cache_dir`] is set, translations are
//! stored in `translation-cache.json` in that directory, keyed by
//! `md5(provider_id|source|target|text)` (source/target after provider
//! code mapping). Cached values are the raw provider output with tags
//! restored but *before* glossary replacement, so changing the glossary
//! takes effect even for cached cues. A corrupt cache file is ignored.

use md5::{Digest, Md5};
use sd_core::ProxyConfig;
use sd_subtitle::Subtitle;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslateOutcome {
    pub texts: Vec<String>,
    /// Characters actually sent to the provider (request payloads,
    /// including chunk markers; cached and empty cues send nothing).
    pub chars_used: usize,
    /// Cues resolved from the cache (disk cache or earlier in this run).
    pub from_cache: usize,
    pub provider: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslateFailure {
    pub message: String,
    /// One entry per input text: `Some` for cues completed before the
    /// failure/cancellation, `None` for the rest.
    pub partial: Vec<Option<String>>,
}

impl std::fmt::Display for TranslateFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for TranslateFailure {}

#[derive(Debug, Clone)]
pub struct TranslateOptions {
    pub cache_dir: Option<PathBuf>,
    /// `(find, replace)` pairs applied to each translation after tag
    /// restoration (simple case-sensitive replacement).
    pub glossary: Vec<(String, String)>,
    /// Checked between provider requests; setting it aborts with a
    /// [`TranslateFailure`] carrying the partial results.
    pub cancel: Arc<AtomicBool>,
}

impl Default for TranslateOptions {
    fn default() -> Self {
        TranslateOptions {
            cache_dir: None,
            glossary: Vec::new(),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

pub trait TranslationProvider: Send + Sync {
    fn id(&self) -> &str;
    fn name(&self) -> &str;
    fn supports_auto(&self) -> bool;
    /// Maximum size of one request payload. Interpreted as characters,
    /// unless [`Self::limit_is_bytes`] returns true.
    fn max_chars_per_request(&self) -> usize;
    /// True when the per-request limit is in *bytes* rather than
    /// characters (MyMemory's query limit is byte-based, which matters
    /// for Persian/Arabic text at 2 bytes per character). Chunking then
    /// measures payloads in bytes.
    fn limit_is_bytes(&self) -> bool {
        false
    }
    fn translate_chunk(&self, text: &str, source: &str, target: &str) -> Result<String, String>;
    fn detect(&self, _text: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
}

// ------------------------------------------------------------------ providers

fn http_client(proxy: &ProxyConfig) -> Result<reqwest::blocking::Client, String> {
    sd_net::build_client(proxy, &sd_core::user_agent(), Duration::from_secs(30))
}

fn snippet(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.chars().count() > 200 {
        format!("{}…", trimmed.chars().take(200).collect::<String>())
    } else {
        trimmed.to_string()
    }
}

/// MyMemory free translation API. The anonymous quota is small; supplying
/// an email address (`de` parameter) raises the daily allowance. The
/// per-request limit is 450 *bytes* of query text.
#[derive(Debug, Clone, Default)]
pub struct MyMemoryProvider {
    pub email: Option<String>,
    /// Proxy settings for every request (from the app config).
    pub proxy: ProxyConfig,
}

impl MyMemoryProvider {
    pub fn new(email: Option<String>, proxy: ProxyConfig) -> Self {
        MyMemoryProvider { email, proxy }
    }
}

impl TranslationProvider for MyMemoryProvider {
    fn id(&self) -> &str {
        "mymemory"
    }
    fn name(&self) -> &str {
        "MyMemory"
    }
    fn supports_auto(&self) -> bool {
        false
    }
    fn max_chars_per_request(&self) -> usize {
        450
    }
    fn limit_is_bytes(&self) -> bool {
        true
    }

    fn translate_chunk(&self, text: &str, source: &str, target: &str) -> Result<String, String> {
        if source.eq_ignore_ascii_case("auto") {
            return Err(
                "MyMemory needs an explicit source language (auto-detect is not supported)"
                    .to_string(),
            );
        }
        let mut params: Vec<(&str, String)> = vec![
            ("q", text.to_string()),
            ("langpair", format!("{source}|{target}")),
        ];
        if let Some(email) = self
            .email
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            params.push(("de", email.to_string()));
        }
        let response = http_client(&self.proxy)?
            .get("https://api.mymemory.translated.net/get")
            .query(&params)
            .send()
            .map_err(|e| format!("MyMemory request failed: {e}"))?;
        let status = response.status();
        let body = response
            .text()
            .map_err(|e| format!("MyMemory response could not be read: {e}"))?;
        match parse_mymemory_response(&body) {
            Ok(translated) if status.is_success() => Ok(translated),
            Ok(_) => Err(format!("MyMemory HTTP {status}: {}", snippet(&body))),
            Err(message) => {
                // Quota / invalid-pair messages from the JSON body are more
                // useful than the bare HTTP status.
                if status.is_success() || !message.starts_with("invalid") {
                    Err(message)
                } else {
                    Err(format!("MyMemory HTTP {status}: {}", snippet(&body)))
                }
            }
        }
    }
}

/// Parse a MyMemory `/get` JSON response. Public for testability.
pub fn parse_mymemory_response(body: &str) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("invalid MyMemory response: {e}"))?;
    let status = value
        .get("responseStatus")
        .and_then(|s| {
            s.as_i64()
                .or_else(|| s.as_str().and_then(|t| t.trim().parse::<i64>().ok()))
        })
        .unwrap_or(0);
    let translated = value
        .get("responseData")
        .and_then(|d| d.get("translatedText"))
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let quota_finished = value
        .get("quotaFinished")
        .and_then(|q| q.as_bool())
        .unwrap_or(false);
    let details = value
        .get("responseDetails")
        .and_then(|d| d.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let upper = translated.to_ascii_uppercase();
    if quota_finished
        || upper.contains("YOU USED ALL AVAILABLE FREE TRANSLATIONS")
        || upper.contains("QUERY LENGTH LIMIT")
        || upper.contains("NO QUERY SPECIFIED")
    {
        return Err(
            "MyMemory free quota is used up for today; try again later, add an email address, or use another provider"
                .to_string(),
        );
    }
    if status != 200 {
        let detail = if !details.is_empty() {
            details
        } else if !translated.is_empty() {
            translated
        } else {
            "no detail given".to_string()
        };
        return Err(format!("MyMemory error (status {status}): {detail}"));
    }
    if translated.is_empty() {
        return Err("MyMemory returned an empty translation".to_string());
    }
    Ok(translated)
}

/// LibreTranslate provider; `endpoint` is the base URL of a (possibly
/// self-hosted) LibreTranslate instance, e.g. `https://libretranslate.de`.
#[derive(Debug, Clone)]
pub struct LibreTranslateProvider {
    pub endpoint: String,
    pub api_key: Option<String>,
    /// Proxy settings for every request (from the app config). Note the
    /// default bypass list keeps a local LibreTranslate instance direct.
    pub proxy: ProxyConfig,
}

impl LibreTranslateProvider {
    pub fn new(endpoint: impl Into<String>, api_key: Option<String>, proxy: ProxyConfig) -> Self {
        LibreTranslateProvider {
            endpoint: endpoint.into().trim_end_matches('/').to_string(),
            api_key,
            proxy,
        }
    }

    fn base(&self) -> &str {
        self.endpoint.trim_end_matches('/')
    }

    fn post_json(&self, path: &str, payload: serde_json::Value) -> Result<String, String> {
        let url = format!("{}{path}", self.base());
        let response = http_client(&self.proxy)?
            .post(&url)
            .json(&payload)
            .send()
            .map_err(|e| format!("LibreTranslate request to {} failed: {e}", self.base()))?;
        let status = response.status();
        let body = response
            .text()
            .map_err(|e| format!("LibreTranslate response could not be read: {e}"))?;
        if status.is_success() {
            Ok(body)
        } else if let Ok(value) = serde_json::from_str::<serde_json::Value>(&body) {
            if let Some(error) = value.get("error").and_then(|e| e.as_str()) {
                return Err(format!("LibreTranslate error: {error}"));
            }
            Err(format!(
                "LibreTranslate HTTP {status} from {}: {}",
                self.base(),
                snippet(&body)
            ))
        } else {
            Err(format!(
                "LibreTranslate HTTP {status} from {}: {}",
                self.base(),
                snippet(&body)
            ))
        }
    }
}

impl TranslationProvider for LibreTranslateProvider {
    fn id(&self) -> &str {
        "libretranslate"
    }
    fn name(&self) -> &str {
        "LibreTranslate"
    }
    fn supports_auto(&self) -> bool {
        true
    }
    fn max_chars_per_request(&self) -> usize {
        1800
    }

    fn translate_chunk(&self, text: &str, source: &str, target: &str) -> Result<String, String> {
        let mut payload = serde_json::json!({
            "q": text,
            "source": source,
            "target": target,
            "format": "text",
        });
        if let Some(key) = self
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            payload["api_key"] = serde_json::Value::String(key.to_string());
        }
        let body = self.post_json("/translate", payload)?;
        parse_libre_response(&body)
    }

    fn detect(&self, text: &str) -> Result<Option<String>, String> {
        let mut payload = serde_json::json!({ "q": text });
        if let Some(key) = self
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            payload["api_key"] = serde_json::Value::String(key.to_string());
        }
        let body = self.post_json("/detect", payload)?;
        parse_libre_detect_response(&body)
    }
}

/// Parse a LibreTranslate `/translate` JSON response. Public for
/// testability.
pub fn parse_libre_response(body: &str) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("invalid LibreTranslate response: {e}"))?;
    if let Some(error) = value.get("error").and_then(|e| e.as_str()) {
        return Err(format!("LibreTranslate error: {error}"));
    }
    match value.get("translatedText") {
        Some(serde_json::Value::String(text)) if !text.trim().is_empty() => {
            Ok(text.trim().to_string())
        }
        Some(serde_json::Value::Array(items)) => {
            let parts: Vec<&str> = items.iter().filter_map(|i| i.as_str()).collect();
            if parts.is_empty() {
                Err("LibreTranslate returned an empty translation".to_string())
            } else {
                Ok(parts.join("\n"))
            }
        }
        _ => Err("LibreTranslate returned an empty translation".to_string()),
    }
}

/// Parse a LibreTranslate `/detect` JSON response. Public for testability.
pub fn parse_libre_detect_response(body: &str) -> Result<Option<String>, String> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("invalid LibreTranslate response: {e}"))?;
    if let Some(error) = value.get("error").and_then(|e| e.as_str()) {
        return Err(format!("LibreTranslate error: {error}"));
    }
    Ok(value
        .as_array()
        .and_then(|items| items.first())
        .and_then(|first| first.get("language"))
        .and_then(|lang| lang.as_str())
        .map(|lang| lang.to_string()))
}

/// Public LibreTranslate mirrors verified live (see the `smoke` example).
/// Only instances that actually answered with a translation are listed.
///
/// Checked 2026-12-16: `libretranslate.de` now redirects to
/// `de.libretranslate.com`, which requires an API key;
/// `translate.argosopentech.com` returned an empty reply and
/// `lt.vern.cc` timed out. No key-free mirror verified, so this is empty:
/// the GUI should let users supply their own endpoint/API key.
pub const LIBRE_MIRRORS: &[&str] = &[];

// ------------------------------------------------------------- language codes

/// Map a SubDownloader language code to the code a provider expects.
/// Permissive: most codes pass through lowercased; `None` is returned for
/// empty/malformed codes and for `auto` on providers without auto-detect.
pub fn provider_code(provider_id: &str, sd_code: &str) -> Option<String> {
    let code = sd_code.trim().to_ascii_lowercase().replace('_', "-");
    if code.is_empty() || !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    if code == "auto" {
        return match provider_id {
            "libretranslate" => Some("auto".to_string()),
            _ => None,
        };
    }
    let mapped = match provider_id {
        "libretranslate" => match code.as_str() {
            "pt-br" | "pt-pt" => "pt",
            "zh-cn" | "zh-hans" | "zh" => "zh",
            "zh-tw" | "zh-hant" => "zt",
            "en-us" | "en-gb" => "en",
            "es-419" | "es-es" => "es",
            "fr-ca" | "fr-fr" => "fr",
            "no" | "nn" => "nb",
            "iw" => "he",
            "in" => "id",
            "fil" => "tl",
            other => other,
        },
        "mymemory" => match code.as_str() {
            "zh" => "zh-cn",
            "iw" => "he",
            "in" => "id",
            other => other,
        },
        _ => code.as_str(),
    };
    Some(mapped.to_string())
}

// ---------------------------------------------------------------- tag masking

/// Replace formatting tags (`<i>`, `</font>`, `<font color=...>`,
/// `{\an8}`) with `[[0]]`, `[[1]]`, … placeholders. Returns the masked
/// text and the tags in placeholder order.
pub fn mask_tags(text: &str) -> (String, Vec<String>) {
    let mut tags: Vec<String> = Vec::new();
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < text.len() {
        let rest = &text[i..];
        let tag_len = if rest.starts_with("{\\") {
            rest.find('}').map(|end| end + 1)
        } else if rest.starts_with('<') {
            // Only treat as a tag when it looks like one (<i>, </b>,
            // <font ...>), not a stray "<" in dialogue.
            let inner = &rest[1..];
            let inner = inner.strip_prefix('/').unwrap_or(inner);
            if inner
                .chars()
                .next()
                .map(|c| c.is_ascii_alphabetic())
                .unwrap_or(false)
            {
                rest.find('>')
                    .filter(|end| !rest[..*end].contains('\n'))
                    .map(|end| end + 1)
            } else {
                None
            }
        } else {
            None
        };
        match tag_len {
            Some(len) => {
                out.push_str(&format!("[[{}]]", tags.len()));
                tags.push(rest[..len].to_string());
                i += len;
            }
            None => {
                let ch_len = rest.chars().next().map(|c| c.len_utf8()).unwrap_or(1);
                out.push_str(&rest[..ch_len]);
                i += ch_len;
            }
        }
        let _ = bytes;
    }
    (out, tags)
}

/// Put tags masked by [`mask_tags`] back. Tolerates providers inserting
/// spaces inside placeholders (`[[ 0 ]]`) and full-width brackets.
pub fn restore_tags(text: &str, tags: &[String]) -> String {
    if tags.is_empty() {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < chars.len() {
        if let Some((index, consumed)) = parse_placeholder(&chars[i..]) {
            if let Some(tag) = tags.get(index) {
                out.push_str(tag);
                i += consumed;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Parse `[[12]]` / `[[ 12 ]]` / `［［12］］` at the start of `chars`.
/// Returns the placeholder index and chars consumed.
fn parse_placeholder(chars: &[char]) -> Option<(usize, usize)> {
    let open = |c: char| c == '[' || c == '［';
    let close = |c: char| c == ']' || c == '］';
    if chars.len() < 5 || !open(chars[0]) || !open(chars[1]) {
        return None;
    }
    let mut i = 2usize;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    let digit_start = i;
    while i < chars.len() && chars[i].is_ascii_digit() {
        i += 1;
    }
    if i == digit_start {
        return None;
    }
    let index: usize = chars[digit_start..i]
        .iter()
        .collect::<String>()
        .parse()
        .ok()?;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    if i + 1 < chars.len() && close(chars[i]) && close(chars[i + 1]) {
        Some((index, i + 2))
    } else {
        None
    }
}

// ------------------------------------------------------------------ translating

fn cache_key(provider_id: &str, source: &str, target: &str, text: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(format!("{provider_id}|{source}|{target}|{text}").as_bytes());
    format!("{:x}", hasher.finalize())
}

fn load_cache(dir: &Option<PathBuf>) -> HashMap<String, String> {
    let Some(dir) = dir else {
        return HashMap::new();
    };
    let path = dir.join("translation-cache.json");
    let Ok(body) = std::fs::read_to_string(&path) else {
        return HashMap::new();
    };
    serde_json::from_str(&body).unwrap_or_default()
}

fn save_cache(dir: &Option<PathBuf>, cache: &HashMap<String, String>) {
    let Some(dir) = dir else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    if let Ok(body) = serde_json::to_string(cache) {
        // Cache write failures must not fail a completed translation.
        let _ = std::fs::write(dir.join("translation-cache.json"), body);
    }
}

fn apply_glossary(text: &str, glossary: &[(String, String)]) -> String {
    let mut out = text.to_string();
    for (find, repl) in glossary {
        if !find.is_empty() {
            out = out.replace(find.as_str(), repl.as_str());
        }
    }
    out
}

fn payload_len(text: &str, bytes: bool) -> usize {
    if bytes {
        text.len()
    } else {
        text.chars().count()
    }
}

struct Engine<'a> {
    provider: &'a dyn TranslationProvider,
    source: String,
    target: String,
    opts: &'a TranslateOptions,
    chars_used: usize,
}

impl Engine<'_> {
    fn cancelled(&self) -> bool {
        self.opts.cancel.load(Ordering::Relaxed)
    }

    /// Send one payload, counting its characters. Checks cancellation
    /// first; `Err("cancelled…")` distinguishes cancellation.
    fn send(&mut self, payload: &str) -> Result<String, String> {
        if self.cancelled() {
            return Err("translation cancelled".to_string());
        }
        self.chars_used += payload.chars().count();
        self.provider
            .translate_chunk(payload, &self.source, &self.target)
    }

    /// Translate one masked cue, splitting it into segments when it alone
    /// exceeds the provider limit. Whitespace around segments is kept.
    fn translate_masked_single(&mut self, masked: &str) -> Result<String, String> {
        let limit = self.provider.max_chars_per_request().max(1);
        let bytes = self.provider.limit_is_bytes();
        if payload_len(masked, bytes) <= limit {
            return self.send(masked);
        }
        let mut out = String::new();
        for segment in split_segments(masked, limit, bytes) {
            let leading_len = segment.len() - segment.trim_start().len();
            let trailing_len = segment.len() - segment.trim_end().len();
            let core = segment.trim();
            if core.is_empty() {
                out.push_str(&segment);
                continue;
            }
            out.push_str(&segment[..leading_len]);
            out.push_str(self.send(core)?.trim());
            out.push_str(&segment[segment.len() - trailing_len..]);
        }
        Ok(out)
    }
}

/// Split text into segments of at most `limit` (chars or bytes), preferring
/// whitespace boundaries; over-long words are hard-split on char bounds.
fn split_segments(text: &str, limit: usize, bytes: bool) -> Vec<String> {
    // Tokenise into alternating word / whitespace runs.
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_is_space: Option<bool> = None;
    for ch in text.chars() {
        let is_space = ch.is_whitespace();
        if current_is_space == Some(is_space) {
            current.push(ch);
        } else {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            current.push(ch);
            current_is_space = Some(is_space);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }

    let mut segments: Vec<String> = Vec::new();
    let mut segment = String::new();
    for token in tokens {
        if payload_len(&token, bytes) > limit {
            if !segment.is_empty() {
                segments.push(std::mem::take(&mut segment));
            }
            // Hard-split the over-long token.
            let mut piece = String::new();
            for ch in token.chars() {
                if payload_len(&piece, bytes) + payload_len(&ch.to_string(), bytes) > limit
                    && !piece.is_empty()
                {
                    segments.push(std::mem::take(&mut piece));
                }
                piece.push(ch);
            }
            segment = piece;
            continue;
        }
        if payload_len(&segment, bytes) + payload_len(&token, bytes) > limit && !segment.is_empty()
        {
            segments.push(std::mem::take(&mut segment));
        }
        segment.push_str(&token);
    }
    if !segment.is_empty() {
        segments.push(segment);
    }
    segments
}

/// Build a marker payload for a chunk of masked texts:
/// `[[#1]]\ntext\n[[#2]]\ntext…`
fn chunk_payload(masked_texts: &[String]) -> String {
    masked_texts
        .iter()
        .enumerate()
        .map(|(i, text)| format!("[[#{}]]\n{}", i + 1, text))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Extract per-cue texts from a marker payload reply. Returns `None` when
/// the markers are missing, duplicated, out of order, or a segment is
/// empty — the caller then falls back to per-cue requests.
fn parse_chunk_reply(reply: &str, expected: usize) -> Option<Vec<String>> {
    let chars: Vec<char> = reply.chars().collect();
    let mut markers: Vec<(usize, usize, usize)> = Vec::new(); // (number, start, end)
    let mut i = 0usize;
    while i < chars.len() {
        if let Some((number, consumed)) = parse_marker(&chars[i..]) {
            markers.push((number, i, i + consumed));
            i += consumed;
        } else {
            i += 1;
        }
    }
    if markers.len() != expected {
        return None;
    }
    for (idx, (number, _, _)) in markers.iter().enumerate() {
        if *number != idx + 1 {
            return None;
        }
    }
    // Nothing but whitespace may precede the first marker.
    if chars[..markers[0].1].iter().any(|c| !c.is_whitespace()) {
        return None;
    }
    let mut parts = Vec::with_capacity(expected);
    for (idx, (_, _, end)) in markers.iter().enumerate() {
        let seg_end = markers.get(idx + 1).map(|m| m.1).unwrap_or(chars.len());
        let segment: String = chars[*end..seg_end].iter().collect();
        let segment = segment.trim().to_string();
        if segment.is_empty() {
            return None;
        }
        parts.push(segment);
    }
    Some(parts)
}

/// Parse `[[#12]]` (spaces tolerated) at the start of `chars`.
fn parse_marker(chars: &[char]) -> Option<(usize, usize)> {
    let open = |c: char| c == '[' || c == '［';
    let close = |c: char| c == ']' || c == '］';
    if chars.len() < 6 || !open(chars[0]) || !open(chars[1]) {
        return None;
    }
    let mut i = 2usize;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    if i >= chars.len() || chars[i] != '#' {
        return None;
    }
    i += 1;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    let digit_start = i;
    while i < chars.len() && chars[i].is_ascii_digit() {
        i += 1;
    }
    if i == digit_start {
        return None;
    }
    let number: usize = chars[digit_start..i]
        .iter()
        .collect::<String>()
        .parse()
        .ok()?;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    if i + 1 < chars.len() && close(chars[i]) && close(chars[i + 1]) {
        Some((number, i + 2))
    } else {
        None
    }
}

/// Translate cue texts from `source` to `target` (SubDownloader language
/// codes, or `"auto"` for source when the provider supports it).
///
/// Empty cues pass through unchanged; cached cues send nothing; the rest
/// are grouped into marker chunks under the provider limit (see crate
/// docs). `progress(done, total)` is called after each cue is resolved.
/// On provider error or cancellation, returns [`TranslateFailure`] with
/// the cues completed so far in `partial` (completed work is still
/// written to the cache).
pub fn translate_texts(
    provider: &dyn TranslationProvider,
    texts: &[String],
    source: &str,
    target: &str,
    opts: &TranslateOptions,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<TranslateOutcome, TranslateFailure> {
    let total = texts.len();
    let fail =
        |message: String, partial: Vec<Option<String>>| TranslateFailure { message, partial };
    // Resolve provider language codes up front.
    let source_code = if source.eq_ignore_ascii_case("auto") {
        if provider.supports_auto() {
            "auto".to_string()
        } else {
            return Err(fail(
                format!(
                    "{} does not support auto-detect; choose a source language",
                    provider.name()
                ),
                vec![None; total],
            ));
        }
    } else {
        match provider_code(provider.id(), source) {
            Some(code) => code,
            None => {
                return Err(fail(
                    format!("unsupported source language code: {source}"),
                    vec![None; total],
                ))
            }
        }
    };
    let target_code = match provider_code(provider.id(), target) {
        Some(code) if code != "auto" => code,
        _ => {
            return Err(fail(
                format!("unsupported target language code: {target}"),
                vec![None; total],
            ))
        }
    };

    let mut cache = load_cache(&opts.cache_dir);
    let mut engine = Engine {
        provider,
        source: source_code.clone(),
        target: target_code.clone(),
        opts,
        chars_used: 0,
    };
    let mut results: Vec<Option<String>> = vec![None; total];
    let mut done = 0usize;
    let mut from_cache = 0usize;
    let limit = provider.max_chars_per_request().max(1);
    let limit_bytes = provider.limit_is_bytes();

    let mut index = 0usize;
    while index < total {
        // Resolve empty / cached cues at the front of the queue.
        let text = &texts[index];
        if text.trim().is_empty() {
            results[index] = Some(text.clone());
            index += 1;
            done += 1;
            progress(done, total);
            continue;
        }
        let key = cache_key(provider.id(), &source_code, &target_code, text);
        if let Some(cached) = cache.get(&key).cloned() {
            results[index] = Some(apply_glossary(&cached, &opts.glossary));
            from_cache += 1;
            index += 1;
            done += 1;
            progress(done, total);
            continue;
        }

        // Build a chunk of consecutive uncached, non-empty cues whose
        // marker payload fits the provider limit.
        let mut chunk: Vec<usize> = Vec::new();
        let mut masked_texts: Vec<String> = Vec::new();
        let mut tag_sets: Vec<Vec<String>> = Vec::new();
        let mut probe = index;
        while probe < total {
            let candidate = &texts[probe];
            if candidate.trim().is_empty() {
                break;
            }
            let candidate_key = cache_key(provider.id(), &source_code, &target_code, candidate);
            if cache.contains_key(&candidate_key) {
                break;
            }
            let (masked, tags) = mask_tags(candidate);
            let mut trial = masked_texts.clone();
            trial.push(masked.clone());
            if chunk.len() >= 1 && payload_len(&chunk_payload(&trial), limit_bytes) > limit {
                break;
            }
            chunk.push(probe);
            masked_texts.push(masked);
            tag_sets.push(tags);
            probe += 1;
            // A single over-limit cue is handled by segmentation below;
            // never add more cues after it.
            if payload_len(&masked_texts[masked_texts.len() - 1], limit_bytes) > limit {
                break;
            }
        }

        // Translate the chunk.
        let translated_masked: Vec<String> = if chunk.len() == 1 {
            match engine.translate_masked_single(&masked_texts[0]) {
                Ok(translated) => vec![translated.trim().to_string()],
                Err(message) => {
                    save_cache(&opts.cache_dir, &cache);
                    return Err(fail(message, results));
                }
            }
        } else {
            let payload = chunk_payload(&masked_texts);
            match engine.send(&payload) {
                Ok(reply) => match parse_chunk_reply(&reply, chunk.len()) {
                    Some(parts) => parts,
                    None => {
                        // Markers mangled: fall back to per-cue requests.
                        let mut parts = Vec::with_capacity(chunk.len());
                        let mut failure: Option<String> = None;
                        for masked in &masked_texts {
                            match engine.translate_masked_single(masked) {
                                Ok(translated) => parts.push(translated.trim().to_string()),
                                Err(message) => {
                                    failure = Some(message);
                                    break;
                                }
                            }
                        }
                        if let Some(message) = failure {
                            // Keep the cues that did complete.
                            for (pos, part) in parts.into_iter().enumerate() {
                                let cue_index = chunk[pos];
                                let restored = restore_tags(&part, &tag_sets[pos]);
                                cache.insert(
                                    cache_key(
                                        provider.id(),
                                        &source_code,
                                        &target_code,
                                        &texts[cue_index],
                                    ),
                                    restored.clone(),
                                );
                                results[cue_index] =
                                    Some(apply_glossary(&restored, &opts.glossary));
                            }
                            save_cache(&opts.cache_dir, &cache);
                            return Err(fail(message, results));
                        }
                        parts
                    }
                },
                Err(message) => {
                    save_cache(&opts.cache_dir, &cache);
                    return Err(fail(message, results));
                }
            }
        };

        for (pos, translated) in translated_masked.into_iter().enumerate() {
            let cue_index = chunk[pos];
            let restored = restore_tags(&translated, &tag_sets[pos]);
            cache.insert(
                cache_key(provider.id(), &source_code, &target_code, &texts[cue_index]),
                restored.clone(),
            );
            results[cue_index] = Some(apply_glossary(&restored, &opts.glossary));
            done += 1;
            progress(done, total);
        }
        index = probe;
    }

    save_cache(&opts.cache_dir, &cache);
    Ok(TranslateOutcome {
        texts: results.into_iter().map(|r| r.unwrap_or_default()).collect(),
        chars_used: engine.chars_used,
        from_cache,
        provider: provider.id().to_string(),
    })
}

/// Translate every cue of a subtitle in place. On failure the cues that
/// completed are still applied before the error is returned.
pub fn translate_subtitle(
    provider: &dyn TranslationProvider,
    subtitle: &mut Subtitle,
    source: &str,
    target: &str,
    opts: &TranslateOptions,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<TranslateOutcome, TranslateFailure> {
    let texts: Vec<String> = subtitle.cues.iter().map(|c| c.text.clone()).collect();
    match translate_texts(provider, &texts, source, target, opts, progress) {
        Ok(outcome) => {
            for (cue, text) in subtitle.cues.iter_mut().zip(&outcome.texts) {
                cue.text = text.clone();
            }
            Ok(outcome)
        }
        Err(failure) => {
            for (cue, partial) in subtitle.cues.iter_mut().zip(&failure.partial) {
                if let Some(text) = partial {
                    cue.text = text.clone();
                }
            }
            Err(failure)
        }
    }
}

// ---------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Fake provider: prefixes each non-marker line with "FA:", records
    /// payloads, can be told to fail/mangle/cancel.
    struct FakeProvider {
        limit: usize,
        bytes: bool,
        calls: Mutex<Vec<String>>,
        fail_on_call: Option<usize>, // 1-based
        mangle_markers: bool,
        cancel_after_first: Option<Arc<AtomicBool>>,
    }

    impl FakeProvider {
        fn new(limit: usize) -> Self {
            FakeProvider {
                limit,
                bytes: false,
                calls: Mutex::new(Vec::new()),
                fail_on_call: None,
                mangle_markers: false,
                cancel_after_first: None,
            }
        }
        fn call_count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
    }

    impl TranslationProvider for FakeProvider {
        fn id(&self) -> &str {
            "fake"
        }
        fn name(&self) -> &str {
            "Fake"
        }
        fn supports_auto(&self) -> bool {
            true
        }
        fn max_chars_per_request(&self) -> usize {
            self.limit
        }
        fn limit_is_bytes(&self) -> bool {
            self.bytes
        }
        fn translate_chunk(
            &self,
            text: &str,
            _source: &str,
            _target: &str,
        ) -> Result<String, String> {
            let call_number = {
                let mut calls = self.calls.lock().unwrap();
                calls.push(text.to_string());
                calls.len()
            };
            if self.fail_on_call == Some(call_number) {
                return Err("fake provider exploded".to_string());
            }
            if call_number == 1 {
                if let Some(flag) = &self.cancel_after_first {
                    flag.store(true, Ordering::Relaxed);
                }
            }
            if self.mangle_markers && text.contains("[[#") {
                return Ok("markers are gone".to_string());
            }
            Ok(text
                .lines()
                .map(|line| {
                    if line.starts_with("[[#") {
                        line.to_string()
                    } else {
                        format!("FA:{line}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }
    }

    fn texts(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn chunking_with_markers_respects_limit() {
        let provider = FakeProvider::new(60);
        let input = texts(&[
            "hello there",
            "where are you",
            "good morning",
            "see you later",
        ]);
        let mut progress: Vec<(usize, usize)> = Vec::new();
        let outcome = translate_texts(
            &provider,
            &input,
            "en",
            "fa",
            &TranslateOptions::default(),
            &mut |done, total| progress.push((done, total)),
        )
        .unwrap();
        assert_eq!(
            outcome.texts,
            texts(&[
                "FA:hello there",
                "FA:where are you",
                "FA:good morning",
                "FA:see you later"
            ])
        );
        assert_eq!(outcome.provider, "fake");
        assert_eq!(outcome.from_cache, 0);
        assert!(outcome.chars_used > 0);
        for payload in provider.calls.lock().unwrap().iter() {
            assert!(
                payload.chars().count() <= 60,
                "payload too big: {payload:?}"
            );
        }
        // Chunked: fewer calls than cues, markers used.
        assert!(provider.call_count() < input.len());
        assert!(provider
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.contains("[[#1]]")));
        assert_eq!(progress.last(), Some(&(4, 4)));
    }

    #[test]
    fn byte_limit_for_persian_text() {
        let mut provider = FakeProvider::new(40);
        provider.bytes = true;
        let input = texts(&["سلام دنیا دوست من", "کجا می روی امروز", "خداحافظ دوست عزیز"]);
        let outcome = translate_texts(
            &provider,
            &input,
            "fa",
            "en",
            &TranslateOptions::default(),
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(outcome.texts.len(), 3);
        for payload in provider.calls.lock().unwrap().iter() {
            assert!(
                payload.len() <= 40,
                "payload {} bytes: {payload:?}",
                payload.len()
            );
        }
    }

    #[test]
    fn marker_mismatch_falls_back_to_per_cue() {
        let mut provider = FakeProvider::new(500);
        provider.mangle_markers = true;
        let input = texts(&["one", "two", "three"]);
        let outcome = translate_texts(
            &provider,
            &input,
            "en",
            "fa",
            &TranslateOptions::default(),
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(outcome.texts, texts(&["FA:one", "FA:two", "FA:three"]));
        // 1 mangled chunk + 3 single-cue calls.
        assert_eq!(provider.call_count(), 4);
    }

    #[test]
    fn tag_mask_and_restore() {
        let (masked, tags) = mask_tags("{\\an8}<i>سلام</i> <font color=\"red\">دنیا</font>");
        assert_eq!(masked, "[[0]][[1]]سلام[[2]] [[3]]دنیا[[4]]");
        assert_eq!(tags.len(), 5);
        assert_eq!(
            restore_tags(&masked, &tags),
            "{\\an8}<i>سلام</i> <font color=\"red\">دنیا</font>"
        );
        // Provider inserted spaces / full-width brackets.
        assert_eq!(restore_tags("[[ 1 ]]hi[[2 ]]", &tags), "<i>hi</i>");
        assert_eq!(restore_tags("［［1］］hi", &tags), "<i>hi");
        // Stray "<" in dialogue is not a tag.
        let (masked, tags) = mask_tags("a < b and 3 > 2");
        assert_eq!(masked, "a < b and 3 > 2");
        assert!(tags.is_empty());
    }

    #[test]
    fn tags_survive_translation() {
        let provider = FakeProvider::new(500);
        let input = texts(&["<i>Hello</i> my friend"]);
        let outcome = translate_texts(
            &provider,
            &input,
            "en",
            "fa",
            &TranslateOptions::default(),
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(outcome.texts, texts(&["FA:<i>Hello</i> my friend"]));
        // The provider never saw the raw tags.
        assert!(!provider.calls.lock().unwrap()[0].contains("<i>"));
    }

    #[test]
    fn cache_hit_avoids_provider_and_glossary_applies() {
        let dir = std::env::temp_dir().join(format!("sd-translate-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let provider = FakeProvider::new(500);
        let input = texts(&["hello", "world"]);
        let opts = TranslateOptions {
            cache_dir: Some(dir.clone()),
            glossary: vec![("FA:world".to_string(), "جهان".to_string())],
            ..Default::default()
        };
        let first = translate_texts(&provider, &input, "en", "fa", &opts, &mut |_, _| {}).unwrap();
        assert_eq!(first.texts, texts(&["FA:hello", "جهان"]));
        assert_eq!(first.from_cache, 0);
        let calls_after_first = provider.call_count();
        assert!(dir.join("translation-cache.json").exists());

        let second = translate_texts(&provider, &input, "en", "fa", &opts, &mut |_, _| {}).unwrap();
        assert_eq!(second.texts, first.texts);
        assert_eq!(second.from_cache, 2);
        assert_eq!(second.chars_used, 0);
        assert_eq!(provider.call_count(), calls_after_first);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_cues_pass_through() {
        let provider = FakeProvider::new(500);
        let input = texts(&["", "hello", "   "]);
        let outcome = translate_texts(
            &provider,
            &input,
            "en",
            "fa",
            &TranslateOptions::default(),
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(outcome.texts, texts(&["", "FA:hello", "   "]));
    }

    #[test]
    fn cancel_before_and_mid_run() {
        // Pre-cancelled: provider never called, partial all None.
        let provider = FakeProvider::new(500);
        let opts = TranslateOptions {
            cancel: Arc::new(AtomicBool::new(true)),
            ..Default::default()
        };
        let failure = translate_texts(
            &provider,
            &texts(&["hello"]),
            "en",
            "fa",
            &opts,
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(failure.message.contains("cancelled"));
        assert_eq!(failure.partial, vec![None]);
        assert_eq!(provider.call_count(), 0);

        // Cancel set during first chunk: first chunk kept, rest partial.
        let cancel = Arc::new(AtomicBool::new(false));
        let mut provider = FakeProvider::new(30);
        provider.cancel_after_first = Some(cancel.clone());
        let opts = TranslateOptions {
            cancel,
            ..Default::default()
        };
        let input = texts(&["aaaaaaaaaa", "bbbbbbbbbb", "cccccccccc", "dddddddddd"]);
        let failure =
            translate_texts(&provider, &input, "en", "fa", &opts, &mut |_, _| {}).unwrap_err();
        assert!(failure.message.contains("cancelled"), "{}", failure.message);
        assert!(failure.partial[0].is_some());
        assert!(failure.partial[3].is_none());
    }

    #[test]
    fn partial_results_on_provider_error() {
        let mut provider = FakeProvider::new(30);
        provider.fail_on_call = Some(2);
        let input = texts(&["aaaaaaaaaa", "bbbbbbbbbb", "cccccccccc", "dddddddddd"]);
        let failure = translate_texts(
            &provider,
            &input,
            "en",
            "fa",
            &TranslateOptions::default(),
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(failure.message.contains("exploded"));
        assert!(failure.partial[0].is_some());
        assert!(failure.partial[3].is_none());
        assert_eq!(failure.partial.len(), 4);
    }

    #[test]
    fn oversized_single_cue_is_segmented() {
        let provider = FakeProvider::new(25);
        let input = texts(&["this is a rather long cue that must be split up"]);
        let outcome = translate_texts(
            &provider,
            &input,
            "en",
            "fa",
            &TranslateOptions::default(),
            &mut |_, _| {},
        )
        .unwrap();
        assert!(outcome.texts[0].starts_with("FA:this"));
        for payload in provider.calls.lock().unwrap().iter() {
            assert!(payload.chars().count() <= 25, "{payload:?}");
        }
    }

    #[test]
    fn mymemory_response_parsing() {
        let ok = r#"{"responseData":{"translatedText":"سلام دوست من","match":1},"quotaFinished":false,"responseStatus":200}"#;
        assert_eq!(parse_mymemory_response(ok).unwrap(), "سلام دوست من");
        let ok_str_status = r#"{"responseData":{"translatedText":"سلام"},"responseStatus":"200"}"#;
        assert_eq!(parse_mymemory_response(ok_str_status).unwrap(), "سلام");

        let quota = r#"{"responseData":{"translatedText":"YOU USED ALL AVAILABLE FREE TRANSLATIONS FOR TODAY. NEXT AVAILABLE IN 07 HOURS"},"quotaFinished":true,"responseStatus":403}"#;
        let err = parse_mymemory_response(quota).unwrap_err();
        assert!(err.contains("quota"), "{err}");

        let too_long = r#"{"responseData":{"translatedText":"QUERY LENGTH LIMIT EXCEEDED. MAX ALLOWED QUERY : 500 CHARS"},"responseStatus":403}"#;
        assert!(parse_mymemory_response(too_long)
            .unwrap_err()
            .contains("quota"));

        let invalid = r#"{"responseData":{"translatedText":""},"responseDetails":"INVALID SOURCE LANGUAGE","responseStatus":403}"#;
        let err = parse_mymemory_response(invalid).unwrap_err();
        assert!(err.contains("INVALID SOURCE LANGUAGE"), "{err}");

        assert!(parse_mymemory_response("not json").is_err());
    }

    #[test]
    fn libre_response_parsing() {
        assert_eq!(
            parse_libre_response(r#"{"translatedText":"سلام"}"#).unwrap(),
            "سلام"
        );
        let err = parse_libre_response(r#"{"error":"Invalid API key"}"#).unwrap_err();
        assert!(err.contains("Invalid API key"));
        assert!(parse_libre_response(r#"{"translatedText":""}"#).is_err());
        assert_eq!(
            parse_libre_detect_response(r#"[{"confidence":90,"language":"fa"}]"#).unwrap(),
            Some("fa".to_string())
        );
    }

    #[test]
    fn provider_code_mapping() {
        assert_eq!(
            provider_code("libretranslate", "pt-br").as_deref(),
            Some("pt")
        );
        assert_eq!(
            provider_code("libretranslate", "zh-cn").as_deref(),
            Some("zh")
        );
        assert_eq!(
            provider_code("libretranslate", "zh-tw").as_deref(),
            Some("zt")
        );
        assert_eq!(provider_code("libretranslate", "fa").as_deref(), Some("fa"));
        assert_eq!(
            provider_code("libretranslate", "auto").as_deref(),
            Some("auto")
        );
        assert_eq!(provider_code("mymemory", "pt-br").as_deref(), Some("pt-br"));
        assert_eq!(provider_code("mymemory", "zh").as_deref(), Some("zh-cn"));
        assert_eq!(provider_code("mymemory", "fa").as_deref(), Some("fa"));
        assert_eq!(provider_code("mymemory", "auto"), None);
        assert_eq!(provider_code("mymemory", ""), None);
        assert_eq!(provider_code("mymemory", "en us"), None);
    }

    #[test]
    fn provider_metadata() {
        let mm = MyMemoryProvider::new(None, ProxyConfig::default());
        assert_eq!(mm.id(), "mymemory");
        assert!(!mm.supports_auto());
        assert_eq!(mm.max_chars_per_request(), 450);
        assert!(mm.limit_is_bytes());
        let libre =
            LibreTranslateProvider::new("https://example.org/", None, ProxyConfig::default());
        assert_eq!(libre.id(), "libretranslate");
        assert!(libre.supports_auto());
        assert_eq!(libre.max_chars_per_request(), 1800);
        assert_eq!(libre.endpoint, "https://example.org");
    }

    #[test]
    fn translate_subtitle_in_place() {
        let provider = FakeProvider::new(500);
        let mut sub = Subtitle {
            fps: None,
            cues: vec![
                sd_subtitle::Cue::new(0, 1000, "hello"),
                sd_subtitle::Cue::new(1000, 2000, "world"),
            ],
        };
        let outcome = translate_subtitle(
            &provider,
            &mut sub,
            "en",
            "fa",
            &TranslateOptions::default(),
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(outcome.texts.len(), 2);
        assert_eq!(sub.cues[0].text, "FA:hello");
        assert_eq!(sub.cues[1].text, "FA:world");
    }
}
