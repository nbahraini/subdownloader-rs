//! Command-line interface, flag-compatible with the original SubDownloader
//! (`-g/-c/-D/-U/-L/-V/-l/-i/--rename-*/--sol/--los/-u/-p/-q/-d`) plus a few
//! modern additions (`--provider`, `--api-key`, `--best`, `--dry-run`,
//! `--hash`, `--proxy`/`--proxy-test`, `--subdl-api-key`). Parsing is hand-rolled so the original short-flag semantics
//! (e.g. `-V` taking following paths) keep working, and so it is unit
//! testable without a process.

use sd_core::{
    parse_language_list, AppConfig, OverwritePolicy, ProxyConfig, ProxyMode, RenamePolicy,
    APP_NAME, APP_VERSION,
};
use std::io::{BufRead, Write};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Download,
    Upload,
    List,
    Hash,
    FindBest,
    Translate,
    Convert,
    Join,
    Split,
    Info,
    DetectEncoding,
    EncodingConvert,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CliArgs {
    pub gui: bool,
    pub cli: bool,
    pub mode: Mode,
    pub videos: Vec<PathBuf>,
    pub languages: Vec<String>,
    pub interactive: bool,
    pub rename: Option<RenamePolicy>,
    pub overwrite: Option<OverwritePolicy>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub quiet: bool,
    pub debug: bool,
    pub providers: Vec<String>,
    pub api_key: Option<String>,
    /// --subdl-api-key (overrides SUBDL_API_KEY and the config file).
    pub subdl_api_key: Option<String>,
    /// --proxy <url|none|system>: overrides the configured proxy for
    /// this run only (never saved). Parsed/validated at parse time.
    pub proxy: Option<ProxyConfig>,
    /// --proxy-test: test the configured/--proxy proxy and exit.
    pub proxy_test: bool,
    /// --proxy-detect <host:port>: probe what protocol the port speaks.
    pub proxy_detect: Option<(String, u16)>,
    pub recursive: Option<bool>,
    pub best: bool,
    pub dry_run: bool,
    pub subtitle: Option<PathBuf>,
    pub sites: Vec<String>,
    pub list_sites: bool,
    pub convert_to_utf8: Option<bool>,
    /// Subtitle file for --translate/--convert.
    pub tool_file: Option<PathBuf>,
    pub from_lang: Option<String>,
    pub to_lang: Option<String>,
    pub out_format: Option<String>,
    pub out_path: Option<PathBuf>,
    pub shift_ms: i64,
    pub fps_from: Option<f64>,
    pub fps_to: Option<f64>,
    pub strip_tags: bool,
    pub translate_email: Option<String>,
    pub translate_endpoint: Option<String>,
    pub join_files: Vec<PathBuf>,
    pub split_at: Option<String>,
    pub rezero: bool,
    pub sort: bool,
    pub fix_short_lines: bool,
    pub sync_points: Vec<(usize, i64)>,
    pub stamp: Option<String>,
    pub repair: bool,
    /// Files/folders for --detect-encoding / --encoding-convert
    /// (positional paths are merged in too).
    pub encoding_files: Vec<PathBuf>,
    /// --from for --encoding-convert: `auto` or an encoding name.
    /// (`from_lang` is honoured as a fallback, same flag.)
    pub encoding_from: Option<String>,
    /// --to / --to-encoding target encoding. For --convert this is
    /// the output encoding (default utf-8); for --encoding-convert
    /// the conversion target (default utf-8). (`to_lang` fallback.)
    pub encoding_to: Option<String>,
    pub encoding_bom: Option<bool>,
    /// keep | crlf | lf
    pub encoding_line_endings: Option<String>,
    pub encoding_out_dir: Option<PathBuf>,
    pub encoding_suffix: Option<String>,
    pub encoding_in_place: bool,
    pub encoding_backup: Option<bool>,
    pub encoding_force: bool,
    pub encoding_threshold: Option<u8>,
    pub help: bool,
    pub version: bool,
}

pub const HELP: &str = "\
SubDownloader-RS — automatic subtitle download/upload (Rust port of SubDownloader)

USAGE:
    subdownloader [OPTIONS] [PATHS...]
    With no CLI flags the GUI opens. Any CLI flag below switches to CLI mode.

ORIGINAL FLAGS (compatible with SubDownloader):
    -g, --gui                 Force GUI mode
    -c, --cli                 Force CLI mode
    -D, --download            Download subtitles (default)
    -U, --upload              Upload a paired subtitle (TheSubDB)
    -L, --list                List available subtitles, download nothing
    -V, --video <PATH>...     Video files/folders (also: bare positional paths)
    -l, --lang <LIST>         Languages, comma separated, repeatable (e.g. en,fa)
    -i, --interactive         Pick subtitles interactively from the list
        --rename-online       Keep the online subtitle filename
        --rename-video        Name after the video: Movie.en.srt (default)
        --rename-lang         Name with language: Movie.English.srt
        --rename-uploader     Name with uploader: Movie.en.uploader.srt
        --sol                 Server Over Local: overwrite existing subtitles
        --los                 Local Over Server: keep existing subtitles (default)
    -u, --user <NAME>         OpenSubtitles username (login for higher quota)
    -p, --pass <PASS>         OpenSubtitles password (session only, never saved)
    -q, --quiet               Only print errors and the summary
    -d, --debug               Verbose progress

ADDED FLAGS:
        --provider <ID>       Provider to use, repeatable:
                              opensubtitles | thesubdb | gestdown | subdl |
                              subf2m | none
        --api-key <KEY>       OpenSubtitles API key (or OPENSUBTITLES_API_KEY)
        --subdl-api-key <KEY> SubDL API key (or SUBDL_API_KEY; free key:
                              subdl.com -> account -> API, 2,000 searches
                              + 50 downloads/day)
        --proxy <URL>         Proxy for this run, overriding Settings >
                              Network: http://[user:pass@]host[:port],
                              https://, socks4://, socks4a:// (remote DNS),
                              socks5://, socks5h:// (remote DNS);
                              also --proxy none (direct) / system.
                              Manual proxies fail closed: no silent
                              direct fallback.
        --proxy-test          Test the configured (or --proxy) proxy,
                              print latency + exit IP + which endpoint
                              answered, exit nonzero on failure with a
                              plain-language diagnosis. Endpoints tried
                              in order: https://api.ipify.org?format=json,
                              https://api64.ipify.org?format=json,
                              https://ifconfig.me/ip
        --proxy-detect <H:P>  Probe host:port and report what it speaks
                              (SOCKS5 / HTTP / SOCKS4 / nothing listening).
                              Use when a proxy test fails: an HTTP setting
                              on a SOCKS5 port dies with 'tunnel error:
                              unexpected end of file'. localhost is probed
                              as 127.0.0.1 and ::1 (on Windows localhost
                              may resolve to ::1 while the proxy app
                              listens IPv4-only; the app treats a manual
                              localhost proxy as 127.0.0.1). To separate
                              an app problem from a proxy-app problem,
                              verify outside the app, e.g.:
                              curl.exe --proxy socks5h://127.0.0.1:9080 https://api.ipify.org
                              If curl fails too, the proxy app/upstream
                              is the problem, not this app.
        --recursive           Search folders recursively (default)
        --no-recursive        Only the given folder level
        --best                Download best per language (default in download mode)
        --dry-run             Search and report, write nothing
        --hash                Print moviehash + TheSubDB hash for each video
        --subtitle <PATH>     Subtitle file for --upload (default: paired file)
        --list-sites          List configured scraper sites and exit
        --site <NAME>         Restrict scraping to this site (repeatable)
        --convert-utf8        Auto-convert downloaded subtitles to the
                              configured target encoding (default: on, utf-8)
        --no-convert-utf8     Keep original encoding of downloads
        --find-best           Search and show only the best match per language
                              (score, confidence, match reasons; no download)

TRANSLATE / CONVERT (free online translation; text is sent to the service):
        --translate <FILE>    Translate a subtitle file
        --from <LANG>         Source language (default: config, en; 'auto'
                              only with libretranslate)
        --to <LANG>           Target language (default: config, fa)
        --provider <ID>       mymemory (default) | libretranslate
        --email <EMAIL>       MyMemory: your email raises free quota to
                              50,000 chars/day (5,000 anonymous)
        --endpoint <URL>      LibreTranslate instance URL (self-hosted ok)
        --convert <FILE>      Convert format/timing without translating
        --out-format <FMT>    srt | vtt | ass | sbv | sub | ttml
        --to-format <FMT>     Same as --out-format
        --out <PATH>          Output path (default: alongside input)
        --shift-ms <N>        Shift all cues by N milliseconds (+/-)
        --fps-from <FPS> --fps-to <FPS>
                              Rescale timings between frame rates
        --strip-tags          Remove formatting tags in output

ENCODING TOOLS:
        --detect-encoding <FILE>...
                              Print detected encoding, confidence,
                              alternatives and reason for each file
        --encoding-convert <FILE>...
                              Batch-convert text/subtitle files between
                              encodings (folders: subtitle/txt/html/xml
                              files; explicit files: any extension)
        --from <auto|ENC>     Source encoding (default: auto-detect)
        --to <ENC>            Target encoding (default: utf-8)
        --to-encoding <ENC>   Same as --to here; with --convert, the
                              output file encoding (default: utf-8)
        --bom / --no-bom      Write / omit a byte-order mark
        --line-endings <keep|crlf|lf>
                              Line endings in converted output
        --out-dir <DIR>       Write converted files under DIR
                              (folder structure preserved)
        --suffix <.utf8>      Write alongside as NAME.utf8.srt
        --in-place            Convert in place (default output mode
                              comes from config: in_place_backup)
        --backup / --no-backup
                              Keep a .bak copy when converting in place
        --recursive           Walk folders recursively
        --force               Convert even low-confidence detections
        --threshold <0-100>   Low-confidence threshold (default: config, 60)
                              Already-target and low-confidence files are
                              skipped; summary counts are printed and the
                              exit code is nonzero if any file failed.

TIME ADJUSTER TOOLS:
        --sync-one <CUE=TIME> One-point sync: cue N (1-based) should start at
                              TIME (mm:ss.mmm), shift everything
        --sync-two <CUE=TIME,CUE=TIME>
                              Two-point linear sync (fixes drift); repeat
                              --sync-one for multi-point piecewise sync
        --sort                Sort cues by start time
        --fix-short-lines     Extend too-short cues (reading-speed repair)
        --repair              Repair FTP-binary-damaged text before parsing
        --stamp <TEXT>        Insert a stamp line at the beginning
        --join <FILE>...      Join subtitle files into one (--out, --out-format)
        --split <FILE>        Split a subtitle file in two
        --split-at <CUE|TIME> Split point: cue number or mm:ss.mmm
        --rezero              Part 2 timings restart from zero
        --info <FILE>         Subtitle or video file information
    -h, --help                This help
        --version             Version

