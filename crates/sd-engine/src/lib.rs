//! Batch orchestration: scan -> hash -> search every enabled provider ->
//! merge/dedupe/score -> download best-per-language (or a chosen one) ->
//! extract archives -> optional encoding conversion (sd-encoding) ->
//! atomic write with the
//! configured rename/overwrite policy.
//!
//! Progress is reported through a callback so the GUI can run everything
//! on background threads and never freeze.

use sd_core::{
    language_already_present, subtitle_destination, AppConfig, OverwritePolicy, ProxyConfig,
    SdError, SdResult, SubtitleCandidate, VideoFile,
};
use sd_providers::{DownloadedSubtitle, ProviderRegistry, SearchQuery, UploadRequest};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Build the registry with every bundled provider. **This is the one line
/// to extend when adding a provider crate.**
///
/// Every provider's HTTP client is built through `sd-net` with
/// `config.proxy`, so proxy settings apply to all traffic. Invalid
/// proxy settings are an error here (fail-closed: no provider is ever
/// built with a direct client as a fallback).
pub fn default_registry(config: &AppConfig) -> SdResult<ProviderRegistry> {
    Ok(default_registry_with_login(config, None)?.0)
}

/// Like [`default_registry`], but logs in to OpenSubtitles first when
/// credentials are given (higher download quota). The password is used
/// once and never stored. Returns the registry plus an optional login
/// error message (login failure is non-fatal: API-key quota still works).
pub fn default_registry_with_login(
    config: &AppConfig,
    login: Option<(&str, &str)>,
) -> SdResult<(ProviderRegistry, Option<String>)> {
    let mut registry = ProviderRegistry::new();
    let opensubtitles = sd_provider_opensubtitles::OpenSubtitlesProvider::new(
        config.opensubtitles_api_key.clone(),
        &config.proxy,
    )?;
    let mut login_error = None;
    if let Some((user, pass)) = login {
        if let Err(e) = opensubtitles.login(user, pass) {
            login_error = Some(e.to_string());
        }
    }
    registry.register(Box::new(opensubtitles));
    registry.register(Box::new(sd_provider_thesubdb::TheSubDbProvider::new(
        &config.proxy,
    )?));
    registry.register(Box::new(sd_provider_gestdown::GestdownProvider::new(
        &config.proxy,
    )?));
    // Default search list (v0.4): SubDL via its official API (free
    // key from config; one clear error line until set) and Subf2m
    // (keyless public pages).
    registry.register(Box::new(sd_provider_subdl::SubdlProvider::new(
        config.subdl_api_key.clone(),
        &config.proxy,
    )?));
    registry.register(Box::new(sd_provider_subf2m::Subf2mProvider::new(
        &config.proxy,
    )?));
    // Scraper sites are primary: one provider per enabled site definition
    // (restricted by CLI --site when given).
    for site in &config.sites {
        if !site.enabled {
            continue;
        }
        if !config.site_filter.is_empty()
            && !config
                .site_filter
                .iter()
                .any(|f| f.eq_ignore_ascii_case(&site.name) || f == &site.provider_id())
        {
            continue;
        }
        registry.register(Box::new(sd_scraper::SiteProvider::new(
            site.clone(),
            &config.proxy,
        )?));
    }
    Ok((registry, login_error))
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProgressEvent {
    Scanning {
        inputs: usize,
    },
    Scanned {
        videos: usize,
    },
    Hashing {
        video: String,
    },
    Searching {
        video: String,
        provider: String,
    },
    ProviderError {
        video: String,
        provider: String,
        error: String,
    },
    Found {
        video: String,
        candidates: usize,
    },
    Downloading {
        video: String,
        language: String,
        provider: String,
    },
    Downloaded {
        video: String,
        path: PathBuf,
    },
    Skipped {
        video: String,
        reason: String,
    },
    Failed {
        video: String,
        error: String,
    },
    Done {
        downloaded: usize,
        skipped: usize,
        failed: usize,
    },
}

impl ProgressEvent {
    pub fn describe(&self) -> String {
        match self {
            Self::Scanning { inputs } => format!("Scanning {inputs} path(s)…"),
            Self::Scanned { videos } => format!("Found {videos} video(s)"),
            Self::Hashing { video } => format!("Hashing {video}"),
            Self::Searching { video, provider } => {
                format!("Searching {provider} for {video}…")
            }
            Self::ProviderError {
                provider, error, ..
            } => {
                format!("{provider}: {error}")
            }
            Self::Found { video, candidates } => {
                format!("{candidates} candidate(s) for {video}")
            }
            Self::Downloading {
                language, provider, ..
            } => {
                format!("Downloading {language} subtitle from {provider}…")
            }
            Self::Downloaded { path, .. } => format!("Saved {}", path.display()),
            Self::Skipped { video, reason } => format!("Skipped {video}: {reason}"),
            Self::Failed { video, error } => format!("Failed {video}: {error}"),
            Self::Done {
                downloaded,
                skipped,
                failed,
            } => {
                format!("Done: {downloaded} downloaded, {skipped} skipped, {failed} failed")
            }
        }
    }
}

pub type Progress<'a> = &'a (dyn Fn(ProgressEvent) + Send + Sync);

#[derive(Debug, Clone)]
pub struct VideoSearchResult {
    pub video: VideoFile,
    pub candidates: Vec<SubtitleCandidate>,
    /// Non-fatal per-provider errors, for display.
    pub errors: Vec<String>,
}

/// Hash one video and search all applicable providers, merging results.
/// A failing provider never sinks the others.
pub fn search_video(
    registry: &ProviderRegistry,
    config: &AppConfig,
    video: &VideoFile,
    progress: Progress,
) -> VideoSearchResult {
    let mut query = SearchQuery::from_video(video, config.languages.clone());
    query.hearing_impaired = config.hearing_impaired;
    progress(ProgressEvent::Hashing {
        video: video.file_name(),
    });
    match sd_hash::hash_file(&video.path) {
        Ok(hashes) => {
            query.moviehash = Some(hashes.moviehash);
            query.thesubdb_hash = Some(hashes.thesubdb);
        }
        Err(e) => {
            // Too small to hash: title-based search still works.
            progress(ProgressEvent::ProviderError {
                video: video.file_name(),
                provider: "hash".into(),
                error: e.to_string(),
            });
        }
    }

    let mut all = Vec::new();
    let mut errors = Vec::new();
    for provider in registry.applicable(&config.enabled_providers, &query) {
        progress(ProgressEvent::Searching {
            video: video.file_name(),
            provider: provider.name().to_string(),
        });
        match provider.search(&query) {
            Ok(mut found) => all.append(&mut found),
            Err(e) => {
                errors.push(format!("{}: {e}", provider.name()));
                progress(ProgressEvent::ProviderError {
                    video: video.file_name(),
                    provider: provider.name().to_string(),
                    error: e.to_string(),
                });
            }
        }
    }
    let candidates = sd_release::rank_for_video(
        &video.file_name(),
        all,
        &config.languages,
        config.hearing_impaired,
    );
    progress(ProgressEvent::Found {
        video: video.file_name(),
        candidates: candidates.len(),
    });
    VideoSearchResult {
        video: video.clone(),
        candidates,
        errors,
    }
}

/// Extract a subtitle from downloaded bytes: plain .srt passes through,
/// .zip picks the best-matching subtitle entry, .gz is gunzipped.
pub fn extract_subtitle(
    downloaded: &DownloadedSubtitle,
    prefer_language: &str,
) -> SdResult<(Vec<u8>, Option<String>)> {
    extract_subtitle_for(downloaded, prefer_language, None, None)
}

/// Like [`extract_subtitle`], but for TV the zip entry matching
/// `season`/`episode` wins — essential for full-season packs
/// (SubDL/Subf2m), whose archives hold every episode.
pub fn extract_subtitle_for(
    downloaded: &DownloadedSubtitle,
    prefer_language: &str,
    season: Option<u32>,
    episode: Option<u32>,
) -> SdResult<(Vec<u8>, Option<String>)> {
    let bytes = &downloaded.bytes;
    if bytes.starts_with(b"PK\x03\x04") {
        return extract_zip(bytes, prefer_language, season, episode);
    }
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut decoder = flate2::read::GzDecoder::new(bytes.as_slice());
        let mut out = Vec::new();
        decoder.read_to_end(&mut out)?;
        let name = downloaded
            .file_name
            .as_ref()
            .map(|n| n.trim_end_matches(".gz").to_string());
        return Ok((out, name));
    }
    Ok((bytes.clone(), downloaded.file_name.clone()))
}

