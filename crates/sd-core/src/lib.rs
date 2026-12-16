//! Core domain types for SubDownloader-RS. No network, no GUI.
//!
//! Everything the other crates agree on lives here: video files, subtitle
//! candidates, the language table (50+ languages with per-provider name
//! mappings), rename/overwrite policies, candidate scoring, persisted
//! configuration and the shared error type.

pub mod proxy;

pub use proxy::{ProxyConfig, ProxyKind, ProxyMode};

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const APP_NAME: &str = "SubDownloader-RS";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// User-Agent string in the format providers expect: `AppName vX.Y`.
pub fn user_agent() -> String {
    format!("{APP_NAME} v{APP_VERSION}")
}

#[derive(Debug, thiserror::Error)]
pub enum SdError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("file too small to hash ({size} bytes, need at least {needed})")]
    TooSmall { size: u64, needed: u64 },
    #[error("provider '{0}' needs an API key (set it in Settings or OPENSUBTITLES_API_KEY)")]
    MissingApiKey(String),
    #[error("provider '{provider}' does not support {operation}")]
    Unsupported {
        provider: String,
        operation: &'static str,
    },
    #[error("provider '{provider}' is busy, try again shortly ({detail})")]
    ProviderBusy { provider: String, detail: String },
    #[error("provider '{provider}' request failed: {detail}")]
    Provider { provider: String, detail: String },
    #[error("invalid data: {0}")]
    Invalid(String),
    #[error("{0}")]
    Message(String),
}

pub type SdResult<T> = Result<T, SdError>;

// ---------------------------------------------------------------- languages

/// One language, with the code/name each provider expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Language {
    /// ISO 639-1 code (with region where providers distinguish, e.g. pt-br).
    pub code: &'static str,
    /// English name.
    pub name: &'static str,
    /// Name in the language itself.
    pub native: &'static str,
    /// Code used by the OpenSubtitles REST API.
    pub opensubtitles: &'static str,
    /// Code used by TheSubDB (ISO 639-1).
    pub thesubdb: &'static str,
    /// English name used by Gestdown/Addic7ed.
    pub gestdown: &'static str,
}

const fn lang(
    code: &'static str,
    name: &'static str,
    native: &'static str,
    gestdown: &'static str,
) -> Language {
    Language {
        code,
        name,
        native,
        opensubtitles: code,
        thesubdb: code,
        gestdown,
    }
}

/// 60+ languages, mirroring the original's "+50 languages" claim.
pub static LANGUAGES: &[Language] = &[
    lang("en", "English", "English", "English"),
    lang("fa", "Persian", "فارسی", "Farsi/Persian"),
    lang("ar", "Arabic", "العربية", "Arabic"),
    lang("az", "Azerbaijani", "Azərbaycan", "Azerbaijani"),
    lang("be", "Belarusian", "Беларуская", "Belarusian"),
    lang("bg", "Bulgarian", "Български", "Bulgarian"),
    lang("bn", "Bengali", "বাংলা", "Bengali"),
    lang("bs", "Bosnian", "Bosanski", "Bosnian"),
    lang("ca", "Catalan", "Català", "Catalan"),
    lang("cs", "Czech", "Čeština", "Czech"),
    lang("da", "Danish", "Dansk", "Danish"),
    lang("de", "German", "Deutsch", "German"),
    lang("el", "Greek", "Ελληνικά", "Greek"),
    lang("es", "Spanish", "Español", "Spanish"),
    lang("et", "Estonian", "Eesti", "Estonian"),
    lang("eu", "Basque", "Euskara", "Basque"),
    lang("fi", "Finnish", "Suomi", "Finnish"),
    lang("fr", "French", "Français", "French"),
    lang("ga", "Irish", "Gaeilge", "Irish"),
    lang("gl", "Galician", "Galego", "Galician"),
    lang("he", "Hebrew", "עברית", "Hebrew"),
    lang("hi", "Hindi", "हिन्दी", "Hindi"),
    lang("hr", "Croatian", "Hrvatski", "Croatian"),
    lang("hu", "Hungarian", "Magyar", "Hungarian"),
    lang("hy", "Armenian", "Հայերեն", "Armenian"),
    lang("id", "Indonesian", "Bahasa Indonesia", "Indonesian"),
    lang("is", "Icelandic", "Íslenska", "Icelandic"),
    lang("it", "Italian", "Italiano", "Italian"),
    lang("ja", "Japanese", "日本語", "Japanese"),
    lang("ka", "Georgian", "ქართული", "Georgian"),
    lang("kk", "Kazakh", "Қазақша", "Kazakh"),
    lang("ko", "Korean", "한국어", "Korean"),
    lang("ku", "Kurdish", "Kurdî", "Kurdish"),
    lang("lt", "Lithuanian", "Lietuvių", "Lithuanian"),
    lang("lv", "Latvian", "Latviešu", "Latvian"),
    lang("mk", "Macedonian", "Македонски", "Macedonian"),
    lang("ml", "Malayalam", "മലയാളം", "Malayalam"),
    lang("ms", "Malay", "Bahasa Melayu", "Malay"),
    lang("nl", "Dutch", "Nederlands", "Dutch"),
    lang("no", "Norwegian", "Norsk", "Norwegian"),
    lang("pl", "Polish", "Polski", "Polish"),
    Language {
        code: "pt-br",
        name: "Portuguese (Brazil)",
        native: "Português (Brasil)",
        opensubtitles: "pt-br",
        thesubdb: "pt",
        gestdown: "Portuguese (Brazilian)",
    },
    lang("pt", "Portuguese", "Português", "Portuguese"),
    lang("ro", "Romanian", "Română", "Romanian"),
    lang("ru", "Russian", "Русский", "Russian"),
    lang("sk", "Slovak", "Slovenčina", "Slovak"),
    lang("sl", "Slovenian", "Slovenščina", "Slovenian"),
    lang("sr", "Serbian", "Српски", "Serbian"),
    lang("sv", "Swedish", "Svenska", "Swedish"),
    lang("ta", "Tamil", "தமிழ்", "Tamil"),
    lang("te", "Telugu", "తెలుగు", "Telugu"),
    lang("th", "Thai", "ไทย", "Thai"),
    lang("tl", "Tagalog", "Tagalog", "Tagalog"),
    lang("tr", "Turkish", "Türkçe", "Turkish"),
    lang("uk", "Ukrainian", "Українська", "Ukrainian"),
    lang("ur", "Urdu", "اردو", "Urdu"),
    lang("uz", "Uzbek", "O'zbek", "Uzbek"),
    lang("vi", "Vietnamese", "Tiếng Việt", "Vietnamese"),
    Language {
        code: "zh-cn",
        name: "Chinese (Simplified)",
        native: "简体中文",
        opensubtitles: "zh-cn",
        thesubdb: "zh",
        gestdown: "Chinese (Simplified)",
    },
    Language {
        code: "zh-tw",
        name: "Chinese (Traditional)",
        native: "繁體中文",
        opensubtitles: "zh-tw",
        thesubdb: "zh",
        gestdown: "Chinese (Traditional)",
    },
];

