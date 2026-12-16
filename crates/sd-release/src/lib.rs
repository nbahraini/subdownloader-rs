//! Release-name parsing and match scoring.
//!
//! A video filename and every candidate's release name are parsed into
//! structured tags (title, year, season/episode, resolution, source,
//! codec, audio, HDR/DV, streaming service, edition, release group /
//! ripper). Candidates are scored against the video's tags — release
//! group, source and resolution weigh heaviest — and every candidate
//! carries a human-readable explanation like
//! `+group GalaxyRG +1080p +WEB-DL +x265, -codec differs`.

use sd_core::SubtitleCandidate;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseTags {
    pub title: String,
    pub year: Option<u32>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    /// 2160p / 1080p / 720p / 480p
    pub resolution: Option<String>,
    /// WEB-DL / WEBRip / BluRay / BDRip / BRRip / HDRip / DVDRip / HDTV / CAM / TS
    pub source: Option<String>,
    /// x264 / x265 / AV1 / XviD
    pub codec: Option<String>,
    /// AAC / AC3 / DD5.1 / DDP / DTS / TrueHD / Atmos / FLAC / MP3
    pub audio: Option<String>,
    pub hdr: bool,
    pub dolby_vision: bool,
    /// NF / AMZN / DSNP / HMAX / ATVP / ...
    pub service: Option<String>,
    /// EXTENDED / DIRECTORS CUT / REPACK / PROPER / REMUX / IMAX
    pub edition: Option<String>,
    /// Release group / ripper, e.g. GalaxyRG, YTS, RARBG.
    pub group: Option<String>,
}

fn tokens_of(name: &str) -> Vec<String> {
    let stem = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .rsplit_once('.')
        .filter(|(_, ext)| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "mkv" | "mp4" | "avi" | "srt" | "ass" | "zip" | "mov" | "wmv" | "webm"
            )
        })
        .map(|(s, _)| s)
        .unwrap_or(name.rsplit(['/', '\\']).next().unwrap_or(name));
    stem.split(['.', '_', ' ', '[', ']', '(', ')', '-'])
        .filter(|t| !t.is_empty())
        .map(|t| t.to_string())
        .collect()
}

const GROUP_EXCLUSIONS: &[&str] = &[
    "DL", "RIP", "CUT", "EDITION", "264", "265", "5", "1", "51", "10BIT", "HDR", "DV",
];

fn extract_group(name: &str) -> Option<String> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    // Bracketed group at start or end: [GalaxyRG] Movie... / Movie [YTS]
    if let Some(start) = base.find('[') {
        if let Some(end) = base[start..].find(']') {
            let inside = &base[start + 1..start + end];
            if inside.len() >= 2
                && inside
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
                && !matches!(
                    inside.to_ascii_uppercase().as_str(),
                    "1080P" | "720P" | "2160P"
                )
            {
                return Some(inside.to_string());
            }
        }
    }
    // Token after the final '-': ...x265-GalaxyRG
    let stem = base
        .rsplit_once('.')
        .filter(|(_, ext)| ext.len() <= 4 && ext.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(|(s, _)| s)
        .unwrap_or(base);
    if let Some((_, group)) = stem.rsplit_once('-') {
        let g = group.trim();
        if g.len() >= 2
            && g.chars().all(|c| c.is_ascii_alphanumeric())
            && !GROUP_EXCLUSIONS.contains(&g.to_ascii_uppercase().as_str())
            && !g.chars().all(|c| c.is_ascii_digit())
        {
            return Some(g.to_string());
        }
    }
    None
}