fn extract_zip(
    bytes: &[u8],
    prefer_language: &str,
    season: Option<u32>,
    episode: Option<u32>,
) -> SdResult<(Vec<u8>, Option<String>)> {
    let cursor = std::io::Cursor::new(bytes.to_vec());
    let mut archive = zip::ZipArchive::new(cursor)
        .map_err(|e| SdError::Invalid(format!("bad zip archive: {e}")))?;
    let mut best: Option<(i32, usize, String)> = None;
    for i in 0..archive.len() {
        let Ok(file) = archive.by_index(i) else {
            continue;
        };
        let name = file.name().to_string();
        if !sd_scan::is_subtitle(Path::new(&name)) {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let mut score = 0;
        if let (Some(s), Some(e)) = (season, episode) {
            // Season-pack archives: the wanted episode's entry must
            // win over every other episode in the pack.
            let tags = sd_release::parse_release(&name);
            if tags.season == Some(s) && tags.episode == Some(e) {
                score += 100;
            } else if tags.episode.is_some() {
                score -= 100;
            }
        }
        if lower.contains(&format!(".{}.", prefer_language.to_ascii_lowercase())) {
            score += 10;
        }
        if lower.ends_with(".srt") {
            score += 5;
        }
        if best.as_ref().map(|(s, _, _)| score > *s).unwrap_or(true) {
            best = Some((score, i, name));
        }
    }
    let Some((_, index, name)) = best else {
        return Err(SdError::Invalid("archive contains no subtitle file".into()));
    };
    let mut file = archive
        .by_index(index)
        .map_err(|e| SdError::Invalid(e.to_string()))?;
    let mut out = Vec::new();
    file.read_to_end(&mut out)?;
    let base = Path::new(&name)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned());
    Ok((out, base))
}

/// Canonical encoding name for comparisons: `sd-encoding`'s name for
/// the encoding when it knows it, else the lowercased input.
pub fn canonical_encoding(name: &str) -> String {
    sd_encoding::encoding_by_name(name)
        .map(|info| info.name)
        .unwrap_or_else(|| name.trim().to_ascii_lowercase())
}

/// True when `detected` needs no conversion to reach `target`:
/// same encoding, or plain ASCII headed for UTF-8 (ASCII is a
/// subset). BOM state is checked separately by the caller.
pub fn already_target_encoding(detected: &str, target: &str) -> bool {
    let detected = canonical_encoding(detected);
    let target = canonical_encoding(target);
    detected == target || (matches!(detected.as_str(), "ascii" | "us-ascii") && target == "utf-8")
}

/// Whether `bytes` already carry the BOM `target`/`want_bom` asks for
/// (only UTF-8/16/32 have BOMs worth checking here).
pub fn bom_state_matches(bytes: &[u8], target: &str, want_bom: bool) -> bool {
    let has_bom = match canonical_encoding(target).as_str() {
        "utf-8" => bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
        "utf-16le" => bytes.starts_with(&[0xFF, 0xFE]),
        "utf-16be" => bytes.starts_with(&[0xFE, 0xFF]),
        "utf-32le" => bytes.starts_with(&[0xFF, 0xFE, 0x00, 0x00]),
        "utf-32be" => bytes.starts_with(&[0x00, 0x00, 0xFE, 0xFF]),
        _ => return true,
    };
    has_bom == want_bom
}

/// Convert downloaded subtitle bytes to the configured target
/// encoding when auto-conversion is on (`encoding_auto_convert_downloads`,
/// or the legacy `convert_to_utf8` flag). Detection is via
/// `sd-encoding`; a detection below
/// `encoding_low_confidence_threshold` keeps the original bytes
/// untouched (never garble a subtitle on a guess) and warns through
/// `progress`. Already-target bytes pass through. Mojibake is fixed
/// on the way. Returns the bytes to write.
pub fn maybe_convert_downloaded(
    bytes: Vec<u8>,
    config: &AppConfig,
    video_name: &str,
    progress: Progress,
) -> Vec<u8> {
    if !config.encoding_auto_convert_downloads && !config.convert_to_utf8 {
        return bytes;
    }
    let target = canonical_encoding(&config.encoding_target);
    if sd_encoding::encoding_by_name(&target).is_none() {
        progress(ProgressEvent::ProviderError {
            video: video_name.to_string(),
            provider: "encoding".into(),
            error: format!(
                "unknown target encoding '{}', keeping original encoding",
                config.encoding_target
            ),
        });
        return bytes;
    }
    let detection = sd_encoding::detect(&bytes);
    if !detection.mojibake
        && already_target_encoding(&detection.encoding, &target)
        && bom_state_matches(&bytes, &target, config.encoding_bom)
    {
        return bytes;
    }
    if detection.confidence < config.encoding_low_confidence_threshold {
        progress(ProgressEvent::ProviderError {
            video: video_name.to_string(),
            provider: "encoding".into(),
            error: format!(
                "encoding {} ({}%) below {}% confidence threshold, keeping original encoding",
                detection.encoding, detection.confidence, config.encoding_low_confidence_threshold
            ),
        });
        return bytes;
    }
    let options = sd_encoding::ConvertOptions {
        bom: config.encoding_bom,
        line_endings: sd_encoding::LineEndings::Keep,
        unmappable: sd_encoding::UnmappablePolicy::ReplaceQuestion,
    };
    let converted = convert_detected(&bytes, &detection, &target, &options);
    match converted {
        Ok((out, loss_count)) => {
            let mut message = format!(
                "encoding {} ({}%) -> {}",
                detection.encoding, detection.confidence, target
            );
            if detection.mojibake {
                message.push_str(" (mojibake fixed)");
            }
            if loss_count > 0 {
                message.push_str(&format!(" ({loss_count} character(s) not representable)"));
            }
            progress(ProgressEvent::ProviderError {
                video: video_name.to_string(),
                provider: "encoding".into(),
                error: message,
            });
            out
        }
        Err(e) => {
            progress(ProgressEvent::ProviderError {
                video: video_name.to_string(),
                provider: "encoding".into(),
                error: format!(
                    "encoding {} -> {} failed ({e}), keeping original encoding",
                    detection.encoding, target
                ),
            });
            bytes
        }
    }
}