/// Look a language up by ISO code or English name (case-insensitive).
/// Also accepts legacy codes: `per`/`fas` -> fa, `eng` -> en, `pb` -> pt-br.
pub fn language_by_code(code: &str) -> Option<&'static Language> {
    let c = code.trim().to_ascii_lowercase();
    let c = match c.as_str() {
        "per" | "fas" => "fa",
        "eng" => "en",
        "pb" | "pob" => "pt-br",
        "ze" => "zh-cn",
        other => other,
    };
    LANGUAGES
        .iter()
        .find(|l| l.code == c || l.name.eq_ignore_ascii_case(&c))
}

/// ISO 639-2/T three-letter code (opensubtitles.org URLs use these).
pub fn lang3(code: &str) -> &'static str {
    match code {
        "en" => "eng",
        "fa" => "per",
        "ar" => "ara",
        "az" => "aze",
        "be" => "bel",
        "bg" => "bul",
        "bn" => "ben",
        "bs" => "bos",
        "ca" => "cat",
        "cs" => "cze",
        "da" => "dan",
        "de" => "ger",
        "el" => "ell",
        "es" => "spa",
        "et" => "est",
        "eu" => "baq",
        "fi" => "fin",
        "fr" => "fre",
        "ga" => "gle",
        "gl" => "glg",
        "he" => "heb",
        "hi" => "hin",
        "hr" => "hrv",
        "hu" => "hun",
        "hy" => "arm",
        "id" => "ind",
        "is" => "ice",
        "it" => "ita",
        "ja" => "jpn",
        "ka" => "geo",
        "kk" => "kaz",
        "ko" => "kor",
        "ku" => "kur",
        "lt" => "lit",
        "lv" => "lav",
        "mk" => "mac",
        "ml" => "mal",
        "ms" => "may",
        "nl" => "dut",
        "no" => "nor",
        "pl" => "pol",
        "pt" | "pt-br" => "por",
        "ro" => "rum",
        "ru" => "rus",
        "sk" => "slo",
        "sl" => "slv",
        "sr" => "srp",
        "sv" => "swe",
        "ta" => "tam",
        "te" => "tel",
        "th" => "tha",
        "tl" => "tgl",
        "tr" => "tur",
        "uk" => "ukr",
        "ur" => "urd",
        "uz" => "uzb",
        "vi" => "vie",
        "zh-cn" | "zh-tw" => "chi",
        _ => "eng",
    }
}

/// Parse a comma/space separated language list (`en,fa`) into codes.
/// Unknown entries are returned in the second vector so callers can warn.
pub fn parse_language_list(s: &str) -> (Vec<String>, Vec<String>) {
    let mut ok = Vec::new();
    let mut bad = Vec::new();
    for part in s.split([',', ' ', ';']) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match language_by_code(part) {
            Some(l) => {
                if !ok.iter().any(|c: &String| c == l.code) {
                    ok.push(l.code.to_string());
                }
            }
            None => bad.push(part.to_string()),
        }
    }
    (ok, bad)
}

// ------------------------------------------------------------------- videos

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoFile {
    pub path: PathBuf,
    pub size: u64,
    /// Title guessed from the filename.
    pub title: String,
    pub year: Option<u32>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    /// IMDb id (`tt1234567`) from a neighbouring .nfo, if any.
    pub imdb_id: Option<String>,
    /// Subtitle files already sitting next to the video.
    pub existing_subtitles: Vec<PathBuf>,
}

impl VideoFile {
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
    pub fn is_tv(&self) -> bool {
        self.season.is_some() && self.episode.is_some()
    }
}

// --------------------------------------------------------------- candidates

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubtitleCandidate {
    /// Provider-scoped id (OpenSubtitles file_id, TheSubDB `hash:lang`, ...).
    pub id: String,
    pub provider_id: String,
    /// ISO code from [`LANGUAGES`].
    pub language: String,
    /// Release name, e.g. `Movie.2024.1080p.WEB-DL-GRP`.
    pub release: String,
    pub file_name: Option<String>,
    pub download_count: u64,
    pub hearing_impaired: bool,
    pub foreign_parts_only: bool,
    /// True when this is a full-season pack (archive holds many
    /// episodes), not a single-episode subtitle. Scoring must not
    /// treat it as an episode mismatch; extraction picks the wanted
    /// episode out of the archive.
    #[serde(default)]
    pub season_pack: bool,
    /// True when the provider matched by file hash (perfect sync expected).
    pub hash_match: bool,
    pub uploader: Option<String>,
    /// Direct download URL when the provider exposes one.
    pub download_url: Option<String>,
    /// Filled in by the engine: higher is better.
    pub score: f64,
    /// Human-readable match reasons, e.g. "+group GalaxyRG +1080p -codec differs".
    #[serde(default)]
    pub match_explanation: String,
}

impl SubtitleCandidate {
    pub fn new(id: impl Into<String>, provider_id: impl Into<String>, language: &str) -> Self {
        Self {
            id: id.into(),
            provider_id: provider_id.into(),
            language: language.to_ascii_lowercase(),
            release: String::new(),
            file_name: None,
            download_count: 0,
            hearing_impaired: false,
            foreign_parts_only: false,
            season_pack: false,
            hash_match: false,
            uploader: None,
            download_url: None,
            score: 0.0,
            match_explanation: String::new(),
        }
    }
}

/// Score a candidate against the user's language preference order.
/// Hash matches dominate (they are frame-synced), then language preference,
/// then popularity; hearing-impaired / foreign-parts-only are penalised
/// unless the user asked for them.
pub fn score_candidate(
    c: &SubtitleCandidate,
    preferred_languages: &[String],
    want_hearing_impaired: bool,
) -> f64 {
    let mut score = 0.0;
    if c.hash_match {
        score += 1000.0;
    }
    if let Some(pos) = preferred_languages
        .iter()
        .position(|l| l.eq_ignore_ascii_case(&c.language))
    {
        score += 200.0 - (pos as f64) * 20.0;
    } else {
        score -= 500.0;
    }
    score += (c.download_count as f64 + 1.0).log10() * 10.0;
    if c.hearing_impaired && !want_hearing_impaired {
        score -= 30.0;
    }
    if c.foreign_parts_only {
        score -= 60.0;
    }
    score
}

