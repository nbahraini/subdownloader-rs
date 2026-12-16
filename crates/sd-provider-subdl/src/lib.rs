//! SubDL provider — official API, free API key required.
//!
//! Shape verified against the official classic (v1) docs at
//! <https://subdl.com/api-doc> on 2026-12-16 (the newer v2 docs at
//! subdl.com/developers describe the same key/quota: free tier
//! 2,000 searches + 50 downloads/day; v1 is the documented stable
//! search endpoint, so that is what we use):
//!
//! `GET https://api.subdl.com/api/v1/subtitles?api_key=KEY&film_name=…`
//! (or `imdb_id=tt…`) `&type=movie|tv&season_number=&episode_number=`
//! `&languages=EN,FA&subs_per_page=30&releases=1&client=custom_integration`
//! → `{status, results:[{name,type,imdb_id,tmdb_id,year,…}],
//!     subtitles:[{release_name,name,lang,language,url,author,season,
//!     episode,episode_from,episode_end,hi,full_season,…}]}` where
//! `url` is relative (`/subtitle/….zip`). Download is
//! `GET https://dl.subdl.com{url}?api_key=KEY` (zip; the engine
//! extracts it, picking the wanted episode out of season packs).
//!
//! Without a key, search returns ONE clear error line and the other
//! providers are unaffected (the engine surfaces per-provider
//! errors). The key is never stored in a candidate URL or logged:
//! candidates carry the keyless download URL and `download` appends
//! the key at request time.
//!
//! Live check 2026-12-16 (no key available): the API answered
//! `403 {"error":"not_authorized"}` and the docs pages were
//! Cloudflare-blocked from the build VM (read via text fetch).
//! Parsing is fixture-tested against the documented shape; a live
//! search with a real key is still unverified.

use sd_core::{language_by_code, user_agent, ProxyConfig, SdError, SdResult, SubtitleCandidate};
use sd_providers::{Capabilities, DownloadedSubtitle, SearchQuery, SubtitleProvider};
use std::time::Duration;

pub const API_BASE: &str = "https://api.subdl.com";
pub const DOWNLOAD_BASE: &str = "https://dl.subdl.com";

/// Shown (once per search, prefixed with the provider name by the
/// engine) when no API key is configured yet.
pub const NO_KEY_MESSAGE: &str =
    "needs a free API key (subdl.com -> account -> API) — add it in Settings > Providers";

pub struct SubdlProvider {
    api_key: String,
    api_base: String,
    download_base: String,
    client: reqwest::blocking::Client,
}

impl SubdlProvider {
    pub fn new(api_key: String, proxy: &ProxyConfig) -> SdResult<Self> {
        Self::with_bases(
            api_key,
            API_BASE.to_string(),
            DOWNLOAD_BASE.to_string(),
            proxy,
        )
    }

    pub fn with_bases(
        api_key: String,
        api_base: String,
        download_base: String,
        proxy: &ProxyConfig,
    ) -> SdResult<Self> {
        let client = sd_net::build_client(proxy, &user_agent(), Duration::from_secs(30))
            .map_err(SdError::Message)?;
        Ok(Self {
            api_key: api_key.trim().to_string(),
            api_base: api_base.trim_end_matches('/').to_string(),
            download_base: download_base.trim_end_matches('/').to_string(),
            client,
        })
    }

    pub fn has_key(&self) -> bool {
        !self.api_key.is_empty()
    }

    fn get_json(&self, url: &str) -> SdResult<serde_json::Value> {
        let resp = self
            .client
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .map_err(|e| provider_err(e.to_string()))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| provider_err(e.to_string()))?;
        let value: serde_json::Value =
            serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
        if !status.is_success() {
            return Err(api_http_error(status.as_u16(), &value));
        }
        Ok(value)
    }
}

fn provider_err(detail: String) -> SdError {
    SdError::Provider {
        provider: "SubDL".to_string(),
        detail,
    }
}

