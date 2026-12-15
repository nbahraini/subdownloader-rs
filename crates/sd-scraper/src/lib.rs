//! Generic, data-driven subtitle-site scraper.
//!
//! One engine, many sites: a [`SiteDefinition`] (stored in the user
//! config, import/export as JSON) describes a site's search URL template
//! and how to extract result rows / download links — via CSS selectors,
//! regexes, or **zero-config auto-extraction** (paste a search URL
//! template and subtitle download links `.srt/.zip/.gz/.ass` are found
//! automatically on result/detail pages).
//!
//! Hard limits, by design: public pages only. No CAPTCHA solving or
//! bypass, no login automation, no paywall/VIP circumvention, no
//! credential use. Honest User-Agent, per-site request delay
//! (default 1 req/s), HTTP 429 is surfaced with its Retry-After instead
//! of being hammered through.

use sd_core::{
    lang3, language_by_code, user_agent, SdError, SdResult, SiteDefinition, SubtitleCandidate,
};
use sd_providers::{Capabilities, DownloadedSubtitle, SearchQuery, SubtitleProvider};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct SiteProvider {
    def: SiteDefinition,
    provider_id: String,
    client: reqwest::blocking::Client,
    last_request: Mutex<Option<Instant>>,
}

impl SiteProvider {
    pub fn new(def: SiteDefinition) -> Self {
        let ua = def
            .user_agent
            .clone()
            .unwrap_or_else(|| format!("{} (+https://subdownloader.net/)", user_agent()));
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent(ua)
            .build()
            .expect("reqwest client");
        let provider_id = def.provider_id();
        Self {
            def,
            provider_id,
            client,
            last_request: Mutex::new(None),
        }
    }

    pub fn definition(&self) -> &SiteDefinition {
        &self.def
    }

    fn err(&self, detail: String) -> SdError {
        SdError::Provider {
            provider: self.def.name.clone(),
            detail,
        }
    }

    /// Per-site rate limit: at most one request per `delay_ms`.
    fn throttle(&self) {
        if self.def.delay_ms == 0 {
            return;
        }
        let mut last = self.last_request.lock().unwrap();
        if let Some(prev) = *last {
            let wait = Duration::from_millis(self.def.delay_ms).saturating_sub(prev.elapsed());
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
        }
        *last = Some(Instant::now());
    }

    fn get(&self, url: &str) -> SdResult<(u16, reqwest::header::HeaderMap, Vec<u8>)> {
        self.throttle();
        let resp = self
            .client
            .get(url)
            .send()
            .map_err(|e| self.err(e.to_string()))?;
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        if status == 429 {
            let retry = headers
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("unknown");
            return Err(SdError::ProviderBusy {
                provider: self.def.name.clone(),
                detail: format!("rate limited (HTTP 429), Retry-After: {retry}"),
            });
        }
        let body = resp.bytes().map_err(|e| self.err(e.to_string()))?.to_vec();
        Ok((status, headers, body))
    }

    fn get_html(&self, url: &str) -> SdResult<String> {
        let (status, _h, body) = self.get(url)?;
        if status == 401 || status == 403 {
            return Err(self.err(format!(
                "HTTP {status} — site is bot-blocking or requires login/JS; not bypassed"
            )));
        }
        if !(200..300).contains(&status) {
            return Err(self.err(format!("HTTP {status} for {url}")));
        }
        Ok(String::from_utf8_lossy(&body).into_owned())
    }

    /// Run the definition against a query. Also used by GUI "Test search".
    pub fn search_site(&self, query: &SearchQuery) -> SdResult<Vec<SubtitleCandidate>> {
        let template_has_lang = self.def.search_url_template.contains("{lang");
        let languages: Vec<String> = if query.languages.is_empty() {
            vec!["en".to_string()]
        } else {
            query.languages.clone()
        };
        let mut out = Vec::new();
        if template_has_lang {
            for lang in &languages {
                out.extend(self.search_once(query, lang)?);
            }
        } else {
            let lang = languages[0].clone();
            out.extend(self.search_once(query, &lang)?);
        }
        // Keep only wanted languages when we could detect them.
        out.retain(|c| {
            languages
                .iter()
                .any(|l| l.eq_ignore_ascii_case(&c.language))
        });
        Ok(out)
    }

