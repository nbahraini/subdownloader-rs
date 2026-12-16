//! OpenSubtitles provider — modern REST API (`api.opensubtitles.com/api/v1`).
//!
//! The original SubDownloader used the XML-RPC API, which OpenSubtitles
//! shut down on 2023-12-31. This provider uses the REST replacement:
//! `Api-Key` header (the user's own key from opensubtitles.com -> Consumers),
//! optional Bearer token from `POST /login` for higher quota.
//! There is no documented REST upload endpoint, so upload is reported as
//! unsupported rather than faked.

use sd_core::{language_by_code, user_agent, ProxyConfig, SdError, SdResult, SubtitleCandidate};
use sd_providers::{Capabilities, DownloadedSubtitle, SearchQuery, SubtitleProvider};
use serde::Deserialize;
use std::sync::Mutex;
use std::time::Duration;

pub const DEFAULT_BASE: &str = "https://api.opensubtitles.com/api/v1";

pub struct OpenSubtitlesProvider {
    api_key: Option<String>,
    base_url: String,
    client: reqwest::blocking::Client,
    token: Mutex<Option<String>>,
}

impl OpenSubtitlesProvider {
    pub fn new(api_key: Option<String>, proxy: &ProxyConfig) -> SdResult<Self> {
        Self::with_base(api_key, DEFAULT_BASE.to_string(), proxy)
    }

    pub fn with_base(
        api_key: Option<String>,
        base_url: String,
        proxy: &ProxyConfig,
    ) -> SdResult<Self> {
        let client = sd_net::build_client(proxy, &user_agent(), Duration::from_secs(30))
            .map_err(SdError::Message)?;
        Ok(Self {
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            base_url: base_url.trim_end_matches('/').to_string(),
            client,
            token: Mutex::new(None),
        })
    }

    fn require_key(&self) -> SdResult<&str> {
        self.api_key
            .as_deref()
            .ok_or_else(|| SdError::MissingApiKey(self.name().to_string()))
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
    ) -> SdResult<reqwest::blocking::RequestBuilder> {
        let key = self.require_key()?;
        let mut req = self
            .client
            .request(method, format!("{}{}", self.base_url, path))
            .header("Api-Key", key)
            .header("Accept", "application/json");
        if let Some(token) = self.token.lock().unwrap().as_ref() {
            req = req.header("Authorization", format!("Bearer {token}"));
        }
        Ok(req)
    }

    /// Optional login for higher download quota. Password is used once and
    /// never stored; only the returned token is kept, in memory.
    pub fn login(&self, username: &str, password: &str) -> SdResult<()> {
        let resp = self
            .request(reqwest::Method::POST, "/login")?
            .json(&serde_json::json!({"username": username, "password": password}))
            .send()
            .map_err(|e| provider_err(e.to_string()))?;
        let status = resp.status();
        let body: serde_json::Value = resp.json().map_err(|e| provider_err(e.to_string()))?;
        if !status.is_success() {
            return Err(provider_err(format!("login failed: HTTP {status}")));
        }
        let token = body
            .get("token")
            .and_then(|t| t.as_str())
            .ok_or_else(|| provider_err("login response had no token".into()))?;
        *self.token.lock().unwrap() = Some(token.to_string());
        Ok(())
    }
}

fn provider_err(detail: String) -> SdError {
    SdError::Provider {
        provider: "OpenSubtitles".to_string(),
        detail,
    }
}

/// Query parameters in alphabetical order with lowercase names, as the API
/// requires (anything else answers 301).
pub fn build_search_params(query: &SearchQuery) -> Vec<(String, String)> {
    let mut params: Vec<(String, String)> = Vec::new();
    if let Some(ep) = query.episode {
        params.push(("episode_number".into(), ep.to_string()));
    }
    if let Some(imdb) = &query.imdb_id {
        // API wants the numeric part, no "tt" prefix, no leading zeros issue.
        let numeric = imdb.trim_start_matches("tt").trim_start_matches('0');
        if !numeric.is_empty() {
            params.push(("imdb_id".into(), numeric.to_string()));
        }
    }
    if !query.languages.is_empty() {
        let codes: Vec<&str> = query
            .languages
            .iter()
            .map(|l| {
                language_by_code(l)
                    .map(|lang| lang.opensubtitles)
                    .unwrap_or(l.as_str())
            })
            .collect();
        params.push(("languages".into(), codes.join(",")));
    }
    if let Some(hash) = &query.moviehash {
        params.push(("moviehash".into(), hash.clone()));
    }
    if query.moviehash.is_none() && query.imdb_id.is_none() && !query.title.is_empty() {
        params.push(("query".into(), query.title.clone()));
    }
    if let Some(season) = query.season {
        params.push(("season_number".into(), season.to_string()));
    }
    if let Some(year) = query.year {
        if query.moviehash.is_none() {
            params.push(("year".into(), year.to_string()));
        }
    }
    params.sort_by(|a, b| a.0.cmp(&b.0));
    params
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    #[serde(default)]
    data: Vec<SearchItem>,
}