EXAMPLES:
    subdownloader -c -V ~/Movies -l en,fa
    subdownloader --cli --list -V \"Show.S01E02.mkv\" -l fa
    subdownloader -c --dry-run --provider thesubdb -V ~/Movies
    subdownloader -c -U -V Movie.mkv --subtitle Movie.en.srt -l en
    subdownloader --find-best -V Show.S01E02.1080p.WEB-DL-GRP.mkv -l fa,en
    subdownloader --translate Movie.en.srt --from en --to fa
    subdownloader --translate Movie.en.srt --to fa --provider libretranslate
    subdownloader --convert Movie.srt --to-format vtt --shift-ms 500
    subdownloader --convert Movie.srt --sync-two 1=00:01:02.500,900=01:32:10.000 --out Movie.synced.srt
    subdownloader --join CD1.srt CD2.srt --out Movie.srt
    subdownloader --split Movie.srt --split-at 00:45:00 --rezero
    subdownloader --info Movie.mkv
    subdownloader --detect-encoding Movie.fa.srt
    subdownloader --encoding-convert ~/Subs --recursive --to utf-8
    subdownloader --encoding-convert Movie.fa.srt --from windows-1256 --suffix .utf8
    subdownloader --convert Movie.srt --to-format srt --to-encoding windows-1256 --out Movie.fa.srt
    subdownloader --proxy socks5h://127.0.0.1:1080 --proxy-test
    subdownloader -c --proxy http://user:pass@proxy.example.com:3128 -V ~/Movies -l fa
    subdownloader -c --provider subdl --provider subf2m -V Movie.2024.mkv -l fa

Default providers: TheSubDB, Gestdown, SubDL and Subf2m. SubDL uses its
official API and needs a free key (subdl.com -> account -> API; without
one it reports one clear line and the others still search). Subf2m needs
no key and has plentiful Persian subtitles. Scraper sites (public pages)
are also available; built-in definitions ship disabled/unverified until
you enable + test them (GUI Settings > Sites) — including a SubDL web
scraper kept only as a fallback, so SubDL is never searched twice.
OpenSubtitles REST API is optional/off by default and needs your own key:
opensubtitles.com -> Consumers. Upload works via TheSubDB only
(OpenSubtitles has no REST upload). Proxy: GUI Settings > Network or
--proxy above; it applies to all network traffic.
";

pub fn parse_args(args: &[String]) -> Result<CliArgs, String> {
    let mut out = CliArgs::default();
    let mut i = 0;
    let mut positional_only = false;
    while i < args.len() {
        let arg = &args[i];
        let next = |i: &mut usize, flag: &str| -> Result<String, String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        if positional_only {
            out.videos.push(PathBuf::from(arg));
        } else if let Some((flag, value)) = arg.split_once('=').filter(|(f, _)| f.starts_with("--"))
        {
            match flag {
                "--lang" => add_languages(&mut out, value),
                "--provider" => out.providers.push(value.to_ascii_lowercase()),
                "--api-key" => out.api_key = Some(value.to_string()),
                "--subdl-api-key" => out.subdl_api_key = Some(value.to_string()),
                "--proxy" => out.proxy = Some(parse_proxy_arg(value)?),
                "--proxy-detect" => out.proxy_detect = Some(parse_host_port(value)?),
                "--user" => out.username = Some(value.to_string()),
                "--pass" => out.password = Some(value.to_string()),
                "--video" => out.videos.push(PathBuf::from(value)),
                "--subtitle" => out.subtitle = Some(PathBuf::from(value)),
                "--site" => out.sites.push(value.to_string()),
                "--translate" => {
                    out.mode = Mode::Translate;
                    out.tool_file = Some(PathBuf::from(value));
                }
                "--convert" => {
                    out.mode = Mode::Convert;
                    out.tool_file = Some(PathBuf::from(value));
                }
                "--from" => out.from_lang = Some(value.to_ascii_lowercase()),
                "--to" => out.to_lang = Some(value.to_ascii_lowercase()),
                "--out-format" | "--to-format" => out.out_format = Some(value.to_ascii_lowercase()),
                "--out" => out.out_path = Some(PathBuf::from(value)),
                "--shift-ms" => {
                    out.shift_ms = value
                        .parse()
                        .map_err(|_| "--shift-ms needs a number".to_string())?
                }
                "--fps-from" => {
                    out.fps_from = Some(
                        value
                            .parse()
                            .map_err(|_| "--fps-from needs a number".to_string())?,
                    )
                }
                "--fps-to" => {
                    out.fps_to = Some(
                        value
                            .parse()
                            .map_err(|_| "--fps-to needs a number".to_string())?,
                    )
                }
                "--email" => out.translate_email = Some(value.to_string()),
                "--endpoint" => out.translate_endpoint = Some(value.to_string()),
                "--split" => {
                    out.mode = Mode::Split;
                    out.tool_file = Some(PathBuf::from(value));
                }
                "--split-at" => out.split_at = Some(value.to_string()),
                "--info" => {
                    out.mode = Mode::Info;
                    out.tool_file = Some(PathBuf::from(value));
                }
                "--stamp" => out.stamp = Some(value.to_string()),
                "--detect-encoding" => {
                    out.mode = Mode::DetectEncoding;
                    out.encoding_files.push(PathBuf::from(value));
                }
                "--encoding-convert" => {
                    out.mode = Mode::EncodingConvert;
                    out.encoding_files.push(PathBuf::from(value));
                }
                "--to-encoding" => out.encoding_to = Some(value.to_ascii_lowercase()),
                "--line-endings" => out.encoding_line_endings = Some(parse_line_endings(value)?),
                "--out-dir" => out.encoding_out_dir = Some(PathBuf::from(value)),
                "--suffix" => out.encoding_suffix = Some(value.to_string()),
                "--threshold" => out.encoding_threshold = Some(parse_threshold(value)?),
                "--sync-one" => out.sync_points.push(parse_sync_point(value)?),
                "--sync-two" => {
                    for part in value.split(',') {
                        out.sync_points.push(parse_sync_point(part)?);
                    }
                }
                other => return Err(format!("unknown option {other} (see --help)")),
            }
        } else {
            match arg.as_str() {
                "--" => positional_only = true,
                "-g" | "--gui" => out.gui = true,
                "-c" | "--cli" => out.cli = true,
                "-D" | "--download" => out.mode = Mode::Download,
                "-U" | "--upload" => out.mode = Mode::Upload,
                "-L" | "--list" => out.mode = Mode::List,
                "--hash" => out.mode = Mode::Hash,
                "-i" | "--interactive" => out.interactive = true,
                "--rename-online" => out.rename = Some(RenamePolicy::Online),
                "--rename-video" => out.rename = Some(RenamePolicy::Video),
                "--rename-lang" => out.rename = Some(RenamePolicy::Language),
                "--rename-uploader" => out.rename = Some(RenamePolicy::Uploader),
                "--sol" => out.overwrite = Some(OverwritePolicy::Sol),
                "--los" => out.overwrite = Some(OverwritePolicy::Los),
                "--skip-existing" => out.overwrite = Some(OverwritePolicy::Skip),
                "-q" | "--quiet" => out.quiet = true,
                "-d" | "--debug" => out.debug = true,
                "--recursive" => out.recursive = Some(true),
                "--no-recursive" => out.recursive = Some(false),
                "--best" => out.best = true,
                "--dry-run" => out.dry_run = true,
                "--convert-utf8" => out.convert_to_utf8 = Some(true),
                "--no-convert-utf8" => out.convert_to_utf8 = Some(false),
                "-h" | "--help" => out.help = true,
                "--version" => out.version = true,
                "-V" | "--video" => {
                    // Original semantics: consume following non-flag paths.
                    let mut took = 0;
                    while let Some(p) = args.get(i + 1) {
                        if p.starts_with('-') && p.len() > 1 {
                            break;
                        }
                        out.videos.push(PathBuf::from(p));
                        i += 1;
                        took += 1;
                    }
                    if took == 0 {
                        return Err("-V/--video needs at least one path".into());
                    }
                }
                "-l" | "--lang" => {
                    let v = next(&mut i, "-l/--lang")?;
                    add_languages(&mut out, &v);
                }
                "--provider" => {
                    let v = next(&mut i, "--provider")?;
                    out.providers.push(v.to_ascii_lowercase());
                }
                "--api-key" => out.api_key = Some(next(&mut i, "--api-key")?),
                "--subdl-api-key" => out.subdl_api_key = Some(next(&mut i, "--subdl-api-key")?),
                "--proxy" => {
                    let v = next(&mut i, "--proxy")?;
                    out.proxy = Some(parse_proxy_arg(&v)?);
                }
                "--proxy-test" => out.proxy_test = true,
                "--proxy-detect" => {
                    let v = next(&mut i, "--proxy-detect")?;
                    out.proxy_detect = Some(parse_host_port(&v)?);
                }
                "-u" | "--user" => out.username = Some(next(&mut i, "-u/--user")?),
                "-p" | "--pass" => out.password = Some(next(&mut i, "-p/--pass")?),
                "--subtitle" => out.subtitle = Some(PathBuf::from(next(&mut i, "--subtitle")?)),
                "--list-sites" => out.list_sites = true,
                "--find-best" => out.mode = Mode::FindBest,
                "--translate" => {
                    out.mode = Mode::Translate;
                    out.tool_file = Some(PathBuf::from(next(&mut i, "--translate")?));
                }
                "--convert" => {
                    out.mode = Mode::Convert;
                    out.tool_file = Some(PathBuf::from(next(&mut i, "--convert")?));
                }
                "--from" => out.from_lang = Some(next(&mut i, "--from")?.to_ascii_lowercase()),
                "--to" => out.to_lang = Some(next(&mut i, "--to")?.to_ascii_lowercase()),
                "--out-format" | "--to-format" => {
                    out.out_format = Some(next(&mut i, "--out-format")?.to_ascii_lowercase())
                }
                "--out" => out.out_path = Some(PathBuf::from(next(&mut i, "--out")?)),
                "--shift-ms" => {
                    let v = next(&mut i, "--shift-ms")?;
                    out.shift_ms = v
                        .parse()
                        .map_err(|_| "--shift-ms needs a number".to_string())?;
                }
                "--fps-from" => {
                    let v = next(&mut i, "--fps-from")?;
                    out.fps_from = Some(
                        v.parse()
                            .map_err(|_| "--fps-from needs a number".to_string())?,
                    );
                }
                "--fps-to" => {
                    let v = next(&mut i, "--fps-to")?;
                    out.fps_to = Some(
                        v.parse()
                            .map_err(|_| "--fps-to needs a number".to_string())?,
                    );
                }
                "--email" => out.translate_email = Some(next(&mut i, "--email")?),
                "--endpoint" => out.translate_endpoint = Some(next(&mut i, "--endpoint")?),
                "--strip-tags" => out.strip_tags = true,
                "--sort" => out.sort = true,
                "--fix-short-lines" => out.fix_short_lines = true,
                "--repair" => out.repair = true,
                "--rezero" => out.rezero = true,
                "--stamp" => out.stamp = Some(next(&mut i, "--stamp")?),
                "--sync-one" => {
                    let v = next(&mut i, "--sync-one")?;
                    out.sync_points.push(parse_sync_point(&v)?);
                }
                "--sync-two" => {
                    let v = next(&mut i, "--sync-two")?;
                    for part in v.split(',') {
                        out.sync_points.push(parse_sync_point(part)?);
                    }
                }
                "--join" => {
                    out.mode = Mode::Join;
                    let mut took = 0;
                    while let Some(p) = args.get(i + 1) {
                        if p.starts_with('-') && p.len() > 1 {
                            break;
                        }
                        out.join_files.push(PathBuf::from(p));
                        i += 1;
                        took += 1;
                    }
                    if took < 2 {
                        return Err("--join needs at least two subtitle files".into());
                    }
                }
                "--split" => {
                    out.mode = Mode::Split;
                    out.tool_file = Some(PathBuf::from(next(&mut i, "--split")?));
                }
                "--split-at" => out.split_at = Some(next(&mut i, "--split-at")?),
                "--info" => {
                    out.mode = Mode::Info;
                    out.tool_file = Some(PathBuf::from(next(&mut i, "--info")?));
                }
                "--site" => out.sites.push(next(&mut i, "--site")?),
                "--detect-encoding" | "--encoding-convert" => {
                    out.mode = if arg == "--detect-encoding" {
                        Mode::DetectEncoding
                    } else {
                        Mode::EncodingConvert
                    };
                    // Consume following non-flag paths (like --join);
                    // zero is allowed here, positional paths after
                    // other flags are merged in at run time.
                    while let Some(p) = args.get(i + 1) {
                        if p.starts_with('-') && p.len() > 1 {
                            break;
                        }
                        out.encoding_files.push(PathBuf::from(p));
                        i += 1;
                    }
                }
                "--to-encoding" => {
                    out.encoding_to = Some(next(&mut i, "--to-encoding")?.to_ascii_lowercase())
                }
                "--bom" => out.encoding_bom = Some(true),
                "--no-bom" => out.encoding_bom = Some(false),
                "--line-endings" => {
                    let v = next(&mut i, "--line-endings")?;
                    out.encoding_line_endings = Some(parse_line_endings(&v)?);
                }
                "--out-dir" => {
                    out.encoding_out_dir = Some(PathBuf::from(next(&mut i, "--out-dir")?))
                }
                "--suffix" => out.encoding_suffix = Some(next(&mut i, "--suffix")?),
                "--in-place" => out.encoding_in_place = true,
                "--backup" => out.encoding_backup = Some(true),
                "--no-backup" => out.encoding_backup = Some(false),
                "--force" => out.encoding_force = true,
                "--threshold" => {
                    let v = next(&mut i, "--threshold")?;
                    out.encoding_threshold = Some(parse_threshold(&v)?);
                }
                other if other.starts_with('-') && other.len() > 1 => {
                    // Combined short flags like -cq or -cD.
                    if other[1..].chars().all(|c| "gcDULiqd".contains(c)) {
                        for c in other[1..].chars() {
                            match c {
                                'g' => out.gui = true,
                                'c' => out.cli = true,
                                'D' => out.mode = Mode::Download,
                                'U' => out.mode = Mode::Upload,
                                'L' => out.mode = Mode::List,
                                'i' => out.interactive = true,
                                'q' => out.quiet = true,
                                'd' => out.debug = true,
                                _ => unreachable!(),
                            }
                        }
                    } else {
                        return Err(format!("unknown option {other} (see --help)"));
                    }
                }
                path => out.videos.push(PathBuf::from(path)),
            }
        }
        i += 1;
    }
    Ok(out)
}