/// Sort best-first and drop exact duplicates (same provider+id, or same
/// language+release+file name from different providers keeps the best).
pub fn rank_candidates(
    mut candidates: Vec<SubtitleCandidate>,
    preferred_languages: &[String],
    want_hearing_impaired: bool,
) -> Vec<SubtitleCandidate> {
    for c in &mut candidates {
        c.score = score_candidate(c, preferred_languages, want_hearing_impaired);
    }
    candidates.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut seen: Vec<(String, String)> = Vec::new();
    candidates.retain(|c| {
        let key = (
            c.language.clone(),
            if c.release.is_empty() {
                c.id.clone()
            } else {
                c.release.to_ascii_lowercase()
            },
        );
        if seen.contains(&key) {
            false
        } else {
            seen.push(key);
            true
        }
    });
    candidates
}

// ----------------------------------------------------------------- policies

/// How a downloaded subtitle file is named (original's --rename-* flags).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum RenamePolicy {
    /// Same basename as the video: `Movie.2024.en.srt` (players auto-load it).
    #[default]
    Video,
    /// Keep the name the subtitle had online.
    Online,
    /// Video basename + language name: `Movie.2024.English.srt`.
    Language,
    /// Video basename + uploader: `Movie.2024.uploader.srt`.
    Uploader,
}

impl RenamePolicy {
    pub fn from_name(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "video" => Some(Self::Video),
            "online" => Some(Self::Online),
            "lang" | "language" => Some(Self::Language),
            "uploader" => Some(Self::Uploader),
            _ => None,
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Online => "online",
            Self::Language => "lang",
            Self::Uploader => "uploader",
        }
    }
}

/// What to do when a subtitle already exists (original's --sol/--los).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum OverwritePolicy {
    /// Server Over Local: overwrite the existing file.
    Sol,
    /// Local Over Server: keep the local file, skip that language.
    #[default]
    Los,
    /// Skip the video entirely if it already has any subtitle.
    Skip,
}

impl OverwritePolicy {
    pub fn from_name(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "sol" => Some(Self::Sol),
            "los" => Some(Self::Los),
            "skip" => Some(Self::Skip),
            _ => None,
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            Self::Sol => "sol",
            Self::Los => "los",
            Self::Skip => "skip",
        }
    }
}

fn sanitize_component(s: &str) -> String {
    s.chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// Destination path for a downloaded subtitle next to `video`.
/// `downloaded_name` is the filename the provider/archive gave us; its
/// extension (usually .srt) is preserved.
pub fn subtitle_destination(
    video: &Path,
    candidate: &SubtitleCandidate,
    downloaded_name: Option<&str>,
    policy: RenamePolicy,
) -> PathBuf {
    let dir = video.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let stem = video
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "subtitle".to_string());
    let ext = downloaded_name
        .and_then(|n| Path::new(n).extension())
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .filter(|e| !e.is_empty() && e.len() <= 5)
        .unwrap_or_else(|| "srt".to_string());
    let file_name = match policy {
        RenamePolicy::Video => format!("{stem}.{}.{ext}", candidate.language),
        RenamePolicy::Online => match downloaded_name {
            Some(n) if !n.trim().is_empty() => sanitize_component(
                Path::new(n)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .as_ref(),
            ),
            _ => format!("{stem}.{}.{ext}", candidate.language),
        },
        RenamePolicy::Language => {
            let name = language_by_code(&candidate.language)
                .map(|l| l.name)
                .unwrap_or(&candidate.language);
            format!("{stem}.{}.{ext}", sanitize_component(name))
        }
        RenamePolicy::Uploader => {
            let up = candidate
                .uploader
                .as_deref()
                .filter(|u| !u.trim().is_empty())
                .unwrap_or(&candidate.provider_id);
            format!(
                "{stem}.{}.{}.{ext}",
                candidate.language,
                sanitize_component(up)
            )
        }
    };
    dir.join(file_name)
}

/// True when `existing` (subtitle paths next to the video) already covers
/// `language`, e.g. `Movie.en.srt` or `Movie.English.srt`.
pub fn language_already_present(existing: &[PathBuf], language: &str) -> bool {
    let lang_name = language_by_code(language).map(|l| l.name.to_ascii_lowercase());
    existing.iter().any(|p| {
        let name = p
            .file_name()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        name.contains(&format!(".{}.", language.to_ascii_lowercase()))
            || lang_name
                .as_ref()
                .map(|n| name.contains(&format!(".{n}.")))
                .unwrap_or(false)
    })
}

// ------------------------------------------------------------ site scraping

