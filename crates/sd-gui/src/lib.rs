//! egui desktop GUI. All scanning/searching/downloading/translating runs on
//! background threads and reports back over a channel, so the window never
//! freezes. Pages: Main (search/download), Settings (general, sites,
//! providers, network/proxy, translation, encoding), Translate/Convert,
//! Subtitle Editor,
//! Encoding Converter. An
//! always-visible status bar + log panel stay on screen on every page.
//!
//! RTL note: subtitle text is always stored and edited in logical order.
//! Read-only preview cells apply a simple visual-order reversal for
//! RTL-dominant text; editable fields show the real string (egui has no
//! bidi shaping), which is a known limitation noted in About.

mod i18n;

use i18n::tr;
use sd_core::{
    language_by_code, AppConfig, OverwritePolicy, ProxyConfig, ProxyKind, ProxyMode, RenamePolicy,
    SiteDefinition, SubtitleCandidate, VideoFile, LANGUAGES,
};
use sd_engine::{MatchConfidence, ProgressEvent, VideoSearchResult};
use sd_subtitle::{Cue, Editor, StampPosition, SubFormat, Subtitle, SyncPoint};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

// ---------------------------------------------------------------- helpers

/// Format milliseconds as `mm:ss.mmm` (minutes may exceed 59).
fn format_time_ms(ms: i64) -> String {
    let sign = if ms < 0 { "-" } else { "" };
    let ms = ms.abs();
    format!(
        "{sign}{:02}:{:02}.{:03}",
        ms / 60_000,
        (ms % 60_000) / 1000,
        ms % 1000
    )
}

/// Parse `mm:ss.mmm`, `hh:mm:ss.mmm`, `mm:ss,mmm` or plain seconds.
fn parse_time_input(text: &str) -> Option<i64> {
    let t = text.trim().replace(',', ".");
    if t.is_empty() {
        return None;
    }
    let parts: Vec<&str> = t.split(':').collect();
    let (hours, minutes, seconds) = match parts.as_slice() {
        [s] => (0i64, 0i64, s.parse::<f64>().ok()?),
        [m, s] => (0, m.parse::<i64>().ok()?, s.parse::<f64>().ok()?),
        [h, m, s] => (
            h.parse::<i64>().ok()?,
            m.parse::<i64>().ok()?,
            s.parse::<f64>().ok()?,
        ),
        _ => return None,
    };
    if hours < 0 || minutes < 0 || seconds < 0.0 || minutes >= 60 && parts.len() == 3 {
        return None;
    }
    Some(hours * 3_600_000 + minutes * 60_000 + (seconds * 1000.0).round() as i64)
}

/// Parse glossary editor text: one `find = replace` per line. Blank lines
/// and lines without `=` are ignored; whitespace around parts is trimmed.
fn parse_glossary(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let (find, replace) = line.split_once('=')?;
            let find = find.trim();
            if find.is_empty() {
                return None;
            }
            Some((find.to_string(), replace.trim().to_string()))
        })
        .collect()
}