#[derive(Debug, Deserialize)]
struct SearchItem {
    attributes: Attributes,
}

#[derive(Debug, Deserialize)]
struct Attributes {
    #[serde(default)]
    language: String,
    #[serde(default)]
    release: String,
    #[serde(default)]
    download_count: u64,
    #[serde(default)]
    hearing_impaired: bool,
    #[serde(default)]
    foreign_parts_only: bool,
    #[serde(default)]
    moviehash_match: bool,
    #[serde(default)]
    files: Vec<FileEntry>,
    #[serde(default)]
    uploader: Option<Uploader>,
}

#[derive(Debug, Deserialize)]
struct FileEntry {
    file_id: u64,
    #[serde(default)]
    file_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Uploader {
    #[serde(default)]
    name: Option<String>,
}

/// Parse a `GET /subtitles` response body. Split out for fixture tests.
pub fn parse_search_response(json: &str) -> SdResult<Vec<SubtitleCandidate>> {
    let parsed: SearchResponse =
        serde_json::from_str(json).map_err(|e| provider_err(format!("bad JSON: {e}")))?;
    let mut out = Vec::new();
    for item in parsed.data {
        let a = item.attributes;
        let language = language_by_code(&a.language)
            .map(|l| l.code.to_string())
            .unwrap_or_else(|| a.language.to_ascii_lowercase());
        for file in &a.files {
            let mut c =
                SubtitleCandidate::new(file.file_id.to_string(), "opensubtitles", &language);
            c.release = a.release.clone();
            c.file_name = file.file_name.clone();
            c.download_count = a.download_count;
            c.hearing_impaired = a.hearing_impaired;
            c.foreign_parts_only = a.foreign_parts_only;
            c.hash_match = a.moviehash_match;
            c.uploader = a.uploader.as_ref().and_then(|u| u.name.clone());
            out.push(c);
        }
    }
    Ok(out)
}

/// Parse a `POST /download` response: `{link, file_name, ...}`.
pub fn parse_download_response(json: &str) -> SdResult<(String, Option<String>)> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| provider_err(format!("bad JSON: {e}")))?;
    let link = v
        .get("link")
        .and_then(|l| l.as_str())
        .ok_or_else(|| provider_err("download response had no link".into()))?
        .to_string();
    let name = v
        .get("file_name")
        .and_then(|n| n.as_str())
        .map(|s| s.to_string());
    Ok((link, name))
}