fn add_languages(out: &mut CliArgs, value: &str) {
    let (ok, _bad) = parse_language_list(value);
    for code in ok {
        if !out.languages.contains(&code) {
            out.languages.push(code);
        }
    }
}

/// Parse a `--proxy` value: a proxy URL (all schemes, `user:pass@`
/// included) or the mode words `none`/`direct`/`system`.
fn parse_proxy_arg(value: &str) -> Result<ProxyConfig, String> {
    match ProxyMode::from_name(value) {
        Some(ProxyMode::None) => Ok(ProxyConfig {
            mode: ProxyMode::None,
            ..ProxyConfig::default()
        }),
        Some(ProxyMode::System) => Ok(ProxyConfig {
            mode: ProxyMode::System,
            ..ProxyConfig::default()
        }),
        // "manual" alone carries no endpoint, and anything else must
        // be a full URL — both go through parse_url for a clear error.
        _ => ProxyConfig::parse_url(value).map_err(|e| format!("invalid --proxy: {e}")),
    }
}

/// Parse `--proxy-detect` host:port (`[::1]:9080` for IPv6).
fn parse_host_port(value: &str) -> Result<(String, u16), String> {
    let value = value.trim();
    let (host, port) = if let Some(rest) = value.strip_prefix('[') {
        let (host, rest) = rest
            .split_once(']')
            .ok_or_else(|| format!("invalid --proxy-detect '{value}': expected host:port"))?;
        let port = rest
            .strip_prefix(':')
            .ok_or_else(|| format!("invalid --proxy-detect '{value}': expected host:port"))?;
        (host.to_string(), port)
    } else {
        let (host, port) = value
            .rsplit_once(':')
            .ok_or_else(|| format!("invalid --proxy-detect '{value}': expected host:port"))?;
        (host.to_string(), port)
    };
    if host.is_empty() {
        return Err(format!("invalid --proxy-detect '{value}': empty host"));
    }
    let port: u16 = port
        .parse()
        .map_err(|_| format!("invalid --proxy-detect '{value}': bad port"))?;
    if port == 0 {
        return Err(format!("invalid --proxy-detect '{value}': port 0"));
    }
    Ok((host, port))
}

fn parse_line_endings(value: &str) -> Result<String, String> {
    match value.to_ascii_lowercase().as_str() {
        "keep" | "crlf" | "lf" => Ok(value.to_ascii_lowercase()),
        other => Err(format!(
            "--line-endings must be keep|crlf|lf, not '{other}'"
        )),
    }
}

fn parse_threshold(value: &str) -> Result<u8, String> {
    let n: u8 = value
        .parse()
        .map_err(|_| "--threshold needs a number 0-100".to_string())?;
    if n > 100 {
        return Err("--threshold needs a number 0-100".into());
    }
    Ok(n)
}

/// True when these args should run the CLI instead of the GUI.
pub fn wants_cli(args: &CliArgs) -> bool {
    args.list_sites
        || args.proxy_test
        || args.proxy_detect.is_some()
        || args.proxy.is_some()
        || args.subdl_api_key.is_some()
        || args.cli
        || args.help
        || args.version
        || args.mode != Mode::Download
        || args.interactive
        || args.dry_run
        || !args.videos.is_empty()
}

fn apply_to_config(args: &CliArgs, config: &mut AppConfig) {
    if !args.languages.is_empty() {
        config.languages = args.languages.clone();
    }
    if !args.providers.is_empty() {
        config.enabled_providers = if args.providers.iter().any(|p| p == "none") {
            vec![]
        } else {
            args.providers.clone()
        };
    }
    if let Some(key) = &args.api_key {
        config.opensubtitles_api_key = Some(key.clone());
    }
    // SubDL key precedence: --subdl-api-key > SUBDL_API_KEY > config.
    if let Ok(key) = std::env::var("SUBDL_API_KEY") {
        if !key.trim().is_empty() {
            config.subdl_api_key = key.trim().to_string();
        }
    }
    if let Some(key) = &args.subdl_api_key {
        config.subdl_api_key = key.trim().to_string();
    }
    if let Some(proxy) = &args.proxy {
        config.proxy = proxy.clone();
    }
    if let Some(r) = args.rename {
        config.rename_policy = r;
    }
    if let Some(o) = args.overwrite {
        config.overwrite_policy = o;
    }
    if let Some(r) = args.recursive {
        config.recursive = r;
    }
    if let Some(c) = args.convert_to_utf8 {
        config.convert_to_utf8 = c;
        config.encoding_auto_convert_downloads = c;
    }
    if !args.sites.is_empty() {
        config.site_filter = args.sites.clone();
        // --site implies those sites are on for this run.
        for site in &mut config.sites {
            if args
                .sites
                .iter()
                .any(|f| f.eq_ignore_ascii_case(&site.name) || f == &site.provider_id())
            {
                site.enabled = true;
            }
        }
    }
}