    fn search_once(&self, query: &SearchQuery, language: &str) -> SdResult<Vec<SubtitleCandidate>> {
        let use_hash = query.moviehash.is_some() && self.def.hash_url_template.is_some();
        let template = if use_hash {
            self.def.hash_url_template.as_deref().unwrap()
        } else {
            &self.def.search_url_template
        };
        let url = expand_template(template, query, language);
        let html = self.get_html(&url)?;
        let rows = parse_results(&self.def, &html, &url, language);
        let mut out = Vec::new();
        for row in rows.into_iter().take(25) {
            match self.resolve_row(row, query, language, use_hash) {
                Ok(Some(c)) => out.push(c),
                Ok(None) => {}
                Err(e) => {
                    // One bad detail page shouldn't sink the search.
                    if out.is_empty() {
                        return Err(e);
                    }
                }
            }
        }
        Ok(out)
    }

    fn resolve_row(
        &self,
        row: RawRow,
        _query: &SearchQuery,
        language: &str,
        hash_search: bool,
    ) -> SdResult<Option<SubtitleCandidate>> {
        let download_url = if let Some(direct) = row.download_url.clone() {
            Some(direct)
        } else if !self.def.download_url_template.is_empty() {
            Some(expand_download_template(
                &self.def.download_url_template,
                &row,
                language,
            ))
        } else if self.def.detail_step {
            let detail_html = self.get_html(&row.link)?;
            extract_download_link(&self.def, &detail_html, &row.link)
        } else {
            None
        };
        let Some(download_url) = download_url else {
            return Ok(None);
        };
        let lang = row
            .language
            .as_deref()
            .and_then(detect_language)
            .unwrap_or_else(|| language.to_string());
        let mut c = SubtitleCandidate::new(download_url.clone(), self.provider_id.clone(), &lang);
        c.release = row.title.clone();
        c.download_count = row.downloads.unwrap_or(0);
        c.download_url = Some(download_url);
        c.hash_match = hash_search;
        Ok(Some(c))
    }
}

impl SubtitleProvider for SiteProvider {
    fn id(&self) -> &str {
        &self.provider_id
    }
    fn name(&self) -> &'static str {
        // Site names are dynamic; leak-free approach: capabilities/display
        // use the definition name via provider_id in candidate lists.
        "Website"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            search: true,
            download: true,
            upload: false,
            needs_api_key: false,
            tv_only: false,
            hash_based: self.def.hash_url_template.is_some(),
        }
    }
    fn search(&self, query: &SearchQuery) -> SdResult<Vec<SubtitleCandidate>> {
        self.search_site(query)
    }
    fn download(&self, candidate: &SubtitleCandidate) -> SdResult<DownloadedSubtitle> {
        let url = candidate
            .download_url
            .as_deref()
            .ok_or_else(|| self.err("candidate has no download URL".into()))?;
        let (status, headers, body) = self.get(url)?;
        if !(200..300).contains(&status) {
            return Err(self.err(format!("download failed: HTTP {status}")));
        }
        let file_name = headers
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| {
                v.split(';').find_map(|part| {
                    part.trim()
                        .strip_prefix("filename=")
                        .map(|s| s.trim().trim_matches('"').to_string())
                })
            })
            .or_else(|| {
                reqwest::Url::parse(url).ok().and_then(|u| {
                    u.path_segments()
                        .and_then(|mut s| s.next_back())
                        .filter(|s| s.contains('.'))
                        .map(|s| s.to_string())
                })
            });
        Ok(DownloadedSubtitle {
            bytes: body,
            file_name,
        })
    }
}

/// Display name helper (trait `name()` is static; UIs use this).
pub fn site_display_name(def: &SiteDefinition) -> String {
    if def.verified {
        def.name.clone()
    } else {
        format!("{} (unverified)", def.name)
    }
}

// ------------------------------------------------------------- templating

pub fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn expand_template(template: &str, query: &SearchQuery, language: &str) -> String {
    let lang_name = language_by_code(language)
        .map(|l| l.name)
        .unwrap_or(language);
    let title_query = {
        let mut q = query.title.clone();
        if let (Some(s), Some(e)) = (query.season, query.episode) {
            q.push_str(&format!(" S{s:02}E{e:02}"));
        } else if let Some(y) = query.year {
            q.push_str(&format!(" {y}"));
        }
        q
    };
    template
        .replace("{query}", &url_encode(&title_query))
        .replace("{title}", &url_encode(&query.title))
        .replace(
            "{year}",
            &query.year.map(|y| y.to_string()).unwrap_or_default(),
        )
        .replace(
            "{season}",
            &query.season.map(|s| s.to_string()).unwrap_or_default(),
        )
        .replace(
            "{episode}",
            &query.episode.map(|e| e.to_string()).unwrap_or_default(),
        )
        .replace("{imdb}", query.imdb_id.as_deref().unwrap_or_default())
        .replace("{hash}", query.moviehash.as_deref().unwrap_or_default())
        .replace("{lang_name}", &url_encode(lang_name))
        .replace("{lang3}", lang3(language))
        .replace("{lang}", language)
}

