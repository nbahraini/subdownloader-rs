//! Finding videos on disk and guessing what they are.
//!
//! Recursive discovery of common video extensions, pairing with subtitle
//! files already present, filename parsing (title / year / SxxExx / 1x02)
//! and IMDb-id extraction from neighbouring `.nfo` files.

use sd_core::VideoFile;
use std::path::{Path, PathBuf};

pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "avi", "mov", "mpg", "mpeg", "wmv", "flv", "webm", "m4v", "ts", "m2ts", "divx",
    "ogv", "rmvb", "asf", "vob",
];

pub const SUBTITLE_EXTENSIONS: &[&str] = &["srt", "sub", "ass", "ssa", "vtt", "sbv"];

fn extension_lower(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn is_video(path: &Path) -> bool {
    VIDEO_EXTENSIONS.contains(&extension_lower(path).as_str())
}

pub fn is_subtitle(path: &Path) -> bool {
    SUBTITLE_EXTENSIONS.contains(&extension_lower(path).as_str())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedName {
    pub title: String,
    pub year: Option<u32>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
}

const NOISE_TOKENS: &[&str] = &[
    "1080p",
    "720p",
    "480p",
    "2160p",
    "4k",
    "bluray",
    "blu-ray",
    "bdrip",
    "brrip",
    "web-dl",
    "webdl",
    "webrip",
    "hdtv",
    "dvdrip",
    "x264",
    "x265",
    "h264",
    "h265",
    "hevc",
    "avc",
    "aac",
    "ac3",
    "dts",
    "mp3",
    "proper",
    "repack",
    "extended",
    "unrated",
    "remastered",
    "internal",
    "limited",
    "hdr",
    "dv",
    "amzn",
    "nf",
    "dsnp",
    "hmax",
    "atvp",
    "web",
    "hdrip",
    "cam",
    "ts",
];

/// Parse `The.Show.S01E02.1080p.WEB-DL-GRP` / `Movie.2024.720p` / `Show 1x02`.
pub fn parse_filename(file_name: &str) -> ParsedName {
    let stem = Path::new(file_name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| file_name.to_string());
    let cleaned = stem.replace(['.', '_'], " ");
    let tokens: Vec<&str> = cleaned.split_whitespace().collect();

    let mut season = None;
    let mut episode = None;
    let mut year = None;
    let mut title_tokens: Vec<&str> = Vec::new();
    let mut stop_title = false;

    for token in &tokens {
        let lower = token.to_ascii_lowercase();
        if season.is_none() {
            if let Some((s, e)) = parse_season_episode(&lower) {
                season = Some(s);
                episode = Some(e);
                stop_title = true;
                continue;
            }
        }
        if year.is_none() {
            if let Ok(y) = lower.parse::<u32>() {
                if (1900..=2099).contains(&y) && lower.len() == 4 {
                    // A 4-digit number right at the start is part of the
                    // title (e.g. "1917"), unless more title follows later;
                    // keep the simple rule: first token stays in the title.
                    if !title_tokens.is_empty() {
                        year = Some(y);
                        stop_title = true;
                        continue;
                    }
                }
            }
        }
        if NOISE_TOKENS.contains(&lower.as_str()) {
            stop_title = true;
            continue;
        }
        if !stop_title {
            title_tokens.push(token);
        }
    }

    // Strip a trailing release-group dash token from the title if present.
    let mut title = title_tokens.join(" ");
    if let Some(pos) = title.rfind(" -") {
        title.truncate(pos);
    }
    if title.is_empty() {
        title = stem.replace(['.', '_'], " ").trim().to_string();
    }
    ParsedName {
        title: title.trim().to_string(),
        year,
        season,
        episode,
    }
}

/// `s01e02`, `s1e2`, `1x02` -> (season, episode).
fn parse_season_episode(token: &str) -> Option<(u32, u32)> {
    let bytes = token.as_bytes();
    if bytes.first() == Some(&b's') {
        if let Some(epos) = token.find('e') {
            let (s, e) = (&token[1..epos], &token[epos + 1..]);
            if !s.is_empty()
                && s.chars().all(|c| c.is_ascii_digit())
                && !e.is_empty()
                && e.chars().all(|c| c.is_ascii_digit())
            {
                return Some((s.parse().ok()?, e.parse().ok()?));
            }
        }
    }
    if let Some(xpos) = token.find('x') {
        let (s, e) = (&token[..xpos], &token[xpos + 1..]);
        if s.len() <= 2
            && !s.is_empty()
            && s.chars().all(|c| c.is_ascii_digit())
            && e.len() == 2
            && e.chars().all(|c| c.is_ascii_digit())
        {
            return Some((s.parse().ok()?, e.parse().ok()?));
        }
    }
    None
}

/// Extract an IMDb id (`tt` + digits) from .nfo text or a URL inside it.
pub fn imdb_id_from_text(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find("tt") {
        let start = search_from + rel;
        let digits: String = lower[start + 2..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if digits.len() >= 6 {
            return Some(format!("tt{digits}"));
        }
        search_from = start + 2;
    }
    None
}

fn sibling_files(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default()
}

/// Build a [`VideoFile`] for one path, pairing existing subtitles and
/// reading a same-stem (or any) .nfo next to it for an IMDb id.
pub fn describe_video(path: &Path) -> VideoFile {
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let parsed = parse_filename(
        &path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let mut existing = Vec::new();
    let mut imdb_id = None;
    if let Some(dir) = path.parent() {
        for sibling in sibling_files(dir) {
            let name = sibling
                .file_name()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if is_subtitle(&sibling) && name.starts_with(&stem) {
                existing.push(sibling.clone());
            }
            if imdb_id.is_none() && extension_lower(&sibling) == "nfo" {
                if let Ok(text) = std::fs::read_to_string(&sibling) {
                    imdb_id = imdb_id_from_text(&text);
                }
            }
        }
    }
    existing.sort();
    VideoFile {
        path: path.to_path_buf(),
        size,
        title: parsed.title,
        year: parsed.year,
        season: parsed.season,
        episode: parsed.episode,
        imdb_id,
        existing_subtitles: existing,
    }
}

/// Scan files/folders. Folders are walked recursively when `recursive`
/// (the original's one-click folder search); explicit files are always
/// included if they are videos. Results are sorted and de-duplicated.
pub fn scan_paths(inputs: &[PathBuf], recursive: bool) -> Vec<VideoFile> {
    let mut found: Vec<PathBuf> = Vec::new();
    for input in inputs {
        if input.is_dir() {
            collect_dir(input, recursive, &mut found);
        } else if input.is_file() && is_video(input) {
            found.push(input.clone());
        }
    }
    found.sort();
    found.dedup();
    found.iter().map(|p| describe_video(p)).collect()
}

fn collect_dir(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.filter_map(|e| e.ok()) {
        let path = entry.path();
        if path.is_dir() {
            if recursive {
                collect_dir(&path, recursive, out);
            }
        } else if is_video(&path) {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_movie_and_tv_names() {
        let m = parse_filename("The.Movie.2024.1080p.WEB-DL.x264-GRP.mkv");
        assert_eq!(m.title, "The Movie");
        assert_eq!(m.year, Some(2024));
        assert_eq!(m.season, None);

        let tv = parse_filename("Some Show S01E02 720p HDTV.mkv");
        assert_eq!(tv.title, "Some Show");
        assert_eq!(tv.season, Some(1));
        assert_eq!(tv.episode, Some(2));

        let alt = parse_filename("Some_Show_2x11_HDTV.avi");
        assert_eq!(alt.title, "Some Show");
        assert_eq!((alt.season, alt.episode), (Some(2), Some(11)));

        let numeric_title = parse_filename("1917.2019.1080p.mkv");
        assert_eq!(numeric_title.title, "1917");
        assert_eq!(numeric_title.year, Some(2019));
    }

    #[test]
    fn imdb_from_nfo_text() {
        assert_eq!(
            imdb_id_from_text("https://www.imdb.com/title/tt1234567/"),
            Some("tt1234567".to_string())
        );
        assert_eq!(imdb_id_from_text("no id here, tt12 only"), None);
    }

    #[test]
    fn scan_recursive_and_pairing() {
        let dir = std::env::temp_dir().join(format!("sd-scan-test-{}", std::process::id()));
        let sub = dir.join("Season 1");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.join("Movie.2024.mkv"), vec![0u8; 10]).unwrap();
        std::fs::write(dir.join("Movie.2024.en.srt"), b"1\n").unwrap();
        std::fs::write(dir.join("Movie.2024.nfo"), b"imdb tt7654321").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        std::fs::write(sub.join("Show.S01E02.mkv"), vec![0u8; 10]).unwrap();

        let flat = scan_paths(std::slice::from_ref(&dir), false);
        assert_eq!(flat.len(), 1);
        assert_eq!(flat[0].existing_subtitles.len(), 1);
        assert_eq!(flat[0].imdb_id.as_deref(), Some("tt7654321"));

        let deep = scan_paths(std::slice::from_ref(&dir), true);
        assert_eq!(deep.len(), 2);
        assert!(deep.iter().any(|v| v.is_tv()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