/// Run the CLI. Returns a process exit code.
pub fn run(args: CliArgs) -> i32 {
    if args.help {
        print!("{HELP}");
        return 0;
    }
    if args.version {
        println!("{APP_NAME} {APP_VERSION}");
        return 0;
    }
    if let Some((host, port)) = &args.proxy_detect {
        let detection = sd_net::detect_proxy(host, *port, std::time::Duration::from_secs(5));
        println!("{}", detection.summary);
        if !detection.detail.is_empty() {
            println!("Detail: {}", detection.detail);
        }
        if let Some(kind) = detection.kind {
            let host = detection.suggested_host.as_deref().unwrap_or(host);
            println!("Try: --proxy {}://{}:{}", kind.scheme(), host, port);
            return 0;
        }
        return 1;
    }
    if args.proxy_test {
        let mut config = AppConfig::load();
        apply_to_config(&args, &mut config);
        if !args.quiet {
            println!(
                "Testing proxy {} via {} …",
                config.proxy.display_masked(),
                sd_net::TEST_ENDPOINTS.join(", ")
            );
        }
        return match sd_net::test_proxy_with_fallback(&config.proxy) {
            Ok(report) => {
                println!(
                    "Proxy test OK ({}): {:.0} ms{}, answered by {}",
                    config.proxy.display_masked(),
                    report.latency.as_secs_f64() * 1000.0,
                    report
                        .exit_ip
                        .map(|ip| format!(", exit IP {ip}"))
                        .unwrap_or_default(),
                    report.endpoint
                );
                0
            }
            Err(e) => {
                eprintln!("Proxy test failed: {e}");
                1
            }
        };
    }
    if args.list_sites {
        let config = AppConfig::load();
        println!(
            "Configured scraper sites (config schema v{}):",
            config.schema_version
        );
        for site in &config.sites {
            println!(
                "  [{}] {}{} — {}",
                if site.enabled { "on" } else { "off" },
                site.name,
                if site.verified { "" } else { " (unverified)" },
                site.search_url_template
            );
            if !site.notes.is_empty() {
                println!("      {}", site.notes);
            }
        }
        println!("Enable/edit sites in the GUI Settings > Sites or the config file.");
        return 0;
    }
    if matches!(
        args.mode,
        Mode::Translate
            | Mode::Convert
            | Mode::Join
            | Mode::Split
            | Mode::Info
            | Mode::DetectEncoding
            | Mode::EncodingConvert
    ) {
        let mut config = AppConfig::load();
        apply_to_config(&args, &mut config);
        return match args.mode {
            Mode::Translate => run_translate(&args, &config),
            Mode::Convert => run_convert(&args, &config),
            Mode::Join => run_join(&args, &config),
            Mode::Split => run_split(&args, &config),
            Mode::DetectEncoding => run_detect_encoding(&args, &config),
            Mode::EncodingConvert => run_encoding_convert(&args, &config),
            _ => run_info(&args, &config),
        };
    }
    if args.videos.is_empty() {
        eprintln!("No video paths given. Use -V <paths...> or positional paths (see --help).");
        return 2;
    }
    let mut config = AppConfig::load();
    apply_to_config(&args, &mut config);
    let login = match (&args.username, &args.password) {
        (Some(u), Some(p)) => Some((u.as_str(), p.as_str())),
        _ => None,
    };
    let (registry, login_error) = match sd_engine::default_registry_with_login(&config, login) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if let Some(err) = login_error {
        eprintln!("OpenSubtitles login failed (continuing with API-key quota): {err}");
    } else if login.is_some() && !args.quiet {
        println!("Logged in to OpenSubtitles");
    }

    let quiet = args.quiet;
    let progress = move |event: sd_engine::ProgressEvent| {
        if !quiet {
            println!("{}", event.describe());
        }
    };

    match args.mode {
        Mode::Hash => run_hash(&args, &config),
        Mode::FindBest => run_find_best(&args, &config, &registry, &progress),
        Mode::Translate
        | Mode::Convert
        | Mode::Join
        | Mode::Split
        | Mode::Info
        | Mode::DetectEncoding
        | Mode::EncodingConvert => {
            unreachable!("handled above")
        }
        Mode::List => run_list(&args, &config, &registry, &progress),
        Mode::Upload => run_upload(&args, &config, &registry),
        Mode::Download => {
            if args.interactive {
                run_interactive(&args, &config, &registry, &progress)
            } else {
                let summary =
                    sd_engine::run_batch(&registry, &config, &args.videos, args.dry_run, &progress);
                println!(
                    "Summary: {} downloaded, {} skipped, {} failed",
                    summary.downloaded.len(),
                    summary.skipped,
                    summary.failed
                );
                if summary.failed > 0 {
                    1
                } else {
                    0
                }
            }
        }
    }
}

fn run_hash(args: &CliArgs, config: &AppConfig) -> i32 {
    let videos = sd_scan::scan_paths(&args.videos, config.recursive);
    if videos.is_empty() {
        eprintln!("No video files found.");
        return 1;
    }
    let mut failures = 0;
    for video in &videos {
        match sd_hash::hash_file(&video.path) {
            Ok(h) => println!(
                "{}\n  moviehash: {}\n  thesubdb:  {}\n  title: {}{}{}",
                video.path.display(),
                h.moviehash,
                h.thesubdb,
                video.title,
                video.year.map(|y| format!(" ({y})")).unwrap_or_default(),
                match (video.season, video.episode) {
                    (Some(s), Some(e)) => format!(" S{s:02}E{e:02}"),
                    _ => String::new(),
                }
            ),
            Err(e) => {
                failures += 1;
                eprintln!("{}: {e}", video.path.display());
            }
        }
    }
    if failures > 0 {
        1
    } else {
        0
    }
}

fn run_list(
    args: &CliArgs,
    config: &AppConfig,
    registry: &sd_providers::ProviderRegistry,
    progress: &(dyn Fn(sd_engine::ProgressEvent) + Send + Sync),
) -> i32 {
    let videos = sd_scan::scan_paths(&args.videos, config.recursive);
    if videos.is_empty() {
        eprintln!("No video files found.");
        return 1;
    }
    for video in &videos {
        let result = sd_engine::search_video(registry, config, video, &|e| progress(e));
        println!(
            "\n{} — {} candidate(s)",
            video.file_name(),
            result.candidates.len()
        );
        for err in &result.errors {
            println!("  ! {err}");
        }
        println!(
            "  {:>3}  {:<4} {:<22} {:>6} {:>8}  {}",
            "#", "lang", "provider", "score", "d/l", "release [match reasons]"
        );
        for (idx, c) in result.candidates.iter().enumerate() {
            println!(
                "  {:>3}  {:<4} {:<22} {:>6.0} {:>8}  {}{}{}  [{}]",
                idx + 1,
                c.language,
                c.provider_id,
                c.score,
                c.download_count,
                c.release,
                if c.hearing_impaired { " [HI]" } else { "" },
                if c.season_pack { " [season pack]" } else { "" },
                c.match_explanation
            );
        }
    }
    0
}

fn run_interactive(
    args: &CliArgs,
    config: &AppConfig,
    registry: &sd_providers::ProviderRegistry,
    progress: &(dyn Fn(sd_engine::ProgressEvent) + Send + Sync),
) -> i32 {
    let videos = sd_scan::scan_paths(&args.videos, config.recursive);
    let stdin = std::io::stdin();
    let mut failures = 0;
    for video in &videos {
        let result = sd_engine::search_video(registry, config, video, &|e| progress(e));
        if result.candidates.is_empty() {
            println!("{}: no subtitles found", video.file_name());
            continue;
        }
        println!("\n{}", video.file_name());
        for (idx, c) in result.candidates.iter().enumerate() {
            println!(
                "  {:>3}. [{}] {} {}{} (score {:.0}, {} downloads) [{}]",
                idx + 1,
                c.language,
                c.provider_id,
                c.release,
                if c.season_pack { " [season pack]" } else { "" },
                c.score,
                c.download_count,
                c.match_explanation
            );
        }
        print!(
            "Choose numbers to download (comma separated, Enter = best per language, q = skip): "
        );
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        if stdin.lock().read_line(&mut line).is_err() {
            break;
        }
        let line = line.trim();
        if line.eq_ignore_ascii_case("q") {
            continue;
        }
        let chosen: Vec<&sd_core::SubtitleCandidate> = if line.is_empty() {
            sd_engine::best_per_language(&result.candidates, &config.languages)
        } else {
            line.split(',')
                .filter_map(|n| n.trim().parse::<usize>().ok())
                .filter_map(|n| result.candidates.get(n.wrapping_sub(1)))
                .collect()
        };
        for candidate in chosen {
            if args.dry_run {
                println!(
                    "dry-run: would download {} from {}",
                    candidate.language, candidate.provider_id
                );
                continue;
            }
            match sd_engine::download_candidate(registry, config, video, candidate, &|e| {
                progress(e)
            }) {
                Ok(_) => {}
                Err(e) => {
                    failures += 1;
                    eprintln!("Download failed: {e}");
                }
            }
        }
    }
    if failures > 0 {
        1
    } else {
        0
    }
}

fn run_upload(
    args: &CliArgs,
    config: &AppConfig,
    registry: &sd_providers::ProviderRegistry,
) -> i32 {
    let videos = sd_scan::scan_paths(&args.videos, config.recursive);
    let Some(video) = videos.first() else {
        eprintln!("No video file found for upload.");
        return 1;
    };
    let language = config
        .languages
        .first()
        .cloned()
        .unwrap_or_else(|| "en".to_string());
    let subtitle = match &args.subtitle {
        Some(p) => p.clone(),
        None => match video.existing_subtitles.first() {
            Some(p) => p.clone(),
            None => {
                eprintln!(
                    "No paired subtitle found next to {}; pass --subtitle <path>.",
                    video.file_name()
                );
                return 1;
            }
        },
    };
    // Upload-capable provider: TheSubDB (OpenSubtitles has no REST upload).
    let provider_id = config
        .enabled_providers
        .iter()
        .find(|id| {
            registry
                .get(id)
                .map(|p| p.capabilities().upload)
                .unwrap_or(false)
        })
        .cloned()
        .unwrap_or_else(|| "thesubdb".to_string());
    println!(
        "Uploading {} for {} ({}) via {provider_id}…",
        subtitle.display(),
        video.file_name(),
        language
    );
    match sd_engine::upload_subtitle(registry, &provider_id, &video.path, &subtitle, &language) {
        Ok(msg) => {
            println!("{msg}");
            0
        }
        Err(e) => {
            eprintln!("Upload failed: {e}");
            1
        }
    }
}

fn tool_output_path(
    args: &CliArgs,
    input: &std::path::Path,
    lang: Option<&str>,
    format: sd_subtitle::SubFormat,
) -> PathBuf {
    if let Some(out) = &args.out_path {
        return out.clone();
    }
    let stem = input
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "subtitle".into());
    // Drop an existing language suffix (Movie.en -> Movie) when adding one.
    let stem = match lang {
        Some(_) => match stem.rsplit_once('.') {
            Some((base, suffix)) if sd_core::language_by_code(suffix).is_some() => base.to_string(),
            _ => stem,
        },
        None => stem,
    };
    let name = match lang {
        Some(l) => format!("{stem}.{l}.{}", format.extension()),
        None => format!("{stem}.{}", format.extension()),
    };
    input.with_file_name(name)
}

fn parse_out_format(
    args: &CliArgs,
    input: &std::path::Path,
) -> Result<sd_subtitle::SubFormat, String> {
    match &args.out_format {
        Some(f) => sd_subtitle::SubFormat::from_name(f)
            .ok_or_else(|| format!("unknown format '{f}' (srt|vtt|ass|sbv|sub|ttml)")),
        None => Ok(input
            .extension()
            .and_then(|e| sd_subtitle::SubFormat::from_extension(&e.to_string_lossy()))
            .unwrap_or(sd_subtitle::SubFormat::Srt)),
    }
}