/// Convert `bytes` (already detected as `detection`) to `target`,
/// fixing mojibake when flagged. Returns (bytes, unmappable count).
fn convert_detected(
    bytes: &[u8],
    detection: &sd_encoding::Detection,
    target: &str,
    options: &sd_encoding::ConvertOptions,
) -> Result<(Vec<u8>, usize), String> {
    if detection.mojibake {
        let (text, _) = sd_encoding::decode(bytes, &detection.encoding)?;
        if let Some(fixed) = sd_encoding::fix_mojibake(&text) {
            let encoded = sd_encoding::encode(&fixed, target, options)?;
            return Ok((encoded.bytes, encoded.loss_count));
        }
    }
    let conversion = sd_encoding::convert_bytes(bytes, Some(&detection.encoding), target, options)?;
    Ok((conversion.bytes, conversion.loss_count))
}

/// Convert subtitle bytes to UTF-8 when they are not already.
/// ASCII/UTF-8 passes through (a UTF-8 BOM is stripped); anything
/// else is detected and converted via `sd-encoding`, with mojibake
/// fixed. This is the explicit legacy helper, so it converts even
/// on a low-confidence detection (the old heuristic behaviour);
/// the guarded path for downloads is [`maybe_convert_downloaded`].
pub fn convert_to_utf8(bytes: &[u8]) -> Vec<u8> {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return rest.to_vec();
    }
    if std::str::from_utf8(bytes).is_ok() {
        // Still fix mojibake (valid UTF-8, wrong text).
        let detection = sd_encoding::detect(bytes);
        if detection.mojibake {
            if let Ok(text) = std::str::from_utf8(bytes) {
                if let Some(fixed) = sd_encoding::fix_mojibake(text) {
                    return fixed.into_bytes();
                }
            }
        }
        return bytes.to_vec();
    }
    let detection = sd_encoding::detect(bytes);
    let options = sd_encoding::ConvertOptions::default();
    match convert_detected(bytes, &detection, "utf-8", &options) {
        Ok((out, _)) => out,
        Err(_) => convert_to_utf8_fallback(bytes),
    }
}

/// Pre-`sd-encoding` heuristic, kept only if conversion errors out.
fn convert_to_utf8_fallback(bytes: &[u8]) -> Vec<u8> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units).into_bytes();
    }
    let arabicish = bytes
        .iter()
        .filter(|&&b| (0xC0..=0xFF).contains(&b))
        .count();
    let encoding = if arabicish > bytes.len() / 20 {
        encoding_rs::WINDOWS_1256
    } else {
        encoding_rs::WINDOWS_1252
    };
    let (text, _, _) = encoding.decode(bytes);
    text.into_owned().into_bytes()
}

/// Write via a temp file in the same directory, then rename (atomic on the
/// same filesystem; never leaves a half-written subtitle behind).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> SdResult<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp = dir.join(format!(
        ".{}.tmp-{}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    std::fs::write(&tmp, bytes)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            // Windows rename cannot overwrite in some cases; fall back.
            if path.exists() {
                std::fs::remove_file(path)?;
                std::fs::write(path, bytes)?;
                Ok(())
            } else {
                Err(e.into())
            }
        }
    }
}

/// Download one candidate and save it next to the video per policy.
/// Returns the saved path, or None when skipped by the overwrite policy.
pub fn download_candidate(
    registry: &ProviderRegistry,
    config: &AppConfig,
    video: &VideoFile,
    candidate: &SubtitleCandidate,
    progress: Progress,
) -> SdResult<Option<PathBuf>> {
    if config.overwrite_policy == OverwritePolicy::Skip && !video.existing_subtitles.is_empty() {
        progress(ProgressEvent::Skipped {
            video: video.file_name(),
            reason: "already has a subtitle (--skip)".into(),
        });
        return Ok(None);
    }
    if config.overwrite_policy == OverwritePolicy::Los
        && language_already_present(&video.existing_subtitles, &candidate.language)
    {
        progress(ProgressEvent::Skipped {
            video: video.file_name(),
            reason: format!("{} subtitle already exists (--los)", candidate.language),
        });
        return Ok(None);
    }
    let provider = registry
        .get(&candidate.provider_id)
        .ok_or_else(|| SdError::Message(format!("unknown provider '{}'", candidate.provider_id)))?;
    progress(ProgressEvent::Downloading {
        video: video.file_name(),
        language: candidate.language.clone(),
        provider: provider.name().to_string(),
    });
    let downloaded = provider.download(candidate)?;
    let (bytes, name) = extract_subtitle_for(
        &downloaded,
        &candidate.language,
        video.season,
        video.episode,
    )?;
    let bytes = maybe_convert_downloaded(bytes, config, &video.file_name(), progress);
    let dest = subtitle_destination(
        &video.path,
        candidate,
        name.as_deref().or(candidate.file_name.as_deref()),
        config.rename_policy,
    );
    if dest.exists() && config.overwrite_policy != OverwritePolicy::Sol {
        progress(ProgressEvent::Skipped {
            video: video.file_name(),
            reason: format!("{} exists", dest.display()),
        });
        return Ok(None);
    }
    write_atomic(&dest, &bytes)?;
    progress(ProgressEvent::Downloaded {
        video: video.file_name(),
        path: dest.clone(),
    });
    Ok(Some(dest))
}

/// How much to trust that a candidate actually syncs with the video,
/// for "find best matched sub" UI (badge next to the best pick).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchConfidence {
    /// Provider matched by file hash: frame-synced, essentially certain.
    ExactHash,
    /// At least two release-tag matches (group/resolution/source/...),
    /// or a high release score: very likely the same release.
    Strong,
    /// Best available, but sync is a guess (check timing after download).
    Weak,
}

impl MatchConfidence {
    pub fn label(&self) -> &'static str {
        match self {
            Self::ExactHash => "Exact hash match",
            Self::Strong => "Strong release match",
            Self::Weak => "Weak match",
        }
    }
}

/// Classify a (ranked) candidate. Thresholds are calibrated to
/// `sd_release::score_match`: a preferred language alone scores
/// 200/180/160..., title +60, year +40, episode +80, group +120,
/// source +90, resolution +80, codec +50, and each matched tag adds a
/// `+tag` token to `match_explanation`. So `score >= 250` means real
/// tag evidence on top of the language points, and two `+` tokens mean
/// at least two independent tag matches even if penalties (hearing
/// impaired, a differing minor tag) dragged the total down. Hash
/// matches (+1000 there) are reported separately via `hash_match`.
pub fn match_confidence(candidate: &SubtitleCandidate) -> MatchConfidence {
    if candidate.hash_match {
        return MatchConfidence::ExactHash;
    }
    let plus_matches = candidate.match_explanation.matches('+').count();
    if plus_matches >= 2 || candidate.score >= 250.0 {
        MatchConfidence::Strong
    } else {
        MatchConfidence::Weak
    }
}