/// Turn an HTTP error + JSON body into one clear line. The API key
/// itself is never echoed.
fn api_http_error(status: u16, body: &serde_json::Value) -> SdError {
    let code = body
        .get("error")
        .and_then(|e| e.as_str())
        .unwrap_or("")
        .to_string();
    let message = body
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();
    match status {
        401 | 403 => provider_err(format!(
            "API key rejected (HTTP {status}{}) — check the key in Settings > Providers",
            if code.is_empty() {
                String::new()
            } else {
                format!(" {code}")
            }
        )),
        429 => SdError::ProviderBusy {
            provider: "SubDL".to_string(),
            detail:
                "daily quota exceeded (HTTP 429); free tier is 2,000 searches + 50 downloads/day"
                    .into(),
        },
        _ => provider_err(format!(
            "request failed: HTTP {status}{}{}",
            if code.is_empty() {
                String::new()
            } else {
                format!(" {code}")
            },
            if message.is_empty() {
                String::new()
            } else {
                format!(": {message}")
            }
        )),
    }
}

/// App ISO code -> SubDL language code. SubDL mostly uses uppercase
/// ISO 639-1 (`EN`, `FA` — both confirmed in the official docs);
/// the region variants below are best-effort (the official language
/// list page 404'd on 2026-12-16).
pub fn to_subdl_language(code: &str) -> String {
    match code.trim().to_ascii_lowercase().as_str() {
        "pt-br" => "BR_PT".to_string(),
        "zh-cn" => "ZH".to_string(),
        "zh-tw" => "TW_ZH".to_string(),
        other => other.to_ascii_uppercase(),
    }
}

/// SubDL `lang`/`language` value -> app ISO code, best effort.
/// Accepts codes (`EN`, `FA`, `BR_PT`) and names (`English`,
/// `Farsi/Persian`).
pub fn from_subdl_language(value: &str) -> Option<String> {
    let v = value.trim();
    if v.is_empty() {
        return None;
    }
    match v.to_ascii_uppercase().replace('-', "_").as_str() {
        "BR_PT" | "PT_BR" | "PB" | "POB" => return Some("pt-br".to_string()),
        "TW_ZH" | "ZH_TW" => return Some("zh-tw".to_string()),
        "ZH" | "ZH_CN" | "ZE" => return Some("zh-cn".to_string()),
        "FA" | "PER" | "FAS" | "FARSI" | "PERSIAN" | "FARSI/PERSIAN" => {
            return Some("fa".to_string())
        }
        _ => {}
    }
    if let Some(lang) = language_by_code(&v.to_ascii_lowercase()) {
        return Some(lang.code.to_string());
    }
    // Full English name, e.g. "Portuguese (Brazil)".
    language_by_code(v).map(|l| l.code.to_string())
}

/// Percent-encode one query value.
pub fn encode_query(s: &str) -> String {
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

/// Build the v1 search URL. The key is a query parameter (documented
/// for v1); callers must not log the result.
pub fn search_url(api_base: &str, api_key: &str, query: &SearchQuery) -> String {
    let mut params: Vec<(String, String)> = vec![("api_key".into(), api_key.to_string())];
    if let Some(imdb) = query.imdb_id.as_deref().filter(|s| !s.trim().is_empty()) {
        params.push(("imdb_id".into(), imdb.trim().to_string()));
    } else {
        params.push(("film_name".into(), query.title.clone()));
        if let Some(year) = query.year {
            params.push(("year".into(), year.to_string()));
        }
    }
    let is_tv = query.season.is_some() || query.episode.is_some();
    params.push(("type".into(), if is_tv { "tv" } else { "movie" }.into()));
    if let Some(season) = query.season {
        params.push(("season_number".into(), season.to_string()));
    }
    if let Some(episode) = query.episode {
        params.push(("episode_number".into(), episode.to_string()));
    }
    if !query.languages.is_empty() {
        let langs: Vec<String> = query
            .languages
            .iter()
            .map(|c| to_subdl_language(c))
            .collect();
        params.push(("languages".into(), langs.join(",")));
    }
    params.push(("subs_per_page".into(), "30".into()));
    params.push(("releases".into(), "1".into()));
    params.push(("client".into(), "custom_integration".into()));
    let qs: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{}={}", k, encode_query(v)))
        .collect();
    format!(
        "{}/api/v1/subtitles?{}",
        api_base.trim_end_matches('/'),
        qs.join("&")
    )
}

/// Absolute, keyless download URL for a subtitle `url` from the API
/// (relative `/subtitle/….zip`, or already absolute).
pub fn download_url(download_base: &str, url: &str) -> String {
    let url = url.trim();
    if url.starts_with("http://") || url.starts_with("https://") {
        url.to_string()
    } else if let Some(rest) = url.strip_prefix('/') {
        format!("{}/{}", download_base.trim_end_matches('/'), rest)
    } else {
        format!("{}/{}", download_base.trim_end_matches('/'), url)
    }
}

/// Append the API key to a download URL at request time only.
pub fn authenticated_download_url(url: &str, api_key: &str) -> String {
    if api_key.trim().is_empty() {
        return url.to_string();
    }
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}api_key={}", encode_query(api_key.trim()))
}