fn run_convert(args: &CliArgs, config: &AppConfig) -> i32 {
    let Some(input) = &args.tool_file else {
        eprintln!("--convert needs a subtitle file");
        return 2;
    };
    let mut sub = if args.repair {
        match std::fs::read(input) {
            Ok(bytes) => {
                let text = sd_subtitle::decode_bytes(&bytes);
                let outcome = sd_subtitle::repair_damaged_text(&text);
                for note in &outcome.notes {
                    println!("repair: {note}");
                }
                match sd_subtitle::Subtitle::parse(outcome.text.as_bytes(), None) {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("Cannot parse repaired {}: {e}", input.display());
                        return 1;
                    }
                }
            }
            Err(e) => {
                eprintln!("Cannot read {}: {e}", input.display());
                return 1;
            }
        }
    } else {
        match sd_subtitle::Subtitle::from_path(input) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("Cannot read {}: {e}", input.display());
                return 1;
            }
        }
    };
    if !args.sync_points.is_empty() {
        let points: Vec<sd_subtitle::SyncPoint> = args
            .sync_points
            .iter()
            .map(|(cue, ms)| sd_subtitle::SyncPoint {
                cue_index: cue.saturating_sub(1),
                correct_ms: *ms,
            })
            .collect();
        let r = if points.len() == 1 {
            sub.sync_one(points[0]);
            Ok(())
        } else if points.len() == 2 {
            sub.sync_two(points[0], points[1])
        } else {
            sub.sync_piecewise(&points)
        };
        if let Err(e) = r {
            eprintln!("Sync failed: {e}");
            return 1;
        }
    }
    if args.sort {
        sub.sort_by_time();
    }
    if args.fix_short_lines {
        let fixed = sub.fix_short_lines(config.short_line_max_cps, 80);
        println!("Extended {fixed} too-short cue(s)");
    }
    if args.shift_ms != 0 {
        sub.shift_ms(args.shift_ms, None);
    }
    if let (Some(from), Some(to)) = (args.fps_from, args.fps_to) {
        sub.fps_convert(from, to);
    }
    if args.strip_tags {
        sub.strip_tags();
    }
    if let Some(stamp) = &args.stamp {
        sub.apply_stamp(stamp, sd_subtitle::StampPosition::Beginning);
    }
    let format = match parse_out_format(args, input) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let out = tool_output_path(args, input, None, format);
    if out == *input {
        eprintln!("Output would overwrite the input; pass --out <path> or a different --to-format");
        return 2;
    }
    // --to-encoding ENC (default utf-8): write the rendered subtitle
    // in that encoding instead of plain UTF-8.
    if args.encoding_to.is_some()
        || args.encoding_bom.is_some()
        || args.encoding_line_endings.is_some()
    {
        let target = args.encoding_to.as_deref().unwrap_or("utf-8");
        let Some(info) = sd_encoding::encoding_by_name(target) else {
            eprintln!("Unknown encoding '{target}' (see --detect-encoding / GUI encoding list)");
            return 2;
        };
        let options = sd_encoding::ConvertOptions {
            bom: args.encoding_bom.unwrap_or(config.encoding_bom),
            line_endings: line_endings_option(args),
            unmappable: sd_encoding::UnmappablePolicy::ReplaceQuestion,
        };
        let text = sub.to_format_string(format);
        return match sd_encoding::encode(&text, &info.name, &options) {
            Ok(encoded) => match std::fs::write(&out, &encoded.bytes) {
                Ok(()) => {
                    println!(
                        "Converted {} cue(s) -> {} ({}{})",
                        sub.cues.len(),
                        out.display(),
                        info.name,
                        if encoded.loss_count > 0 {
                            format!(", {} character(s) not representable", encoded.loss_count)
                        } else {
                            String::new()
                        }
                    );
                    0
                }
                Err(e) => {
                    eprintln!("Cannot write {}: {e}", out.display());
                    1
                }
            },
            Err(e) => {
                eprintln!("Cannot encode as {}: {e}", info.name);
                1
            }
        };
    }
    match sub.save_to(&out, format) {
        Ok(()) => {
            println!("Converted {} cue(s) -> {}", sub.cues.len(), out.display());
            0
        }
        Err(e) => {
            eprintln!("Cannot write {}: {e}", out.display());
            1
        }
    }
}

fn line_endings_option(args: &CliArgs) -> sd_encoding::LineEndings {
    match args.encoding_line_endings.as_deref() {
        Some("crlf") => sd_encoding::LineEndings::Crlf,
        Some("lf") => sd_encoding::LineEndings::Lf,
        _ => sd_encoding::LineEndings::Keep,
    }
}

// ---------------------------------------------------------- encoding tools

/// Extensions picked up when walking a folder for encoding tools:
/// subtitle formats plus plain text / HTML / XML.
pub const ENCODING_WALK_EXTENSIONS: &[&str] = &[
    "srt", "sub", "ass", "ssa", "vtt", "sbv", "ttml", "dfxp", "mpl2", "jss", "txt", "html", "htm",
    "xml",
];

fn encoding_walkable(path: &std::path::Path) -> bool {
    path.extension()
        .map(|e| {
            ENCODING_WALK_EXTENSIONS.contains(&e.to_string_lossy().to_ascii_lowercase().as_str())
        })
        .unwrap_or(false)
}

/// Expand inputs for the encoding tools into (file, relative path)
/// pairs. Explicit files are taken as-is, whatever their extension;
/// folders contribute their walkable files (top level only, or the
/// whole tree with `recursive`), with paths relative to the folder
/// so `--out-dir` can preserve the structure. Missing inputs are
/// returned as error strings. Results are sorted and de-duplicated.
pub fn collect_encoding_files(
    inputs: &[PathBuf],
    recursive: bool,
) -> (Vec<(PathBuf, PathBuf)>, Vec<String>) {
    let mut files: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut errors = Vec::new();
    fn walk(
        dir: &std::path::Path,
        root: &std::path::Path,
        recursive: bool,
        files: &mut Vec<(PathBuf, PathBuf)>,
        errors: &mut Vec<String>,
    ) {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) => {
                errors.push(format!("{}: {e}", dir.display()));
                return;
            }
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                if recursive {
                    walk(&path, root, recursive, files, errors);
                }
            } else if encoding_walkable(&path) {
                let rel = path
                    .strip_prefix(root)
                    .map(|r| r.to_path_buf())
                    .unwrap_or_else(|_| {
                        path.file_name()
                            .map(PathBuf::from)
                            .unwrap_or_else(|| path.clone())
                    });
                files.push((path, rel));
            }
        }
    }
    for input in inputs {
        if input.is_dir() {
            walk(input, input, recursive, &mut files, &mut errors);
        } else if input.is_file() {
            let rel = input
                .file_name()
                .map(PathBuf::from)
                .unwrap_or_else(|| input.clone());
            files.push((input.clone(), rel));
        } else {
            errors.push(format!("{}: no such file or folder", input.display()));
        }
    }
    files.sort();
    files.dedup_by(|a, b| a.0 == b.0);
    (files, errors)
}

/// Options for one `--encoding-convert` batch.
#[derive(Clone)]
pub struct EncodingConvertOptions {
    /// Source encoding name, or `None` for auto-detect.
    pub from: Option<String>,
    /// Target encoding name (canonical, e.g. `utf-8`).
    pub to: String,
    pub bom: bool,
    pub line_endings: sd_encoding::LineEndings,
    pub out_dir: Option<PathBuf>,
    pub suffix: Option<String>,
    pub in_place: bool,
    pub backup: bool,
    pub recursive: bool,
    pub force: bool,
    pub threshold: u8,
    /// Config default when no output flag is given:
    /// `in_place_backup` | `suffix` | `output_folder`.
    pub output_mode: String,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct EncodingSummary {
    pub converted: usize,
    pub skipped: usize,
    pub failed: usize,
    pub low_confidence: usize,
}

fn suffixed_path(input: &std::path::Path, suffix: &str) -> PathBuf {
    let suffix = if suffix.starts_with('.') {
        suffix.to_string()
    } else {
        format!(".{suffix}")
    };
    let stem = input
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "subtitle".into());
    let name = match input.extension() {
        Some(ext) => format!("{stem}{suffix}.{}", ext.to_string_lossy()),
        None => format!("{stem}{suffix}"),
    };
    input.with_file_name(name)
}

fn encoding_destination(
    input: &std::path::Path,
    rel: &std::path::Path,
    opts: &EncodingConvertOptions,
) -> PathBuf {
    if let Some(out_dir) = &opts.out_dir {
        return out_dir.join(rel);
    }
    if let Some(suffix) = &opts.suffix {
        return suffixed_path(input, suffix);
    }
    if opts.in_place {
        return input.to_path_buf();
    }
    match opts.output_mode.as_str() {
        "suffix" => suffixed_path(input, &format!(".{}", opts.to.replace('-', ""))),
        "output_folder" => input
            .parent()
            .map(|p| p.join("converted"))
            .unwrap_or_else(|| PathBuf::from("converted"))
            .join(
                input
                    .file_name()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("subtitle")),
            ),
        // in_place_backup (and anything unknown): in place; the
        // backup itself is governed by opts.backup.
        _ => input.to_path_buf(),
    }
}

/// Run one encoding-conversion batch, reporting each file through
/// `log`. Already-target files are skipped; low-confidence
/// detections are skipped (counted separately) unless `force` or an
/// explicit source encoding was given; mojibake is fixed.
pub fn convert_encoding_batch(
    inputs: &[PathBuf],
    opts: &EncodingConvertOptions,
    log: &mut dyn FnMut(String),
) -> EncodingSummary {
    let mut summary = EncodingSummary::default();
    let (files, errors) = collect_encoding_files(inputs, opts.recursive);
    for error in errors {
        summary.failed += 1;
        log(format!("failed {error}"));
    }
    let target = sd_engine::canonical_encoding(&opts.to);
    for (input, rel) in &files {
        let bytes = match std::fs::read(input) {
            Ok(b) => b,
            Err(e) => {
                summary.failed += 1;
                log(format!("failed {}: {e}", input.display()));
                continue;
            }
        };
        let detection = sd_encoding::detect(&bytes);
        let source = match &opts.from {
            Some(from) => sd_engine::canonical_encoding(from),
            None => detection.encoding.clone(),
        };
        if !detection.mojibake
            && sd_engine::already_target_encoding(&source, &target)
            && sd_engine::bom_state_matches(&bytes, &target, opts.bom)
        {
            summary.skipped += 1;
            log(format!("skipped {}: already {}", input.display(), target));
            continue;
        }
        if opts.from.is_none() && !opts.force && detection.confidence < opts.threshold {
            summary.low_confidence += 1;
            log(format!(
                "low-confidence {}: {} ({}% < {}% threshold), skipped (use --force or --from)",
                input.display(),
                detection.encoding,
                detection.confidence,
                opts.threshold
            ));
            continue;
        }
        let options = sd_encoding::ConvertOptions {
            bom: opts.bom,
            line_endings: opts.line_endings,
            unmappable: sd_encoding::UnmappablePolicy::ReplaceQuestion,
        };
        let converted = if detection.mojibake && opts.from.is_none() {
            sd_encoding::decode(&bytes, &detection.encoding).and_then(|(text, _)| {
                match sd_encoding::fix_mojibake(&text) {
                    Some(fixed) => sd_encoding::encode(&fixed, &target, &options)
                        .map(|e| (e.bytes, e.loss_count)),
                    None => sd_encoding::convert_bytes(&bytes, Some(&source), &target, &options)
                        .map(|c| (c.bytes, c.loss_count)),
                }
            })
        } else {
            sd_encoding::convert_bytes(&bytes, Some(&source), &target, &options)
                .map(|c| (c.bytes, c.loss_count))
        };
        let (out_bytes, loss_count) = match converted {
            Ok(v) => v,
            Err(e) => {
                summary.failed += 1;
                log(format!(
                    "failed {}: {} -> {}: {e}",
                    input.display(),
                    source,
                    target
                ));
                continue;
            }
        };
        let dest = encoding_destination(input, rel, opts);
        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    summary.failed += 1;
                    log(format!("failed {}: {e}", dest.display()));
                    continue;
                }
            }
        }
        if dest == *input && opts.backup {
            let mut bak = input.as_os_str().to_owned();
            bak.push(".bak");
            if let Err(e) = std::fs::write(PathBuf::from(&bak), &bytes) {
                summary.failed += 1;
                log(format!(
                    "failed {}: could not write backup {}: {e}",
                    input.display(),
                    PathBuf::from(&bak).display()
                ));
                continue;
            }
        }
        match sd_engine::write_atomic(&dest, &out_bytes) {
            Ok(()) => {
                summary.converted += 1;
                log(format!(
                    "converted {}: {} ({}%) -> {}{} => {}",
                    input.display(),
                    source,
                    detection.confidence,
                    target,
                    if loss_count > 0 {
                        format!(" ({loss_count} character(s) not representable)")
                    } else {
                        String::new()
                    },
                    dest.display()
                ));
            }
            Err(e) => {
                summary.failed += 1;
                log(format!("failed {}: {e}", dest.display()));
            }
        }
    }
    summary
}

