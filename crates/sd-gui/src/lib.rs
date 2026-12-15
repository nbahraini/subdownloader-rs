//! egui desktop GUI. All scanning/searching/downloading runs on background
//! threads and reports back over a channel, so the window never freezes.
//! An always-visible status bar shows idle/scanning/searching/downloading,
//! counts, the current file and the last action; a log panel keeps history.

use sd_core::{
    AppConfig, OverwritePolicy, RenamePolicy, SiteDefinition, SubtitleCandidate, VideoFile,
    LANGUAGES,
};
use sd_engine::{ProgressEvent, VideoSearchResult};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

#[derive(Debug, Clone, PartialEq)]
enum Activity {
    Idle,
    Scanning,
    Searching,
    Downloading,
    Uploading,
}

impl Activity {
    fn label(&self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Scanning => "Scanning",
            Self::Searching => "Searching",
            Self::Downloading => "Downloading",
            Self::Uploading => "Uploading",
        }
    }
}

enum WorkerMessage {
    Progress(ProgressEvent),
    Scanned(Vec<VideoFile>),
    SearchDone(Vec<VideoSearchResult>),
    DownloadDone { downloaded: usize, failed: usize },
    UploadDone(Result<String, String>),
    SiteTestDone(String),
    Log(String),
}

struct VideoRow {
    video: VideoFile,
    candidates: Vec<SubtitleCandidate>,
    errors: Vec<String>,
    searched: bool,
}

