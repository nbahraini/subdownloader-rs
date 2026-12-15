//! Gestdown provider — keyless, TV episodes only (Addic7ed mirror).
//!
//! `GET /shows/search/{title}` -> shows with id/name;
//! `GET /subtitles/get/{show_id}/{season}/{episode}/{LanguageName}` ->
//! `{matchingSubtitles:[...]}`; download is `GET base + downloadUri`.
//! Field names have varied between API versions, so parsing is tolerant
//! (serde aliases + `serde_json::Value` fallback) and incomplete
//! subtitles are skipped. HTTP 423 means the service is still fetching
//! from Addic7ed; that surfaces as [`SdError::ProviderBusy`].

use sd_core::{language_by_code, user_agent, SdError, SdResult, SubtitleCandidate};
use sd_providers::{Capabilities, DownloadedSubtitle, SearchQuery, SubtitleProvider};
use serde::Deserialize;
use std::time::Duration;

pub const DEFAULT_BASE: &str = "https://api.gestdown.info";

pub struct GestdownProvider {
    base_url: String,
    client: reqwest::blocking::Client,
}

impl Default for GestdownProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl GestdownProvider {
    pub fn new() -> Self {
        Self::with_base(DEFAULT_BASE.to_string())
    }
    pub fn with_base(base_url: String) -> Self {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent(user_agent())
            .build()
            .expect("reqwest client");
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            client,
        }
    }

    fn get_text(&self, path: &str) -> SdResult<String> {
        let resp = self
            .client
            .get(format!("{}{}", self.base_url, path))
            .send()
            .map_err(|e| provider_err(e.to_string()))?;
        let status = resp.status();
        if status.as_u16() == 423 {
            return Err(SdError::ProviderBusy {
                provider: self.name().to_string(),
                detail: "still fetching from Addic7ed (HTTP 423)".into(),
            });
        }
        if status.as_u16() == 404 {
            return Ok(String::new());
        }
        if !status.is_success() {
            return Err(provider_err(format!("request failed: HTTP {status}")));
        }
        resp.text().map_err(|e| provider_err(e.to_string()))
    }
}

fn provider_err(detail: String) -> SdError {
    SdError::Provider {
        provider: "Gestdown".to_string(),
        detail,
    }
}

/// Percent-encode one URL path segment.
pub fn encode_segment(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[derive(Debug, Deserialize)]
struct Show {
    id: serde_json::Value,
    #[serde(default)]
    name: String,
}

/// Parse `GET /shows/search/{title}`: a JSON array, or `{shows:[...]}`.
pub fn parse_shows(json: &str) -> SdResult<Vec<(String, String)>> {
    if json.trim().is_empty() {
        return Ok(vec![]);
    }
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| provider_err(format!("bad JSON: {e}")))?;
    let array = match &value {
        serde_json::Value::Array(a) => a.clone(),
        serde_json::Value::Object(o) => o
            .get("shows")
            .and_then(|s| s.as_array())
            .cloned()
            .unwrap_or_default(),
        _ => vec![],
    };
    let mut out = Vec::new();
    for item in array {
        if let Ok(show) = serde_json::from_value::<Show>(item) {
            let id = match &show.id {
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::String(s) => s.clone(),
                _ => continue,
            };
            out.push((id, show.name));
        }
    }
    Ok(out)
}

/// Pick the best show for a title: exact (case-insensitive) match first,
/// otherwise the first result.
pub fn pick_show(shows: &[(String, String)], title: &str) -> Option<String> {
    shows
        .iter()
        .find(|(_, name)| name.eq_ignore_ascii_case(title))
        .or_else(|| shows.first())
        .map(|(id, _)| id.clone())
}

#[derive(Debug, Deserialize)]
struct SubtitlesResponse {
    #[serde(default, alias = "subtitles")]
    #[serde(rename = "matchingSubtitles")]
    matching_subtitles: Vec<GestdownSubtitle>,
}

#[derive(Debug, Deserialize)]
struct GestdownSubtitle {
    // Live API (verified 2026-12-15): subtitleId, version, downloadUri,
    // downloadCount, hearingImpaired, completed, plus a null `release`
    // key that must not alias-collide with `version`.
    #[serde(default, alias = "subtitleId")]
    id: Option<serde_json::Value>,
    #[serde(default, alias = "downloadUri", alias = "download_uri", alias = "uri")]
    #[serde(rename = "downloadUri")]
    download_uri: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default, alias = "downloadCount")]
    download_count: u64,
    #[serde(default, alias = "hearingImpaired")]
    hearing_impaired: bool,
    #[serde(default)]
    completed: Option<bool>,
}