fn expand_download_template(template: &str, row: &RawRow, language: &str) -> String {
    let id = row
        .id
        .clone()
        .or_else(|| {
            row.link
                .split(|c: char| !c.is_ascii_digit())
                .filter(|s| s.len() >= 3)
                .max_by_key(|s| s.len())
                .map(|s| s.to_string())
        })
        .unwrap_or_default();
    template
        .replace("{id}", &id)
        .replace("{detail}", &row.link)
        .replace("{lang3}", lang3(language))
        .replace("{lang}", language)
}

// ---------------------------------------------------------------- parsing

#[derive(Debug, Clone, PartialEq)]
pub struct RawRow {
    pub title: String,
    pub link: String,
    pub download_url: Option<String>,
    pub language: Option<String>,
    pub downloads: Option<u64>,
    pub id: Option<String>,
}

fn absolutize(base: &str, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") {
        return href.to_string();
    }
    match reqwest::Url::parse(base).and_then(|b| b.join(href)) {
        Ok(u) => u.to_string(),
        Err(_) => href.to_string(),
    }
}

fn parse_downloads(text: &str) -> Option<u64> {
    let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Detect a language code/name inside free text ("English", "fa", ...).
pub fn detect_language(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    for lang in sd_core::LANGUAGES {
        if lower.contains(&lang.name.to_ascii_lowercase()) {
            return Some(lang.code.to_string());
        }
    }
    for token in lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
        if let Some(lang) = language_by_code(token) {
            if token.len() <= 5 {
                return Some(lang.code.to_string());
            }
        }
    }
    None
}

const SUBTITLE_EXTS: &[&str] = &[
    ".srt", ".zip", ".gz", ".ass", ".ssa", ".vtt", ".sub", ".rar", ".7z",
];

fn looks_like_subtitle_download(href: &str) -> bool {
    let lower = href.to_ascii_lowercase();
    let path = lower.split(['?', '#']).next().unwrap_or(&lower);
    SUBTITLE_EXTS.iter().any(|e| path.ends_with(e))
        || lower.contains("subtitleserve")
        || lower.contains("/download")
}

/// Parse a search-results page per the definition: selectors first, then
/// regex, then zero-config auto-extraction.
pub fn parse_results(
    def: &SiteDefinition,
    html: &str,
    page_url: &str,
    _language: &str,
) -> Vec<RawRow> {
    if !def.row_selector.is_empty() {
        let rows = parse_with_selectors(def, html, page_url);
        if !rows.is_empty() {
            return rows;
        }
    }
    if !def.result_regex.is_empty() {
        let rows = parse_with_regex(def, html, page_url);
        if !rows.is_empty() {
            return rows;
        }
    }
    auto_extract(html, page_url)
}

fn parse_with_selectors(def: &SiteDefinition, html: &str, page_url: &str) -> Vec<RawRow> {
    let doc = scraper::Html::parse_document(html);
    let Ok(row_sel) = scraper::Selector::parse(&def.row_selector) else {
        return vec![];
    };
    let link_sel = if def.link_selector.is_empty() {
        scraper::Selector::parse("a[href]").unwrap()
    } else {
        match scraper::Selector::parse(&def.link_selector) {
            Ok(s) => s,
            Err(_) => return vec![],
        }
    };
    let title_sel = if def.title_selector.is_empty() {
        None
    } else {
        scraper::Selector::parse(&def.title_selector).ok()
    };
    let lang_sel = if def.language_selector.is_empty() {
        None
    } else {
        scraper::Selector::parse(&def.language_selector).ok()
    };
    let dl_sel = if def.downloads_selector.is_empty() {
        None
    } else {
        scraper::Selector::parse(&def.downloads_selector).ok()
    };

    let mut out = Vec::new();
    for row in doc.select(&row_sel) {
        let Some(link_el) = row.select(&link_sel).next() else {
            continue;
        };
        let Some(href) = link_el.value().attr("href") else {
            continue;
        };
        let title = title_sel
            .as_ref()
            .and_then(|s| row.select(s).next())
            .map(|el| el.text().collect::<String>().trim().to_string())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| link_el.text().collect::<String>().trim().to_string());
        let row_text = row.text().collect::<String>();
        let language = lang_sel
            .as_ref()
            .and_then(|s| row.select(s).next())
            .map(|el| el.text().collect::<String>())
            .or_else(|| detect_language(&row_text));
        let downloads = dl_sel
            .as_ref()
            .and_then(|s| row.select(s).next())
            .and_then(|el| parse_downloads(&el.text().collect::<String>()));
        let link = absolutize(page_url, href);
        let download_url = if looks_like_subtitle_download(&link) {
            Some(link.clone())
        } else {
            None
        };
        out.push(RawRow {
            title: if title.is_empty() {
                row_text.trim().chars().take(120).collect()
            } else {
                title
            },
            link,
            download_url,
            language,
            downloads,
            id: None,
        });
    }
    out
}