fn str_field<'a>(obj: &'a serde_json::Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .filter_map(|k| obj.get(k).and_then(|v| v.as_str()))
        .find(|s| !s.trim().is_empty())
}

fn u64_field(obj: &serde_json::Value, keys: &[&str]) -> Option<u64> {
    keys.iter().filter_map(|k| obj.get(k)).find_map(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
    })
}

fn bool_field(obj: &serde_json::Value, keys: &[&str]) -> bool {
    keys.iter()
        .filter_map(|k| obj.get(k))
        .any(|v| v.as_bool().unwrap_or(false) || v.as_u64() == Some(1))
}

/// First usable release name from a `releases=1` list, whose items
/// may be plain strings or objects.
fn first_release_name(sub: &serde_json::Value) -> Option<String> {
    let releases = sub.get("releases")?.as_array()?;
    for item in releases {
        if let Some(s) = item.as_str().filter(|s| !s.trim().is_empty()) {
            return Some(s.trim().to_string());
        }
        if let Some(s) = str_field(item, &["release_name", "release", "name"]) {
            return Some(s.trim().to_string());
        }
    }
    None
}

/// Parse a v1 search response into candidates. Tolerant: missing
/// fields are fine, entries without a download `url` are skipped,
/// languages outside the query are dropped (the API filters too,
/// this is belt-and-braces), and a `{status:false}` "can't find"
/// answer is an empty result, not an error.
pub fn parse_response(
    value: &serde_json::Value,
    query: &SearchQuery,
    download_base: &str,
) -> SdResult<Vec<SubtitleCandidate>> {
    if value.get("status").and_then(|s| s.as_bool()) == Some(false) {
        let error = str_field(value, &["error", "message"]).unwrap_or("unknown error");
        let lower = error.to_ascii_lowercase();
        if lower.contains("can't find")
            || lower.contains("cant find")
            || lower.contains("not found")
            || lower.contains("no subtitle")
        {
            return Ok(vec![]);
        }
        return Err(provider_err(error.to_string()));
    }
    let Some(subs) = value.get("subtitles").and_then(|s| s.as_array()) else {
        return Ok(vec![]);
    };
    let wanted: Vec<String> = query
        .languages
        .iter()
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let mut out = Vec::new();
    for sub in subs {
        let Some(url) = str_field(sub, &["url", "download_url", "downloadUrl"]) else {
            continue;
        };
        // Language: `lang` code first, then `language` name/code.
        let language = str_field(sub, &["lang", "language", "language_code"])
            .and_then(from_subdl_language)
            .or_else(|| wanted.first().cloned());
        let Some(language) = language else { continue };
        if !wanted.is_empty() && !wanted.iter().any(|w| w == &language) {
            continue;
        }
        let full_season = bool_field(sub, &["full_season", "fullSeason"]);
        // Episode sanity: the API filters by episode_number, but a
        // pack whose range excludes the episode, or a single
        // subtitle for another episode, must not slip through.
        if let (Some(want_ep), Some(ep)) = (query.episode, u64_field(sub, &["episode"])) {
            if full_season {
                let from = u64_field(sub, &["episode_from", "episode_start"]);
                let end = u64_field(sub, &["episode_end", "episode_to"]);
                if let (Some(from), Some(end)) = (from, end) {
                    if (want_ep as u64) < from || (want_ep as u64) > end {
                        continue;
                    }
                }
            } else if ep != 0 && ep != want_ep as u64 {
                continue;
            }
        }
        if let (Some(want_season), Some(season)) = (query.season, u64_field(sub, &["season"])) {
            if season != 0 && season != want_season as u64 {
                continue;
            }
        }

        let mut release = str_field(sub, &["release_name", "releaseName", "release"])
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        // Generic pack names carry no release tags; the releases
        // list (releases=1) usually has the real one.
        if release.is_empty() || release.eq_ignore_ascii_case("season pack") {
            if let Some(real) = first_release_name(sub) {
                release = real;
            }
        }
        let name = str_field(sub, &["name", "file_name", "filename"]).map(|s| s.trim().to_string());
        if release.is_empty() {
            release = name
                .as_deref()
                .map(|n| {
                    n.trim_end_matches(".zip")
                        .trim_end_matches(".rar")
                        .to_string()
                })
                .unwrap_or_default();
        }

        let mut c = SubtitleCandidate::new(url.trim().to_string(), "subdl", &language);
        c.release = release;
        c.file_name = name;
        c.download_count =
            u64_field(sub, &["downloads", "download_count", "downloadCount"]).unwrap_or(0);
        c.hearing_impaired = bool_field(sub, &["hi", "hearing_impaired", "hearingImpaired"]);
        c.foreign_parts_only = bool_field(sub, &["foreign_parts_only", "foreignPartsOnly"]);
        c.season_pack = full_season;
        c.uploader = str_field(sub, &["author", "uploader", "username"]).map(|s| s.to_string());
        // Keyless URL only — the key is appended in download().
        c.download_url = Some(download_url(download_base, url));
        out.push(c);
    }
    Ok(out)
}