fn format_glossary(glossary: &[(String, String)]) -> String {
    glossary
        .iter()
        .map(|(f, r)| format!("{f} = {r}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// True when the text is dominated by RTL-script letters (Arabic/Hebrew).
fn rtl_dominant(text: &str) -> bool {
    let (mut rtl, mut ltr) = (0usize, 0usize);
    for c in text.chars() {
        match c as u32 {
            0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF => rtl += 1,
            _ if c.is_alphabetic() => ltr += 1,
            _ => {}
        }
    }
    rtl > 0 && rtl >= ltr
}

/// Simple visual-order rendering for read-only preview cells only: reverse
/// each line of RTL-dominant text. Never used for stored/edited text.
fn visual_rtl(text: &str) -> String {
    if !rtl_dominant(text) {
        return text.to_string();
    }
    text.lines()
        .map(|line| line.chars().rev().collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn language_label(code: &str) -> String {
    if code == "auto" {
        return "Auto-detect".to_string();
    }
    match language_by_code(code) {
        Some(l) => format!("{} ({})", l.name, l.code),
        None => code.to_string(),
    }
}

/// Searchable language combo box. `filter` is the caller's search buffer.
fn language_combo(
    ui: &mut egui::Ui,
    id: &str,
    current: &mut String,
    filter: &mut String,
    include_auto: bool,
) {
    egui::ComboBox::from_id_salt(id)
        .selected_text(language_label(current))
        .width(220.0)
        .show_ui(ui, |ui| {
            ui.text_edit_singleline(filter);
            let f = filter.to_ascii_lowercase();
            egui::ScrollArea::vertical()
                .max_height(240.0)
                .show(ui, |ui| {
                    if include_auto && (f.is_empty() || "auto".contains(&f)) {
                        ui.selectable_value(current, "auto".to_string(), "Auto-detect");
                    }
                    for lang in LANGUAGES {
                        if !f.is_empty()
                            && !lang.name.to_ascii_lowercase().contains(&f)
                            && !lang.code.contains(&f)
                            && !lang.native.contains(&f)
                        {
                            continue;
                        }
                        ui.selectable_value(
                            current,
                            lang.code.to_string(),
                            format!("{} ({})", lang.name, lang.code),
                        );
                    }
                });
        });
}

/// One selectable encoding, flattened from `sd_encoding::EncodingInfo`
/// (cached once at startup; the list is static).
#[derive(Debug, Clone)]
struct EncChoice {
    name: String,
    codepage: Option<u32>,
    can_encode: bool,
}

impl EncChoice {
    fn label(&self) -> String {
        match self.codepage {
            Some(cp) => format!("{} ({cp})", self.name),
            None => self.name.clone(),
        }
    }
}

fn load_encodings() -> Vec<EncChoice> {
    sd_encoding::all_encodings()
        .into_iter()
        .map(|e| EncChoice {
            name: e.name,
            codepage: e.codepage,
            can_encode: e.can_encode,
        })
        .collect()
}

/// "windows-1256 (1256)"-style label for an encoding name.
fn encoding_label(encodings: &[EncChoice], name: &str) -> String {
    encodings
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(name))
        .map(|e| e.label())
        .unwrap_or_else(|| name.to_string())
}

/// Canonical encoding name (aliases resolved), lower-cased as fallback.
fn canonical_encoding(name: &str) -> String {
    sd_encoding::encoding_by_name(name)
        .map(|e| e.name.to_ascii_lowercase())
        .unwrap_or_else(|| name.trim().to_ascii_lowercase())
}

/// Searchable encoding combo box. `filter` is the caller's search buffer;
/// `only_can_encode` hides decode-only encodings (for target pickers).
fn encoding_combo(
    ui: &mut egui::Ui,
    id: &str,
    encodings: &[EncChoice],
    current: &mut String,
    filter: &mut String,
    only_can_encode: bool,
) {
    egui::ComboBox::from_id_salt(id)
        .selected_text(encoding_label(encodings, current))
        .width(230.0)
        .show_ui(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(filter)
                    .hint_text("filter: name or codepage…")
                    .desired_width(210.0),
            );
            let f = filter.trim().to_ascii_lowercase();
            egui::ScrollArea::vertical()
                .max_height(260.0)
                .show(ui, |ui| {
                    for enc in encodings {
                        if only_can_encode && !enc.can_encode {
                            continue;
                        }
                        if !f.is_empty()
                            && !enc.name.to_ascii_lowercase().contains(&f)
                            && !enc
                                .codepage
                                .map(|cp| cp.to_string().contains(&f))
                                .unwrap_or(false)
                        {
                            continue;
                        }
                        ui.selectable_value(current, enc.name.clone(), enc.label());
                    }
                });
        });
}

/// Detection-confidence colour: green ≥ 85, amber ≥ threshold, red below.
fn detection_color(confidence: u8, threshold: u8) -> egui::Color32 {
    if confidence < threshold {
        egui::Color32::from_rgb(210, 80, 60)
    } else if confidence >= 85 {
        egui::Color32::from_rgb(50, 170, 80)
    } else {
        egui::Color32::from_rgb(220, 160, 40)
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Extensions the Encoding Converter collects from folders / drag & drop:
/// subtitle formats plus plain-text-ish files.
const ENCODING_EXTENSIONS: &[&str] = &[
    "srt", "vtt", "ass", "ssa", "sbv", "sub", "ttml", "dfxp", "mpl2", "jss", "txt", "html", "htm",
    "xml",
];

fn has_encoding_extension(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| ENCODING_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Visual-order rendering line by line: only RTL-dominant lines are
/// reversed, so timestamps/numbers in a preview stay readable.
fn visual_rtl_lines(text: &str) -> String {
    text.lines()
        .map(|line| {
            if rtl_dominant(line) {
                line.chars().rev().collect::<String>()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// First ~3 lines of a preview, each truncated for table display.
fn preview_snippet(text: &str) -> String {
    text.lines()
        .take(3)
        .map(|line| {
            let line = line.trim_end();
            if line.chars().count() > 64 {
                format!("{}…", line.chars().take(64).collect::<String>())
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Read up to `cap` bytes of a file (detection/preview sample).
fn read_sample(path: &std::path::Path, cap: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    file.by_ref().take(cap as u64).read_to_end(&mut buf)?;
    Ok(buf)
}

/// Read a subtitle file, detect its encoding from the raw bytes, then
/// parse it (extension hint first, content sniffing as fallback — same
/// behaviour as `Subtitle::from_path`). Returns (subtitle, encoding,
/// confidence %).
fn read_subtitle_detecting(path: &std::path::Path) -> Result<(Subtitle, String, u8), String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let detection = sd_encoding::detect(&bytes);
    let hint = path
        .extension()
        .and_then(|e| e.to_str())
        .and_then(SubFormat::from_extension);
    let sub = match Subtitle::parse(&bytes, hint) {
        Ok(sub) => sub,
        Err(first) => Subtitle::parse(&bytes, None).map_err(|_| first)?,
    };
    Ok((sub, detection.encoding, detection.confidence))
}

/// Collect subtitle/text files from a folder (optionally recursively).
fn collect_encoding_files(dir: &std::path::Path, recursive: bool, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if recursive {
                collect_encoding_files(&path, recursive, out);
            }
        } else if has_encoding_extension(&path) {
            out.push(path);
        }
    }
}

/// Short proxy summary for the status bar / log. Never contains the
/// password: `Direct`, `Proxy: system`, or
/// `Proxy: socks5 127.0.0.1:1080`.
fn proxy_status_label(proxy: &ProxyConfig) -> String {
    match proxy.mode {
        ProxyMode::None => "Direct".to_string(),
        ProxyMode::System => "Proxy: system".to_string(),
        ProxyMode::Manual => {
            let host = proxy.host.trim();
            let host = if host.contains(':') && !host.starts_with('[') {
                format!("[{host}]")
            } else {
                host.to_string()
            };
            if host.is_empty() {
                format!("Proxy: {} (not configured)", proxy.kind.scheme())
            } else {
                format!("Proxy: {} {host}:{}", proxy.kind.scheme(), proxy.port)
            }
        }
    }
}

fn confidence_color(conf: MatchConfidence) -> egui::Color32 {
    match conf {
        MatchConfidence::ExactHash => egui::Color32::from_rgb(50, 170, 80),
        MatchConfidence::Strong => egui::Color32::from_rgb(90, 150, 220),
        MatchConfidence::Weak => egui::Color32::from_rgb(200, 140, 50),
    }
}

fn subtitle_file_filter() -> rfd::FileDialog {
    rfd::FileDialog::new().add_filter(
        "Subtitles",
        &["srt", "vtt", "ass", "ssa", "sbv", "sub", "ttml", "dfxp"],
    )
}

fn clone_subtitle(sub: &Subtitle) -> Subtitle {
    Subtitle {
        cues: sub
            .cues
            .iter()
            .map(|c| Cue {
                start_ms: c.start_ms,
                end_ms: c.end_ms,
                text: c.text.clone(),
            })
            .collect(),
        fps: sub.fps,
    }
}

// ------------------------------------------------------------------- state

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Main,
    Settings,
    Translate,
    Editor,
    Encoding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsSection {
    General,
    Sites,
    Providers,
    Network,
    Translation,
    Encoding,
    About,
}

#[derive(Debug, Clone, PartialEq)]
enum Activity {
    Idle,
    Scanning,
    Searching,
    Downloading,
    Uploading,
    Translating,
    Converting,
}

impl Activity {
    fn label(&self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Scanning => "Scanning",
            Self::Searching => "Searching",
            Self::Downloading => "Downloading",
            Self::Uploading => "Uploading",
            Self::Translating => "Translating",
            Self::Converting => "Converting encoding",
        }
    }
}

enum WorkerMessage {
    Progress(ProgressEvent),
    Scanned(Vec<VideoFile>),
    SearchDone {
        results: Vec<VideoSearchResult>,
        find_best: bool,
    },
    DownloadDone {
        downloaded: usize,
        failed: usize,
    },
    DownloadForTranslateDone {
        path: Option<PathBuf>,
        source: String,
        target: String,
        error: Option<String>,
    },
    UploadDone(Result<String, String>),
    SiteTestDone(String),
    TranslateProgress {
        done: usize,
        total: usize,
    },
    TranslateDone(Result<TranslateOk, TranslateErr>),
    EncodingProgress {
        done: usize,
        total: usize,
        current: String,
    },
    EncodingRowDone {
        path: PathBuf,
        status: String,
        backup: Option<(PathBuf, PathBuf)>,
        /// True when the file itself was rewritten (re-detect it).
        in_place: bool,
    },
    EncodingBatchDone {
        converted: usize,
        skipped: usize,
        failed: usize,
    },
    VideoInfoDone(VideoInfoData),
    ProxyTestDone(Result<String, String>),
    ProxyDetectDone(sd_net::ProxyDetection),
    SubdlTestDone(Result<String, String>),
    UpdateDone(Result<(String, String, bool), String>),
    Log(String),
}

struct TranslateOk {
    texts: Vec<String>,
    chars_used: usize,
    from_cache: String,
    provider: String,
}

struct TranslateErr {
    message: String,
    partial: Vec<Option<String>>,
}

struct VideoInfoData {
    path: PathBuf,
    size_bytes: u64,
    moviehash: Option<String>,
    duration_secs: Option<f64>,
    fps: Option<f64>,
    width: Option<u32>,
    height: Option<u32>,
    source: String,
    /// Parsed title/year/S-E + release tags, composed on the UI thread.
    parsed: String,
}

struct VideoRow {
    video: VideoFile,
    candidates: Vec<SubtitleCandidate>,
    errors: Vec<String>,
    searched: bool,
    /// (language, confidence label, score) of the auto-picked best match.
    best_summary: Vec<(String, String, f64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortMode {
    BestMatch,
    Language,
    Provider,
    Downloads,
}

/// Line-ending choice (mirrors `sd_encoding::LineEndings`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EncLineEndings {
    Keep,
    Crlf,
    Lf,
}

impl EncLineEndings {
    fn to_sd(self) -> sd_encoding::LineEndings {
        match self {
            Self::Keep => sd_encoding::LineEndings::Keep,
            Self::Crlf => sd_encoding::LineEndings::Crlf,
            Self::Lf => sd_encoding::LineEndings::Lf,
        }
    }
}

/// Unmappable-character choice (mirrors `sd_encoding::UnmappablePolicy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EncUnmappable {
    ReplaceQuestion,
    HtmlEntity,
    Skip,
}

impl EncUnmappable {
    fn to_sd(self) -> sd_encoding::UnmappablePolicy {
        match self {
            Self::ReplaceQuestion => sd_encoding::UnmappablePolicy::ReplaceQuestion,
            Self::HtmlEntity => sd_encoding::UnmappablePolicy::HtmlEntity,
            Self::Skip => sd_encoding::UnmappablePolicy::Skip,
        }
    }
}

/// Where converted files go (config `encoding_output_mode` strings).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EncOutputMode {
    InPlaceBackup,
    Suffix,
    OutputFolder,
}

impl EncOutputMode {
    fn from_config(s: &str) -> Self {
        match s {
            "suffix" => Self::Suffix,
            "output_folder" => Self::OutputFolder,
            _ => Self::InPlaceBackup,
        }
    }
}

/// One file in the Encoding Converter table.
struct EncodingRow {
    path: PathBuf,
    size: u64,
    detected: String,
    confidence: u8,
    mojibake: bool,
    reason: String,
    alternatives: String,
    /// Chosen source encoding (starts as the detected one; user-overridable).
    source: String,
    source_filter: String,
    preview: String,
    status: String,
    needs_confirmation: bool,
}

impl EncodingRow {
    fn from_path(path: PathBuf) -> Result<Self, String> {
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let sample = read_sample(&path, 1024 * 1024)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        let detection = sd_encoding::detect(&sample);
        let preview = preview_snippet(&sd_encoding::preview(&sample, &detection.encoding, 300));
        let alternatives = detection
            .alternatives
            .iter()
            .map(|(name, conf)| format!("{name} ({conf}%)"))
            .collect::<Vec<_>>()
            .join(", ");
        Ok(Self {
            path,
            size,
            source: detection.encoding.clone(),
            detected: detection.encoding,
            confidence: detection.confidence,
            mojibake: detection.mojibake,
            reason: detection.reason,
            alternatives,
            source_filter: String::new(),
            preview,
            status: String::new(),
            needs_confirmation: false,
        })
    }

    /// Re-run detection + preview (after undo-restore or source change).
    fn refresh(&mut self, reset_source: bool) {
        if let Ok(sample) = read_sample(&self.path, 1024 * 1024) {
            self.size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            if reset_source {
                let detection = sd_encoding::detect(&sample);
                self.alternatives = detection
                    .alternatives
                    .iter()
                    .map(|(name, conf)| format!("{name} ({conf}%)"))
                    .collect::<Vec<_>>()
                    .join(", ");
                self.detected = detection.encoding;
                self.confidence = detection.confidence;
                self.mojibake = detection.mojibake;
                self.reason = detection.reason;
                self.source = self.detected.clone();
            }
            self.preview = preview_snippet(&sd_encoding::preview(&sample, &self.source, 300));
        }
    }
}

struct EncodingState {
    rows: Vec<EncodingRow>,
    recursive: bool,
    target: String,
    target_filter: String,
    bom: bool,
    line_endings: EncLineEndings,
    unmappable: EncUnmappable,
    output_mode: EncOutputMode,
    suffix: String,
    output_folder: Option<PathBuf>,
    skip_already_target: bool,
    summary: String,
    converting: bool,
    progress: (usize, usize),
    /// (original, .bak) pairs from the last in-place batch, for Undo.
    last_batch_backups: Vec<(PathBuf, PathBuf)>,
}

/// One conversion job, run on the worker thread.
struct EncodingJob {
    path: PathBuf,
    source: String,
    detected: String,
    confidence: u8,
    mojibake: bool,
    force: bool,
}

/// Options shared by a conversion batch.
#[derive(Clone)]
struct EncodingJobOptions {
    target: String,
    bom: bool,
    line_endings: EncLineEndings,
    unmappable: EncUnmappable,
    output_mode: EncOutputMode,
    suffix: String,
    output_folder: Option<PathBuf>,
    skip_already_target: bool,
    backup: bool,
    threshold: u8,
}

enum EncodingOutcome {
    Converted,
    Skipped,
    Failed,
}

/// Convert one file. Returns (status line, backup pair, outcome).
fn run_encoding_job(
    job: &EncodingJob,
    opts: &EncodingJobOptions,
) -> (String, Option<(PathBuf, PathBuf)>, EncodingOutcome) {
    let failed = |msg: String| (format!("failed: {msg}"), None, EncodingOutcome::Failed);
    // Low-confidence detections are never converted silently; an explicit
    // source override counts as the user's confirmation.
    if !job.force
        && job.confidence < opts.threshold
        && canonical_encoding(&job.source) == canonical_encoding(&job.detected)
    {
        return (
            format!("low confidence ({}%) — needs confirmation", job.confidence),
            None,
            EncodingOutcome::Skipped,
        );
    }
    if opts.skip_already_target
        && !job.mojibake
        && canonical_encoding(&job.detected) == canonical_encoding(&opts.target)
        && canonical_encoding(&job.source) == canonical_encoding(&opts.target)
    {
        return (
            format!("skipped — already {}", opts.target),
            None,
            EncodingOutcome::Skipped,
        );
    }
    let bytes = match std::fs::read(&job.path) {
        Ok(b) => b,
        Err(e) => return failed(format!("could not read file: {e}")),
    };
    let convert_options = sd_encoding::ConvertOptions {
        bom: opts.bom,
        line_endings: opts.line_endings.to_sd(),
        unmappable: opts.unmappable.to_sd(),
    };
    // Mojibake (double-encoded) files go through auto-detection so the
    // double encoding is undone, unless the user picked a source manually.
    let source_arg: Option<&str> =
        if job.mojibake && canonical_encoding(&job.source) == canonical_encoding(&job.detected) {
            None
        } else {
            Some(job.source.as_str())
        };
    let conversion =
        match sd_encoding::convert_bytes(&bytes, source_arg, &opts.target, &convert_options) {
            Ok(c) => c,
            Err(e) => return failed(e),
        };
    // Decide the output path.
    let mut backup: Option<(PathBuf, PathBuf)> = None;
    let out_path = match opts.output_mode {
        EncOutputMode::InPlaceBackup => {
            if opts.backup {
                let bak = PathBuf::from(format!("{}.bak", job.path.display()));
                if let Err(e) = std::fs::copy(&job.path, &bak) {
                    return failed(format!("could not write backup {}: {e}", bak.display()));
                }
                backup = Some((job.path.clone(), bak));
            }
            job.path.clone()
        }
        EncOutputMode::Suffix => {
            let suffix = if opts.suffix.trim().is_empty() {
                ".utf8"
            } else {
                opts.suffix.trim()
            };
            let stem = job
                .path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "subtitle".into());
            let name = match job.path.extension().and_then(|e| e.to_str()) {
                Some(ext) => format!("{stem}{suffix}.{ext}"),
                None => format!("{stem}{suffix}"),
            };
            match job.path.parent() {
                Some(parent) => parent.join(name),
                None => PathBuf::from(name),
            }
        }
        EncOutputMode::OutputFolder => {
            let Some(folder) = &opts.output_folder else {
                return failed("no output folder chosen".into());
            };
            if let Err(e) = std::fs::create_dir_all(folder) {
                return failed(format!("could not create {}: {e}", folder.display()));
            }
            let name = job
                .path
                .file_name()
                .map(|n| n.to_os_string())
                .unwrap_or_else(|| "subtitle".into());
            folder.join(name)
        }
    };
    if let Err(e) = std::fs::write(&out_path, &conversion.bytes) {
        return failed(format!("could not write {}: {e}", out_path.display()));
    }
    let mut status = "converted ✓".to_string();
    if job.mojibake {
        status.push_str(" (double-encoding fixed)");
    }
    if conversion.loss_count > 0 {
        status.push_str(&format!(" — loss {} char(s)", conversion.loss_count));
    }
    if out_path != job.path {
        status.push_str(&format!(" → {}", out_path.display()));
    }
    (status, backup, EncodingOutcome::Converted)
}

struct TranslateState {
    path: Option<PathBuf>,
    /// (encoding name, confidence %) detected when the file was opened.
    detected_encoding: Option<(String, u8)>,
    subtitle: Option<Subtitle>,
    source: String,
    target: String,
    provider: String,
    source_filter: String,
    target_filter: String,
    /// Per-cue translation; None = not (yet) translated.
    translated: Vec<Option<String>>,
    progress: (usize, usize),
    running: bool,
    cancel: Arc<AtomicBool>,
    note: String,
    error: String,
    save_format: SubFormat,
    convert_format: SubFormat,
    shift_input: String,
    fps_from: String,
    fps_to: String,
    strip_tags: bool,
}

struct EditorState {
    editor: Option<Editor>,
    path: Option<PathBuf>,
    /// (encoding name, confidence %) detected when the file was opened.
    detected_encoding: Option<(String, u8)>,
    /// Encoding used when saving (defaults to config `encoding_target`).
    save_encoding: String,
    save_encoding_filter: String,
    dirty: bool,
    selected: Option<usize>,
    start_bufs: Vec<String>,
    end_bufs: Vec<String>,
    text_bufs: Vec<String>,
    save_format: SubFormat,
    shift_input: String,
    find_input: String,
    replace_input: String,
    case_sensitive: bool,
    issues: Vec<(usize, String)>,
    pending_scroll: Option<usize>,
    sync_open: bool,
    /// Reference points: (cue # input 1-based, correct time input).
    sync_points: Vec<(String, String)>,
    shift_seconds_input: String,
    fps_from_input: String,
    fps_to_input: String,
    short_lines: Vec<(usize, i64, i64)>,
    short_cps_input: String,
    split_cue_input: String,
    split_rezero: bool,
    join_offset_input: String,
}

impl EditorState {
    fn new() -> Self {
        Self {
            editor: None,
            path: None,
            detected_encoding: None,
            save_encoding: "utf-8".into(),
            save_encoding_filter: String::new(),
            dirty: false,
            selected: None,
            start_bufs: Vec::new(),
            end_bufs: Vec::new(),
            text_bufs: Vec::new(),
            save_format: SubFormat::Srt,
            shift_input: "0".into(),
            find_input: String::new(),
            replace_input: String::new(),
            case_sensitive: false,
            issues: Vec::new(),
            pending_scroll: None,
            sync_open: std::env::var("SUBDOWNLOADER_SYNC").as_deref() == Ok("1"),
            sync_points: vec![(String::new(), String::new())],
            shift_seconds_input: "0".into(),
            fps_from_input: "23.976".into(),
            fps_to_input: "25".into(),
            short_lines: Vec::new(),
            short_cps_input: "20".into(),
            split_cue_input: String::new(),
            split_rezero: true,
            join_offset_input: String::new(),
        }
    }

    fn rebuild_buffers(&mut self) {
        self.start_bufs.clear();
        self.end_bufs.clear();
        self.text_bufs.clear();
        if let Some(editor) = &self.editor {
            for cue in &editor.subtitle().cues {
                self.start_bufs.push(format_time_ms(cue.start_ms));
                self.end_bufs.push(format_time_ms(cue.end_ms));
                self.text_bufs.push(cue.text.clone());
            }
        }
    }

    fn cue_count(&self) -> usize {
        self.editor
            .as_ref()
            .map(|e| e.subtitle().cues.len())
            .unwrap_or(0)
    }
}

/// An action waiting on the unsaved-changes confirmation dialog.
enum PendingAction {
    OpenEditorPath(PathBuf),
    OpenEditorLoaded,
    GoToPage(Page),
}

pub struct SubDownloaderApp {
    config: AppConfig,
    page: Page,
    settings_section: SettingsSection,
    rows: Vec<VideoRow>,
    selected: HashSet<(usize, usize)>, // (row, candidate)
    language_filter: String,
    settings_language_filter: String,
    settings_source_filter: String,
    settings_target_filter: String,
    api_key_input: String,
    subdl_key_input: String,
    show_subdl_key: bool,
    subdl_test_running: bool,
    subdl_test_result: String,
    subdl_test_ok: bool,
    proxy_url_input: String,
    proxy_url_error: String,
    proxy_show_password: bool,
    proxy_test_running: bool,
    proxy_test_result: String,
    proxy_test_ok: bool,
    proxy_detect_running: bool,
    username_input: String,
    password_input: String, // session only, never persisted
    mymemory_email_input: String,
    libre_key_input: String,
    glossary_text: String,
    example_url_input: String,
    show_about: bool,
    activity: Activity,
    current_file: String,
    last_action: String,
    log: Vec<String>,
    tx: Sender<WorkerMessage>,
    rx: Receiver<WorkerMessage>,
    busy: bool,
    sort_mode: SortMode,
    site_form: SiteDefinition,
    site_tv_template_input: String,
    site_movie_template_input: String,
    editing_site: Option<usize>,
    site_delay_input: String,
    test_query: String,
    test_output: String,
    translate: TranslateState,
    editor_state: EditorState,
    encoding: EncodingState,
    /// Cached `sd_encoding::all_encodings()` for the combo boxes.
    encodings: Vec<EncChoice>,
    settings_encoding_filter: String,
    pending_action: Option<PendingAction>,
    pending_loaded: Option<(Subtitle, Option<PathBuf>)>,
    short_cps_settings_input: String,
    /// (repaired text, notes) waiting for confirmation.
    repair_pending: Option<(String, Vec<String>)>,
    video_info: Option<VideoInfoData>,
    video_info_loading: bool,
    update_status: String,
    update_checking: bool,
}

impl Default for SubDownloaderApp {
    fn default() -> Self {
        Self::new(AppConfig::load())
    }
}

impl SubDownloaderApp {
    pub fn new(config: AppConfig) -> Self {
        let (tx, rx) = channel();
        let api_key_input = config.opensubtitles_api_key.clone().unwrap_or_default();
        let subdl_key_input = config.subdl_api_key.clone();
        let initial_proxy_status = proxy_status_label(&config.proxy);
        let username_input = config.opensubtitles_username.clone().unwrap_or_default();
        let mymemory_email_input = config.mymemory_email.clone().unwrap_or_default();
        let libre_key_input = config.libretranslate_api_key.clone().unwrap_or_default();
        let glossary_text = format_glossary(&config.glossary);
        let short_cps_initial = config.short_line_max_cps;
        let translate = TranslateState {
            path: None,
            detected_encoding: None,
            subtitle: None,
            source: if config.translate_source.is_empty() {
                "en".into()
            } else {
                config.translate_source.clone()
            },
            target: if config.translate_target.is_empty() {
                "fa".into()
            } else {
                config.translate_target.clone()
            },
            provider: if config.translation_provider.is_empty() {
                "mymemory".into()
            } else {
                config.translation_provider.clone()
            },
            source_filter: String::new(),
            target_filter: String::new(),
            translated: Vec::new(),
            progress: (0, 0),
            running: false,
            cancel: Arc::new(AtomicBool::new(false)),
            note: String::new(),
            error: String::new(),
            save_format: SubFormat::Srt,
            convert_format: SubFormat::Srt,
            shift_input: "0".into(),
            fps_from: "23.976".into(),
            fps_to: "25".into(),
            strip_tags: false,
        };
        // Encoding Converter defaults come from config.
        let encoding = EncodingState {
            rows: Vec::new(),
            recursive: config.recursive,
            target: if config.encoding_target.trim().is_empty() {
                "utf-8".into()
            } else {
                config.encoding_target.clone()
            },
            target_filter: String::new(),
            bom: config.encoding_bom,
            line_endings: EncLineEndings::Keep,
            unmappable: EncUnmappable::ReplaceQuestion,
            output_mode: EncOutputMode::from_config(&config.encoding_output_mode),
            suffix: ".utf8".into(),
            output_folder: None,
            skip_already_target: true,
            summary: String::new(),
            converting: false,
            progress: (0, 0),
            last_batch_backups: Vec::new(),
        };
        // SUBDOWNLOADER_VIEW selects the initial page (screenshots/smoke):
        // settings | sites | providers | network | translate | editor |
        // encoding | main.
        let view = std::env::var("SUBDOWNLOADER_VIEW").unwrap_or_default();
        let (page, settings_section) = match view.as_str() {
            "settings" => (Page::Settings, SettingsSection::General),
            "sites" => (Page::Settings, SettingsSection::Sites),
            "providers" | "settings-providers" => (Page::Settings, SettingsSection::Providers),
            "network" | "settings-network" | "proxy" => (Page::Settings, SettingsSection::Network),
            "translate" => (Page::Translate, SettingsSection::General),
            "editor" => (Page::Editor, SettingsSection::General),
            "encoding" => (Page::Encoding, SettingsSection::General),
            "settings-encoding" => (Page::Settings, SettingsSection::Encoding),
            _ => (Page::Main, SettingsSection::General),
        };
        let mut app = Self {
            config,
            page,
            settings_section,
            rows: Vec::new(),
            selected: HashSet::new(),
            language_filter: String::new(),
            settings_language_filter: String::new(),
            settings_source_filter: String::new(),
            settings_target_filter: String::new(),
            api_key_input,
            subdl_key_input,
            show_subdl_key: false,
            subdl_test_running: false,
            subdl_test_result: String::new(),
            subdl_test_ok: false,
            proxy_url_input: String::new(),
            proxy_url_error: String::new(),
            proxy_show_password: false,
            proxy_test_running: false,
            proxy_test_result: String::new(),
            proxy_test_ok: false,
            proxy_detect_running: false,
            username_input,
            password_input: String::new(),
            mymemory_email_input,
            libre_key_input,
            glossary_text,
            example_url_input: String::new(),
            show_about: false,
            activity: Activity::Idle,
            current_file: String::new(),
            last_action: "Ready — add files or a folder, or drag & drop".into(),
            log: vec!["SubDownloader-RS ready".into(), initial_proxy_status],
            tx,
            rx,
            busy: false,
            sort_mode: SortMode::BestMatch,
            site_form: SiteDefinition::default(),
            site_tv_template_input: String::new(),
            site_movie_template_input: String::new(),
            editing_site: None,
            site_delay_input: "1000".into(),
            test_query: "Inception 2010".into(),
            test_output: String::new(),
            translate,
            editor_state: EditorState::new(),
            encoding,
            encodings: load_encodings(),
            settings_encoding_filter: String::new(),
            pending_action: None,
            pending_loaded: None,
            short_cps_settings_input: format!("{short_cps_initial}"),
            repair_pending: None,
            video_info: None,
            video_info_loading: false,
            update_status: String::new(),
            update_checking: false,
        };
        app.editor_state.short_cps_input = format!("{}", app.config.short_line_max_cps);
        if !app.config.encoding_target.trim().is_empty() {
            app.editor_state.save_encoding = app.config.encoding_target.clone();
        }
        // Optional pre-opened folder (used by smoke tests / file managers).
        // On the Encoding page it preloads converter rows instead.
        if let Ok(dir) = std::env::var("SUBDOWNLOADER_OPEN_DIR") {
            if !dir.is_empty() {
                if app.page == Page::Encoding {
                    app.add_encoding_paths(vec![PathBuf::from(dir)]);
                } else {
                    app.add_paths(vec![PathBuf::from(dir)]);
                }
            }
        }
        // Sample subtitle preload for editor/translate screenshots.
        if matches!(app.page, Page::Editor | Page::Translate) {
            if let Ok(sample) = std::env::var("SUBDOWNLOADER_SAMPLE_SUB") {
                if !sample.is_empty() {
                    let path = PathBuf::from(sample);
                    match app.page {
                        Page::Editor => app.load_editor_path(path),
                        _ => app.load_translate_path(path, None, None),
                    }
                }
            }
        }
        // Encoding-page sample preload for screenshots/smoke:
        // SUBDOWNLOADER_ENCODING_SAMPLES = ';'-separated files and/or
        // folders; falls back to SUBDOWNLOADER_SAMPLE_SUB (single file).
        if app.page == Page::Encoding {
            let samples = std::env::var("SUBDOWNLOADER_ENCODING_SAMPLES")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    std::env::var("SUBDOWNLOADER_SAMPLE_SUB")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                });
            if let Some(samples) = samples {
                let paths: Vec<PathBuf> = samples
                    .split(';')
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .collect();
                app.add_encoding_paths(paths);
            }
        }
        app
    }

    fn log(&mut self, line: String) {
        self.last_action = line.clone();
        self.log.push(line);
        if self.log.len() > 500 {
            self.log.drain(0..100);
        }
    }

    fn sync_config_from_inputs(&mut self) {
        let opt = |s: &str| {
            let s = s.trim();
            if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            }
        };
        self.config.opensubtitles_api_key = opt(&self.api_key_input);
        self.config.opensubtitles_username = opt(&self.username_input);
        self.config.mymemory_email = opt(&self.mymemory_email_input);
        self.config.libretranslate_api_key = opt(&self.libre_key_input);
        self.config.subdl_api_key = self.subdl_key_input.trim().to_string();
        self.config.glossary = parse_glossary(&self.glossary_text);
        if let Ok(cps) = self.short_cps_settings_input.trim().parse::<f64>() {
            if cps > 0.0 {
                self.config.short_line_max_cps = cps;
            }
        }
        // Password deliberately not copied into config.
    }

    fn save_config(&mut self) {
        self.sync_config_from_inputs();
        match self.config.save() {
            Ok(()) => self.log("Settings saved".into()),
            Err(e) => self.log(format!("Could not save settings: {e}")),
        }
    }

    fn login(&self) -> Option<(String, String)> {
        if !self.username_input.trim().is_empty() && !self.password_input.is_empty() {
            Some((self.username_input.clone(), self.password_input.clone()))
        } else {
            None
        }
    }

    // ------------------------------------------------------ background ops

    fn add_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() || self.busy {
            return;
        }
        self.busy = true;
        self.activity = Activity::Scanning;
        let recursive = self.config.recursive;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(WorkerMessage::Progress(ProgressEvent::Scanning {
                inputs: paths.len(),
            }));
            let videos = sd_scan::scan_paths(&paths, recursive);
            let _ = tx.send(WorkerMessage::Scanned(videos));
        });
    }

    /// Search the given rows (all when `only_row` is None). With
    /// `find_best`, the best candidate per preferred language is
    /// auto-selected afterwards (and downloaded if configured).
    fn search_rows(&mut self, only_row: Option<usize>, find_best: bool) {
        if self.rows.is_empty() || self.busy {
            return;
        }
        self.sync_config_from_inputs();
        self.busy = true;
        self.activity = Activity::Searching;
        if find_best {
            self.log(match only_row {
                Some(i) => format!(
                    "Find Best Match: searching for {} …",
                    self.rows[i].video.file_name()
                ),
                None => "Find Best for All: searching …".into(),
            });
        }
        let config = self.config.clone();
        let videos: Vec<VideoFile> = match only_row {
            Some(i) => vec![self.rows[i].video.clone()],
            None => self.rows.iter().map(|r| r.video.clone()).collect(),
        };
        let login = self.login();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let (registry, login_error) = match sd_engine::default_registry_with_login(
                &config,
                login.as_ref().map(|(u, p)| (u.as_str(), p.as_str())),
            ) {
                Ok(pair) => pair,
                Err(e) => {
                    let _ = tx.send(WorkerMessage::Log(format!("{e}")));
                    let _ = tx.send(WorkerMessage::SearchDone {
                        results: Vec::new(),
                        find_best,
                    });
                    return;
                }
            };
            if let Some(err) = login_error {
                let _ = tx.send(WorkerMessage::Log(format!(
                    "OpenSubtitles login failed (API-key quota applies): {err}"
                )));
            }
            let progress_tx = tx.clone();
            let progress = move |event: ProgressEvent| {
                let _ = progress_tx.send(WorkerMessage::Progress(event));
            };
            let results: Vec<VideoSearchResult> = videos
                .iter()
                .map(|v| sd_engine::search_video(&registry, &config, v, &progress))
                .collect();
            let _ = tx.send(WorkerMessage::SearchDone { results, find_best });
        });
    }

    fn download(&mut self, best_only: bool) {
        if self.busy {
            return;
        }
        self.sync_config_from_inputs();
        let mut jobs: Vec<(VideoFile, SubtitleCandidate)> = Vec::new();
        for (row_idx, row) in self.rows.iter().enumerate() {
            if best_only {
                for cand in sd_engine::best_per_language(&row.candidates, &self.config.languages) {
                    jobs.push((row.video.clone(), cand.clone()));
                }
            } else {
                for (cand_idx, cand) in row.candidates.iter().enumerate() {
                    if self.selected.contains(&(row_idx, cand_idx)) {
                        jobs.push((row.video.clone(), cand.clone()));
                    }
                }
            }
        }
        if jobs.is_empty() {
            self.log(if best_only {
                "Nothing to download — search first".into()
            } else {
                "Nothing selected — tick candidates or use Download Best".into()
            });
            return;
        }
        self.busy = true;
        self.activity = Activity::Downloading;
        let config = self.config.clone();
        let login = self.login();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let (registry, _login_error) = match sd_engine::default_registry_with_login(
                &config,
                login.as_ref().map(|(u, p)| (u.as_str(), p.as_str())),
            ) {
                Ok(pair) => pair,
                Err(e) => {
                    let _ = tx.send(WorkerMessage::Log(format!("{e}")));
                    let _ = tx.send(WorkerMessage::DownloadDone {
                        downloaded: 0,
                        failed: jobs.len(),
                    });
                    return;
                }
            };
            let progress_tx = tx.clone();
            let progress = move |event: ProgressEvent| {
                let _ = progress_tx.send(WorkerMessage::Progress(event));
            };
            let (mut downloaded, mut failed) = (0usize, 0usize);
            for (video, candidate) in &jobs {
                match sd_engine::download_candidate(&registry, &config, video, candidate, &progress)
                {
                    Ok(Some(_)) => downloaded += 1,
                    Ok(None) => {}
                    Err(e) => {
                        failed += 1;
                        let _ = tx.send(WorkerMessage::Log(format!(
                            "Download failed for {}: {e}",
                            video.file_name()
                        )));
                    }
                }
            }
            let _ = tx.send(WorkerMessage::DownloadDone { downloaded, failed });
        });
    }

    /// Download one candidate, then open it on the Translate page with
    /// target = the preferred language that had no candidate.
    fn download_for_translate(&mut self, row_idx: usize, cand_idx: usize, target: String) {
        if self.busy {
            return;
        }
        let Some(row) = self.rows.get(row_idx) else {
            return;
        };
        let Some(cand) = row.candidates.get(cand_idx) else {
            return;
        };
        let video = row.video.clone();
        let candidate = cand.clone();
        let source = candidate.language.clone();
        self.log(format!(
            "Download + Translate: fetching {} subtitle for {}, will translate to {}",
            source,
            video.file_name(),
            target
        ));
        self.sync_config_from_inputs();
        self.busy = true;
        self.activity = Activity::Downloading;
        let config = self.config.clone();
        let login = self.login();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let (registry, _login_error) = match sd_engine::default_registry_with_login(
                &config,
                login.as_ref().map(|(u, p)| (u.as_str(), p.as_str())),
            ) {
                Ok(pair) => pair,
                Err(e) => {
                    let _ = tx.send(WorkerMessage::DownloadForTranslateDone {
                        path: None,
                        source,
                        target,
                        error: Some(e.to_string()),
                    });
                    return;
                }
            };
            let progress_tx = tx.clone();
            let progress = move |event: ProgressEvent| {
                let _ = progress_tx.send(WorkerMessage::Progress(event));
            };
            let (path, error) = match sd_engine::download_candidate(
                &registry, &config, &video, &candidate, &progress,
            ) {
                Ok(p) => (p, None),
                Err(e) => (None, Some(e.to_string())),
            };
            let _ = tx.send(WorkerMessage::DownloadForTranslateDone {
                path,
                source,
                target,
                error,
            });
        });
    }

    fn upload_paired(&mut self) {
        if self.busy {
            return;
        }
        let Some(row) = self
            .rows
            .iter()
            .find(|r| !r.video.existing_subtitles.is_empty())
        else {
            self.log(
                "No paired local subtitle to upload (add a video that already has one)".into(),
            );
            return;
        };
        let video_path = row.video.path.clone();
        let subtitle_path = row.video.existing_subtitles[0].clone();
        let language = self
            .config
            .languages
            .first()
            .cloned()
            .unwrap_or_else(|| "en".into());
        self.busy = true;
        self.activity = Activity::Uploading;
        self.sync_config_from_inputs();
        let config = self.config.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let registry = match sd_engine::default_registry(&config) {
                Ok(registry) => registry,
                Err(e) => {
                    let _ = tx.send(WorkerMessage::UploadDone(Err(e.to_string())));
                    return;
                }
            };
            let result = sd_engine::upload_subtitle(
                &registry,
                "thesubdb",
                &video_path,
                &subtitle_path,
                &language,
            )
            .map_err(|e| e.to_string());
            let _ = tx.send(WorkerMessage::UploadDone(result));
        });
    }

    fn test_site(&mut self, def: SiteDefinition) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.activity = Activity::Searching;
        self.test_output = format!("Testing {} …", def.name);
        let sample = self.test_query.clone();
        let languages = self.config.languages.clone();
        let proxy = self.config.proxy.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let provider = match sd_scraper::SiteProvider::new(def.clone(), &proxy) {
                Ok(provider) => provider,
                Err(e) => {
                    let _ = tx.send(WorkerMessage::SiteTestDone(format!(
                        "{}: test failed: {e}",
                        def.name
                    )));
                    return;
                }
            };
            let (title, year) = match sample.rsplit_once(' ') {
                Some((t, y)) if y.parse::<u32>().is_ok() => (t.to_string(), y.parse::<u32>().ok()),
                _ => (sample.clone(), None),
            };
            let query = sd_providers::SearchQuery {
                title,
                year,
                languages,
                ..Default::default()
            };
            let output = match provider.search_site(&query) {
                Ok(cands) if cands.is_empty() => format!(
                    "{}: search ran but parsed 0 rows. Check selectors/template or the site needs JS/login.",
                    def.name
                ),
                Ok(cands) => {
                    let mut s = format!("{}: {} candidate(s)\n", def.name, cands.len());
                    for c in cands.iter().take(10) {
                        s.push_str(&format!(
                            "[{}] {} -> {}\n",
                            c.language,
                            c.release,
                            c.download_url.as_deref().unwrap_or("")
                        ));
                    }
                    s
                }
                Err(e) => format!("{}: test failed: {e}", def.name),
            };
            let _ = tx.send(WorkerMessage::SiteTestDone(output));
        });
    }

    fn start_translation(&mut self) {
        if self.translate.running || self.busy {
            return;
        }
        let Some(texts) = self
            .translate
            .subtitle
            .as_ref()
            .map(|sub| sub.cues.iter().map(|c| c.text.clone()).collect::<Vec<_>>())
        else {
            self.log("Open a subtitle file before translating".into());
            return;
        };
        if self.translate.provider != "libretranslate" && self.translate.source == "auto" {
            self.translate.source = "en".into();
            self.log("MyMemory needs an explicit source language — using English".into());
        }
        self.sync_config_from_inputs();
        let source = self.translate.source.clone();
        let target = self.translate.target.clone();
        let provider_id = self.translate.provider.clone();
        let email = self.config.mymemory_email.clone();
        let endpoint = self.config.libretranslate_endpoint.clone();
        let api_key = self.config.libretranslate_api_key.clone();
        let proxy = self.config.proxy.clone();
        let glossary = self.config.glossary.clone();
        let cache_dir =
            AppConfig::config_path().and_then(|p| p.parent().map(|d| d.join("translate-cache")));
        let cancel = Arc::new(AtomicBool::new(false));
        self.translate.cancel = cancel.clone();
        self.translate.running = true;
        self.translate.error.clear();
        self.translate.note.clear();
        self.translate.progress = (0, texts.len());
        self.busy = true;
        self.activity = Activity::Translating;
        self.log(format!(
            "Translating {} cue(s) {} -> {} via {} …",
            texts.len(),
            source,
            target,
            provider_id
        ));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let provider: Box<dyn sd_translate::TranslationProvider> =
                if provider_id == "libretranslate" {
                    Box::new(sd_translate::LibreTranslateProvider::new(
                        endpoint, api_key, proxy,
                    ))
                } else {
                    Box::new(sd_translate::MyMemoryProvider::new(email, proxy))
                };
            let opts = sd_translate::TranslateOptions {
                cache_dir,
                glossary,
                cancel,
            };
            let progress_tx = tx.clone();
            let mut progress = move |done: usize, total: usize| {
                let _ = progress_tx.send(WorkerMessage::TranslateProgress { done, total });
            };
            let result = sd_translate::translate_texts(
                provider.as_ref(),
                &texts,
                &source,
                &target,
                &opts,
                &mut progress,
            );
            let mapped = match result {
                Ok(out) => Ok(TranslateOk {
                    texts: out.texts,
                    chars_used: out.chars_used as usize,
                    from_cache: format!("{}", out.from_cache),
                    provider: out.provider,
                }),
                Err(fail) => Err(TranslateErr {
                    message: fail.message,
                    partial: fail.partial,
                }),
            };
            let _ = tx.send(WorkerMessage::TranslateDone(mapped));
        });
    }

    fn apply_sort(&mut self) {
        let mode = self.sort_mode;
        for row in &mut self.rows {
            match mode {
                SortMode::BestMatch => row.candidates.sort_by(|a, b| {
                    b.score
                        .partial_cmp(&a.score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                }),
                SortMode::Language => row.candidates.sort_by(|a, b| {
                    a.language
                        .cmp(&b.language)
                        .then(b.score.total_cmp(&a.score))
                }),
                SortMode::Provider => row.candidates.sort_by(|a, b| {
                    a.provider_id
                        .cmp(&b.provider_id)
                        .then(b.score.total_cmp(&a.score))
                }),
                SortMode::Downloads => row
                    .candidates
                    .sort_by(|a, b| b.download_count.cmp(&a.download_count)),
            }
        }
        self.selected.clear();
    }

    /// After a Find Best search: auto-select best per preferred language,
    /// record confidence summaries, optionally download the selection.
    fn apply_find_best(&mut self) {
        let languages = self.config.languages.clone();
        let mut picked = 0usize;
        for row_idx in 0..self.rows.len() {
            if !self.rows[row_idx].searched {
                continue;
            }
            let best = sd_engine::best_match(&self.rows[row_idx].candidates, &languages);
            let mut summary = Vec::new();
            let mut indices = Vec::new();
            for (cand, conf) in best {
                if let Some(cand_idx) = self.rows[row_idx]
                    .candidates
                    .iter()
                    .position(|c| std::ptr::eq(c, cand))
                {
                    indices.push(cand_idx);
                    summary.push((cand.language.clone(), conf.label().to_string(), cand.score));
                }
            }
            for cand_idx in indices {
                self.selected.insert((row_idx, cand_idx));
                picked += 1;
            }
            let name = self.rows[row_idx].video.file_name();
            for (lang, label, score) in &summary {
                self.log(format!(
                    "Best match {name} [{lang}]: {label}, score {score:.0}"
                ));
            }
            if summary.is_empty() {
                self.log(format!(
                    "Best match {name}: no candidate in preferred languages"
                ));
            }
            self.rows[row_idx].best_summary = summary;
        }
        self.log(format!("Find Best: auto-selected {picked} subtitle(s)"));
        if self.config.auto_download_best && picked > 0 {
            self.log("Auto-download after Find Best is on — downloading selection".into());
            self.download(false);
        }
    }

    fn poll_worker(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                WorkerMessage::Progress(event) => {
                    match &event {
                        ProgressEvent::Hashing { video }
                        | ProgressEvent::Searching { video, .. }
                        | ProgressEvent::Downloading { video, .. } => {
                            self.current_file = video.clone();
                        }
                        _ => {}
                    }
                    self.log(event.describe());
                }
                WorkerMessage::Scanned(videos) => {
                    let count = videos.len();
                    for video in videos {
                        if !self.rows.iter().any(|r| r.video.path == video.path) {
                            self.rows.push(VideoRow {
                                video,
                                candidates: Vec::new(),
                                errors: Vec::new(),
                                searched: false,
                                best_summary: Vec::new(),
                            });
                        }
                    }
                    self.busy = false;
                    self.activity = Activity::Idle;
                    self.log(format!(
                        "Added {count} video(s) — {} total",
                        self.rows.len()
                    ));
                }
                WorkerMessage::SearchDone { results, find_best } => {
                    for result in results {
                        if let Some(row) = self
                            .rows
                            .iter_mut()
                            .find(|r| r.video.path == result.video.path)
                        {
                            row.candidates = result.candidates;
                            row.errors = result.errors;
                            row.searched = true;
                            row.best_summary.clear();
                        }
                    }
                    self.selected.clear();
                    self.busy = false;
                    self.activity = Activity::Idle;
                    let total: usize = self.rows.iter().map(|r| r.candidates.len()).sum();
                    self.log(format!("Search finished: {total} candidate(s)"));
                    if find_best {
                        self.apply_find_best();
                    }
                }
                WorkerMessage::DownloadDone { downloaded, failed } => {
                    self.busy = false;
                    self.activity = Activity::Idle;
                    self.log(format!(
                        "Download finished: {downloaded} saved, {failed} failed"
                    ));
                    for row in &mut self.rows {
                        row.video = sd_scan::describe_video(&row.video.path);
                    }
                }
                WorkerMessage::DownloadForTranslateDone {
                    path,
                    source,
                    target,
                    error,
                } => {
                    self.busy = false;
                    self.activity = Activity::Idle;
                    for row in &mut self.rows {
                        row.video = sd_scan::describe_video(&row.video.path);
                    }
                    match (path, error) {
                        (Some(path), _) => {
                            self.log(format!(
                                "Downloaded {} — opening Translate page ({} -> {})",
                                path.display(),
                                source,
                                target
                            ));
                            self.load_translate_path(path, Some(source), Some(target));
                            self.page = Page::Translate;
                        }
                        (None, Some(e)) => {
                            self.log(format!("Download + Translate failed: {e}"))
                        }
                        (None, None) => self.log(
                            "Download + Translate: nothing downloaded (skipped by overwrite policy — check Settings)"
                                .into(),
                        ),
                    }
                }
                WorkerMessage::UploadDone(result) => {
                    self.busy = false;
                    self.activity = Activity::Idle;
                    match result {
                        Ok(msg) => self.log(msg),
                        Err(e) => self.log(format!("Upload failed: {e}")),
                    }
                }
                WorkerMessage::SiteTestDone(output) => {
                    self.busy = false;
                    self.activity = Activity::Idle;
                    self.test_output = output.clone();
                    self.log(
                        output
                            .lines()
                            .next()
                            .unwrap_or("Site test done")
                            .to_string(),
                    );
                }
                WorkerMessage::TranslateProgress { done, total } => {
                    self.translate.progress = (done, total);
                }
                WorkerMessage::TranslateDone(result) => {
                    self.translate.running = false;
                    self.busy = false;
                    self.activity = Activity::Idle;
                    match result {
                        Ok(out) => {
                            let n = out.texts.len();
                            self.translate.translated = out.texts.into_iter().map(Some).collect();
                            self.translate.note = format!(
                                "Done via {}: {n} cue(s), {} character(s) used, from cache: {}",
                                out.provider, out.chars_used, out.from_cache
                            );
                            let note = self.translate.note.clone();
                            self.log(note);
                        }
                        Err(fail) => {
                            let kept = fail.partial.iter().filter(|p| p.is_some()).count();
                            self.translate.translated = fail.partial;
                            self.translate.error = fail.message.clone();
                            self.log(format!(
                                "Translation failed: {} ({kept} partial result(s) kept for preview/save)",
                                fail.message
                            ));
                        }
                    }
                }
                WorkerMessage::EncodingProgress {
                    done,
                    total,
                    current,
                } => {
                    self.encoding.progress = (done, total);
                    self.current_file = current;
                }
                WorkerMessage::EncodingRowDone {
                    path,
                    status,
                    backup,
                    in_place,
                } => {
                    if let Some(row) = self.encoding.rows.iter_mut().find(|r| r.path == path) {
                        row.status = status;
                        row.needs_confirmation = false;
                        // Re-detect in-place results so the table shows the
                        // new encoding; suffix/output-folder originals keep
                        // their detection (refresh is harmless there too,
                        // but would reset a user source override).
                        if in_place {
                            row.refresh(true);
                        }
                    }
                    if let Some(pair) = backup {
                        self.encoding.last_batch_backups.push(pair);
                    }
                }
                WorkerMessage::EncodingBatchDone {
                    converted,
                    skipped,
                    failed,
                } => {
                    self.encoding.converting = false;
                    self.busy = false;
                    self.activity = Activity::Idle;
                    let needs = self
                        .encoding
                        .rows
                        .iter()
                        .filter(|r| r.needs_confirmation)
                        .count();
                    self.encoding.summary = format!(
                        "Converted {converted}, skipped {skipped}, failed {failed}{}",
                        if needs > 0 {
                            format!(", {needs} low-confidence awaiting confirmation")
                        } else {
                            String::new()
                        }
                    );
                    let summary = self.encoding.summary.clone();
                    self.log(format!("Encoding conversion finished: {summary}"));
                }
                WorkerMessage::VideoInfoDone(info) => {
                    self.video_info_loading = false;
                    self.log(format!("Video info ready for {}", info.path.display()));
                    self.video_info = Some(info);
                }
                WorkerMessage::UpdateDone(result) => {
                    self.update_checking = false;
                    self.update_status = match result {
                        Ok((latest, url, available)) => {
                            if available {
                                format!(
                                    "Update available: {latest} (current {}) — {url}",
                                    env!("CARGO_PKG_VERSION")
                                )
                            } else {
                                format!(
                                    "Up to date: latest is {latest} (current {}) — {url}",
                                    env!("CARGO_PKG_VERSION")
                                )
                            }
                        }
                        Err(e) => format!("Update check failed: {e}"),
                    };
                    let status = self.update_status.clone();
                    self.log(status);
                }
                WorkerMessage::ProxyTestDone(result) => {
                    self.proxy_test_running = false;
                    match result {
                        Ok(msg) => {
                            self.proxy_test_ok = true;
                            self.proxy_test_result = msg.clone();
                            self.log(msg);
                        }
                        Err(e) => {
                            self.proxy_test_ok = false;
                            self.proxy_test_result = e.clone();
                            self.log(e);
                        }
                    }
                }
                WorkerMessage::ProxyDetectDone(detection) => {
                    self.proxy_detect_running = false;
                    let mut msg = detection.summary.clone();
                    if let Some(kind) = detection.kind {
                        self.config.proxy.mode = ProxyMode::Manual;
                        self.config.proxy.kind = kind;
                        if kind == ProxyKind::Socks5 {
                            // Remote DNS is the safer default for a
                            // freshly detected SOCKS5 port.
                            self.config.proxy.kind = ProxyKind::Socks5h;
                            msg.push_str(" Type set to SOCKS5h (remote DNS).");
                        } else {
                            msg.push_str(&format!(" Type set to {}.", kind.label()));
                        }
                        if !kind.supports_password() {
                            self.config.proxy.password.clear();
                        }
                    }
                    if let Some(host) = &detection.suggested_host {
                        self.config.proxy.host = host.clone();
                    }
                    self.proxy_test_ok = detection.kind.is_some();
                    self.proxy_test_result = msg.clone();
                    self.log(format!("Proxy detect: {msg} [{}]", detection.detail));
                }
                WorkerMessage::SubdlTestDone(result) => {
                    self.subdl_test_running = false;
                    match result {
                        Ok(msg) => {
                            self.subdl_test_ok = true;
                            self.subdl_test_result = msg.clone();
                            self.log(msg);
                        }
                        Err(e) => {
                            self.subdl_test_ok = false;
                            self.subdl_test_result = e.clone();
                            self.log(e);
                        }
                    }
                }
                WorkerMessage::Log(line) => self.log(line),
            }
        }
        if self.busy
            || self.proxy_test_running
            || self.proxy_detect_running
            || self.subdl_test_running
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    // ------------------------------------------------------- page loading

    fn load_translate_path(
        &mut self,
        path: PathBuf,
        source: Option<String>,
        target: Option<String>,
    ) {
        match read_subtitle_detecting(&path) {
            Ok((sub, encoding, confidence)) => {
                let n = sub.cues.len();
                if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                    if let Some(fmt) = SubFormat::from_extension(ext) {
                        self.translate.convert_format = fmt;
                    }
                }
                self.translate.detected_encoding = Some((encoding, confidence));
                self.translate.subtitle = Some(sub);
                self.translate.path = Some(path.clone());
                self.translate.translated = Vec::new();
                self.translate.error.clear();
                self.translate.note.clear();
                self.translate.progress = (0, 0);
                if let Some(s) = source {
                    self.translate.source = s;
                }
                if let Some(t) = target {
                    self.translate.target = t;
                }
                self.log(format!(
                    "Opened {} ({n} cue(s)) for translation",
                    path.display()
                ));
            }
            Err(e) => self.log(format!("Could not open {}: {e}", path.display())),
        }
    }

    fn load_editor_subtitle(&mut self, sub: Subtitle, path: Option<PathBuf>) {
        let n = sub.cues.len();
        if let Some(p) = &path {
            if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                if let Some(fmt) = SubFormat::from_extension(ext) {
                    self.editor_state.save_format = fmt;
                }
            }
        }
        self.editor_state.editor = Some(Editor::new(sub));
        self.editor_state.path = path.clone();
        self.editor_state.detected_encoding = None;
        if !self.config.encoding_target.trim().is_empty() {
            self.editor_state.save_encoding = self.config.encoding_target.clone();
        }
        self.editor_state.dirty = false;
        self.editor_state.selected = None;
        self.editor_state.issues.clear();
        self.editor_state.rebuild_buffers();
        self.page = Page::Editor;
        self.log(match &path {
            Some(p) => format!("Opened {} ({n} cue(s)) in the editor", p.display()),
            None => format!("Opened subtitle ({n} cue(s)) in the editor"),
        });
    }

    fn load_editor_path(&mut self, path: PathBuf) {
        match read_subtitle_detecting(&path) {
            Ok((sub, encoding, confidence)) => {
                self.load_editor_subtitle(sub, Some(path));
                self.editor_state.detected_encoding = Some((encoding, confidence));
            }
            Err(e) => self.log(format!("Could not open {}: {e}", path.display())),
        }
    }

    /// Navigate, asking first when the editor has unsaved changes.
    fn go_to_page(&mut self, page: Page) {
        if self.page == Page::Editor && page != Page::Editor && self.editor_state.dirty {
            self.pending_action = Some(PendingAction::GoToPage(page));
            return;
        }
        self.page = page;
    }

    fn request_open_editor_path(&mut self, path: PathBuf) {
        if self.editor_state.dirty && self.editor_state.editor.is_some() {
            self.pending_action = Some(PendingAction::OpenEditorPath(path));
        } else {
            self.load_editor_path(path);
        }
    }

    fn request_open_editor_loaded(&mut self, sub: Subtitle, path: Option<PathBuf>) {
        if self.editor_state.dirty && self.editor_state.editor.is_some() {
            self.pending_loaded = Some((sub, path));
            self.pending_action = Some(PendingAction::OpenEditorLoaded);
        } else {
            self.load_editor_subtitle(sub, path);
        }
    }

    fn run_pending_action(&mut self) {
        match self.pending_action.take() {
            Some(PendingAction::OpenEditorPath(path)) => self.load_editor_path(path),
            Some(PendingAction::OpenEditorLoaded) => {
                if let Some((sub, path)) = self.pending_loaded.take() {
                    self.load_editor_subtitle(sub, path);
                }
            }
            Some(PendingAction::GoToPage(page)) => self.page = page,
            None => {}
        }
    }

    /// Commit any edited editor buffers into the Editor model.
    /// Returns false (and logs) when a time field is invalid.
    fn commit_editor_buffers(&mut self) -> bool {
        let st = &mut self.editor_state;
        let Some(editor) = &mut st.editor else {
            return true;
        };
        let mut ok = true;
        for i in 0..editor.subtitle().cues.len() {
            let cue = &editor.subtitle().cues[i];
            let (cur_start, cur_end, cur_text) = (cue.start_ms, cue.end_ms, cue.text.clone());
            let start = parse_time_input(&st.start_bufs[i]);
            let end = parse_time_input(&st.end_bufs[i]);
            match (start, end) {
                (Some(s), Some(e)) => {
                    if s != cur_start || e != cur_end {
                        editor.edit_times(i, s, e);
                        st.dirty = true;
                    }
                }
                _ => {
                    ok = false;
                    st.start_bufs[i] = format_time_ms(cur_start);
                    st.end_bufs[i] = format_time_ms(cur_end);
                }
            }
            if st.text_bufs[i] != cur_text {
                let text = st.text_bufs[i].clone();
                editor.edit_text(i, text);
                st.dirty = true;
            }
        }
        if !ok {
            self.log("Invalid time field reverted (use mm:ss.mmm)".into());
        }
        ok
    }

    fn save_editor(&mut self, save_as: bool) -> bool {
        self.commit_editor_buffers();
        let st = &mut self.editor_state;
        let Some(editor) = &st.editor else {
            return false;
        };
        let format = st.save_format;
        let target = if save_as || st.path.is_none() {
            let default_name = st
                .path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| format!("subtitle.{}", format.extension()));
            match subtitle_file_filter()
                .set_file_name(&default_name)
                .save_file()
            {
                Some(p) => p,
                None => return false,
            }
        } else {
            st.path.clone().unwrap()
        };
        let mut to_save = clone_subtitle(editor.subtitle());
        let config = self.config.clone();
        apply_stamp_config(&config, &mut to_save);
        // Save in the chosen encoding (Save As dropdown; defaults to the
        // configured target), honouring the BOM setting.
        let save_encoding = st.save_encoding.clone();
        let text = to_save.to_format_string(format);
        let encoded = sd_encoding::encode(
            &text,
            &save_encoding,
            &sd_encoding::ConvertOptions {
                bom: config.encoding_bom,
                ..Default::default()
            },
        );
        let result = encoded.and_then(|enc| {
            if let Some(parent) = target.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
                }
            }
            std::fs::write(&target, &enc.bytes)
                .map_err(|e| format!("could not write {}: {e}", target.display()))?;
            Ok(enc.loss_count)
        });
        match result {
            Ok(loss_count) => {
                st.path = Some(target.clone());
                st.dirty = false;
                st.detected_encoding = Some((save_encoding.clone(), 100));
                if loss_count > 0 {
                    self.log(format!(
                        "Saved {} as {save_encoding} — {loss_count} character(s) could not be represented",
                        target.display()
                    ));
                } else {
                    self.log(format!("Saved {} as {save_encoding}", target.display()));
                }
                true
            }
            Err(e) => {
                self.log(format!("Could not save {}: {e}", target.display()));
                false
            }
        }
    }

    // ------------------------------------------------- encoding converter

    /// Add files/folders to the Encoding Converter table. Explicit files
    /// are always accepted; folders are scanned (recursively when the
    /// toggle is on) and filtered to subtitle/text extensions.
    fn add_encoding_paths(&mut self, paths: Vec<PathBuf>) {
        let mut files: Vec<PathBuf> = Vec::new();
        for path in paths {
            if path.is_dir() {
                collect_encoding_files(&path, self.encoding.recursive, &mut files);
            } else if path.is_file() {
                files.push(path);
            }
        }
        files.sort();
        let mut added = 0usize;
        for file in files {
            if self.encoding.rows.iter().any(|r| r.path == file) {
                continue;
            }
            match EncodingRow::from_path(file) {
                Ok(row) => {
                    self.encoding.rows.push(row);
                    added += 1;
                }
                Err(e) => self.log(e),
            }
        }
        if added > 0 {
            self.log(format!(
                "Encoding Converter: added {added} file(s) — {} total",
                self.encoding.rows.len()
            ));
        }
    }

    /// Convert all rows (or one row when `only` is set, with `force` for
    /// the per-row "Convert anyway"). Low-confidence rows are skipped and
    /// marked as needing confirmation. Runs on a worker thread.
    fn start_encoding_convert(&mut self, only: Option<PathBuf>, force: bool) {
        if self.encoding.converting {
            return;
        }
        if self.encoding.output_mode == EncOutputMode::OutputFolder
            && self.encoding.output_folder.is_none()
        {
            self.encoding.summary = "Choose an output folder first.".into();
            self.log("Encoding conversion: no output folder chosen".into());
            return;
        }
        let threshold = self.config.encoding_low_confidence_threshold;
        let mut jobs: Vec<EncodingJob> = Vec::new();
        let mut needs_confirmation = 0usize;
        for row in &mut self.encoding.rows {
            if let Some(only_path) = &only {
                if &row.path != only_path {
                    continue;
                }
            }
            let overridden = canonical_encoding(&row.source) != canonical_encoding(&row.detected);
            if !force && !overridden && row.confidence < threshold {
                row.needs_confirmation = true;
                row.status = format!("low confidence ({}%) — needs confirmation", row.confidence);
                needs_confirmation += 1;
                continue;
            }
            row.needs_confirmation = false;
            row.status = "queued…".into();
            jobs.push(EncodingJob {
                path: row.path.clone(),
                source: row.source.clone(),
                detected: row.detected.clone(),
                confidence: row.confidence,
                mojibake: row.mojibake,
                force,
            });
        }
        if jobs.is_empty() {
            self.encoding.summary = if needs_confirmation > 0 {
                format!(
                    "Nothing converted: {needs_confirmation} low-confidence file(s) need confirmation (use “Convert anyway” per row, or pick a source encoding)."
                )
            } else {
                "Nothing to convert — add files first.".into()
            };
            let summary = self.encoding.summary.clone();
            self.log(summary);
            return;
        }
        if only.is_none() {
            // A fresh Convert All starts a fresh undo batch.
            self.encoding.last_batch_backups.clear();
        }
        let opts = EncodingJobOptions {
            target: self.encoding.target.clone(),
            bom: self.encoding.bom,
            line_endings: self.encoding.line_endings,
            unmappable: self.encoding.unmappable,
            output_mode: self.encoding.output_mode,
            suffix: self.encoding.suffix.clone(),
            output_folder: self.encoding.output_folder.clone(),
            skip_already_target: self.encoding.skip_already_target,
            backup: self.config.encoding_backup,
            threshold,
        };
        let total = jobs.len();
        self.encoding.converting = true;
        self.encoding.progress = (0, total);
        self.encoding.summary = format!("Converting {total} file(s)…");
        self.busy = true;
        self.activity = Activity::Converting;
        self.log(format!(
            "Encoding conversion started: {total} file(s) → {}",
            opts.target
        ));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let (mut converted, mut skipped, mut failed) = (0usize, 0usize, 0usize);
            for (i, job) in jobs.iter().enumerate() {
                let _ = tx.send(WorkerMessage::EncodingProgress {
                    done: i,
                    total,
                    current: job.path.display().to_string(),
                });
                let (status, backup, outcome) = run_encoding_job(job, &opts);
                match outcome {
                    EncodingOutcome::Converted => converted += 1,
                    EncodingOutcome::Skipped => skipped += 1,
                    EncodingOutcome::Failed => failed += 1,
                }
                let _ = tx.send(WorkerMessage::EncodingRowDone {
                    path: job.path.clone(),
                    status,
                    backup,
                    in_place: opts.output_mode == EncOutputMode::InPlaceBackup
                        && matches!(outcome, EncodingOutcome::Converted),
                });
            }
            let _ = tx.send(WorkerMessage::EncodingProgress {
                done: total,
                total,
                current: String::new(),
            });
            let _ = tx.send(WorkerMessage::EncodingBatchDone {
                converted,
                skipped,
                failed,
            });
        });
    }

    /// Restore the .bak backups of the last in-place batch.
    fn undo_encoding_batch(&mut self) {
        let backups = std::mem::take(&mut self.encoding.last_batch_backups);
        if backups.is_empty() {
            return;
        }
        let (mut restored, mut failed) = (0usize, 0usize);
        for (original, bak) in &backups {
            match std::fs::copy(bak, original).and_then(|_| std::fs::remove_file(bak)) {
                Ok(()) => {
                    restored += 1;
                    if let Some(row) = self.encoding.rows.iter_mut().find(|r| &r.path == original) {
                        row.refresh(true);
                        row.status = "restored from .bak backup".into();
                        row.needs_confirmation = false;
                    }
                }
                Err(e) => {
                    failed += 1;
                    self.log(format!("Undo failed for {}: {e}", original.display()));
                }
            }
        }
        self.encoding.summary =
            format!("Undo: restored {restored} file(s) from backup, {failed} failed.");
        let summary = self.encoding.summary.clone();
        self.log(summary);
    }

    // ------------------------------------------------------------- chrome

    fn menu_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let lang = self.config.ui_language.clone();
        egui::menu::bar(ui, |ui| {
            ui.menu_button(tr(&lang, "file"), |ui| {
                if ui.button("Add Files…").clicked() {
                    ui.close_menu();
                    if let Some(files) = rfd::FileDialog::new()
                        .add_filter("Videos", sd_scan::VIDEO_EXTENSIONS)
                        .pick_files()
                    {
                        self.page = Page::Main;
                        self.add_paths(files);
                    }
                }
                if ui.button("Add Folder…").clicked() {
                    ui.close_menu();
                    if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                        self.page = Page::Main;
                        self.add_paths(vec![folder]);
                    }
                }
                ui.separator();
                if ui.button("Open Subtitle for Editing…").clicked() {
                    ui.close_menu();
                    if let Some(path) = subtitle_file_filter().pick_file() {
                        self.request_open_editor_path(path);
                    }
                }
                if ui.button("Open Subtitle for Translation…").clicked() {
                    ui.close_menu();
                    if let Some(path) = subtitle_file_filter().pick_file() {
                        self.load_translate_path(path, None, None);
                        self.go_to_page(Page::Translate);
                    }
                }
                ui.separator();
                if ui.button("Quit").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button(tr(&lang, "tools"), |ui| {
                if ui
                    .add_enabled(
                        !self.busy && !self.rows.is_empty(),
                        egui::Button::new("Find Best Match"),
                    )
                    .clicked()
                {
                    ui.close_menu();
                    self.page = Page::Main;
                    self.search_rows(Some(0), true);
                }
                if ui
                    .add_enabled(
                        !self.busy && !self.rows.is_empty(),
                        egui::Button::new("Find Best for All"),
                    )
                    .clicked()
                {
                    ui.close_menu();
                    self.page = Page::Main;
                    self.search_rows(None, true);
                }
                ui.separator();
                if ui.button("Translate / Convert…").clicked() {
                    ui.close_menu();
                    self.go_to_page(Page::Translate);
                }
                if ui.button("Subtitle Editor").clicked() {
                    ui.close_menu();
                    self.go_to_page(Page::Editor);
                }
                if ui.button(tr(&lang, "encoding_tab")).clicked() {
                    ui.close_menu();
                    self.go_to_page(Page::Encoding);
                }
                ui.separator();
                if ui.button("Join subtitle files…").clicked() {
                    ui.close_menu();
                    self.join_files(None);
                }
                if ui.button("Split subtitle at cue…").clicked() {
                    ui.close_menu();
                    self.go_to_page(Page::Editor);
                    self.split_at_cue();
                }
                if ui.button("Repair damaged subtitle…").clicked() {
                    ui.close_menu();
                    self.go_to_page(Page::Editor);
                    self.start_repair();
                }
            });
            ui.menu_button(tr(&lang, "settings"), |ui| {
                if ui.button("Settings…").clicked() {
                    ui.close_menu();
                    self.go_to_page(Page::Settings);
                }
                if ui.button("Sites…").clicked() {
                    ui.close_menu();
                    self.settings_section = SettingsSection::Sites;
                    self.go_to_page(Page::Settings);
                }
                if ui.button("Providers…").clicked() {
                    ui.close_menu();
                    self.settings_section = SettingsSection::Providers;
                    self.go_to_page(Page::Settings);
                }
                if ui.button("Network / Proxy…").clicked() {
                    ui.close_menu();
                    self.settings_section = SettingsSection::Network;
                    self.go_to_page(Page::Settings);
                }
                if ui.button("Translation…").clicked() {
                    ui.close_menu();
                    self.settings_section = SettingsSection::Translation;
                    self.go_to_page(Page::Settings);
                }
                if ui.button("Encoding…").clicked() {
                    ui.close_menu();
                    self.settings_section = SettingsSection::Encoding;
                    self.go_to_page(Page::Settings);
                }
            });
            ui.menu_button(tr(&lang, "help"), |ui| {
                if ui.button("About").clicked() {
                    ui.close_menu();
                    self.show_about = true;
                }
            });
        });
        ui.horizontal(|ui| {
            for (page, label) in [
                (Page::Main, tr(&lang, "main")),
                (Page::Settings, tr(&lang, "settings")),
                (Page::Translate, tr(&lang, "translate_tab")),
                (Page::Editor, tr(&lang, "editor_tab")),
                (Page::Encoding, tr(&lang, "encoding_tab")),
            ] {
                let label = if page == Page::Editor && self.editor_state.dirty {
                    format!("{label} ●")
                } else {
                    label.to_string()
                };
                if ui.selectable_label(self.page == page, label).clicked() {
                    self.go_to_page(page);
                }
            }
        });
    }

    fn about_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading(format!("SubDownloader-RS {}", env!("CARGO_PKG_VERSION")));
        ui.label(
            "Find, download, translate, convert and edit subtitles. \
             Scrapers use public pages only — no login, CAPTCHA solving or \
             paywall bypass. Built-in sites ship disabled/unverified until \
             you enable and test them from your own connection.",
        );
        ui.separator();
        ui.strong("Limits & notes");
        ui.label(
            "• OpenSubtitles API needs your own key (optional, off by default).\n\
             • MyMemory free quota: ~5,000 chars/day anonymous, ~50,000 with an email.\n\
             • LibreTranslate public mirrors are rate-limited and may need a key.\n\
             • Translation sends subtitle text to the chosen provider.\n\
             • Persian/RTL: saved text stays in logical order, untouched. \
             Read-only previews reverse RTL lines for display; editable fields \
             show the real string because egui has no bidi shaping — typing \
             RTL in the editor works but displays left-to-right.\n\
             • TheSubDB upload only; Gestdown is TV-only.\n\
             • SubDL needs a free API key (Settings → Providers); Subf2m needs none.\n\
             • Proxy (Settings → Network) applies to all network traffic and fails closed.\n\
             • Persian UI labels are stored in logical order; egui cannot shape RTL,              so they display left-to-right.",
        );
        ui.separator();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !self.update_checking,
                    egui::Button::new("Check for updates"),
                )
                .clicked()
            {
                self.start_update_check();
            }
            if self.update_checking {
                ui.spinner();
                ui.label("Checking…");
            }
        });
        if !self.update_status.is_empty() {
            ui.label(&self.update_status);
        }
        ui.small("Manual check only — nothing is downloaded or installed automatically.");
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        if self.pending_action.is_none() {
            return;
        }
        let mut choice: Option<&str> = None;
        egui::Window::new("Unsaved changes")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label("The subtitle in the editor has unsaved changes.");
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        choice = Some("save");
                    }
                    if ui.button("Discard").clicked() {
                        choice = Some("discard");
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some("cancel");
                    }
                });
            });
        match choice {
            Some("save") => {
                if self.save_editor(false) {
                    self.run_pending_action();
                } else {
                    self.pending_action = None;
                    self.pending_loaded = None;
                }
            }
            Some("discard") => {
                self.editor_state.dirty = false;
                self.run_pending_action();
            }
            Some("cancel") => {
                self.pending_action = None;
                self.pending_loaded = None;
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------ main page

    fn main_toolbar(&mut self, ui: &mut egui::Ui) {
        let lang = self.config.ui_language.clone();
        ui.horizontal_wrapped(|ui| {
            ui.heading("SubDownloader-RS");
            ui.separator();
            if ui.button("Add Files…").clicked() {
                if let Some(files) = rfd::FileDialog::new()
                    .add_filter("Videos", sd_scan::VIDEO_EXTENSIONS)
                    .pick_files()
                {
                    self.add_paths(files);
                }
            }
            if ui.button("Add Folder…").clicked() {
                if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                    self.add_paths(vec![folder]);
                }
            }
            ui.checkbox(&mut self.config.recursive, "Recursive");
            ui.separator();
            let has_rows = !self.rows.is_empty();
            if ui
                .add_enabled(
                    !self.busy && has_rows,
                    egui::Button::new(tr(&lang, "search")),
                )
                .clicked()
            {
                self.search_rows(None, false);
            }
            if ui
                .add_enabled(
                    !self.busy && has_rows,
                    egui::Button::new(tr(&lang, "find_best")),
                )
                .clicked()
            {
                self.search_rows(Some(0), true);
            }
            if ui
                .add_enabled(
                    !self.busy && has_rows,
                    egui::Button::new(tr(&lang, "find_best_all")),
                )
                .clicked()
            {
                self.search_rows(None, true);
            }
            if ui
                .add_enabled(!self.busy, egui::Button::new(tr(&lang, "download_best")))
                .clicked()
            {
                self.download(true);
            }
            if ui
                .add_enabled(
                    !self.busy,
                    egui::Button::new(tr(&lang, "download_selected")),
                )
                .clicked()
            {
                self.download(false);
            }
            if ui
                .add_enabled(!self.busy, egui::Button::new("Upload paired (TheSubDB)"))
                .clicked()
            {
                self.upload_paired();
            }
            ui.separator();
            if ui.button("Clear").clicked() {
                self.rows.clear();
                self.selected.clear();
                self.current_file.clear();
                self.log("Cleared".into());
            }
            ui.separator();
            ui.label("Sort:");
            let mut sort_changed = false;
            for (mode, label) in [
                (SortMode::BestMatch, "Best"),
                (SortMode::Language, "Lang"),
                (SortMode::Provider, "Provider"),
                (SortMode::Downloads, "D/L"),
            ] {
                if ui.radio_value(&mut self.sort_mode, mode, label).changed() {
                    sort_changed = true;
                }
            }
            if sort_changed {
                self.apply_sort();
            }
        });
        ui.label("Drag & drop video files or folders anywhere in the window.");
    }

    fn language_checklist(&mut self, ui: &mut egui::Ui, filter: &mut String, max_height: f32) {
        ui.text_edit_singleline(filter);
        let f = filter.to_ascii_lowercase();
        egui::ScrollArea::vertical()
            .id_salt(format!("languages-{max_height}"))
            .max_height(max_height)
            .show(ui, |ui| {
                for lang in LANGUAGES {
                    if !f.is_empty()
                        && !lang.name.to_ascii_lowercase().contains(&f)
                        && !lang.code.contains(&f)
                        && !lang.native.contains(&f)
                    {
                        continue;
                    }
                    let mut checked = self.config.languages.iter().any(|l| l == lang.code);
                    if ui
                        .checkbox(&mut checked, format!("{} ({})", lang.name, lang.code))
                        .changed()
                    {
                        if checked {
                            self.config.languages.push(lang.code.to_string());
                        } else {
                            self.config.languages.retain(|l| l != lang.code);
                        }
                    }
                }
            });
        ui.label(format!("Selected: {}", self.config.languages.join(", ")));
    }

    fn provider_toggles(&mut self, ui: &mut egui::Ui) {
        self.provider_toggles_detailed(ui, false);
    }

    /// Provider checkboxes; `detailed` adds a one-line description
    /// under each (Settings → Providers; the main side panel stays
    /// compact).
    fn provider_toggles_detailed(&mut self, ui: &mut egui::Ui, detailed: bool) {
        for (id, label, description) in [
            (
                "subdl",
                "SubDL API (free key)",
                "Official SubDL API, movies + TV. Needs a free API key below; \
                 without one it reports one clear line and the other \
                 providers still search.",
            ),
            (
                "subf2m",
                "Subf2m (no key, Persian available)",
                "subf2m.co public pages, no key needed. Plentiful Persian \
                 (Farsi) subtitles; season packs are flagged in the list.",
            ),
            (
                "thesubdb",
                "TheSubDB (no key, upload)",
                "Hash-matched subtitles (frame-synced); the only upload provider.",
            ),
            (
                "gestdown",
                "Gestdown / Addic7ed (TV only)",
                "TV episodes by show title + season/episode, no key.",
            ),
            (
                "opensubtitles",
                "OpenSubtitles API (optional, your key)",
                "Optional, off by default: needs your own API key (below).",
            ),
        ] {
            let mut enabled = self.config.provider_enabled(id);
            if ui.checkbox(&mut enabled, label).changed() {
                if enabled {
                    self.config.enabled_providers.push(id.to_string());
                } else {
                    self.config.enabled_providers.retain(|p| p != id);
                }
            }
            if detailed {
                ui.indent(format!("provider-desc-{id}"), |ui| {
                    ui.small(description);
                });
            }
        }
    }

    fn main_side_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Languages");
        let mut filter = std::mem::take(&mut self.language_filter);
        self.language_checklist(ui, &mut filter, 220.0);
        self.language_filter = filter;
        ui.separator();
        ui.heading("Providers");
        self.provider_toggles(ui);
        ui.separator();
        ui.label("More options (sites, translation, rename policies) are on the Settings page.");
        if ui.button("Open Settings").clicked() {
            self.go_to_page(Page::Settings);
        }
    }

    fn main_rows_ui(&mut self, ui: &mut egui::Ui) {
        if self.rows.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(60.0);
                ui.heading("No videos yet");
                ui.label("Add files or a folder, or drag & drop them here.");
                ui.label("Then press Search — or ★ Find Best Match to auto-pick the best subtitle per language.");
            });
            return;
        }
        // Actions collected during rendering, applied afterwards.
        enum RowAction {
            FindBest(usize),
            DownloadTranslate(usize, usize, String),
            EditLocal(PathBuf),
            VideoInfo(usize),
        }
        if self.video_info_loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Reading video info (hashing) …");
            });
        }
        if let Some(info) = &self.video_info {
            ui.group(|ui| {
                ui.strong(format!("Video info — {}", info.path.display()));
                ui.label(&info.parsed);
                ui.label(format!(
                    "Size: {:.1} MB · Moviehash: {}",
                    info.size_bytes as f64 / 1_000_000.0,
                    info.moviehash.as_deref().unwrap_or("not available")
                ));
                ui.label(format!(
                    "Duration: {} · FPS: {} · Resolution: {} (source: {})",
                    info.duration_secs
                        .map(|d| format!("{}:{:02}", (d / 60.0) as u64, (d % 60.0) as u64))
                        .unwrap_or_else(|| "not available".into()),
                    info.fps
                        .map(|f| format!("{f:.3}"))
                        .unwrap_or_else(|| "not available".into()),
                    match (info.width, info.height) {
                        (Some(w), Some(h)) => format!("{w}×{h}"),
                        _ => "not available".into(),
                    },
                    info.source
                ));
            });
            ui.add_space(6.0);
        }
        let mut action: Option<RowAction> = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            for row_idx in 0..self.rows.len() {
                let row = &self.rows[row_idx];
                ui.group(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(row.video.file_name());
                        ui.label(format!(
                            "{}{}{}",
                            row.video.title,
                            row.video
                                .year
                                .map(|y| format!(" ({y})"))
                                .unwrap_or_default(),
                            match (row.video.season, row.video.episode) {
                                (Some(s), Some(e)) => format!(" S{s:02}E{e:02}"),
                                _ => String::new(),
                            }
                        ));
                        if !row.video.existing_subtitles.is_empty() {
                            ui.label(format!(
                                "· {} local subtitle(s)",
                                row.video.existing_subtitles.len()
                            ));
                            if ui.small_button("Edit local subtitle").clicked() {
                                action = Some(RowAction::EditLocal(
                                    row.video.existing_subtitles[0].clone(),
                                ));
                            }
                        }
                        if ui
                            .add_enabled(!self.busy, egui::Button::new("★ Find Best Match"))
                            .clicked()
                        {
                            action = Some(RowAction::FindBest(row_idx));
                        }
                        if ui.small_button("Video info").clicked() {
                            action = Some(RowAction::VideoInfo(row_idx));
                        }
                    });
                    for (lang, label, score) in &row.best_summary {
                        ui.colored_label(
                            egui::Color32::from_rgb(50, 170, 80),
                            format!("Best [{lang}]: {label} · score {score:.0} (auto-selected)"),
                        );
                    }
                    for err in &row.errors {
                        ui.colored_label(egui::Color32::from_rgb(200, 120, 40), err);
                    }
                    if row.searched && row.candidates.is_empty() {
                        ui.label("No subtitles found.");
                    }
                    // Missing preferred language but a good other-language
                    // candidate exists → offer Download + Translate.
                    if row.searched {
                        for lang in &self.config.languages {
                            let has_lang = row
                                .candidates
                                .iter()
                                .any(|c| c.language.eq_ignore_ascii_case(lang));
                            if has_lang {
                                continue;
                            }
                            let best_other = row
                                .candidates
                                .iter()
                                .enumerate()
                                .filter(|(_, c)| {
                                    sd_engine::match_confidence(c) != MatchConfidence::Weak
                                })
                                .max_by(|(_, a), (_, b)| a.score.total_cmp(&b.score));
                            if let Some((cand_idx, cand)) = best_other {
                                let conf = sd_engine::match_confidence(cand);
                                if ui
                                    .add_enabled(
                                        !self.busy,
                                        egui::Button::new(format!(
                                            "No {} subtitle — Download {} ({}) + Translate to {}",
                                            language_label(lang),
                                            cand.language,
                                            conf.label(),
                                            language_label(lang)
                                        )),
                                    )
                                    .clicked()
                                {
                                    action = Some(RowAction::DownloadTranslate(
                                        row_idx,
                                        cand_idx,
                                        lang.clone(),
                                    ));
                                }
                            }
                        }
                    }
                    if !row.candidates.is_empty() {
                        egui::Grid::new(format!("cands-{row_idx}"))
                            .striped(true)
                            .show(ui, |ui| {
                                ui.label("");
                                ui.strong("Lang");
                                ui.strong("Confidence");
                                ui.strong("Provider");
                                ui.strong("Release");
                                ui.strong("Hash");
                                ui.strong("Score");
                                ui.strong("Downloads");
                                ui.strong("Match reasons");
                                ui.end_row();
                                for cand_idx in 0..self.rows[row_idx].candidates.len() {
                                    let cand = self.rows[row_idx].candidates[cand_idx].clone();
                                    let mut checked = self.selected.contains(&(row_idx, cand_idx));
                                    if ui.checkbox(&mut checked, "").changed() {
                                        if checked {
                                            self.selected.insert((row_idx, cand_idx));
                                        } else {
                                            self.selected.remove(&(row_idx, cand_idx));
                                        }
                                    }
                                    ui.label(&cand.language);
                                    let conf = sd_engine::match_confidence(&cand);
                                    ui.colored_label(confidence_color(conf), conf.label());
                                    ui.label(&cand.provider_id);
                                    ui.horizontal(|ui| {
                                        ui.label(if cand.release.is_empty() {
                                            cand.file_name.clone().unwrap_or_default()
                                        } else {
                                            cand.release.clone()
                                        });
                                        if cand.season_pack {
                                            ui.colored_label(
                                                egui::Color32::from_rgb(90, 140, 220),
                                                "[season pack]",
                                            );
                                        }
                                    });
                                    ui.label(if cand.hash_match { "match" } else { "—" });
                                    ui.label(format!("{:.0}", cand.score));
                                    ui.label(cand.download_count.to_string());
                                    ui.label(&cand.match_explanation);
                                    ui.end_row();
                                }
                            });
                    }
                });
                ui.add_space(6.0);
            }
        });
        match action {
            Some(RowAction::FindBest(i)) => self.search_rows(Some(i), true),
            Some(RowAction::DownloadTranslate(r, c, target)) => {
                self.download_for_translate(r, c, target)
            }
            Some(RowAction::EditLocal(path)) => self.request_open_editor_path(path),
            Some(RowAction::VideoInfo(i)) => self.start_video_info(i),
            None => {}
        }
    }

    // --------------------------------------------------------- settings page

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        egui::SidePanel::left("settings_nav")
            .resizable(false)
            .default_width(170.0)
            .show_inside(ui, |ui| {
                ui.heading("Settings");
                let lang = self.config.ui_language.clone();
                for (section, label) in [
                    (SettingsSection::General, tr(&lang, "general")),
                    (SettingsSection::Sites, tr(&lang, "sites")),
                    (SettingsSection::Providers, tr(&lang, "providers")),
                    (SettingsSection::Network, tr(&lang, "network")),
                    (SettingsSection::Translation, tr(&lang, "translation")),
                    (SettingsSection::Encoding, tr(&lang, "encoding")),
                    (SettingsSection::About, tr(&lang, "about")),
                ] {
                    if ui
                        .selectable_label(self.settings_section == section, label)
                        .clicked()
                    {
                        self.settings_section = section;
                    }
                }
                ui.separator();
                if ui.button("Save settings").clicked() {
                    self.save_config();
                }
                ui.small("Site enable toggles save immediately; other changes apply in-session and persist on Save.");
            });
        egui::ScrollArea::vertical()
            .id_salt("settings_content")
            .auto_shrink([false, false])
            .show(ui, |ui| match self.settings_section {
                SettingsSection::General => self.settings_general(ui),
                SettingsSection::Sites => self.sites_ui(ui),
                SettingsSection::Providers => self.settings_providers(ui),
                SettingsSection::Network => self.settings_network(ui),
                SettingsSection::Translation => self.settings_translation(ui),
                SettingsSection::Encoding => self.settings_encoding(ui),
                SettingsSection::About => self.about_ui(ui),
            });
    }

    fn settings_general(&mut self, ui: &mut egui::Ui) {
        ui.heading("General");
        ui.strong("Default languages (preferred, in order added)");
        let mut filter = std::mem::take(&mut self.settings_language_filter);
        self.language_checklist(ui, &mut filter, 200.0);
        self.settings_language_filter = filter;
        ui.separator();
        ui.label("Rename downloaded subtitle:");
        for (policy, label) in [
            (RenamePolicy::Video, "After video (Movie.en.srt)"),
            (RenamePolicy::Online, "Keep online name"),
            (RenamePolicy::Language, "With language name"),
            (RenamePolicy::Uploader, "With uploader"),
        ] {
            ui.radio_value(&mut self.config.rename_policy, policy, label);
        }
        ui.label("If a subtitle already exists:");
        for (policy, label) in [
            (OverwritePolicy::Los, "Keep local (--los)"),
            (OverwritePolicy::Sol, "Overwrite (--sol)"),
            (OverwritePolicy::Skip, "Skip video entirely"),
        ] {
            ui.radio_value(&mut self.config.overwrite_policy, policy, label);
        }
        ui.checkbox(&mut self.config.convert_to_utf8, "Convert to UTF-8");
        ui.checkbox(&mut self.config.recursive, "Scan folders recursively");
        ui.checkbox(&mut self.config.hearing_impaired, "Prefer hearing-impaired");
        ui.checkbox(
            &mut self.config.auto_download_best,
            "Auto-download after Find Best Match",
        );
        ui.separator();
        ui.strong("Interface language");
        ui.radio_value(&mut self.config.ui_language, "en".to_string(), "English");
        ui.radio_value(&mut self.config.ui_language, "fa".to_string(), "فارسی");
        ui.small("Menus, tabs and key buttons switch immediately; the rest stays English for now.");
        ui.separator();
        ui.strong("Stamp line");
        ui.checkbox(
            &mut self.config.stamp_enabled,
            "Stamp a credit line into saved subtitles (editor + translate saves)",
        );
        ui.label("Stamp text:");
        ui.text_edit_singleline(&mut self.config.stamp_text);
        ui.horizontal(|ui| {
            ui.label("Position:");
            ui.radio_value(
                &mut self.config.stamp_position,
                "beginning".to_string(),
                "Beginning",
            );
            ui.radio_value(&mut self.config.stamp_position, "end".to_string(), "End");
            ui.radio_value(&mut self.config.stamp_position, "both".to_string(), "Both");
        });
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("Short-line max CPS (editor check):");
            ui.add(
                egui::TextEdit::singleline(&mut self.short_cps_settings_input).desired_width(60.0),
            );
        });
    }

    fn settings_encoding(&mut self, ui: &mut egui::Ui) {
        ui.heading(tr(&self.config.ui_language, "encoding"));
        ui.label(
            "Defaults for the Encoding Converter, editor saves and \
             auto-conversion of downloaded subtitles.",
        );
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label("Default target encoding:");
            let before = self.config.encoding_target.clone();
            let mut filter = std::mem::take(&mut self.settings_encoding_filter);
            encoding_combo(
                ui,
                "settings_encoding_target",
                &self.encodings,
                &mut self.config.encoding_target,
                &mut filter,
                true,
            );
            self.settings_encoding_filter = filter;
            if self.config.encoding_target != before {
                // Keep the converter page + editor save default in step.
                self.encoding.target = self.config.encoding_target.clone();
                self.editor_state.save_encoding = self.config.encoding_target.clone();
            }
        });
        let bom_before = self.config.encoding_bom;
        ui.checkbox(
            &mut self.config.encoding_bom,
            "Write a byte-order mark (BOM) by default",
        );
        if self.config.encoding_bom != bom_before {
            self.encoding.bom = self.config.encoding_bom;
        }
        ui.checkbox(
            &mut self.config.encoding_auto_convert_downloads,
            "Auto-convert downloaded subtitles to the target encoding",
        );
        ui.checkbox(
            &mut self.config.encoding_backup,
            "Keep a .bak backup when converting in place",
        );
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label("Low-confidence threshold:");
            ui.add(
                egui::Slider::new(&mut self.config.encoding_low_confidence_threshold, 0..=100)
                    .suffix("%"),
            );
        });
        ui.small(
            "Detections below this confidence are not converted automatically; \
             they wait for your confirmation in the Encoding Converter.",
        );
        ui.separator();
        ui.strong("Default output mode");
        let mode_before = self.config.encoding_output_mode.clone();
        for (value, label) in [
            ("in_place_backup", "In place, with .bak backup"),
            ("suffix", "Same folder, with suffix (e.g. movie.utf8.srt)"),
            ("output_folder", "Output folder"),
        ] {
            ui.radio_value(
                &mut self.config.encoding_output_mode,
                value.to_string(),
                label,
            );
        }
        if self.config.encoding_output_mode != mode_before {
            self.encoding.output_mode =
                EncOutputMode::from_config(&self.config.encoding_output_mode);
        }
        ui.separator();
        ui.small(
            "Changes apply immediately in this session; press “Save settings” to persist them.",
        );
    }

    fn settings_providers(&mut self, ui: &mut egui::Ui) {
        ui.heading("Providers");
        ui.label(
            "Enabled providers are searched together; all candidates land in \
             one list per video. Changes apply to the next search without a \
             restart; press “Save settings” to persist them.",
        );
        self.provider_toggles_detailed(ui, true);
        ui.separator();
        ui.strong("SubDL");
        ui.label("SubDL API key:");
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.subdl_key_input)
                    .password(!self.show_subdl_key)
                    .desired_width(320.0)
                    .hint_text("your free SubDL API key"),
            );
            ui.checkbox(&mut self.show_subdl_key, "Show");
            if ui
                .add_enabled(!self.subdl_test_running, egui::Button::new("Test key"))
                .clicked()
            {
                self.start_subdl_test();
            }
            if self.subdl_test_running {
                ui.spinner();
                ui.label("Testing…");
            }
        });
        ui.small("Free key: subdl.com -> account -> API (2,000 searches + 50 downloads/day).");
        ui.small(
            "Without a key, SubDL reports one clear line per search and the \
             other providers are unaffected. The key is stored in the local \
             config file (like the other API keys) and is never logged. \
             The built-in SubDL web-scraper site stays disabled as a \
             fallback only, so SubDL is never searched twice.",
        );
        if !self.subdl_test_result.is_empty() {
            let color = if self.subdl_test_ok {
                egui::Color32::from_rgb(50, 170, 80)
            } else {
                egui::Color32::from_rgb(210, 80, 60)
            };
            ui.colored_label(color, &self.subdl_test_result);
        }
        ui.separator();
        ui.strong("Subf2m");
        ui.small(
            "No key needed, Persian available: subf2m.co public pages are \
             searched directly (about 1 request/second). Full-season packs \
             are shown with a [season pack] badge; downloading one extracts \
             the wanted episode.",
        );
        ui.separator();
        ui.strong("OpenSubtitles");
        ui.label("OpenSubtitles API key (opensubtitles.com → Consumers):");
        ui.add(
            egui::TextEdit::singleline(&mut self.api_key_input)
                .password(true)
                .hint_text("your own API key"),
        );
        ui.label("OpenSubtitles username (optional, higher quota):");
        ui.text_edit_singleline(&mut self.username_input);
        ui.label("Password (session only, never saved):");
        ui.add(egui::TextEdit::singleline(&mut self.password_input).password(true));
    }

    /// Test the SubDL key currently in the form (before saving), using
    /// the current proxy settings, on a worker thread.
    fn start_subdl_test(&mut self) {
        if self.subdl_test_running {
            return;
        }
        self.subdl_test_running = true;
        self.subdl_test_result.clear();
        let key = self.subdl_key_input.trim().to_string();
        let proxy = self.config.proxy.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = sd_provider_subdl::test_api_key(&key, &proxy);
            let _ = tx.send(WorkerMessage::SubdlTestDone(result));
        });
    }

    /// Test the proxy settings currently in the form (before saving)
    /// on a worker thread.
    fn start_proxy_test(&mut self) {
        if self.proxy_test_running {
            return;
        }
        self.proxy_test_running = true;
        self.proxy_test_result.clear();
        let proxy = self.config.proxy.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = sd_net::test_proxy_with_fallback(&proxy).map(|report| {
                format!(
                    "Proxy test OK ({}): {:.0} ms{}, answered by {}",
                    proxy.display_masked(),
                    report.latency.as_secs_f64() * 1000.0,
                    report
                        .exit_ip
                        .map(|ip| format!(", exit IP {ip}"))
                        .unwrap_or_default(),
                    report.endpoint
                )
            });
            let _ = tx.send(WorkerMessage::ProxyTestDone(result));
        });
    }

    /// Probe the entered host/port to identify the proxy protocol
    /// (SOCKS5/HTTP/SOCKS4/nothing) on a worker thread. The result
    /// handler applies the detected type (and a suggested host, e.g.
    /// 127.0.0.1 instead of localhost) to the form.
    fn start_proxy_detect(&mut self) {
        if self.proxy_detect_running {
            return;
        }
        self.proxy_detect_running = true;
        self.proxy_test_result.clear();
        let host = self.config.proxy.host.clone();
        let port = self.config.proxy.port;
        let timeout =
            std::time::Duration::from_secs(self.config.proxy.connect_timeout_secs.clamp(1, 10));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let detection = sd_net::detect_proxy(&host, port, timeout);
            let _ = tx.send(WorkerMessage::ProxyDetectDone(detection));
        });
    }

    fn settings_network(&mut self, ui: &mut egui::Ui) {
        ui.heading("Network / Proxy");
        ui.label(
            "The proxy applies to ALL network traffic: providers, scraper \
             sites, translation and the update check. Changes take effect \
             on the next search/download without a restart (clients are \
             rebuilt per operation); press “Save settings” to persist them.",
        );
        ui.horizontal(|ui| {
            ui.strong("Current:");
            ui.label(proxy_status_label(&self.config.proxy));
        });
        ui.separator();
        ui.strong("Mode");
        for (mode, label) in [
            (ProxyMode::None, "None (direct)"),
            (ProxyMode::System, "System (env + OS proxy)"),
            (ProxyMode::Manual, "Manual"),
        ] {
            ui.radio_value(&mut self.config.proxy.mode, mode, label);
        }
        match self.config.proxy.mode {
            ProxyMode::None => {
                ui.small("Direct connections; environment/system proxy settings are ignored.");
            }
            ProxyMode::System => {
                ui.small(
                    "Uses HTTP_PROXY / HTTPS_PROXY / ALL_PROXY / NO_PROXY and, \
                     on Windows/macOS, the operating-system proxy settings.",
                );
            }
            ProxyMode::Manual => {}
        }
        ui.separator();
        ui.strong("Paste a proxy URL");
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.proxy_url_input)
                    .desired_width(420.0)
                    .hint_text("socks5h://user:pass@127.0.0.1:1080"),
            );
            if ui.button("Apply URL").clicked() {
                match ProxyConfig::parse_url(&self.proxy_url_input) {
                    Ok(mut parsed) => {
                        // Keep the user's bypass list / timeout.
                        parsed.no_proxy = self.config.proxy.no_proxy.clone();
                        parsed.connect_timeout_secs = self.config.proxy.connect_timeout_secs;
                        let masked = parsed.display_masked();
                        self.config.proxy = parsed;
                        self.proxy_url_error.clear();
                        self.proxy_url_input.clear();
                        self.log(format!("Proxy set from URL: {masked}"));
                    }
                    Err(e) => self.proxy_url_error = e,
                }
            }
        });
        if !self.proxy_url_error.is_empty() {
            ui.colored_label(egui::Color32::from_rgb(210, 80, 60), &self.proxy_url_error);
        }
        ui.separator();
        ui.strong("Manual proxy");
        let manual = self.config.proxy.mode == ProxyMode::Manual;
        ui.add_enabled_ui(manual, |ui| {
            egui::Grid::new("proxy_form")
                .num_columns(2)
                .spacing([10.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Type:");
                    let before = self.config.proxy.kind;
                    egui::ComboBox::from_id_salt("proxy_kind")
                        .selected_text(self.config.proxy.kind.label())
                        .show_ui(ui, |ui| {
                            for kind in ProxyKind::ALL {
                                ui.selectable_value(
                                    &mut self.config.proxy.kind,
                                    kind,
                                    kind.label(),
                                );
                            }
                        });
                    if self.config.proxy.kind != before
                        && !self.config.proxy.kind.supports_password()
                    {
                        // SOCKS4/4a cannot carry a password; clear it so
                        // the (disabled) field never blocks validation.
                        self.config.proxy.password.clear();
                    }
                    ui.end_row();

                    ui.label("Remote DNS:");
                    if self.config.proxy.kind.is_socks() {
                        let mut remote = self.config.proxy.kind.remote_dns();
                        if ui
                            .checkbox(&mut remote, "Proxy resolves hostnames (SOCKS4a / SOCKS5h)")
                            .changed()
                        {
                            self.config.proxy.kind = self.config.proxy.kind.with_remote_dns(remote);
                        }
                    } else {
                        ui.small("HTTP/HTTPS proxies always receive the target hostname.");
                    }
                    ui.end_row();

                    ui.label("Host:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.config.proxy.host)
                            .desired_width(280.0)
                            .hint_text("127.0.0.1 or proxy.example.com"),
                    );
                    ui.end_row();

                    ui.label("Port:");
                    ui.add(egui::DragValue::new(&mut self.config.proxy.port).range(1..=65535));
                    ui.end_row();

                    ui.label("Username:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.config.proxy.username)
                            .desired_width(280.0)
                            .hint_text(if self.config.proxy.kind.supports_password() {
                                "optional"
                            } else {
                                "SOCKS4 userid (optional)"
                            }),
                    );
                    ui.end_row();

                    ui.label("Password:");
                    ui.horizontal(|ui| {
                        let supports = self.config.proxy.kind.supports_password();
                        ui.add_enabled(
                            supports,
                            egui::TextEdit::singleline(&mut self.config.proxy.password)
                                .password(!self.proxy_show_password)
                                .desired_width(220.0),
                        );
                        ui.add_enabled_ui(supports, |ui| {
                            ui.checkbox(&mut self.proxy_show_password, "Show");
                        });
                    });
                    ui.end_row();
                    if !self.config.proxy.kind.supports_password() {
                        ui.label("");
                        ui.small(
                            "SOCKS4/SOCKS4a have no password — the username is \
                             sent as the userid only.",
                        );
                        ui.end_row();
                    }

                    ui.label("Bypass (no-proxy):");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.config.proxy.no_proxy)
                            .desired_width(320.0)
                            .hint_text("localhost,127.0.0.1"),
                    );
                    ui.end_row();
                    ui.label("");
                    ui.small(
                        "Comma-separated hosts/domains contacted directly. \
                         The default (localhost,127.0.0.1) keeps loopback direct.",
                    );
                    ui.end_row();

                    ui.label("Connect timeout:");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::DragValue::new(&mut self.config.proxy.connect_timeout_secs)
                                .range(1..=600),
                        );
                        ui.label("seconds");
                    });
                    ui.end_row();
                });
        });
        if !manual {
            ui.small("Select Manual above (or paste a proxy URL) to edit these fields.");
        }
        // Inline validation of the current form values.
        match self.config.proxy.validate() {
            Ok(()) => {
                if manual {
                    ui.colored_label(
                        egui::Color32::from_rgb(50, 170, 80),
                        format!(
                            "Proxy settings look valid: {}",
                            self.config.proxy.display_masked()
                        ),
                    );
                }
            }
            Err(e) => {
                ui.colored_label(egui::Color32::from_rgb(210, 80, 60), e);
            }
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            let valid = self.config.proxy.validate().is_ok();
            if ui
                .add_enabled(
                    valid && !self.proxy_test_running,
                    egui::Button::new("Test proxy"),
                )
                .clicked()
            {
                self.start_proxy_test();
            }
            if self.proxy_test_running {
                ui.spinner();
                ui.label("Testing…");
            }
            if ui
                .add_enabled(
                    manual
                        && !self.config.proxy.host.trim().is_empty()
                        && !self.proxy_detect_running,
                    egui::Button::new("Detect type"),
                )
                .clicked()
            {
                self.start_proxy_detect();
            }
            if self.proxy_detect_running {
                ui.spinner();
                ui.label("Probing…");
            }
            ui.small(format!(
                "Test endpoints (tried in order): {}",
                sd_net::TEST_ENDPOINTS.join(", ")
            ));
        });
        ui.small(
            "Tests the values currently in this form, before saving. Success \
             shows latency, the exit IP and which endpoint answered; \
             failures explain the likely cause (wrong type for the port, \
             nothing listening, authentication, dead upstream). If the \
             test fails, Detect type probes the port and sets the type for \
             you. To separate an app problem from a proxy-app problem, \
             verify outside the app in a terminal, e.g. \
             curl.exe --proxy socks5h://127.0.0.1:9080 https://api.ipify.org \
             (adjust type/port) — if curl fails too, the proxy app or its \
             upstream is the problem, not this app. Note: host localhost \
             is treated as 127.0.0.1, because localhost may resolve to ::1 \
             while local proxy apps listen IPv4-only.",
        );
        if !self.proxy_test_result.is_empty() {
            let color = if self.proxy_test_ok {
                egui::Color32::from_rgb(50, 170, 80)
            } else {
                egui::Color32::from_rgb(210, 80, 60)
            };
            ui.colored_label(color, &self.proxy_test_result);
        }
        ui.separator();
        ui.small(
            "The proxy password is stored in the local config file (like the \
             API keys; owner-only permissions on Unix) and is masked here \
             and in every log line. A manual proxy is fail-closed: if it is \
             invalid or unreachable, requests fail with a clear error — \
             there is no silent fallback to a direct connection.",
        );
    }

    fn settings_translation(&mut self, ui: &mut egui::Ui) {
        ui.heading("Translation");
        ui.label("Provider:");
        ui.radio_value(
            &mut self.config.translation_provider,
            "mymemory".to_string(),
            "MyMemory (free, no key)",
        );
        ui.radio_value(
            &mut self.config.translation_provider,
            "libretranslate".to_string(),
            "LibreTranslate (public mirrors / self-hosted)",
        );
        ui.separator();
        ui.strong("MyMemory");
        ui.label("Email (optional — raises free quota from ~5,000 to ~50,000 chars/day):");
        ui.text_edit_singleline(&mut self.mymemory_email_input);
        ui.separator();
        ui.strong("LibreTranslate");
        ui.label("Endpoint:");
        ui.text_edit_singleline(&mut self.config.libretranslate_endpoint);
        ui.horizontal_wrapped(|ui| {
            ui.label("Mirrors:");
            if sd_translate::LIBRE_MIRRORS.is_empty() {
                ui.small("(none bundled — type an endpoint above)");
            }
            for mirror in sd_translate::LIBRE_MIRRORS {
                if ui.small_button(*mirror).clicked() {
                    self.config.libretranslate_endpoint = mirror.to_string();
                }
            }
        });
        ui.label("API key (optional, some mirrors require one):");
        ui.add(egui::TextEdit::singleline(&mut self.libre_key_input).password(true));
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("Default source:");
            let mut filter = std::mem::take(&mut self.settings_source_filter);
            let include_auto = self.config.translation_provider == "libretranslate";
            language_combo(
                ui,
                "settings_source",
                &mut self.config.translate_source,
                &mut filter,
                include_auto,
            );
            self.settings_source_filter = filter;
            ui.label("Default target:");
            let mut filter = std::mem::take(&mut self.settings_target_filter);
            language_combo(
                ui,
                "settings_target",
                &mut self.config.translate_target,
                &mut filter,
                false,
            );
            self.settings_target_filter = filter;
        });
        ui.separator();
        ui.strong("Glossary");
        ui.label("One `find = replace` per line; applied to translated text.");
        ui.add(
            egui::TextEdit::multiline(&mut self.glossary_text)
                .desired_rows(6)
                .desired_width(420.0)
                .hint_text("e.g.  lightsaber = شمشیر نوری"),
        );
    }

    fn sites_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Subtitle sites (scrapers)");
        ui.label(
            "Public pages only — no login, CAPTCHA solving or paywall bypass. \
             Built-in sites ship disabled/unverified: enable one and Test search. \
             With no selectors, download links (.srt/.zip/.gz/.ass) are auto-extracted.",
        );
        ui.horizontal_wrapped(|ui| {
            ui.label("Test query:");
            ui.text_edit_singleline(&mut self.test_query);
            if ui.button("Import JSON…").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("JSON", &["json"])
                    .pick_file()
                {
                    match std::fs::read_to_string(&path)
                        .map_err(|e| e.to_string())
                        .and_then(|text| {
                            sd_scraper::import_sites_json(&text).map_err(|e| e.to_string())
                        }) {
                        Ok(sites) => {
                            let n = sites.len();
                            self.config.sites = sites;
                            self.config.sites_initialized = true;
                            self.save_config();
                            self.log(format!("Imported {n} site definition(s)"));
                        }
                        Err(e) => self.log(format!("Import failed: {e}")),
                    }
                }
            }
            if ui.button("Export JSON…").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("JSON", &["json"])
                    .set_file_name("subdownloader-sites.json")
                    .save_file()
                {
                    match sd_scraper::export_sites_json(&self.config.sites) {
                        Ok(json) => match std::fs::write(&path, json) {
                            Ok(()) => self.log(format!("Exported sites to {}", path.display())),
                            Err(e) => self.log(format!("Export failed: {e}")),
                        },
                        Err(e) => self.log(format!("Export failed: {e}")),
                    }
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Add site from example URL:");
            ui.add(
                egui::TextEdit::singleline(&mut self.example_url_input)
                    .desired_width(380.0)
                    .hint_text("paste a search-results URL, e.g. https://example.com/search?q=Inception"),
            );
            if ui.button("Derive template").clicked() {
                match sd_scraper::derive_template_from_example(&self.example_url_input) {
                    Some((template, name)) => {
                        self.site_form = SiteDefinition::default();
                        self.site_form.name = name;
                        self.site_form.search_url_template = template;
                        self.site_tv_template_input.clear();
                        self.site_movie_template_input.clear();
                        self.editing_site = None;
                        self.log(
                            "Template derived from example URL — review the form below, then Add site"
                                .into(),
                        );
                    }
                    None => self.log(
                        "Could not derive a template from that URL (no recognisable query term)"
                            .into(),
                    ),
                }
            }
        });
        ui.separator();

        let mut action: Option<SiteAction> = None;
        egui::ScrollArea::vertical()
            .id_salt("sites_list")
            .max_height(260.0)
            .show(ui, |ui| {
                for (idx, site) in self.config.sites.iter().enumerate() {
                    ui.group(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            let mut enabled = site.enabled;
                            if ui.checkbox(&mut enabled, "").changed() {
                                action = Some(SiteAction::Toggle(idx, enabled));
                            }
                            ui.strong(sd_scraper::site_display_name(site));
                            if site.builtin {
                                ui.label("[built-in]");
                            }
                            if site.verified {
                                ui.colored_label(
                                    egui::Color32::from_rgb(50, 170, 80),
                                    "[verified]",
                                );
                            } else {
                                ui.colored_label(
                                    egui::Color32::from_rgb(200, 140, 50),
                                    "[unverified]",
                                );
                            }
                            if ui.button("Test search").clicked() {
                                action = Some(SiteAction::Test(idx));
                            }
                            if ui.button("Edit").clicked() {
                                action = Some(SiteAction::Edit(idx));
                            }
                            if ui.button("Delete").clicked() {
                                action = Some(SiteAction::Delete(idx));
                            }
                        });
                        ui.label(&site.search_url_template);
                        if let Some(tv) = &site.tv_search_url_template {
                            ui.small(format!("TV: {tv}"));
                        }
                        if let Some(movie) = &site.movie_search_url_template {
                            ui.small(format!("Movie: {movie}"));
                        }
                        if !site.notes.is_empty() {
                            ui.small(&site.notes);
                        }
                    });
                }
            });
        match action {
            Some(SiteAction::Toggle(idx, enabled)) => {
                self.config.sites[idx].enabled = enabled;
                self.save_config();
            }
            Some(SiteAction::Test(idx)) => {
                let def = self.config.sites[idx].clone();
                self.test_site(def);
            }
            Some(SiteAction::Edit(idx)) => {
                self.site_form = self.config.sites[idx].clone();
                self.site_tv_template_input = self
                    .site_form
                    .tv_search_url_template
                    .clone()
                    .unwrap_or_default();
                self.site_movie_template_input = self
                    .site_form
                    .movie_search_url_template
                    .clone()
                    .unwrap_or_default();
                self.site_delay_input = self.site_form.delay_ms.to_string();
                self.editing_site = Some(idx);
            }
            Some(SiteAction::Delete(idx)) => {
                let removed = self.config.sites.remove(idx);
                self.config.sites_initialized = true;
                self.editing_site = None;
                self.save_config();
                self.log(format!("Deleted site {}", removed.name));
            }
            None => {}
        }

        if !self.test_output.is_empty() {
            ui.separator();
            ui.strong("Test result");
            egui::ScrollArea::vertical()
                .id_salt("test_output")
                .max_height(110.0)
                .show(ui, |ui| {
                    ui.label(&self.test_output);
                });
        }

        ui.separator();
        ui.heading(if self.editing_site.is_some() {
            "Edit site"
        } else {
            "Add site"
        });
        ui.label(
            "Search URL placeholders: {query} {title} {year} {season} {episode} \
             {imdb} {hash} {lang} {lang3} {lang_name}. TV/movie templates are \
             optional overrides used when season/episode or a year is known. \
             Leave selectors empty for zero-config mode.",
        );
        egui::Grid::new("site_form").num_columns(2).show(ui, |ui| {
            let f = &mut self.site_form;
            ui.label("Name");
            ui.text_edit_singleline(&mut f.name);
            ui.end_row();
            ui.label("Base URL");
            ui.text_edit_singleline(&mut f.base_url);
            ui.end_row();
            ui.label("Search URL template");
            ui.text_edit_singleline(&mut f.search_url_template);
            ui.end_row();
            ui.label("TV search URL template");
            ui.text_edit_singleline(&mut self.site_tv_template_input);
            ui.end_row();
            ui.label("Movie search URL template");
            ui.text_edit_singleline(&mut self.site_movie_template_input);
            ui.end_row();
            ui.label("Row selector (CSS)");
            ui.text_edit_singleline(&mut f.row_selector);
            ui.end_row();
            ui.label("Title selector");
            ui.text_edit_singleline(&mut f.title_selector);
            ui.end_row();
            ui.label("Link selector");
            ui.text_edit_singleline(&mut f.link_selector);
            ui.end_row();
            ui.label("Language selector");
            ui.text_edit_singleline(&mut f.language_selector);
            ui.end_row();
            ui.label("Downloads selector");
            ui.text_edit_singleline(&mut f.downloads_selector);
            ui.end_row();
            ui.label("Download-link selector");
            ui.text_edit_singleline(&mut f.download_link_selector);
            ui.end_row();
            ui.label("Result regex (named groups)");
            ui.text_edit_singleline(&mut f.result_regex);
            ui.end_row();
            ui.label("Download regex");
            ui.text_edit_singleline(&mut f.download_regex);
            ui.end_row();
            ui.label("Download URL template");
            ui.text_edit_singleline(&mut f.download_url_template);
            ui.end_row();
            ui.label("Notes");
            ui.text_edit_singleline(&mut f.notes);
            ui.end_row();
            ui.label("Delay between requests (ms)");
            ui.text_edit_singleline(&mut self.site_delay_input);
            ui.end_row();
            ui.label("Follow detail page");
            ui.checkbox(&mut f.detail_step, "");
            ui.end_row();
            ui.label("Enabled");
            ui.checkbox(&mut f.enabled, "");
            ui.end_row();
        });
        ui.horizontal(|ui| {
            if ui
                .button(if self.editing_site.is_some() {
                    "Save site"
                } else {
                    "Add site"
                })
                .clicked()
            {
                if self.site_form.name.trim().is_empty()
                    || self.site_form.search_url_template.trim().is_empty()
                {
                    self.log("Site needs a name and a search URL template".into());
                } else {
                    self.site_form.delay_ms = self.site_delay_input.trim().parse().unwrap_or(1000);
                    let opt = |s: &str| {
                        let s = s.trim();
                        if s.is_empty() {
                            None
                        } else {
                            Some(s.to_string())
                        }
                    };
                    self.site_form.tv_search_url_template = opt(&self.site_tv_template_input);
                    self.site_form.movie_search_url_template = opt(&self.site_movie_template_input);
                    let def = self.site_form.clone();
                    match self.editing_site {
                        Some(idx) if idx < self.config.sites.len() => {
                            self.config.sites[idx] = def;
                        }
                        _ => self.config.sites.push(def),
                    }
                    self.config.sites_initialized = true;
                    self.editing_site = None;
                    self.site_form = SiteDefinition::default();
                    self.site_tv_template_input.clear();
                    self.site_movie_template_input.clear();
                    self.save_config();
                    self.log("Site saved".into());
                }
            }
            if ui.button("Test form").clicked() {
                let mut def = self.site_form.clone();
                def.delay_ms = self.site_delay_input.trim().parse().unwrap_or(1000);
                self.test_site(def);
            }
            if self.editing_site.is_some() && ui.button("Cancel edit").clicked() {
                self.editing_site = None;
                self.site_form = SiteDefinition::default();
                self.site_tv_template_input.clear();
                self.site_movie_template_input.clear();
            }
        });
    }

    // -------------------------------------------------------- translate page

    fn translated_subtitle(&self) -> Option<Subtitle> {
        let sub = self.translate.subtitle.as_ref()?;
        let mut out = clone_subtitle(sub);
        for (i, cue) in out.cues.iter_mut().enumerate() {
            if let Some(Some(text)) = self.translate.translated.get(i) {
                cue.text = text.clone();
            }
        }
        Some(out)
    }

    fn encoding_page(&mut self, ui: &mut egui::Ui) {
        let lang = self.config.ui_language.clone();
        ui.heading(tr(&lang, "encoding_tab"));
        ui.label(
            "Convert subtitle/text files between encodings (e.g. windows-1256 → utf-8). \
             Detection runs when a file is added; check the preview before converting.",
        );
        // ---- add / clear / undo ----
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_sized([150.0, 34.0], egui::Button::new(tr(&lang, "add_files")))
                .clicked()
            {
                if let Some(files) = rfd::FileDialog::new()
                    .add_filter("Subtitles & text", ENCODING_EXTENSIONS)
                    .add_filter("All files", &["*"])
                    .pick_files()
                {
                    self.add_encoding_paths(files);
                }
            }
            if ui
                .add_sized([150.0, 34.0], egui::Button::new(tr(&lang, "add_folder")))
                .clicked()
            {
                if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                    self.add_encoding_paths(vec![folder]);
                }
            }
            ui.checkbox(&mut self.encoding.recursive, "Include subfolders");
            if ui
                .add_enabled(
                    !self.encoding.rows.is_empty() && !self.encoding.converting,
                    egui::Button::new(tr(&lang, "clear")),
                )
                .clicked()
            {
                self.encoding.rows.clear();
                self.encoding.summary.clear();
            }
            let undo_count = self.encoding.last_batch_backups.len();
            if ui
                .add_enabled(
                    undo_count > 0 && !self.encoding.converting,
                    egui::Button::new(format!("Undo last batch ({undo_count} backup(s))")),
                )
                .clicked()
            {
                self.undo_encoding_batch();
            }
        });
        ui.small(
            "…or drag & drop files/folders onto this page. Folder scans pick up: \
             srt, vtt, ass, ssa, sbv, sub, ttml, dfxp, mpl2, jss, txt, html, htm, xml.",
        );
        ui.separator();
        // ---- conversion controls ----
        ui.horizontal_wrapped(|ui| {
            ui.label("Target encoding:");
            let mut filter = std::mem::take(&mut self.encoding.target_filter);
            encoding_combo(
                ui,
                "encoding_target",
                &self.encodings,
                &mut self.encoding.target,
                &mut filter,
                true,
            );
            self.encoding.target_filter = filter;
            ui.checkbox(&mut self.encoding.bom, "BOM");
            ui.label("Line endings:");
            egui::ComboBox::from_id_salt("encoding_line_endings")
                .selected_text(match self.encoding.line_endings {
                    EncLineEndings::Keep => "Keep",
                    EncLineEndings::Crlf => "CRLF (Windows)",
                    EncLineEndings::Lf => "LF (Unix)",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut self.encoding.line_endings,
                        EncLineEndings::Keep,
                        "Keep",
                    );
                    ui.selectable_value(
                        &mut self.encoding.line_endings,
                        EncLineEndings::Crlf,
                        "CRLF (Windows)",
                    );
                    ui.selectable_value(
                        &mut self.encoding.line_endings,
                        EncLineEndings::Lf,
                        "LF (Unix)",
                    );
                });
            ui.label("Unmappable chars:");
            egui::ComboBox::from_id_salt("encoding_unmappable")
                .selected_text(match self.encoding.unmappable {
                    EncUnmappable::ReplaceQuestion => "Replace with ?",
                    EncUnmappable::HtmlEntity => "HTML entity (&#…;)",
                    EncUnmappable::Skip => "Skip",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut self.encoding.unmappable,
                        EncUnmappable::ReplaceQuestion,
                        "Replace with ?",
                    );
                    ui.selectable_value(
                        &mut self.encoding.unmappable,
                        EncUnmappable::HtmlEntity,
                        "HTML entity (&#…;)",
                    );
                    ui.selectable_value(&mut self.encoding.unmappable, EncUnmappable::Skip, "Skip");
                });
            ui.checkbox(
                &mut self.encoding.skip_already_target,
                "Skip files already in target encoding",
            );
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Output:");
            ui.radio_value(
                &mut self.encoding.output_mode,
                EncOutputMode::InPlaceBackup,
                if self.config.encoding_backup {
                    "In place (with .bak backup)"
                } else {
                    "In place (backup off in Settings)"
                },
            );
            ui.radio_value(
                &mut self.encoding.output_mode,
                EncOutputMode::Suffix,
                "Same folder + suffix",
            );
            ui.add_enabled(
                self.encoding.output_mode == EncOutputMode::Suffix,
                egui::TextEdit::singleline(&mut self.encoding.suffix).desired_width(70.0),
            );
            ui.radio_value(
                &mut self.encoding.output_mode,
                EncOutputMode::OutputFolder,
                "Output folder",
            );
            if ui
                .add_enabled(
                    self.encoding.output_mode == EncOutputMode::OutputFolder,
                    egui::Button::new("Choose folder…"),
                )
                .clicked()
            {
                if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                    self.encoding.output_folder = Some(folder);
                }
            }
            if self.encoding.output_mode == EncOutputMode::OutputFolder {
                match &self.encoding.output_folder {
                    Some(folder) => {
                        ui.label(folder.display().to_string());
                    }
                    None => {
                        ui.colored_label(
                            egui::Color32::from_rgb(220, 160, 40),
                            "(no folder chosen)",
                        );
                    }
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            let can_convert = !self.encoding.rows.is_empty() && !self.encoding.converting;
            if ui
                .add_enabled(
                    can_convert,
                    egui::Button::new(tr(&lang, "convert_all")).min_size(egui::vec2(170.0, 36.0)),
                )
                .clicked()
            {
                self.start_encoding_convert(None, false);
            }
            if self.encoding.converting {
                let (done, total) = self.encoding.progress;
                let frac = if total > 0 {
                    done as f32 / total as f32
                } else {
                    0.0
                };
                ui.add(
                    egui::ProgressBar::new(frac)
                        .desired_width(260.0)
                        .text(format!("{done}/{total} files")),
                );
                ui.spinner();
            }
            ui.small(format!(
                "{} file(s) · low-confidence threshold {}% (Settings → Encoding)",
                self.encoding.rows.len(),
                self.config.encoding_low_confidence_threshold
            ));
        });
        if !self.encoding.summary.is_empty() {
            ui.strong(&self.encoding.summary);
        }
        ui.separator();
        // ---- file table ----
        if self.encoding.rows.is_empty() {
            ui.label(
                "No files yet — use Add Files… / Add Folder… above, or drag & drop files here.",
            );
            return;
        }
        let threshold = self.config.encoding_low_confidence_threshold;
        let converting = self.encoding.converting;
        let encodings = self.encodings.clone();
        let mut rows = std::mem::take(&mut self.encoding.rows);
        enum RowAction {
            Remove(PathBuf),
            ConvertAnyway(PathBuf),
        }
        let mut actions: Vec<RowAction> = Vec::new();
        egui::ScrollArea::vertical()
            .id_salt("encoding_rows")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new("encoding_grid")
                    .striped(true)
                    .num_columns(7)
                    .min_col_width(105.0)
                    .spacing([10.0, 6.0])
                    .show(ui, |ui| {
                        for header in [
                            "File",
                            "Size",
                            "Detected",
                            "Source encoding",
                            "Preview",
                            "Status / result",
                            "",
                        ] {
                            ui.strong(header);
                        }
                        ui.end_row();
                        for row in &mut rows {
                            let name = row
                                .path
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_else(|| row.path.display().to_string());
                            ui.label(name).on_hover_text(row.path.display().to_string());
                            ui.label(format_bytes(row.size));
                            ui.vertical(|ui| {
                                let hover = if row.alternatives.is_empty() {
                                    row.reason.clone()
                                } else {
                                    format!("{}\nAlternatives: {}", row.reason, row.alternatives)
                                };
                                ui.colored_label(
                                    detection_color(row.confidence, threshold),
                                    format!("{} ({}%)", row.detected, row.confidence),
                                )
                                .on_hover_text(hover);
                                if row.mojibake {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(220, 140, 40),
                                        "double-encoded — will fix",
                                    );
                                }
                            });
                            let source_before = row.source.clone();
                            encoding_combo(
                                ui,
                                &format!("encoding_source_{}", row.path.display()),
                                &encodings,
                                &mut row.source,
                                &mut row.source_filter,
                                false,
                            );
                            if row.source != source_before {
                                row.refresh(false);
                                row.needs_confirmation = false;
                                if row.status.starts_with("low confidence") {
                                    row.status.clear();
                                }
                            }
                            ui.small(visual_rtl_lines(&row.preview));
                            ui.vertical(|ui| {
                                if row.status.is_empty() {
                                    ui.small("ready");
                                } else {
                                    ui.label(&row.status);
                                }
                                if row.needs_confirmation && !converting {
                                    if ui.small_button("Convert anyway").clicked() {
                                        actions.push(RowAction::ConvertAnyway(row.path.clone()));
                                    }
                                }
                            });
                            if ui
                                .add_enabled(!converting, egui::Button::new("Remove"))
                                .on_hover_text("Remove from list")
                                .clicked()
                            {
                                actions.push(RowAction::Remove(row.path.clone()));
                            }
                            ui.end_row();
                        }
                    });
            });
        self.encoding.rows = rows;
        for action in actions {
            match action {
                RowAction::Remove(path) => {
                    self.encoding.rows.retain(|r| r.path != path);
                }
                RowAction::ConvertAnyway(path) => {
                    self.start_encoding_convert(Some(path), true);
                }
            }
        }
    }

    fn translate_page(&mut self, ui: &mut egui::Ui) {
        ui.heading("Translate / Convert");
        ui.horizontal_wrapped(|ui| {
            if ui.button("Open subtitle file…").clicked() {
                if let Some(path) = subtitle_file_filter().pick_file() {
                    self.load_translate_path(path, None, None);
                }
            }
            match &self.translate.path {
                Some(p) => {
                    let n = self
                        .translate
                        .subtitle
                        .as_ref()
                        .map(|s| s.cues.len())
                        .unwrap_or(0);
                    ui.label(format!("{} ({n} cue(s))", p.display()));
                    if let Some((encoding, confidence)) = &self.translate.detected_encoding {
                        ui.colored_label(
                            detection_color(
                                *confidence,
                                self.config.encoding_low_confidence_threshold,
                            ),
                            format!("Encoding: {encoding} ({confidence}%)"),
                        );
                    }
                }
                None => {
                    ui.label("No file open yet.");
                }
            }
        });
        ui.separator();

        let libre = self.translate.provider == "libretranslate";
        ui.horizontal_wrapped(|ui| {
            ui.label("Provider:");
            ui.radio_value(
                &mut self.translate.provider,
                "mymemory".to_string(),
                "MyMemory",
            );
            ui.radio_value(
                &mut self.translate.provider,
                "libretranslate".to_string(),
                "LibreTranslate",
            );
            ui.separator();
            ui.label("From:");
            let mut filter = std::mem::take(&mut self.translate.source_filter);
            language_combo(
                ui,
                "translate_source",
                &mut self.translate.source,
                &mut filter,
                libre,
            );
            self.translate.source_filter = filter;
            ui.label("To:");
            let mut filter = std::mem::take(&mut self.translate.target_filter);
            language_combo(
                ui,
                "translate_target",
                &mut self.translate.target,
                &mut filter,
                false,
            );
            self.translate.target_filter = filter;
        });
        if libre {
            ui.small(format!(
                "Endpoint: {} (change in Settings → Translation). Auto-detect source is available.",
                self.config.libretranslate_endpoint
            ));
        } else {
            ui.small(
                "MyMemory free quota: ~5,000 chars/day anonymous, ~50,000 with an email \
                 (Settings → Translation). Results are cached on disk.",
            );
        }

        ui.horizontal(|ui| {
            let can_translate =
                self.translate.subtitle.is_some() && !self.translate.running && !self.busy;
            if ui
                .add_enabled(
                    can_translate,
                    egui::Button::new(tr(&self.config.ui_language, "translate")),
                )
                .clicked()
            {
                self.start_translation();
            }
            if self.translate.running {
                if ui.button("Cancel").clicked() {
                    self.translate.cancel.store(true, Ordering::Relaxed);
                    self.log("Cancelling translation …".into());
                }
                let (done, total) = self.translate.progress;
                let frac = if total > 0 {
                    done as f32 / total as f32
                } else {
                    0.0
                };
                ui.add(
                    egui::ProgressBar::new(frac)
                        .desired_width(260.0)
                        .text(format!("{done}/{total} cues")),
                );
                ui.spinner();
            }
        });
        if !self.translate.note.is_empty() {
            ui.colored_label(egui::Color32::from_rgb(50, 170, 80), &self.translate.note);
        }
        if !self.translate.error.is_empty() {
            ui.colored_label(
                egui::Color32::from_rgb(210, 80, 60),
                format!("Translation error: {}", self.translate.error),
            );
        }

        // Side-by-side preview (capped render).
        if let Some(sub) = &self.translate.subtitle {
            let total = sub.cues.len();
            let cap = 500usize;
            ui.separator();
            ui.strong(format!(
                "Preview: original | translated{}",
                if total > cap {
                    format!(" (showing first {cap} of {total} cues)")
                } else {
                    String::new()
                }
            ));
            let rows: Vec<(String, String, String)> = sub
                .cues
                .iter()
                .take(cap)
                .enumerate()
                .map(|(i, cue)| {
                    let translated = self
                        .translate
                        .translated
                        .get(i)
                        .and_then(|t| t.clone())
                        .unwrap_or_default();
                    (
                        format_time_ms(cue.start_ms),
                        visual_rtl(&cue.text),
                        visual_rtl(&translated),
                    )
                })
                .collect();
            egui::ScrollArea::vertical()
                .id_salt("translate_preview")
                .max_height(300.0)
                .show(ui, |ui| {
                    egui::Grid::new("translate_grid")
                        .striped(true)
                        .num_columns(3)
                        .show(ui, |ui| {
                            for (time, original, translated) in &rows {
                                ui.label(time);
                                ui.label(original);
                                ui.label(translated);
                                ui.end_row();
                            }
                        });
                });
        }

        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label("Save translated as:");
            format_combo(
                ui,
                "translate_save_format",
                &mut self.translate.save_format,
                true,
            );
            let has_result = self.translate.translated.iter().any(|t| t.is_some());
            if ui
                .add_enabled(has_result, egui::Button::new("Save As…"))
                .clicked()
            {
                if let Some(out) = self.translated_subtitle() {
                    let stem = self
                        .translate
                        .path
                        .as_ref()
                        .and_then(|p| p.file_stem())
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| "subtitle".into());
                    let default_name = format!(
                        "{stem}.{}.{}",
                        self.translate.target,
                        self.translate.save_format.extension()
                    );
                    if let Some(path) = subtitle_file_filter()
                        .set_file_name(&default_name)
                        .save_file()
                    {
                        let mut out = out;
                        self.apply_stamp(&mut out);
                        match out.save_to(&path, self.translate.save_format) {
                            Ok(()) => self.log(format!("Saved {}", path.display())),
                            Err(e) => self.log(format!("Could not save {}: {e}", path.display())),
                        }
                    }
                }
            }
            if ui
                .add_enabled(has_result, egui::Button::new("Open result in Editor"))
                .clicked()
            {
                if let Some(out) = self.translated_subtitle() {
                    self.request_open_editor_loaded(out, None);
                }
            }
        });

        ui.separator();
        ui.strong("Convert only (no translation)");
        ui.horizontal_wrapped(|ui| {
            ui.label("Format:");
            format_combo(
                ui,
                "convert_format",
                &mut self.translate.convert_format,
                false,
            );
            ui.label("Shift (ms):");
            ui.add(egui::TextEdit::singleline(&mut self.translate.shift_input).desired_width(70.0));
            ui.label("FPS from:");
            ui.add(egui::TextEdit::singleline(&mut self.translate.fps_from).desired_width(60.0));
            ui.label("to:");
            ui.add(egui::TextEdit::singleline(&mut self.translate.fps_to).desired_width(60.0));
            ui.checkbox(&mut self.translate.strip_tags, "Strip formatting tags");
            if ui
                .add_enabled(
                    self.translate.subtitle.is_some(),
                    egui::Button::new("Convert & Save…"),
                )
                .clicked()
            {
                self.convert_and_save();
            }
        });
        ui.small(
            "Shift/fps changes apply only when the values differ from neutral (0 ms, equal fps).",
        );
    }

    fn convert_and_save(&mut self) {
        let Some(sub) = &self.translate.subtitle else {
            return;
        };
        let mut out = clone_subtitle(sub);
        let shift: i64 = self.translate.shift_input.trim().parse().unwrap_or(0);
        if shift != 0 {
            out.shift_ms(shift, None);
        }
        let from: f64 = self.translate.fps_from.trim().parse().unwrap_or(0.0);
        let to: f64 = self.translate.fps_to.trim().parse().unwrap_or(0.0);
        if from > 0.0 && to > 0.0 && (from - to).abs() > f64::EPSILON {
            out.fps_convert(from, to);
        }
        if self.translate.strip_tags {
            out.strip_tags();
        }
        let stem = self
            .translate
            .path
            .as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "subtitle".into());
        let default_name = format!("{stem}.{}", self.translate.convert_format.extension());
        if let Some(path) = subtitle_file_filter()
            .set_file_name(&default_name)
            .save_file()
        {
            self.apply_stamp(&mut out);
            match out.save_to(&path, self.translate.convert_format) {
                Ok(()) => self.log(format!(
                    "Converted (shift {shift} ms, fps {from}→{to}, strip-tags {}) and saved {}",
                    self.translate.strip_tags,
                    path.display()
                )),
                Err(e) => self.log(format!("Could not save {}: {e}", path.display())),
            }
        }
    }

    // ----------------------------------------------------------- editor page

    fn editor_page(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.heading(format!(
                "Subtitle Editor{}",
                if self.editor_state.dirty {
                    " ● unsaved"
                } else {
                    ""
                }
            ));
            if ui.button("Open…").clicked() {
                if let Some(path) = subtitle_file_filter().pick_file() {
                    self.request_open_editor_path(path);
                }
            }
            match &self.editor_state.path {
                Some(p) => {
                    ui.label(format!(
                        "{} ({} cue(s))",
                        p.display(),
                        self.editor_state.cue_count()
                    ));
                }
                None => {
                    if self.editor_state.editor.is_some() {
                        ui.label(format!(
                            "(unsaved, {} cue(s))",
                            self.editor_state.cue_count()
                        ));
                    } else {
                        ui.label(
                            "No subtitle open — use Open… or File → Open Subtitle for Editing…",
                        );
                    }
                }
            }
        });
        if self.editor_state.editor.is_none() {
            return;
        }
        if let Some(editor) = &self.editor_state.editor {
            let info = editor.subtitle().info();
            ui.label(format!(
                "Format: {} · {} cue(s) · first {} · last {} · span {:.1}s · avg CPS {:.1} · max CPS {:.1} · empty {} · overlaps {}",
                self.editor_state.save_format.name(),
                info.cue_count,
                format_time_ms(info.first_ms),
                format_time_ms(info.last_ms),
                info.span_ms as f64 / 1000.0,
                info.avg_cps,
                info.max_cps,
                info.empty_cues,
                info.overlaps
            ));
        }
        if let Some((encoding, confidence)) = &self.editor_state.detected_encoding {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    detection_color(*confidence, self.config.encoding_low_confidence_threshold),
                    format!("Encoding: {encoding} ({confidence}%)"),
                );
                ui.small(format!(
                    "Saving writes {} (change beside Save As…).",
                    self.editor_state.save_encoding
                ));
            });
        }
        self.sync_panel_ui(ui);

        // Toolbar.
        enum EditorToolbarAction {
            Undo,
            Redo,
            ShiftAll,
            ShiftSelected,
            ReplaceAll,
            Validate,
            Save,
            SaveAs,
        }
        let mut toolbar_action: Option<EditorToolbarAction> = None;
        ui.horizontal_wrapped(|ui| {
            let (can_undo, can_redo) = self
                .editor_state
                .editor
                .as_ref()
                .map(|e| (e.can_undo(), e.can_redo()))
                .unwrap_or((false, false));
            if ui
                .add_enabled(can_undo, egui::Button::new("Undo"))
                .clicked()
            {
                toolbar_action = Some(EditorToolbarAction::Undo);
            }
            if ui
                .add_enabled(can_redo, egui::Button::new("Redo"))
                .clicked()
            {
                toolbar_action = Some(EditorToolbarAction::Redo);
            }
            ui.separator();
            ui.label("Shift (ms):");
            ui.add(
                egui::TextEdit::singleline(&mut self.editor_state.shift_input).desired_width(70.0),
            );
            if ui.button("Shift all").clicked() {
                toolbar_action = Some(EditorToolbarAction::ShiftAll);
            }
            if ui
                .add_enabled(
                    self.editor_state.selected.is_some(),
                    egui::Button::new("Shift selected"),
                )
                .clicked()
            {
                toolbar_action = Some(EditorToolbarAction::ShiftSelected);
            }
            ui.separator();
            ui.label("Find:");
            ui.add(
                egui::TextEdit::singleline(&mut self.editor_state.find_input).desired_width(120.0),
            );
            ui.label("Replace:");
            ui.add(
                egui::TextEdit::singleline(&mut self.editor_state.replace_input)
                    .desired_width(120.0),
            );
            ui.checkbox(&mut self.editor_state.case_sensitive, "Case");
            if ui.button("Replace all").clicked() {
                toolbar_action = Some(EditorToolbarAction::ReplaceAll);
            }
            ui.separator();
            if ui.button("Validate").clicked() {
                toolbar_action = Some(EditorToolbarAction::Validate);
            }
            ui.label("Format:");
            format_combo(
                ui,
                "editor_save_format",
                &mut self.editor_state.save_format,
                false,
            );
            ui.label("Save encoding:");
            let mut filter = std::mem::take(&mut self.editor_state.save_encoding_filter);
            encoding_combo(
                ui,
                "editor_save_encoding",
                &self.encodings,
                &mut self.editor_state.save_encoding,
                &mut filter,
                true,
            );
            self.editor_state.save_encoding_filter = filter;
            if ui.button(tr(&self.config.ui_language, "save")).clicked() {
                toolbar_action = Some(EditorToolbarAction::Save);
            }
            if ui.button("Save As…").clicked() {
                toolbar_action = Some(EditorToolbarAction::SaveAs);
            }
        });
        match toolbar_action {
            Some(EditorToolbarAction::Undo) => {
                self.commit_editor_buffers();
                if let Some(e) = &mut self.editor_state.editor {
                    e.undo();
                }
                self.editor_state.dirty = true;
                self.editor_state.rebuild_buffers();
            }
            Some(EditorToolbarAction::Redo) => {
                self.commit_editor_buffers();
                if let Some(e) = &mut self.editor_state.editor {
                    e.redo();
                }
                self.editor_state.dirty = true;
                self.editor_state.rebuild_buffers();
            }
            Some(EditorToolbarAction::ShiftAll) | Some(EditorToolbarAction::ShiftSelected) => {
                let selected_only =
                    matches!(toolbar_action, Some(EditorToolbarAction::ShiftSelected));
                self.commit_editor_buffers();
                let delta: i64 = self.editor_state.shift_input.trim().parse().unwrap_or(0);
                let range = if selected_only {
                    self.editor_state.selected.map(|i| (i, i + 1))
                } else {
                    None
                };
                if delta != 0 {
                    if let Some(e) = &mut self.editor_state.editor {
                        e.shift_ms(delta, range);
                    }
                    self.editor_state.dirty = true;
                    self.editor_state.rebuild_buffers();
                    self.log(format!(
                        "Shifted {} by {delta} ms",
                        if selected_only {
                            "selected cue"
                        } else {
                            "all cues"
                        }
                    ));
                }
            }
            Some(EditorToolbarAction::ReplaceAll) => {
                self.commit_editor_buffers();
                let find = self.editor_state.find_input.clone();
                let replace = self.editor_state.replace_input.clone();
                let case = self.editor_state.case_sensitive;
                if find.is_empty() {
                    self.log("Find text is empty".into());
                } else {
                    let n = self
                        .editor_state
                        .editor
                        .as_mut()
                        .map(|e| e.replace_all(&find, &replace, case))
                        .unwrap_or(0);
                    if n > 0 {
                        self.editor_state.dirty = true;
                        self.editor_state.rebuild_buffers();
                    }
                    self.log(format!("Replaced {n} occurrence(s)"));
                }
            }
            Some(EditorToolbarAction::Validate) => {
                self.commit_editor_buffers();
                let issues = self
                    .editor_state
                    .editor
                    .as_ref()
                    .map(|e| {
                        e.subtitle()
                            .validate()
                            .into_iter()
                            .map(|i| (i.cue_index, i.message))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                self.log(format!("Validation: {} issue(s)", issues.len()));
                self.editor_state.issues = issues;
            }
            Some(EditorToolbarAction::Save) => {
                self.save_editor(false);
            }
            Some(EditorToolbarAction::SaveAs) => {
                self.save_editor(true);
            }
            None => {}
        }

        // Validation issues.
        if !self.editor_state.issues.is_empty() {
            ui.separator();
            ui.strong(format!(
                "Validation issues ({}) — click to jump",
                self.editor_state.issues.len()
            ));
            let mut jump: Option<usize> = None;
            egui::ScrollArea::vertical()
                .id_salt("editor_issues")
                .max_height(90.0)
                .show(ui, |ui| {
                    for (idx, message) in &self.editor_state.issues {
                        if ui
                            .selectable_label(
                                self.editor_state.selected == Some(*idx),
                                format!("Cue {}: {}", idx + 1, message),
                            )
                            .clicked()
                        {
                            jump = Some(*idx);
                        }
                    }
                });
            if let Some(idx) = jump {
                self.editor_state.selected = Some(idx);
                self.editor_state.pending_scroll = Some(idx);
            }
        }

        ui.separator();
        ui.horizontal(|ui| {
            ui.label("  #");
            ui.add_space(28.0);
            ui.label("Start");
            ui.add_space(52.0);
            ui.label("End");
            ui.add_space(56.0);
            ui.label("Dur");
            ui.add_space(28.0);
            ui.label("Text (logical order; RTL displays LTR — see About)");
            ui.add_space(180.0);
            ui.label("CPS");
        });

        // Cue table (virtualised rows; usable with thousands of cues).
        enum CueAction {
            InsertAfter(usize),
            Delete(usize),
            Split(usize),
            Merge(usize),
            Select(usize),
        }
        let mut cue_action: Option<CueAction> = None;
        let row_height = 58.0;
        let count = self.editor_state.cue_count();
        let mut scroll_area = egui::ScrollArea::vertical().id_salt("editor_cues");
        if let Some(idx) = self.editor_state.pending_scroll.take() {
            scroll_area = scroll_area.vertical_scroll_offset(idx as f32 * row_height);
        }
        let st = &mut self.editor_state;
        scroll_area.show_rows(ui, row_height, count, |ui, range| {
            for i in range {
                let (duration, cps) = st
                    .editor
                    .as_ref()
                    .and_then(|e| e.subtitle().cues.get(i))
                    .map(|c| (c.duration_ms(), c.cps()))
                    .unwrap_or((0, 0.0));
                ui.horizontal(|ui| {
                    let selected = st.selected == Some(i);
                    if ui
                        .selectable_label(selected, format!("{}", i + 1))
                        .clicked()
                    {
                        cue_action = Some(CueAction::Select(i));
                    }
                    ui.add(egui::TextEdit::singleline(&mut st.start_bufs[i]).desired_width(84.0));
                    ui.add(egui::TextEdit::singleline(&mut st.end_bufs[i]).desired_width(84.0));
                    ui.label(format!("{:.1}s", duration as f64 / 1000.0));
                    let text_resp = ui.add(
                        egui::TextEdit::multiline(&mut st.text_bufs[i])
                            .desired_width(430.0)
                            .desired_rows(2),
                    );
                    if text_resp.changed() {
                        st.dirty = true;
                    }
                    let cps_color = if cps > 25.0 {
                        egui::Color32::from_rgb(210, 80, 60)
                    } else if cps > 20.0 {
                        egui::Color32::from_rgb(220, 160, 40)
                    } else {
                        ui.visuals().text_color()
                    };
                    ui.colored_label(cps_color, format!("{cps:.0}"));
                    if ui.small_button("Insert").clicked() {
                        cue_action = Some(CueAction::InsertAfter(i));
                    }
                    if ui.small_button("Delete").clicked() {
                        cue_action = Some(CueAction::Delete(i));
                    }
                    if ui.small_button("Split").clicked() {
                        cue_action = Some(CueAction::Split(i));
                    }
                    if ui.small_button("Merge").clicked() {
                        cue_action = Some(CueAction::Merge(i));
                    }
                });
            }
        });
        match cue_action {
            Some(CueAction::Select(i)) => {
                self.editor_state.selected = Some(i);
            }
            Some(CueAction::InsertAfter(i)) => {
                self.commit_editor_buffers();
                let (start, end) = self
                    .editor_state
                    .editor
                    .as_ref()
                    .and_then(|e| e.subtitle().cues.get(i))
                    .map(|c| (c.end_ms, c.end_ms + 2000))
                    .unwrap_or((0, 2000));
                if let Some(e) = &mut self.editor_state.editor {
                    e.insert_after(Some(i), Cue::new(start, end, ""));
                }
                self.editor_state.dirty = true;
                self.editor_state.selected = Some(i + 1);
                self.editor_state.rebuild_buffers();
            }
            Some(CueAction::Delete(i)) => {
                self.commit_editor_buffers();
                if let Some(e) = &mut self.editor_state.editor {
                    e.delete(i);
                }
                self.editor_state.dirty = true;
                self.editor_state.selected = None;
                self.editor_state.rebuild_buffers();
                self.log(format!("Deleted cue {}", i + 1));
            }
            Some(CueAction::Split(i)) => {
                self.commit_editor_buffers();
                let at = self
                    .editor_state
                    .editor
                    .as_ref()
                    .and_then(|e| e.subtitle().cues.get(i))
                    .map(|c| (c.start_ms + c.end_ms) / 2);
                if let (Some(e), Some(at)) = (&mut self.editor_state.editor, at) {
                    e.split(i, at);
                }
                self.editor_state.dirty = true;
                self.editor_state.rebuild_buffers();
            }
            Some(CueAction::Merge(i)) => {
                self.commit_editor_buffers();
                if let Some(e) = &mut self.editor_state.editor {
                    e.merge(i);
                }
                self.editor_state.dirty = true;
                self.editor_state.rebuild_buffers();
            }
            None => {}
        }
    }
}