/// Best candidate per wanted language, each with its match confidence.
/// Candidates are assumed ranked best-first (as `search_video` returns).
pub fn best_match<'a>(
    candidates: &'a [SubtitleCandidate],
    languages: &[String],
) -> Vec<(&'a SubtitleCandidate, MatchConfidence)> {
    best_per_language(candidates, languages)
        .into_iter()
        .map(|c| (c, match_confidence(c)))
        .collect()
}

/// Best candidate per wanted language.
pub fn best_per_language<'a>(
    candidates: &'a [SubtitleCandidate],
    languages: &[String],
) -> Vec<&'a SubtitleCandidate> {
    languages
        .iter()
        .filter_map(|lang| {
            candidates
                .iter()
                .find(|c| c.language.eq_ignore_ascii_case(lang))
        })
        .collect()
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BatchSummary {
    pub downloaded: Vec<PathBuf>,
    pub skipped: usize,
    pub failed: usize,
}

/// The original's one-click flow for a set of files/folders.
pub fn run_batch(
    registry: &ProviderRegistry,
    config: &AppConfig,
    inputs: &[PathBuf],
    dry_run: bool,
    progress: Progress,
) -> BatchSummary {
    progress(ProgressEvent::Scanning {
        inputs: inputs.len(),
    });
    let videos = sd_scan::scan_paths(inputs, config.recursive);
    progress(ProgressEvent::Scanned {
        videos: videos.len(),
    });
    let mut summary = BatchSummary::default();
    for video in &videos {
        let result = search_video(registry, config, video, progress);
        if result.candidates.is_empty() {
            summary.skipped += 1;
            progress(ProgressEvent::Skipped {
                video: video.file_name(),
                reason: "no subtitles found".into(),
            });
            continue;
        }
        for candidate in best_per_language(&result.candidates, &config.languages) {
            if dry_run {
                progress(ProgressEvent::Skipped {
                    video: video.file_name(),
                    reason: format!(
                        "dry-run: would download {} from {} ({})",
                        candidate.language, candidate.provider_id, candidate.release
                    ),
                });
                summary.skipped += 1;
                continue;
            }
            match download_candidate(registry, config, video, candidate, progress) {
                Ok(Some(path)) => summary.downloaded.push(path),
                Ok(None) => summary.skipped += 1,
                Err(e) => {
                    summary.failed += 1;
                    progress(ProgressEvent::Failed {
                        video: video.file_name(),
                        error: e.to_string(),
                    });
                }
            }
        }
    }
    progress(ProgressEvent::Done {
        downloaded: summary.downloaded.len(),
        skipped: summary.skipped,
        failed: summary.failed,
    });
    summary
}

/// Upload a paired local subtitle via a provider that supports it
/// (TheSubDB). Hashes are computed here.
pub fn upload_subtitle(
    registry: &ProviderRegistry,
    provider_id: &str,
    video_path: &Path,
    subtitle_path: &Path,
    language: &str,
) -> SdResult<String> {
    let provider = registry
        .get(provider_id)
        .ok_or_else(|| SdError::Message(format!("unknown provider '{provider_id}'")))?;
    let hashes = sd_hash::hash_file(video_path)?;
    provider.upload(&UploadRequest {
        video_path: video_path.to_path_buf(),
        subtitle_path: subtitle_path.to_path_buf(),
        language: language.to_string(),
        moviehash: Some(hashes.moviehash),
        thesubdb_hash: Some(hashes.thesubdb),
    })
}

// ------------------------------------------------------------- video info

/// Best-effort facts about a video file, for the editor/info panel.
/// Everything except path/size is optional: headers may be missing or
/// truncated, and ffprobe may not be installed. Never panics.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoInfo {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub moviehash: Option<String>,
    pub duration_secs: Option<f64>,
    pub fps: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Where duration/fps/resolution came from: `"mp4 header"`,
    /// `"avi header"`, `"ffprobe"`, a `"<fmt> header+ffprobe"` mix when
    /// ffprobe filled gaps, or `"unavailable"`.
    pub source: String,
}

pub fn video_info(path: &Path) -> VideoInfo {
    let size_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut info = VideoInfo {
        path: path.to_path_buf(),
        size_bytes,
        moviehash: sd_hash::moviehash(path).ok(),
        duration_secs: None,
        fps: None,
        width: None,
        height: None,
        source: "unavailable".to_string(),
    };
    let header_source =
        parse_mp4_header(path, &mut info).or_else(|| parse_avi_header(path, &mut info));
    let complete = info.duration_secs.is_some()
        && info.fps.is_some()
        && info.width.is_some()
        && info.height.is_some();
    if !complete {
        let before = (info.duration_secs, info.fps, info.width, info.height);
        if ffprobe_fill(path, &mut info) {
            let filled = before != (info.duration_secs, info.fps, info.width, info.height);
            if filled {
                info.source = match header_source {
                    Some(h) => format!("{h}+ffprobe"),
                    None => "ffprobe".to_string(),
                };
                return info;
            }
        }
    }
    if let Some(h) = header_source {
        info.source = h.to_string();
    }
    info
}

fn be_u32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_be_bytes(s.try_into().unwrap()))
}
fn be_u64(b: &[u8], at: usize) -> Option<u64> {
    b.get(at..at + 8)
        .map(|s| u64::from_be_bytes(s.try_into().unwrap()))
}
fn le_u32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}

/// Walk top-level MP4 boxes (seeking, so a moov at EOF is fine), read
/// the moov payload (capped), and parse mvhd/tkhd/mdhd/stts inside it.
/// Returns Some("mp4 header") when at least one field was filled.
fn parse_mp4_header(path: &Path, info: &mut VideoInfo) -> Option<&'static str> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    // Quick sniff: an ftyp/styp box near the start, or moov/mdat/free.
    let mut head = [0u8; 12];
    file.read_exact(&mut head).ok()?;
    let first_type = &head[4..8];
    if !matches!(
        first_type,
        b"ftyp" | b"styp" | b"moov" | b"mdat" | b"free" | b"skip"
    ) {
        return None;
    }
    let mut pos = 0u64;
    let moov = loop {
        if pos + 8 > file_len {
            return None;
        }
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut hdr = [0u8; 16];
        file.read_exact(&mut hdr[..8]).ok()?;
        let size32 = be_u32(&hdr, 0)? as u64;
        let box_type: [u8; 4] = hdr[4..8].try_into().unwrap();
        let (box_size, header_len) = match size32 {
            1 => {
                file.read_exact(&mut hdr[8..16]).ok()?;
                (be_u64(&hdr, 8)?, 16u64)
            }
            0 => (file_len - pos, 8),
            s => (s, 8),
        };
        if box_size < header_len || pos + box_size > file_len + header_len {
            return None;
        }
        if &box_type == b"moov" {
            let payload_len = box_size.saturating_sub(header_len);
            if payload_len > 32 * 1024 * 1024 {
                return None; // absurd moov; ffprobe can have it
            }
            let mut buf = vec![0u8; payload_len as usize];
            file.seek(SeekFrom::Start(pos + header_len)).ok()?;
            file.read_exact(&mut buf).ok()?;
            break buf;
        }
        if box_size == 0 {
            return None;
        }
        pos += box_size;
    };
    let filled_before = (info.duration_secs, info.fps, info.width, info.height);
    parse_mp4_boxes(&moov, info, &mut Mp4Track::default(), false);
    if filled_before != (info.duration_secs, info.fps, info.width, info.height) {
        Some("mp4 header")
    } else {
        None
    }
}