/// Test an API key with one cheap account call
/// (`GET /api/v1/me`, documented in the classic docs). For the GUI
/// Settings page (step 3). Returns a human summary on success.
pub fn test_api_key(api_key: &str, proxy: &ProxyConfig) -> Result<String, String> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err(format!("SubDL {NO_KEY_MESSAGE}"));
    }
    let provider = SubdlProvider::new(key.to_string(), proxy).map_err(|e| e.to_string())?;
    let url = format!(
        "{}/api/v1/me?api_key={}",
        provider.api_base,
        encode_query(key)
    );
    let value = provider.get_json(&url).map_err(|e| e.to_string())?;
    if value.get("status").and_then(|s| s.as_bool()) == Some(false) {
        let error = str_field(&value, &["error", "message"]).unwrap_or("unknown error");
        return Err(format!("SubDL API key test failed: {error}"));
    }
    Ok(summarize_account(&value))
}

/// Best-effort one-line summary of a `/me` response: plan/tier and
/// any quota/remaining/limit numbers found at the top level or one
/// object deep. Unknown shapes still report success.
pub fn summarize_account(value: &serde_json::Value) -> String {
    let mut parts: Vec<String> = vec!["SubDL API key OK".to_string()];
    let mut visit = |obj: &serde_json::Value| {
        if let Some(map) = obj.as_object() {
            for (k, v) in map {
                let key = k.to_ascii_lowercase();
                let interesting = key.contains("plan")
                    || key.contains("tier")
                    || key.contains("quota")
                    || key.contains("remaining")
                    || key.contains("limit")
                    || key.contains("usage")
                    || key.contains("used");
                if interesting {
                    if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                        parts.push(format!("{k}: {s}"));
                    } else if let Some(n) = v.as_u64() {
                        parts.push(format!("{k}: {n}"));
                    }
                }
            }
        }
    };
    visit(value);
    if let Some(map) = value.as_object() {
        for v in map.values() {
            if v.is_object() {
                visit(v);
            }
        }
    }
    parts.dedup();
    parts.join(" · ")
}