/// Parse a video filename or a subtitle release name into tags.
/// Aliases are normalised: WEBDL = WEB-DL, x265 = HEVC = H265,
/// 1080 = 1080p, DD+ = DDP, and so on.
pub fn parse_release(name: &str) -> ReleaseTags {
    let tokens = tokens_of(name);
    let upper: Vec<String> = tokens.iter().map(|t| t.to_ascii_uppercase()).collect();
    let joined = format!(" {} ", upper.join(" "));
    let has = |needle: &str| joined.contains(&format!(" {needle} "));

    let mut tags = ReleaseTags {
        group: extract_group(name),
        ..Default::default()
    };

    // Season/episode: S01E02 or 1x02; a bare S01 (season pack) sets
    // the season only.
    for t in &upper {
        if let Some(rest) = t.strip_prefix('S') {
            if let Some((s, e)) = rest.split_once('E') {
                if let (Ok(s), Ok(e)) = (s.parse::<u32>(), e.parse::<u32>()) {
                    tags.season = Some(s);
                    tags.episode = Some(e);
                }
            } else if tags.season.is_none()
                && !rest.is_empty()
                && rest.len() <= 2
                && rest.chars().all(|c| c.is_ascii_digit())
            {
                tags.season = rest.parse::<u32>().ok();
            }
        }
        if tags.season.is_none() {
            if let Some((s, e)) = t.split_once('X') {
                if s.len() <= 2 && e.len() == 2 {
                    if let (Ok(s), Ok(e)) = (s.parse::<u32>(), e.parse::<u32>()) {
                        tags.season = Some(s);
                        tags.episode = Some(e);
                    }
                }
            }
        }
    }

    tags.resolution = if has("2160P") || has("4K") || has("UHD") {
        Some("2160p".into())
    } else if has("1080P") || has("1080") {
        Some("1080p".into())
    } else if has("720P") || has("720") {
        Some("720p".into())
    } else if has("480P") || has("480") {
        Some("480p".into())
    } else {
        None
    };

    tags.source = if has("WEB DL") || has("WEBDL") {
        Some("WEB-DL".into())
    } else if has("WEBRIP") || has("WEB RIP") {
        Some("WEBRip".into())
    } else if has("BLURAY") || has("BLU RAY") || has("BDREMUX") {
        Some("BluRay".into())
    } else if has("BDRIP") {
        Some("BDRip".into())
    } else if has("BRRIP") {
        Some("BRRip".into())
    } else if has("HDRIP") {
        Some("HDRip".into())
    } else if has("DVDRIP") || has("DVD") {
        Some("DVDRip".into())
    } else if has("HDTV") {
        Some("HDTV".into())
    } else if has("HDCAM") || has("CAM") {
        Some("CAM".into())
    } else if has("HDTS") || has("TS") {
        Some("TS".into())
    } else if has("WEB") {
        Some("WEB".into())
    } else {
        None
    };

    tags.codec = if has("X265") || has("H265") || has("H 265") || has("HEVC") {
        Some("x265".into())
    } else if has("X264") || has("H264") || has("H 264") || has("AVC") {
        Some("x264".into())
    } else if has("AV1") {
        Some("AV1".into())
    } else if has("XVID") || has("DIVX") {
        Some("XviD".into())
    } else {
        None
    };

    tags.audio = if has("ATMOS") {
        Some("Atmos".into())
    } else if has("TRUEHD") || has("TRUE HD") {
        Some("TrueHD".into())
    } else if has("DTS") {
        Some("DTS".into())
    } else if has("DDP") || has("DD+") || has("EAC3") {
        Some("DDP".into())
    } else if has("DD5 1") || has("DD51") {
        Some("DD5.1".into())
    } else if has("AC3") || has("DD") {
        Some("AC3".into())
    } else if has("AAC") {
        Some("AAC".into())
    } else if has("FLAC") {
        Some("FLAC".into())
    } else if has("MP3") {
        Some("MP3".into())
    } else {
        None
    };

    tags.hdr = has("HDR") || has("HDR10") || has("HDR10+");
    tags.dolby_vision = has("DV") || has("DOLBY VISION") || has("DOVI");

    for service in [
        "NF", "AMZN", "DSNP", "HMAX", "ATVP", "PCOK", "HULU", "STAN", "CRAV",
    ] {
        if has(service) {
            tags.service = Some(service.to_string());
            break;
        }
    }

    tags.edition = if has("DIRECTORS CUT") || has("DIRECTOR CUT") || has("DC") && has("CUT") {
        Some("DIRECTORS CUT".into())
    } else if has("EXTENDED") {
        Some("EXTENDED".into())
    } else if has("REPACK") {
        Some("REPACK".into())
    } else if has("PROPER") {
        Some("PROPER".into())
    } else if has("REMUX") {
        Some("REMUX".into())
    } else if has("IMAX") {
        Some("IMAX".into())
    } else if has("UNRATED") {
        Some("UNRATED".into())
    } else {
        None
    };

    // Year + title: title is everything before the first tag-ish token.
    let mut title_tokens: Vec<String> = Vec::new();
    let mut stop = false;
    for (i, t) in tokens.iter().enumerate() {
        let u = &upper[i];
        if tags.year.is_none() && u.len() == 4 {
            if let Ok(y) = u.parse::<u32>() {
                if (1900..=2099).contains(&y) && i > 0 {
                    tags.year = Some(y);
                    stop = true;
                    continue;
                }
            }
        }
        if is_tag_token(u) {
            stop = true;
            continue;
        }
        if !stop {
            title_tokens.push(t.clone());
        }
    }
    tags.title = title_tokens.join(" ");
    tags
}