/// Parse `GET /subtitles/get/...` for one language. Incomplete entries
/// (still being translated on Addic7ed) are skipped.
pub fn parse_subtitles(
    json: &str,
    language_code: &str,
    base_url: &str,
) -> SdResult<Vec<SubtitleCandidate>> {
    if json.trim().is_empty() {
        return Ok(vec![]);
    }
    // Tolerant path: typed struct first, Value walk as fallback.
    let subs: Vec<GestdownSubtitle> = match serde_json::from_str::<SubtitlesResponse>(json) {
        Ok(r) => r.matching_subtitles,
        Err(_) => {
            let value: serde_json::Value =
                serde_json::from_str(json).map_err(|e| provider_err(format!("bad JSON: {e}")))?;
            let array = value
                .get("matchingSubtitles")
                .or_else(|| value.get("subtitles"))
                .and_then(|s| s.as_array())
                .cloned()
                .unwrap_or_default();
            array
                .into_iter()
                .filter_map(|item| serde_json::from_value(item).ok())
                .collect()
        }
    };
    let mut out = Vec::new();
    for sub in subs {
        if sub.completed == Some(false) {
            continue;
        }
        let Some(uri) = sub.download_uri.filter(|u| !u.is_empty()) else {
            continue;
        };
        let download_url = if uri.starts_with("http") {
            uri.clone()
        } else {
            format!("{}{}", base_url.trim_end_matches('/'), uri)
        };
        let id = match &sub.id {
            Some(serde_json::Value::Number(n)) => n.to_string(),
            Some(serde_json::Value::String(s)) => s.clone(),
            _ => uri.clone(),
        };
        let mut c = SubtitleCandidate::new(id, "gestdown", language_code);
        c.release = sub.version.unwrap_or_default();
        c.download_count = sub.download_count;
        c.hearing_impaired = sub.hearing_impaired;
        c.download_url = Some(download_url);
        out.push(c);
    }
    Ok(out)
}

impl SubtitleProvider for GestdownProvider {
    fn id(&self) -> &str {
        "gestdown"
    }
    fn name(&self) -> &'static str {
        "Gestdown"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            search: true,
            download: true,
            upload: false,
            needs_api_key: false,
            tv_only: true,
            hash_based: false,
        }
    }

    fn search(&self, query: &SearchQuery) -> SdResult<Vec<SubtitleCandidate>> {
        let (Some(season), Some(episode)) = (query.season, query.episode) else {
            return Ok(vec![]);
        };
        if query.title.is_empty() {
            return Ok(vec![]);
        }
        let shows_json =
            self.get_text(&format!("/shows/search/{}", encode_segment(&query.title)))?;
        let shows = parse_shows(&shows_json)?;
        let Some(show_id) = pick_show(&shows, &query.title) else {
            return Ok(vec![]);
        };
        let mut out = Vec::new();
        for code in &query.languages {
            let Some(lang) = language_by_code(code) else {
                continue;
            };
            let path = format!(
                "/subtitles/get/{}/{}/{}/{}",
                encode_segment(&show_id),
                season,
                episode,
                encode_segment(lang.gestdown)
            );
            match self.get_text(&path) {
                Ok(json) => out.extend(parse_subtitles(&json, lang.code, &self.base_url)?),
                // One language being busy shouldn't kill the others, but
                // if nothing else worked the caller still sees results.
                Err(SdError::ProviderBusy { .. }) if !out.is_empty() => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    fn download(&self, candidate: &SubtitleCandidate) -> SdResult<DownloadedSubtitle> {
        let url = candidate
            .download_url
            .as_deref()
            .ok_or_else(|| provider_err("candidate has no download URL".into()))?;
        let resp = self
            .client
            .get(url)
            .send()
            .map_err(|e| provider_err(e.to_string()))?;
        if resp.status().as_u16() == 423 {
            return Err(SdError::ProviderBusy {
                provider: self.name().to_string(),
                detail: "still fetching from Addic7ed (HTTP 423)".into(),
            });
        }
        let bytes = resp
            .error_for_status()
            .map_err(|e| provider_err(e.to_string()))?
            .bytes()
            .map_err(|e| provider_err(e.to_string()))?
            .to_vec();
        Ok(DownloadedSubtitle {
            bytes,
            file_name: candidate.file_name.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_shows_and_pick() {
        let shows = parse_shows(
            r#"[{"id": 42, "name": "Some Show"}, {"id": "43", "name": "Some Show: Origins"}]"#,
        )
        .unwrap();
        assert_eq!(pick_show(&shows, "some show").as_deref(), Some("42"));
        assert_eq!(pick_show(&shows, "unknown").as_deref(), Some("42"));
        assert!(parse_shows("").unwrap().is_empty());
        let wrapped = parse_shows(r#"{"shows":[{"id":7,"name":"X"}]}"#).unwrap();
        assert_eq!(wrapped[0].0, "7");
    }

    #[test]
    fn parse_subtitles_skips_incomplete_and_builds_url() {
        let json = r#"{"matchingSubtitles":[
          {"id": 1, "downloadUri": "/subtitles/download/1", "version": "WEB-DL",
           "hearingImpaired": false, "completed": true},
          {"id": 2, "downloadUri": "/subtitles/download/2", "version": "HDTV",
           "completed": false},
          {"id": 3, "version": "no uri", "completed": true}
        ]}"#;
        let cands = parse_subtitles(json, "en", "https://api.gestdown.info").unwrap();
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].release, "WEB-DL");
        assert_eq!(
            cands[0].download_url.as_deref(),
            Some("https://api.gestdown.info/subtitles/download/1")
        );
    }

    #[test]
    fn parse_live_api_shape() {
        // Shape captured from api.gestdown.info 2026-12-15.
        let json = r#"{"matchingSubtitles":[{"subtitleId":"abc123","version":"DVDRip ORPHEUS","completed":true,"hearingImpaired":false,"downloadUri":"/subtitles/download/abc123","language":"English","downloadCount":95,"release":null}]}"#;
        let cands = parse_subtitles(json, "en", "https://api.gestdown.info").unwrap();
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].id, "abc123");
        assert_eq!(cands[0].release, "DVDRip ORPHEUS");
        assert_eq!(cands[0].download_count, 95);
    }

    #[test]
    fn encode_segment_escapes_slash_and_space() {
        assert_eq!(encode_segment("Farsi/Persian"), "Farsi%2FPersian");
        assert_eq!(encode_segment("Some Show"), "Some%20Show");
    }
}