pub struct SubDownloaderApp {
    config: AppConfig,
    rows: Vec<VideoRow>,
    selected: HashSet<(usize, usize)>, // (row, candidate)
    language_filter: String,
    api_key_input: String,
    username_input: String,
    password_input: String, // session only, never persisted
    show_settings: bool,
    activity: Activity,
    current_file: String,
    last_action: String,
    log: Vec<String>,
    tx: Sender<WorkerMessage>,
    rx: Receiver<WorkerMessage>,
    busy: bool,
    view_sites: bool,
    sort_mode: SortMode,
    site_form: SiteDefinition,
    editing_site: Option<usize>,
    site_delay_input: String,
    test_query: String,
    test_output: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortMode {
    BestMatch,
    Language,
    Provider,
    Downloads,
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
        let username_input = config.opensubtitles_username.clone().unwrap_or_default();
        let mut app = Self {
            config,
            rows: Vec::new(),
            selected: HashSet::new(),
            language_filter: String::new(),
            api_key_input,
            username_input,
            password_input: String::new(),
            show_settings: false,
            activity: Activity::Idle,
            current_file: String::new(),
            last_action: "Ready — add files or a folder, or drag & drop".into(),
            log: vec!["SubDownloader-RS ready".into()],
            tx,
            rx,
            busy: false,
            view_sites: std::env::var("SUBDOWNLOADER_VIEW").as_deref() == Ok("sites"),
            sort_mode: SortMode::BestMatch,
            site_form: SiteDefinition::default(),
            editing_site: None,
            site_delay_input: "1000".into(),
            test_query: "Inception 2010".into(),
            test_output: String::new(),
        };
        // Optional pre-opened folder (used by smoke tests / file managers).
        if let Ok(dir) = std::env::var("SUBDOWNLOADER_OPEN_DIR") {
            if !dir.is_empty() {
                app.add_paths(vec![PathBuf::from(dir)]);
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
        self.config.opensubtitles_api_key = if self.api_key_input.trim().is_empty() {
            None
        } else {
            Some(self.api_key_input.trim().to_string())
        };
        self.config.opensubtitles_username = if self.username_input.trim().is_empty() {
            None
        } else {
            Some(self.username_input.trim().to_string())
        };
        // Password deliberately not copied into config.
    }

    fn save_config(&mut self) {
        self.sync_config_from_inputs();
        match self.config.save() {
            Ok(()) => self.log("Settings saved".into()),
            Err(e) => self.log(format!("Could not save settings: {e}")),
        }
    }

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

    fn search_all(&mut self) {
        if self.rows.is_empty() || self.busy {
            return;
        }
        self.sync_config_from_inputs();
        self.busy = true;
        self.activity = Activity::Searching;
        let config = self.config.clone();
        let videos: Vec<VideoFile> = self.rows.iter().map(|r| r.video.clone()).collect();
        let login = if !self.username_input.trim().is_empty() && !self.password_input.is_empty() {
            Some((self.username_input.clone(), self.password_input.clone()))
        } else {
            None
        };
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let (registry, login_error) = sd_engine::default_registry_with_login(
                &config,
                login.as_ref().map(|(u, p)| (u.as_str(), p.as_str())),
            );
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
            let _ = tx.send(WorkerMessage::SearchDone(results));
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
        let login = if !self.username_input.trim().is_empty() && !self.password_input.is_empty() {
            Some((self.username_input.clone(), self.password_input.clone()))
        } else {
            None
        };
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let (registry, _login_error) = sd_engine::default_registry_with_login(
                &config,
                login.as_ref().map(|(u, p)| (u.as_str(), p.as_str())),
            );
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
            let registry = sd_engine::default_registry(&config);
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
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let provider = sd_scraper::SiteProvider::new(def.clone());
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
                WorkerMessage::SearchDone(results) => {
                    for result in results {
                        if let Some(row) = self
                            .rows
                            .iter_mut()
                            .find(|r| r.video.path == result.video.path)
                        {
                            row.candidates = result.candidates;
                            row.errors = result.errors;
                            row.searched = true;
                        }
                    }
                    self.selected.clear();
                    self.busy = false;
                    self.activity = Activity::Idle;
                    let total: usize = self.rows.iter().map(|r| r.candidates.len()).sum();
                    self.log(format!("Search finished: {total} candidate(s)"));
                }
                WorkerMessage::DownloadDone { downloaded, failed } => {
                    self.busy = false;
                    self.activity = Activity::Idle;
                    self.log(format!(
                        "Download finished: {downloaded} saved, {failed} failed"
                    ));
                    // Refresh existing-subtitle pairing.
                    for row in &mut self.rows {
                        row.video = sd_scan::describe_video(&row.video.path);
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
                WorkerMessage::Log(line) => self.log(line),
            }
        }
        if self.busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    fn sites_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Subtitle sites (scrapers)");
        ui.label(
            "Public pages only — no login, CAPTCHA solving or paywall bypass. \
             Built-in sites ship disabled/unverified: enable one and Test search. \
             With no selectors, download links (.srt/.zip/.gz/.ass) are auto-extracted.",
        );
        ui.horizontal(|ui| {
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
        ui.separator();

        let mut action: Option<SiteAction> = None;
        egui::ScrollArea::vertical()
            .id_salt("sites_list")
            .max_height(260.0)
            .show(ui, |ui| {
                for (idx, site) in self.config.sites.iter().enumerate() {
                    ui.group(|ui| {
                        ui.horizontal(|ui| {
                            let mut enabled = site.enabled;
                            if ui.checkbox(&mut enabled, "").changed() {
                                action = Some(SiteAction::Toggle(idx, enabled));
                            }
                            ui.strong(sd_scraper::site_display_name(site));
                            if site.builtin {
                                ui.label("[built-in]");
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
             {imdb} {hash} {lang} {lang3} {lang_name}. Leave selectors empty for zero-config mode.",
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
            }
        });
    }
}

enum SiteAction {
    Toggle(usize, bool),
    Test(usize),
    Edit(usize),
    Delete(usize),
}

impl eframe::App for SubDownloaderApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_worker(ctx);

        // Drag & drop files/folders.
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            self.add_paths(dropped);
        }

        // ---- always-visible status bar ----
        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                let (dot, color) = if self.busy {
                    ("●", egui::Color32::from_rgb(230, 160, 40))
                } else {
                    ("●", egui::Color32::from_rgb(60, 180, 90))
                };
                ui.colored_label(color, dot);
                ui.strong(self.activity.label());
                ui.separator();
                ui.label(format!("{} video(s)", self.rows.len()));
                ui.separator();
                let total: usize = self.rows.iter().map(|r| r.candidates.len()).sum();
                ui.label(format!("{total} candidate(s)"));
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

        // ---- log panel ----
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

        // ---- toolbar ----
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.horizontal(|ui| {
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
                if ui
                    .add_enabled(
                        !self.busy && !self.rows.is_empty(),
                        egui::Button::new("Search"),
                    )
                    .clicked()
                {
                    self.search_all();
                }
                if ui
                    .add_enabled(!self.busy, egui::Button::new("Download Best"))
                    .clicked()
                {
                    self.download(true);
                }
                if ui
                    .add_enabled(!self.busy, egui::Button::new("Download Selected"))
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
                ui.checkbox(&mut self.show_settings, "Settings");
                ui.checkbox(&mut self.view_sites, "Sites");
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
        });

        // ---- settings + languages/providers side panel ----
        egui::SidePanel::left("side_panel")
            .resizable(true)
            .default_width(260.0)
            .show(ctx, |ui| {
                ui.heading("Languages");
                ui.text_edit_singleline(&mut self.language_filter);
                let filter = self.language_filter.to_ascii_lowercase();
                egui::ScrollArea::vertical()
                    .id_salt("languages")
                    .max_height(220.0)
                    .show(ui, |ui| {
                        for lang in LANGUAGES {
                            if !filter.is_empty()
                                && !lang.name.to_ascii_lowercase().contains(&filter)
                                && !lang.code.contains(&filter)
                                && !lang.native.contains(&filter)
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

                ui.separator();
                ui.heading("Providers");
                for (id, label) in [
                    ("opensubtitles", "OpenSubtitles API (optional, your key)"),
                    ("thesubdb", "TheSubDB (no key, upload)"),
                    ("gestdown", "Gestdown / Addic7ed (TV only)"),
                ] {
                    let mut enabled = self.config.provider_enabled(id);
                    if ui.checkbox(&mut enabled, label).changed() {
                        if enabled {
                            self.config.enabled_providers.push(id.to_string());
                        } else {
                            self.config.enabled_providers.retain(|p| p != id);
                        }
                    }
                }

                if self.show_settings {
                    ui.separator();
                    ui.heading("Settings");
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
                    ui.checkbox(&mut self.config.hearing_impaired, "Prefer hearing-impaired");
                    if ui.button("Save settings").clicked() {
                        self.save_config();
                    }
                }
            });

        // ---- results / sites ----
        egui::CentralPanel::default().show(ctx, |ui| {
            if self.view_sites {
                self.sites_ui(ui);
                return;
            }
            if self.rows.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.add_space(60.0);
                    ui.heading("No videos yet");
                    ui.label("Add files or a folder, or drag & drop them here.");
                    ui.label("Then press Search, and Download Best.");
                });
                return;
            }
            egui::ScrollArea::vertical().show(ui, |ui| {
                for row_idx in 0..self.rows.len() {
                    let row = &self.rows[row_idx];
                    ui.group(|ui| {
                        ui.horizontal(|ui| {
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
                            }
                        });
                        for err in &row.errors {
                            ui.colored_label(egui::Color32::from_rgb(200, 120, 40), err);
                        }
                        if row.searched && row.candidates.is_empty() {
                            ui.label("No subtitles found.");
                        }
                        if !row.candidates.is_empty() {
                            egui::Grid::new(format!("cands-{row_idx}"))
                                .striped(true)
                                .show(ui, |ui| {
                                    ui.label("");
                                    ui.strong("Lang");
                                    ui.strong("Provider");
                                    ui.strong("Release");
                                    ui.strong("Hash");
                                    ui.strong("Score");
                                    ui.strong("Downloads");
                                    ui.strong("Match reasons");
                                    ui.end_row();
                                    for cand_idx in 0..self.rows[row_idx].candidates.len() {
                                        let cand = self.rows[row_idx].candidates[cand_idx].clone();
                                        let mut checked =
                                            self.selected.contains(&(row_idx, cand_idx));
                                        if ui.checkbox(&mut checked, "").changed() {
                                            if checked {
                                                self.selected.insert((row_idx, cand_idx));
                                            } else {
                                                self.selected.remove(&(row_idx, cand_idx));
                                            }
                                        }
                                        ui.label(&cand.language);
                                        ui.label(&cand.provider_id);
                                        ui.label(if cand.release.is_empty() {
                                            cand.file_name.clone().unwrap_or_default()
                                        } else {
                                            cand.release.clone()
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
        });
    }
}

/// Launch the GUI. `initial_paths` are scanned on startup.
pub fn run_gui(initial_paths: Vec<PathBuf>) -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 760.0])
            .with_title("SubDownloader-RS"),
        ..Default::default()
    };
    eframe::run_native(
        "SubDownloader-RS",
        options,
        Box::new(move |_cc| {
            let mut app = SubDownloaderApp::default();
            if !initial_paths.is_empty() {
                app.add_paths(initial_paths);
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| e.to_string())
}
