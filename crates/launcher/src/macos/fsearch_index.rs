//! fsearch-backed whole-disk name index.
//!
//! One `Engine` per process. fsearch's flock on the data directory makes the
//! daemon, the CLI, Pill and an embedded GPUI frontend share one crawl: the
//! first process owns the index, the others follow it and take over if it
//! exits. This backend is the in-process frontend; it never spawns a search
//! subprocess.
use crate::core::CancellationToken;
use crate::macos::spotlight::{FileMetadata, FileSearch};
use anyhow::{Context, Result, bail};
use fsearch::walk::KIND_DIR;
use fsearch::{Engine, Found, Options, Query};
use regex::RegexSet;
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::PermissionsExt,
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

/// The top-ranked candidates handed to the file provider per root. This is
/// the replacement for fd's 1,000-candidate scan budget: fsearch ranks the
/// whole index, so the budget bounds presentation work, not what is indexed.
pub const MAX_CANDIDATES: usize = 1_000;
/// Empty-query browsing keeps maccer's 100-file browse list.
pub const BROWSE_FILES: usize = 100;
/// fsearch's ranked pool for a browse window before it is sorted by mtime.
const BROWSE_POOL: usize = 1_000;
const BROWSE_WINDOWS: [u64; 5] = [3_600, 86_400, 7 * 86_400, 30 * 86_400, u64::MAX];
/// Last-search scores/metadata used by the provider. Bounded; overlapping
/// generations can still read the paths their own search returned.
const HIT_CACHE: usize = 64 * 1024;

/// fsearch's default data directory, shared with its daemon and CLI.
pub fn default_index_dir(home: &Path) -> PathBuf {
    home.join("Library/Application Support/FSearch")
}

