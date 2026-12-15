//! TheSubDB provider — keyless, hash-based, with upload.
//!
//! API (documented at thesubdb.com/api): hash = MD5(first 64 KiB ++ last
//! 64 KiB). `?action=search&hash=..` returns comma-separated language
//! codes (404 = none), `action=download&hash=..&language=en` returns the
//! .srt body, `action=languages` lists codes, and upload is a multipart
//! POST to `?action=upload&hash=..` with a `file` field. A specific
//! User-Agent format is required. HTTPS is tried first, falling back to
//! the documented HTTP endpoint.

use sd_core::{language_by_code, SdError, SdResult, SubtitleCandidate, APP_VERSION};
use sd_providers::{
    Capabilities, DownloadedSubtitle, SearchQuery, SubtitleProvider, UploadRequest,
};
use std::time::Duration;

pub fn thesubdb_user_agent() -> String {
    format!("SubDB/1.0 (SubDownloader-RS/{APP_VERSION}; https://subdownloader.net/)")
}

pub struct TheSubDbProvider {
    bases: Vec<String>,
    client: reqwest::blocking::Client,
}

impl Default for TheSubDbProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl TheSubDbProvider {
    pub fn new() -> Self {
        Self::with_bases(vec![
            "https://api.thesubdb.com/".to_string(),
            "http://api.thesubdb.com/".to_string(),
        ])
    }

    pub fn with_bases(bases: Vec<String>) -> Self {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent(thesubdb_user_agent())
            .build()
            .expect("reqwest client");
        Self { bases, client }
    }

    /// GET with https->http fallback. Returns (status, headers, body).
    fn get(&self, params: &[(&str, &str)]) -> SdResult<(u16, reqwest::header::HeaderMap, Vec<u8>)> {
        let mut last_err = String::new();
        for base in &self.bases {
            match self.client.get(base).query(params).send() {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let headers = resp.headers().clone();
                    let body = resp
                        .bytes()
                        .map_err(|e| provider_err(e.to_string()))?
                        .to_vec();
                    return Ok((status, headers, body));
                }
                Err(e) => last_err = e.to_string(),
            }
        }
        Err(provider_err(last_err))
    }

    pub fn available_languages(&self) -> SdResult<Vec<String>> {
        let (status, _h, body) = self.get(&[("action", "languages")])?;
        if status != 200 {
            return Err(provider_err(format!("languages failed: HTTP {status}")));
        }
        Ok(parse_language_list(&String::from_utf8_lossy(&body)))
    }
}

fn provider_err(detail: String) -> SdError {
    SdError::Provider {
        provider: "TheSubDB".to_string(),
        detail,
    }
}