#[derive(Default)]
struct Mp4Track {
    width: u32,
    height: u32,
    mdhd_timescale: u32,
    stts_delta: u32,
    is_video: bool,
}

/// Recursive box walk over an in-memory moov payload. `in_trak` tracks
/// are accumulated and only applied at the end of each trak, so an
/// audio track's timescale/stts never masquerades as video fps.
fn parse_mp4_boxes(buf: &[u8], info: &mut VideoInfo, track: &mut Mp4Track, in_trak: bool) {
    let mut pos = 0usize;
    while pos + 8 <= buf.len() {
        let Some(size32) = be_u32(buf, pos) else {
            break;
        };
        let box_type = &buf[pos + 4..pos + 8];
        let (box_size, header_len) = match size32 {
            1 => match be_u64(buf, pos + 8) {
                Some(s) => (s as usize, 16usize),
                None => break,
            },
            0 => (buf.len() - pos, 8),
            s => (s as usize, 8),
        };
        if box_size < header_len || pos + box_size > buf.len() {
            break; // truncated/corrupt: keep whatever we already have
        }
        let payload = &buf[pos + header_len..pos + box_size];
        match box_type {
            b"mvhd" => {
                let (timescale, duration) = if payload.first() == Some(&1) {
                    (
                        be_u32(payload, 20).unwrap_or(0),
                        be_u64(payload, 24).unwrap_or(0),
                    )
                } else {
                    (
                        be_u32(payload, 12).unwrap_or(0),
                        be_u32(payload, 16).unwrap_or(0) as u64,
                    )
                };
                if timescale > 0 && duration > 0 {
                    info.duration_secs = Some(duration as f64 / timescale as f64);
                }
            }
            b"trak" => {
                let mut t = Mp4Track::default();
                parse_mp4_boxes(payload, info, &mut t, true);
                if t.width > 0 && t.height > 0 {
                    let area = t.width as u64 * t.height as u64;
                    let cur = info.width.unwrap_or(0) as u64 * info.height.unwrap_or(0) as u64;
                    if area > cur {
                        info.width = Some(t.width);
                        info.height = Some(t.height);
                    }
                }
                if (t.is_video || t.width > 0) && t.mdhd_timescale > 0 && t.stts_delta > 0 {
                    info.fps = Some(t.mdhd_timescale as f64 / t.stts_delta as f64);
                }
            }
            b"mdia" | b"minf" | b"stbl" => parse_mp4_boxes(payload, info, track, in_trak),
            b"tkhd" if in_trak && payload.len() >= 8 => {
                // Width/height are the last two 16.16 fixed-point fields.
                track.width = be_u32(payload, payload.len() - 8).unwrap_or(0) >> 16;
                track.height = be_u32(payload, payload.len() - 4).unwrap_or(0) >> 16;
            }
            b"mdhd" if in_trak => {
                track.mdhd_timescale = if payload.first() == Some(&1) {
                    be_u32(payload, 20).unwrap_or(0)
                } else {
                    be_u32(payload, 12).unwrap_or(0)
                };
            }
            b"hdlr" if in_trak => {
                // version/flags(4) + pre_defined(4) + handler_type(4).
                if payload.get(8..12) == Some(b"vide".as_slice()) {
                    track.is_video = true;
                }
            }
            b"stts" if in_trak => {
                // version/flags(4) + entry_count(4) + [count, delta]...
                if be_u32(payload, 4).unwrap_or(0) > 0 {
                    track.stts_delta = be_u32(payload, 12).unwrap_or(0);
                }
            }
            _ => {}
        }
        pos += box_size;
    }
}

/// Parse an AVI RIFF header (avih + first vids strh) from the head of
/// the file. Returns Some("avi header") when a field was filled.
fn parse_avi_header(path: &Path, info: &mut VideoInfo) -> Option<&'static str> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 8 * 1024 * 1024];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    if buf.len() < 12 || &buf[0..4] != b"RIFF" || &buf[8..12] != b"AVI " {
        return None;
    }
    let mut avih: Option<(u32, u32, u32, u32)> = None; // microsec/frame, frames, w, h
    let mut strh: Option<(u32, u32, u32)> = None; // scale, rate, length
    parse_riff_chunks(&buf[12..], &mut avih, &mut strh, 0);
    let mut filled = false;
    if let Some((microsec, frames, w, h)) = avih {
        if w > 0 && h > 0 {
            info.width = Some(w);
            info.height = Some(h);
            filled = true;
        }
        if microsec > 0 {
            let fps = 1_000_000.0 / microsec as f64;
            info.fps = Some(fps);
            filled = true;
            if frames > 0 {
                info.duration_secs = Some(frames as f64 / fps);
            }
        }
    }
    if let Some((scale, rate, length)) = strh {
        if scale > 0 && rate > 0 {
            // strh scale/rate is authoritative over avih's average.
            info.fps = Some(rate as f64 / scale as f64);
            filled = true;
            if length > 0 {
                info.duration_secs = Some(length as f64 * scale as f64 / rate as f64);
            }
        }
    }
    if filled {
        Some("avi header")
    } else {
        None
    }
}

fn parse_riff_chunks(
    buf: &[u8],
    avih: &mut Option<(u32, u32, u32, u32)>,
    strh: &mut Option<(u32, u32, u32)>,
    depth: usize,
) {
    if depth > 8 {
        return;
    }
    let mut pos = 0usize;
    while pos + 8 <= buf.len() {
        let chunk_type = &buf[pos..pos + 4];
        let Some(size) = le_u32(buf, pos + 4).map(|s| s as usize) else {
            break;
        };
        let start = pos + 8;
        let end = start.saturating_add(size).min(buf.len());
        let payload = &buf[start..end];
        match chunk_type {
            b"LIST" if payload.len() >= 4 => {
                parse_riff_chunks(&payload[4..], avih, strh, depth + 1);
            }
            b"avih" if payload.len() >= 40 => {
                *avih = Some((
                    le_u32(payload, 0).unwrap_or(0),
                    le_u32(payload, 16).unwrap_or(0),
                    le_u32(payload, 32).unwrap_or(0),
                    le_u32(payload, 36).unwrap_or(0),
                ));
            }
            b"strh" if payload.len() >= 36 && &payload[0..4] == b"vids" && strh.is_none() => {
                *strh = Some((
                    le_u32(payload, 20).unwrap_or(0),
                    le_u32(payload, 24).unwrap_or(0),
                    le_u32(payload, 32).unwrap_or(0),
                ));
            }
            _ => {}
        }
        // Chunks are word-aligned.
        pos = start + size + (size % 2);
        if size == 0 && chunk_type != b"LIST" {
            break;
        }
    }
}