/// URL slug for a title, as subtitle sites use in paths:
/// `"The Dark Knight"` -> `"the-dark-knight"`, `"Hannibal"` -> `"hannibal"`.
/// Lowercases, maps every run of non-alphanumeric characters (spaces,
/// apostrophes, punctuation) to a single `-`, and trims leading/trailing
/// `-`. Non-ASCII letters are kept (lowercased) so non-English titles
/// still slugify instead of vanishing.
pub fn title_slug(title: &str) -> String {
    let mut slug = String::new();
    let mut last_was_dash = true; // also trims leading dashes
    for c in title.chars() {
        if c.is_alphanumeric() {
            slug.extend(c.to_lowercase());
            last_was_dash = false;
        } else if !last_was_dash {
            slug.push('-');
            last_was_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

/// A user-editable subtitle website definition for the generic scraper
/// (`sd-scraper`). Stored in the config file; built-ins are seeded once
/// and then belong to the user (edits are never overwritten on upgrade).
/// Public pages only: no login, no CAPTCHA solving, no paywall bypass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteDefinition {
    pub name: String,
    pub enabled: bool,
    /// True for the shipped defaults (still fully editable/deletable).
    pub builtin: bool,
    /// Set when the definition was checked against the live site.
    /// Unverified definitions ship disabled and are labelled as such.
    pub verified: bool,
    pub notes: String,
    pub base_url: String,
    /// Placeholders: {query} {title} {title_slug} {year} {season}
    /// {episode} {imdb} {hash} {lang} {lang3} {lang_name}.
    /// Values are URL-encoded ({title_slug} is already slug-safe).
    pub search_url_template: String,
    /// Optional alternative template used when a moviehash is known.
    pub hash_url_template: Option<String>,
    /// Optional template preferred for TV queries (season/episode known),
    /// e.g. `https://subsource.net/subtitles/{title_slug}/season-{season}`.
    #[serde(default)]
    pub tv_search_url_template: Option<String>,
    /// Optional template preferred for movie queries.
    #[serde(default)]
    pub movie_search_url_template: Option<String>,
    /// Follow each result link to a detail page to find the download link.
    pub detail_step: bool,
    // CSS selectors (all optional; empty = zero-config auto-extraction).
    pub row_selector: String,
    pub title_selector: String,
    pub link_selector: String,
    pub language_selector: String,
    pub downloads_selector: String,
    pub download_link_selector: String,
    /// Regex alternative to selectors, with named groups:
    /// (?P<link>...) (?P<title>...) (?P<lang>...) (?P<downloads>...)
    pub result_regex: String,
    /// Regex to find the download link on a detail page (group 1 or
    /// named group `link`).
    pub download_regex: String,
    /// Build the download URL directly: {id} {detail} {lang} {lang3}.
    pub download_url_template: String,
    pub user_agent: Option<String>,
    /// Minimum delay between requests to this site (rate limit).
    pub delay_ms: u64,
}

impl Default for SiteDefinition {
    fn default() -> Self {
        Self {
            name: String::new(),
            enabled: true,
            builtin: false,
            verified: false,
            notes: String::new(),
            base_url: String::new(),
            search_url_template: String::new(),
            hash_url_template: None,
            tv_search_url_template: None,
            movie_search_url_template: None,
            detail_step: true,
            row_selector: String::new(),
            title_selector: String::new(),
            link_selector: String::new(),
            language_selector: String::new(),
            downloads_selector: String::new(),
            download_link_selector: String::new(),
            result_regex: String::new(),
            download_regex: String::new(),
            download_url_template: String::new(),
            user_agent: None,
            delay_ms: 1000,
        }
    }
}

impl SiteDefinition {
    /// Stable provider id for this site: `site:<slug>`.
    pub fn provider_id(&self) -> String {
        let slug: String = self
            .name
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        format!("site:{}", slug.trim_matches('-'))
    }
}

/// The SubSource built-in (added in schema 3). Kept as its own function
/// so the schema-2 -> 3 migration can append exactly this definition.
pub fn subsource_site() -> SiteDefinition {
    SiteDefinition {
        name: "SubSource".into(),
        enabled: false,
        builtin: true,
        verified: false,
        notes: "UNVERIFIED: page loads but subtitle rows appear JS/API-driven (checked 2026-12-16); enable and Test search from your connection.".into(),
        base_url: "https://subsource.net".into(),
        search_url_template: "https://subsource.net/subtitles/{title_slug}/season-{season}".into(),
        tv_search_url_template: Some(
            "https://subsource.net/subtitles/{title_slug}/season-{season}".into(),
        ),
        // Movie URL pattern unverified, so no movie template yet.
        movie_search_url_template: None,
        detail_step: true,
        ..Default::default()
    }
}

/// Built-in site definitions. All were checked from the build VM on
/// 2026-12-15 and every one bot-blocked it (see notes), so they ship
/// DISABLED and unverified: enable one, run "Test search", and adjust
/// selectors if the site's markup has changed. Parsers are fixture-tested.
pub fn builtin_sites() -> Vec<SiteDefinition> {
    vec![
        SiteDefinition {
            name: "OpenSubtitles.org (web)".into(),
            enabled: false,
            builtin: true,
            verified: false,
            notes: "UNVERIFIED: site answered a bot-check (HTTP 401) from the build VM. Public search pages only; enable and Test search from your connection.".into(),
            base_url: "https://www.opensubtitles.org".into(),
            search_url_template:
                "https://www.opensubtitles.org/en/search/sublanguageid-{lang3}/moviename-{query}"
                    .into(),
            hash_url_template: Some(
                "https://www.opensubtitles.org/en/search/sublanguageid-{lang3}/moviehash-{hash}"
                    .into(),
            ),
            detail_step: false,
            row_selector: "table#search_results tr, tr.change".into(),
            title_selector: "a".into(),
            link_selector: "a[href*='/subtitles/']".into(),
            download_url_template:
                "https://www.opensubtitles.org/en/subtitleserve/sub/{id}".into(),
            result_regex: r#"href="(?P<link>/en/subtitles/(?P<id>\d+)[^"]*)"[^>]*>(?P<title>[^<]+)"#
                .into(),
            ..Default::default()
        },
        SiteDefinition {
            name: "Podnapisi".into(),
            enabled: false,
            builtin: true,
            verified: false,
            notes: "UNVERIFIED: connection failed from the build VM. Enable and Test search; zero-config link extraction is the fallback.".into(),
            base_url: "https://www.podnapisi.net".into(),
            search_url_template:
                "https://www.podnapisi.net/subtitles/search/?keywords={query}".into(),
            detail_step: true,
            ..Default::default()
        },
        SiteDefinition {
            name: "YIFY Subtitles".into(),
            enabled: false,
            builtin: true,
            verified: false,
            notes: "UNVERIFIED: search page loaded but returned no server-side results from the build VM (JS-driven). Movies only.".into(),
            base_url: "https://yifysubtitles.ch".into(),
            search_url_template: "https://yifysubtitles.ch/search?q={query}".into(),
            detail_step: true,
            row_selector: "ul.media-list li".into(),
            link_selector: "a".into(),
            ..Default::default()
        },
        SiteDefinition {
            name: "SubDL".into(),
            enabled: false,
            builtin: true,
            verified: false,
            notes: "UNVERIFIED scraper fallback: Cloudflare challenge (HTTP 403) from the build VM. SubDL is in the default search list via its API provider (free API key in Settings > Providers); this site definition stays disabled so SubDL is not searched twice. Enable only as a manual fallback.".into(),
            base_url: "https://subdl.com".into(),
            search_url_template: "https://subdl.com/search?q={query}".into(),
            detail_step: true,
            ..Default::default()
        },
        subsource_site(),
    ]
}

// ------------------------------------------------------------------- config

fn default_translation_provider() -> String {
    "mymemory".to_string()
}
fn default_libretranslate_endpoint() -> String {
    "https://libretranslate.de".to_string()
}
fn default_translate_source() -> String {
    "en".to_string()
}
fn default_translate_target() -> String {
    "fa".to_string()
}
fn default_stamp_position() -> String {
    "beginning".to_string()
}
fn default_ui_language() -> String {
    "en".to_string()
}
fn default_short_line_max_cps() -> f64 {
    20.0
}
fn default_encoding_target() -> String {
    "utf-8".to_string()
}
fn default_true() -> bool {
    true
}
fn default_encoding_low_confidence_threshold() -> u8 {
    60
}
fn default_encoding_output_mode() -> String {
    "in_place_backup".to_string()
}

/// Persisted settings. The OpenSubtitles password is deliberately NOT here:
/// it is session-only and never written to disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Config schema version (2 = scraper sites added; 3 = translation
    /// settings + SubSource built-in site; 4 = encoding settings;
    /// 5 = proxy settings + SubDL API key).
    #[serde(default)]
    pub schema_version: u32,
    pub languages: Vec<String>,
    pub enabled_providers: Vec<String>,
    pub opensubtitles_api_key: Option<String>,
    pub opensubtitles_username: Option<String>,
    pub rename_policy: RenamePolicy,
    pub overwrite_policy: OverwritePolicy,
    pub convert_to_utf8: bool,
    pub recursive: bool,
    pub hearing_impaired: bool,
    /// Scraper site definitions (built-ins seeded once, then user-owned).
    #[serde(default)]
    pub sites: Vec<SiteDefinition>,
    #[serde(default)]
    pub sites_initialized: bool,
    // --- translation (schema 3) ---
    /// `"mymemory"` or `"libretranslate"`.
    #[serde(default = "default_translation_provider")]
    pub translation_provider: String,
    /// Optional email for MyMemory's higher anonymous quota.
    #[serde(default)]
    pub mymemory_email: Option<String>,
    #[serde(default = "default_libretranslate_endpoint")]
    pub libretranslate_endpoint: String,
    #[serde(default)]
    pub libretranslate_api_key: Option<String>,
    #[serde(default = "default_translate_source")]
    pub translate_source: String,
    #[serde(default = "default_translate_target")]
    pub translate_target: String,
    /// User glossary: (source term, preferred translation) pairs.
    #[serde(default)]
    pub glossary: Vec<(String, String)>,
    /// Download the best match automatically after a search.
    #[serde(default)]
    pub auto_download_best: bool,
    // --- subtitle editor / UI (schema 3, v0.2) ---
    /// Stamp a credit line into saved subtitles.
    #[serde(default)]
    pub stamp_enabled: bool,
    #[serde(default)]
    pub stamp_text: String,
    /// `"beginning"`, `"end"`, or `"both"`.
    #[serde(default = "default_stamp_position")]
    pub stamp_position: String,
    #[serde(default = "default_ui_language")]
    pub ui_language: String,
    /// Reading-speed ceiling for the editor's short-line check
    /// (characters per second).
    #[serde(default = "default_short_line_max_cps")]
    pub short_line_max_cps: f64,
    // --- encoding (schema 4, v0.3) ---
    /// Target encoding for auto-conversion / batch conversion,
    /// e.g. `"utf-8"` or `"windows-1256"` (names as in `sd-encoding`).
    #[serde(default = "default_encoding_target")]
    pub encoding_target: String,
    /// Write a BOM when the target encoding supports one.
    #[serde(default)]
    pub encoding_bom: bool,
    /// Auto-convert downloaded subtitles to `encoding_target`.
    /// On migration from schema < 4 this is initialised from the
    /// legacy `convert_to_utf8` flag (see `normalize`).
    #[serde(default = "default_true")]
    pub encoding_auto_convert_downloads: bool,
    /// Keep a `.bak` copy when converting a file in place.
    #[serde(default = "default_true")]
    pub encoding_backup: bool,
    /// Detections below this confidence (0-100) are not auto-converted.
    #[serde(default = "default_encoding_low_confidence_threshold")]
    pub encoding_low_confidence_threshold: u8,
    /// `"in_place_backup"` | `"suffix"` | `"output_folder"`.
    #[serde(default = "default_encoding_output_mode")]
    pub encoding_output_mode: String,
    // --- proxy + SubDL (schema 5, v0.4) ---
    /// Proxy settings for ALL network traffic (see `sd-net`). The
    /// password, when set, lives in this file like the API keys.
    #[serde(default)]
    pub proxy: ProxyConfig,
    /// Optional SubDL API key (empty = not configured). Masked in the
    /// GUI; never logged.
    #[serde(default)]
    pub subdl_api_key: String,
    /// Runtime-only restriction from CLI --site (never persisted).
    #[serde(skip)]
    pub site_filter: Vec<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            languages: vec!["en".to_string(), "fa".to_string()],
            // OpenSubtitles REST API is optional (needs the user's own
            // key): off by default, enabled in Settings/--provider.
            // SubDL + Subf2m are in the default search list (v0.4);
            // SubDL reports one clear line until a free API key is set.
            enabled_providers: vec![
                "thesubdb".to_string(),
                "gestdown".to_string(),
                "subdl".to_string(),
                "subf2m".to_string(),
            ],
            opensubtitles_api_key: None,
            opensubtitles_username: None,
            rename_policy: RenamePolicy::Video,
            overwrite_policy: OverwritePolicy::Los,
            convert_to_utf8: true,
            recursive: true,
            hearing_impaired: false,
            schema_version: 5,
            sites: builtin_sites(),
            sites_initialized: true,
            translation_provider: default_translation_provider(),
            mymemory_email: None,
            libretranslate_endpoint: default_libretranslate_endpoint(),
            libretranslate_api_key: None,
            translate_source: default_translate_source(),
            translate_target: default_translate_target(),
            glossary: Vec::new(),
            auto_download_best: false,
            stamp_enabled: false,
            stamp_text: String::new(),
            stamp_position: default_stamp_position(),
            ui_language: default_ui_language(),
            short_line_max_cps: default_short_line_max_cps(),
            encoding_target: default_encoding_target(),
            encoding_bom: false,
            encoding_auto_convert_downloads: true,
            encoding_backup: true,
            encoding_low_confidence_threshold: default_encoding_low_confidence_threshold(),
            encoding_output_mode: default_encoding_output_mode(),
            proxy: ProxyConfig::default(),
            subdl_api_key: String::new(),
            site_filter: Vec::new(),
        }
    }
}