/// `en,es,fr` -> codes. Split out for tests.
pub fn parse_language_list(body: &str) -> Vec<String> {
    body.split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Build candidates from a search response body, keeping only wanted
/// languages (all when `wanted` is empty).
pub fn candidates_from_search(hash: &str, body: &str, wanted: &[String]) -> Vec<SubtitleCandidate> {
    parse_language_list(body)
        .into_iter()
        .filter_map(|code| {
            let lang = language_by_code(&code)?;
            if !wanted.is_empty()
                && !wanted
                    .iter()
                    .any(|w| language_by_code(w).map(|l| l.thesubdb) == Some(lang.thesubdb))
            {
                return None;
            }
            let mut c =
                SubtitleCandidate::new(format!("{hash}:{}", lang.thesubdb), "thesubdb", lang.code);
            c.release = "TheSubDB (hash match)".to_string();
            c.hash_match = true; // TheSubDB is hash-only
            Some(c)
        })
        .collect()
}

/// Filename from a Content-Disposition header, if present.
pub fn filename_from_content_disposition(value: &str) -> Option<String> {
    for part in value.split(';') {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix("filename=") {
            return Some(rest.trim().trim_matches('"').to_string());
        }
    }
    None
}

impl SubtitleProvider for TheSubDbProvider {
    fn id(&self) -> &str {
        "thesubdb"
    }
    fn name(&self) -> &'static str {
        "TheSubDB"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            search: true,
            download: true,
            upload: true,
            needs_api_key: false,
            tv_only: false,
            hash_based: true,
        }
    }

    fn search(&self, query: &SearchQuery) -> SdResult<Vec<SubtitleCandidate>> {
        let Some(hash) = &query.thesubdb_hash else {
            return Ok(vec![]); // hash-only provider; nothing to search by
        };
        let (status, _h, body) = self.get(&[("action", "search"), ("hash", hash)])?;
        match status {
            200 => Ok(candidates_from_search(
                hash,
                &String::from_utf8_lossy(&body),
                &query.languages,
            )),
            404 => Ok(vec![]),
            other => Err(provider_err(format!("search failed: HTTP {other}"))),
        }
    }

    fn download(&self, candidate: &SubtitleCandidate) -> SdResult<DownloadedSubtitle> {
        let (hash, lang) = candidate
            .id
            .split_once(':')
            .ok_or_else(|| provider_err(format!("bad candidate id '{}'", candidate.id)))?;
        let (status, headers, body) =
            self.get(&[("action", "download"), ("hash", hash), ("language", lang)])?;
        if status != 200 {
            return Err(provider_err(format!("download failed: HTTP {status}")));
        }
        let file_name = headers
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .and_then(filename_from_content_disposition);
        Ok(DownloadedSubtitle {
            bytes: body,
            file_name,
        })
    }

    fn upload(&self, request: &UploadRequest) -> SdResult<String> {
        let hash = request
            .thesubdb_hash
            .as_deref()
            .ok_or_else(|| provider_err("upload needs the video hash".into()))?;
        let file_name = request
            .subtitle_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "subtitle.srt".to_string());
        let bytes = std::fs::read(&request.subtitle_path)?;
        let mut last_err = String::new();
        for base in &self.bases {
            let part = reqwest::blocking::multipart::Part::bytes(bytes.clone())
                .file_name(file_name.clone())
                .mime_str("application/octet-stream")
                .map_err(|e| provider_err(e.to_string()))?;
            let form = reqwest::blocking::multipart::Form::new().part("file", part);
            match self
                .client
                .post(base)
                .query(&[("action", "upload"), ("hash", hash)])
                .multipart(form)
                .send()
            {
                Ok(resp) => {
                    let status = resp.status();
                    // 201 = created; 403 = already exists for this hash.
                    if status.is_success() {
                        return Ok(format!(
                            "Uploaded {} to TheSubDB (HTTP {status})",
                            request.subtitle_path.display()
                        ));
                    }
                    return Err(provider_err(format!(
                        "upload failed: HTTP {status} (403 usually means a subtitle already exists for this hash)"
                    )));
                }
                Err(e) => last_err = e.to_string(),
            }
        }
        Err(provider_err(last_err))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_search_body_and_filter_languages() {
        assert_eq!(parse_language_list("en,es,fr"), vec!["en", "es", "fr"]);
        let cands = candidates_from_search("abc123", "en,fa,de", &["fa".into(), "en".into()]);
        assert_eq!(cands.len(), 2);
        assert!(cands.iter().all(|c| c.hash_match));
        assert_eq!(cands[0].id, "abc123:en");
        // pt-br wanted -> thesubdb code pt matches.
        let cands = candidates_from_search("h", "pt,en", &["pt-br".into()]);
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].language, "pt");
    }

    #[test]
    fn content_disposition_filename() {
        assert_eq!(
            filename_from_content_disposition("attachment; filename=\"Movie.en.srt\""),
            Some("Movie.en.srt".to_string())
        );
        assert_eq!(filename_from_content_disposition("attachment"), None);
    }

    #[test]
    fn user_agent_format() {
        assert!(thesubdb_user_agent().starts_with("SubDB/1.0 (SubDownloader-RS/"));
    }
}
