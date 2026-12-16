//! Live smoke test: `cargo run -p sd-provider-subf2m --example smoke`
//! Searches Hannibal S01E01 (en+fa) and Dune (2021) (en+fa) on the
//! real site and downloads the first Farsi/Persian Hannibal result,
//! listing the zip contents. Network required; not run by tests.

use sd_core::{ProxyConfig, ProxyMode};
use sd_providers::{SearchQuery, SubtitleProvider};

fn main() {
    // System proxy mode so the smoke also works behind a corporate /
    // VM egress proxy (HTTP_PROXY env); the app default is direct.
    let proxy = ProxyConfig {
        mode: ProxyMode::System,
        ..ProxyConfig::default()
    };
    let provider = sd_provider_subf2m::Subf2mProvider::new(&proxy).expect("build provider");

    let tv = SearchQuery {
        title: "Hannibal".into(),
        season: Some(1),
        episode: Some(1),
        languages: vec!["en".into(), "fa".into()],
        ..Default::default()
    };
    let cands = provider.search(&tv).expect("Hannibal search");
    let en = cands.iter().filter(|c| c.language == "en").count();
    let fa = cands.iter().filter(|c| c.language == "fa").count();
    let packs = cands.iter().filter(|c| c.season_pack).count();
    println!(
        "Hannibal S01E01: {} candidates (en={en}, fa={fa}, season packs={packs})",
        cands.len()
    );
    for c in cands.iter().take(5) {
        println!(
            "  [{}] {}{}",
            c.language,
            c.release,
            if c.season_pack { " (season pack)" } else { "" }
        );
    }

    if let Some(first_fa) = cands.iter().find(|c| c.language == "fa" && !c.season_pack) {
        let dl = provider.download(first_fa).expect("download");
        println!(
            "downloaded {}: {} bytes",
            dl.file_name.as_deref().unwrap_or("?"),
            dl.bytes.len()
        );
        let cursor = std::io::Cursor::new(dl.bytes);
        if let Ok(mut zip) = zip::ZipArchive::new(cursor) {
            for i in 0..zip.len() {
                if let Ok(f) = zip.by_index(i) {
                    println!("  zip entry: {} ({} bytes)", f.name(), f.size());
                }
            }
        }
    }

    let movie = SearchQuery {
        title: "Dune".into(),
        year: Some(2021),
        languages: vec!["en".into(), "fa".into()],
        ..Default::default()
    };
    let cands = provider.search(&movie).expect("Dune search");
    let en = cands.iter().filter(|c| c.language == "en").count();
    let fa = cands.iter().filter(|c| c.language == "fa").count();
    println!("Dune (2021): {} candidates (en={en}, fa={fa})", cands.len());
    for c in cands.iter().take(3) {
        println!("  [{}] {}", c.language, c.release);
    }
}