/// Fill still-missing fields from ffprobe when it is on PATH.
/// Returns false when ffprobe is absent/fails (not an error).
fn ffprobe_fill(path: &Path, info: &mut VideoInfo) -> bool {
    use std::process::{Command, Stdio};
    let child = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration:stream=width,height,r_frame_rate",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return false };
    // Bounded wait: a wedged ffprobe must not hang the caller.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if std::time::Instant::now() > deadline {
                    let _ = child.kill();
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(_) => return false,
        }
    }
    let Ok(out) = child.wait_with_output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "duration" if info.duration_secs.is_none() => {
                if let Ok(d) = value.trim().parse::<f64>() {
                    if d > 0.0 {
                        info.duration_secs = Some(d);
                    }
                }
            }
            "width" if info.width.is_none() => {
                if let Ok(w) = value.trim().parse::<u32>() {
                    if w > 0 {
                        info.width = Some(w);
                    }
                }
            }
            "height" if info.height.is_none() => {
                if let Ok(h) = value.trim().parse::<u32>() {
                    if h > 0 {
                        info.height = Some(h);
                    }
                }
            }
            "r_frame_rate" if info.fps.is_none() => {
                if let Some((num, den)) = value.trim().split_once('/') {
                    if let (Ok(num), Ok(den)) = (num.parse::<f64>(), den.parse::<f64>()) {
                        if num > 0.0 && den > 0.0 {
                            info.fps = Some(num / den);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    true
}

// ------------------------------------------------------------ update check

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    /// Latest release version, leading `v` stripped (e.g. `"0.3.0"`).
    pub latest: String,
    pub url: String,
    pub update_available: bool,
}

/// True when dotted-numeric `latest` is newer than `current`
/// (leading `v` and `-suffix` parts ignored; missing parts are 0).
pub fn version_newer(latest: &str, current: &str) -> bool {
    fn parts(v: &str) -> Vec<u64> {
        v.trim()
            .trim_start_matches(['v', 'V'])
            .split('.')
            .map(|p| {
                let digits: String = p.chars().take_while(|c| c.is_ascii_digit()).collect();
                digits.parse().unwrap_or(0)
            })
            .collect()
    }
    let (a, b) = (parts(latest), parts(current));
    if a.iter().all(|&n| n == 0) {
        return false;
    }
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x > y;
        }
    }
    false
}