#[derive(Clone, Debug)]
pub struct FsearchConfig {
    /// Query scopes, not crawl roots: fsearch indexes the whole disk once and
    /// `in:` bounds each search. Existing `[files].search_dirs` lands here.
    pub roots: Vec<PathBuf>,
    /// Never opened by the crawl and always filtered from results.
    pub excluded: Vec<PathBuf>,
    /// maccer's regex exclusions. fsearch's skip rules are path prefixes, so
    /// these are enforced on results rather than silently carrying a wrong
    /// meaning into the index.
    pub ignored_dirs: Vec<String>,
    pub home: PathBuf,
    pub index_dir: PathBuf,
    /// Rebuildable fd SQLite cache to remove after the fsearch index is ready.
    pub legacy_cache: Option<PathBuf>,
    /// Accepted for old configs; fsearch is always live through FSEvents.
    pub watch: bool,
}
impl FsearchConfig {
    pub fn validate(&self) -> Result<()> {
        if self.roots.is_empty() || self.roots.iter().any(|root| !root.is_absolute()) {
            bail!("fsearch file search roots must be absolute directories");
        }
        if !self.home.is_absolute() || !self.index_dir.is_absolute() {
            bail!("fsearch home and data directories must be absolute");
        }
        RegexSet::new(&self.ignored_dirs)
            .context("invalid files.ignored_dirs regular expression")?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
struct Hit {
    score: f64,
    modified: i64,
    size: u64,
    directory: bool,
}
impl Hit {
    fn new(found: &Found, score: f64) -> Self {
        Self {
            score,
            modified: i64::from(found.mtime),
            size: found.size,
            directory: found.kind & 3 == KIND_DIR,
        }
    }
    /// A change stamp for previews. fsearch carries seconds and size, so an
    /// edit that changes neither within the same second keeps the preview.
    fn stamp(self) -> u64 {
        (self.modified.max(0) as u64).rotate_left(24) ^ (self.size & 0x00ff_ffff_ffff_ffff)
    }
}

pub struct FsearchIndex {
    engine: Engine,
    ignored: RegexSet,
    excluded: Vec<PathBuf>,
    home: String,
    index_dir: PathBuf,
    legacy_cache: Option<PathBuf>,
    full_disk_access: bool,
    hits: Mutex<HashMap<PathBuf, Hit>>,
    revision: AtomicU64,
}

impl FsearchIndex {
    pub fn open(config: FsearchConfig) -> Result<Arc<Self>> {
        config.validate()?;
        if let Some(root) = config.roots.iter().find(|root| !root.is_dir()) {
            bail!(
                "fsearch file search root {} is not an existing directory",
                root.display()
            );
        }
        let home = config
            .home
            .canonicalize()
            .unwrap_or_else(|_| config.home.clone());
        let ignored = RegexSet::new(&config.ignored_dirs)?;
        let mut excluded = config
            .excluded
            .iter()
            .map(|path| path.canonicalize().unwrap_or_else(|_| path.clone()))
            .collect::<Vec<_>>();
        excluded.sort();
        excluded.dedup();
        let created = !config.index_dir.exists();
        std::fs::create_dir_all(&config.index_dir).with_context(|| {
            format!(
                "creating fsearch index directory {}",
                config.index_dir.display()
            )
        })?;
        if created {
            std::fs::set_permissions(&config.index_dir, std::fs::Permissions::from_mode(0o700))?;
        }
        // FSEvents reports the real path (`/tmp` is `/private/tmp`). Keep the
        // index directory and crawl skip in that form so fsearch never indexes
        // its own writes.
        let index_dir = config
            .index_dir
            .canonicalize()
            .unwrap_or_else(|_| config.index_dir.clone());
        excluded.push(index_dir.clone());
        let home_string = home.to_string_lossy().into_owned();
        let full_disk_access = fsearch::has_full_disk_access();
        let mut skip = excluded.clone();
        if !full_disk_access {
            // Avoid the consent prompt for Desktop/Documents/Downloads/etc.
            // fsearch records what it skipped next to the index.
            skip.extend(
                fsearch::gated(&home_string)
                    .into_iter()
                    .map(|path| PathBuf::from(OsString::from_vec(path))),
            );
        }
        let engine = Engine::start(Options {
            dir: index_dir.clone(),
            home: home_string.clone(),
            skip: Some(skip),
        })
        .map_err(|error| anyhow::anyhow!("starting fsearch index: {error}"))?;
        let index = Arc::new(Self {
            engine,
            ignored,
            excluded,
            home: home_string,
            index_dir,
            legacy_cache: config.legacy_cache.clone(),
            full_disk_access,
            hits: Mutex::new(HashMap::new()),
            revision: AtomicU64::new(0),
        });
        let weak = Arc::downgrade(&index);
        index.engine.on_change(move |_| {
            if let Some(index) = weak.upgrade() {
                index.revision.fetch_add(1, Ordering::Release);
            }
        });
        index.watch_progress();
        Ok(index)
    }

    /// Load index/daemon state without starting a crawl. Used by `--check`.
    pub fn check(config: &FsearchConfig) -> Result<CheckReport> {
        config.validate()?;
        let index_dir = config
            .index_dir
            .canonicalize()
            .unwrap_or_else(|_| config.index_dir.clone());
        let path = index_dir.join("index.bin");
        let index = fsearch::index::Index::load(&path);
        let skipped = skipped_paths(&index_dir, &config.excluded).len();
        let owner = index_owner(&index_dir.join("daemon.lock"));
        Ok(CheckReport {
            index_dir,
            index_present: index.is_some(),
            entries: index.as_ref().map_or(0, |index| index.n),
            index_bytes: index.as_ref().map_or(0, |index| index.bytes()),
            full_disk_access: fsearch::has_full_disk_access(),
            skipped,
            owner,
        })
    }

    fn watch_progress(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        std::thread::spawn(move || {
            loop {
                let Some(index) = weak.upgrade() else {
                    return;
                };
                if index.engine.status().ready {
                    index.revision.fetch_add(1, Ordering::Release);
                    index.remove_legacy_cache();
                    return;
                }
                // Let the UI redraw its "indexing / loading" status while the
                // first whole-disk crawl runs, then stop ticking entirely.
                index.revision.fetch_add(1, Ordering::Release);
                drop(index);
                std::thread::sleep(Duration::from_secs(1));
            }
        });
    }

    fn remove_legacy_cache(&self) {
        let Some(cache) = &self.legacy_cache else {
            return;
        };
        for suffix in ["", "-wal", "-shm"] {
            let path = PathBuf::from(format!("{}{suffix}", cache.display()));
            match std::fs::remove_file(&path) {
                Ok(()) => tracing::info!(path = %path.display(), "removed the fd file cache"),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "could not remove fd file cache")
                }
            }
        }
    }

