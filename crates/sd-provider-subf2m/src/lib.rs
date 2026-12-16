//! Subf2m provider — keyless HTML scraping of public pages.
//!
//! Flow verified live from the build VM on 2026-12-16 (honest
//! `SubDownloader-RS v0.4.1` User-Agent, ~1 s between requests):
//!
//! * Search: `GET /subtitles/searchbytitle?query={title}&l=` →
//!   `.search-result li` entries linking to `/subtitles/<slug>`.
//!   TV seasons are separate results ("Hannibal - First Season
//!   (2013)", slug `hannibal-first-season`; also `-season-1`
//!   style slugs), so the picker matches title + season ordinal
//!   for TV and title + year for movies.
//! * Title page per language: `GET /subtitles/<slug>/<lang-slug>`
//!   (e.g. `english`, `farsi_persian` — Persian is plentiful:
//!   Hannibal S1 had 99 Farsi/Persian entries, Dune (2021) 35).
//!   An unknown language slug returns the full title page, so
//!   items are always filtered by the language segment of their
//!   download-page URL. Items are `li.item` with a
//!   `span.language`, a `ul.scrolllist` of release names, an
//!   uploader link, and `a.download.icon-download` →
//!   `/subtitles/<slug>/<lang>/<id>`.
//! * Download: the subtitle page's `#downloadButton` href
//!   (`…/<id>/download`) 302-redirects to a signed zip on the CDN;
//!   fetched with the subtitle page as Referer. Verified live:
//!   Hannibal S01E01 Farsi/Persian zip, 15,314 bytes, one .srt.
//!
//! Only the requested languages are returned (same convention as
//! Gestdown): if a language has no entries the result is simply
//! shorter, never padded with other languages. TV candidates are
//! filtered to the wanted episode; full-season packs covering the
//! episode are kept and flagged `season_pack`.

use sd_core::{user_agent, ProxyConfig, SdError, SdResult, SubtitleCandidate};
use sd_providers::{Capabilities, DownloadedSubtitle, SearchQuery, SubtitleProvider};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const DEFAULT_BASE: &str = "https://subf2m.co";
/// Minimum delay between requests to subf2m.co (rate limit).
pub const MIN_REQUEST_INTERVAL: Duration = Duration::from_millis(1000);
/// Candidate cap per language (list pages can hold 100+ entries).
pub const MAX_PER_LANGUAGE: usize = 50;

pub struct Subf2mProvider {
    base_url: String,
    client: reqwest::blocking::Client,
    last_request: Mutex<Option<Instant>>,
}

impl Subf2mProvider {
    pub fn new(proxy: &ProxyConfig) -> SdResult<Self> {
        Self::with_base(DEFAULT_BASE.to_string(), proxy)
    }

    pub fn with_base(base_url: String, proxy: &ProxyConfig) -> SdResult<Self> {
        let client = sd_net::build_client(proxy, &user_agent(), Duration::from_secs(30))
            .map_err(SdError::Message)?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            client,
            last_request: Mutex::new(None),
        })
    }

    fn throttle(&self) {
        let mut last = self.last_request.lock().unwrap();
        if let Some(at) = *last {
            let elapsed = at.elapsed();
            if elapsed < MIN_REQUEST_INTERVAL {
                std::thread::sleep(MIN_REQUEST_INTERVAL - elapsed);
            }
        }
        *last = Some(Instant::now());
    }

    fn get(&self, url: &str, referer: Option<&str>) -> SdResult<reqwest::blocking::Response> {
        self.throttle();
        let mut req = self.client.get(url);
        if let Some(referer) = referer {
            req = req.header(reqwest::header::REFERER, referer);
        }
        let resp = req.send().map_err(|e| provider_err(e.to_string()))?;
        let status = resp.status();
        if status.as_u16() == 429 || status.as_u16() == 503 {
            return Err(SdError::ProviderBusy {
                provider: "Subf2m".to_string(),
                detail: format!("rate limited / unavailable (HTTP {status}), try again shortly"),
            });
        }
        if !status.is_success() {
            return Err(provider_err(format!("request failed: HTTP {status}")));
        }
        Ok(resp)
    }

    fn get_html(&self, url: &str, referer: Option<&str>) -> SdResult<String> {
        self.get(url, referer)?
            .text()
            .map_err(|e| provider_err(e.to_string()))
    }
}

fn provider_err(detail: String) -> SdError {
    SdError::Provider {
        provider: "Subf2m".to_string(),
        detail,
    }
}