impl AppConfig {
    /// Per-OS config file: `%APPDATA%\SubDownloader-RS\config.json` on
    /// Windows, `~/Library/Application Support/...` on macOS,
    /// `~/.config/subdownloader-rs/config.json` on Linux.
    pub fn config_path() -> Option<PathBuf> {
        directories::ProjectDirs::from("", "", APP_NAME).map(|d| d.config_dir().join("config.json"))
    }

    pub fn load_from(path: &Path) -> SdResult<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let mut cfg: Self = serde_json::from_str(&text).unwrap_or_default();
                cfg.normalize();
                Ok(cfg)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Seed built-in sites exactly once; user edits/deletions persist.
    /// Schema 2 -> 3 migration appends the SubSource built-in exactly
    /// once (only when no site name already mentions SubSource) and
    /// preserves every existing user site and setting; translation
    /// fields arrive via serde defaults on load. Schema 3 -> 4 adds
    /// the encoding settings (serde defaults), initialising
    /// `encoding_auto_convert_downloads` from the legacy
    /// `convert_to_utf8` flag so an old opt-out stays opted out.
    /// Schema 4 -> 5 adds the proxy settings (default: no proxy) and
    /// the SubDL API key (default: empty) via serde defaults, and
    /// appends the new default providers `subdl` + `subf2m` to
    /// `enabled_providers` (once, at migration; removing them later
    /// is respected because the schema is then 5). Every other
    /// existing setting is preserved. The built-in SubDL *scraper*
    /// site stays as-is (disabled by default): the API provider is
    /// the default SubDL entry, so there is no double search, and a
    /// user-customised copy is never touched.
    pub fn normalize(&mut self) {
        if !self.sites_initialized {
            if self.sites.is_empty() {
                self.sites = builtin_sites();
            }
            self.sites_initialized = true;
        }
        if self.schema_version < 3 {
            if !self
                .sites
                .iter()
                .any(|s| s.name.to_ascii_lowercase().contains("subsource"))
            {
                self.sites.push(subsource_site());
            }
        }
        if self.schema_version < 4 {
            self.encoding_auto_convert_downloads = self.convert_to_utf8;
            self.schema_version = 4;
        }
        if self.schema_version < 5 {
            for id in ["subdl", "subf2m"] {
                if !self.enabled_providers.iter().any(|p| p == id) {
                    self.enabled_providers.push(id.to_string());
                }
            }
            self.schema_version = 5;
        }
        // Defensive cleanup of hand-edited proxy settings.
        if self.proxy.connect_timeout_secs == 0 {
            self.proxy.connect_timeout_secs = proxy::DEFAULT_CONNECT_TIMEOUT_SECS;
        }
        // Defensive cleanup of hand-edited encoding settings.
        if self.encoding_target.trim().is_empty() {
            self.encoding_target = default_encoding_target();
        }
        self.encoding_low_confidence_threshold = self.encoding_low_confidence_threshold.min(100);
        if !matches!(
            self.encoding_output_mode.as_str(),
            "in_place_backup" | "suffix" | "output_folder"
        ) {
            self.encoding_output_mode = default_encoding_output_mode();
        }
    }