    pub fn entry_count(&self) -> usize {
        self.engine.status().entries
    }

    pub fn index_bytes(&self) -> usize {
        self.engine.status().index_bytes
    }

    pub fn is_ready(&self) -> bool {
        self.engine.status().ready
    }

    pub fn is_owner(&self) -> bool {
        self.engine.status().owner
    }

    pub fn has_full_disk_access(&self) -> bool {
        self.full_disk_access
    }

    pub fn index_dir(&self) -> &Path {
        &self.index_dir
    }

    fn parse(&self, text: &str, root: Option<&Path>) -> Result<Query> {
        let mut query = Query::parse(text, &self.home)
            .map_err(|error| anyhow::anyhow!("invalid file query: {error}"))?;
        if query.grep.is_some() {
            bail!("file content search is not available from the launcher");
        }
        if let Some(root) = root {
            // The configured root wins over an `in:` the user typed: a file
            // search must not escape `[files].search_dirs`.
            query.scope = Some(scope_bytes(root));
        }
        query.limit = MAX_CANDIDATES;
        Ok(query)
    }

    fn allowed(&self, path: &Path) -> bool {
        path.is_absolute()
            && visible_path(path)
            && !self
                .excluded
                .iter()
                .any(|excluded| path.starts_with(excluded))
            && !self.ignored.is_match(path.to_string_lossy().as_ref())
    }

    fn remember(&self, found: impl IntoIterator<Item = (PathBuf, Hit)>) {
        let mut hits = self.hits.lock().unwrap();
        for (path, hit) in found {
            if hits.len() >= HIT_CACHE && !hits.contains_key(&path) {
                hits.clear();
            }
            hits.insert(path, hit);
        }
    }

    fn search_hits(
        &self,
        query: &Query,
        token: &CancellationToken,
        limit: usize,
    ) -> Result<Vec<PathBuf>> {
        let found = self
            .engine
            .search(query)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        if token.is_cancelled() {
            return Ok(vec![]);
        }
        let mut paths = Vec::new();
        let mut hits = Vec::new();
        for found in found {
            if paths.len() >= limit {
                break;
            }
            if self.allowed(&found.path) {
                let hit = Hit::new(&found, f64::from(found.score));
                paths.push(found.path.clone());
                hits.push((found.path, hit));
            }
        }
        self.remember(hits);
        Ok(paths)
    }

    fn browse(
        &self,
        root: Option<&Path>,
        token: &CancellationToken,
        limit: usize,
    ) -> Result<Vec<PathBuf>> {
        let take = limit.min(BROWSE_FILES);
        let mut query = Query::parse("kind:file", &self.home)
            .map_err(|error| anyhow::anyhow!("invalid browse query: {error}"))?;
        query.scope = root.map(scope_bytes);
        query.limit = BROWSE_POOL;
        let now = fsearch::query::now_secs();
        let mut all = Vec::new();
        let mut seen = HashSet::new();
        for window in BROWSE_WINDOWS {
            query.mtime = if window == u64::MAX {
                (0, u32::MAX)
            } else {
                (now.saturating_sub(window.min(u64::from(now)) as u32), now)
            };
            let found = self
                .engine
                .search(&query)
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            if token.is_cancelled() {
                return Ok(vec![]);
            }
            for found in found {
                if self.allowed(&found.path) && seen.insert(found.path.clone()) {
                    all.push(found);
                }
            }
            if all.len() >= take {
                break;
            }
        }
        // fsearch browses by its location priors; maccer's empty query means
        // "the files I touched last", so sort the widest window by mtime.
        all.sort_by(|a, b| b.mtime.cmp(&a.mtime).then_with(|| a.path.cmp(&b.path)));
        all.truncate(take);
        let mut paths = Vec::new();
        let mut hits = Vec::new();
        for (position, found) in all.into_iter().enumerate() {
            let hit = Hit::new(&found, (BROWSE_FILES - position) as f64 * 100.0);
            paths.push(found.path.clone());
            hits.push((found.path, hit));
        }
        self.remember(hits);
        Ok(paths)
    }
}