/// Manual update check against GitHub releases. Never called
/// automatically by the engine; the UI wires it to a button. Goes
/// through the configured proxy like every other request.
pub fn check_for_update(current: &str, proxy: &ProxyConfig) -> Result<UpdateInfo, String> {
    #[derive(serde::Deserialize)]
    struct Release {
        tag_name: String,
        #[serde(default)]
        html_url: String,
    }
    let client = sd_net::build_client(
        proxy,
        &sd_core::user_agent(),
        std::time::Duration::from_secs(15),
    )?;
    let resp = client
        .get("https://api.github.com/repos/nbahraini/subdownloader-rs/releases/latest")
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .map_err(|e| sd_net::friendly_error(proxy, &e))?;
    if resp.status().as_u16() == 404 {
        return Err("no releases published yet".to_string());
    }
    if !resp.status().is_success() {
        return Err(format!("GitHub returned HTTP {}", resp.status().as_u16()));
    }
    let release: Release = resp.json().map_err(|e| e.to_string())?;
    let latest = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    Ok(UpdateInfo {
        update_available: version_newer(&latest, current),
        url: if release.html_url.is_empty() {
            "https://github.com/nbahraini/subdownloader-rs/releases".to_string()
        } else {
            release.html_url
        },
        latest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn extract_plain_gz_and_zip() {
        let plain = DownloadedSubtitle {
            bytes: b"1\n00:00:01,000 --> 00:00:02,000\nHi\n".to_vec(),
            file_name: Some("x.en.srt".into()),
        };
        let (bytes, _) = extract_subtitle(&plain, "en").unwrap();
        assert!(bytes.starts_with(b"1\n"));

        let mut gz = Vec::new();
        {
            let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::default());
            enc.write_all(b"gzipped subtitle").unwrap();
            enc.finish().unwrap();
        }
        let (bytes, name) = extract_subtitle(
            &DownloadedSubtitle {
                bytes: gz,
                file_name: Some("x.srt.gz".into()),
            },
            "en",
        )
        .unwrap();
        assert_eq!(bytes, b"gzipped subtitle");
        assert_eq!(name.as_deref(), Some("x.srt"));

        let mut zip_bytes = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("readme.txt", opts).unwrap();
            zw.write_all(b"nope").unwrap();
            zw.start_file("Movie.en.srt", opts).unwrap();
            zw.write_all(b"english").unwrap();
            zw.start_file("Movie.fa.srt", opts).unwrap();
            zw.write_all(b"persian").unwrap();
            zw.finish().unwrap();
        }
        let (bytes, name) = extract_subtitle(
            &DownloadedSubtitle {
                bytes: zip_bytes,
                file_name: Some("subs.zip".into()),
            },
            "fa",
        )
        .unwrap();
        assert_eq!(bytes, b"persian");
        assert_eq!(name.as_deref(), Some("Movie.fa.srt"));
    }

    #[test]
    fn extract_season_pack_picks_wanted_episode() {
        let mut zip_bytes = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
            let opts = zip::write::SimpleFileOptions::default();
            for (name, body) in [
                ("Hannibal.S01E01.fa.srt", "episode one"),
                ("Hannibal.S01E05.fa.srt", "episode five"),
                ("Hannibal.S01E13.fa.srt", "episode thirteen"),
            ] {
                zw.start_file(name, opts).unwrap();
                zw.write_all(body.as_bytes()).unwrap();
            }
            zw.finish().unwrap();
        }
        let downloaded = DownloadedSubtitle {
            bytes: zip_bytes,
            file_name: Some("season-pack.zip".into()),
        };
        let (bytes, name) = extract_subtitle_for(&downloaded, "fa", Some(1), Some(5)).unwrap();
        assert_eq!(bytes, b"episode five");
        assert_eq!(name.as_deref(), Some("Hannibal.S01E05.fa.srt"));
    }

    #[test]
    fn default_registry_includes_subdl_and_subf2m() {
        let config = AppConfig::default();
        let registry = default_registry(&config).unwrap();
        let ids = registry.ids();
        assert!(ids.contains(&"subdl"), "{ids:?}");
        assert!(ids.contains(&"subf2m"), "{ids:?}");
        // Both are in the default search list.
        assert!(config.provider_enabled("subdl"));
        assert!(config.provider_enabled("subf2m"));
        assert!(registry.get("subdl").unwrap().capabilities().needs_api_key);
        assert!(!registry.get("subf2m").unwrap().capabilities().needs_api_key);
    }

    #[test]
    fn utf8_conversion() {
        assert_eq!(convert_to_utf8("سلام".as_bytes()), "سلام".as_bytes());
        assert_eq!(convert_to_utf8(&[0xEF, 0xBB, 0xBF, b'a']), b"a");
        // Windows-1252 smart quote 0x93 -> U+201C in UTF-8.
        let converted = convert_to_utf8(&[0x93, b'h', b'i', 0x94]);
        assert_eq!(String::from_utf8(converted).unwrap(), "\u{201c}hi\u{201d}");
    }

    #[test]
    fn maybe_convert_downloaded_respects_config() {
        use std::sync::Mutex;
        let persian = "سلام دنيا ا\u{064a}ن \u{064a}\u{0643} زيرنويس فارسي است و خيلي هم خوب است";
        let (legacy, _, had_errors) = encoding_rs::WINDOWS_1256.encode(persian);
        assert!(!had_errors);
        let legacy = legacy.into_owned();

        let run = |bytes: Vec<u8>, config: &AppConfig| {
            let events = Mutex::new(Vec::new());
            let progress = |e: ProgressEvent| events.lock().unwrap().push(e.describe());
            let out = maybe_convert_downloaded(bytes, config, "Movie.mkv", &progress);
            (out, events.into_inner().unwrap())
        };

        // Default config: windows-1256 -> utf-8, with a progress line.
        let config = AppConfig::default();
        let (out, events) = run(legacy.clone(), &config);
        assert_eq!(String::from_utf8(out).unwrap(), persian);
        assert!(
            events
                .iter()
                .any(|e| e.contains("encoding windows-1256") && e.contains("-> utf-8")),
            "{events:?}"
        );

        // Already UTF-8: untouched, no event.
        let (out, events) = run(persian.as_bytes().to_vec(), &config);
        assert_eq!(out, persian.as_bytes());
        assert!(events.is_empty(), "{events:?}");

        // Auto-convert off (both flags): untouched.
        let mut off = AppConfig::default();
        off.encoding_auto_convert_downloads = false;
        off.convert_to_utf8 = false;
        let (out, events) = run(legacy.clone(), &off);
        assert_eq!(out, legacy);
        assert!(events.is_empty(), "{events:?}");

        // Legacy flag alone still enables conversion.
        let mut legacy_only = AppConfig::default();
        legacy_only.encoding_auto_convert_downloads = false;
        legacy_only.convert_to_utf8 = true;
        let (out, _) = run(legacy.clone(), &legacy_only);
        assert_eq!(String::from_utf8(out).unwrap(), persian);

        // Low confidence (threshold above any real detection):
        // original bytes kept, warning event, never garbled.
        let mut strict = AppConfig::default();
        strict.encoding_low_confidence_threshold = 100;
        let (out, events) = run(legacy.clone(), &strict);
        assert_eq!(out, legacy);
        assert!(
            events.iter().any(|e| e.contains("keeping original")),
            "{events:?}"
        );

        // Non-UTF-8 target + BOM setting are honoured.
        let mut to_1256 = AppConfig::default();
        to_1256.encoding_target = "windows-1256".into();
        let (out, events) = run(persian.as_bytes().to_vec(), &to_1256);
        assert_eq!(out, legacy);
        assert!(
            events.iter().any(|e| e.contains("-> windows-1256")),
            "{events:?}"
        );
        let mut bom = AppConfig::default();
        bom.encoding_bom = true;
        let (out, _) = run(legacy.clone(), &bom);
        assert!(out.starts_with(&[0xEF, 0xBB, 0xBF]));
        assert_eq!(String::from_utf8(out[3..].to_vec()).unwrap(), persian);
    }

    #[test]
    fn best_per_language_and_atomic_write() {
        let mut en = SubtitleCandidate::new("1", "p", "en");
        en.score = 10.0;
        let mut fa = SubtitleCandidate::new("2", "p", "fa");
        fa.score = 9.0;
        let cands = [en, fa];
        let best = best_per_language(&cands, &["fa".into(), "de".into()]);
        assert_eq!(best.len(), 1);
        assert_eq!(best[0].language, "fa");

        let dir = std::env::temp_dir().join(format!("sd-engine-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Movie.en.srt");
        write_atomic(&path, b"hello").unwrap();
        write_atomic(&path, b"world").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"world");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn match_confidence_classification() {
        // Hash match wins regardless of score/explanation.
        let mut hashed = SubtitleCandidate::new("1", "p", "en");
        hashed.hash_match = true;
        assert_eq!(match_confidence(&hashed), MatchConfidence::ExactHash);
        assert_eq!(MatchConfidence::ExactHash.label(), "Exact hash match");

        // Two '+' tag matches -> Strong even below the score threshold
        // (e.g. penalties dragged the total down).
        let mut strong_tags = SubtitleCandidate::new("2", "p", "en");
        strong_tags.score = 210.0;
        strong_tags.match_explanation = "+group GalaxyRG +1080p -codec differs".into();
        assert_eq!(match_confidence(&strong_tags), MatchConfidence::Strong);
        assert_eq!(MatchConfidence::Strong.label(), "Strong release match");

        // High score alone -> Strong (language 200 + title/year/episode).
        let mut strong_score = SubtitleCandidate::new("3", "p", "fa");
        strong_score.score = 250.0;
        strong_score.match_explanation = "+title".into();
        assert_eq!(match_confidence(&strong_score), MatchConfidence::Strong);

        // Language points only / one tag / no match -> Weak.
        let mut weak = SubtitleCandidate::new("4", "p", "en");
        weak.score = 200.0;
        weak.match_explanation = "no tag match".into();
        assert_eq!(match_confidence(&weak), MatchConfidence::Weak);
        assert_eq!(MatchConfidence::Weak.label(), "Weak match");
        weak.score = 249.9;
        weak.match_explanation = "+1080p".into();
        assert_eq!(match_confidence(&weak), MatchConfidence::Weak);
    }

    #[test]
    fn best_match_pairs_best_per_language_with_confidence() {
        let mut en = SubtitleCandidate::new("1", "p", "en");
        en.hash_match = true;
        en.score = 1200.0;
        let mut en2 = SubtitleCandidate::new("2", "p", "en");
        en2.score = 100.0;
        let mut fa = SubtitleCandidate::new("3", "p", "fa");
        fa.score = 180.0;
        fa.match_explanation = "no tag match".into();
        let cands = [en, en2, fa];
        let best = best_match(&cands, &["en".into(), "fa".into(), "de".into()]);
        assert_eq!(best.len(), 2);
        assert_eq!(best[0].0.id, "1");
        assert_eq!(best[0].1, MatchConfidence::ExactHash);
        assert_eq!(best[1].0.id, "3");
        assert_eq!(best[1].1, MatchConfidence::Weak);
    }

    fn mp4_box(box_type: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(box_type);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn video_info_parses_synthetic_mp4_and_avi() {
        let dir = std::env::temp_dir().join(format!("sd-engine-video-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // MP4: mvhd timescale 1000 / duration 90500 (=90.5s), tkhd
        // 1920x1080, mdhd timescale 24000 + stts delta 1000 (=24fps).
        let mut mvhd = vec![0u8; 100];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&90_500u32.to_be_bytes());
        let mut tkhd = vec![0u8; 92];
        tkhd[84..88].copy_from_slice(&(1920u32 << 16).to_be_bytes());
        tkhd[88..92].copy_from_slice(&(1080u32 << 16).to_be_bytes());
        let mut mdhd = vec![0u8; 24];
        mdhd[12..16].copy_from_slice(&24_000u32.to_be_bytes());
        let mut hdlr = vec![0u8; 24];
        hdlr[8..12].copy_from_slice(b"vide");
        let mut stts = vec![0u8; 16];
        stts[4..8].copy_from_slice(&1u32.to_be_bytes());
        stts[8..12].copy_from_slice(&2172u32.to_be_bytes());
        stts[12..16].copy_from_slice(&1000u32.to_be_bytes());
        let stbl = mp4_box(b"stbl", &mp4_box(b"stts", &stts));
        let minf = mp4_box(b"minf", &stbl);
        let mut mdia_payload = mp4_box(b"mdhd", &mdhd);
        mdia_payload.extend(mp4_box(b"hdlr", &hdlr));
        mdia_payload.extend(minf);
        let mut trak_payload = mp4_box(b"tkhd", &tkhd);
        trak_payload.extend(mp4_box(b"mdia", &mdia_payload));
        let mut moov_payload = mp4_box(b"mvhd", &mvhd);
        moov_payload.extend(mp4_box(b"trak", &trak_payload));
        let mut mp4 = mp4_box(b"ftyp", b"isom\0\0\0\0isomiso2");
        mp4.extend(mp4_box(b"moov", &moov_payload));
        mp4.resize(200_000, 0); // big enough to moviehash
        let mp4_path = dir.join("movie.mp4");
        std::fs::write(&mp4_path, &mp4).unwrap();
        let info = video_info(&mp4_path);
        assert_eq!(info.size_bytes, 200_000);
        assert!(info.moviehash.is_some());
        assert_eq!(info.duration_secs, Some(90.5));
        assert_eq!(info.fps, Some(24.0));
        assert_eq!(info.width, Some(1920));
        assert_eq!(info.height, Some(1080));
        assert_eq!(info.source, "mp4 header");

        // AVI: avih 40000us/frame, 2500 frames, 1280x720;
        // strh vids scale 1 / rate 25 / length 2500 (=100s, 25fps).
        fn riff_chunk(chunk_type: &[u8; 4], payload: &[u8]) -> Vec<u8> {
            let mut out = chunk_type.to_vec();
            out.extend((payload.len() as u32).to_le_bytes());
            out.extend_from_slice(payload);
            if payload.len() % 2 == 1 {
                out.push(0);
            }
            out
        }
        let mut avih = vec![0u8; 56];
        avih[0..4].copy_from_slice(&40_000u32.to_le_bytes());
        avih[16..20].copy_from_slice(&2500u32.to_le_bytes());
        avih[32..36].copy_from_slice(&1280u32.to_le_bytes());
        avih[36..40].copy_from_slice(&720u32.to_le_bytes());
        let mut strh = vec![0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[20..24].copy_from_slice(&1u32.to_le_bytes());
        strh[24..28].copy_from_slice(&25u32.to_le_bytes());
        strh[32..36].copy_from_slice(&2500u32.to_le_bytes());
        let mut strl_payload = b"strl".to_vec();
        strl_payload.extend(riff_chunk(b"strh", &strh));
        let mut hdrl_payload = b"hdrl".to_vec();
        hdrl_payload.extend(riff_chunk(b"avih", &avih));
        hdrl_payload.extend(riff_chunk(b"LIST", &strl_payload));
        let mut avi = b"RIFF".to_vec();
        avi.extend(0u32.to_le_bytes());
        avi.extend(b"AVI ");
        avi.extend(riff_chunk(b"LIST", &hdrl_payload));
        avi.resize(200_000, 0);
        let avi_path = dir.join("movie.avi");
        std::fs::write(&avi_path, &avi).unwrap();
        let info = video_info(&avi_path);
        assert_eq!(info.duration_secs, Some(100.0));
        assert_eq!(info.fps, Some(25.0));
        assert_eq!(info.width, Some(1280));
        assert_eq!(info.height, Some(720));
        assert_eq!(info.source, "avi header");

        // Garbage and truncated files: no panic, nothing invented.
        let garbage_path = dir.join("garbage.mkv");
        std::fs::write(&garbage_path, b"not a video at all").unwrap();
        let info = video_info(&garbage_path);
        assert_eq!(info.moviehash, None);
        assert_eq!(info.duration_secs, None);
        assert_eq!(info.fps, None);
        assert_eq!(info.width, None);
        assert_eq!(info.height, None);
        assert_eq!(info.source, "unavailable");

        let truncated_path = dir.join("truncated.mp4");
        let mut truncated = mp4_box(b"ftyp", b"isom\0\0\0\0isom");
        truncated.extend(999_999u32.to_be_bytes());
        truncated.extend(b"moov");
        truncated.extend([0u8; 10]);
        std::fs::write(&truncated_path, &truncated).unwrap();
        let info = video_info(&truncated_path);
        assert_eq!(info.duration_secs, None);
        assert_eq!(info.source, "unavailable");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn version_newer_compares_numerically() {
        assert!(version_newer("0.3.0", "0.2.0"));
        assert!(version_newer("v0.3.0", "0.2.9"));
        assert!(version_newer("1.0", "0.9.9"));
        assert!(version_newer("0.2.1", "0.2"));
        assert!(version_newer("0.10.0", "0.9.0")); // numeric, not lexical
        assert!(!version_newer("0.2.0", "0.2.0"));
        assert!(!version_newer("v0.2.0", "0.2.0"));
        assert!(!version_newer("0.1.9", "0.2.0"));
        assert!(!version_newer("", "0.2.0"));
        assert!(!version_newer("garbage", "0.2.0"));
    }

    #[test]
    fn registry_has_providers_and_enabled_sites() {
        // Built-in sites ship disabled, so only API providers register.
        let registry = default_registry(&AppConfig::default()).unwrap();
        assert_eq!(
            registry.ids(),
            vec!["opensubtitles", "thesubdb", "gestdown", "subdl", "subf2m"]
        );
        let mut config = AppConfig::default();
        config.sites[0].enabled = true;
        let registry = default_registry(&config).unwrap();
        assert_eq!(registry.ids().len(), 6);
        assert!(registry.ids()[5].starts_with("site:"));
        // --site filter restricts scraper sites.
        config.site_filter = vec!["no such site".into()];
        let registry = default_registry(&config).unwrap();
        assert_eq!(registry.ids().len(), 5);
    }

    #[test]
    fn registry_fails_closed_on_invalid_proxy() {
        // Manual proxy with no host: building the registry must error,
        // never fall back to direct clients.
        let mut config = AppConfig::default();
        config.proxy = ProxyConfig::manual(sd_core::ProxyKind::Socks5, "", 1080);
        let err = match default_registry(&config) {
            Ok(_) => panic!("invalid proxy must not build a registry"),
            Err(e) => e,
        };
        assert!(err.to_string().contains("invalid proxy settings"), "{err}");
        // A valid manual proxy builds fine (no connection is made here).
        config.proxy = ProxyConfig::manual(sd_core::ProxyKind::Socks5h, "127.0.0.1", 9050);
        assert!(default_registry(&config).is_ok());
    }
}