enum SiteAction {
    Toggle(usize, bool),
    Test(usize),
    Edit(usize),
    Delete(usize),
}

/// Format picker; `common_only` limits to srt/vtt/ass/sbv/sub.
fn format_combo(ui: &mut egui::Ui, id: &str, current: &mut SubFormat, common_only: bool) {
    egui::ComboBox::from_id_salt(id)
        .selected_text(current.name())
        .show_ui(ui, |ui| {
            for fmt in SubFormat::all().iter().copied() {
                if common_only
                    && !matches!(
                        fmt,
                        SubFormat::Srt
                            | SubFormat::Vtt
                            | SubFormat::Ass
                            | SubFormat::Sbv
                            | SubFormat::MicroDvd
                    )
                {
                    continue;
                }
                ui.selectable_value(current, fmt, fmt.name());
            }
        });
}

impl SubDownloaderApp {
    fn apply_stamp(&self, sub: &mut Subtitle) {
        apply_stamp_config(&self.config, sub);
    }

    fn start_update_check(&mut self) {
        if self.update_checking {
            return;
        }
        self.update_checking = true;
        self.update_status.clear();
        let proxy = self.config.proxy.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = sd_engine::check_for_update(env!("CARGO_PKG_VERSION"), &proxy)
                .map(|info| (info.latest, info.url, info.update_available));
            let _ = tx.send(WorkerMessage::UpdateDone(result));
        });
    }

    fn start_video_info(&mut self, row_idx: usize) {
        let Some(row) = self.rows.get(row_idx) else {
            return;
        };
        let path = row.video.path.clone();
        let parsed = format!(
            "Parsed: {}{}{} · tags: {}",
            row.video.title,
            row.video
                .year
                .map(|y| format!(" ({y})"))
                .unwrap_or_default(),
            match (row.video.season, row.video.episode) {
                (Some(s), Some(e)) => format!(" S{s:02}E{e:02}"),
                _ => String::new(),
            },
            {
                let tags = release_tags(&row.video.file_name());
                if tags.is_empty() {
                    "none recognised".to_string()
                } else {
                    tags.join(", ")
                }
            }
        );
        self.video_info_loading = true;
        self.log(format!("Reading video info for {} …", path.display()));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let info = sd_engine::video_info(&path);
            let _ = tx.send(WorkerMessage::VideoInfoDone(VideoInfoData {
                path: info.path,
                size_bytes: info.size_bytes,
                moviehash: info.moviehash,
                duration_secs: info.duration_secs,
                fps: info.fps,
                width: info.width,
                height: info.height,
                source: info.source,
                parsed,
            }));
        });
    }

    fn parse_sync_points(&self) -> Result<Vec<SyncPoint>, String> {
        let count = self.editor_state.cue_count();
        let mut points = Vec::new();
        for (cue_input, time_input) in &self.editor_state.sync_points {
            if cue_input.trim().is_empty() && time_input.trim().is_empty() {
                continue;
            }
            let cue_no: usize = cue_input
                .trim()
                .parse()
                .map_err(|_| format!("Bad cue number: {cue_input:?}"))?;
            if cue_no == 0 || cue_no > count {
                return Err(format!("Cue {cue_no} is out of range (1..={count})"));
            }
            let correct_ms = parse_time_input(time_input)
                .ok_or_else(|| format!("Bad time: {time_input:?} (use mm:ss.mmm)"))?;
            points.push(SyncPoint {
                cue_index: cue_no - 1,
                correct_ms,
            });
        }
        points.sort_by_key(|p| p.cue_index);
        Ok(points)
    }

    /// Preview resulting first/last cue start times for the sync points,
    /// mirroring one-point shift / linear (piecewise) mapping.
    fn sync_preview(&self, points: &[SyncPoint]) -> Option<(i64, i64)> {
        let editor = self.editor_state.editor.as_ref()?;
        let cues = &editor.subtitle().cues;
        if cues.is_empty() || points.is_empty() {
            return None;
        }
        let anchors: Vec<(i64, i64)> = points
            .iter()
            .filter_map(|p| cues.get(p.cue_index).map(|c| (c.start_ms, p.correct_ms)))
            .collect();
        if anchors.is_empty() {
            return None;
        }
        let map = |t: i64| -> i64 {
            if anchors.len() == 1 {
                return t + (anchors[0].1 - anchors[0].0);
            }
            let seg = if t <= anchors[0].0 {
                (anchors[0], anchors[1])
            } else if t >= anchors[anchors.len() - 1].0 {
                (anchors[anchors.len() - 2], anchors[anchors.len() - 1])
            } else {
                let w = anchors
                    .windows(2)
                    .find(|w| t >= w[0].0 && t <= w[1].0)
                    .unwrap();
                (w[0], w[1])
            };
            let ((x0, y0), (x1, y1)) = seg;
            if x1 == x0 {
                return t + (y0 - x0);
            }
            y0 + ((t - x0) as f64 * (y1 - y0) as f64 / (x1 - x0) as f64).round() as i64
        };
        Some((map(cues[0].start_ms), map(cues[cues.len() - 1].start_ms)))
    }

    fn apply_sync(&mut self) {
        self.commit_editor_buffers();
        let points = match self.parse_sync_points() {
            Ok(p) if !p.is_empty() => p,
            Ok(_) => {
                self.log("Add at least one reference point first".into());
                return;
            }
            Err(e) => {
                self.log(format!("Sync: {e}"));
                return;
            }
        };
        let kind = match points.len() {
            1 => "one-point",
            2 => "two-point",
            _ => "piecewise",
        };
        let Some(editor) = &mut self.editor_state.editor else {
            return;
        };
        let result = match points.len() {
            1 => {
                editor.sync_one(points[0]);
                Ok(())
            }
            2 => editor.sync_two(points[0], points[1]),
            _ => editor.sync_piecewise(&points),
        };
        match result {
            Ok(()) => {
                self.editor_state.dirty = true;
                self.editor_state.rebuild_buffers();
                self.log(format!(
                    "Applied {kind} sync ({} point(s)) — Undo available",
                    points.len()
                ));
            }
            Err(e) => self.log(format!("Sync failed: {e}")),
        }
    }

    fn join_files(&mut self, offset_ms: Option<i64>) {
        let Some(paths) = subtitle_file_filter().pick_files() else {
            return;
        };
        if paths.len() < 2 {
            self.log("Join needs at least 2 subtitle files".into());
            return;
        }
        let mut parts: Vec<(Subtitle, Option<i64>)> = Vec::new();
        for (i, path) in paths.iter().enumerate() {
            match Subtitle::from_path(path) {
                Ok(sub) => parts.push((sub, if i == 0 { None } else { offset_ms })),
                Err(e) => {
                    self.log(format!("Join: could not open {}: {e}", path.display()));
                    return;
                }
            }
        }
        let joined = sd_subtitle::join_subtitles(&parts);
        let n = joined.cues.len();
        self.log(format!(
            "Joined {} file(s) into {n} cue(s) ({})",
            paths.len(),
            match offset_ms {
                Some(ms) => format!("offset {ms} ms each"),
                None => "auto offsets".into(),
            }
        ));
        self.request_open_editor_loaded(joined, None);
    }

    fn split_at_cue(&mut self) {
        self.commit_editor_buffers();
        let count = self.editor_state.cue_count();
        if count < 2 {
            self.log("Open a subtitle with at least 2 cues before splitting".into());
            return;
        }
        let at_cue = match self.editor_state.split_cue_input.trim().parse::<usize>() {
            Ok(n) if n >= 1 => n - 1,
            _ => match self.editor_state.selected {
                Some(i) => i,
                None => {
                    self.log("Select a cue or enter a cue number to split at".into());
                    return;
                }
            },
        };
        if at_cue == 0 || at_cue >= count {
            self.log(format!("Split cue must be between 2 and {count}"));
            return;
        }
        let Some(editor) = &self.editor_state.editor else {
            return;
        };
        let (part1, part2) =
            sd_subtitle::split_subtitle(editor.subtitle(), at_cue, self.editor_state.split_rezero);
        let format = self.editor_state.save_format;
        let stem = self
            .editor_state
            .path
            .as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "subtitle".into());
        for (label, part) in [("part1", &part1), ("part2", &part2)] {
            let default_name = format!("{stem}.{label}.{}", format.extension());
            match subtitle_file_filter()
                .set_file_name(&default_name)
                .save_file()
            {
                Some(path) => {
                    let mut part = clone_subtitle(part);
                    self.apply_stamp(&mut part);
                    match part.save_to(&path, format) {
                        Ok(()) => self.log(format!(
                            "Saved {label} ({} cue(s)) to {}",
                            part.cues.len(),
                            path.display()
                        )),
                        Err(e) => self.log(format!("Could not save {label}: {e}")),
                    }
                }
                None => {
                    self.log(format!("Split cancelled at {label}"));
                    return;
                }
            }
        }
    }

    fn start_repair(&mut self) {
        let Some(path) = self.editor_state.path.clone() else {
            self.log("Repair needs a subtitle opened from a file".into());
            return;
        };
        match std::fs::read(&path) {
            Ok(bytes) => {
                let raw = String::from_utf8_lossy(&bytes);
                let outcome = sd_subtitle::repair_damaged_text(&raw);
                self.log(format!(
                    "Repair scan of {}: {} note(s)",
                    path.display(),
                    outcome.notes.len()
                ));
                self.repair_pending = Some((outcome.text, outcome.notes));
            }
            Err(e) => self.log(format!("Could not read {}: {e}", path.display())),
        }
    }

    fn repair_dialog(&mut self, ctx: &egui::Context) {
        let Some((_, notes)) = &self.repair_pending else {
            return;
        };
        let notes = notes.clone();
        let mut choice: Option<bool> = None;
        egui::Window::new("Repair damaged subtitle")
            .collapsible(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                if notes.is_empty() {
                    ui.label("No damage found — the file already looks clean.");
                } else {
                    ui.label(format!("{} repair(s) would be applied:", notes.len()));
                    egui::ScrollArea::vertical()
                        .max_height(220.0)
                        .show(ui, |ui| {
                            for note in &notes {
                                ui.label(format!("• {note}"));
                            }
                        });
                }
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!notes.is_empty(), egui::Button::new("Apply repair"))
                        .clicked()
                    {
                        choice = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some(false);
                    }
                });
            });
        match choice {
            Some(true) => {
                if let Some((text, _)) = self.repair_pending.take() {
                    self.commit_editor_buffers();
                    let hint = self
                        .editor_state
                        .path
                        .as_ref()
                        .and_then(|p| p.extension())
                        .and_then(|e| e.to_str())
                        .and_then(SubFormat::from_extension);
                    match Subtitle::parse(text.as_bytes(), hint) {
                        Ok(sub) => {
                            // No Editor::replace_subtitle: apply per-cue
                            // edits when the cue count is unchanged (stays
                            // undoable); otherwise swap the editor and say so.
                            let same_count = self
                                .editor_state
                                .editor
                                .as_ref()
                                .map(|e| e.subtitle().cues.len() == sub.cues.len())
                                .unwrap_or(false);
                            if same_count {
                                if let Some(editor) = &mut self.editor_state.editor {
                                    for (i, cue) in sub.cues.iter().enumerate() {
                                        editor.edit_times(i, cue.start_ms, cue.end_ms);
                                        editor.edit_text(i, cue.text.clone());
                                    }
                                }
                                self.log("Repair applied — Undo available".into());
                            } else {
                                self.editor_state.editor = Some(Editor::new(sub));
                                self.log(
                                    "Repair applied (cue count changed; undo history reset)".into(),
                                );
                            }
                            self.editor_state.dirty = true;
                            self.editor_state.rebuild_buffers();
                        }
                        Err(e) => self.log(format!("Repaired text did not parse: {e}")),
                    }
                }
            }
            Some(false) => {
                self.repair_pending = None;
                self.log("Repair cancelled".into());
            }
            None => {}
        }
    }

    fn sync_panel_ui(&mut self, ui: &mut egui::Ui) {
        enum SyncAction {
            ShiftAll,
            ShiftFromSelected,
            AddPoint,
            RemovePoint(usize),
            ApplySync,
            ApplyFps,
            SortByTime,
            ScanShort,
            FixShort,
            Repair,
            Join,
            Split,
            JumpTo(usize),
        }
        let mut action: Option<SyncAction> = None;
        let header = egui::CollapsingHeader::new("Sync / timing & editor tools")
            .default_open(self.editor_state.sync_open);
        header.show(ui, |ui| {
            ui.small("No embedded video player — enter reference times from your player.");
            // Shift by ms / seconds.
            ui.horizontal_wrapped(|ui| {
                ui.label("Shift ms:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.editor_state.shift_input)
                        .desired_width(70.0),
                );
                ui.label("+ seconds:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.editor_state.shift_seconds_input)
                        .desired_width(60.0),
                );
                if ui.button("Shift all").clicked() {
                    action = Some(SyncAction::ShiftAll);
                }
                if ui
                    .add_enabled(
                        self.editor_state.selected.is_some(),
                        egui::Button::new("Shift from selected cue to end"),
                    )
                    .clicked()
                {
                    action = Some(SyncAction::ShiftFromSelected);
                }
            });
            ui.separator();
            // Reference points.
            ui.strong("Reference points (cue # → correct time)");
            for i in 0..self.editor_state.sync_points.len() {
                ui.horizontal(|ui| {
                    ui.label(format!("{}. cue", i + 1));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.editor_state.sync_points[i].0)
                            .desired_width(55.0),
                    );
                    ui.label("at");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.editor_state.sync_points[i].1)
                            .desired_width(95.0)
                            .hint_text("mm:ss.mmm"),
                    );
                    if ui.small_button("Remove").clicked() {
                        action = Some(SyncAction::RemovePoint(i));
                    }
                });
            }
            ui.horizontal(|ui| {
                if ui.button("Add point").clicked() {
                    action = Some(SyncAction::AddPoint);
                }
                let n = self.parse_sync_points().map(|p| p.len()).unwrap_or(0);
                let label = match n {
                    1 => "Apply one-point sync",
                    2 => "Apply two-point sync",
                    _ => "Apply piecewise sync",
                };
                if ui.add_enabled(n >= 1, egui::Button::new(label)).clicked() {
                    action = Some(SyncAction::ApplySync);
                }
            });
            match self.parse_sync_points() {
                Ok(points) if !points.is_empty() => {
                    if let Some((first, last)) = self.sync_preview(&points) {
                        ui.small(format!(
                            "Preview: first cue → {}, last cue → {}",
                            format_time_ms(first),
                            format_time_ms(last)
                        ));
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    ui.small(format!("Sync points: {e}"));
                }
            }
            ui.separator();
            // Framerate conversion.
            ui.horizontal_wrapped(|ui| {
                ui.label("Framerate from:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.editor_state.fps_from_input)
                        .desired_width(60.0),
                );
                for preset in ["23.976", "24", "25", "29.97", "30"] {
                    if ui.small_button(preset).clicked() {
                        self.editor_state.fps_from_input = preset.to_string();
                    }
                }
                ui.label("to:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.editor_state.fps_to_input)
                        .desired_width(60.0),
                );
                for preset in ["23.976", "24", "25", "29.97", "30"] {
                    if ui.small_button(preset).clicked() {
                        self.editor_state.fps_to_input = preset.to_string();
                    }
                }
                if ui.button("Apply fps convert").clicked() {
                    action = Some(SyncAction::ApplyFps);
                }
            });
            ui.separator();
            // Editor tools.
            ui.horizontal_wrapped(|ui| {
                if ui.button("Sort by time").clicked() {
                    action = Some(SyncAction::SortByTime);
                }
                ui.label("Short-line max CPS:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.editor_state.short_cps_input)
                        .desired_width(50.0),
                );
                if ui.button("Scan short lines").clicked() {
                    action = Some(SyncAction::ScanShort);
                }
                if ui
                    .add_enabled(
                        !self.editor_state.short_lines.is_empty(),
                        egui::Button::new("Fix short lines (gap 80 ms)"),
                    )
                    .clicked()
                {
                    action = Some(SyncAction::FixShort);
                }
                if ui.button("Repair damaged file…").clicked() {
                    action = Some(SyncAction::Repair);
                }
            });
            if !self.editor_state.short_lines.is_empty() {
                ui.label(format!(
                    "{} short line(s) — click to jump:",
                    self.editor_state.short_lines.len()
                ));
                let mut jump = None;
                egui::ScrollArea::vertical()
                    .id_salt("short_lines")
                    .max_height(90.0)
                    .show(ui, |ui| {
                        for (idx, duration, needed) in &self.editor_state.short_lines {
                            if ui
                                .selectable_label(
                                    self.editor_state.selected == Some(*idx),
                                    format!(
                                        "Cue {}: {} ms shown, needs {} ms",
                                        idx + 1,
                                        duration,
                                        needed
                                    ),
                                )
                                .clicked()
                            {
                                jump = Some(*idx);
                            }
                        }
                    });
                if let Some(idx) = jump {
                    action = Some(SyncAction::JumpTo(idx));
                }
            }
            ui.horizontal_wrapped(|ui| {
                ui.label("Join offset ms (blank = auto):");
                ui.add(
                    egui::TextEdit::singleline(&mut self.editor_state.join_offset_input)
                        .desired_width(80.0),
                );
                if ui.button("Join files…").clicked() {
                    action = Some(SyncAction::Join);
                }
                ui.separator();
                ui.label("Split at cue # (blank = selected):");
                ui.add(
                    egui::TextEdit::singleline(&mut self.editor_state.split_cue_input)
                        .desired_width(55.0),
                );
                ui.checkbox(&mut self.editor_state.split_rezero, "Rezero part 2");
                if ui.button("Split & save parts…").clicked() {
                    action = Some(SyncAction::Split);
                }
            });
        });
        match action {
            Some(SyncAction::ShiftAll) | Some(SyncAction::ShiftFromSelected) => {
                let from_selected = matches!(action, Some(SyncAction::ShiftFromSelected));
                self.commit_editor_buffers();
                let ms: i64 = self.editor_state.shift_input.trim().parse().unwrap_or(0);
                let secs: f64 = self
                    .editor_state
                    .shift_seconds_input
                    .trim()
                    .parse()
                    .unwrap_or(0.0);
                let delta = ms + (secs * 1000.0).round() as i64;
                let range = if from_selected {
                    self.editor_state
                        .selected
                        .map(|i| (i, self.editor_state.cue_count()))
                } else {
                    None
                };
                if delta != 0 {
                    if let Some(e) = &mut self.editor_state.editor {
                        e.shift_ms(delta, range);
                    }
                    self.editor_state.dirty = true;
                    self.editor_state.rebuild_buffers();
                    self.log(format!(
                        "Shifted {} by {delta} ms",
                        if from_selected {
                            "from selected cue"
                        } else {
                            "all cues"
                        }
                    ));
                }
            }
            Some(SyncAction::AddPoint) => {
                self.editor_state
                    .sync_points
                    .push((String::new(), String::new()));
            }
            Some(SyncAction::RemovePoint(i)) => {
                if i < self.editor_state.sync_points.len() {
                    self.editor_state.sync_points.remove(i);
                }
            }
            Some(SyncAction::ApplySync) => self.apply_sync(),
            Some(SyncAction::ApplyFps) => {
                self.commit_editor_buffers();
                let from: f64 = self
                    .editor_state
                    .fps_from_input
                    .trim()
                    .parse()
                    .unwrap_or(0.0);
                let to: f64 = self.editor_state.fps_to_input.trim().parse().unwrap_or(0.0);
                if from > 0.0 && to > 0.0 {
                    // No Editor::fps_convert: a two-point sync with anchors
                    // scaled by from/to is the same linear time mapping and
                    // stays undoable.
                    let anchors = self.editor_state.editor.as_ref().and_then(|e| {
                        let cues = &e.subtitle().cues;
                        match (cues.first(), cues.last()) {
                            (Some(first), Some(last)) if cues.len() >= 2 => Some((
                                SyncPoint {
                                    cue_index: 0,
                                    correct_ms: (first.start_ms as f64 * from / to).round() as i64,
                                },
                                SyncPoint {
                                    cue_index: cues.len() - 1,
                                    correct_ms: (last.start_ms as f64 * from / to).round() as i64,
                                },
                            )),
                            _ => None,
                        }
                    });
                    match anchors {
                        Some((a, b)) => {
                            let result =
                                self.editor_state.editor.as_mut().map(|e| e.sync_two(a, b));
                            match result {
                                Some(Ok(())) => {
                                    self.editor_state.dirty = true;
                                    self.editor_state.rebuild_buffers();
                                    self.log(format!(
                                        "Framerate converted {from} → {to} fps — Undo available"
                                    ));
                                }
                                Some(Err(e)) => self.log(format!("Framerate convert failed: {e}")),
                                None => {}
                            }
                        }
                        None => self.log("Framerate convert needs at least 2 cues".into()),
                    }
                } else {
                    self.log("Bad framerate values".into());
                }
            }
            Some(SyncAction::SortByTime) => {
                self.commit_editor_buffers();
                if let Some(e) = &mut self.editor_state.editor {
                    e.sort_by_time();
                }
                self.editor_state.dirty = true;
                self.editor_state.rebuild_buffers();
                self.log("Sorted cues by time — Undo available".into());
            }
            Some(SyncAction::ScanShort) => {
                self.commit_editor_buffers();
                let cps = self.short_cps();
                self.editor_state.short_lines = self
                    .editor_state
                    .editor
                    .as_ref()
                    .map(|e| {
                        e.subtitle()
                            .scan_short_lines(cps)
                            .into_iter()
                            .map(|l| (l.cue_index, l.duration_ms, l.needed_ms))
                            .collect()
                    })
                    .unwrap_or_default();
                self.log(format!(
                    "Short-line scan (max {cps} CPS): {} line(s)",
                    self.editor_state.short_lines.len()
                ));
            }
            Some(SyncAction::FixShort) => {
                self.commit_editor_buffers();
                let cps = self.short_cps();
                let fixed = self
                    .editor_state
                    .editor
                    .as_mut()
                    .map(|e| e.fix_short_lines(cps, 80))
                    .unwrap_or(0);
                self.editor_state.dirty = true;
                self.editor_state.rebuild_buffers();
                self.editor_state.short_lines.clear();
                self.log(format!("Fixed {fixed} short line(s) — Undo available"));
            }
            Some(SyncAction::Repair) => self.start_repair(),
            Some(SyncAction::Join) => {
                let offset = self
                    .editor_state
                    .join_offset_input
                    .trim()
                    .parse::<i64>()
                    .ok();
                self.join_files(offset);
            }
            Some(SyncAction::Split) => self.split_at_cue(),
            Some(SyncAction::JumpTo(idx)) => {
                self.editor_state.selected = Some(idx);
                self.editor_state.pending_scroll = Some(idx);
            }
            None => {}
        }
    }

    fn short_cps(&self) -> f64 {
        self.editor_state
            .short_cps_input
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|c| *c > 0.0)
            .unwrap_or(self.config.short_line_max_cps)
    }
}