fn encoding_inputs(args: &CliArgs) -> Vec<PathBuf> {
    let mut inputs = args.encoding_files.clone();
    inputs.extend(args.videos.iter().cloned());
    inputs
}

fn run_detect_encoding(args: &CliArgs, _config: &AppConfig) -> i32 {
    let inputs = encoding_inputs(args);
    if inputs.is_empty() {
        eprintln!("--detect-encoding needs at least one file");
        return 2;
    }
    let (files, errors) = collect_encoding_files(&inputs, args.recursive == Some(true));
    let mut failures = 0;
    for error in &errors {
        failures += 1;
        eprintln!("{error}");
    }
    for (input, _) in &files {
        match std::fs::read(input) {
            Ok(bytes) => {
                let d = sd_encoding::detect(&bytes);
                let alternatives = if d.alternatives.is_empty() {
                    "none".to_string()
                } else {
                    d.alternatives
                        .iter()
                        .map(|(name, conf)| format!("{name} ({conf}%)"))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                println!(
                    "{}: {} ({}% confidence) alternatives: {} reason: {}{}",
                    input.display(),
                    d.encoding,
                    d.confidence,
                    alternatives,
                    d.reason,
                    if d.mojibake { " [mojibake]" } else { "" }
                );
            }
            Err(e) => {
                failures += 1;
                eprintln!("{}: {e}", input.display());
            }
        }
    }
    if failures > 0 {
        1
    } else {
        0
    }
}

fn run_encoding_convert(args: &CliArgs, config: &AppConfig) -> i32 {
    let inputs = encoding_inputs(args);
    if inputs.is_empty() {
        eprintln!("--encoding-convert needs at least one file or folder");
        return 2;
    }
    let to_raw = args
        .encoding_to
        .clone()
        .or_else(|| args.to_lang.clone())
        .unwrap_or_else(|| "utf-8".to_string());
    let Some(to_info) = sd_encoding::encoding_by_name(&to_raw) else {
        eprintln!("Unknown target encoding '{to_raw}'");
        return 2;
    };
    let from_raw = args
        .encoding_from
        .clone()
        .or_else(|| args.from_lang.clone());
    let from = match from_raw.as_deref() {
        None | Some("auto") => None,
        Some(name) => match sd_encoding::encoding_by_name(name) {
            Some(info) => Some(info.name),
            None => {
                eprintln!("Unknown source encoding '{name}' (or use --from auto)");
                return 2;
            }
        },
    };
    let opts = EncodingConvertOptions {
        from,
        to: to_info.name,
        bom: args.encoding_bom.unwrap_or(config.encoding_bom),
        line_endings: line_endings_option(args),
        out_dir: args
            .encoding_out_dir
            .clone()
            .or_else(|| args.out_path.clone()),
        suffix: args.encoding_suffix.clone(),
        in_place: args.encoding_in_place,
        backup: args.encoding_backup.unwrap_or(config.encoding_backup),
        recursive: args.recursive == Some(true),
        force: args.encoding_force,
        threshold: args
            .encoding_threshold
            .unwrap_or(config.encoding_low_confidence_threshold),
        output_mode: config.encoding_output_mode.clone(),
    };
    let quiet = args.quiet;
    let summary = convert_encoding_batch(&inputs, &opts, &mut |line| {
        if !quiet {
            println!("{line}");
        }
    });
    println!(
        "Summary: {} converted, {} skipped, {} failed, {} low-confidence",
        summary.converted, summary.skipped, summary.failed, summary.low_confidence
    );
    if summary.failed > 0 {
        1
    } else {
        0
    }
}

fn run_translate(args: &CliArgs, config: &AppConfig) -> i32 {
    let Some(input) = &args.tool_file else {
        eprintln!("--translate needs a subtitle file");
        return 2;
    };
    let mut sub = match sd_subtitle::Subtitle::from_path(input) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Cannot read {}: {e}", input.display());
            return 1;
        }
    };
    let source = args
        .from_lang
        .clone()
        .unwrap_or_else(|| config.translate_source.clone());
    let target = args
        .to_lang
        .clone()
        .unwrap_or_else(|| config.translate_target.clone());
    let provider_id = args
        .providers
        .first()
        .cloned()
        .unwrap_or_else(|| config.translation_provider.clone());
    let provider: Box<dyn sd_translate::TranslationProvider> = match provider_id.as_str() {
        "mymemory" => Box::new(sd_translate::MyMemoryProvider::new(
            args.translate_email
                .clone()
                .or_else(|| config.mymemory_email.clone()),
            config.proxy.clone(),
        )),
        "libretranslate" | "libre" => Box::new(sd_translate::LibreTranslateProvider::new(
            args.translate_endpoint
                .clone()
                .unwrap_or_else(|| config.libretranslate_endpoint.clone()),
            config.libretranslate_api_key.clone(),
            config.proxy.clone(),
        )),
        other => {
            eprintln!("Unknown translation provider '{other}' (mymemory|libretranslate)");
            return 2;
        }
    };
    if source == "auto" && !provider.supports_auto() {
        eprintln!(
            "{} cannot auto-detect the source language; pass --from <lang>",
            provider.name()
        );
        return 2;
    }
    let cache_dir =
        AppConfig::config_path().and_then(|p| p.parent().map(|d| d.join("translation-cache")));
    let opts = sd_translate::TranslateOptions {
        cache_dir,
        glossary: config.glossary.clone(),
        cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let texts: Vec<String> = sub.cues.iter().map(|c| c.text.clone()).collect();
    println!(
        "Translating {} cue(s) {source} -> {target} via {} (subtitle text is sent to that online service)…",
        texts.len(), provider.name()
    );
    let quiet = args.quiet;
    let mut last_pct = 0usize;
    let result = sd_translate::translate_texts(
        provider.as_ref(),
        &texts,
        &source,
        &target,
        &opts,
        &mut |done, total| {
            let pct = if total == 0 { 100 } else { done * 100 / total };
            if !quiet && pct >= last_pct + 10 {
                last_pct = pct;
                println!("  {done}/{total} cues ({pct}%)");
            }
        },
    );
    let (translated, note) = match result {
        Ok(outcome) => {
            let note = format!(
                "{} chars sent, {} cue(s) from cache",
                outcome.chars_used, outcome.from_cache
            );
            (outcome.texts, note)
        }
        Err(failure) => {
            eprintln!("Translation stopped: {}", failure.message);
            let done = failure.partial.iter().filter(|p| p.is_some()).count();
            if done == 0 {
                return 1;
            }
            eprintln!("Keeping {done} translated cue(s); the rest stay in the source language. Re-run later to resume (cache).");
            let texts: Vec<String> = failure
                .partial
                .into_iter()
                .zip(texts.iter())
                .map(|(p, orig)| p.unwrap_or_else(|| orig.clone()))
                .collect();
            (texts, format!("partial: {done} cue(s) translated"))
        }
    };
    for (cue, text) in sub.cues.iter_mut().zip(translated) {
        cue.text = text;
    }
    if args.shift_ms != 0 {
        sub.shift_ms(args.shift_ms, None);
    }
    if args.strip_tags {
        sub.strip_tags();
    }
    let format = match parse_out_format(args, input) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let out = tool_output_path(args, input, Some(&target), format);
    match sub.save_to(&out, format) {
        Ok(()) => {
            println!("Saved {} ({note})", out.display());
            0
        }
        Err(e) => {
            eprintln!("Cannot write {}: {e}", out.display());
            1
        }
    }
}

fn run_find_best(
    args: &CliArgs,
    config: &AppConfig,
    registry: &sd_providers::ProviderRegistry,
    progress: &(dyn Fn(sd_engine::ProgressEvent) + Send + Sync),
) -> i32 {
    let videos = sd_scan::scan_paths(&args.videos, config.recursive);
    if videos.is_empty() {
        eprintln!("No video files found.");
        return 1;
    }
    let mut missing = 0;
    for video in &videos {
        let result = sd_engine::search_video(registry, config, video, &|e| progress(e));
        println!("\n{}", video.file_name());
        for err in &result.errors {
            println!("  ! {err}");
        }
        let best = sd_engine::best_match(&result.candidates, &config.languages);
        for lang in &config.languages {
            match best
                .iter()
                .find(|(c, _)| c.language.eq_ignore_ascii_case(lang))
            {
                Some((c, confidence)) => println!(
                    "  BEST [{lang}] {} — {} (score {:.0}) [{}] {}",
                    confidence.label(),
                    c.release,
                    c.score,
                    c.match_explanation,
                    c.provider_id
                ),
                None => {
                    missing += 1;
                    println!("  BEST [{lang}] none found ({} candidate(s) in other languages — translate is an option)",
                        result.candidates.len());
                }
            }
        }
    }
    if missing > 0 {
        1
    } else {
        0
    }
}

