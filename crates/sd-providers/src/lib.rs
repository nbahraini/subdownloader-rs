//! The provider plugin interface.
//!
//! Adding a subtitle service = one new crate implementing
//! [`SubtitleProvider`] + one line registering it (see
//! `sd-engine::default_registry`). Nothing else in the app changes.

use sd_core::{SdResult, SubtitleCandidate, VideoFile};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Everything a provider might search by. Providers use what they support:
/// hash-based ones use the hashes, TV ones use title/season/episode, etc.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchQuery {
    pub video_path: PathBuf,
    pub file_size: u64,
    /// OpenSubtitles moviehash.
    pub moviehash: Option<String>,
    /// TheSubDB MD5 hash.
    pub thesubdb_hash: Option<String>,
    pub title: String,
    pub year: Option<u32>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub imdb_id: Option<String>,
    /// Preferred ISO language codes, best first.
    pub languages: Vec<String>,
    pub hearing_impaired: bool,
}

impl SearchQuery {
    pub fn from_video(video: &VideoFile, languages: Vec<String>) -> Self {
        Self {
            video_path: video.path.clone(),
            file_size: video.size,
            moviehash: None,
            thesubdb_hash: None,
            title: video.title.clone(),
            year: video.year,
            season: video.season,
            episode: video.episode,
            imdb_id: video.imdb_id.clone(),
            languages,
            hearing_impaired: false,
        }
    }
    pub fn is_tv(&self) -> bool {
        self.season.is_some() && self.episode.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub search: bool,
    pub download: bool,
    pub upload: bool,
    pub needs_api_key: bool,
    /// Only useful for TV episodes (e.g. Gestdown/Addic7ed).
    pub tv_only: bool,
    /// Matches by file hash, so results are frame-synced.
    pub hash_based: bool,
}

/// Bytes of a downloaded subtitle (or archive containing one) + its name.
#[derive(Debug, Clone)]
pub struct DownloadedSubtitle {
    pub bytes: Vec<u8>,
    pub file_name: Option<String>,
}

/// What an upload needs: the video (for hashing) and the subtitle file.
#[derive(Debug, Clone)]
pub struct UploadRequest {
    pub video_path: PathBuf,
    pub subtitle_path: PathBuf,
    pub language: String,
    pub moviehash: Option<String>,
    pub thesubdb_hash: Option<String>,
}

pub trait SubtitleProvider: Send + Sync {
    /// Stable id used in config/CLI: `opensubtitles`, `thesubdb`, ...
    fn id(&self) -> &str;
    fn name(&self) -> &'static str;
    fn capabilities(&self) -> Capabilities;
    fn search(&self, query: &SearchQuery) -> SdResult<Vec<SubtitleCandidate>>;
    fn download(&self, candidate: &SubtitleCandidate) -> SdResult<DownloadedSubtitle>;
    /// Default: unsupported. Providers with a real upload API override.
    fn upload(&self, _request: &UploadRequest) -> SdResult<String> {
        Err(sd_core::SdError::Unsupported {
            provider: self.name().to_string(),
            operation: "upload",
        })
    }
}

/// Ordered set of providers. The engine searches all enabled ones and
/// merges; order only matters for display.
#[derive(Default)]
pub struct ProviderRegistry {
    providers: Vec<Box<dyn SubtitleProvider>>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn register(&mut self, provider: Box<dyn SubtitleProvider>) {
        self.providers.push(provider);
    }
    pub fn all(&self) -> &[Box<dyn SubtitleProvider>] {
        &self.providers
    }
    pub fn get(&self, id: &str) -> Option<&dyn SubtitleProvider> {
        self.providers
            .iter()
            .find(|p| p.id() == id)
            .map(|p| p.as_ref())
    }
    pub fn ids(&self) -> Vec<&str> {
        self.providers.iter().map(|p| p.id()).collect()
    }
    /// Providers that are enabled and applicable to this query
    /// (TV-only providers are skipped for movies).
    pub fn applicable<'a>(
        &'a self,
        enabled: &[String],
        query: &SearchQuery,
    ) -> Vec<&'a dyn SubtitleProvider> {
        self.providers
            .iter()
            .filter(|p| p.id().starts_with("site:") || enabled.iter().any(|e| e == p.id()))
            .filter(|p| !p.capabilities().tv_only || query.is_tv())
            .map(|p| p.as_ref())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dummy;
    impl SubtitleProvider for Dummy {
        fn id(&self) -> &str {
            "dummy"
        }
        fn name(&self) -> &'static str {
            "Dummy"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                search: true,
                download: true,
                upload: false,
                needs_api_key: false,
                tv_only: true,
                hash_based: false,
            }
        }
        fn search(&self, _q: &SearchQuery) -> SdResult<Vec<SubtitleCandidate>> {
            Ok(vec![])
        }
        fn download(&self, _c: &SubtitleCandidate) -> SdResult<DownloadedSubtitle> {
            unreachable!()
        }
    }

    #[test]
    fn registry_and_tv_filtering_and_default_upload() {
        let mut reg = ProviderRegistry::new();
        reg.register(Box::new(Dummy));
        assert_eq!(reg.ids(), vec!["dummy"]);
        let movie = SearchQuery::default();
        assert!(reg.applicable(&["dummy".into()], &movie).is_empty());
        let tv = SearchQuery {
            season: Some(1),
            episode: Some(2),
            ..Default::default()
        };
        assert_eq!(reg.applicable(&["dummy".into()], &tv).len(), 1);
        let req = UploadRequest {
            video_path: "v.mkv".into(),
            subtitle_path: "v.srt".into(),
            language: "en".into(),
            moviehash: None,
            thesubdb_hash: None,
        };
        assert!(reg.get("dummy").unwrap().upload(&req).is_err());
    }
}