fn apply_stamp_config(config: &AppConfig, sub: &mut Subtitle) {
    if config.stamp_enabled && !config.stamp_text.trim().is_empty() {
        let position = match config.stamp_position.as_str() {
            "end" => StampPosition::End,
            "both" => StampPosition::Both,
            _ => StampPosition::Beginning,
        };
        sub.apply_stamp(&config.stamp_text, position);
    }
}

/// Recognisable release tags in a video file name (resolution/source/codec).
fn release_tags(file_name: &str) -> Vec<String> {
    let lower = file_name.to_ascii_lowercase();
    [
        "2160p", "1080p", "720p", "480p", "4k", "bluray", "web-dl", "webrip", "hdtv", "dvdrip",
        "x264", "x265", "hevc", "av1", "hdr", "remux",
    ]
    .iter()
    .filter(|tag| lower.contains(**tag))
    .map(|tag| tag.to_string())
    .collect()
}

impl eframe::App for SubDownloaderApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_worker(ctx);

        // Drag & drop: subtitle files go to the editor, the rest is scanned.
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() && self.page == Page::Encoding {
            // On the Encoding page, drops go to the converter table.
            self.add_encoding_paths(dropped);
        } else if !dropped.is_empty() {
            let (subs, others): (Vec<PathBuf>, Vec<PathBuf>) = dropped.into_iter().partition(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| SubFormat::from_extension(e).is_some())
                    .unwrap_or(false)
            });
            if let Some(first) = subs.into_iter().next() {
                self.request_open_editor_path(first);
            }
            if !others.is_empty() {
                self.page = Page::Main;
                self.add_paths(others);
            }
        }

        // ---- always-visible status bar ----
        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                let color = if self.busy {
                    egui::Color32::from_rgb(230, 160, 40)
                } else {
                    egui::Color32::from_rgb(60, 180, 90)
                };
                ui.colored_label(color, "●");
                ui.strong(self.activity.label());
                ui.separator();
                ui.label(format!("{} video(s)", self.rows.len()));
                ui.separator();
                let total: usize = self.rows.iter().map(|r| r.candidates.len()).sum();
                ui.label(format!("{total} candidate(s)"));
                ui.separator();
                ui.label(proxy_status_label(&self.config.proxy));
                if !self.current_file.is_empty() {
                    ui.separator();
                    ui.label(format!("Current: {}", self.current_file));
                }
                ui.separator();
                ui.label(&self.last_action);
                if self.busy {
                    ui.spinner();
                }
            });
        });

        // ---- log panel (always visible) ----
        egui::TopBottomPanel::bottom("log_panel")
            .resizable(true)
            .default_height(90.0)
            .show(ctx, |ui| {
                ui.strong("Log");
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for line in &self.log {
                            ui.label(line);
                        }
                    });
            });

        // ---- menu bar + page tabs ----
        egui::TopBottomPanel::top("menu_bar").show(ctx, |ui| {
            self.menu_bar(ui, ctx);
        });

        // ---- main-page toolbar + side panel ----
        if self.page == Page::Main {
            egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
                self.main_toolbar(ui);
            });
            egui::SidePanel::left("side_panel")
                .resizable(true)
                .default_width(260.0)
                .show(ctx, |ui| {
                    self.main_side_panel(ui);
                });
        }

        // ---- page content ----
        egui::CentralPanel::default().show(ctx, |ui| match self.page {
            Page::Main => self.main_rows_ui(ui),
            Page::Settings => self.settings_page(ui),
            Page::Translate => {
                egui::ScrollArea::vertical()
                    .id_salt("translate_page")
                    .show(ui, |ui| self.translate_page(ui));
            }
            Page::Editor => self.editor_page(ui),
            Page::Encoding => {
                egui::ScrollArea::vertical()
                    .id_salt("encoding_page")
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.encoding_page(ui));
            }
        });

        // ---- About window ----
        if self.show_about {
            let mut open = true;
            egui::Window::new("About SubDownloader-RS")
                .open(&mut open)
                .collapsible(false)
                .default_width(520.0)
                .show(ctx, |ui| {
                    self.about_ui(ui);
                });
            self.show_about = open;
        }

        self.confirm_dialog(ctx);
        self.repair_dialog(ctx);
    }
}

