//! Where release information comes from.
//!
//! [`GitHubSource`] asks the GitHub REST API (revalidated with ETags) and, when the API is out of
//! quota, falls back to github.com's release pages (`releases/latest` or `releases.atom` plus
//! `SHA256SUMS.txt`, which cost no API quota at all).
//!
//! For a shared monorepo (where apps use `tag_prefix` such as `"photocraft-v"`), all apps share a
//! single coalesced `/repos/<repo>/releases?per_page=100` request per check round, reducing API
//! usage from 14 requests to 1 (and 0 quota on `304 Not Modified`).

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use artcraft_launcher_core::protocol::{LatestRelease, Source};
use artcraft_launcher_core::release::{self, Release};
use artcraft_launcher_core::version;
use serde::{Deserialize, Serialize};

use crate::http::{Fetched, Http};

/// Coalesce shared monorepo fetches across worker threads during one check round.
const SHARED_COALESCE_SECS: i64 = 5;
const PAGE_SIZE: usize = 100;
const MAX_LIST_PAGES: usize = 3;

/// One answer from a source.
#[derive(Clone, Debug)]
pub struct Answer {
    pub latest: LatestRelease,
    pub source: Source,
}

/// Looks up latest releases. Called from worker threads.
pub trait ReleaseSource: Send + Sync {
    fn latest(&self, repo: &str, tag_prefix: &str, prereleases: bool) -> Answer;
    /// The last answer saved for `repo` + `tag_prefix`, for an instant first paint.
    fn cached(&self, repo: &str, tag_prefix: &str, prereleases: bool) -> Option<LatestRelease>;
    /// API refused until this time (Unix seconds).
    fn rate_limited_until(&self) -> Option<i64>;
    /// Persist anything worth keeping.
    fn save(&self);
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Entry {
    etag: Option<String>,
    /// `None`: the repo/prefix has no releases.
    release: Option<Release>,
    prereleases: bool,
    fetched_at: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct RepoListEntry {
    etag: Option<String>,
    releases: Vec<Release>,
    fetched_at: i64,
}

#[derive(Clone, Debug, Default)]
struct AtomCacheEntry {
    tags: Vec<String>,
    fetched_at: i64,
}

#[derive(Default, Serialize, Deserialize)]
struct CacheFile {
    entries: BTreeMap<String, Entry>,
    #[serde(default)]
    repo_lists: BTreeMap<String, RepoListEntry>,
}

fn cache_key(repo: &str, tag_prefix: &str) -> String {
    if tag_prefix.is_empty() {
        repo.to_string()
    } else {
        format!("{repo}#{tag_prefix}")
    }
}

pub struct GitHubSource {
    http: Http,
    cache: Mutex<CacheFile>,
    cache_path: std::path::PathBuf,
    limited_until: Mutex<Option<i64>>,
    fetch_lock: Mutex<()>,
    atom_cache: Mutex<BTreeMap<String, AtomCacheEntry>>,
}

impl GitHubSource {
    pub fn new(http: Http, cache_path: std::path::PathBuf) -> Self {
        let cache = std::fs::read(&cache_path).ok().and_then(|b| serde_json::from_slice::<CacheFile>(&b).ok()).unwrap_or_default();
        Self {
            http,
            cache: Mutex::new(cache),
            cache_path,
            limited_until: Mutex::new(None),
            fetch_lock: Mutex::new(()),
            atom_cache: Mutex::new(BTreeMap::new()),
        }
    }

    fn entry(&self, key: &str, prereleases: bool) -> Option<Entry> {
        let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache.entries.get(key).filter(|e| e.prereleases == prereleases).cloned()
    }

    fn store(&self, key: &str, entry: Entry) {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner).entries.insert(key.to_string(), entry);
    }

    fn repo_list(&self, repo: &str) -> Option<RepoListEntry> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner).repo_lists.get(repo).cloned()
    }

    fn store_repo_list(&self, repo: &str, entry: RepoListEntry) {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner).repo_lists.insert(repo.to_string(), entry);
    }

    fn limited(&self) -> bool {
        let until = *self.limited_until.lock().unwrap_or_else(PoisonError::into_inner);
        until.is_some_and(|u| u > crate::now())
    }

    /// Fetches (or reuses a just-fetched) release list for a shared monorepo, then picks the
    /// newest release whose tag matches `tag_prefix`.
    fn ask_api_prefixed(&self, repo: &str, tag_prefix: &str, prereleases: bool) -> Result<Option<Answer>, String> {
        let releases = {
            let _guard = self.fetch_lock.lock().unwrap_or_else(PoisonError::into_inner);
            let now = crate::now();
            let saved = self.repo_list(repo);
            if let Some(e) = saved.as_ref().filter(|e| now.saturating_sub(e.fetched_at) < SHARED_COALESCE_SECS) {
                e.releases.clone()
            } else {
                let url = format!("https://api.github.com/repos/{repo}/releases?per_page={PAGE_SIZE}");
                match self.http.get_api(&url, saved.as_ref().and_then(|e| e.etag.as_deref()))? {
                    Fetched::Body { text, etag } => {
                        let (mut all, mut page_len) = release::parse_github_release_list_all(&text, repo)?;
                        let mut page = 2usize;
                        while page_len >= PAGE_SIZE && page <= MAX_LIST_PAGES {
                            let next_url = format!("https://api.github.com/repos/{repo}/releases?per_page={PAGE_SIZE}&page={page}");
                            match self.http.get_api(&next_url, None) {
                                Ok(Fetched::Body { text: next_text, .. }) => match release::parse_github_release_list_all(&next_text, repo) {
                                    Ok((more, len)) => {
                                        all.extend(more);
                                        page_len = len;
                                        page += 1;
                                    }
                                    Err(_) => break,
                                },
                                _ => break,
                            }
                        }
                        self.store_repo_list(repo, RepoListEntry { etag, releases: all.clone(), fetched_at: crate::now() });
                        all
                    }
                    Fetched::NotModified => match saved {
                        Some(e) => {
                            let list = e.releases.clone();
                            self.store_repo_list(repo, RepoListEntry { fetched_at: crate::now(), ..e });
                            list
                        }
                        None => return Err("GitHub said nothing changed, but there's no saved answer".into()),
                    },
                    Fetched::NotFound => {
                        self.store_repo_list(repo, RepoListEntry { etag: None, releases: Vec::new(), fetched_at: crate::now() });
                        Vec::new()
                    }
                    Fetched::RateLimited { reset } => {
                        *self.limited_until.lock().unwrap_or_else(PoisonError::into_inner) = Some(reset.unwrap_or_else(|| crate::now() + 15 * 60));
                        return Ok(None);
                    }
                }
            }
        };
        let picked = release::pick_release_for_prefix(&releases, tag_prefix, prereleases);
        let key = cache_key(repo, tag_prefix);
        self.store(&key, Entry { etag: None, release: picked.clone(), prereleases, fetched_at: crate::now() });
        Ok(Some(Answer { latest: picked.map_or(LatestRelease::None, LatestRelease::Found), source: Source::GitHubApi }))
    }

    fn ask_api(&self, repo: &str, tag_prefix: &str, prereleases: bool) -> Result<Option<Answer>, String> {
        if !tag_prefix.is_empty() {
            return self.ask_api_prefixed(repo, tag_prefix, prereleases);
        }
        let url = if prereleases {
            format!("https://api.github.com/repos/{repo}/releases?per_page=30")
        } else {
            format!("https://api.github.com/repos/{repo}/releases/latest")
        };
        let saved = self.entry(repo, prereleases);
        let found =
            |release: Option<Release>| Answer { latest: release.map_or(LatestRelease::None, LatestRelease::Found), source: Source::GitHubApi };
        match self.http.get_api(&url, saved.as_ref().and_then(|e| e.etag.as_deref()))? {
            Fetched::Body { text, etag } => {
                let release = if prereleases {
                    release::parse_github_release_list(&text, repo, true)?
                } else {
                    Some(release::parse_github_release(&text, repo)?)
                };
                self.store(repo, Entry { etag, release: release.clone(), prereleases, fetched_at: crate::now() });
                Ok(Some(found(release)))
            }
            Fetched::NotModified => match saved {
                Some(e) => {
                    self.store(repo, Entry { fetched_at: crate::now(), ..e.clone() });
                    Ok(Some(found(e.release)))
                }
                None => Err("GitHub said nothing changed, but there's no saved answer".into()),
            },
            Fetched::NotFound => {
                self.store(repo, Entry { etag: None, release: None, prereleases, fetched_at: crate::now() });
                Ok(Some(found(None)))
            }
            Fetched::RateLimited { reset } => {
                *self.limited_until.lock().unwrap_or_else(PoisonError::into_inner) = Some(reset.unwrap_or_else(|| crate::now() + 15 * 60));
                Ok(None)
            }
        }
    }

    /// The quota-free route through github.com for a shared monorepo (`releases.atom` +
    /// `SHA256SUMS.txt`). Returns `Ok(None)` when the prefix isn't in the recent Atom window so
    /// the caller preserves any cached release instead of overwriting it.
    fn ask_pages_prefixed(&self, repo: &str, tag_prefix: &str) -> Result<Option<Answer>, String> {
        let tags = {
            let _guard = self.fetch_lock.lock().unwrap_or_else(PoisonError::into_inner);
            let now = crate::now();
            let fresh = self
                .atom_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(repo)
                .filter(|e| now.saturating_sub(e.fetched_at) < SHARED_COALESCE_SECS)
                .map(|e| e.tags.clone());
            if let Some(tags) = fresh {
                tags
            } else {
                let url = format!("https://github.com/{repo}/releases.atom");
                let tags = self.http.get_text(&url)?.map(|t| release::tags_from_atom(&t, repo)).unwrap_or_default();
                self.atom_cache.lock().unwrap_or_else(PoisonError::into_inner).insert(repo.to_string(), AtomCacheEntry { tags: tags.clone(), fetched_at: crate::now() });
                tags
            }
        };
        let best_tag = tags
            .iter()
            .filter_map(|t| {
                let v = release::version_from_tag(t, tag_prefix)?;
                version::is_stable(&v).then_some((v, t))
            })
            .max_by(|(a, _), (b, _)| version::compare(a, b))
            .map(|(_, t)| t.clone());
        let Some(tag) = best_tag else {
            return Ok(None);
        };
        let key = cache_key(repo, tag_prefix);
        if let Some(e) = self.entry(&key, false)
            && let Some(r) = e.release.as_ref().filter(|r| r.tag == tag)
        {
            return Ok(Some(Answer { latest: LatestRelease::Found(r.clone()), source: Source::GitHubPages }));
        }
        let sums_url = format!("{}{tag}/SHA256SUMS.txt", release::download_prefix(repo));
        let sums = self.http.get_text(&sums_url)?.map(|t| release::parse_sha256sums(&t)).unwrap_or_default();
        let r = release::release_from_sums_with_prefix(repo, &tag, tag_prefix, &sums);
        self.store(&key, Entry { etag: None, release: Some(r.clone()), prereleases: false, fetched_at: crate::now() });
        Ok(Some(Answer { latest: LatestRelease::Found(r), source: Source::GitHubPages }))
    }

    /// The quota-free route through github.com (stable releases only).
    fn ask_pages(&self, repo: &str, tag_prefix: &str) -> Result<Option<Answer>, String> {
        if !tag_prefix.is_empty() {
            return self.ask_pages_prefixed(repo, tag_prefix);
        }
        let location = self.http.redirect_target(&format!("https://github.com/{repo}/releases/latest"))?;
        let Some(tag) = location.as_deref().and_then(|l| release::tag_from_redirect(l, repo)) else {
            // No published release: github.com sends us to the release list instead.
            return Ok(Some(Answer { latest: LatestRelease::None, source: Source::GitHubPages }));
        };
        if let Some(e) = self.entry(repo, false)
            && let Some(r) = e.release.as_ref().filter(|r| r.tag == tag)
        {
            return Ok(Some(Answer { latest: LatestRelease::Found(r.clone()), source: Source::GitHubPages }));
        }
        let sums_url = format!("{}{tag}/SHA256SUMS.txt", release::download_prefix(repo));
        let sums = self.http.get_text(&sums_url)?.map(|t| release::parse_sha256sums(&t)).unwrap_or_default();
        let r = release::release_from_sums(repo, &tag, &sums);
        self.store(repo, Entry { etag: None, release: Some(r.clone()), prereleases: false, fetched_at: crate::now() });
        Ok(Some(Answer { latest: LatestRelease::Found(r), source: Source::GitHubPages }))
    }
}

