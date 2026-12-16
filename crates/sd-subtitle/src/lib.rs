//! Subtitle parsing, writing, editing and validation.
//!
//! Supported formats: SRT, WebVTT, ASS, SSA, SBV, MicroDVD (`.sub`, frame
//! based), basic TTML/DFXP, MPL2, JACOsub, SubViewer and plain-time TXT.
//! All cue times are stored as milliseconds. MicroDVD frame conversion
//! uses [`Subtitle::fps`], defaulting to 25.0 fps when unset.
//!
//! Formatting tags (`<i>`, `<font ...>`, ASS override blocks such as
//! `{\an8}`) are *kept* in [`Cue::text`] when parsing, so callers (e.g. the
//! translator, which masks tags before sending text to a provider) can
//! round-trip them. Use [`strip_formatting`] / [`Subtitle::strip_tags`] to
//! remove them.
//!
//! Writers sort cues by start time, clamp negative times to 0, and if a
//! cue's end is not after its start they emit `start + 500` ms as the end
//! (a readable minimum rather than a 1 ms flash).

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::OnceLock;

/// Default frame rate for MicroDVD conversion when [`Subtitle::fps`] is
/// `None` (and for MicroDVD files that do not declare one).
pub const DEFAULT_FPS: f64 = 25.0;

/// CPS (characters per second) above which [`Subtitle::validate`] warns.
pub const MAX_CPS: f64 = 25.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SubFormat {
    Srt,
    Vtt,
    Ass,
    Ssa,
    Sbv,
    MicroDvd,
    Ttml,
    Mpl2,
    Jacosub,
    SubViewer,
    PlainTxt,
}

impl SubFormat {
    pub fn all() -> &'static [SubFormat] {
        &[
            SubFormat::Srt,
            SubFormat::Vtt,
            SubFormat::Ass,
            SubFormat::Ssa,
            SubFormat::Sbv,
            SubFormat::MicroDvd,
            SubFormat::Ttml,
            SubFormat::Mpl2,
            SubFormat::Jacosub,
            SubFormat::SubViewer,
            SubFormat::PlainTxt,
        ]
    }

    /// Map a file extension (with or without a leading dot, any case).
    pub fn from_extension(ext: &str) -> Option<Self> {
        Self::from_name(ext.trim().trim_start_matches('.'))
    }

    /// Map a format name/alias: `srt`, `vtt`/`webvtt`, `ass`, `ssa`, `sbv`,
    /// `sub`/`microdvd`, `ttml`/`dfxp`, `mpl2`, `jacosub`/`jss`,
    /// `subviewer`, `txt`/`plain` (any case). Note `sub` maps to MicroDVD;
    /// SubViewer files are recognised by content sniffing.
    pub fn from_name(name: &str) -> Option<Self> {
        match name
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase()
            .as_str()
        {
            "srt" | "subrip" => Some(SubFormat::Srt),
            "vtt" | "webvtt" => Some(SubFormat::Vtt),
            "ass" => Some(SubFormat::Ass),
            "ssa" => Some(SubFormat::Ssa),
            "sbv" => Some(SubFormat::Sbv),
            "sub" | "microdvd" | "micro-dvd" => Some(SubFormat::MicroDvd),
            "ttml" | "dfxp" | "xml" => Some(SubFormat::Ttml),
            "mpl2" => Some(SubFormat::Mpl2),
            "jacosub" | "jss" => Some(SubFormat::Jacosub),
            "subviewer" => Some(SubFormat::SubViewer),
            "txt" | "plain" | "plaintext" => Some(SubFormat::PlainTxt),
            _ => None,
        }
    }

    pub fn extension(&self) -> &'static str {
        match self {
            SubFormat::Srt => "srt",
            SubFormat::Vtt => "vtt",
            SubFormat::Ass => "ass",
            SubFormat::Ssa => "ssa",
            SubFormat::Sbv => "sbv",
            SubFormat::MicroDvd => "sub",
            SubFormat::Ttml => "ttml",
            SubFormat::Mpl2 => "mpl2",
            SubFormat::Jacosub => "jss",
            SubFormat::SubViewer => "sub",
            SubFormat::PlainTxt => "txt",
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            SubFormat::Srt => "SubRip (SRT)",
            SubFormat::Vtt => "WebVTT",
            SubFormat::Ass => "ASS",
            SubFormat::Ssa => "SSA",
            SubFormat::Sbv => "SBV",
            SubFormat::MicroDvd => "MicroDVD",
            SubFormat::Ttml => "TTML",
            SubFormat::Mpl2 => "MPL2",
            SubFormat::Jacosub => "JACOsub",
            SubFormat::SubViewer => "SubViewer",
            SubFormat::PlainTxt => "Plain text (timed)",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cue {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

impl Cue {
    pub fn new(start_ms: i64, end_ms: i64, text: impl Into<String>) -> Self {
        Cue {
            start_ms,
            end_ms,
            text: text.into(),
        }
    }

    pub fn duration_ms(&self) -> i64 {
        self.end_ms - self.start_ms
    }

    /// Characters per second, formatting tags excluded (newlines not
    /// counted, spaces counted). Returns 0.0 for non-positive durations.
    pub fn cps(&self) -> f64 {
        let dur = self.duration_ms();
        if dur <= 0 {
            return 0.0;
        }
        let chars = strip_formatting(&self.text)
            .chars()
            .filter(|c| *c != '\n' && *c != '\r')
            .count();
        chars as f64 / (dur as f64 / 1000.0)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub cue_index: usize,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Subtitle {
    pub cues: Vec<Cue>,
    /// Frame rate for frame-based formats (MicroDVD); `None` if unknown.
    pub fps: Option<f64>,
}

impl Subtitle {
    /// Parse raw bytes, decoding the text encoding first (see
    /// [`decode_bytes`]). If `hint` is `None` the format is sniffed from
    /// the content. Empty/whitespace-only input yields an empty subtitle;
    /// non-empty input with no recognisable cues is an error.
    pub fn parse(bytes: &[u8], hint: Option<SubFormat>) -> Result<Self, String> {
        Self::parse_str(&decode_bytes(bytes), hint)
    }

    pub fn parse_str(text: &str, hint: Option<SubFormat>) -> Result<Self, String> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        if text.trim().is_empty() {
            return Ok(Subtitle::default());
        }
        let format = match hint {
            Some(f) => f,
            None => sniff_format(text)
                .ok_or_else(|| "could not recognise subtitle format".to_string())?,
        };
        let sub = match format {
            SubFormat::Srt => parse_srt_like(text),
            SubFormat::Vtt => parse_vtt(text),
            SubFormat::Ass | SubFormat::Ssa => parse_ass(text),
            SubFormat::Sbv => parse_sbv(text),
            SubFormat::MicroDvd => parse_microdvd(text),
            SubFormat::Ttml => parse_ttml(text),
            SubFormat::Mpl2 => parse_mpl2(text),
            SubFormat::Jacosub => parse_jacosub(text),
            SubFormat::SubViewer => parse_subviewer(text),
            SubFormat::PlainTxt => parse_plain_txt(text),
        };
        if sub.cues.is_empty() {
            return Err(format!("no cues found (parsed as {})", format.name()));
        }
        Ok(sub)
    }

    /// Read and parse a file. The extension is used as a hint; if parsing
    /// with the hint fails (common for `.sub`, which is not always
    /// MicroDVD) the content is sniffed instead.
    pub fn from_path(path: &Path) -> Result<Self, String> {
        let bytes =
            std::fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
        let hint = path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(SubFormat::from_extension);
        match Self::parse(&bytes, hint) {
            Ok(sub) => Ok(sub),
            Err(first) => Self::parse(&bytes, None).map_err(|_| first),
        }
    }

    pub fn save_to(&self, path: &Path, format: SubFormat) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
            }
        }
        std::fs::write(path, self.to_format_string(format))
            .map_err(|e| format!("could not write {}: {e}", path.display()))
    }

    /// Render in `format`. Cues are sorted by start, negative times are
    /// clamped to 0, and an end that is not after the start is emitted as
    /// start + 500 ms.
    pub fn to_format_string(&self, format: SubFormat) -> String {
        let cues = self.normalised_cues();
        match format {
            SubFormat::Srt => write_srt(&cues),
            SubFormat::Vtt => write_vtt(&cues),
            SubFormat::Ass => write_ass(&cues),
            SubFormat::Ssa => write_ssa(&cues),
            SubFormat::Sbv => write_sbv(&cues),
            SubFormat::MicroDvd => write_microdvd(&cues, self.fps),
            SubFormat::Ttml => write_ttml(&cues),
            SubFormat::Mpl2 => write_mpl2(&cues),
            SubFormat::Jacosub => write_jacosub(&cues),
            SubFormat::SubViewer => write_subviewer(&cues),
            SubFormat::PlainTxt => write_plain_txt(&cues),
        }
    }

    fn normalised_cues(&self) -> Vec<Cue> {
        let mut cues = self.cues.clone();
        cues.sort_by_key(|c| c.start_ms);
        for cue in &mut cues {
            cue.start_ms = cue.start_ms.max(0);
            if cue.end_ms <= cue.start_ms {
                cue.end_ms = cue.start_ms + 500;
            }
        }
        cues
    }

    /// Shift cues by `delta` ms. `range` is an inclusive cue-index range;
    /// `None` shifts everything. Times are clamped at 0.
    pub fn shift_ms(&mut self, delta: i64, range: Option<(usize, usize)>) {
        let (lo, hi) = range.unwrap_or((0, usize::MAX));
        for (i, cue) in self.cues.iter_mut().enumerate() {
            if i >= lo && i <= hi {
                cue.start_ms = (cue.start_ms + delta).max(0);
                cue.end_ms = (cue.end_ms + delta).max(cue.start_ms);
            }
        }
    }

    /// Multiply all times by `factor` (e.g. 1.001). Non-positive or
    /// non-finite factors are ignored.
    pub fn scale(&mut self, factor: f64) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        for cue in &mut self.cues {
            cue.start_ms = (cue.start_ms as f64 * factor).round() as i64;
            cue.end_ms = (cue.end_ms as f64 * factor).round() as i64;
        }
    }

    /// Convert timings made for `from` fps to playback at `to` fps
    /// (times scale by `from / to`) and record `to` as the subtitle fps.
    pub fn fps_convert(&mut self, from: f64, to: f64) {
        if !from.is_finite() || !to.is_finite() || from <= 0.0 || to <= 0.0 {
            return;
        }
        self.scale(from / to);
        self.fps = Some(to);
    }

    /// Remove formatting tags from every cue (see [`strip_formatting`]).
    pub fn strip_tags(&mut self) {
        for cue in &mut self.cues {
            cue.text = strip_formatting(&cue.text);
        }
    }

    /// Check for negative times, end not after start, empty text,
    /// out-of-order/overlapping cues and excessive reading speed
    /// (CPS > [`MAX_CPS`]).
    pub fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let mut push = |cue_index: usize, message: String| {
            issues.push(ValidationIssue { cue_index, message });
        };
        for (i, cue) in self.cues.iter().enumerate() {
            if cue.start_ms < 0 {
                push(i, format!("negative start time ({} ms)", cue.start_ms));
            }
            if cue.end_ms <= cue.start_ms {
                push(
                    i,
                    format!(
                        "end time ({} ms) is not after start time ({} ms)",
                        cue.end_ms, cue.start_ms
                    ),
                );
            }
            if strip_formatting(&cue.text).trim().is_empty() {
                push(i, "empty cue text".to_string());
            }
            let cps = cue.cps();
            if cps > MAX_CPS {
                push(i, format!("reading speed too high ({cps:.1} chars/sec)"));
            }
            if i > 0 {
                let prev = &self.cues[i - 1];
                if cue.start_ms < prev.start_ms {
                    push(i, "cue starts before the previous cue".to_string());
                } else if cue.start_ms < prev.end_ms {
                    push(
                        i,
                        format!("overlaps previous cue by {} ms", prev.end_ms - cue.start_ms),
                    );
                }
            }
        }
        issues
    }
}

// ------------------------------------------------------------------ decoding

/// Encoding detection result (re-exported from `sd-encoding`).
pub use sd_encoding::Detection;

/// Detect the text encoding of raw subtitle bytes: encoding name,
/// confidence (0-100), alternatives, a human-readable reason, and
/// whether the text looks like mojibake (UTF-8 mis-decoded once and
/// re-encoded). See `sd-encoding` for the detection rules.
pub fn detect_encoding(bytes: &[u8]) -> sd_encoding::Detection {
    sd_encoding::detect(bytes)
}