/// Parse "mm:ss.mmm" / "hh:mm:ss,mmm" / plain seconds into milliseconds.
pub fn parse_time_ms(s: &str) -> Option<i64> {
    let s = s.trim().replace(',', ".");
    if let Ok(secs) = s.parse::<f64>() {
        return Some((secs * 1000.0).round() as i64);
    }
    let mut parts = s.split(':').collect::<Vec<_>>();
    if parts.len() > 3 || parts.is_empty() {
        return None;
    }
    while parts.len() < 3 {
        parts.insert(0, "0");
    }
    let h: i64 = parts[0].parse().ok()?;
    let m: i64 = parts[1].parse().ok()?;
    let sec: f64 = parts[2].parse().ok()?;
    Some((((h * 3600 + m * 60) as f64 + sec) * 1000.0).round() as i64)
}

fn parse_sync_point(s: &str) -> Result<(usize, i64), String> {
    let (cue, time) = s
        .split_once('=')
        .ok_or_else(|| format!("sync point '{s}' must look like CUE=mm:ss.mmm"))?;
    let cue: usize = cue
        .trim()
        .parse()
        .map_err(|_| format!("sync cue '{cue}' is not a number"))?;
    if cue == 0 {
        return Err("sync cue numbers start at 1".into());
    }
    let ms = parse_time_ms(time)
        .ok_or_else(|| format!("sync time '{time}' must look like mm:ss.mmm"))?;
    Ok((cue, ms))
}

fn run_join(args: &CliArgs, _config: &AppConfig) -> i32 {
    let mut parts = Vec::new();
    for path in &args.join_files {
        match sd_subtitle::Subtitle::from_path(path) {
            Ok(s) => parts.push((s, None)),
            Err(e) => {
                eprintln!("Cannot read {}: {e}", path.display());
                return 1;
            }
        }
    }
    let joined = sd_subtitle::join_subtitles(&parts);
    let first = &args.join_files[0];
    let format = match parse_out_format(args, first) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let out = args
        .out_path
        .clone()
        .unwrap_or_else(|| first.with_file_name(format!("joined.{}", format.extension())));
    match joined.save_to(&out, format) {
        Ok(()) => {
            println!(
                "Joined {} file(s), {} cue(s) -> {}",
                parts.len(),
                joined.cues.len(),
                out.display()
            );
            0
        }
        Err(e) => {
            eprintln!("Cannot write {}: {e}", out.display());
            1
        }
    }
}

fn run_split(args: &CliArgs, _config: &AppConfig) -> i32 {
    let Some(input) = &args.tool_file else {
        eprintln!("--split needs a subtitle file");
        return 2;
    };
    let Some(at) = &args.split_at else {
        eprintln!("--split needs --split-at <cue number|mm:ss.mmm>");
        return 2;
    };
    let sub = match sd_subtitle::Subtitle::from_path(input) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Cannot read {}: {e}", input.display());
            return 1;
        }
    };
    let at_cue = if let Ok(n) = at.parse::<usize>() {
        n.saturating_sub(1)
    } else if let Some(ms) = parse_time_ms(at) {
        sub.cues
            .iter()
            .position(|c| c.start_ms >= ms)
            .unwrap_or(sub.cues.len())
    } else {
        eprintln!("--split-at '{at}' is neither a cue number nor a time");
        return 2;
    };
    if at_cue == 0 || at_cue >= sub.cues.len() {
        eprintln!(
            "Split point cue {} is outside 2..={}",
            at_cue + 1,
            sub.cues.len()
        );
        return 2;
    }
    let (part1, part2) = sd_subtitle::split_subtitle(&sub, at_cue, args.rezero);
    let format = match parse_out_format(args, input) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let stem = input
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "subtitle".into());
    let out1 = input.with_file_name(format!("{stem}.part1.{}", format.extension()));
    let out2 = input.with_file_name(format!("{stem}.part2.{}", format.extension()));
    for (part, out) in [(&part1, &out1), (&part2, &out2)] {
        if let Err(e) = part.save_to(out, format) {
            eprintln!("Cannot write {}: {e}", out.display());
            return 1;
        }
        println!("{} cue(s) -> {}", part.cues.len(), out.display());
    }
    0
}