fn is_tag_token(u: &str) -> bool {
    matches!(
        u,
        "2160P"
            | "1080P"
            | "720P"
            | "480P"
            | "4K"
            | "UHD"
            | "WEB"
            | "WEBDL"
            | "WEBRIP"
            | "BLURAY"
            | "BDRIP"
            | "BRRIP"
            | "HDRIP"
            | "DVDRIP"
            | "HDTV"
            | "CAM"
            | "TS"
            | "X264"
            | "X265"
            | "H264"
            | "H265"
            | "HEVC"
            | "AVC"
            | "AV1"
            | "XVID"
            | "DIVX"
            | "AAC"
            | "AC3"
            | "DTS"
            | "HDR"
            | "DV"
            | "NF"
            | "AMZN"
            | "DSNP"
            | "HMAX"
            | "ATVP"
            | "EXTENDED"
            | "REPACK"
            | "PROPER"
            | "REMUX"
            | "IMAX"
            | "DL"
            | "RIP"
    ) || (u.starts_with('S')
        && u.contains('E')
        && u[1..].chars().all(|c| c.is_ascii_digit() || c == 'E'))
}

fn eq_opt(a: &Option<String>, b: &Option<String>) -> Option<bool> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.eq_ignore_ascii_case(y)),
        _ => None,
    }
}