fn parse_with_regex(def: &SiteDefinition, html: &str, page_url: &str) -> Vec<RawRow> {
    let Ok(re) = regex::Regex::new(&def.result_regex) else {
        return vec![];
    };
    let mut out = Vec::new();
    for caps in re.captures_iter(html) {
        let Some(link) = caps.name("link").or_else(|| caps.get(1)) else {
            continue;
        };
        let link = absolutize(page_url, link.as_str());
        out.push(RawRow {
            title: caps
                .name("title")
                .map(|m| m.as_str().trim().to_string())
                .unwrap_or_default(),
            download_url: if looks_like_subtitle_download(&link) {
                Some(link.clone())
            } else {
                None
            },
            link,
            language: caps.name("lang").map(|m| m.as_str().to_string()),
            downloads: caps
                .name("downloads")
                .and_then(|m| parse_downloads(m.as_str())),
            id: caps.name("id").map(|m| m.as_str().to_string()),
        });
    }
    out
}

/// Zero-config: every subtitle-looking download link on the page; if none,
/// links that look like subtitle/detail pages (followed by detail step).
pub fn auto_extract(html: &str, page_url: &str) -> Vec<RawRow> {
    let doc = scraper::Html::parse_document(html);
    let sel = scraper::Selector::parse("a[href]").unwrap();
    let mut direct = Vec::new();
    let mut detail = Vec::new();
    for el in doc.select(&sel) {
        let Some(href) = el.value().attr("href") else {
            continue;
        };
        if href.starts_with('#') || href.starts_with("javascript:") {
            continue;
        }
        let link = absolutize(page_url, href);
        let title = el.text().collect::<String>().trim().to_string();
        if looks_like_subtitle_download(&link) {
            direct.push(RawRow {
                title: if title.is_empty() {
                    link.rsplit('/').next().unwrap_or(&link).to_string()
                } else {
                    title
                },
                download_url: Some(link.clone()),
                link,
                language: detect_language(&el.text().collect::<String>()),
                downloads: None,
                id: None,
            });
        } else {
            let lower = link.to_ascii_lowercase();
            if (lower.contains("/subtitle") || lower.contains("/movie"))
                && !lower.contains("/search")
                && detail.len() < 10
            {
                detail.push(RawRow {
                    title,
                    link,
                    download_url: None,
                    language: None,
                    downloads: None,
                    id: None,
                });
            }
        }
    }
    if direct.is_empty() {
        detail
    } else {
        direct
    }
}

/// Find the download link on a detail page: selector, then regex, then
/// zero-config auto-extraction.
pub fn extract_download_link(def: &SiteDefinition, html: &str, page_url: &str) -> Option<String> {
    if !def.download_link_selector.is_empty() {
        let doc = scraper::Html::parse_document(html);
        if let Ok(sel) = scraper::Selector::parse(&def.download_link_selector) {
            if let Some(el) = doc.select(&sel).next() {
                if let Some(href) = el.value().attr("href") {
                    return Some(absolutize(page_url, href));
                }
            }
        }
    }
    if !def.download_regex.is_empty() {
        if let Ok(re) = regex::Regex::new(&def.download_regex) {
            if let Some(caps) = re.captures(html) {
                if let Some(m) = caps.name("link").or_else(|| caps.get(1)) {
                    return Some(absolutize(page_url, m.as_str()));
                }
            }
        }
    }
    auto_extract(html, page_url)
        .into_iter()
        .find_map(|r| r.download_url)
}

// ------------------------------------------------------------ import/export

pub fn export_sites_json(sites: &[SiteDefinition]) -> SdResult<String> {
    serde_json::to_string_pretty(sites).map_err(|e| SdError::Invalid(e.to_string()))
}