/// Decode subtitle bytes to text; never panics.
///
/// Detection and decoding are delegated to `sd-encoding`
/// ([`detect_encoding`] + `sd_encoding::decode`), which covers
/// UTF-8/16/32 (with and without BOM), the windows-* / ISO-8859-*
/// legacy codepages (windows-1256 for Persian/Arabic subtitles,
/// windows-1252 for Western European, ...), and fixes mojibake
/// (text that was UTF-8, got mis-decoded as a legacy codepage, and
/// was re-saved as UTF-8). If `sd-encoding` cannot decode the bytes
/// at all, a small built-in heuristic (BOM sniffing, strict UTF-8,
/// UTF-16 NUL parity, windows-1256 vs windows-1252) is the fallback,
/// so this function always returns something readable-ish.
pub fn decode_bytes(bytes: &[u8]) -> String {
    let detection = sd_encoding::detect(bytes);
    // Guard against a known detection trap: a short Western-European
    // file (isolated accented letters between ASCII, e.g. French
    // windows-1252) can score as a Cyrillic/Greek codepage. Script
    // codepages produce *runs* of high bytes (whole words), so when
    // every high byte is isolated and confidence is not high,
    // windows-1252 is the safer read.
    let detected = detection.encoding.to_ascii_lowercase();
    if detection.confidence <= 65
        && !detected.starts_with("utf-")
        && !matches!(
            detected.as_str(),
            "windows-1252" | "windows-1256" | "ascii" | "us-ascii"
        )
        && isolated_high_bytes(bytes)
    {
        return encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned();
    }
    match sd_encoding::decode(bytes, &detection.encoding) {
        Ok((text, _had_errors)) => {
            if detection.mojibake {
                if let Some(fixed) = sd_encoding::fix_mojibake(&text) {
                    return fixed;
                }
            }
            text
        }
        Err(_) => decode_bytes_fallback(bytes),
    }
}

/// True when the bytes contain high bytes but never two in a row
/// and they are a small share of the text (Western-European accents
/// in otherwise ASCII text, not a script codepage).
fn isolated_high_bytes(bytes: &[u8]) -> bool {
    let mut high = 0usize;
    let mut prev_high = false;
    for &b in bytes {
        let is_high = b >= 0x80;
        if is_high && prev_high {
            return false;
        }
        if is_high {
            high += 1;
        }
        prev_high = is_high;
    }
    high > 0 && high * 4 < bytes.len()
}

/// Alias for [`decode_bytes`], named for call sites that think in
/// terms of subtitle files rather than raw byte decoding.
pub fn decode_subtitle_bytes(bytes: &[u8]) -> String {
    decode_bytes(bytes)
}

/// Pre-`sd-encoding` heuristic decoder, kept only as a fallback.
fn decode_bytes_fallback(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return encoding_rs::UTF_16LE.decode(bytes).0.into_owned();
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return encoding_rs::UTF_16BE.decode(bytes).0.into_owned();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    // UTF-16 without BOM: lots of NULs on one parity.
    if bytes.len() >= 4 {
        let even_nuls = bytes.iter().step_by(2).filter(|b| **b == 0).count();
        let odd_nuls = bytes.iter().skip(1).step_by(2).filter(|b| **b == 0).count();
        let pairs = bytes.len() / 2;
        if odd_nuls * 3 > pairs && even_nuls == 0 {
            return encoding_rs::UTF_16LE.decode(bytes).0.into_owned();
        }
        if even_nuls * 3 > pairs && odd_nuls == 0 {
            return encoding_rs::UTF_16BE.decode(bytes).0.into_owned();
        }
    }
    if looks_like_windows_1256(bytes) {
        encoding_rs::WINDOWS_1256.decode(bytes).0.into_owned()
    } else {
        encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned()
    }
}

fn looks_like_windows_1256(bytes: &[u8]) -> bool {
    let mut score_1256: i64 = 0;
    let mut score_1252: i64 = 0;
    let mut high = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b < 0x80 {
            continue;
        }
        high += 1;
        // پ چ گ ژ in windows-1256; undefined or rare letters in 1252.
        if matches!(b, 0x81 | 0x8D | 0x90 | 0x8E) {
            score_1256 += 10;
        }
        // Smart quotes / ellipsis in windows-1252.
        if matches!(b, 0x85 | 0x91 | 0x92 | 0x93 | 0x94) {
            score_1252 += 5;
        }
        let prev_high = i > 0 && bytes[i - 1] >= 0x80;
        let next_high = bytes.get(i + 1).map(|n| *n >= 0x80).unwrap_or(false);
        if prev_high || next_high {
            // Arabic-script words are runs of high bytes.
            score_1256 += 3;
        } else {
            // Isolated accented letter, typical of Western European text.
            score_1252 += 3;
        }
    }
    if high == 0 {
        return false;
    }
    // A large share of high bytes also points to an Arabic-script file.
    if high * 4 > bytes.len() {
        score_1256 += 5;
    }
    score_1256 > score_1252
}

// -------------------------------------------------------------- tag stripping

/// Remove formatting from cue text: `<...>` tags, ASS override blocks
/// `{\...}`, and convert ASS `\N`/`\n` to newlines and `\h` to a space.
pub fn strip_formatting(text: &str) -> String {
    static TAG_RE: OnceLock<regex::Regex> = OnceLock::new();
    let re =
        TAG_RE.get_or_init(|| regex::Regex::new(r"<[^>]*>|\{\\[^}]*\}").expect("static regex"));
    let without_tags = re.replace_all(text, "");
    without_tags
        .replace("\\N", "\n")
        .replace("\\n", "\n")
        .replace("\\h", " ")
        .replace("&nbsp;", " ")
}

// ------------------------------------------------------------------- sniffing

fn sniff_format(text: &str) -> Option<SubFormat> {
    let head: String = text.chars().take(8192).collect();
    let trimmed = head.trim_start();
    if trimmed.starts_with("WEBVTT") {
        return Some(SubFormat::Vtt);
    }
    if head.contains("[Script Info]")
        || head.contains("[Events]")
        || head
            .lines()
            .any(|l| l.trim_start().starts_with("Dialogue:"))
    {
        // SSA is v4.00 / [V4 Styles]; ASS is v4.00+ / [V4+ Styles].
        if head.contains("[V4+ Styles]") || head.contains("v4.00+") {
            return Some(SubFormat::Ass);
        }
        if head.contains("[V4 Styles]") || head.contains("ScriptType: v4.00") {
            return Some(SubFormat::Ssa);
        }
        return Some(SubFormat::Ass);
    }
    let lower = head.to_ascii_lowercase();
    if lower.contains("<tt") && (lower.contains("ttml") || lower.contains("<body")) {
        return Some(SubFormat::Ttml);
    }
    if head.contains("[SUBTITLE]") || head.contains("[COLF]") {
        return Some(SubFormat::SubViewer);
    }
    for line in head.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if parse_microdvd_line(line).is_some() {
            return Some(SubFormat::MicroDvd);
        }
        if parse_mpl2_line(line).is_some() {
            return Some(SubFormat::Mpl2);
        }
        if parse_subviewer_line(line).is_some() {
            return Some(SubFormat::SubViewer);
        }
        if parse_jacosub_line(line).is_some() {
            return Some(SubFormat::Jacosub);
        }
        if parse_sbv_times(line).is_some() {
            return Some(SubFormat::Sbv);
        }
        if line.contains("-->") {
            return Some(SubFormat::Srt);
        }
        if parse_plain_txt_line(line).is_some() {
            return Some(SubFormat::PlainTxt);
        }
    }
    if head.contains("-->") {
        return Some(SubFormat::Srt);
    }
    None
}

// --------------------------------------------------------------- time helpers

/// Parse `H:MM:SS.mmm`, `MM:SS.mmm`, `H:MM:SS,mmm`, ASS centiseconds
/// `H:MM:SS.cc`, etc. Fraction digits are scaled to milliseconds.
fn parse_clock(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (main, frac_ms) = match s.rfind(['.', ',']) {
        Some(idx) => {
            let frac = &s[idx + 1..];
            if frac.is_empty() || !frac.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let mut digits = frac.to_string();
            while digits.len() < 3 {
                digits.push('0');
            }
            let ms: i64 = digits[..3].parse().ok()?;
            // Round if more than 3 fraction digits were given.
            let ms = if digits.len() > 3 && digits.as_bytes()[3] >= b'5' {
                ms + 1
            } else {
                ms
            };
            (&s[..idx], ms)
        }
        None => (s, 0),
    };
    let parts: Vec<&str> = main.split(':').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let mut secs: i64 = 0;
    for part in &parts {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        secs = secs * 60 + part.parse::<i64>().ok()?;
    }
    Some(secs * 1000 + frac_ms)
}

fn fmt_clock(ms: i64, sep: char, hours_always: bool) -> String {
    let ms = ms.max(0);
    let (h, m, s, milli) = (
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000,
    );
    if hours_always || h > 0 {
        format!("{h:02}:{m:02}:{s:02}{sep}{milli:03}")
    } else {
        format!("{m:02}:{s:02}{sep}{milli:03}")
    }
}

fn fmt_ass_time(ms: i64) -> String {
    let ms = ms.max(0);
    let centis = (ms + 5) / 10;
    format!(
        "{}:{:02}:{:02}.{:02}",
        centis / 360_000,
        (centis / 6_000) % 60,
        (centis / 100) % 60,
        centis % 100
    )
}

/// Split `start --> end settings...` timing lines (SRT/WebVTT).
fn parse_arrow_times(line: &str) -> Option<(i64, i64)> {
    let (a, b) = line.split_once("-->")?;
    let start = parse_clock(a.trim())?;
    let end_token = b.trim().split_whitespace().next()?;
    let end = parse_clock(end_token)?;
    Some((start, end))
}