/// Score one candidate against the video's tags. Returns (score, reasons).
pub fn score_match(
    video: &ReleaseTags,
    candidate: &SubtitleCandidate,
    preferred_languages: &[String],
    want_hearing_impaired: bool,
) -> (f64, String) {
    let release_name = if candidate.release.is_empty() {
        candidate.file_name.clone().unwrap_or_default()
    } else {
        candidate.release.clone()
    };
    let cand = parse_release(&release_name);
    let mut score = 0.0;
    let mut plus: Vec<String> = Vec::new();
    let mut minus: Vec<String> = Vec::new();

    if candidate.hash_match {
        score += 1000.0;
        plus.push("hash match".into());
    }
    if let Some(pos) = preferred_languages
        .iter()
        .position(|l| l.eq_ignore_ascii_case(&candidate.language))
    {
        score += 200.0 - pos as f64 * 20.0;
    } else {
        score -= 500.0;
        minus.push(format!("language {}", candidate.language));
    }

    // Title / year / episode exactness.
    if !video.title.is_empty() && !cand.title.is_empty() {
        if video.title.eq_ignore_ascii_case(&cand.title) {
            score += 60.0;
            plus.push("title".into());
        } else if cand
            .title
            .to_ascii_lowercase()
            .contains(&video.title.to_ascii_lowercase())
            || video
                .title
                .to_ascii_lowercase()
                .contains(&cand.title.to_ascii_lowercase())
        {
            score += 25.0;
        }
    }
    match (video.year, cand.year) {
        (Some(a), Some(b)) if a == b => {
            score += 40.0;
            plus.push(format!("{a}"));
        }
        (Some(_), Some(_)) => {
            score -= 80.0;
            minus.push("year differs".into());
        }
        _ => {}
    }
    match ((video.season, video.episode), (cand.season, cand.episode)) {
        ((Some(s1), Some(e1)), (Some(s2), Some(e2))) => {
            if s1 == s2 && e1 == e2 {
                score += 80.0;
                plus.push(format!("S{s1:02}E{e1:02}"));
            } else if candidate.season_pack && s1 == s2 {
                // A full-season pack contains the episode even when
                // its release name starts at E01 (S01E1-13): credit
                // it, below an exact single-episode match.
                score += 40.0;
                plus.push("season pack".into());
            } else {
                score -= 500.0;
                minus.push(format!("episode S{s2:02}E{e2:02}"));
            }
        }
        ((Some(s1), Some(_)), (Some(s2), None)) if candidate.season_pack => {
            if s1 == s2 {
                score += 40.0;
                plus.push("season pack".into());
            } else {
                score -= 500.0;
                minus.push(format!("season {s2} pack"));
            }
        }
        ((Some(_), Some(_)), (None, None)) if candidate.season_pack => {
            score += 40.0;
            plus.push("season pack".into());
        }
        _ => {}
    }

    // Weighted tag matches: group/source/resolution heaviest.
    let weighted: [(&str, &Option<String>, &Option<String>, f64); 7] = [
        ("group", &video.group, &cand.group, 120.0),
        ("source", &video.source, &cand.source, 90.0),
        ("resolution", &video.resolution, &cand.resolution, 80.0),
        ("codec", &video.codec, &cand.codec, 50.0),
        ("edition", &video.edition, &cand.edition, 40.0),
        ("service", &video.service, &cand.service, 35.0),
        ("audio", &video.audio, &cand.audio, 25.0),
    ];
    for (label, v, c, weight) in weighted {
        match eq_opt(v, c) {
            Some(true) => {
                score += weight;
                let value = v.as_ref().unwrap();
                if label == "group" {
                    plus.push(format!("group {value}"));
                } else if label == "resolution" || label == "source" || label == "codec" {
                    plus.push(value.clone());
                } else {
                    plus.push(format!("{label} {value}"));
                }
            }
            Some(false) => {
                score -= weight * 0.35;
                minus.push(format!("{label} differs"));
            }
            None => {}
        }
    }

    // CAM/TS subtitle for a clean video (or vice versa) rarely syncs.
    let cam = |s: &Option<String>| matches!(s.as_deref(), Some("CAM") | Some("TS"));
    if cam(&video.source) != cam(&cand.source) && video.source.is_some() && cand.source.is_some() {
        score -= 100.0;
        minus.push("CAM/clean mismatch".into());
    }

    if video.hdr && cand.hdr {
        score += 20.0;
        plus.push("HDR".into());
    }
    if video.dolby_vision && cand.dolby_vision {
        score += 20.0;
        plus.push("Dolby Vision".into());
    }

    if candidate.hearing_impaired && !want_hearing_impaired {
        score -= 30.0;
        minus.push("hearing-impaired".into());
    }
    if candidate.foreign_parts_only {
        score -= 60.0;
        minus.push("foreign parts only".into());
    }

    // Popularity only as a tiebreak.
    score += (candidate.download_count as f64 + 1.0).log10() * 5.0;

    let mut explanation = String::new();
    if !plus.is_empty() {
        explanation.push_str(
            &plus
                .iter()
                .map(|p| format!("+{p}"))
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    if !minus.is_empty() {
        if !explanation.is_empty() {
            explanation.push_str(", ");
        }
        explanation.push_str(
            &minus
                .iter()
                .map(|m| format!("-{m}"))
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    if explanation.is_empty() {
        explanation = "no tag match".into();
    }
    (score, explanation)
}

/// Score, explain, sort best-first and de-duplicate candidates for a video.
pub fn rank_for_video(
    video_file_name: &str,
    mut candidates: Vec<SubtitleCandidate>,
    preferred_languages: &[String],
    want_hearing_impaired: bool,
) -> Vec<SubtitleCandidate> {
    let video = parse_release(video_file_name);
    for c in &mut candidates {
        let (score, explanation) =
            score_match(&video, c, preferred_languages, want_hearing_impaired);
        c.score = score;
        c.match_explanation = explanation;
    }
    candidates.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut seen: Vec<(String, String, String)> = Vec::new();
    candidates.retain(|c| {
        let key = (
            c.language.clone(),
            c.provider_id.clone(),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(release: &str, lang: &str, downloads: u64) -> SubtitleCandidate {
        let mut c = SubtitleCandidate::new(release, "test", lang);
        c.release = release.to_string();
        c.download_count = downloads;
        c
    }

    #[test]
    fn parse_movie_tags() {
        let t = parse_release("The.Movie.2024.1080p.WEB-DL.DDP5.1.H.265-GalaxyRG.mkv");
        assert_eq!(t.title, "The Movie");
        assert_eq!(t.year, Some(2024));
        assert_eq!(t.resolution.as_deref(), Some("1080p"));
        assert_eq!(t.source.as_deref(), Some("WEB-DL"));
        assert_eq!(t.codec.as_deref(), Some("x265"));
        assert_eq!(t.group.as_deref(), Some("GalaxyRG"));
    }

    #[test]
    fn parse_episode_and_aliases() {
        let t = parse_release("Some Show S01E02 720p NF WEBRip x264 AAC-YTS");
        assert_eq!((t.season, t.episode), (Some(1), Some(2)));
        assert_eq!(t.service.as_deref(), Some("NF"));
        assert_eq!(t.source.as_deref(), Some("WEBRip"));
        assert_eq!(t.group.as_deref(), Some("YTS"));
        // Aliases normalise to the same tags.
        let a = parse_release("Movie.2023.2160p.WEBDL.HEVC.HDR-RARBG");
        let b = parse_release("Movie 2023 4K WEB-DL x265 HDR RARBG");
        assert_eq!(a.resolution, b.resolution);
        assert_eq!(a.source, b.source);
        assert_eq!(a.codec, b.codec);
        assert_eq!(a.group.as_deref(), Some("RARBG"));
        let bracket = parse_release("[Erai-raws] Anime - 01 [1080p]");
        assert_eq!(bracket.group.as_deref(), Some("Erai-raws"));
    }

    #[test]
    fn exact_group_source_resolution_beats_popular_other_release() {
        let video = "The.Movie.2024.1080p.WEB-DL.x265-GalaxyRG.mkv";
        let exact = cand("The.Movie.2024.1080p.WEB-DL.x265-GalaxyRG", "fa", 12);
        let popular = cand("The.Movie.2024.720p.BluRay.x264-YTS", "fa", 999_999);
        let ranked = rank_for_video(video, vec![popular, exact], &["fa".into()], false);
        assert!(ranked[0].release.contains("GalaxyRG"));
        assert!(ranked[0].match_explanation.contains("+group GalaxyRG"));
        assert!(ranked[0].match_explanation.contains("+1080p"));
        assert!(ranked[0].match_explanation.contains("+WEB-DL"));
        assert!(ranked[1].match_explanation.contains("-codec differs"));
    }

    #[test]
    fn wrong_episode_and_cam_are_penalised() {
        let video = "Show.S01E02.1080p.WEB-DL.x264-GRP.mkv";
        let right = cand("Show.S01E02.720p.HDTV.x264-OTHER", "en", 5);
        let wrong = cand("Show.S01E03.1080p.WEB-DL.x264-GRP", "en", 5000);
        let ranked = rank_for_video(video, vec![wrong, right], &["en".into()], false);
        assert!(ranked[0].release.contains("S01E02"));

        let clean = "Movie.2024.1080p.BluRay.x264-GRP.mkv";
        let cam = cand("Movie.2024.HDCAM.x264-GRP", "en", 9999);
        let bluray = cand("Movie.2024.720p.BluRay.x264-OTHER", "en", 1);
        let ranked = rank_for_video(clean, vec![cam, bluray], &["en".into()], false);
        assert!(ranked[0].release.contains("BluRay"));
        assert!(ranked[1].match_explanation.contains("CAM"));
    }

    #[test]
    fn season_pack_is_not_an_episode_mismatch() {
        // Bare S01 parses as season-only.
        let t = parse_release("Hannibal.S01.1080p.Bluray.x265-HiQVE");
        assert_eq!((t.season, t.episode), (Some(1), None));

        let video = "Hannibal.S01E05.720p.HDTV.x264-GRP.mkv";
        let mut pack = cand("Hannibal.S01.1080p.Bluray.x265-HiQVE", "en", 10);
        pack.season_pack = true;
        let mut range_pack = cand("Hannibal.S01E1-13.HDTV.x264-LOL", "en", 10);
        range_pack.season_pack = true;
        let wrong_ep = cand("Hannibal.S01E01.720p.HDTV.x264-GRP", "en", 10);
        let ranked = rank_for_video(
            video,
            vec![wrong_ep, pack, range_pack],
            &["en".into()],
            false,
        );
        // Both packs outrank the wrong single episode, with the pack
        // credited in the explanation instead of an episode penalty.
        assert!(ranked[0].season_pack && ranked[1].season_pack);
        assert!(ranked[0].match_explanation.contains("+season pack"));
        assert!(!ranked[2].season_pack);
        assert!(ranked[2].match_explanation.contains("-episode"));
    }

    #[test]
    fn hash_and_language_dominate() {
        let video = "Movie.2024.1080p.WEB-DL-GRP.mkv";
        let mut hashed = cand("something else", "fa", 0);
        hashed.hash_match = true;
        let exact_en = cand("Movie.2024.1080p.WEB-DL-GRP", "en", 100);
        let ranked = rank_for_video(
            video,
            vec![exact_en, hashed],
            &["en".into(), "fa".into()],
            false,
        );
        assert!(ranked[0].hash_match);
        assert!(ranked[0].match_explanation.contains("+hash match"));
    }
}