impl FileSearch for FsearchIndex {
    fn is_indexed(&self) -> bool {
        true
    }
    fn pre_ranked(&self) -> bool {
        true
    }
    fn hit_score(&self, path: &Path) -> Option<f64> {
        self.hits.lock().unwrap().get(path).map(|hit| hit.score)
    }
    fn refresh_index(&self, _token: &CancellationToken) -> Result<()> {
        // FSEvents already follows the disk. Saving compacts the overlay and
        // makes the reader-visible index current for followers.
        self.engine.save();
        Ok(())
    }
    fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
    fn status(&self) -> Option<String> {
        let status = self.engine.status();
        if !status.ready {
            if self.index_dir.join("index.bin").is_file() {
                return Some("Loading the saved file index…".into());
            }
            return Some(self.engine.indexing());
        }
        full_disk_access_status(
            self.full_disk_access,
            skipped_paths(&self.index_dir, &self.excluded).len(),
        )
    }
    fn metadata(&self, path: &Path) -> FileMetadata {
        self.hits
            .lock()
            .unwrap()
            .get(path)
            .map(|hit| FileMetadata {
                modified: Some(hit.modified),
                ..Default::default()
            })
            .unwrap_or_default()
    }
    fn preview_revision(&self, path: &Path) -> u64 {
        self.hits
            .lock()
            .unwrap()
            .get(path)
            .map_or(0, |hit| hit.stamp())
    }
    fn is_directory(&self, path: &Path) -> bool {
        self.hits
            .lock()
            .unwrap()
            .get(path)
            .map_or_else(|| path.is_dir(), |hit| hit.directory)
    }
    fn search(
        &self,
        text: &str,
        root: Option<&Path>,
        token: &CancellationToken,
        limit: usize,
    ) -> Result<Vec<PathBuf>> {
        if text.len() > 1024 || text.chars().any(char::is_control) {
            bail!("file query must be at most 1024 bytes without control characters");
        }
        if token.is_cancelled() || limit == 0 {
            return Ok(vec![]);
        }
        if text.trim().is_empty() {
            return self.browse(root, token, limit);
        }
        let query = self.parse(text, root)?;
        self.search_hits(&query, token, limit.min(MAX_CANDIDATES))
    }
}

#[derive(Clone, Debug)]
pub struct CheckReport {
    pub index_dir: PathBuf,
    pub index_present: bool,
    pub entries: usize,
    pub index_bytes: usize,
    pub full_disk_access: bool,
    pub skipped: usize,
    /// Some(true) when another process holds the index lock.
    pub owner: Option<bool>,
}

/// fsearch stores `/` as an empty scope, and trims trailing slashes.
fn scope_bytes(root: &Path) -> Vec<u8> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let bytes = root.as_os_str().as_bytes();
    let end = bytes
        .iter()
        .rposition(|byte| *byte != b'/')
        .map_or(0, |i| i + 1);
    bytes[..end].to_vec()
}

fn full_disk_access_status(full_disk_access: bool, skipped: usize) -> Option<String> {
    if full_disk_access {
        return None;
    }
    let folders = if skipped > 0 {
        format!(" ({skipped} folders skipped)")
    } else {
        String::new()
    };
    Some(format!(
        "Full Disk Access is off{folders}: macOS-protected folders are not indexed. Grant maccer Full Disk Access in System Settings → Privacy & Security."
    ))
}

fn visible_path(path: &Path) -> bool {
    !path
        .components()
        .any(|component| component.as_os_str().to_string_lossy().starts_with('.'))
}

