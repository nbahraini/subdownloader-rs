//! Command-line interface, flag-compatible with the original SubDownloader
//! (`-g/-c/-D/-U/-L/-V/-l/-i/--rename-*/--sol/--los/-u/-p/-q/-d`) plus a few
//! modern additions (`--provider`, `--api-key`, `--best`, `--dry-run`,
//! `--hash`). Parsing is hand-rolled so the original short-flag semantics
//! (e.g. `-V` taking following paths) keep working, and so it is unit
//! testable without a process.

use sd_core::{
    parse_language_list, AppConfig, OverwritePolicy, RenamePolicy, APP_NAME, APP_VERSION,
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
    pub recursive: Option<bool>,
    pub best: bool,
    pub dry_run: bool,
    pub subtitle: Option<PathBuf>,
    pub sites: Vec<String>,
    pub list_sites: bool,
    pub convert_to_utf8: Option<bool>,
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
                              opensubtitles | thesubdb | gestdown | none
        --api-key <KEY>       OpenSubtitles API key (or OPENSUBTITLES_API_KEY)
        --recursive           Search folders recursively (default)
        --no-recursive        Only the given folder level
        --best                Download best per language (default in download mode)
        --dry-run             Search and report, write nothing
        --hash                Print moviehash + TheSubDB hash for each video
        --subtitle <PATH>     Subtitle file for --upload (default: paired file)
        --list-sites          List configured scraper sites and exit
        --site <NAME>         Restrict scraping to this site (repeatable)
        --convert-utf8        Convert downloaded subtitles to UTF-8 (default)
        --no-convert-utf8     Keep original encoding
    -h, --help                This help
        --version             Version

EXAMPLES:
    subdownloader -c -V ~/Movies -l en,fa
    subdownloader --cli --list -V \"Show.S01E02.mkv\" -l fa
    subdownloader -c --dry-run --provider thesubdb -V ~/Movies
    subdownloader -c -U -V Movie.mkv --subtitle Movie.en.srt -l en

Scraper sites (public pages) are primary; built-in definitions ship
disabled/unverified until you enable + test them (GUI Sites tab).
OpenSubtitles REST API is optional and needs your own free API key:
opensubtitles.com -> Consumers. TheSubDB and Gestdown need no key.
Upload works via TheSubDB only (OpenSubtitles has no REST upload).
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
                "--user" => out.username = Some(value.to_string()),
                "--pass" => out.password = Some(value.to_string()),
                "--video" => out.videos.push(PathBuf::from(value)),
                "--subtitle" => out.subtitle = Some(PathBuf::from(value)),
                "--site" => out.sites.push(value.to_string()),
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
                "-u" | "--user" => out.username = Some(next(&mut i, "-u/--user")?),
                "-p" | "--pass" => out.password = Some(next(&mut i, "-p/--pass")?),
                "--subtitle" => out.subtitle = Some(PathBuf::from(next(&mut i, "--subtitle")?)),
                "--list-sites" => out.list_sites = true,
                "--site" => out.sites.push(next(&mut i, "--site")?),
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

/// True when these args should run the CLI instead of the GUI.
pub fn wants_cli(args: &CliArgs) -> bool {
    args.list_sites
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
        println!("Enable/edit sites in the GUI Sites tab or the config file.");
        return 0;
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
    let (registry, login_error) = sd_engine::default_registry_with_login(&config, login);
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
                "  {:>3}  {:<4} {:<22} {:>6.0} {:>8}  {}{}  [{}]",
                idx + 1,
                c.language,
                c.provider_id,
                c.score,
                c.download_count,
                c.release,
                if c.hearing_impaired { " [HI]" } else { "" },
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
                "  {:>3}. [{}] {} {} (score {:.0}, {} downloads) [{}]",
                idx + 1,
                c.language,
                c.provider_id,
                c.release,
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
    fn gui_default_and_errors() {
        assert!(!wants_cli(&parse(&[])));
        assert!(parse(&["-g"]).gui);
        assert!(parse_args(&["--nope".to_string()]).is_err());
        assert!(parse_args(&["-V".to_string()]).is_err());
        assert!(parse_args(&["-l".to_string()]).is_err());
    }
}