/// Launch the GUI. `initial_paths` are scanned on startup.
/// egui's default fonts have no Persian/Arabic glyphs (boxes). Embed
/// Vazirmatn as a fallback in both families. Note: egui has no bidi
/// shaping, so RTL text displays in logical order — saved files are
/// always correct logical-order Unicode.
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "Vazirmatn".to_owned(),
        egui::FontData::from_static(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/Vazirmatn-Regular.ttf"
        ))),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .push("Vazirmatn".to_owned());
    }
    ctx.set_fonts(fonts);
}

pub fn run_gui(initial_paths: Vec<PathBuf>) -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 800.0])
            .with_title("SubDownloader-RS"),
        ..Default::default()
    };
    eframe::run_native(
        "SubDownloader-RS",
        options,
        Box::new(move |cc| {
            install_fonts(&cc.egui_ctx);
            let mut app = SubDownloaderApp::default();
            if !initial_paths.is_empty() {
                app.add_paths(initial_paths);
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_format_and_parse_roundtrip() {
        assert_eq!(format_time_ms(0), "00:00.000");
        assert_eq!(format_time_ms(61_250), "01:01.250");
        assert_eq!(format_time_ms(3_723_004), "62:03.004");
        assert_eq!(parse_time_input("01:01.250"), Some(61_250));
        assert_eq!(parse_time_input("1:02:03,5"), Some(3_723_500));
        assert_eq!(parse_time_input(" 00:00.000 "), Some(0));
        assert_eq!(parse_time_input("nonsense"), None);
        assert_eq!(parse_time_input(""), None);
        assert_eq!(parse_time_input("1:2:3:4"), None);
        for ms in [0, 999, 61_250, 3_723_004] {
            assert_eq!(parse_time_input(&format_time_ms(ms)), Some(ms));
        }
    }

    #[test]
    fn glossary_parse_and_format() {
        let text = "lightsaber = شمشیر نوری\n\nno equals here\n  = orphan\nhello=سلام\n";
        let parsed = parse_glossary(text);
        assert_eq!(
            parsed,
            vec![
                ("lightsaber".to_string(), "شمشیر نوری".to_string()),
                ("hello".to_string(), "سلام".to_string()),
            ]
        );
        assert_eq!(parse_glossary(&format_glossary(&parsed)), parsed);
        assert!(parse_glossary("").is_empty());
    }

    #[test]
    fn encoding_helpers() {
        // Confidence colours: green ≥85, amber ≥threshold, red below.
        assert_eq!(
            detection_color(92, 60),
            egui::Color32::from_rgb(50, 170, 80)
        );
        assert_eq!(
            detection_color(70, 60),
            egui::Color32::from_rgb(220, 160, 40)
        );
        assert_eq!(
            detection_color(40, 60),
            egui::Color32::from_rgb(210, 80, 60)
        );
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KB");
        assert_eq!(preview_snippet("one\ntwo\nthree\nfour"), "one\ntwo\nthree");
        assert!(has_encoding_extension(std::path::Path::new("a/b.srt")));
        assert!(has_encoding_extension(std::path::Path::new("a/b.HTML")));
        assert!(!has_encoding_extension(std::path::Path::new("a/b.mkv")));
        assert_eq!(EncOutputMode::from_config("suffix"), EncOutputMode::Suffix);
        assert_eq!(
            EncOutputMode::from_config("output_folder"),
            EncOutputMode::OutputFolder
        );
        assert_eq!(
            EncOutputMode::from_config("nonsense"),
            EncOutputMode::InPlaceBackup
        );
        let encodings = load_encodings();
        assert!(encodings.iter().any(|e| e.name == "utf-8"));
        assert_eq!(encoding_label(&encodings, "utf-8"), "utf-8 (65001)");
    }

    #[test]
    fn encoding_job_in_place_backup_skip_and_low_confidence() {
        let dir = std::env::temp_dir().join(format!("sd-gui-encoding-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("movie.srt");
        // "café" in windows-1252.
        std::fs::write(&path, b"1\n00:00:01,000 --> 00:00:02,000\ncaf\xe9\n").unwrap();
        let opts = EncodingJobOptions {
            target: "utf-8".into(),
            bom: false,
            line_endings: EncLineEndings::Keep,
            unmappable: EncUnmappable::ReplaceQuestion,
            output_mode: EncOutputMode::InPlaceBackup,
            suffix: ".utf8".into(),
            output_folder: None,
            skip_already_target: true,
            backup: true,
            threshold: 60,
        };
        let job = EncodingJob {
            path: path.clone(),
            source: "windows-1252".into(),
            detected: "windows-1252".into(),
            confidence: 90,
            mojibake: false,
            force: false,
        };
        let (status, backup, outcome) = run_encoding_job(&job, &opts);
        assert!(status.starts_with("converted"), "{status}");
        assert!(matches!(outcome, EncodingOutcome::Converted));
        let (original, bak) = backup.expect("backup pair");
        assert_eq!(original, path);
        assert!(bak.exists());
        let converted = std::fs::read_to_string(&path).unwrap();
        assert!(converted.contains("café"), "{converted}");
        // Undo path: restoring the .bak brings the original bytes back.
        std::fs::copy(&bak, &original).unwrap();
        assert!(std::fs::read(&path).unwrap().contains(&0xe9));

        // Already-target files are skipped.
        let skip_job = EncodingJob {
            source: "utf-8".into(),
            detected: "utf-8".into(),
            confidence: 98,
            ..EncodingJob {
                path: path.clone(),
                source: String::new(),
                detected: String::new(),
                confidence: 0,
                mojibake: false,
                force: false,
            }
        };
        let (status, _, outcome) = run_encoding_job(&skip_job, &opts);
        assert!(status.contains("already utf-8"), "{status}");
        assert!(matches!(outcome, EncodingOutcome::Skipped));

        // Low-confidence detections need confirmation unless forced.
        let low_job = EncodingJob {
            path: path.clone(),
            source: "windows-1252".into(),
            detected: "windows-1252".into(),
            confidence: 30,
            mojibake: false,
            force: false,
        };
        let (status, _, outcome) = run_encoding_job(&low_job, &opts);
        assert!(status.contains("needs confirmation"), "{status}");
        assert!(matches!(outcome, EncodingOutcome::Skipped));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn proxy_status_label_never_shows_password() {
        assert_eq!(proxy_status_label(&ProxyConfig::default()), "Direct");
        let system = ProxyConfig {
            mode: ProxyMode::System,
            ..ProxyConfig::default()
        };
        assert_eq!(proxy_status_label(&system), "Proxy: system");
        let manual = ProxyConfig::parse_url("socks5://alice:s3cret@127.0.0.1:1080").unwrap();
        assert_eq!(proxy_status_label(&manual), "Proxy: socks5 127.0.0.1:1080");
        assert!(!proxy_status_label(&manual).contains("s3cret"));
        let v6 = ProxyConfig::parse_url("socks5h://[::1]:9050").unwrap();
        assert_eq!(proxy_status_label(&v6), "Proxy: socks5h [::1]:9050");
    }

    #[test]
    fn rtl_preview_reversal_only_for_rtl() {
        assert_eq!(visual_rtl("Hello world"), "Hello world");
        let fa = "سلام دنیا";
        assert_eq!(visual_rtl(fa), fa.chars().rev().collect::<String>());
        assert!(rtl_dominant(fa));
        assert!(!rtl_dominant("Hello"));
    }
}