impl SubtitleProvider for SubdlProvider {
    fn id(&self) -> &str {
        "subdl"
    }
    fn name(&self) -> &'static str {
        "SubDL"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            search: true,
            download: true,
            upload: false,
            needs_api_key: true,
            tv_only: false,
            hash_based: false,
        }
    }

    fn search(&self, query: &SearchQuery) -> SdResult<Vec<SubtitleCandidate>> {
        if !self.has_key() {
            return Err(SdError::Message(NO_KEY_MESSAGE.to_string()));
        }
        if query.title.trim().is_empty() && query.imdb_id.is_none() {
            return Ok(vec![]);
        }
        let url = search_url(&self.api_base, &self.api_key, query);
        let value = self.get_json(&url)?;
        parse_response(&value, query, &self.download_base)
    }

    fn download(&self, candidate: &SubtitleCandidate) -> SdResult<DownloadedSubtitle> {
        if !self.has_key() {
            return Err(SdError::Message(NO_KEY_MESSAGE.to_string()));
        }
        let base_url = candidate
            .download_url
            .clone()
            .unwrap_or_else(|| download_url(&self.download_base, &candidate.id));
        let url = authenticated_download_url(&base_url, &self.api_key);
        let resp = self
            .client
            .get(&url)
            .send()
            .map_err(|e| provider_err(e.to_string()))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().unwrap_or_default();
            let value: serde_json::Value =
                serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
            return Err(api_http_error(status.as_u16(), &value));
        }
        let file_name = candidate.file_name.clone().or_else(|| {
            base_url
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
        });
        let bytes = resp
            .bytes()
            .map_err(|e| provider_err(e.to_string()))?
            .to_vec();
        if bytes.is_empty() {
            return Err(provider_err("download returned no data".into()));
        }
        Ok(DownloadedSubtitle { bytes, file_name })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(title: &str, languages: &[&str]) -> SearchQuery {
        SearchQuery {
            title: title.to_string(),
            languages: languages.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn language_mapping_both_ways() {
        assert_eq!(to_subdl_language("en"), "EN");
        assert_eq!(to_subdl_language("fa"), "FA");
        assert_eq!(to_subdl_language("pt-br"), "BR_PT");
        assert_eq!(from_subdl_language("EN").as_deref(), Some("en"));
        assert_eq!(from_subdl_language("FA").as_deref(), Some("fa"));
        assert_eq!(from_subdl_language("BR_PT").as_deref(), Some("pt-br"));
        assert_eq!(from_subdl_language("Farsi/Persian").as_deref(), Some("fa"));
        assert_eq!(from_subdl_language("English").as_deref(), Some("en"));
        assert_eq!(from_subdl_language(""), None);
    }

    #[test]
    fn search_url_movie_tv_and_imdb() {
        let mut q = query("Dune Part Two", &["en", "fa"]);
        q.year = Some(2024);
        let url = search_url(API_BASE, "KEY", &q);
        assert!(url.starts_with("https://api.subdl.com/api/v1/subtitles?api_key=KEY"));
        assert!(url.contains("film_name=Dune%20Part%20Two"));
        assert!(url.contains("year=2024"));
        assert!(url.contains("type=movie"));
        assert!(url.contains("languages=EN%2CFA"));
        assert!(url.contains("subs_per_page=30"));

        let mut tv = query("Hannibal", &["fa"]);
        tv.season = Some(1);
        tv.episode = Some(1);
        tv.imdb_id = Some("tt2243973".into());
        let url = search_url(API_BASE, "KEY", &tv);
        assert!(url.contains("imdb_id=tt2243973"));
        assert!(!url.contains("film_name"));
        assert!(url.contains("type=tv"));
        assert!(url.contains("season_number=1"));
        assert!(url.contains("episode_number=1"));
    }

    #[test]
    fn download_url_construction_never_embeds_key_in_candidate() {
        assert_eq!(
            download_url(DOWNLOAD_BASE, "/subtitle/3197651-3213944.zip"),
            "https://dl.subdl.com/subtitle/3197651-3213944.zip"
        );
        assert_eq!(
            authenticated_download_url("https://dl.subdl.com/subtitle/x.zip", "k e y"),
            "https://dl.subdl.com/subtitle/x.zip?api_key=k%20e%20y"
        );
        assert_eq!(
            authenticated_download_url("https://dl.subdl.com/subtitle/x.zip", ""),
            "https://dl.subdl.com/subtitle/x.zip"
        );
    }

    #[test]
    fn parse_movie_response_documented_shape() {
        // Field names per https://subdl.com/api-doc (2026-12-16).
        let json: serde_json::Value = serde_json::from_str(
            r#"{"status":true,
                "results":[{"imdb_id":"tt1160419","tmdb_id":438631,"type":"movie",
                             "name":"Dune","sd_id":123,"first_air_date":null,"year":2021}],
                "subtitles":[
                  {"release_name":"Dune.2021.1080p.WEB-DL.x265-GRP","name":"Dune.2021.zip",
                   "lang":"EN","language":"English","url":"/subtitle/111-222.zip",
                   "author":"someone","season":0,"episode":0,"hi":false,"full_season":false},
                  {"release_name":"Dune.2021.BluRay.x264-OTHER","name":"x.zip",
                   "lang":"FA","language":"Farsi/Persian","url":"/subtitle/333.zip",
                   "author":"translator","hi":true,"full_season":false},
                  {"release_name":"no url entry","lang":"EN"},
                  {"release_name":"Dune.2021.German","lang":"DE","url":"/subtitle/444.zip"}
                ]}"#,
        )
        .unwrap();
        let cands = parse_response(&json, &query("Dune", &["en", "fa"]), DOWNLOAD_BASE).unwrap();
        // German dropped (not wanted), url-less entry skipped.
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0].provider_id, "subdl");
        assert_eq!(cands[0].language, "en");
        assert_eq!(cands[0].release, "Dune.2021.1080p.WEB-DL.x265-GRP");
        assert_eq!(
            cands[0].download_url.as_deref(),
            Some("https://dl.subdl.com/subtitle/111-222.zip")
        );
        assert_eq!(cands[0].uploader.as_deref(), Some("someone"));
        assert!(!cands[0].season_pack);
        assert_eq!(cands[1].language, "fa");
        assert!(cands[1].hearing_impaired);
    }

    #[test]
    fn parse_tv_episode_and_full_season_pack() {
        let json: serde_json::Value = serde_json::from_str(
            r#"{"status":true,"results":[{"name":"Hannibal","type":"tv"}],
                "subtitles":[
                  {"release_name":"Hannibal.S01E01.720p.HDTV.x264-DIMENSION",
                   "name":"a.zip","lang":"FA","url":"/subtitle/1.zip",
                   "season":1,"episode":1,"hi":false,"full_season":false},
                  {"release_name":"Hannibal.S01E02.720p.HDTV.x264-DIMENSION",
                   "name":"b.zip","lang":"FA","url":"/subtitle/2.zip",
                   "season":1,"episode":2,"hi":false,"full_season":false},
                  {"release_name":"Season Pack","name":"Season.Pack.zip",
                   "lang":"EN","url":"/subtitle/3.zip","season":1,"episode":1,
                   "episode_from":1,"episode_end":13,"hi":false,"full_season":true,
                   "releases":["Hannibal.S01.1080p.Bluray.x265-HiQVE"]},
                  {"release_name":"Season Pack","name":"other.zip",
                   "lang":"EN","url":"/subtitle/4.zip","season":2,"episode":1,
                   "episode_from":1,"episode_end":13,"hi":false,"full_season":true}
                ]}"#,
        )
        .unwrap();
        let mut q = query("Hannibal", &["en", "fa"]);
        q.season = Some(1);
        q.episode = Some(1);
        let cands = parse_response(&json, &q, DOWNLOAD_BASE).unwrap();
        // Wrong episode and wrong-season pack are dropped.
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0].language, "fa");
        assert!(!cands[0].season_pack);
        assert!(cands[1].season_pack);
        // Generic "Season Pack" replaced by the real release name.
        assert_eq!(cands[1].release, "Hannibal.S01.1080p.Bluray.x265-HiQVE");
    }

    #[test]
    fn parse_error_and_not_found() {
        let not_found: serde_json::Value =
            serde_json::from_str(r#"{"status":false,"error":"can't find subtitles"}"#).unwrap();
        assert!(
            parse_response(&not_found, &query("X", &["en"]), DOWNLOAD_BASE)
                .unwrap()
                .is_empty()
        );
        let other: serde_json::Value =
            serde_json::from_str(r#"{"status":false,"error":"not_authorized"}"#).unwrap();
        let err = parse_response(&other, &query("X", &["en"]), DOWNLOAD_BASE).unwrap_err();
        assert!(err.to_string().contains("not_authorized"));
    }

    #[test]
    fn no_key_search_is_one_clear_error() {
        let provider = SubdlProvider::new(String::new(), &ProxyConfig::default()).unwrap();
        assert!(!provider.has_key());
        assert!(provider.capabilities().needs_api_key);
        let err = provider.search(&query("Dune", &["en"])).unwrap_err();
        assert_eq!(err.to_string(), NO_KEY_MESSAGE);
        assert!(err.to_string().contains("Settings > Providers"));
        // test_api_key with an empty key fails without any request.
        assert!(test_api_key("  ", &ProxyConfig::default())
            .unwrap_err()
            .contains("free API key"));
    }

    #[test]
    fn account_summary_is_tolerant() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"status":true,"plan":"free","usage":{"requests_used":12,"quota":2000}}"#,
        )
        .unwrap();
        let s = summarize_account(&v);
        assert!(s.contains("API key OK"));
        assert!(s.contains("plan: free"));
        assert!(s.contains("quota: 2000"));
        assert_eq!(
            summarize_account(&serde_json::json!({"status": true})),
            "SubDL API key OK"
        );
    }
}