impl ReleaseSource for GitHubSource {
    fn latest(&self, repo: &str, tag_prefix: &str, prereleases: bool) -> Answer {
        let api_error = if self.limited() {
            None
        } else {
            match self.ask_api(repo, tag_prefix, prereleases) {
                Ok(Some(answer)) => return answer,
                Ok(None) => None,
                Err(e) => Some(e),
            }
        };
        if !prereleases && api_error.is_none() {
            match self.ask_pages(repo, tag_prefix) {
                Ok(Some(answer)) => return answer,
                Ok(None) => {}
                Err(e) => log::warn!("{repo}: release pages: {e}"),
            }
        }
        let why = api_error.unwrap_or_else(|| "GitHub's request limit was reached".into());
        match self.cached(repo, tag_prefix, prereleases) {
            Some(latest) => Answer { latest, source: Source::Cache },
            None => Answer { latest: LatestRelease::Failed(why), source: Source::Cache },
        }
    }

    fn cached(&self, repo: &str, tag_prefix: &str, prereleases: bool) -> Option<LatestRelease> {
        let key = cache_key(repo, tag_prefix);
        self.entry(&key, prereleases).map(|e| e.release.map_or(LatestRelease::None, LatestRelease::Found))
    }

    fn rate_limited_until(&self) -> Option<i64> {
        let until = *self.limited_until.lock().unwrap_or_else(PoisonError::into_inner);
        until.filter(|u| *u > crate::now())
    }

    fn save(&self) {
        let json = {
            let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            serde_json::to_vec(&*cache)
        };
        match json {
            Ok(bytes) => {
                if let Err(e) = crate::paths::write_atomic(&self.cache_path, &bytes) {
                    log::warn!("release cache: {e}");
                }
            }
            Err(e) => log::warn!("release cache: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_key_separates_prefixed_apps_in_a_monorepo() {
        assert_eq!(cache_key("o/r", ""), "o/r");
        assert_eq!(cache_key("o/suite", "photocraft-v"), "o/suite#photocraft-v");
        assert_eq!(cache_key("o/suite", "pdfcraft-v"), "o/suite#pdfcraft-v");
    }
}