fn run_info(args: &CliArgs, _config: &AppConfig) -> i32 {
    let Some(input) = &args.tool_file else {
        eprintln!("--info needs a file");
        return 2;
    };
    let ext = input
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if sd_subtitle::SubFormat::from_extension(&ext).is_some() {
        match sd_subtitle::Subtitle::from_path(input) {
            Ok(sub) => {
                let info = sub.info();
                let fmt = sd_subtitle::SubFormat::from_extension(&ext).unwrap();
                println!("{} ({})", input.display(), fmt.name());
                println!(
                    "  cues: {}  first: {}ms  last: {}ms  span: {}ms",
                    info.cue_count, info.first_ms, info.last_ms, info.span_ms
                );
                println!(
                    "  avg CPS: {:.1}  max CPS: {:.1}  empty: {}  overlaps: {}",
                    info.avg_cps, info.max_cps, info.empty_cues, info.overlaps
                );
                0
            }
            Err(e) => {
                eprintln!("Cannot parse {}: {e}", input.display());
                1
            }
        }
    } else {
        let info = sd_engine::video_info(input);
        println!("{}", info.path.display());
        println!("  size: {} bytes", info.size_bytes);
        println!(
            "  moviehash: {}",
            info.moviehash
                .as_deref()
                .unwrap_or("not available (file too small?)")
        );
        println!(
            "  duration: {}",
            info.duration_secs
                .map(|d| format!("{d:.1}s"))
                .unwrap_or_else(|| "not available".into())
        );
        println!(
            "  fps: {}",
            info.fps
                .map(|f| format!("{f:.3}"))
                .unwrap_or_else(|| "not available".into())
        );
        println!(
            "  resolution: {}",
            match (info.width, info.height) {
                (Some(w), Some(h)) => format!("{w}x{h}"),
                _ => "not available".into(),
            }
        );
        println!("  info source: {}", info.source);
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(v: &[&str]) -> CliArgs {
        parse_args(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn original_flags() {
        let a = parse(&["-c", "-V", "/movies", "/shows", "-l", "en,fa", "--sol"]);
        assert!(a.cli);
        assert_eq!(a.videos.len(), 2);
        assert_eq!(a.languages, vec!["en", "fa"]);
        assert_eq!(a.overwrite, Some(OverwritePolicy::Sol));
        assert_eq!(a.mode, Mode::Download);
        assert!(wants_cli(&a));
    }

    #[test]
    fn modes_and_rename_and_combined_shorts() {
        assert_eq!(parse(&["-L"]).mode, Mode::List);
        assert_eq!(parse(&["--upload"]).mode, Mode::Upload);
        assert_eq!(
            parse(&["--rename-uploader"]).rename,
            Some(RenamePolicy::Uploader)
        );
        let a = parse(&["-cq", "Movie.mkv"]);
        assert!(a.cli && a.quiet);
        assert_eq!(a.videos, vec![PathBuf::from("Movie.mkv")]);
    }

    #[test]
    fn equals_form_and_providers_and_dry_run() {
        let a = parse(&[
            "--cli",
            "--provider=thesubdb",
            "--provider",
            "gestdown",
            "--dry-run",
            "--lang=fa",
            "-V",
            "/x",
        ]);
        assert_eq!(a.providers, vec!["thesubdb", "gestdown"]);
        assert!(a.dry_run);
        assert_eq!(a.languages, vec!["fa"]);
    }

    #[test]
    fn site_flags() {
        let a = parse(&["--list-sites"]);
        assert!(a.list_sites && wants_cli(&a));
        let a = parse(&["-c", "--site", "Podnapisi", "--site=SubDL", "-V", "/x"]);
        assert_eq!(a.sites, vec!["Podnapisi", "SubDL"]);
    }

    #[test]
    fn translate_convert_find_best_flags() {
        let a = parse(&[
            "--translate",
            "Movie.en.srt",
            "--from",
            "en",
            "--to=fa",
            "--provider",
            "libretranslate",
        ]);
        assert_eq!(a.mode, Mode::Translate);
        assert_eq!(a.tool_file, Some(PathBuf::from("Movie.en.srt")));
        assert_eq!(a.to_lang.as_deref(), Some("fa"));
        assert!(wants_cli(&a));
        let a = parse(&[
            "--convert",
            "Movie.srt",
            "--to-format",
            "vtt",
            "--shift-ms",
            "-500",
            "--strip-tags",
        ]);
        assert_eq!(a.mode, Mode::Convert);
        assert_eq!(a.shift_ms, -500);
        assert!(a.strip_tags);
        let a = parse(&["--find-best", "-V", "/movies"]);
        assert_eq!(a.mode, Mode::FindBest);
        assert!(parse_args(&["--shift-ms".into(), "abc".into()]).is_err());
    }

    #[test]
    fn time_adjuster_flags() {
        let a = parse(&[
            "--convert",
            "M.srt",
            "--sync-two",
            "1=00:01:02.500,900=01:32:10.000",
            "--sort",
            "--fix-short-lines",
        ]);
        assert_eq!(a.sync_points, vec![(1, 62_500), (900, 5_530_000)]);
        assert!(a.sort && a.fix_short_lines);
        let a = parse(&["--join", "CD1.srt", "CD2.srt", "--out", "M.srt"]);
        assert_eq!(a.mode, Mode::Join);
        assert_eq!(a.join_files.len(), 2);
        let a = parse(&["--split", "M.srt", "--split-at", "00:45:00", "--rezero"]);
        assert_eq!(a.mode, Mode::Split);
        assert!(a.rezero);
        assert_eq!(parse_time_ms("1:02:03,500"), Some(3_723_500));
        assert_eq!(parse_time_ms("90.5"), Some(90_500));
        assert!(parse_args(&["--join".into(), "only.srt".into()]).is_err());
    }

    #[test]
    fn encoding_flags_parse() {
        let a = parse(&["--detect-encoding", "a.srt", "b.txt"]);
        assert_eq!(a.mode, Mode::DetectEncoding);
        assert_eq!(
            a.encoding_files,
            vec![PathBuf::from("a.srt"), PathBuf::from("b.txt")]
        );
        assert!(wants_cli(&a));

        let a = parse(&[
            "--encoding-convert",
            "subs",
            "--recursive",
            "--from",
            "auto",
            "--to",
            "utf-8",
            "--bom",
            "--line-endings",
            "crlf",
            "--out-dir",
            "out",
            "--no-backup",
            "--force",
            "--threshold",
            "75",
        ]);
        assert_eq!(a.mode, Mode::EncodingConvert);
        assert_eq!(a.encoding_files, vec![PathBuf::from("subs")]);
        assert_eq!(a.recursive, Some(true));
        assert_eq!(a.from_lang.as_deref(), Some("auto"));
        assert_eq!(a.to_lang.as_deref(), Some("utf-8"));
        assert_eq!(a.encoding_bom, Some(true));
        assert_eq!(a.encoding_line_endings.as_deref(), Some("crlf"));
        assert_eq!(a.encoding_out_dir, Some(PathBuf::from("out")));
        assert_eq!(a.encoding_backup, Some(false));
        assert!(a.encoding_force);
        assert_eq!(a.encoding_threshold, Some(75));

        // Equals forms + suffix/in-place/backup variants.
        let a = parse(&[
            "--encoding-convert=movie.fa.srt",
            "--from=windows-1256",
            "--suffix=.utf8",
            "--in-place",
            "--backup",
            "--no-bom",
            "--line-endings=lf",
            "--threshold=0",
        ]);
        assert_eq!(a.encoding_files, vec![PathBuf::from("movie.fa.srt")]);
        assert_eq!(a.from_lang.as_deref(), Some("windows-1256"));
        assert_eq!(a.encoding_suffix.as_deref(), Some(".utf8"));
        assert!(a.encoding_in_place);
        assert_eq!(a.encoding_backup, Some(true));
        assert_eq!(a.encoding_bom, Some(false));
        assert_eq!(a.encoding_line_endings.as_deref(), Some("lf"));
        assert_eq!(a.encoding_threshold, Some(0));

        // --convert gains --to-encoding.
        let a = parse(&[
            "--convert",
            "Movie.srt",
            "--to-encoding",
            "windows-1256",
            "--out",
            "Movie.fa.srt",
        ]);
        assert_eq!(a.mode, Mode::Convert);
        assert_eq!(a.encoding_to.as_deref(), Some("windows-1256"));

        assert!(parse_args(&["--threshold".into(), "101".into()]).is_err());
        assert!(parse_args(&["--threshold".into(), "x".into()]).is_err());
        assert!(parse_args(&["--line-endings".into(), "cr".into()]).is_err());
    }

    fn encoding_test_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("sd-cli-encoding-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn persian_1256_bytes() -> (String, Vec<u8>) {
        let persian = "سلام دنيا ا\u{064a}ن \u{064a}\u{0643} زيرنويس فارسي است و خيلي هم خوب است";
        let encoded = sd_encoding::encode(
            &persian,
            "windows-1256",
            &sd_encoding::ConvertOptions::default(),
        )
        .unwrap();
        assert_eq!(encoded.loss_count, 0, "{:?}", encoded.loss_examples);
        (persian.to_string(), encoded.bytes)
    }

    fn batch_opts() -> EncodingConvertOptions {
        EncodingConvertOptions {
            from: None,
            to: "utf-8".into(),
            bom: false,
            line_endings: sd_encoding::LineEndings::Keep,
            out_dir: None,
            suffix: None,
            in_place: false,
            backup: true,
            recursive: false,
            force: false,
            threshold: 60,
            output_mode: "in_place_backup".into(),
        }
    }

    #[test]
    fn encoding_batch_in_place_backup_suffix_and_skip() {
        let dir = encoding_test_dir("inplace");
        let (persian, legacy) = persian_1256_bytes();
        let file = dir.join("Movie.fa.srt");
        std::fs::write(&file, &legacy).unwrap();
        let utf8_file = dir.join("Movie.en.srt");
        std::fs::write(&utf8_file, "already utf-8 سلام\n").unwrap();

        // Default output mode: in place, with .bak of the original.
        let mut lines = Vec::new();
        let summary = convert_encoding_batch(
            &[file.clone(), utf8_file.clone()],
            &batch_opts(),
            &mut |l| lines.push(l),
        );
        assert_eq!(
            summary,
            EncodingSummary {
                converted: 1,
                skipped: 1,
                failed: 0,
                low_confidence: 0
            },
            "{lines:?}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), persian);
        assert_eq!(std::fs::read(dir.join("Movie.fa.srt.bak")).unwrap(), legacy);
        assert!(
            lines.iter().any(|l| l.contains("windows-1256")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("already utf-8")),
            "{lines:?}"
        );

        // Suffix mode leaves the original alone, no backup needed.
        std::fs::write(&file, &legacy).unwrap();
        let mut opts = batch_opts();
        opts.suffix = Some(".utf8".into());
        let summary = convert_encoding_batch(&[file.clone()], &opts, &mut |_| {});
        assert_eq!(summary.converted, 1);
        assert_eq!(std::fs::read(&file).unwrap(), legacy);
        assert_eq!(
            std::fs::read_to_string(dir.join("Movie.fa.utf8.srt")).unwrap(),
            persian
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encoding_batch_recursive_out_dir_and_low_confidence() {
        let dir = encoding_test_dir("recursive");
        let nested = dir.join("season1");
        std::fs::create_dir_all(&nested).unwrap();
        let (persian, legacy) = persian_1256_bytes();
        std::fs::write(dir.join("a.srt"), &legacy).unwrap();
        std::fs::write(nested.join("b.srt"), &legacy).unwrap();
        std::fs::write(nested.join("notes.bin"), &legacy).unwrap();
        std::fs::write(dir.join("page.html"), &legacy).unwrap();

        // Non-recursive: only top-level walkable files.
        let (files, errors) = collect_encoding_files(&[dir.clone()], false);
        assert!(errors.is_empty());
        assert_eq!(files.len(), 2, "{files:?}");
        // Recursive: nested .srt in, .bin out.
        let (files, _) = collect_encoding_files(&[dir.clone()], true);
        assert_eq!(files.len(), 3, "{files:?}");
        // Explicit files are taken whatever the extension.
        let (files, _) = collect_encoding_files(&[nested.join("notes.bin")], false);
        assert_eq!(files.len(), 1);
        // Missing input is an error, not a panic.
        let (files, errors) = collect_encoding_files(&[dir.join("nope.srt")], false);
        assert!(files.is_empty() && errors.len() == 1);

        // Recursive convert into an out-dir preserves structure and
        // leaves originals untouched.
        let out_dir = dir.join("converted");
        let mut opts = batch_opts();
        opts.recursive = true;
        opts.out_dir = Some(out_dir.clone());
        let summary = convert_encoding_batch(&[dir.clone()], &opts, &mut |_| {});
        // a.srt, page.html, season1/b.srt (converted/ itself is
        // created during the run, after collection).
        assert_eq!(summary.converted, 3, "{summary:?}");
        assert_eq!(summary.failed, 0);
        assert_eq!(
            std::fs::read_to_string(out_dir.join("season1").join("b.srt")).unwrap(),
            persian
        );
        assert_eq!(std::fs::read(dir.join("a.srt")).unwrap(), legacy);

        // Threshold above any real detection: low-confidence skip,
        // then --force converts anyway.
        let file = dir.join("a.srt");
        let mut opts = batch_opts();
        opts.threshold = 100;
        let summary = convert_encoding_batch(&[file.clone()], &opts, &mut |_| {});
        assert_eq!(summary.low_confidence, 1);
        assert_eq!(summary.converted, 0);
        assert_eq!(std::fs::read(&file).unwrap(), legacy);
        opts.force = true;
        opts.backup = false;
        let summary = convert_encoding_batch(&[file.clone()], &opts, &mut |_| {});
        assert_eq!(summary.converted, 1);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), persian);
        assert!(!dir.join("a.srt.bak").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn proxy_and_subdl_flags_parse_and_apply() {
        use sd_core::ProxyKind;
        // Space and = forms, auth, every scheme family.
        let a = parse(&[
            "--proxy",
            "socks5h://user:pass@127.0.0.1:1080",
            "--proxy-test",
        ]);
        let proxy = a.proxy.clone().unwrap();
        assert_eq!(proxy.mode, ProxyMode::Manual);
        assert_eq!(proxy.kind, ProxyKind::Socks5h);
        assert_eq!((proxy.host.as_str(), proxy.port), ("127.0.0.1", 1080));
        assert_eq!(proxy.username, "user");
        assert!(a.proxy_test && wants_cli(&a));
        let a = parse(&["--proxy=http://proxy.example.com:3128"]);
        assert_eq!(a.proxy.unwrap().kind, ProxyKind::Http);
        for (url, kind) in [
            ("https://proxy.example.com", ProxyKind::Https),
            ("socks4://alice@10.0.0.1:1080", ProxyKind::Socks4),
            ("socks4a://10.0.0.1:9050", ProxyKind::Socks4a),
            ("socks5://127.0.0.1:1080", ProxyKind::Socks5),
        ] {
            assert_eq!(parse(&["--proxy", url]).proxy.unwrap().kind, kind, "{url}");
        }
        assert_eq!(
            parse(&["--proxy", "none"]).proxy.unwrap().mode,
            ProxyMode::None
        );
        assert_eq!(
            parse(&["--proxy", "system"]).proxy.unwrap().mode,
            ProxyMode::System
        );
        // Bad URLs are rejected at parse time with a clear message.
        for bad in [
            "proxy.example.com:8080",
            "ftp://proxy:21",
            "socks5://",
            "manual",
        ] {
            let err = parse_args(&["--proxy".into(), bad.into()]).unwrap_err();
            assert!(err.contains("invalid --proxy"), "{bad}: {err}");
        }
        assert!(parse_args(&["--proxy".to_string()]).is_err());
        // SubDL key, both forms; apply overrides config proxy + key.
        let a = parse(&[
            "--subdl-api-key=key123",
            "--proxy",
            "socks5://127.0.0.1:1080",
        ]);
        assert_eq!(a.subdl_api_key.as_deref(), Some("key123"));
        assert!(wants_cli(&a));
        let mut config = AppConfig::default();
        apply_to_config(&a, &mut config);
        assert_eq!(config.subdl_api_key, "key123");
        assert_eq!(config.proxy.kind, ProxyKind::Socks5);
        assert_eq!(config.proxy.host, "127.0.0.1");
        assert!(HELP.contains("--proxy") && HELP.contains("--subdl-api-key"));
        let a = parse(&["--proxy-detect", "localhost:9080"]);
        assert_eq!(a.proxy_detect, Some(("localhost".to_string(), 9080)));
        assert!(wants_cli(&a));
        let a = parse(&["--proxy-detect=[::1]:9080"]);
        assert_eq!(a.proxy_detect, Some(("::1".to_string(), 9080)));
        assert!(parse_args(&["--proxy-detect".into(), "noport".into()]).is_err());
        assert!(HELP.contains("--proxy-detect") && HELP.contains("curl.exe"));
    }

    #[test]
    fn gui_default_and_errors() {
        assert!(!wants_cli(&parse(&[])));
        assert!(parse(&["-g"]).gui);
        assert!(parse_args(&["--nope".to_string()]).is_err());
        assert!(parse_args(&["-V".to_string()]).is_err());
        assert!(parse_args(&["-l".to_string()]).is_err());
    }
}