fn owned_blocks(text: &str) -> Vec<Vec<String>> {
    let normalised = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut cur: Vec<String> = Vec::new();
    for line in normalised.lines() {
        if line.trim().is_empty() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(line.to_string());
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

// -------------------------------------------------------------------- parsers

fn parse_srt_like(text: &str) -> Subtitle {
    let mut cues = Vec::new();
    for block in owned_blocks(text) {
        let Some(timing_idx) = block.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let Some((start_ms, end_ms)) = parse_arrow_times(&block[timing_idx]) else {
            continue;
        };
        let text = block[timing_idx + 1..].join("\n").trim().to_string();
        cues.push(Cue {
            start_ms,
            end_ms,
            text,
        });
    }
    Subtitle { cues, fps: None }
}

fn parse_vtt(text: &str) -> Subtitle {
    let mut cues = Vec::new();
    for block in owned_blocks(text) {
        let first = block[0].trim();
        if first.starts_with("WEBVTT")
            || first == "NOTE"
            || first.starts_with("NOTE ")
            || first.starts_with("NOTE\t")
            || first == "STYLE"
            || first == "REGION"
        {
            // A WEBVTT header block may still contain a cue if the blank
            // line after the header is missing; fall through in that case.
            if !block.iter().any(|l| l.contains("-->")) {
                continue;
            }
        }
        let Some(timing_idx) = block.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let Some((start_ms, end_ms)) = parse_arrow_times(&block[timing_idx]) else {
            continue;
        };
        let text = block[timing_idx + 1..].join("\n").trim().to_string();
        cues.push(Cue {
            start_ms,
            end_ms,
            text,
        });
    }
    Subtitle { cues, fps: None }
}

fn parse_ass(text: &str) -> Subtitle {
    // Default field order when no Format: line is present.
    let mut fields: Vec<String> = [
        "Layer", "Start", "End", "Style", "Name", "MarginL", "MarginR", "MarginV", "Effect", "Text",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let mut cues = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("Format:") {
            fields = rest.split(',').map(|f| f.trim().to_string()).collect();
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("Dialogue:") else {
            continue;
        };
        let rest = rest.strip_prefix(' ').unwrap_or(rest);
        // Text is conventionally the last field and may contain commas.
        let parts: Vec<&str> = rest.splitn(fields.len(), ',').collect();
        let standard = if parts.len() == fields.len() {
            let get = |name: &str| -> Option<&str> {
                fields
                    .iter()
                    .position(|f| f.eq_ignore_ascii_case(name))
                    .map(|i| parts[i])
            };
            match (get("Start"), get("End"), get("Text")) {
                (Some(start), Some(end), Some(raw_text)) => {
                    match (parse_clock(start), parse_clock(end)) {
                        (Some(s), Some(e)) => Some((s, e, raw_text.to_string())),
                        _ => None,
                    }
                }
                _ => None,
            }
        } else {
            None
        };
        // Fewer fields than the Format line declares (common in SSA):
        // the first two clock-like fields are start/end and the text is
        // what follows, dropping a leading style token when present.
        let (start_ms, end_ms, raw_text_owned) = match standard {
            Some(v) => v,
            None => {
                let all: Vec<&str> = rest.split(',').collect();
                let times: Vec<(usize, i64)> = all
                    .iter()
                    .enumerate()
                    .filter_map(|(i, part)| {
                        let part = part.trim();
                        if part.contains(':') {
                            parse_clock(part).map(|t| (i, t))
                        } else {
                            None
                        }
                    })
                    .collect();
                if times.len() < 2 || times[1].0 + 1 >= all.len() {
                    continue;
                }
                let after = &all[times[1].0 + 1..];
                let text = if after.len() >= 2
                    && !after[0].contains(char::is_whitespace)
                    && !after[1].starts_with(char::is_whitespace)
                    && after[0]
                        .chars()
                        .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
                {
                    after[1..].join(",")
                } else {
                    after.join(",")
                };
                (times[0].1, times[1].1, text)
            }
        };
        let raw_text = raw_text_owned.as_str();
        // Keep override tags such as {\an8}; convert line breaks.
        let text = raw_text
            .replace("\\N", "\n")
            .replace("\\n", "\n")
            .replace("\\h", " ")
            .trim()
            .to_string();
        cues.push(Cue {
            start_ms,
            end_ms,
            text,
        });
    }
    Subtitle { cues, fps: None }
}

fn parse_sbv_times(line: &str) -> Option<(i64, i64)> {
    let (a, b) = line.trim().split_once(',')?;
    // SBV times contain ':'; this rejects ordinary comma text lines.
    if !a.contains(':') || !b.contains(':') {
        return None;
    }
    Some((parse_clock(a)?, parse_clock(b.trim())?))
}

fn parse_sbv(text: &str) -> Subtitle {
    let mut cues = Vec::new();
    for block in owned_blocks(text) {
        let Some((start_ms, end_ms)) = parse_sbv_times(&block[0]) else {
            continue;
        };
        let text = block[1..]
            .join("\n")
            .replace("[br]", "\n")
            .trim()
            .to_string();
        cues.push(Cue {
            start_ms,
            end_ms,
            text,
        });
    }
    Subtitle { cues, fps: None }
}

/// `{start_frame}{end_frame}text`
fn parse_microdvd_line(line: &str) -> Option<(i64, i64, &str)> {
    let line = line.trim();
    let rest = line.strip_prefix('{')?;
    let (start, rest) = rest.split_once('}')?;
    let rest = rest.strip_prefix('{')?;
    let (end, text) = rest.split_once('}')?;
    Some((start.trim().parse().ok()?, end.trim().parse().ok()?, text))
}

fn parse_microdvd(text: &str) -> Subtitle {
    let mut fps: Option<f64> = None;
    let mut raw: Vec<(i64, i64, String)> = Vec::new();
    for line in text.lines() {
        let Some((start_f, end_f, raw_text)) = parse_microdvd_line(line) else {
            continue;
        };
        let trimmed = raw_text.trim();
        // FPS declaration, conventionally `{1}{1}23.976`.
        if start_f <= 1 && end_f <= 1 {
            if let Ok(declared) = trimmed.parse::<f64>() {
                if declared > 1.0 && declared < 120.0 {
                    fps = Some(declared);
                    continue;
                }
            }
        }
        raw.push((
            start_f,
            end_f,
            raw_text.replace('|', "\n").trim().to_string(),
        ));
    }
    let effective_fps = fps.unwrap_or(DEFAULT_FPS);
    let to_ms = |frame: i64| (frame as f64 * 1000.0 / effective_fps).round() as i64;
    let cues = raw
        .into_iter()
        .map(|(s, e, text)| Cue {
            start_ms: to_ms(s),
            end_ms: to_ms(e),
            text,
        })
        .collect();
    Subtitle {
        cues,
        fps: Some(effective_fps),
    }
}

fn parse_ttml_time(s: &str) -> Option<i64> {
    let s = s.trim();
    for (suffix, mult) in [
        ("ms", 1.0),
        ("s", 1000.0),
        ("m", 60_000.0),
        ("h", 3_600_000.0),
    ] {
        if let Some(num) = s.strip_suffix(suffix) {
            if !num.contains(':') {
                return num
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .map(|v| (v * mult).round() as i64);
            }
        }
    }
    parse_clock(s)
}

fn xml_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(idx) = rest.find('&') {
        out.push_str(&rest[..idx]);
        let Some(semi) = rest[idx..].find(';') else {
            out.push_str(&rest[idx..]);
            return out;
        };
        let entity = &rest[idx + 1..idx + semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => entity
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => out.push(c),
            None => out.push_str(&rest[idx..=idx + semi]),
        }
        rest = &rest[idx + semi + 1..];
    }
    out.push_str(rest);
    out
}

fn parse_ttml(text: &str) -> Subtitle {
    static P_RE: OnceLock<regex::Regex> = OnceLock::new();
    static BR_RE: OnceLock<regex::Regex> = OnceLock::new();
    static TAG_RE: OnceLock<regex::Regex> = OnceLock::new();
    let p_re = P_RE
        .get_or_init(|| regex::Regex::new(r"(?is)<p\b([^>]*)>(.*?)</p\s*>").expect("static regex"));
    let br_re = BR_RE.get_or_init(|| regex::Regex::new(r"(?i)<br\s*/?>").expect("static regex"));
    let tag_re = TAG_RE.get_or_init(|| regex::Regex::new(r"<[^>]*>").expect("static regex"));

    let attr = |attrs: &str, name: &str| -> Option<String> {
        let re = regex::Regex::new(&format!(
            r#"(?i)\b{name}\s*=\s*"([^"]*)"|\b{name}\s*=\s*'([^']*)'"#
        ))
        .ok()?;
        let caps = re.captures(attrs)?;
        caps.get(1)
            .or_else(|| caps.get(2))
            .map(|m| m.as_str().to_string())
    };

    let mut cues = Vec::new();
    for caps in p_re.captures_iter(text) {
        let attrs = &caps[1];
        let Some(begin) = attr(attrs, "begin").and_then(|v| parse_ttml_time(&v)) else {
            continue;
        };
        let end = attr(attrs, "end")
            .and_then(|v| parse_ttml_time(&v))
            .or_else(|| {
                attr(attrs, "dur")
                    .and_then(|v| parse_ttml_time(&v))
                    .map(|dur| begin + dur)
            })
            .unwrap_or(begin + 2000);
        let with_breaks = br_re.replace_all(&caps[2], "\n");
        let plain = tag_re.replace_all(&with_breaks, "");
        let text = xml_unescape(&plain)
            .lines()
            .map(|l| l.trim())
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string();
        cues.push(Cue {
            start_ms: begin,
            end_ms: end,
            text,
        });
    }
    Subtitle { cues, fps: None }
}

// -------------------------------------------------------------------- writers

fn write_srt(cues: &[Cue]) -> String {
    let mut out = String::new();
    for (i, cue) in cues.iter().enumerate() {
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            i + 1,
            fmt_clock(cue.start_ms, ',', true),
            fmt_clock(cue.end_ms, ',', true),
            cue.text.trim()
        ));
    }
    out
}

fn write_vtt(cues: &[Cue]) -> String {
    let mut out = String::from("WEBVTT\n\n");
    for cue in cues {
        out.push_str(&format!(
            "{} --> {}\n{}\n\n",
            fmt_clock(cue.start_ms, '.', true),
            fmt_clock(cue.end_ms, '.', true),
            cue.text.trim()
        ));
    }
    out
}

fn write_ass(cues: &[Cue]) -> String {
    let mut out = String::from(
        "[Script Info]\nTitle: SubDownloader-RS\nScriptType: v4.00+\nWrapStyle: 0\nScaledBorderAndShadow: yes\n\n\
         [V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: Default,Arial,20,&H00FFFFFF,&H0000FFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1\n\n\
         [Events]\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
    );
    for cue in cues {
        let text = cue.text.trim().replace('\n', "\\N");
        out.push_str(&format!(
            "Dialogue: 0,{},{},Default,,0,0,0,,{}\n",
            fmt_ass_time(cue.start_ms),
            fmt_ass_time(cue.end_ms),
            text
        ));
    }
    out
}

fn write_sbv(cues: &[Cue]) -> String {
    let mut out = String::new();
    for cue in cues {
        out.push_str(&format!(
            "{},{}\n{}\n\n",
            fmt_clock(cue.start_ms, '.', true),
            fmt_clock(cue.end_ms, '.', true),
            cue.text.trim().replace('\n', "[br]")
        ));
    }
    out
}

fn write_microdvd(cues: &[Cue], fps: Option<f64>) -> String {
    let fps = fps
        .filter(|f| f.is_finite() && *f > 0.0)
        .unwrap_or(DEFAULT_FPS);
    let to_frame = |ms: i64| (ms as f64 * fps / 1000.0).round() as i64;
    let mut out = format!("{{1}}{{1}}{fps}\n");
    for cue in cues {
        out.push_str(&format!(
            "{{{}}}{{{}}}{}\n",
            to_frame(cue.start_ms),
            to_frame(cue.end_ms),
            cue.text.trim().replace('\n', "|")
        ));
    }
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn write_ttml(cues: &[Cue]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <tt xmlns=\"http://www.w3.org/ns/ttml\" xml:lang=\"und\">\n<head/>\n<body>\n<div>\n",
    );
    for cue in cues {
        // TTML carries no SRT-style tags here; strip them, keep line breaks.
        let plain = strip_formatting(cue.text.trim());
        let body = plain
            .lines()
            .map(xml_escape)
            .collect::<Vec<_>>()
            .join("<br/>");
        out.push_str(&format!(
            "<p begin=\"{}\" end=\"{}\">{}</p>\n",
            fmt_clock(cue.start_ms, '.', true),
            fmt_clock(cue.end_ms, '.', true),
            body
        ));
    }
    out.push_str("</div>\n</body>\n</tt>\n");
    out
}

// ------------------------------------------------- MPL2 / JACOsub / SubViewer / TXT

/// `[deciseconds][deciseconds]text` (`|` is a line break).
fn parse_mpl2_line(line: &str) -> Option<(i64, i64, &str)> {
    let rest = line.trim().strip_prefix('[')?;
    let (start, rest) = rest.split_once(']')?;
    let rest = rest.strip_prefix('[')?;
    let (end, text) = rest.split_once(']')?;
    let start_ds: i64 = start.trim().parse().ok()?;
    let end_ds: i64 = end.trim().parse().ok()?;
    Some((start_ds * 100, end_ds * 100, text))
}

fn parse_mpl2(text: &str) -> Subtitle {
    let cues = text
        .lines()
        .filter_map(parse_mpl2_line)
        .map(|(start_ms, end_ms, raw)| Cue {
            start_ms,
            end_ms,
            text: raw.replace('|', "\n").trim().to_string(),
        })
        .collect();
    Subtitle { cues, fps: None }
}

fn write_mpl2(cues: &[Cue]) -> String {
    let mut out = String::new();
    for cue in cues {
        out.push_str(&format!(
            "[{}][{}]{}\n",
            (cue.start_ms as f64 / 100.0).round() as i64,
            (cue.end_ms as f64 / 100.0).round() as i64,
            cue.text.trim().replace('\n', "|")
        ));
    }
    out
}

/// `hh:mm:ss.xx,hh:mm:ss.xx text` — centisecond fractions distinguish
/// JACOsub from SBV (millisecond fractions) when sniffing.
fn parse_jacosub_line(line: &str) -> Option<(i64, i64, &str)> {
    let line = line.trim();
    let (times, text) = line.split_once(char::is_whitespace)?;
    let (a, b) = times.split_once(',')?;
    let frac_digits = |t: &str| t.rsplit(['.', ',']).next().map(|f| f.len()).unwrap_or(0);
    if frac_digits(a) != 2 || frac_digits(b) != 2 {
        return None;
    }
    Some((parse_clock(a)?, parse_clock(b)?, text))
}

fn parse_jacosub(text: &str) -> Subtitle {
    let mut cues: Vec<Cue> = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('@') {
            continue; // directive / comment lines
        }
        match parse_jacosub_line(trimmed) {
            Some((start_ms, end_ms, raw)) => cues.push(Cue {
                start_ms,
                end_ms,
                text: raw.trim().to_string(),
            }),
            None => {
                // Continuation line of the previous cue.
                if let Some(last) = cues.last_mut() {
                    if !last.text.is_empty() {
                        last.text.push('\n');
                    }
                    last.text.push_str(trimmed);
                }
            }
        }
    }
    Subtitle { cues, fps: None }
}