impl SubtitleProvider for OpenSubtitlesProvider {
    fn id(&self) -> &str {
        "opensubtitles"
    }
    fn name(&self) -> &'static str {
        "OpenSubtitles"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            search: true,
            download: true,
            upload: false, // no documented REST upload endpoint
            needs_api_key: true,
            tv_only: false,
            hash_based: true,
        }
    }

    fn search(&self, query: &SearchQuery) -> SdResult<Vec<SubtitleCandidate>> {
        let params = build_search_params(query);
        let resp = self
            .request(reqwest::Method::GET, "/subtitles")?
            .query(&params)
            .send()
            .map_err(|e| provider_err(e.to_string()))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| provider_err(e.to_string()))?;
        if !status.is_success() {
            return Err(provider_err(format!("search failed: HTTP {status}")));
        }
        parse_search_response(&text)
    }

    fn download(&self, candidate: &SubtitleCandidate) -> SdResult<DownloadedSubtitle> {
        let file_id: u64 = candidate
            .id
            .parse()
            .map_err(|_| provider_err(format!("bad file_id '{}'", candidate.id)))?;
        let resp = self
            .request(reqwest::Method::POST, "/download")?
            .json(&serde_json::json!({"file_id": file_id}))
            .send()
            .map_err(|e| provider_err(e.to_string()))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| provider_err(e.to_string()))?;
        if !status.is_success() {
            return Err(provider_err(format!(
                "download request failed: HTTP {status} (daily quota may be exhausted)"
            )));
        }
        let (link, file_name) = parse_download_response(&text)?;
        let bytes = self
            .client
            .get(&link)
            .send()
            .map_err(|e| provider_err(e.to_string()))?
            .error_for_status()
            .map_err(|e| provider_err(e.to_string()))?
            .bytes()
            .map_err(|e| provider_err(e.to_string()))?
            .to_vec();
        Ok(DownloadedSubtitle {
            bytes,
            file_name: file_name.or_else(|| candidate.file_name.clone()),
        })
    }
    // upload: default Unsupported — see module docs.
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{
      "total_count": 2,
      "data": [
        {"id": "123", "type": "subtitle", "attributes": {
          "language": "fa", "release": "Movie.2024.1080p.WEB-DL-GRP",
          "download_count": 4321, "hearing_impaired": false,
          "foreign_parts_only": false, "moviehash_match": true,
          "files": [{"file_id": 987654, "file_name": "Movie.2024.fa.srt"}],
          "uploader": {"name": "someuser"},
          "feature_details": {"imdb_id": 1234567, "title": "Movie"}
        }},
        {"id": "124", "type": "subtitle", "attributes": {
          "language": "en", "release": "Movie.2024.720p",
          "download_count": 10, "hearing_impaired": true,
          "moviehash_match": false,
          "files": [{"file_id": 111, "file_name": "Movie.en.srt"}]
        }}
      ]
    }"#;

    #[test]
    fn parse_fixture() {
        let cands = parse_search_response(FIXTURE).unwrap();
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0].id, "987654");
        assert_eq!(cands[0].language, "fa");
        assert!(cands[0].hash_match);
        assert_eq!(cands[0].download_count, 4321);
        assert_eq!(cands[0].uploader.as_deref(), Some("someuser"));
        assert!(cands[1].hearing_impaired);
    }

    #[test]
    fn params_are_alphabetical_and_hash_wins_over_query() {
        let q = SearchQuery {
            title: "Movie".into(),
            year: Some(2024),
            season: Some(1),
            episode: Some(2),
            moviehash: Some("0123456789abcdef".into()),
            languages: vec!["en".into(), "fa".into()],
            ..Default::default()
        };
        let params = build_search_params(&q);
        let keys: Vec<&str> = params.iter().map(|(k, _)| k.as_str()).collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted);
        assert!(keys.contains(&"moviehash"));
        assert!(!keys.contains(&"query"));
        assert!(params.contains(&("languages".to_string(), "en,fa".to_string())));
    }

    #[test]
    fn imdb_param_strips_tt_and_zeros() {
        let q = SearchQuery {
            imdb_id: Some("tt0123456".into()),
            ..Default::default()
        };
        assert!(build_search_params(&q).contains(&("imdb_id".to_string(), "123456".to_string())));
    }

    #[test]
    fn missing_key_and_unsupported_upload() {
        let p = OpenSubtitlesProvider::new(None, &ProxyConfig::default()).unwrap();
        assert!(matches!(
            p.search(&SearchQuery::default()),
            Err(SdError::MissingApiKey(_))
        ));
        assert!(!p.capabilities().upload);
        let req = sd_providers::UploadRequest {
            video_path: "v.mkv".into(),
            subtitle_path: "v.srt".into(),
            language: "en".into(),
            moviehash: None,
            thesubdb_hash: None,
        };
        assert!(matches!(p.upload(&req), Err(SdError::Unsupported { .. })));
    }

    #[test]
    fn parse_download_fixture() {
        let (link, name) = parse_download_response(
            r#"{"link":"https://example.invalid/x.srt","file_name":"x.srt"}"#,
        )
        .unwrap();
        assert_eq!(link, "https://example.invalid/x.srt");
        assert_eq!(name.as_deref(), Some("x.srt"));
    }
}