/// Percent-encode one query value / path segment.
pub fn encode_component(s: &str) -> String {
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

/// Resolve a possibly-relative href against the site base.
pub fn resolve_url(base: &str, href: &str) -> String {
    let href = href.trim();
    if href.starts_with("http://") || href.starts_with("https://") {
        href.to_string()
    } else if let Some(rest) = href.strip_prefix('/') {
        format!("{}/{}", base.trim_end_matches('/'), rest)
    } else {
        format!("{}/{}", base.trim_end_matches('/'), href)
    }
}

/// English ordinal word for a season number, as Subf2m titles use
/// ("First Season" … "Twelfth Season", beyond that "13th Season").
pub fn season_ordinal(season: u32) -> String {
    match season {
        1 => "First".into(),
        2 => "Second".into(),
        3 => "Third".into(),
        4 => "Fourth".into(),
        5 => "Fifth".into(),
        6 => "Sixth".into(),
        7 => "Seventh".into(),
        8 => "Eighth".into(),
        9 => "Ninth".into(),
        10 => "Tenth".into(),
        11 => "Eleventh".into(),
        12 => "Twelfth".into(),
        13 => "Thirteenth".into(),
        14 => "Fourteenth".into(),
        15 => "Fifteenth".into(),
        16 => "Sixteenth".into(),
        17 => "Seventeenth".into(),
        18 => "Eighteenth".into(),
        19 => "Nineteenth".into(),
        20 => "Twentieth".into(),
        n => format!("{n}th"),
    }
}

fn ordinal_word_to_number(word: &str) -> Option<u32> {
    Some(match word.to_ascii_lowercase().as_str() {
        "first" => 1,
        "second" => 2,
        "third" => 3,
        "fourth" => 4,
        "fifth" => 5,
        "sixth" => 6,
        "seventh" => 7,
        "eighth" => 8,
        "ninth" => 9,
        "tenth" => 10,
        "eleventh" => 11,
        "twelfth" => 12,
        "thirteenth" => 13,
        "fourteenth" => 14,
        "fifteenth" => 15,
        "sixteenth" => 16,
        "seventeenth" => 17,
        "eighteenth" => 18,
        "nineteenth" => 19,
        "twentieth" => 20,
        _ => return None,
    })
}

/// App ISO code -> Subf2m language URL slug (`english`,
/// `farsi_persian`, …). Observed live 2026-12-16 for the common
/// ones; the rest follow the site's English-name pattern. Items
/// are filtered by URL segment afterwards, so a wrong guess yields
/// no candidates for that language rather than wrong ones. `None`
/// = use the full title page and match by language name.
pub fn language_slug(code: &str) -> Option<&'static str> {
    Some(match code.trim().to_ascii_lowercase().as_str() {
        "en" => "english",
        "fa" => "farsi_persian",
        "ar" => "arabic",
        "az" => "azerbaijani",
        "be" => "belarusian",
        "bg" => "bulgarian",
        "bn" => "bengali",
        "bs" => "bosnian",
        "ca" => "catalan",
        "cs" => "czech",
        "da" => "danish",
        "de" => "german",
        "el" => "greek",
        "es" => "spanish",
        "et" => "estonian",
        "eu" => "basque",
        "fi" => "finnish",
        "fr" => "french",
        "ga" => "irish",
        "gl" => "galician",
        "he" => "hebrew",
        "hi" => "hindi",
        "hr" => "croatian",
        "hu" => "hungarian",
        "hy" => "armenian",
        "id" => "indonesian",
        "is" => "icelandic",
        "it" => "italian",
        "ja" => "japanese",
        "ka" => "georgian",
        "kk" => "kazakh",
        "ko" => "korean",
        "ku" => "kurdish",
        "lt" => "lithuanian",
        "lv" => "latvian",
        "mk" => "macedonian",
        "ml" => "malayalam",
        "ms" => "malay",
        "nl" => "dutch",
        "no" => "norwegian",
        "pl" => "polish",
        // Site spelling (observed live): "brazillian".
        "pt-br" => "brazillian-portuguese",
        "pt" => "portuguese",
        "ro" => "romanian",
        "ru" => "russian",
        "sk" => "slovak",
        "sl" => "slovenian",
        "sr" => "serbian",
        "sv" => "swedish",
        "ta" => "tamil",
        "te" => "telugu",
        "th" => "thai",
        "tl" => "tagalog",
        "tr" => "turkish",
        "uk" => "ukrainian",
        "ur" => "urdu",
        "uz" => "uzbek",
        "vi" => "vietnamese",
        // Observed "chinese-bg-code" is ambiguous (Big5?), so
        // Chinese goes through the title-page name match instead.
        "zh-cn" | "zh-tw" => return None,
        _ => return None,
    })
}

// ------------------------------------------------------------ search page

#[derive(Debug, Clone, PartialEq)]
pub struct TitleResult {
    /// Display title without the trailing year, e.g.
    /// `Hannibal - First Season`.
    pub title: String,
    pub year: Option<u32>,
    /// Site-relative path, e.g. `/subtitles/hannibal-first-season`.
    pub href: String,
    pub subtitle_count: u64,
}