pub fn import_sites_json(json: &str) -> SdResult<Vec<SiteDefinition>> {
    // Accept either a bare array or {"sites": [...]}.
    if let Ok(sites) = serde_json::from_str::<Vec<SiteDefinition>>(json) {
        return Ok(sites);
    }
    #[derive(serde::Deserialize)]
    struct Wrapper {
        sites: Vec<SiteDefinition>,
    }
    serde_json::from_str::<Wrapper>(json)
        .map(|w| w.sites)
        .map_err(|e| SdError::Invalid(format!("bad site definitions JSON: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OS_FIXTURE: &str = r#"<html><body>
      <table id="search_results">
        <tr class="change">
          <td><a href="/en/subtitles/1234567/movie-2024-fa">Movie.2024.1080p.WEB-DL-GalaxyRG</a></td>
          <td>Persian</td><td>1,234</td>
        </tr>
        <tr class="change">
          <td><a href="/en/subtitles/7654321/movie-2024-en">Movie.2024.720p.BluRay-YTS</a></td>
          <td>English</td><td>99</td>
        </tr>
      </table></body></html>"#;

    #[test]
    fn opensubtitles_org_fixture_selectors_and_regex() {
        let def = sd_core::builtin_sites()
            .into_iter()
            .find(|s| s.name.starts_with("OpenSubtitles.org"))
            .unwrap();
        let rows = parse_results(
            &def,
            OS_FIXTURE,
            "https://www.opensubtitles.org/en/search/",
            "fa",
        );
        assert_eq!(rows.len(), 2);
        assert!(rows[0].title.contains("GalaxyRG"));
        assert!(rows[0].link.contains("/en/subtitles/1234567/"));

        // Regex path alone (clear selectors).
        let mut regex_def = def.clone();
        regex_def.row_selector = String::new();
        let rows = parse_results(
            &regex_def,
            OS_FIXTURE,
            "https://www.opensubtitles.org/en/search/",
            "fa",
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id.as_deref(), Some("1234567"));

        // Download URL template builds subtitleserve link from id.
        let url = expand_download_template(&def.download_url_template, &rows[0], "fa");
        assert_eq!(
            url,
            "https://www.opensubtitles.org/en/subtitleserve/sub/1234567"
        );
    }

    #[test]
    fn zero_config_auto_extract() {
        let html = r#"<a href="/files/Movie.2024.fa.srt">Persian subtitle</a>
                      <a href="https://example.com/subs/movie-en.zip">English zip</a>
                      <a href="/about">About</a>"#;
        let rows = auto_extract(html, "https://example.com/search?q=movie");
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.download_url.is_some()));

        let detail_html = r#"<a href="/subtitles/42">Movie subtitle page</a>"#;
        let rows = auto_extract(detail_html, "https://example.com/search");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].download_url.is_none());
    }

    #[test]
    fn template_expansion() {
        let q = SearchQuery {
            title: "The Movie".into(),
            year: Some(2024),
            season: Some(1),
            episode: Some(2),
            imdb_id: Some("tt1234567".into()),
            moviehash: Some("0123456789abcdef".into()),
            languages: vec!["fa".into()],
            ..Default::default()
        };
        let url = expand_template(
            "https://x.test/s/{lang3}/{lang}/{lang_name}?q={query}&h={hash}&i={imdb}&y={year}&s={season}&e={episode}",
            &q,
            "fa",
        );
        assert!(url.contains("/per/fa/Persian"));
        assert!(url.contains("q=The+Movie+S01E02"));
        assert!(url.contains("h=0123456789abcdef"));
    }

    #[test]
    fn import_export_round_trip_and_unverified_builtins() {
        let sites = sd_core::builtin_sites();
        assert!(sites.iter().all(|s| !s.enabled && !s.verified));
        let json = export_sites_json(&sites).unwrap();
        let back = import_sites_json(&json).unwrap();
        assert_eq!(back.len(), sites.len());
        assert_eq!(back[0].name, sites[0].name);
        assert!(import_sites_json("not json").is_err());
    }

    #[test]
    fn detail_page_download_extraction() {
        let def = SiteDefinition::default();
        let html = r#"<a href="/dl/movie.fa.zip">Download</a>"#;
        assert_eq!(
            extract_download_link(&def, html, "https://x.test/subtitles/1").as_deref(),
            Some("https://x.test/dl/movie.fa.zip")
        );
    }
}