fn skipped_paths(index_dir: &Path, excluded: &[PathBuf]) -> Vec<PathBuf> {
    let text = std::fs::read_to_string(index_dir.join("skipped")).unwrap_or_default();
    text.lines()
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .filter(|path| {
            !path.starts_with(index_dir) && !excluded.iter().any(|root| path.starts_with(root))
        })
        .collect()
}

/// None when the lock file does not exist yet. Does not create or modify it.
fn index_owner(lock: &Path) -> Option<bool> {
    use std::os::fd::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock)
        .ok()?;
    // SAFETY: `file` owns a live descriptor; LOCK_NB never waits.
    let free = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    if free {
        // SAFETY: the same descriptor is still open.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
    }
    Some(!free)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_becomes_an_exact_scope_and_a_typed_in_cannot_escape_it() {
        let home = PathBuf::from("/Users/test");
        let config = FsearchConfig {
            roots: vec![home.clone()],
            excluded: vec![],
            ignored_dirs: vec![],
            home: home.clone(),
            index_dir: home.join("Library/Application Support/FSearch"),
            legacy_cache: None,
            watch: true,
        };
        config.validate().unwrap();
        let index = |text: &str, root: Option<&Path>| {
            let mut query = Query::parse(text, "/Users/test").unwrap();
            if let Some(root) = root {
                query.scope = Some(scope_bytes(root));
            }
            query.limit = MAX_CANDIDATES;
            query
        };
        let query = index("report in:/", Some(Path::new("/Users/test")));
        assert_eq!(query.scope.as_deref(), Some(b"/Users/test".as_slice()));
        assert_eq!(query.limit, MAX_CANDIDATES);
        assert_eq!(scope_bytes(Path::new("/")), Vec::<u8>::new());
        assert_eq!(
            scope_bytes(Path::new("/Users/test/")),
            b"/Users/test".to_vec()
        );
    }

    #[test]
    fn hidden_components_are_not_returned_like_fd_defaults() {
        assert!(!visible_path(Path::new("/Users/test/.cache/report.md")));
        assert!(!visible_path(Path::new(
            "/Users/test/Documents/.hidden/report.md"
        )));
        assert!(visible_path(Path::new("/Users/test/Documents/report.md")));
    }

    #[test]
    fn config_rejects_relative_roots_and_bad_ignored_regex() {
        let bad_root = FsearchConfig {
            roots: vec![PathBuf::from("relative")],
            excluded: vec![],
            ignored_dirs: vec![],
            home: PathBuf::from("/Users/test"),
            index_dir: PathBuf::from("/tmp/fsearch"),
            legacy_cache: None,
            watch: true,
        };
        assert!(bad_root.validate().is_err());
        let bad_regex = FsearchConfig {
            roots: vec![PathBuf::from("/Users/test")],
            ignored_dirs: vec!["[".into()],
            ..bad_root
        };
        assert!(bad_regex.validate().is_err());
    }

    #[test]
    fn preview_stamp_changes_for_same_second_size_and_time_edits() {
        let mut found = Found {
            path: PathBuf::from("/tmp/a"),
            kind: fsearch::walk::KIND_FILE,
            size: 10,
            mtime: 100,
            score: 1,
        };
        let first = Hit::new(&found, 1.0).stamp();
        found.size = 11;
        assert_ne!(Hit::new(&found, 1.0).stamp(), first);
        found.size = 10;
        found.mtime = 101;
        assert_ne!(Hit::new(&found, 1.0).stamp(), first);
    }

    #[test]
    fn missing_full_disk_access_is_reported_with_skipped_folders() {
        assert_eq!(full_disk_access_status(true, 0), None);
        let message = full_disk_access_status(false, 53).unwrap();
        assert!(message.contains("(53 folders skipped)"));
        assert!(message.contains("Full Disk Access is off"));
    }

    #[test]
    fn skipped_paths_ignore_configured_exclusions() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("skipped"),
            "/Users/test/Documents\n/Users/test/.private\n",
        )
        .unwrap();
        let excluded = vec![PathBuf::from("/Users/test/.private")];
        assert_eq!(
            skipped_paths(dir.path(), &excluded),
            vec![PathBuf::from("/Users/test/Documents")]
        );
    }
}