    pub fn load() -> Self {
        let mut cfg = Self::config_path()
            .and_then(|p| Self::load_from(&p).ok())
            .unwrap_or_default();
        // Environment wins over the file, so keys can stay out of disk.
        if let Ok(key) = std::env::var("OPENSUBTITLES_API_KEY") {
            if !key.trim().is_empty() {
                cfg.opensubtitles_api_key = Some(key);
            }
        }
        cfg
    }

    pub fn save_to(&self, path: &Path) -> SdResult<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text =
            serde_json::to_string_pretty(self).map_err(|e| SdError::Invalid(e.to_string()))?;
        std::fs::write(path, text)?;
        // The file may hold an API key: owner-only on Unix, best effort.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn save(&self) -> SdResult<()> {
        match Self::config_path() {
            Some(p) => self.save_to(&p),
            None => Err(SdError::Message("no config directory available".into())),
        }
    }

    pub fn provider_enabled(&self, id: &str) -> bool {
        self.enabled_providers.iter().any(|p| p == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_table_has_50_plus_and_persian() {
        assert!(LANGUAGES.len() >= 50, "got {}", LANGUAGES.len());
        let fa = language_by_code("fa").unwrap();
        assert_eq!(fa.name, "Persian");
        assert_eq!(fa.opensubtitles, "fa");
        assert_eq!(language_by_code("per").unwrap().code, "fa");
        assert_eq!(language_by_code("EN").unwrap().code, "en");
        assert_eq!(language_by_code("pt-br").unwrap().thesubdb, "pt");
        assert!(language_by_code("xx").is_none());
    }

    #[test]
    fn parse_language_list_dedupes_and_reports_bad() {
        let (ok, bad) = parse_language_list("en, fa en,zz");
        assert_eq!(ok, vec!["en", "fa"]);
        assert_eq!(bad, vec!["zz"]);
    }

    #[test]
    fn hash_match_beats_popularity_and_language_order_matters() {
        let mut hashed = SubtitleCandidate::new("1", "p", "fa");
        hashed.hash_match = true;
        let mut popular = SubtitleCandidate::new("2", "p", "en");
        popular.download_count = 1_000_000;
        let prefs = vec!["en".to_string(), "fa".to_string()];
        assert!(score_candidate(&hashed, &prefs, false) > score_candidate(&popular, &prefs, false));
        let mut en = SubtitleCandidate::new("3", "p", "en");
        en.release = "a".into();
        let mut fa = SubtitleCandidate::new("4", "p", "fa");
        fa.release = "b".into();
        let ranked = rank_candidates(vec![fa, en], &prefs, false);
        assert_eq!(ranked[0].language, "en");
    }

    #[test]
    fn rank_dedupes_same_release() {
        let mut a = SubtitleCandidate::new("1", "p1", "en");
        a.release = "Movie.2024".into();
        a.download_count = 10;
        let mut b = SubtitleCandidate::new("2", "p2", "en");
        b.release = "movie.2024".into();
        let ranked = rank_candidates(vec![a, b], &["en".to_string()], false);
        assert_eq!(ranked.len(), 1);
    }

    #[test]
    fn rename_policies() {
        let video = Path::new("/films/Movie.2024.mkv");
        let mut c = SubtitleCandidate::new("1", "opensubtitles", "fa");
        c.uploader = Some("some/user".into());
        assert_eq!(
            subtitle_destination(video, &c, Some("x.srt"), RenamePolicy::Video),
            PathBuf::from("/films/Movie.2024.fa.srt")
        );
        assert_eq!(
            subtitle_destination(video, &c, Some("Online.Name.srt"), RenamePolicy::Online),
            PathBuf::from("/films/Online.Name.srt")
        );
        assert_eq!(
            subtitle_destination(video, &c, None, RenamePolicy::Language),
            PathBuf::from("/films/Movie.2024.Persian.srt")
        );
        assert_eq!(
            subtitle_destination(video, &c, None, RenamePolicy::Uploader),
            PathBuf::from("/films/Movie.2024.fa.some_user.srt")
        );
    }

    #[test]
    fn existing_language_detection() {
        let existing = vec![
            PathBuf::from("/f/Movie.en.srt"),
            PathBuf::from("/f/Movie.Persian.srt"),
        ];
        assert!(language_already_present(&existing, "en"));
        assert!(language_already_present(&existing, "fa"));
        assert!(!language_already_present(&existing, "de"));
    }

    #[test]
    fn title_slug_cases() {
        assert_eq!(title_slug("Hannibal"), "hannibal");
        assert_eq!(title_slug("The Dark Knight"), "the-dark-knight");
        // Apostrophes and punctuation become single dashes, runs collapse,
        // leading/trailing dashes are trimmed.
        assert_eq!(title_slug("Ocean's Eleven"), "ocean-s-eleven");
        assert_eq!(
            title_slug("  Spider-Man:  No Way Home! "),
            "spider-man-no-way-home"
        );
        assert_eq!(title_slug("WALL·E"), "wall-e");
        assert_eq!(title_slug(""), "");
        assert_eq!(title_slug("!!!"), "");
    }

    #[test]
    fn schema2_config_migrates_to_5_preserving_user_data() {
        // A v0.1 (schema 2) config: changed language, one custom site,
        // no translation fields at all.
        let json = r#"{
            "schema_version": 2,
            "languages": ["fa"],
            "enabled_providers": ["gestdown"],
            "rename_policy": "online",
            "sites_initialized": true,
            "sites": [{
                "name": "My Custom Site",
                "enabled": true,
                "base_url": "https://example.com",
                "search_url_template": "https://example.com/s?q={query}"
            }]
        }"#;
        let mut cfg: AppConfig = serde_json::from_str(json).unwrap();
        cfg.normalize();
        assert_eq!(cfg.schema_version, 5);
        // User settings and custom site preserved untouched.
        assert_eq!(cfg.languages, vec!["fa"]);
        // Schema-5 migration appends the new default providers once.
        assert_eq!(cfg.enabled_providers, vec!["gestdown", "subdl", "subf2m"]);
        assert_eq!(cfg.rename_policy, RenamePolicy::Online);
        assert_eq!(cfg.sites.len(), 2);
        assert_eq!(cfg.sites[0].name, "My Custom Site");
        assert!(cfg.sites[0].enabled);
        assert_eq!(cfg.sites[0].tv_search_url_template, None);
        assert_eq!(cfg.sites[0].movie_search_url_template, None);
        // SubSource appended once, disabled/unverified, TV template set.
        let sub = &cfg.sites[1];
        assert_eq!(sub.name, "SubSource");
        assert!(!sub.enabled && sub.builtin && !sub.verified && sub.detail_step);
        assert_eq!(
            sub.tv_search_url_template.as_deref(),
            Some("https://subsource.net/subtitles/{title_slug}/season-{season}")
        );
        assert_eq!(
            sub.search_url_template,
            sub.tv_search_url_template.clone().unwrap()
        );
        assert_eq!(sub.movie_search_url_template, None);
        // Translation defaults filled.
        assert_eq!(cfg.translation_provider, "mymemory");
        assert_eq!(cfg.mymemory_email, None);
        assert_eq!(cfg.libretranslate_endpoint, "https://libretranslate.de");
        assert_eq!(cfg.libretranslate_api_key, None);
        assert_eq!(cfg.translate_source, "en");
        assert_eq!(cfg.translate_target, "fa");
        assert!(cfg.glossary.is_empty());
        assert!(!cfg.auto_download_best);
        assert!(!cfg.stamp_enabled);
        assert_eq!(cfg.stamp_text, "");
        assert_eq!(cfg.stamp_position, "beginning");
        assert_eq!(cfg.ui_language, "en");
        assert_eq!(cfg.short_line_max_cps, 20.0);
        // Encoding defaults (schema 4); the schema-2 file had no
        // convert_to_utf8, so it defaults true and auto-convert follows.
        assert_eq!(cfg.encoding_target, "utf-8");
        assert!(!cfg.encoding_bom);
        assert!(cfg.encoding_auto_convert_downloads);
        assert!(cfg.encoding_backup);
        assert_eq!(cfg.encoding_low_confidence_threshold, 60);
        assert_eq!(cfg.encoding_output_mode, "in_place_backup");
        // Migration is idempotent: a second normalize adds nothing, and
        // deleting SubSource after migration is respected.
        cfg.normalize();
        assert_eq!(cfg.sites.len(), 2);
        cfg.sites.retain(|s| s.name != "SubSource");
        cfg.normalize();
        assert_eq!(cfg.sites.len(), 1);
    }

    #[test]
    fn schema3_config_migrates_to_5_preserving_sites_and_settings() {
        // A v0.2 (schema 3) config with the legacy UTF-8 conversion
        // switched OFF and a customised site list.
        let json = r#"{
            "schema_version": 3,
            "languages": ["fa", "en"],
            "enabled_providers": ["gestdown"],
            "convert_to_utf8": false,
            "translation_provider": "libretranslate",
            "ui_language": "fa",
            "sites_initialized": true,
            "sites": [{
                "name": "My Custom Site",
                "enabled": true,
                "base_url": "https://example.com",
                "search_url_template": "https://example.com/s?q={query}"
            }]
        }"#;
        let mut cfg: AppConfig = serde_json::from_str(json).unwrap();
        cfg.normalize();
        assert_eq!(cfg.schema_version, 5);
        // Everything the user had is preserved; no site is appended
        // (SubSource seeding was a schema-3 step, already done).
        assert_eq!(cfg.languages, vec!["fa", "en"]);
        assert_eq!(cfg.translation_provider, "libretranslate");
        assert_eq!(cfg.ui_language, "fa");
        assert_eq!(cfg.sites.len(), 1);
        assert_eq!(cfg.sites[0].name, "My Custom Site");
        // Legacy opt-out carries over to the new auto-convert flag.
        assert!(!cfg.convert_to_utf8);
        assert!(!cfg.encoding_auto_convert_downloads);
        // Remaining encoding fields take their defaults.
        assert_eq!(cfg.encoding_target, "utf-8");
        assert!(!cfg.encoding_bom);
        assert!(cfg.encoding_backup);
        assert_eq!(cfg.encoding_low_confidence_threshold, 60);
        assert_eq!(cfg.encoding_output_mode, "in_place_backup");
        // Idempotent, and a post-migration opt-in is not overwritten by the
        // legacy flag on later loads.
        cfg.encoding_auto_convert_downloads = true;
        cfg.normalize();
        assert!(cfg.encoding_auto_convert_downloads);
        assert_eq!(cfg.schema_version, 5);

        // Legacy opt-in likewise carries over.
        let json_on = json.replace("\"convert_to_utf8\": false", "\"convert_to_utf8\": true");
        let mut cfg: AppConfig = serde_json::from_str(&json_on).unwrap();
        cfg.normalize();
        assert!(cfg.encoding_auto_convert_downloads);
    }

    #[test]
    fn schema4_config_migrates_to_5_with_proxy_and_subdl_defaults() {
        // A v0.3 (schema 4) config: no proxy, no SubDL key.
        let json = r#"{
            "schema_version": 4,
            "languages": ["fa"],
            "enabled_providers": ["gestdown", "thesubdb"],
            "encoding_target": "windows-1256",
            "encoding_auto_convert_downloads": false,
            "sites_initialized": true,
            "sites": [{
                "name": "My Custom Site",
                "enabled": true,
                "base_url": "https://example.com",
                "search_url_template": "https://example.com/s?q={query}"
            }]
        }"#;
        let mut cfg: AppConfig = serde_json::from_str(json).unwrap();
        cfg.normalize();
        assert_eq!(cfg.schema_version, 5);
        // Everything preserved, including the encoding opt-out (the
        // schema-4 value must not be re-derived from the legacy flag).
        assert_eq!(cfg.languages, vec!["fa"]);
        assert_eq!(cfg.encoding_target, "windows-1256");
        assert!(!cfg.encoding_auto_convert_downloads);
        assert_eq!(cfg.sites.len(), 1);
        // New fields take safe defaults: direct connections, no key.
        assert_eq!(cfg.proxy, ProxyConfig::default());
        assert_eq!(cfg.proxy.mode, ProxyMode::None);
        assert_eq!(cfg.proxy.no_proxy, proxy::DEFAULT_NO_PROXY);
        assert_eq!(
            cfg.proxy.connect_timeout_secs,
            proxy::DEFAULT_CONNECT_TIMEOUT_SECS
        );
        assert_eq!(cfg.subdl_api_key, "");
        // SubDL + Subf2m join the default search list at migration.
        assert_eq!(
            cfg.enabled_providers,
            vec!["gestdown", "thesubdb", "subdl", "subf2m"]
        );
        // Removing them after migration is respected (schema is 5 now).
        cfg.enabled_providers
            .retain(|p| p != "subdl" && p != "subf2m");
        cfg.normalize();
        assert_eq!(cfg.enabled_providers, vec!["gestdown", "thesubdb"]);
        // Idempotent; a configured proxy survives later loads untouched.
        cfg.proxy = ProxyConfig::parse_url("http://proxy.local:3128").unwrap();
        cfg.subdl_api_key = "k".into();
        cfg.normalize();
        assert_eq!(cfg.schema_version, 5);
        assert_eq!(cfg.proxy.host, "proxy.local");
        assert_eq!(cfg.proxy.port, 3128);
        assert_eq!(cfg.subdl_api_key, "k");
        // Hand-edited zero connect timeout is repaired, not fatal.
        cfg.proxy.connect_timeout_secs = 0;
        cfg.normalize();
        assert_eq!(
            cfg.proxy.connect_timeout_secs,
            proxy::DEFAULT_CONNECT_TIMEOUT_SECS
        );
    }

    #[test]
    fn builtin_sites_include_disabled_subsource() {
        let sites = builtin_sites();
        let sub = sites.iter().find(|s| s.name == "SubSource").unwrap();
        assert!(!sub.enabled && !sub.verified && sub.builtin);
        assert_eq!(sub.base_url, "https://subsource.net");
        assert!(sub.notes.contains("UNVERIFIED"));
        assert_eq!(AppConfig::default().schema_version, 5);
        // Default search list includes SubDL (API) + Subf2m; the SubDL
        // scraper site definition stays disabled (no double search).
        let default = AppConfig::default();
        assert!(default.provider_enabled("subdl"));
        assert!(default.provider_enabled("subf2m"));
        let subdl_site = sites.iter().find(|s| s.name == "SubDL").unwrap();
        assert!(!subdl_site.enabled);
        assert!(subdl_site.notes.contains("API provider"));
    }

    #[test]
    fn config_round_trip() {
        let dir = std::env::temp_dir().join(format!("sd-core-test-{}", std::process::id()));
        let path = dir.join("config.json");
        let mut cfg = AppConfig::default();
        cfg.languages = vec!["fa".into()];
        cfg.rename_policy = RenamePolicy::Online;
        cfg.overwrite_policy = OverwritePolicy::Sol;
        cfg.translation_provider = "libretranslate".into();
        cfg.glossary = vec![("hello".into(), "سلام".into())];
        cfg.auto_download_best = true;
        cfg.encoding_target = "windows-1256".into();
        cfg.encoding_bom = true;
        cfg.encoding_auto_convert_downloads = false;
        cfg.encoding_backup = false;
        cfg.encoding_low_confidence_threshold = 75;
        cfg.encoding_output_mode = "suffix".into();
        cfg.proxy = ProxyConfig::parse_url("socks5h://alice:secret@127.0.0.1:9050").unwrap();
        cfg.subdl_api_key = "subdl-test-key".into();
        cfg.save_to(&path).unwrap();
        let loaded = AppConfig::load_from(&path).unwrap();
        assert_eq!(loaded.languages, vec!["fa"]);
        assert_eq!(loaded.schema_version, 5);
        assert_eq!(loaded.translation_provider, "libretranslate");
        assert_eq!(
            loaded.glossary,
            vec![("hello".to_string(), "سلام".to_string())]
        );
        assert!(loaded.auto_download_best);
        assert_eq!(loaded.encoding_target, "windows-1256");
        assert!(loaded.encoding_bom);
        assert!(!loaded.encoding_auto_convert_downloads);
        assert!(!loaded.encoding_backup);
        assert_eq!(loaded.encoding_low_confidence_threshold, 75);
        assert_eq!(loaded.encoding_output_mode, "suffix");
        assert_eq!(loaded.proxy, cfg.proxy);
        assert_eq!(loaded.proxy.mode, ProxyMode::Manual);
        assert_eq!(loaded.subdl_api_key, "subdl-test-key");
        assert_eq!(loaded.rename_policy, RenamePolicy::Online);
        assert_eq!(loaded.overwrite_policy, OverwritePolicy::Sol);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