fn write_jacosub(cues: &[Cue]) -> String {
    let mut out = String::new();
    for cue in cues {
        let mut lines = cue.text.trim().lines();
        let first = lines.next().unwrap_or("");
        out.push_str(&format!(
            "{},{} {}\n",
            fmt_ass_time_padded(cue.start_ms),
            fmt_ass_time_padded(cue.end_ms),
            first
        ));
        for line in lines {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// `hh:mm:ss.cc` with two-digit hours (JACOsub).
fn fmt_ass_time_padded(ms: i64) -> String {
    let ms = ms.max(0);
    let centis = (ms + 5) / 10;
    format!(
        "{:02}:{:02}:{:02}.{:02}",
        centis / 360_000,
        (centis / 6_000) % 60,
        (centis / 100) % 60,
        centis % 100
    )
}

/// `[hh:mm:ss]text` (an optional second `[hh:mm:ss]` end bracket is also
/// accepted). Header lines such as `[SUBTITLE]`/`[COLF]…` are skipped by
/// the parser. Without an end bracket, a cue ends where the next begins
/// (last cue: start + 2 s).
fn parse_subviewer_line(line: &str) -> Option<(i64, Option<i64>, &str)> {
    let rest = line.trim().strip_prefix('[')?;
    let (start, rest) = rest.split_once(']')?;
    if !start.contains(':') {
        return None;
    }
    let start_ms = parse_clock(start.trim())?;
    if let Some(after) = rest.strip_prefix('[') {
        if let Some((end, text)) = after.split_once(']') {
            if end.contains(':') {
                if let Some(end_ms) = parse_clock(end.trim()) {
                    return Some((start_ms, Some(end_ms), text));
                }
            }
        }
    }
    Some((start_ms, None, rest))
}

fn parse_subviewer(text: &str) -> Subtitle {
    let mut raw: Vec<(i64, Option<i64>, String)> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Header/metadata lines: [SUBTITLE], [TITLE]…, [COLF]…, etc.
        if trimmed.starts_with('[') && parse_subviewer_line(trimmed).is_none() {
            continue;
        }
        match parse_subviewer_line(trimmed) {
            Some((start_ms, end_ms, raw_text)) => raw.push((
                start_ms,
                end_ms,
                raw_text.replace("[br]", "\n").trim().to_string(),
            )),
            None => {
                if let Some(last) = raw.last_mut() {
                    if !last.2.is_empty() {
                        last.2.push('\n');
                    }
                    last.2.push_str(trimmed);
                }
            }
        }
    }
    let mut cues = Vec::with_capacity(raw.len());
    for (i, (start_ms, end_ms, text)) in raw.iter().enumerate() {
        let end_ms =
            end_ms.unwrap_or_else(|| raw.get(i + 1).map(|next| next.0).unwrap_or(start_ms + 2000));
        cues.push(Cue {
            start_ms: *start_ms,
            end_ms,
            text: text.clone(),
        });
    }
    Subtitle { cues, fps: None }
}

fn write_subviewer(cues: &[Cue]) -> String {
    let mut out = String::from("[SUBTITLE]\n[COLF]&HFFFFFF,[STYLE]no,[SIZE]18,[FONT]Arial\n");
    for cue in cues {
        out.push_str(&format!(
            "[{}]{}\n",
            fmt_clock(cue.start_ms, '.', true).trim_end_matches(".000"),
            cue.text.trim().replace('\n', "[br]")
        ));
    }
    out
}

/// `00:00:00 text` / `0:00:00 text` — start time only; a cue ends where
/// the next begins (last cue: start + 2 s). Lines without a time prefix
/// continue the previous cue.
fn parse_plain_txt_line(line: &str) -> Option<(i64, &str)> {
    let line = line.trim_start();
    let (token, text) = line.split_once(char::is_whitespace)?;
    if token.matches(':').count() != 2 {
        return None;
    }
    Some((parse_clock(token)?, text))
}

fn parse_plain_txt(text: &str) -> Subtitle {
    let mut raw: Vec<(i64, String)> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match parse_plain_txt_line(trimmed) {
            Some((start_ms, raw_text)) => {
                raw.push((start_ms, raw_text.trim().to_string()));
            }
            None => {
                if let Some(last) = raw.last_mut() {
                    if !last.1.is_empty() {
                        last.1.push('\n');
                    }
                    last.1.push_str(trimmed);
                }
            }
        }
    }
    let mut cues = Vec::with_capacity(raw.len());
    for (i, (start_ms, text)) in raw.iter().enumerate() {
        let end_ms = raw.get(i + 1).map(|next| next.0).unwrap_or(start_ms + 2000);
        cues.push(Cue {
            start_ms: *start_ms,
            end_ms,
            text: text.clone(),
        });
    }
    Subtitle { cues, fps: None }
}

fn write_plain_txt(cues: &[Cue]) -> String {
    let mut out = String::new();
    for cue in cues {
        let seconds = (cue.start_ms.max(0) as f64 / 1000.0).round() as i64;
        let stamp = format!(
            "{:02}:{:02}:{:02}",
            seconds / 3600,
            (seconds / 60) % 60,
            seconds % 60
        );
        let mut lines = cue.text.trim().lines();
        let first = lines.next().unwrap_or("");
        out.push_str(&format!("{stamp} {first}\n"));
        for line in lines {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn write_ssa(cues: &[Cue]) -> String {
    let mut out = String::from(
        "[Script Info]\nTitle: SubDownloader-RS\nScriptType: v4.00\n\n\
         [V4 Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, TertiaryColour, BackColour, Bold, Italic, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, AlphaLevel, Encoding\n\
         Style: Default,Arial,20,16777215,65535,16777215,-2147483640,-1,0,1,2,0,2,10,10,10,0,0\n\n\
         [Events]\n\
         Format: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
    );
    for cue in cues {
        let text = cue.text.trim().replace('\n', "\\N");
        out.push_str(&format!(
            "Dialogue: Marked=0,{},{},Default,,0,0,0,,{}\n",
            fmt_ass_time(cue.start_ms),
            fmt_ass_time(cue.end_ms),
            text
        ));
    }
    out
}

// ------------------------------------------------------------ sync / timing tools

/// A cue whose correct start time is known (e.g. matched to the audio).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPoint {
    pub cue_index: usize,
    pub correct_ms: i64,
}

impl Subtitle {
    /// Shift the whole subtitle so cue `p.cue_index` starts at
    /// `p.correct_ms`. Out-of-range index is a no-op.
    pub fn sync_one(&mut self, p: SyncPoint) {
        if let Some(cue) = self.cues.get(p.cue_index) {
            let delta = p.correct_ms - cue.start_ms;
            self.shift_ms(delta, None);
        }
    }

    /// Linear scale+shift so cues `a` and `b` start at their correct
    /// times (fixes constant drift). Errors on out-of-range indices,
    /// identical cue start times, or a non-positive scale.
    pub fn sync_two(&mut self, a: SyncPoint, b: SyncPoint) -> Result<(), String> {
        self.sync_piecewise(&[a, b])
    }

    /// Piecewise-linear retiming through `points` (sorted internally by
    /// cue start): times between points are interpolated, times outside
    /// the outermost points are extrapolated with the nearest segment's
    /// scale. One point is a plain shift; two points are [`Self::sync_two`].
    pub fn sync_piecewise(&mut self, points: &[SyncPoint]) -> Result<(), String> {
        if points.is_empty() {
            return Err("no sync points given".to_string());
        }
        let mut anchors: Vec<(i64, i64)> = Vec::with_capacity(points.len());
        for point in points {
            let cue = self
                .cues
                .get(point.cue_index)
                .ok_or_else(|| format!("sync cue index {} out of range", point.cue_index))?;
            anchors.push((cue.start_ms, point.correct_ms));
        }
        anchors.sort_by_key(|(start, _)| *start);
        anchors.dedup();
        for pair in anchors.windows(2) {
            if pair[0].0 == pair[1].0 {
                return Err("sync points have identical cue start times".to_string());
            }
            if pair[1].1 <= pair[0].1 {
                return Err("correct times must increase with cue start times".to_string());
            }
        }
        let map = |t: i64| -> i64 {
            if anchors.len() == 1 {
                return t + (anchors[0].1 - anchors[0].0);
            }
            let segment = if t <= anchors[0].0 {
                0
            } else if t >= anchors[anchors.len() - 1].0 {
                anchors.len() - 2
            } else {
                anchors
                    .windows(2)
                    .position(|w| t >= w[0].0 && t <= w[1].0)
                    .unwrap_or(anchors.len() - 2)
            };
            let (x0, y0) = anchors[segment];
            let (x1, y1) = anchors[segment + 1];
            let scale = (y1 - y0) as f64 / (x1 - x0) as f64;
            (y0 as f64 + (t - x0) as f64 * scale).round() as i64
        };
        for cue in &mut self.cues {
            cue.start_ms = map(cue.start_ms);
            cue.end_ms = map(cue.end_ms);
        }
        Ok(())
    }

    /// Stable sort cues by start time.
    pub fn sort_by_time(&mut self) {
        self.cues.sort_by_key(|c| c.start_ms);
    }

    /// Cues whose reading speed exceeds `max_cps`, with the duration they
    /// would need. Checked in stored cue order.
    pub fn scan_short_lines(&self, max_cps: f64) -> Vec<ShortLine> {
        if !max_cps.is_finite() || max_cps <= 0.0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (i, cue) in self.cues.iter().enumerate() {
            let chars = strip_formatting(&cue.text)
                .chars()
                .filter(|c| *c != '\n' && *c != '\r')
                .count();
            if chars == 0 {
                continue;
            }
            let needed_ms = (chars as f64 / max_cps * 1000.0).ceil() as i64;
            if cue.duration_ms() < needed_ms {
                out.push(ShortLine {
                    cue_index: i,
                    duration_ms: cue.duration_ms(),
                    needed_ms,
                });
            }
        }
        out
    }

    /// Extend short cues' end times towards the duration they need at
    /// `max_cps`, never closer than `gap_ms` to the next cue's start
    /// (stored order). Returns how many cues were changed.
    pub fn fix_short_lines(&mut self, max_cps: f64, gap_ms: i64) -> usize {
        let gap_ms = gap_ms.max(0);
        let short = self.scan_short_lines(max_cps);
        let mut changed = 0usize;
        for line in short {
            let i = line.cue_index;
            let desired_end = self.cues[i].start_ms + line.needed_ms;
            let cap = self
                .cues
                .get(i + 1)
                .map(|next| next.start_ms - gap_ms)
                .unwrap_or(desired_end);
            let new_end = desired_end.min(cap);
            if new_end > self.cues[i].end_ms {
                self.cues[i].end_ms = new_end;
                changed += 1;
            }
        }
        changed
    }

    /// Insert a 2-second stamp cue (e.g. translator credit) at the
    /// beginning (0–2000 ms, shifting nothing), at the end
    /// (last end + 500 … + 2500 ms), or both. An empty subtitle gets a
    /// single stamp at the beginning.
    pub fn apply_stamp(&mut self, text: &str, pos: StampPosition) {
        if self.cues.is_empty() {
            self.cues.push(Cue::new(0, 2000, text));
            return;
        }
        let last_end = self.cues.iter().map(|c| c.end_ms).max().unwrap_or(0);
        if matches!(pos, StampPosition::Beginning | StampPosition::Both) {
            self.cues.insert(0, Cue::new(0, 2000, text));
        }
        if matches!(pos, StampPosition::End | StampPosition::Both) {
            self.cues
                .push(Cue::new(last_end + 500, last_end + 2500, text));
        }
    }

    /// Summary statistics. `avg_cps` is total characters (tags excluded)
    /// over total cue duration; overlaps are counted in start-time order.
    pub fn info(&self) -> SubtitleInfo {
        if self.cues.is_empty() {
            return SubtitleInfo {
                cue_count: 0,
                first_ms: 0,
                last_ms: 0,
                span_ms: 0,
                avg_cps: 0.0,
                max_cps: 0.0,
                empty_cues: 0,
                overlaps: 0,
            };
        }
        let first_ms = self.cues.iter().map(|c| c.start_ms).min().unwrap_or(0);
        let last_ms = self.cues.iter().map(|c| c.end_ms).max().unwrap_or(0);
        let mut total_chars = 0usize;
        let mut total_duration = 0i64;
        let mut max_cps = 0.0f64;
        let mut empty_cues = 0usize;
        for cue in &self.cues {
            let plain = strip_formatting(&cue.text);
            if plain.trim().is_empty() {
                empty_cues += 1;
            }
            total_chars += plain.chars().filter(|c| *c != '\n' && *c != '\r').count();
            if cue.duration_ms() > 0 {
                total_duration += cue.duration_ms();
            }
            max_cps = max_cps.max(cue.cps());
        }
        let mut by_start: Vec<&Cue> = self.cues.iter().collect();
        by_start.sort_by_key(|c| c.start_ms);
        let overlaps = by_start
            .windows(2)
            .filter(|w| w[1].start_ms < w[0].end_ms)
            .count();
        SubtitleInfo {
            cue_count: self.cues.len(),
            first_ms,
            last_ms,
            span_ms: last_ms - first_ms,
            avg_cps: if total_duration > 0 {
                total_chars as f64 / (total_duration as f64 / 1000.0)
            } else {
                0.0
            },
            max_cps,
            empty_cues,
            overlaps,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortLine {
    pub cue_index: usize,
    pub duration_ms: i64,
    pub needed_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StampPosition {
    Beginning,
    End,
    Both,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubtitleInfo {
    pub cue_count: usize,
    pub first_ms: i64,
    pub last_ms: i64,
    pub span_ms: i64,
    pub avg_cps: f64,
    pub max_cps: f64,
    pub empty_cues: usize,
    pub overlaps: usize,
}

/// Join subtitle parts into one, sorted by start time. Each part's offset:
/// `Some(ms)` is added to all of that part's times (an absolute offset,
/// e.g. where part 2 begins in the full movie); `None` places the part so
/// its first cue starts exactly at the previous part's last cue end
/// (the first part keeps its own times).
pub fn join_subtitles(parts: &[(Subtitle, Option<i64>)]) -> Subtitle {
    let mut cues: Vec<Cue> = Vec::new();
    let mut fps: Option<f64> = None;
    let mut previous_last_end: Option<i64> = None;
    for (part, offset) in parts {
        if fps.is_none() {
            fps = part.fps;
        }
        if part.cues.is_empty() {
            continue;
        }
        let first_start = part.cues.iter().map(|c| c.start_ms).min().unwrap_or(0);
        let shift = match offset {
            Some(ms) => *ms,
            None => match previous_last_end {
                Some(last_end) => last_end - first_start,
                None => 0,
            },
        };
        let mut part_last_end = i64::MIN;
        for cue in &part.cues {
            let shifted = Cue {
                start_ms: cue.start_ms + shift,
                end_ms: cue.end_ms + shift,
                text: cue.text.clone(),
            };
            part_last_end = part_last_end.max(shifted.end_ms);
            cues.push(shifted);
        }
        previous_last_end = Some(part_last_end);
    }
    cues.sort_by_key(|c| c.start_ms);
    Subtitle { cues, fps }
}

/// Split at cue `at_cue` (clamped): first part is cues before it, second
/// part the rest. With `rezero`, the second part's times are shifted so
/// its first cue starts at 0.
pub fn split_subtitle(sub: &Subtitle, at_cue: usize, rezero: bool) -> (Subtitle, Subtitle) {
    let at = at_cue.min(sub.cues.len());
    let first = Subtitle {
        cues: sub.cues[..at].to_vec(),
        fps: sub.fps,
    };
    let mut second_cues = sub.cues[at..].to_vec();
    if rezero {
        if let Some(first_cue) = second_cues.first() {
            let shift = first_cue.start_ms;
            for cue in &mut second_cues {
                cue.start_ms -= shift;
                cue.end_ms -= shift;
            }
        }
    }
    let second = Subtitle {
        cues: second_cues,
        fps: sub.fps,
    };
    (first, second)
}

// ------------------------------------------------------------------ text repair

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepairOutcome {
    pub text: String,
    /// Human-readable repair notes with counts; empty when nothing was
    /// repaired.
    pub notes: Vec<String>,
}

/// Repair damaged subtitle text (typically SRT mangled by a bad FTP
/// transfer or editor): removes NUL/control characters (keeping `\n`/`\t`),
/// normalises CRLF/CR to LF, restores line breaks in SRT whose line
/// breaks were stripped (cue number + timestamp patterns run into the
/// previous cue's text), fixes broken timestamps (`.` instead of `,` in
/// milliseconds, missing leading zeros), and collapses 3+ blank lines.
pub fn repair_damaged_text(text: &str) -> RepairOutcome {
    let mut notes: Vec<String> = Vec::new();

    let crlf = text.matches("\r\n").count();
    let lone_cr = text.matches('\r').count() - crlf;
    let mut work = text.replace("\r\n", "\n").replace('\r', "\n");
    if crlf + lone_cr > 0 {
        notes.push(format!(
            "normalised {} CRLF/CR line ending(s) to LF",
            crlf + lone_cr
        ));
    }

    let before_len = work.chars().count();
    work.retain(|c| !c.is_control() || c == '\n' || c == '\t');
    let removed = before_len - work.chars().count();
    if removed > 0 {
        notes.push(format!("removed {removed} NUL/control character(s)"));
    }

    work = repair_srt_timestamps(&work, &mut notes);

    static BLANKS_RE: OnceLock<regex::Regex> = OnceLock::new();
    let blanks_re = BLANKS_RE.get_or_init(|| regex::Regex::new(r"\n{3,}").expect("static regex"));
    let blank_runs = blanks_re.find_iter(&work).count();
    if blank_runs > 0 {
        work = blanks_re.replace_all(&work, "\n\n").into_owned();
        notes.push(format!("collapsed {blank_runs} run(s) of 3+ blank lines"));
    }

    RepairOutcome { text: work, notes }
}

/// Rebuild SRT cue blocks around every `start --> end` timestamp range,
/// tolerating a cue number glued to the timestamp (`…text200:00:04,000`,
/// `…text2 00:00:05,000`), text glued after the end time, `.` millisecond
/// separators and missing leading zeros. Text without timestamp ranges is
/// returned unchanged.
fn repair_srt_timestamps(text: &str, notes: &mut Vec<String>) -> String {
    static RANGE_RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RANGE_RE.get_or_init(|| {
        regex::Regex::new(
            r"(?:(?P<num>\d{1,6})[ \t]+)?(?P<h1>\d{1,8}):(?P<m1>\d{1,2}):(?P<s1>\d{1,2})(?P<sep1>[,.])(?P<ms1>\d{3})[ \t]*-->[ \t]*(?P<h2>\d{1,2}):(?P<m2>\d{1,2}):(?P<s2>\d{1,2})(?P<sep2>[,.])(?P<ms2>\d{3})",
        )
        .expect("static regex")
    });
    let matches: Vec<regex::Captures> = re.captures_iter(text).collect();
    if matches.is_empty() {
        return text.to_string();
    }

    let mut restored_breaks = 0usize;
    let mut fixed_timestamps = 0usize;
    let mut out = String::new();
    let mut last_end = 0usize;

    for (idx, caps) in matches.iter().enumerate() {
        let whole = caps.get(0).expect("whole match");
        let before_raw = &text[last_end..whole.start()];
        // A trailing all-digits line in `before` is this cue's number
        // (separated by newlines, so the regex did not capture it).
        let mut before = before_raw.trim().to_string();
        let mut trailing_number: Option<String> = None;
        if let Some(last_line) = before.rsplit('\n').next().map(str::to_string) {
            let last_line = last_line.trim();
            if !last_line.is_empty() && last_line.chars().all(|c| c.is_ascii_digit()) {
                trailing_number = Some(last_line.to_string());
                let cut = before.len() - before.rsplit('\n').next().map(|l| l.len()).unwrap_or(0);
                before = before[..cut].trim_end().to_string();
            }
        }

        // Work out the cue number and normalised start hour. An hour
        // field longer than 2 digits has the cue number glued onto it
        // ("200:00:04" = cue 2 at 00:00:04).
        let h1_raw = &caps["h1"];
        let (cue_number, h1) = if let Some(num) = caps.name("num") {
            (num.as_str().to_string(), h1_raw.to_string())
        } else if h1_raw.len() > 2 {
            let split = h1_raw.len() - 2;
            (h1_raw[..split].to_string(), h1_raw[split..].to_string())
        } else if let Some(num) = trailing_number {
            (num, h1_raw.to_string())
        } else {
            ((idx + 1).to_string(), h1_raw.to_string())
        };
        let component = |name: &str| caps[name].parse::<i64>().unwrap_or(0);
        let start_ms =
            ((h1.parse::<i64>().unwrap_or(0) * 60 + component("m1")) * 60 + component("s1")) * 1000
                + component("ms1");
        let end_ms = ((component("h2") * 60 + component("m2")) * 60 + component("s2")) * 1000
            + component("ms2");
        if caps["sep1"].starts_with('.')
            || caps["sep2"].starts_with('.')
            || h1.len() < 2
            || caps["h2"].len() < 2
            || caps["m1"].len() < 2
            || caps["m2"].len() < 2
            || caps["s1"].len() < 2
            || caps["s2"].len() < 2
        {
            fixed_timestamps += 1;
        }

        // Was this block already properly separated?
        let char_before = text[..whole.start()].chars().last();
        let char_after = text[whole.end()..].chars().next();
        let glued_before = char_before.map(|c| c != '\n').unwrap_or(false);
        let glued_after = char_after.map(|c| c != '\n').unwrap_or(false);
        if glued_before || glued_after {
            restored_breaks += 1;
        }

        if idx == 0 {
            // Preamble (usually empty or a stray cue number already
            // captured above); keep real preamble text.
            let preamble = before.trim();
            if !preamble.is_empty() {
                out.push_str(preamble);
                out.push_str("\n\n");
            }
        } else {
            // `before` is the previous cue's text.
            out.push('\n');
            out.push_str(before.trim());
            out.push_str("\n\n");
        }
        out.push_str(&format!(
            "{cue_number}\n{} --> {}",
            fmt_clock(start_ms, ',', true),
            fmt_clock(end_ms, ',', true)
        ));
        last_end = whole.end();
    }
    // Final cue text.
    let tail = text[last_end..].trim();
    out.push('\n');
    out.push_str(tail);
    out.push('\n');

    if restored_breaks > 0 {
        notes.push(format!(
            "restored line breaks around {restored_breaks} cue timestamp(s)"
        ));
    }
    if fixed_timestamps > 0 {
        notes.push(format!(
            "fixed {fixed_timestamps} broken timestamp(s) (separator/leading zeros)"
        ));
    }
    out
}

// --------------------------------------------------------------------- editor

/// Undoable cue editor. Every mutating operation snapshots the previous
/// state (stack capped at 100); out-of-range indices are no-ops and do not
/// create undo entries.
#[derive(Debug, Clone)]
pub struct Editor {
    subtitle: Subtitle,
    undo_stack: Vec<Subtitle>,
    redo_stack: Vec<Subtitle>,
}

const UNDO_CAP: usize = 100;

impl Editor {
    pub fn new(subtitle: Subtitle) -> Self {
        Editor {
            subtitle,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    pub fn subtitle(&self) -> &Subtitle {
        &self.subtitle
    }

    pub fn into_subtitle(self) -> Subtitle {
        self.subtitle
    }

    fn snapshot(&mut self) {
        self.undo_stack.push(self.subtitle.clone());
        if self.undo_stack.len() > UNDO_CAP {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    pub fn edit_text(&mut self, i: usize, text: String) {
        if i >= self.subtitle.cues.len() || self.subtitle.cues[i].text == text {
            return;
        }
        self.snapshot();
        self.subtitle.cues[i].text = text;
    }

    pub fn edit_times(&mut self, i: usize, start_ms: i64, end_ms: i64) {
        if i >= self.subtitle.cues.len() {
            return;
        }
        let cue = &self.subtitle.cues[i];
        if cue.start_ms == start_ms && cue.end_ms == end_ms {
            return;
        }
        self.snapshot();
        self.subtitle.cues[i].start_ms = start_ms;
        self.subtitle.cues[i].end_ms = end_ms;
    }

    /// Insert after index `i`, or at the beginning when `i` is `None`.
    /// An out-of-range `i` appends at the end.
    pub fn insert_after(&mut self, i: Option<usize>, cue: Cue) {
        self.snapshot();
        let pos = match i {
            None => 0,
            Some(idx) => (idx + 1).min(self.subtitle.cues.len()),
        };
        self.subtitle.cues.insert(pos, cue);
    }

    pub fn delete(&mut self, i: usize) {
        if i >= self.subtitle.cues.len() {
            return;
        }
        self.snapshot();
        self.subtitle.cues.remove(i);
    }

    /// Split cue `i` at `at_ms` (must lie strictly inside the cue).
    /// The text is split at the word boundary nearest the proportional
    /// split point; a single word is split by characters.
    pub fn split(&mut self, i: usize, at_ms: i64) {
        let Some(cue) = self.subtitle.cues.get(i).cloned() else {
            return;
        };
        if at_ms <= cue.start_ms || at_ms >= cue.end_ms {
            return;
        }
        let ratio = (at_ms - cue.start_ms) as f64 / cue.duration_ms() as f64;
        let (first_text, second_text) = split_text(&cue.text, ratio);
        self.snapshot();
        self.subtitle.cues[i].end_ms = at_ms;
        self.subtitle.cues[i].text = first_text;
        self.subtitle.cues.insert(
            i + 1,
            Cue {
                start_ms: at_ms,
                end_ms: cue.end_ms,
                text: second_text,
            },
        );
    }

    /// Merge cue `i` with cue `i + 1` (texts joined with a newline).
    pub fn merge(&mut self, i: usize) {
        if i + 1 >= self.subtitle.cues.len() {
            return;
        }
        self.snapshot();
        let next = self.subtitle.cues.remove(i + 1);
        let cue = &mut self.subtitle.cues[i];
        cue.end_ms = cue.end_ms.max(next.end_ms);
        if cue.text.trim().is_empty() {
            cue.text = next.text;
        } else if !next.text.trim().is_empty() {
            cue.text = format!("{}\n{}", cue.text.trim_end(), next.text.trim_start());
        }
    }

    /// Replace all occurrences of `find` in cue texts; returns the number
    /// of replacements made. Empty `find` is a no-op.
    pub fn replace_all(&mut self, find: &str, repl: &str, case_sensitive: bool) -> usize {
        if find.is_empty() {
            return 0;
        }
        let mut count = 0usize;
        let mut new_texts: Vec<String> = Vec::with_capacity(self.subtitle.cues.len());
        for cue in &self.subtitle.cues {
            let (new_text, n) = replace_counted(&cue.text, find, repl, case_sensitive);
            count += n;
            new_texts.push(new_text);
        }
        if count == 0 {
            return 0;
        }
        self.snapshot();
        for (cue, text) in self.subtitle.cues.iter_mut().zip(new_texts) {
            cue.text = text;
        }
        count
    }

    pub fn shift_ms(&mut self, delta: i64, range: Option<(usize, usize)>) {
        if delta == 0 || self.subtitle.cues.is_empty() {
            return;
        }
        self.snapshot();
        self.subtitle.shift_ms(delta, range);
    }

    pub fn sync_one(&mut self, p: SyncPoint) {
        if p.cue_index >= self.subtitle.cues.len() {
            return;
        }
        self.snapshot();
        self.subtitle.sync_one(p);
    }

    pub fn sync_two(&mut self, a: SyncPoint, b: SyncPoint) -> Result<(), String> {
        self.sync_piecewise(&[a, b])
    }

    pub fn sync_piecewise(&mut self, points: &[SyncPoint]) -> Result<(), String> {
        let mut trial = self.subtitle.clone();
        trial.sync_piecewise(points)?;
        self.snapshot();
        self.subtitle = trial;
        Ok(())
    }

    pub fn fix_short_lines(&mut self, max_cps: f64, gap_ms: i64) -> usize {
        let mut trial = self.subtitle.clone();
        let changed = trial.fix_short_lines(max_cps, gap_ms);
        if changed > 0 {
            self.snapshot();
            self.subtitle = trial;
        }
        changed
    }

    pub fn sort_by_time(&mut self) {
        let mut trial = self.subtitle.clone();
        trial.sort_by_time();
        if trial != self.subtitle {
            self.snapshot();
            self.subtitle = trial;
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        let current = std::mem::replace(&mut self.subtitle, prev);
        self.redo_stack.push(current);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        let current = std::mem::replace(&mut self.subtitle, next);
        self.undo_stack.push(current);
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }
}

fn split_text(text: &str, ratio: f64) -> (String, String) {
    let flat = text.replace('\n', " ");
    let words: Vec<&str> = flat.split_whitespace().collect();
    if words.len() >= 2 {
        let total: usize = words.iter().map(|w| w.chars().count() + 1).sum();
        let target = (total as f64 * ratio) as usize;
        let mut acc = 0usize;
        let mut split_at = 1usize;
        let mut best = usize::MAX;
        for idx in 1..words.len() {
            acc += words[idx - 1].chars().count() + 1;
            let diff = acc.abs_diff(target);
            if diff < best {
                best = diff;
                split_at = idx;
            }
        }
        (words[..split_at].join(" "), words[split_at..].join(" "))
    } else {
        let chars: Vec<char> = flat.chars().collect();
        if chars.len() < 2 {
            return (flat, String::new());
        }
        let at = ((chars.len() as f64 * ratio).round() as usize).clamp(1, chars.len() - 1);
        (chars[..at].iter().collect(), chars[at..].iter().collect())
    }
}

fn replace_counted(text: &str, find: &str, repl: &str, case_sensitive: bool) -> (String, usize) {
    if case_sensitive {
        let count = text.matches(find).count();
        (text.replace(find, repl), count)
    } else {
        // Unicode-aware case folding can change byte lengths, so search in
        // a char-wise manner instead of lowercasing whole strings.
        let find_chars: Vec<char> = find.chars().collect();
        let text_chars: Vec<char> = text.chars().collect();
        let mut out = String::new();
        let mut count = 0usize;
        let mut i = 0usize;
        while i < text_chars.len() {
            let window = &text_chars[i..];
            if window.len() >= find_chars.len()
                && window[..find_chars.len()]
                    .iter()
                    .zip(&find_chars)
                    .all(|(a, b)| a.to_lowercase().eq(b.to_lowercase()))
            {
                out.push_str(repl);
                count += 1;
                i += find_chars.len();
            } else {
                out.push(text_chars[i]);
                i += 1;
            }
        }
        (out, count)
    }
}

// ---------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Subtitle {
        Subtitle {
            fps: Some(25.0),
            cues: vec![
                Cue::new(1000, 3000, "سلام دنیا\nاین یک زیرنویس است"),
                Cue::new(4000, 6000, "Hello, my friend!"),
            ],
        }
    }

    #[test]
    fn format_names_and_extensions() {
        assert_eq!(SubFormat::from_extension(".SRT"), Some(SubFormat::Srt));
        assert_eq!(SubFormat::from_extension("ssa"), Some(SubFormat::Ssa));
        assert_eq!(SubFormat::from_name("WebVTT"), Some(SubFormat::Vtt));
        assert_eq!(SubFormat::from_name("microdvd"), Some(SubFormat::MicroDvd));
        assert_eq!(SubFormat::from_name("dfxp"), Some(SubFormat::Ttml));
        assert_eq!(SubFormat::from_name("nope"), None);
        assert_eq!(SubFormat::MicroDvd.extension(), "sub");
        assert_eq!(SubFormat::all().len(), 11);
        for f in SubFormat::all() {
            // SubViewer shares the .sub extension; content sniffing
            // distinguishes it from MicroDVD.
            if *f != SubFormat::SubViewer {
                assert_eq!(SubFormat::from_extension(f.extension()), Some(*f));
            }
            assert!(!f.name().is_empty());
        }
    }

    #[test]
    fn round_trip_every_format_with_persian() {
        for format in SubFormat::all() {
            let original = sample();
            let rendered = original.to_format_string(*format);
            let parsed = Subtitle::parse_str(&rendered, Some(*format))
                .unwrap_or_else(|e| panic!("{format:?} reparse failed: {e}\n{rendered}"));
            // Start-only formats (SubViewer, plain TXT) derive ends from
            // the next cue's start / +2 s, so ends differ by design.
            let expected: Vec<Cue> = if matches!(format, SubFormat::SubViewer | SubFormat::PlainTxt)
            {
                vec![
                    Cue::new(1000, 4000, original.cues[0].text.clone()),
                    Cue::new(4000, 6000, original.cues[1].text.clone()),
                ]
            } else {
                original.cues.clone()
            };
            assert_eq!(parsed.cues, expected, "format {format:?}:\n{rendered}");
        }
        // MicroDVD fps survives via the {1}{1} declaration.
        let rendered = sample().to_format_string(SubFormat::MicroDvd);
        let parsed = Subtitle::parse_str(&rendered, None).unwrap();
        assert_eq!(parsed.fps, Some(25.0));
    }

    #[test]
    fn sniffing_each_format() {
        for format in SubFormat::all() {
            let rendered = sample().to_format_string(*format);
            let parsed = Subtitle::parse_str(&rendered, None)
                .unwrap_or_else(|e| panic!("sniff {format:?}: {e}"));
            assert_eq!(parsed.cues.len(), 2, "format {format:?}");
        }
    }

    #[test]
    fn srt_to_vtt_to_srt() {
        let srt = "1\n00:00:01,000 --> 00:00:03,000\n<i>سلام</i> دنیا\n\n\
                   2\n00:00:04,500 --> 00:00:06,000\nSecond line\n";
        let sub = Subtitle::parse_str(srt, None).unwrap();
        let vtt = sub.to_format_string(SubFormat::Vtt);
        assert!(vtt.starts_with("WEBVTT"));
        assert!(vtt.contains("00:00:01.000 --> 00:00:03.000"));
        let back = Subtitle::parse_str(&vtt, None).unwrap();
        assert_eq!(back.cues, sub.cues);
        let srt2 = back.to_format_string(SubFormat::Srt);
        assert_eq!(Subtitle::parse_str(&srt2, None).unwrap().cues, sub.cues);
    }

    #[test]
    fn ass_keeps_override_tags_and_converts_breaks() {
        let ass = "[Script Info]\nTitle: t\n\n[Events]\n\
                   Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
                   Dialogue: 0,0:00:01.00,0:00:03.50,Default,,0,0,0,,{\\an8}سلام, دنیا\\Nخط دوم\n";
        let sub = Subtitle::parse_str(ass, None).unwrap();
        assert_eq!(sub.cues.len(), 1);
        assert_eq!(sub.cues[0].start_ms, 1000);
        assert_eq!(sub.cues[0].end_ms, 3500);
        assert_eq!(sub.cues[0].text, "{\\an8}سلام, دنیا\nخط دوم");
        let rendered = sub.to_format_string(SubFormat::Ass);
        assert!(rendered.contains("{\\an8}سلام, دنیا\\Nخط دوم"), "{rendered}");
        assert_eq!(Subtitle::parse_str(&rendered, None).unwrap().cues, sub.cues);
    }

    #[test]
    fn vtt_skips_note_and_style_blocks() {
        let vtt = "WEBVTT - title\n\nNOTE\ncomment here\n\nSTYLE\n::cue { color: lime }\n\n\
                   cue-1\n00:01.000 --> 00:03.000 align:start\nسلام\n";
        let sub = Subtitle::parse_str(vtt, None).unwrap();
        assert_eq!(sub.cues.len(), 1);
        assert_eq!(sub.cues[0].text, "سلام");
    }

    #[test]
    fn sbv_and_microdvd_and_ttml_fixtures() {
        let sbv = "0:00:01.000,0:00:03.000\nسلام[br]دنیا\n\n0:00:04.000,0:00:05.500\nBye\n";
        let sub = Subtitle::parse_str(sbv, None).unwrap();
        assert_eq!(sub.cues[0].text, "سلام\nدنیا");
        assert_eq!(sub.cues[1].end_ms, 5500);

        let sub_dvd = "{1}{1}25.000\n{25}{75}سلام|دنیا\n{100}{125}Bye\n";
        let sub = Subtitle::parse_str(sub_dvd, None).unwrap();
        assert_eq!(sub.fps, Some(25.0));
        assert_eq!((sub.cues[0].start_ms, sub.cues[0].end_ms), (1000, 3000));
        assert_eq!(sub.cues[0].text, "سلام\nدنیا");

        // No fps declaration: default 25 fps.
        let sub = Subtitle::parse_str("{24}{48}Hi\n", Some(SubFormat::MicroDvd)).unwrap();
        assert_eq!(sub.fps, Some(DEFAULT_FPS));
        assert_eq!(DEFAULT_FPS, 25.0);
        assert_eq!(sub.cues[0].start_ms, 960);

        let ttml = r#"<?xml version="1.0"?><tt xmlns="http://www.w3.org/ns/ttml"><body><div>
            <p begin="00:00:01.000" end="00:00:03.000">سلام &amp; دنیا<br/>خط دوم</p>
            <p begin="4s" dur="1.5s">Bye</p>
            </div></body></tt>"#;
        let sub = Subtitle::parse_str(ttml, None).unwrap();
        assert_eq!(sub.cues[0].text, "سلام & دنیا\nخط دوم");
        assert_eq!((sub.cues[1].start_ms, sub.cues[1].end_ms), (4000, 5500));
    }

    #[test]
    fn decode_boms_and_legacy_codepages() {
        assert_eq!(decode_bytes(&[0xEF, 0xBB, 0xBF, b'h', b'i']), "hi");
        let utf16le: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("سلام".encode_utf16().flat_map(|u| u.to_le_bytes()))
            .collect();
        assert_eq!(decode_bytes(&utf16le), "سلام");
        let utf16be: Vec<u8> = [0xFE, 0xFF]
            .into_iter()
            .chain("سلام".encode_utf16().flat_map(|u| u.to_be_bytes()))
            .collect();
        assert_eq!(decode_bytes(&utf16be), "سلام");

        // Legacy Persian (windows-1256, Arabic-form ي/ك).
        let persian = "سلام دنيا ا\u{064a}ن \u{064a}\u{0643} زيرنويس فارسي است";
        let (bytes, _, had_errors) = encoding_rs::WINDOWS_1256.encode(persian);
        assert!(!had_errors);
        assert_eq!(decode_bytes(&bytes), persian);

        // Western European (windows-1252) stays 1252.
        let french = "café résumé naïve façade";
        let (bytes, _, _) = encoding_rs::WINDOWS_1252.encode(french);
        assert_eq!(decode_bytes(&bytes), french);

        // Garbage never panics.
        let _ = decode_bytes(&[0x80, 0x81, 0xFF, 0x00, 0xFE]);
        assert_eq!(decode_bytes(&[]), "");
    }

    #[test]
    fn detect_and_decode_via_sd_encoding() {
        // Legacy Persian (windows-1256, Arabic-form ي/ك) is detected
        // as such and opens readable.
        let persian = "سلام دنيا ا\u{064a}ن \u{064a}\u{0643} زيرنويس فارسي است و خيلي هم خوب است";
        let (bytes, _, had_errors) = encoding_rs::WINDOWS_1256.encode(persian);
        assert!(!had_errors);
        let detection = detect_encoding(&bytes);
        assert_eq!(detection.encoding, "windows-1256", "{detection:?}");
        assert!(detection.confidence >= 60, "{detection:?}");
        assert_eq!(decode_subtitle_bytes(&bytes), persian);
        assert_eq!(decode_bytes(&bytes), persian);

        // A full windows-1256 SRT parses with readable cue text.
        let srt = format!(
            "1\n00:00:01,000 --> 00:00:03,000\n{persian}\n\n2\n00:00:04,000 --> 00:00:05,000\n{persian}\n"
        );
        let (srt_bytes, _, _) = encoding_rs::WINDOWS_1256.encode(&srt);
        let sub = Subtitle::parse(&srt_bytes, Some(SubFormat::Srt)).unwrap();
        assert_eq!(sub.cues.len(), 2);
        assert_eq!(sub.cues[0].text, persian);

        // Mojibake: UTF-8 Persian mis-decoded as windows-1252 and
        // re-saved as UTF-8 comes back as the original text.
        let original = "سلام دنیا این یک زیرنویس فارسی است";
        let mojibake = encoding_rs::WINDOWS_1252
            .decode(original.as_bytes())
            .0
            .into_owned();
        assert_ne!(mojibake, original);
        assert_eq!(decode_bytes(mojibake.as_bytes()), original);

        // UTF-8 / ASCII detection is reported, not guessed legacy.
        assert_eq!(detect_encoding("سلام".as_bytes()).encoding, "utf-8");
        assert_eq!(decode_bytes(b"plain ascii"), "plain ascii");
    }

    #[test]
    fn shift_scale_and_fps_convert() {
        let mut sub = sample();
        sub.shift_ms(500, None);
        assert_eq!(sub.cues[0].start_ms, 1500);
        sub.shift_ms(-200, Some((1, 1)));
        assert_eq!(sub.cues[0].start_ms, 1500);
        assert_eq!(sub.cues[1].start_ms, 4300);
        sub.shift_ms(-100_000, Some((0, 0)));
        assert_eq!(sub.cues[0].start_ms, 0);

        let mut sub = Subtitle {
            cues: vec![Cue::new(23976, 47952, "x")],
            fps: Some(25.0),
        };
        sub.fps_convert(25.0, 23.976);
        assert_eq!(sub.cues[0].start_ms, 25000);
        assert_eq!(sub.cues[0].end_ms, 50000);
        assert_eq!(sub.fps, Some(23.976));

        let mut sub = sample();
        sub.scale(2.0);
        assert_eq!(sub.cues[1].end_ms, 12000);
        sub.scale(0.0); // ignored
        assert_eq!(sub.cues[1].end_ms, 12000);
    }

    #[test]
    fn validate_overlaps_cps_and_bad_times() {
        let sub = Subtitle {
            fps: None,
            cues: vec![
                Cue::new(1000, 3000, "fine"),
                Cue::new(2500, 3500, "overlaps previous"),
                Cue::new(4000, 4000, "zero duration"),
                Cue::new(
                    5000,
                    5500,
                    "this is far too much text to read in half a second",
                ),
                Cue::new(6000, 7000, "   "),
            ],
        };
        let issues = sub.validate();
        let at = |i: usize| {
            issues
                .iter()
                .filter(|v| v.cue_index == i)
                .map(|v| v.message.as_str())
                .collect::<Vec<_>>()
                .join(" | ")
        };
        assert_eq!(at(0), "");
        assert!(at(1).contains("overlaps"), "{}", at(1));
        assert!(at(2).contains("not after"), "{}", at(2));
        assert!(at(3).contains("chars/sec"), "{}", at(3));
        assert!(at(4).contains("empty"), "{}", at(4));
        assert!(sample().validate().is_empty());
    }

    #[test]
    fn cps_excludes_tags() {
        let cue = Cue::new(0, 2000, "<i>1234567890</i>");
        assert_eq!(cue.duration_ms(), 2000);
        assert!((cue.cps() - 5.0).abs() < 1e-9);
        assert_eq!(
            strip_formatting("{\\an8}<font color=\"red\">سلام</font>\\Nدنیا"),
            "سلام\nدنیا"
        );
        let mut sub = sample();
        sub.cues[0].text = "<b>سلام</b>".into();
        sub.strip_tags();
        assert_eq!(sub.cues[0].text, "سلام");
    }

    #[test]
    fn writer_sorts_clamps_and_fixes_end() {
        let sub = Subtitle {
            fps: None,
            cues: vec![Cue::new(5000, 4000, "second"), Cue::new(-100, 900, "first")],
        };
        let srt = sub.to_format_string(SubFormat::Srt);
        let parsed = Subtitle::parse_str(&srt, None).unwrap();
        assert_eq!(parsed.cues[0].text, "first");
        assert_eq!(parsed.cues[0].start_ms, 0);
        assert_eq!(parsed.cues[1].end_ms, 5500);
    }

    #[test]
    fn editor_operations_and_undo_redo() {
        let mut ed = Editor::new(sample());
        assert!(!ed.can_undo());
        ed.edit_text(0, "متن تازه".into());
        ed.edit_times(0, 1100, 3100);
        ed.insert_after(Some(0), Cue::new(3200, 3800, "inserted"));
        assert_eq!(ed.subtitle().cues.len(), 3);
        ed.insert_after(None, Cue::new(0, 500, "head"));
        assert_eq!(ed.subtitle().cues[0].text, "head");
        ed.delete(0);
        assert_eq!(ed.subtitle().cues.len(), 3);
        // Out of range: no-ops, no undo entries.
        let before = ed.subtitle().clone();
        ed.delete(99);
        ed.edit_text(99, "x".into());
        assert_eq!(ed.subtitle(), &before);

        assert!(ed.undo()); // undelete
        assert_eq!(ed.subtitle().cues.len(), 4);
        assert!(ed.can_redo());
        assert!(ed.redo());
        assert_eq!(ed.subtitle().cues.len(), 3);
        while ed.undo() {}
        assert_eq!(ed.subtitle(), &sample());
        assert!(!ed.undo());
    }

    #[test]
    fn editor_split_merge_replace_shift() {
        let mut ed = Editor::new(Subtitle {
            fps: None,
            cues: vec![
                Cue::new(0, 4000, "one two three four"),
                Cue::new(4000, 6000, "Hello hello HELLO"),
            ],
        });
        ed.split(0, 2000);
        assert_eq!(ed.subtitle().cues.len(), 3);
        assert_eq!(ed.subtitle().cues[0].text, "one two");
        assert_eq!(ed.subtitle().cues[1].text, "three four");
        assert_eq!(
            (ed.subtitle().cues[1].start_ms, ed.subtitle().cues[1].end_ms),
            (2000, 4000)
        );
        ed.split(0, 999_999); // outside: no-op
        assert_eq!(ed.subtitle().cues.len(), 3);

        ed.merge(0);
        assert_eq!(ed.subtitle().cues.len(), 2);
        assert_eq!(ed.subtitle().cues[0].text, "one two\nthree four");
        assert_eq!(ed.subtitle().cues[0].end_ms, 4000);

        assert_eq!(ed.replace_all("hello", "سلام", false), 3);
        assert_eq!(ed.subtitle().cues[1].text, "سلام سلام سلام");
        assert_eq!(ed.replace_all("missing", "x", true), 0);
        assert_eq!(ed.replace_all("", "x", true), 0);

        ed.shift_ms(250, Some((1, 1)));
        assert_eq!(ed.subtitle().cues[1].start_ms, 4250);
        assert!(ed.undo());
        assert_eq!(ed.subtitle().cues[1].start_ms, 4000);
    }

    #[test]
    fn save_and_load_via_path() {
        let dir = std::env::temp_dir().join(format!("sd-subtitle-test-{}", std::process::id()));
        let path = dir.join("movie.fa.srt");
        sample().save_to(&path, SubFormat::Srt).unwrap();
        let loaded = Subtitle::from_path(&path).unwrap();
        assert_eq!(loaded.cues, sample().cues);
        // Mislabelled extension falls back to sniffing.
        let wrong = dir.join("movie.sub");
        std::fs::copy(&path, &wrong).unwrap();
        assert_eq!(Subtitle::from_path(&wrong).unwrap().cues, sample().cues);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_errors_and_empty() {
        assert_eq!(Subtitle::parse_str("  \n", None).unwrap().cues.len(), 0);
        assert!(Subtitle::parse_str("just some prose\nmore prose", None).is_err());
        assert!(Subtitle::parse(b"no timings here", Some(SubFormat::Srt)).is_err());
    }

    #[test]
    fn new_format_names() {
        assert_eq!(SubFormat::from_extension("ssa"), Some(SubFormat::Ssa));
        assert_eq!(SubFormat::from_extension("mpl2"), Some(SubFormat::Mpl2));
        assert_eq!(SubFormat::from_extension("jss"), Some(SubFormat::Jacosub));
        assert_eq!(SubFormat::from_extension("txt"), Some(SubFormat::PlainTxt));
        assert_eq!(SubFormat::from_extension("sub"), Some(SubFormat::MicroDvd));
        assert_eq!(SubFormat::from_name("jacosub"), Some(SubFormat::Jacosub));
        assert_eq!(
            SubFormat::from_name("subviewer"),
            Some(SubFormat::SubViewer)
        );
        assert_eq!(SubFormat::from_name("plain"), Some(SubFormat::PlainTxt));
        assert_eq!(SubFormat::Ssa.extension(), "ssa");
        assert_eq!(SubFormat::Mpl2.extension(), "mpl2");
        assert_eq!(SubFormat::Jacosub.extension(), "jss");
        assert_eq!(SubFormat::SubViewer.extension(), "sub");
        assert_eq!(SubFormat::PlainTxt.extension(), "txt");
    }

    #[test]
    fn mpl2_jacosub_subviewer_plain_fixtures() {
        let mpl2 = "[10][30]سلام|دنیا\n[40][60]Bye\n";
        let sub = Subtitle::parse_str(mpl2, None).unwrap();
        assert_eq!((sub.cues[0].start_ms, sub.cues[0].end_ms), (1000, 3000));
        assert_eq!(sub.cues[0].text, "سلام\nدنیا");

        let jaco = "# directive\n@ another\n00:00:01.00,00:00:03.00 سلام دنیا\n00:00:04.00,00:00:06.00 Bye\n";
        let sub = Subtitle::parse_str(jaco, None).unwrap();
        assert_eq!(sub.cues.len(), 2);
        assert_eq!(sub.cues[0].text, "سلام دنیا");

        let viewer = "[SUBTITLE]\n[COLF]&HFFFFFF,[STYLE]no\n[00:00:01]سلام\n[00:00:04]Bye\n";
        let sub = Subtitle::parse_str(viewer, None).unwrap();
        assert_eq!(sub.cues.len(), 2);
        assert_eq!((sub.cues[0].start_ms, sub.cues[0].end_ms), (1000, 4000));
        assert_eq!(sub.cues[1].end_ms, 6000);

        let plain = "00:00:01 سلام دنیا\n0:00:04 Bye\n";
        let sub = Subtitle::parse_str(plain, None).unwrap();
        assert_eq!((sub.cues[0].start_ms, sub.cues[0].end_ms), (1000, 4000));
        assert_eq!(sub.cues[1].text, "Bye");
        assert_eq!(sub.cues[1].end_ms, 6000);
    }

    #[test]
    fn ssa_round_trip_and_fewer_fields() {
        let rendered = sample().to_format_string(SubFormat::Ssa);
        assert!(rendered.contains("ScriptType: v4.00\n"), "{rendered}");
        let parsed = Subtitle::parse_str(&rendered, None).unwrap();
        assert_eq!(parsed.cues, sample().cues);

        // Dialogue with fewer fields than the Format line declares.
        let ssa = "[Script Info]\nScriptType: v4.00\n\n[Events]\n\
                   Format: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
                   Dialogue: Marked=0,0:00:01.00,0:00:03.00,Default,سلام دنیا\n\
                   Dialogue: 0:00:04.00,0:00:06.00,Bye, friend\n";
        let sub = Subtitle::parse_str(ssa, Some(SubFormat::Ssa)).unwrap();
        assert_eq!(sub.cues.len(), 2);
        assert_eq!(sub.cues[0].text, "سلام دنیا");
        assert_eq!(sub.cues[1].text, "Bye, friend");
    }

    #[test]
    fn two_point_sync_math() {
        // Subtitle runs 1% fast plus 500 ms offset: cue at 10000 should
        // be 10500, cue at 110000 should be 111500 (scale 1.01).
        let mut sub = Subtitle {
            fps: None,
            cues: vec![
                Cue::new(0, 1000, "a"),
                Cue::new(10000, 12000, "b"),
                Cue::new(60000, 62000, "c"),
                Cue::new(110000, 112000, "d"),
            ],
        };
        sub.sync_two(
            SyncPoint {
                cue_index: 1,
                correct_ms: 10500,
            },
            SyncPoint {
                cue_index: 3,
                correct_ms: 111500,
            },
        )
        .unwrap();
        assert_eq!(sub.cues[1].start_ms, 10500);
        assert_eq!(sub.cues[3].start_ms, 111500);
        // Midpoint interpolates linearly: 60000 -> 10500 + 50000*1.01.
        assert_eq!(sub.cues[2].start_ms, 61000);
        // Extrapolation before the first point uses the same scale.
        assert_eq!(sub.cues[0].start_ms, 400);
        assert_eq!(sub.cues[0].end_ms, 1410);

        // Errors leave the subtitle untouched via Editor, and sync_one shifts.
        let mut ed = Editor::new(sub.clone());
        assert!(ed
            .sync_two(
                SyncPoint {
                    cue_index: 0,
                    correct_ms: 0
                },
                SyncPoint {
                    cue_index: 99,
                    correct_ms: 1000
                },
            )
            .is_err());
        assert_eq!(ed.subtitle(), &sub);
        ed.sync_one(SyncPoint {
            cue_index: 0,
            correct_ms: 1400,
        });
        assert_eq!(ed.subtitle().cues[0].start_ms, 1400);
        assert!(ed.undo());
        assert_eq!(ed.subtitle(), &sub);
    }

    #[test]
    fn piecewise_sync_three_points() {
        let mut sub = Subtitle {
            fps: None,
            cues: vec![
                Cue::new(0, 1000, "a"),
                Cue::new(10000, 11000, "b"),
                Cue::new(20000, 21000, "c"),
                Cue::new(30000, 31000, "d"),
                Cue::new(40000, 41000, "e"),
            ],
        };
        // Segment 1: 0->0, 10000->11000 (scale 1.1).
        // Segment 2: 20000->20000, 30000->29000 (scale 0.9) via points
        // at cues 2 and 3; cue 4 extrapolates segment 2.
        sub.sync_piecewise(&[
            SyncPoint {
                cue_index: 3,
                correct_ms: 29000,
            },
            SyncPoint {
                cue_index: 0,
                correct_ms: 0,
            },
            SyncPoint {
                cue_index: 1,
                correct_ms: 11000,
            },
            SyncPoint {
                cue_index: 2,
                correct_ms: 20000,
            },
        ])
        .unwrap();
        assert_eq!(sub.cues[0].start_ms, 0);
        assert_eq!(sub.cues[1].start_ms, 11000);
        assert_eq!(sub.cues[2].start_ms, 20000);
        assert_eq!(sub.cues[3].start_ms, 29000);
        assert_eq!(sub.cues[4].start_ms, 38000);
        assert!(sub.sync_piecewise(&[]).is_err());
        // One point = shift.
        let mut sub2 = sample();
        sub2.sync_piecewise(&[SyncPoint {
            cue_index: 0,
            correct_ms: 3000,
        }])
        .unwrap();
        assert_eq!(sub2.cues[0].start_ms, 3000);
    }

    #[test]
    fn join_and_split_subtitles() {
        let part1 = Subtitle {
            fps: None,
            cues: vec![Cue::new(1000, 3000, "one"), Cue::new(4000, 6000, "two")],
        };
        let part2 = Subtitle {
            fps: None,
            cues: vec![Cue::new(500, 2000, "three"), Cue::new(3000, 5000, "four")],
        };
        // None: part2 first cue starts at part1's last end (6000).
        let joined = join_subtitles(&[(part1.clone(), None), (part2.clone(), None)]);
        assert_eq!(joined.cues.len(), 4);
        assert_eq!(joined.cues[2].text, "three");
        assert_eq!(joined.cues[2].start_ms, 6000);
        assert_eq!(joined.cues[3].start_ms, 8500);
        // Some(ms): absolute offset added to the part's times.
        let joined = join_subtitles(&[(part1.clone(), None), (part2.clone(), Some(3_600_000))]);
        assert_eq!(joined.cues[2].start_ms, 3_600_500);

        let (first, second) = split_subtitle(&joined, 2, true);
        assert_eq!(first.cues.len(), 2);
        assert_eq!(second.cues.len(), 2);
        assert_eq!(second.cues[0].start_ms, 0);
        assert_eq!(second.cues[1].start_ms, 2500);
        let (_, second) = split_subtitle(&joined, 2, false);
        assert_eq!(second.cues[0].start_ms, 3_600_500);
        let (first, second) = split_subtitle(&joined, 99, true);
        assert_eq!(first.cues.len(), 4);
        assert!(second.cues.is_empty());
    }

    #[test]
    fn repair_stripped_crlf_srt() {
        let valid = "1\n00:00:01,000 --> 00:00:03,000\nسلام دنیا\n\n\
                     2\n00:00:04,000 --> 00:00:06,000\nHello my friend\n\n\
                     3\n00:00:07,000 --> 00:00:09,000\nخداحافظ\n";
        let damaged = valid.replace('\n', "");
        let outcome = repair_damaged_text(&damaged);
        assert!(!outcome.notes.is_empty(), "expected repair notes");
        let parsed = Subtitle::parse_str(&outcome.text, Some(SubFormat::Srt))
            .unwrap_or_else(|e| panic!("repaired text did not parse: {e}\n{}", outcome.text));
        let original = Subtitle::parse_str(valid, None).unwrap();
        assert_eq!(parsed.cues, original.cues);
    }

    #[test]
    fn repair_other_damage() {
        // NUL/control chars, CRLF, '.' millis, missing leading zero,
        // excessive blank lines, space-separated run-together cue.
        let damaged = "1\r\n0:00:01.000 --> 0:00:03.000\r\nسلام\u{0} دنیا\u{7}\r\n\r\n\r\n\r\n\
                       2\n00:00:04,000 --> 00:00:06,000\nHello2 00:00:07,000 --> 00:00:09,000\nBye\n";
        let outcome = repair_damaged_text(damaged);
        let parsed = Subtitle::parse_str(&outcome.text, Some(SubFormat::Srt))
            .unwrap_or_else(|e| panic!("{e}\n{}", outcome.text));
        assert_eq!(parsed.cues.len(), 3);
        assert_eq!(parsed.cues[0].text, "سلام دنیا");
        assert_eq!(parsed.cues[0].start_ms, 1000);
        assert_eq!(parsed.cues[1].text, "Hello");
        assert_eq!(parsed.cues[2].text, "Bye");
        assert!(outcome.notes.len() >= 3, "{:?}", outcome.notes);

        // Clean text: no notes, parses to the same cues.
        let clean = sample().to_format_string(SubFormat::Srt);
        let outcome = repair_damaged_text(&clean);
        assert!(outcome.notes.is_empty(), "{:?}", outcome.notes);
        assert_eq!(
            Subtitle::parse_str(&outcome.text, None).unwrap().cues,
            sample().cues
        );
    }

    #[test]
    fn short_line_scan_and_fix() {
        let mut sub = Subtitle {
            fps: None,
            cues: vec![
                Cue::new(0, 500, "12345678901234567890"), // 20 chars, needs 1000ms @20cps
                Cue::new(1200, 3000, "next cue here"),
                Cue::new(4000, 4500, "1234567890123456789012345678901234567890"), // needs 2000ms
            ],
        };
        let short = sub.scan_short_lines(20.0);
        assert_eq!(short.len(), 2);
        assert_eq!(short[0].cue_index, 0);
        assert_eq!(short[0].needed_ms, 1000);
        assert_eq!(short[1].needed_ms, 2000);
        // Cue 0 capped by next start - gap (1200-100=1100, desired 1000 fits).
        // Cue 2 is last: extends fully.
        let changed = sub.fix_short_lines(20.0, 100);
        assert_eq!(changed, 2);
        assert_eq!(sub.cues[0].end_ms, 1000);
        assert_eq!(sub.cues[2].end_ms, 6000);

        // Cap actually binds when the next cue is close.
        let mut sub = Subtitle {
            fps: None,
            cues: vec![
                Cue::new(0, 500, "12345678901234567890"),
                Cue::new(800, 2000, "next"),
            ],
        };
        let mut ed = Editor::new(sub.clone());
        assert_eq!(ed.fix_short_lines(20.0, 100), 1);
        assert_eq!(ed.subtitle().cues[0].end_ms, 700);
        assert!(ed.undo());
        assert_eq!(ed.subtitle(), &sub);
        sub.fix_short_lines(0.0, 100); // invalid max_cps: no-op
        assert_eq!(sub.cues[0].end_ms, 500);
    }

    #[test]
    fn sort_stamp_and_info() {
        let mut sub = Subtitle {
            fps: None,
            cues: vec![
                Cue::new(4000, 6000, "second"),
                Cue::new(1000, 4500, "first overlaps"),
                Cue::new(7000, 8000, "  "),
            ],
        };
        let info = sub.info();
        assert_eq!(info.cue_count, 3);
        assert_eq!(info.first_ms, 1000);
        assert_eq!(info.last_ms, 8000);
        assert_eq!(info.span_ms, 7000);
        assert_eq!(info.empty_cues, 1);
        assert_eq!(info.overlaps, 1);
        assert!(info.max_cps > 0.0 && info.avg_cps > 0.0);

        let mut ed = Editor::new(sub.clone());
        ed.sort_by_time();
        assert_eq!(ed.subtitle().cues[0].text, "first overlaps");
        assert!(ed.undo());
        assert_eq!(ed.subtitle(), &sub);
        sub.sort_by_time();
        assert_eq!(sub.cues[0].start_ms, 1000);

        let mut stamped = sample();
        stamped.apply_stamp("ترجمه: حسن", StampPosition::Both);
        assert_eq!(stamped.cues.len(), 4);
        assert_eq!(
            (stamped.cues[0].start_ms, stamped.cues[0].end_ms),
            (0, 2000)
        );
        assert_eq!(stamped.cues[0].text, "ترجمه: حسن");
        let last = stamped.cues.last().unwrap();
        assert_eq!((last.start_ms, last.end_ms), (6500, 8500));

        let mut end_only = sample();
        end_only.apply_stamp("credit", StampPosition::End);
        assert_eq!(end_only.cues.len(), 3);
        assert_eq!(end_only.cues[0].text, sample().cues[0].text);

        let mut empty = Subtitle::default();
        empty.apply_stamp("credit", StampPosition::Both);
        assert_eq!(empty.cues.len(), 1);
        assert_eq!(empty.info().cue_count, 1);
        assert_eq!(Subtitle::default().info().span_ms, 0);
    }
}
