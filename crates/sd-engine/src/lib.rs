//! Batch orchestration: scan -> hash -> search every enabled provider ->
//! merge/dedupe/score -> download best-per-language (or a chosen one) ->
//! extract archives -> optional UTF-8 conversion -> atomic write with the
//! configured rename/overwrite policy.
//!
//! Progress is reported through a callback so the GUI can run everything
//! on background threads and never freeze.

use sd_core::{
    language_already_present, subtitle_destination, AppConfig, OverwritePolicy, SdError, SdResult,
    SubtitleCandidate, VideoFile,
};
use sd_providers::{DownloadedSubtitle, ProviderRegistry, SearchQuery, UploadRequest};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Build the registry with every bundled provider. **This is the one line
/// to extend when adding a provider crate.**
pub fn default_registry(config: &AppConfig) -> ProviderRegistry {
    default_registry_with_login(config, None).0
}

/// Like [`default_registry`], but logs in to OpenSubtitles first when
/// credentials are given (higher download quota). The password is used
/// once and never stored. Returns the registry plus an optional login
/// error message (login failure is non-fatal: API-key quota still works).
pub fn default_registry_with_login(
    config: &AppConfig,
    login: Option<(&str, &str)>,
) -> (ProviderRegistry, Option<String>) {
    let mut registry = ProviderRegistry::new();
    let opensubtitles =
        sd_provider_opensubtitles::OpenSubtitlesProvider::new(config.opensubtitles_api_key.clone());
    let mut login_error = None;
    if let Some((user, pass)) = login {
        if let Err(e) = opensubtitles.login(user, pass) {
            login_error = Some(e.to_string());
        }
    }
    registry.register(Box::new(opensubtitles));
    registry.register(Box::new(sd_provider_thesubdb::TheSubDbProvider::new()));
    registry.register(Box::new(sd_provider_gestdown::GestdownProvider::new()));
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
        registry.register(Box::new(sd_scraper::SiteProvider::new(site.clone())));
    }
    (registry, login_error)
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
    let bytes = &downloaded.bytes;
    if bytes.starts_with(b"PK\x03\x04") {
        return extract_zip(bytes, prefer_language);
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

fn extract_zip(bytes: &[u8], prefer_language: &str) -> SdResult<(Vec<u8>, Option<String>)> {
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

/// Convert subtitle bytes to UTF-8 when they are not already: BOM sniffing
/// plus encoding_rs detection for common legacy encodings (Windows-1256 for
/// Persian/Arabic, Windows-1252, etc.). Already-UTF-8 passes through.
pub fn convert_to_utf8(bytes: &[u8]) -> Vec<u8> {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return rest.to_vec();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units).into_bytes();
    }
    if std::str::from_utf8(bytes).is_ok() {
        return bytes.to_vec();
    }
    // Legacy single-byte encodings: try Windows-1256 first when the bytes
    // look Arabic-script heavy, else Windows-1252. Heuristic, documented.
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
    let (mut bytes, name) = extract_subtitle(&downloaded, &candidate.language)?;
    if config.convert_to_utf8 {
        bytes = convert_to_utf8(&bytes);
    }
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
    fn utf8_conversion() {
        assert_eq!(convert_to_utf8("سلام".as_bytes()), "سلام".as_bytes());
        assert_eq!(convert_to_utf8(&[0xEF, 0xBB, 0xBF, b'a']), b"a");
        // Windows-1252 smart quote 0x93 -> U+201C in UTF-8.
        let converted = convert_to_utf8(&[0x93, b'h', b'i', 0x94]);
        assert_eq!(String::from_utf8(converted).unwrap(), "\u{201c}hi\u{201d}");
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
    fn registry_has_providers_and_enabled_sites() {
        // Built-in sites ship disabled, so only API providers register.
        let registry = default_registry(&AppConfig::default());
        assert_eq!(
            registry.ids(),
            vec!["opensubtitles", "thesubdb", "gestdown"]
        );
        let mut config = AppConfig::default();
        config.sites[0].enabled = true;
        let registry = default_registry(&config);
        assert_eq!(registry.ids().len(), 4);
        assert!(registry.ids()[3].starts_with("site:"));
        // --site filter restricts scraper sites.
        config.site_filter = vec!["no such site".into()];
        let registry = default_registry(&config);
        assert_eq!(registry.ids().len(), 3);
    }
}