impl TitleResult {
    /// Season number when this is a season page, from the title
    /// ("First Season" / "Season 1") or the slug
    /// (`-first-season`, `-season-1`).
    pub fn season(&self) -> Option<u32> {
        let lower = self.title.to_ascii_lowercase();
        let words: Vec<&str> = lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        for pair in words.windows(2) {
            if pair[1] == "season" {
                if let Some(n) = ordinal_word_to_number(pair[0]) {
                    return Some(n);
                }
            }
            if pair[0] == "season" {
                if let Ok(n) = pair[1].parse::<u32>() {
                    return Some(n);
                }
            }
        }
        let slug = self
            .href
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let parts: Vec<&str> = slug.split('-').collect();
        for pair in parts.windows(2) {
            if pair[1] == "season" {
                if let Some(n) = ordinal_word_to_number(pair[0]) {
                    return Some(n);
                }
            }
            if pair[0] == "season" {
                if let Ok(n) = pair[1].parse::<u32>() {
                    return Some(n);
                }
            }
        }
        None
    }

    /// Title with any season suffix removed: `Hannibal - First
    /// Season` -> `Hannibal`, `Dune: Prophecy - Season 1` ->
    /// `Dune: Prophecy`.
    pub fn base_title(&self) -> String {
        if self.season().is_none() {
            return self.title.clone();
        }
        let lower = self.title.to_ascii_lowercase();
        // Cut at the last " - " before the season wording, or at
        // the season wording itself.
        if let Some(pos) = lower.rfind("season") {
            let before = &self.title[..pos];
            let trimmed = before.trim_end().trim_end_matches('-').trim_end();
            // Drop a trailing ordinal / "Season" lead-in word.
            let mut words: Vec<&str> = trimmed.split_whitespace().collect();
            if let Some(last) = words.last() {
                let w = last.trim_matches(|c: char| !c.is_ascii_alphanumeric());
                if ordinal_word_to_number(w).is_some() || w.eq_ignore_ascii_case("season") {
                    words.pop();
                }
            }
            let base = words.join(" ").trim_end_matches('-').trim().to_string();
            if !base.is_empty() {
                return base;
            }
        }
        self.title.clone()
    }
}

/// Parse the search-by-title results page.
pub fn parse_search_results(html: &str) -> Vec<TitleResult> {
    let doc = scraper::Html::parse_document(html);
    let li_sel = scraper::Selector::parse(".search-result li").unwrap();
    let a_sel = scraper::Selector::parse(".title a[href]").unwrap();
    let count_sel = scraper::Selector::parse(".count").unwrap();
    let mut out = Vec::new();
    for li in doc.select(&li_sel) {
        let Some(a) = li.select(&a_sel).next() else {
            continue;
        };
        let Some(href) = a.value().attr("href") else {
            continue;
        };
        if !href.starts_with("/subtitles/") {
            continue;
        }
        let raw_title: String = a.text().collect::<String>().trim().to_string();
        let (title, year) = split_title_year(&raw_title);
        let subtitle_count = li
            .select(&count_sel)
            .next()
            .map(|el| {
                el.text()
                    .collect::<String>()
                    .chars()
                    .filter(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse::<u64>()
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        out.push(TitleResult {
            title,
            year,
            href: href.to_string(),
            subtitle_count,
        });
    }
    out
}

/// `"Hannibal - First Season  (2013)"` -> (`Hannibal - First Season`, 2013).
fn split_title_year(raw: &str) -> (String, Option<u32>) {
    let raw = raw.trim();
    if let Some(open) = raw.rfind('(') {
        if raw.ends_with(')') {
            let inside = &raw[open + 1..raw.len() - 1];
            if let Ok(year) = inside.trim().parse::<u32>() {
                if (1900..=2100).contains(&year) {
                    return (raw[..open].trim().to_string(), Some(year));
                }
            }
        }
    }
    (raw.to_string(), None)
}

fn normalize_title(s: &str) -> String {
    s.to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Pick the title page for a query: season page for TV (ordinal
/// match), exact title + year for movies. Returns `None` when
/// nothing plausibly matches (better empty than wrong subtitles).
pub fn pick_title<'a>(results: &'a [TitleResult], query: &SearchQuery) -> Option<&'a TitleResult> {
    let wanted = normalize_title(&query.title);
    if wanted.is_empty() {
        return None;
    }
    let mut best: Option<(i64, &TitleResult)> = None;
    for result in results {
        let base = normalize_title(&result.base_title());
        let title_score = if base == wanted {
            60
        } else if base.starts_with(&format!("{wanted} ")) || wanted.starts_with(&format!("{base} "))
        {
            30
        } else if base.contains(&wanted) {
            15
        } else {
            continue;
        };
        let mut score = title_score;
        if let (Some(want_season), Some(_)) = (query.season, query.episode) {
            match result.season() {
                Some(s) if s == want_season => score += 100,
                Some(_) => continue, // wrong season page
                None => score += 10, // whole-show page fallback
            }
        } else if result.season().is_some() {
            continue; // movie query: not a season page
        }
        match (query.year, result.year) {
            (Some(a), Some(b)) if a == b => score += 40,
            (Some(_), Some(_)) => score -= 30,
            _ => {}
        }
        if result.subtitle_count == 0 {
            score -= 20;
        }
        if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
            best = Some((score, result));
        }
    }
    best.filter(|(score, _)| *score > 0).map(|(_, r)| r)
}

// ------------------------------------------------------------- title page

#[derive(Debug, Clone, PartialEq)]
pub struct RawItem {
    /// Language name as shown, e.g. `Farsi/Persian`.
    pub language_name: String,
    /// Language URL segment, e.g. `farsi_persian`.
    pub language_slug: String,
    pub releases: Vec<String>,
    /// Site-relative subtitle page path.
    pub href: String,
    pub uploader: Option<String>,
    /// Site rating marker (`rate good`).
    pub rated_good: bool,
    pub hearing_impaired: bool,
}

/// Parse `li.item` entries from a title (or language) page.
pub fn parse_items(html: &str) -> Vec<RawItem> {
    let doc = scraper::Html::parse_document(html);
    let item_sel = scraper::Selector::parse("li.item").unwrap();
    let lang_sel = scraper::Selector::parse("span.language").unwrap();
    let release_sel = scraper::Selector::parse("ul.scrolllist li").unwrap();
    let download_sel = scraper::Selector::parse("a.download[href]").unwrap();
    let uploader_sel = scraper::Selector::parse(".comment-col a").unwrap();
    let rate_sel = scraper::Selector::parse("span.rate.good").unwrap();
    let hi_sel = scraper::Selector::parse(".hearing-impaired").unwrap();
    let mut out = Vec::new();
    for item in doc.select(&item_sel) {
        let Some(a) = item.select(&download_sel).next() else {
            continue;
        };
        let Some(href) = a.value().attr("href") else {
            continue;
        };
        // /subtitles/<slug>/<lang>/<id>
        let segments: Vec<&str> = href.trim_matches('/').split('/').collect();
        if segments.len() < 4 || segments[0] != "subtitles" {
            continue;
        }
        let language_name = item
            .select(&lang_sel)
            .next()
            .map(|el| el.text().collect::<String>().trim().to_string())
            .unwrap_or_default();
        let releases: Vec<String> = item
            .select(&release_sel)
            .map(|el| el.text().collect::<String>().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let uploader = item
            .select(&uploader_sel)
            .next()
            .map(|el| el.text().collect::<String>().trim().to_string())
            .filter(|s| !s.is_empty());
        out.push(RawItem {
            language_name,
            language_slug: segments[2].to_string(),
            releases,
            href: href.to_string(),
            uploader,
            rated_good: item.select(&rate_sel).next().is_some(),
            hearing_impaired: item.select(&hi_sel).next().is_some(),
        });
    }
    out
}

/// What a release name says about season/episode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpisodeInfo {
    Exact { season: u32, episode: u32 },
    Range { season: u32, from: u32, to: u32 },
    SeasonOnly { season: u32 },
    Unknown,
}

pub fn episode_info(release: &str) -> EpisodeInfo {
    use std::sync::OnceLock;
    static RANGE: OnceLock<regex::Regex> = OnceLock::new();
    static EXACT: OnceLock<regex::Regex> = OnceLock::new();
    static XSTYLE: OnceLock<regex::Regex> = OnceLock::new();
    static SEASON_ONLY: OnceLock<regex::Regex> = OnceLock::new();
    let range = RANGE.get_or_init(|| {
        regex::Regex::new(r"(?i)\bS(\d{1,2})E(\d{1,3})\s*-\s*(?:E)?(\d{1,3})\b").unwrap()
    });
    let exact = EXACT.get_or_init(|| regex::Regex::new(r"(?i)\bS(\d{1,2})E(\d{1,3})\b").unwrap());
    let xstyle = XSTYLE.get_or_init(|| regex::Regex::new(r"(?i)\b(\d{1,2})x(\d{2})\b").unwrap());
    let season_only = SEASON_ONLY.get_or_init(|| {
        regex::Regex::new(r"(?i)(?:\bS(\d{1,2})(?:[ ._\-]|$)|\bSeason[ ._-]?(\d{1,2})\b)").unwrap()
    });
    if let Some(c) = range.captures(release) {
        let (s, from, to) = (
            c[1].parse().unwrap_or(0),
            c[2].parse().unwrap_or(0),
            c[3].parse().unwrap_or(0),
        );
        if from < to {
            return EpisodeInfo::Range {
                season: s,
                from,
                to,
            };
        }
    }
    if let Some(c) = exact.captures(release) {
        return EpisodeInfo::Exact {
            season: c[1].parse().unwrap_or(0),
            episode: c[2].parse().unwrap_or(0),
        };
    }
    if let Some(c) = xstyle.captures(release) {
        return EpisodeInfo::Exact {
            season: c[1].parse().unwrap_or(0),
            episode: c[2].parse().unwrap_or(0),
        };
    }
    if let Some(c) = season_only.captures(release) {
        let season = c
            .get(1)
            .or_else(|| c.get(2))
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(0);
        if season > 0 {
            return EpisodeInfo::SeasonOnly { season };
        }
    }
    EpisodeInfo::Unknown
}

/// Choose the release name to present for an item, applying the TV
/// episode filter. Returns `(release, season_pack)` or `None` when
/// the item is for a different episode/season.
pub fn choose_release(item: &RawItem, query: &SearchQuery) -> Option<(String, bool)> {
    let (Some(want_season), Some(want_episode)) = (query.season, query.episode) else {
        // Movie: first listed release (the site's primary one).
        return Some((item.releases.first().cloned().unwrap_or_default(), false));
    };
    let mut pack: Option<String> = None;
    let mut unknown: Option<String> = None;
    for release in &item.releases {
        match episode_info(release) {
            EpisodeInfo::Exact { season, episode }
                if season == want_season && episode == want_episode =>
            {
                return Some((release.clone(), false));
            }
            EpisodeInfo::Range { season, from, to }
                if season == want_season && from <= want_episode && want_episode <= to =>
            {
                pack.get_or_insert_with(|| release.clone());
            }
            EpisodeInfo::SeasonOnly { season } if season == want_season => {
                pack.get_or_insert_with(|| release.clone());
            }
            EpisodeInfo::Unknown => {
                unknown.get_or_insert_with(|| release.clone());
            }
            _ => {}
        }
    }
    if let Some(release) = pack {
        return Some((release, true));
    }
    // No episode information at all: keep it (the season page
    // already scopes it), but items naming only other episodes
    // were dropped above.
    if item
        .releases
        .iter()
        .all(|r| episode_info(r) == EpisodeInfo::Unknown)
    {
        return Some((unknown.unwrap_or_default(), false));
    }
    None
}

/// Turn parsed items for one wanted language into candidates.
/// `slug_filter` is the language URL segment to require (protects
/// against the site returning the full page for unknown slugs);
/// `name_filter` matches the shown language name instead.
pub fn candidates_from_items(
    items: &[RawItem],
    query: &SearchQuery,
    language_code: &str,
    base_url: &str,
) -> Vec<SubtitleCandidate> {
    let slug = language_slug(language_code);
    let lang_name = sd_core::language_by_code(language_code).map(|l| l.name);
    let mut matched: Vec<(&RawItem, String, bool)> = Vec::new();
    for item in items {
        let language_ok = match slug {
            Some(slug) => item.language_slug.eq_ignore_ascii_case(slug),
            None => lang_name
                .map(|name| {
                    item.language_name
                        .to_ascii_lowercase()
                        .contains(&name.to_ascii_lowercase())
                })
                .unwrap_or(false),
        };
        if !language_ok {
            continue;
        }
        if let Some((release, season_pack)) = choose_release(item, query) {
            matched.push((item, release, season_pack));
        }
    }
    // Site-rated-good first, otherwise site order (newest first).
    matched.sort_by_key(|(item, _, _)| !item.rated_good);
    matched
        .into_iter()
        .take(MAX_PER_LANGUAGE)
        .map(|(item, release, season_pack)| {
            let mut c = SubtitleCandidate::new(item.href.clone(), "subf2m", language_code);
            c.release = release;
            c.uploader = item.uploader.clone();
            c.hearing_impaired = item.hearing_impaired;
            c.season_pack = season_pack;
            // Subtitle page URL; download() follows #downloadButton.
            c.download_url = Some(resolve_url(base_url, &item.href));
            c
        })
        .collect()
}

/// Extract the `#downloadButton` href from a subtitle page.
pub fn parse_download_url(html: &str, base_url: &str) -> Option<String> {
    let doc = scraper::Html::parse_document(html);
    let sel = scraper::Selector::parse("#downloadButton[href]").unwrap();
    doc.select(&sel)
        .next()
        .and_then(|a| a.value().attr("href"))
        .map(|href| resolve_url(base_url, href))
}

fn filename_from_disposition(value: &str) -> Option<String> {
    for part in value.split(';') {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix("filename=") {
            let name = rest.trim().trim_matches('"').to_string();
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    None
}

impl SubtitleProvider for Subf2mProvider {
    fn id(&self) -> &str {
        "subf2m"
    }
    fn name(&self) -> &'static str {
        "Subf2m"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            search: true,
            download: true,
            upload: false,
            needs_api_key: false,
            tv_only: false,
            hash_based: false,
        }
    }

    fn search(&self, query: &SearchQuery) -> SdResult<Vec<SubtitleCandidate>> {
        if query.title.trim().is_empty() {
            return Ok(vec![]);
        }
        let search_url = format!(
            "{}/subtitles/searchbytitle?query={}&l=",
            self.base_url,
            encode_component(query.title.trim())
        );
        let html = self.get_html(&search_url, None)?;
        let results = parse_search_results(&html);
        let Some(title) = pick_title(&results, query) else {
            return Ok(vec![]);
        };
        let title_href = title.href.clone();
        let title_url = resolve_url(&self.base_url, &title_href);

        let mut out = Vec::new();
        // Full title page is fetched at most once, only for
        // languages without a known slug.
        let mut full_page_items: Option<Vec<RawItem>> = None;
        for code in &query.languages {
            let items = match language_slug(code) {
                Some(slug) => {
                    let url = format!("{title_url}/{}", encode_component(slug));
                    let html = self.get_html(&url, Some(&search_url))?;
                    parse_items(&html)
                }
                None => {
                    if full_page_items.is_none() {
                        let html = self.get_html(&title_url, Some(&search_url))?;
                        full_page_items = Some(parse_items(&html));
                    }
                    full_page_items.clone().unwrap_or_default()
                }
            };
            out.extend(candidates_from_items(&items, query, code, &self.base_url));
        }
        Ok(out)
    }

    fn download(&self, candidate: &SubtitleCandidate) -> SdResult<DownloadedSubtitle> {
        let page_url = candidate
            .download_url
            .clone()
            .unwrap_or_else(|| resolve_url(&self.base_url, &candidate.id));
        let html = self.get_html(&page_url, Some(&self.base_url))?;
        let download_url = parse_download_url(&html, &self.base_url)
            .ok_or_else(|| provider_err("no download button on subtitle page".into()))?;
        let resp = self.get(&download_url, Some(&page_url))?;
        let file_name = resp
            .headers()
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .and_then(filename_from_disposition)
            .or_else(|| candidate.file_name.clone())
            .or_else(|| {
                resp.url()
                    .path_segments()
                    .and_then(|mut s| s.next_back())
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

    // Fixtures trimmed from real pages captured 2026-12-16
    // (search "hannibal", Hannibal First Season english +
    // farsi_persian pages, Dune (2021) farsi_persian page,
    // Hannibal S01E01 Farsi/Persian subtitle page).

    const SEARCH_HTML: &str = r#"<div class="search-result"><h2 class="exact">Exact</h2><ul>
      <li><div class="title"> <a href="/subtitles/hannibal">Hannibal  (2001) </a> </div>
          <div class="subtle count"> 220 subtitles </div></li>
      <li><div class="title"> <a href="/subtitles/hannibal-second-season">Hannibal - Second Season  (2014) </a> </div>
          <div class="subtle count"> 419 subtitles </div></li>
      <li><div class="title"> <a href="/subtitles/hannibal-first-season">Hannibal - First Season  (2013) </a> </div>
          <div class="subtle count"> 465 subtitles </div></li>
      <li><div class="title"> <a href="/subtitles/hannibal-rising">Hannibal Rising  (2007) </a> </div>
          <div class="subtle count"> 139 subtitles </div></li>
    </ul></div>"#;

    const ITEMS_HTML: &str = r#"<ul class='sublist larglist'>
      <li class='item '>
        <div class='col-info'><div class='topright'>
          <span class='language farsi-persian'>English</span>
          <span class='rate good'></span></div>
          <div class=''><ul class='scrolllist'>
            <li>Hannibal.S01.1080p.Bluray.x265-HiQVE</li>
          </ul></div></div>
        <div class='comment-col'><div class='vertical-middle'>
          <b>By <a href="/u/123">packer</a></b><p></p></div></div>
        <a class='download icon-download' href='/subtitles/hannibal-first-season/english/2696899'></a>
      </li>
      <li class='item '>
        <div class='col-info'><div class='topright'>
          <span class='language farsi-persian'>English</span>
          <span class='rate not rated'></span></div>
          <div class=''><ul class='scrolllist'>
            <li>Hannibal.S01E1-13.HDTV.x264-LOL</li>
            <li>Hannibal.S01E1-13.HDTV.XviD-AFG</li>
          </ul></div></div>
        <div class='comment-col'><div class='vertical-middle'>
          <b>By <a href="/u/124">rangefan</a></b><p></p></div></div>
        <a class='download icon-download' href='/subtitles/hannibal-first-season/english/1056779'></a>
      </li>
      <li class='item '>
        <div class='col-info'><div class='topright'>
          <span class='language farsi-persian'>English</span>
          <span class='rate not rated'></span></div>
          <div class=''><ul class='scrolllist'>
            <li>Hannibal.S01E01.720p.HDTV.x264-DIMENSION</li>
          </ul></div></div>
        <div class='comment-col'><div class='vertical-middle'>
          <b>By <a href="/u/125">dimfan</a></b><p></p></div></div>
        <a class='download icon-download' href='/subtitles/hannibal-first-season/english/713195'></a>
      </li>
      <li class='item '>
        <div class='col-info'><div class='topright'>
          <span class='language farsi-persian'>Farsi/Persian</span>
          <span class='rate not rated'></span></div>
          <div class=''><ul class='scrolllist'>
            <li>Hannibal - S01E01 - Aperitif - 720p - HDTV</li>
          </ul></div></div>
        <div class='comment-col'><div class='vertical-middle'>
          <b>By <a href="/u/1292342">translator</a></b><p>comment</p></div></div>
        <a class='download icon-download' href='/subtitles/hannibal-first-season/farsi_persian/2175270'></a>
      </li>
      <li class='item '>
        <div class='col-info'><div class='topright'>
          <span class='language farsi-persian'>Farsi/Persian</span>
          <span class='rate not rated'></span></div>
          <div class=''><ul class='scrolllist'>
            <li>Hannibal - S01E03 - Potage - 480pHDTV - Farsi</li>
          </ul></div></div>
        <div class='comment-col'><div class='vertical-middle'>
          <b>By <a href="/u/1292342">translator</a></b><p></p></div></div>
        <a class='download icon-download' href='/subtitles/hannibal-first-season/farsi_persian/2177430'></a>
      </li>
    </ul>"#;

    const DUNE_FA_HTML: &str = r#"<ul class='sublist larglist'>
      <li class='item '>
        <div class='col-info'><div class='topright'>
          <span class='language farsi-persian'>Farsi/Persian</span>
          <span class='rate not rated'></span></div>
          <div class=''><ul class='scrolllist'>
            <li>Dune.2021.BRRip.x264-ION10</li>
            <li>Dune.2021.1080p.BluRay.REMUX.AVC.DTS-HD.MA.TrueHD.7.1.Atmos-FGT</li>
          </ul></div></div>
        <div class='comment-col'><div class='vertical-middle'>
          <b>By <a href="/u/999">dunefan</a></b><p></p></div></div>
        <a class='download icon-download' href='/subtitles/dune-2021/farsi_persian/2817554'></a>
      </li>
    </ul>"#;

    const SUBTITLE_PAGE_HTML: &str = r#"<div class="download">
      <a href="/subtitles/hannibal-first-season/farsi_persian/2175270/download"
         rel="nofollow" onclick="DownloadSubtitle(this)" id="downloadButton"
         class="button neutral"> Download Farsi/Persian Subtitle
         <span class="hearing-impaired" title="Hearing Impaired"></span></a></div>"#;

    fn tv_query() -> SearchQuery {
        SearchQuery {
            title: "Hannibal".into(),
            season: Some(1),
            episode: Some(1),
            languages: vec!["en".into(), "fa".into()],
            ..Default::default()
        }
    }

    #[test]
    fn ordinal_seasons() {
        assert_eq!(season_ordinal(1), "First");
        assert_eq!(season_ordinal(2), "Second");
        assert_eq!(season_ordinal(3), "Third");
        assert_eq!(season_ordinal(10), "Tenth");
        assert_eq!(season_ordinal(12), "Twelfth");
        assert_eq!(season_ordinal(13), "Thirteenth");
        assert_eq!(ordinal_word_to_number("fifth"), Some(5));
        assert_eq!(ordinal_word_to_number("banana"), None);
    }

    #[test]
    fn parse_and_pick_search_results() {
        let results = parse_search_results(SEARCH_HTML);
        assert_eq!(results.len(), 4);
        assert_eq!(results[2].title, "Hannibal - First Season");
        assert_eq!(results[2].year, Some(2013));
        assert_eq!(results[2].subtitle_count, 465);
        assert_eq!(results[2].season(), Some(1));
        assert_eq!(results[2].base_title(), "Hannibal");
        assert_eq!(results[0].season(), None);

        // TV S01 -> First Season page, not the 2001 movie.
        let picked = pick_title(&results, &tv_query()).unwrap();
        assert_eq!(picked.href, "/subtitles/hannibal-first-season");

        // Movie 2001 -> the movie page, not a season page.
        let mut movie = SearchQuery {
            title: "Hannibal".into(),
            year: Some(2001),
            ..Default::default()
        };
        assert_eq!(
            pick_title(&results, &movie).unwrap().href,
            "/subtitles/hannibal"
        );
        // Unknown title -> nothing.
        movie.title = "Zebra Crossing".into();
        assert!(pick_title(&results, &movie).is_none());
    }

    #[test]
    fn pick_movie_by_year_over_exact_title() {
        // Real Dune search results (2026-12-16).
        let html = r#"<div class="search-result"><ul>
          <li><div class="title"><a href="/subtitles/dune-part-two">Dune: Part Two  (2023) </a></div>
              <div class="subtle count"> 100 subtitles </div></li>
          <li><div class="title"><a href="/subtitles/dune-2021">Dune: Part One  (2021) </a></div>
              <div class="subtle count"> 351 subtitles </div></li>
          <li><div class="title"><a href="/subtitles/dune">Dune  (1984) </a></div>
              <div class="subtle count"> 50 subtitles </div></li>
          <li><div class="title"><a href="/subtitles/dune-prophecy-season-1-2024">Dune: Prophecy - Season 1  (2024) </a></div>
              <div class="subtle count"> 10 subtitles </div></li>
        </ul></div>"#;
        let results = parse_search_results(html);
        assert_eq!(results[3].season(), Some(1));
        assert_eq!(results[3].base_title(), "Dune: Prophecy");
        let q = SearchQuery {
            title: "Dune".into(),
            year: Some(2021),
            ..Default::default()
        };
        assert_eq!(
            pick_title(&results, &q).unwrap().href,
            "/subtitles/dune-2021"
        );
        let q84 = SearchQuery {
            year: Some(1984),
            ..q.clone()
        };
        assert_eq!(pick_title(&results, &q84).unwrap().href, "/subtitles/dune");
    }

    #[test]
    fn parse_items_including_persian_row() {
        let items = parse_items(ITEMS_HTML);
        assert_eq!(items.len(), 5);
        assert_eq!(items[0].language_slug, "english");
        assert!(items[0].rated_good);
        assert_eq!(items[3].language_name, "Farsi/Persian");
        assert_eq!(items[3].language_slug, "farsi_persian");
        assert_eq!(
            items[3].releases,
            vec!["Hannibal - S01E01 - Aperitif - 720p - HDTV"]
        );
        assert_eq!(items[3].uploader.as_deref(), Some("translator"));
        assert_eq!(
            items[3].href,
            "/subtitles/hannibal-first-season/farsi_persian/2175270"
        );
    }

    #[test]
    fn episode_filter_and_season_packs() {
        let items = parse_items(ITEMS_HTML);
        let q = tv_query();
        let en = candidates_from_items(&items, &q, "en", DEFAULT_BASE);
        // Pack (rated good, first), range pack, exact episode.
        assert_eq!(en.len(), 3);
        assert!(en[0].season_pack);
        assert_eq!(en[0].release, "Hannibal.S01.1080p.Bluray.x265-HiQVE");
        assert!(en[1].season_pack);
        assert_eq!(en[1].release, "Hannibal.S01E1-13.HDTV.x264-LOL");
        assert!(!en[2].season_pack);
        assert_eq!(en[2].provider_id, "subf2m");
        assert_eq!(
            en[2].download_url.as_deref(),
            Some("https://subf2m.co/subtitles/hannibal-first-season/english/713195")
        );

        let fa = candidates_from_items(&items, &q, "fa", DEFAULT_BASE);
        // S01E01 kept, S01E03 dropped; no English padding.
        assert_eq!(fa.len(), 1);
        assert_eq!(fa[0].language, "fa");
        assert!(fa[0].release.contains("S01E01"));

        // Episode 5: exact E01 and E03 drop, packs still cover it.
        let mut q5 = tv_query();
        q5.episode = Some(5);
        let en5 = candidates_from_items(&items, &q5, "en", DEFAULT_BASE);
        assert_eq!(en5.len(), 2);
        assert!(en5.iter().all(|c| c.season_pack));
        assert!(candidates_from_items(&items, &q5, "fa", DEFAULT_BASE).is_empty());
    }

    #[test]
    fn movie_items_and_language_slug() {
        assert_eq!(language_slug("fa"), Some("farsi_persian"));
        assert_eq!(language_slug("en"), Some("english"));
        assert_eq!(language_slug("pt-br"), Some("brazillian-portuguese"));
        let items = parse_items(DUNE_FA_HTML);
        let q = SearchQuery {
            title: "Dune".into(),
            year: Some(2021),
            languages: vec!["fa".into()],
            ..Default::default()
        };
        let fa = candidates_from_items(&items, &q, "fa", DEFAULT_BASE);
        assert_eq!(fa.len(), 1);
        assert_eq!(fa[0].release, "Dune.2021.BRRip.x264-ION10");
        assert!(!fa[0].season_pack);
    }

    #[test]
    fn episode_info_patterns() {
        assert_eq!(
            episode_info("Hannibal.S01E01.720p.HDTV.x264-DIMENSION"),
            EpisodeInfo::Exact {
                season: 1,
                episode: 1
            }
        );
        assert_eq!(
            episode_info("Hannibal.S01E1-13.HDTV.x264-LOL"),
            EpisodeInfo::Range {
                season: 1,
                from: 1,
                to: 13
            }
        );
        assert_eq!(
            episode_info("Hannibal.S01.1080p.Bluray.x265-HiQVE"),
            EpisodeInfo::SeasonOnly { season: 1 }
        );
        assert_eq!(
            episode_info("Show 1x02 HDTV"),
            EpisodeInfo::Exact {
                season: 1,
                episode: 2
            }
        );
        assert_eq!(
            episode_info("Dune.2021.BRRip.x264-ION10"),
            EpisodeInfo::Unknown
        );
    }

    #[test]
    fn download_button_extraction() {
        assert_eq!(
            parse_download_url(SUBTITLE_PAGE_HTML, DEFAULT_BASE).as_deref(),
            Some(
                "https://subf2m.co/subtitles/hannibal-first-season/farsi_persian/2175270/download"
            )
        );
        assert_eq!(parse_download_url("<html></html>", DEFAULT_BASE), None);
    }
}
