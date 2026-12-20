//! In-memory text and image clipboard history.
//!
//! The owner polls the OS on the main thread and passes filtered snapshots to
//! the provider. Copy writes through the platform; search and action payloads
//! never carry image bytes. History is not persisted or recorded as usage.

use crate::core::{
    Action, ActionId, ActionOutcome, CancellationToken, Item, ItemId, Preview, Provider,
    ProviderId, SearchContext, SearchQuery,
};
use crate::macos::{
    Platform,
    clipboard::{ClipboardContent, ClipboardImageFormat, ClipboardSnapshot, MAX_TEXT_BYTES},
};
use crate::protocol::MAX_PREVIEW_EDGE;
use anyhow::{Result, bail};
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{AtomKind, CaseMatching, Normalization, Pattern},
};
use serde_json::json;
use std::{
    collections::{HashSet, VecDeque},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

/// Largest history the provider will ever keep, regardless of configuration.
pub const MAX_ENTRIES_LIMIT: usize = 1000;
/// Default history size used by the launcher configuration.
pub const DEFAULT_MAX_ENTRIES: usize = 200;
/// Largest single text entry accepted, in bytes.
pub const MAX_ENTRY_BYTES: usize = MAX_TEXT_BYTES;
/// Independent aggregate limits for text and encoded image data, in bytes.
pub const MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_TOTAL_IMAGE_BYTES: usize = 64 * 1024 * 1024;
/// Longest single-line title excerpt, in Unicode scalar values.
pub const MAX_TITLE_CHARS: usize = 120;
/// Decoded image previews are tiny relative to their encoded originals, but
/// still bounded so shared-service sessions cannot grow without limit.
const MAX_CACHED_PREVIEW_ENTRIES: usize = 8;
const MAX_CACHED_PREVIEW_BYTES: usize = 8 * 1024 * 1024;

const ID: &str = "clipboard";
const COPY: &str = "copy";
const PASTE: &str = "paste";
const PIN: &str = "pin";
const UNPIN: &str = "unpin";
const DELETE: &str = "delete";
const CLEAR: &str = "clear";

#[derive(Clone)]
struct Entry {
    id: u64,
    content: ClipboardContent,
    pinned: bool,
}

impl Entry {
    fn text(&self) -> Option<&str> {
        match &self.content {
            ClipboardContent::Text(text) => Some(text),
            ClipboardContent::Image(_) => None,
        }
    }
}

fn byte_len(content: &ClipboardContent) -> usize {
    match content {
        ClipboardContent::Text(text) => text.len(),
        ClipboardContent::Image(image) => image.bytes().len(),
    }
}

#[derive(Default)]
struct Store {
    baseline: Option<i64>,
    next_id: u64,
    /// Newest entries first; the back of the deque is the oldest.
    entries: VecDeque<Entry>,
}

struct PreviewPixels {
    bgra: Vec<u8>,
    width: u32,
    height: u32,
}

impl PreviewPixels {
    fn to_preview(&self) -> Preview {
        Preview::Pixels {
            bgra: self.bgra.clone(),
            width: self.width,
            height: self.height,
        }
    }
}

type PreviewKey = u64;

#[derive(Default)]
struct PreviewCache {
    entries: VecDeque<(PreviewKey, Arc<PreviewPixels>)>,
    bytes: usize,
    warming: HashSet<PreviewKey>,
}

#[derive(Default)]
struct PreviewStore {
    cache: Mutex<PreviewCache>,
    settled: Condvar,
}

impl PreviewCache {
    fn get(&mut self, id: PreviewKey) -> Option<Arc<PreviewPixels>> {
        let index = self.entries.iter().position(|(key, _)| *key == id)?;
        let entry = self.entries.remove(index)?;
        let pixels = entry.1.clone();
        self.entries.push_back(entry);
        Some(pixels)
    }

    fn contains(&self, id: PreviewKey) -> bool {
        self.entries.iter().any(|(key, _)| *key == id)
    }

    fn insert(&mut self, id: PreviewKey, pixels: Arc<PreviewPixels>) {
        let bytes = pixels.bgra.len();
        if bytes > MAX_CACHED_PREVIEW_BYTES {
            return;
        }
        if let Some(index) = self.entries.iter().position(|(key, _)| *key == id)
            && let Some((_, old)) = self.entries.remove(index)
        {
            self.bytes = self.bytes.saturating_sub(old.bgra.len());
        }
        while self.entries.len() >= MAX_CACHED_PREVIEW_ENTRIES
            || self.bytes + bytes > MAX_CACHED_PREVIEW_BYTES
        {
            let Some((_, old)) = self.entries.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(old.bgra.len());
        }
        self.bytes += bytes;
        self.entries.push_back((id, pixels));
    }

    fn remove(&mut self, id: PreviewKey) {
        if let Some(index) = self.entries.iter().position(|(key, _)| *key == id)
            && let Some((_, old)) = self.entries.remove(index)
        {
            self.bytes = self.bytes.saturating_sub(old.bgra.len());
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
}

impl PreviewStore {
    fn lock(&self) -> MutexGuard<'_, PreviewCache> {
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Releases a decode claim even if decoding unwinds, so waiters cannot hang.
struct PreviewClaim {
    store: Arc<PreviewStore>,
    id: PreviewKey,
}
impl Drop for PreviewClaim {
    fn drop(&mut self) {
        self.store.lock().warming.remove(&self.id);
        self.store.settled.notify_all();
    }
}

/// Single-flight image preview decode shared by the selected-row path and the
/// capture-time prewarm. The first caller decodes; concurrent callers wait for
/// its pixels instead of paying for the same ImageIO decode twice.
fn resolve_image_preview(
    store: Arc<PreviewStore>,
    id: PreviewKey,
    image: crate::macos::clipboard::ClipboardImage,
    cancellation: &CancellationToken,
) -> Result<Arc<PreviewPixels>> {
    loop {
        if cancellation.is_cancelled() {
            bail!("preview cancelled");
        }
        let mut cache = store.lock();
        if let Some(pixels) = cache.get(id) {
            return Ok(pixels);
        }
        if cache.warming.insert(id) {
            break;
        }
        // Another caller owns the decode. Wait briefly so cancellation stays
        // responsive, then re-check the shared result or claim.
        let (cache, _) = store
            .settled
            .wait_timeout(cache, Duration::from_millis(5))
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        drop(cache);
    }
    let claim = PreviewClaim {
        store: store.clone(),
        id,
    };
    let (bgra, width, height) = image.preview_pixels(MAX_PREVIEW_EDGE, cancellation)?;
    let pixels = Arc::new(PreviewPixels {
        bgra,
        width,
        height,
    });
    store.lock().insert(id, pixels.clone());
    drop(claim);
    Ok(pixels)
}

impl Store {
    fn insert(&mut self, content: ClipboardContent, max_entries: usize) -> bool {
        // Exact duplicates (type and bytes for images) keep their id and pin.
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.content == content)
        {
            if let Some(entry) = self.entries.remove(index) {
                self.entries.push_front(entry);
            }
            return true;
        }

        let is_image = matches!(content, ClipboardContent::Image(_));
        let same_kind = |entry: &Entry| entry.text().is_none() == is_image;
        let limit = if is_image {
            MAX_TOTAL_IMAGE_BYTES
        } else {
            MAX_TOTAL_BYTES
        };
        let incoming = byte_len(&content);
        let (mut used, mut pinned_bytes, mut pinned_count) = (0, 0, 0);
        for entry in &self.entries {
            let bytes = if same_kind(entry) {
                byte_len(&entry.content)
            } else {
                0
            };
            used += bytes;
            if entry.pinned {
                pinned_bytes += bytes;
                pinned_count += 1;
            }
        }
        // Preflight both limits so a rejected capture never evicts anything.
        if pinned_count >= max_entries || pinned_bytes + incoming > limit {
            return false;
        }
        // Free bytes from the same budget first; count-based eviction is
        // shared across both types and may already be satisfied by this.
        while used + incoming > limit {
            let removed = self.evict_oldest_unpinned(same_kind);
            used -= byte_len(&removed.content);
        }
        if self.entries.len() >= max_entries {
            self.evict_oldest_unpinned(|_| true);
        }
        let id = self.next_id;
        self.next_id += 1;
        self.entries.push_front(Entry {
            id,
            content,
            pinned: false,
        });
        true
    }

    fn evict_oldest_unpinned(&mut self, eligible: impl Fn(&Entry) -> bool) -> Entry {
        let index = self
            .entries
            .iter()
            .rposition(|entry| !entry.pinned && eligible(entry))
            .expect("eviction capacity was checked before insertion");
        self.entries
            .remove(index)
            .expect("entry exists at matching index")
    }
}

pub struct ClipboardProvider {
    platform: Arc<dyn Platform>,
    max_entries: usize,
    store: Mutex<Store>,
    preview_store: Arc<PreviewStore>,
    prewarm_previews: bool,
    revision: AtomicU64,
}

impl ClipboardProvider {
    pub fn new(platform: Arc<dyn Platform>, max_entries: usize) -> Self {
        Self {
            platform,
            max_entries: max_entries.clamp(1, MAX_ENTRIES_LIMIT),
            store: Mutex::new(Store::default()),
            preview_store: Arc::new(PreviewStore::default()),
            prewarm_previews: false,
            revision: AtomicU64::new(0),
        }
    }

    /// Decode the newest image preview on a background worker right after it
    /// is captured, so opening the clipboard menu is a cache hit instead of
    /// paying ImageIO's cold decode on the selection frame. Live backends opt
    /// in; tests and benchmarks keep deterministic on-demand decoding.
    pub fn with_preview_prewarm(mut self, enabled: bool) -> Self {
        self.prewarm_previews = enabled;
        self
    }

    /// Injects an owned-source text change (used by fixtures/tests).
    pub fn capture(&self, change_count: i64, text: Option<&str>) -> bool {
        self.capture_snapshot(ClipboardSnapshot {
            change_count,
            content: text
                .filter(|text| text.len() <= MAX_ENTRY_BYTES)
                .map(|text| ClipboardContent::Text(text.into())),
        })
    }

    /// Records a filtered pasteboard change. The first call establishes the
    /// baseline, even if a caller supplies content. Returns whether history changed.
    pub fn capture_snapshot(
        &self,
        ClipboardSnapshot {
            change_count,
            content,
        }: ClipboardSnapshot,
    ) -> bool {
        let mut store = self.lock();
        match store.baseline {
            None => {
                store.baseline = Some(change_count);
                return false;
            }
            Some(previous) if previous == change_count => return false,
            Some(_) => store.baseline = Some(change_count),
        }
        let Some(content) = content else {
            return false;
        };
        if let ClipboardContent::Text(text) = &content
            && (text.trim().is_empty() || text.len() > MAX_ENTRY_BYTES)
        {
            return false;
        }
        let prewarm = if self.prewarm_previews {
            match &content {
                ClipboardContent::Image(image) => Some(image.clone()),
                ClipboardContent::Text(_) => None,
            }
        } else {
            None
        };
        let captured = store.insert(content, self.max_entries);
        let newest_id = captured.then(|| store.entries.front().map(|entry| entry.id));
        drop(store);
        if captured {
            self.revision.fetch_add(1, Ordering::Relaxed);
            if let (Some(id), Some(image)) = (newest_id.flatten(), prewarm) {
                let store = self.preview_store.clone();
                let _ = std::thread::Builder::new()
                    .name("maccer-clipboard-preview".into())
                    .spawn(move || {
                        let _ =
                            resolve_image_preview(store, id, image, &CancellationToken::default());
                    });
            }
        }
        captured
    }

    fn lock(&self) -> MutexGuard<'_, Store> {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_preview_cache(&self) -> MutexGuard<'_, PreviewCache> {
        self.preview_store.lock()
    }

    /// Whether decoded preview pixels for `item` are already resident in the
    /// bounded cache (for example after live capture prewarming).
    pub fn preview_ready(&self, item: &Item) -> bool {
        let store = self.lock();
        let Some(entry) = Self::lookup(&store, item) else {
            return false;
        };
        let id = entry.id;
        drop(store);
        self.lock_preview_cache().contains(id)
    }

    /// Original image format and source dimensions for a current row.
    pub fn image_metadata(&self, item: &Item) -> Option<(ClipboardImageFormat, u32, u32)> {
        let store = self.lock();
        match &Self::lookup(&store, item)?.content {
            ClipboardContent::Image(image) => Some((image.format(), image.width(), image.height())),
            ClipboardContent::Text(_) => None,
        }
    }

    fn lookup<'a>(store: &'a Store, item: &Item) -> Option<&'a Entry> {
        if item.provider.0 != ID {
            return None;
        }
        let id = item.payload.get("entry")?.as_u64()?;
        store.entries.iter().find(|entry| entry.id == id)
    }

    fn item(entry: &Entry) -> Item {
        let (title, label) = match &entry.content {
            ClipboardContent::Text(text) => (excerpt(text), "Text clipboard"),
            ClipboardContent::Image(image) => (
                match image.format() {
                    ClipboardImageFormat::Png => "PNG Image",
                    ClipboardImageFormat::Tiff => "TIFF Image",
                }
                .into(),
                "Image clipboard",
            ),
        };
        Item {
            id: ItemId(format!("{ID}:{}", entry.id)),
            provider: ProviderId(ID.into()),
            title,
            subtitle: Some(if entry.pinned { "Pinned" } else { label }.into()),
            // The item payload carries only the numeric entry id.
            keywords: Vec::new(),
            icon: None,
            score: 0.0,
            payload: json!({"entry": entry.id}),
        }
    }
}

/// First non-empty line, trimmed and bounded to [`MAX_TITLE_CHARS`].
fn excerpt(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    line.chars().take(MAX_TITLE_CHARS).collect()
}

impl Provider for ClipboardProvider {
    fn id(&self) -> ProviderId {
        ProviderId(ID.into())
    }
    fn name(&self) -> &str {
        "Clipboard"
    }
    fn requires_explicit_scope(&self) -> bool {
        true
    }
    fn records_usage(&self) -> bool {
        false
    }
    fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }
    fn supports_preview(&self, item: &Item) -> bool {
        let store = self.lock();
        Self::lookup(&store, item).is_some()
    }
    fn preview_revision(&self, _item: &Item) -> u64 {
        // Entries are immutable for their id; unrelated clipboard changes must
        // not invalidate a decoded preview in the UI cache.
        0
    }
    fn preview(&self, item: &Item, cancellation: &CancellationToken) -> Result<Option<Preview>> {
        if cancellation.is_cancelled() {
            bail!("preview cancelled");
        }
        // Copy the immutable content out before decoding or waiting on the
        // cache, so pasteboard capture never blocks behind image work.
        let (id, content) = {
            let store = self.lock();
            let Some(entry) = Self::lookup(&store, item) else {
                return Ok(None);
            };
            (entry.id, entry.content.clone())
        };
        match content {
            ClipboardContent::Text(text) => Ok(Some(Preview::Text {
                text: text.to_string(),
                truncated: false,
            })),
            ClipboardContent::Image(image) => {
                let pixels =
                    resolve_image_preview(self.preview_store.clone(), id, image, cancellation)?;
                Ok(Some(pixels.to_preview()))
            }
        }
    }
    fn search(&self, query: &SearchQuery, ctx: &SearchContext) -> Result<Vec<Item>> {
        if ctx.cancellation.is_cancelled() || ctx.limit == 0 {
            return Ok(Vec::new());
        }
        // Clone a bounded snapshot and release the lock before matching.
        let snapshot: Vec<Entry> = {
            let store = self.lock();
            store.entries.iter().cloned().collect()
        };
        let needle = query.text.trim();
        let pattern = if needle.is_empty() {
            None
        } else {
            Some(Pattern::new(
                needle,
                CaseMatching::Ignore,
                Normalization::Smart,
                AtomKind::Fuzzy,
            ))
        };
        let mut matcher = Matcher::new(Config::DEFAULT);
        let mut scored: Vec<(usize, u32, &Entry)> = Vec::new();
        for (order, entry) in snapshot.iter().enumerate() {
            if ctx.cancellation.is_cancelled() {
                return Ok(Vec::new());
            }
            let score = match &pattern {
                None => 0,
                Some(pattern) => {
                    let Some(text) = entry.text() else { continue };
                    let mut buffer = Vec::new();
                    match pattern.score(Utf32Str::new(text, &mut buffer), &mut matcher) {
                        Some(score) => score,
                        None => continue,
                    }
                }
            };
            scored.push((order, score, entry));
        }
        scored.sort_by(|a, b| {
            b.2.pinned
                .cmp(&a.2.pinned)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.0.cmp(&b.0))
        });
        Ok(scored
            .into_iter()
            .take(ctx.limit)
            .map(|(order, score, entry)| {
                let mut item = Self::item(entry);
                // The coordinator re-sorts all results. Carry pin/recency
                // preference in the score rather than relying on vector order.
                item.score = if entry.pinned { 1_000_000_000.0 } else { 0.0 }
                    + f64::from(score)
                    + (snapshot.len() - order) as f64 / (snapshot.len() + 1) as f64;
                item
            })
            .collect())
    }
    fn actions(&self, item: &Item) -> Vec<Action> {
        let store = self.lock();
        let Some(entry) = Self::lookup(&store, item) else {
            return Vec::new();
        };
        let pin = if entry.pinned {
            Action {
                id: ActionId(UNPIN.into()),
                title: "Unpin".into(),
            }
        } else {
            Action {
                id: ActionId(PIN.into()),
                title: "Pin".into(),
            }
        };
        let mut actions = vec![Action {
            id: ActionId(COPY.into()),
            title: "Copy".into(),
        }];
        if entry.text().is_some() {
            actions.push(Action {
                id: ActionId(PASTE.into()),
                title: "Paste".into(),
            });
        }
        actions.extend([
            pin,
            Action {
                id: ActionId(DELETE.into()),
                title: "Delete".into(),
            },
            Action {
                id: ActionId(CLEAR.into()),
                title: "Clear History".into(),
            },
        ]);
        actions
    }
    fn activate(&self, item: &Item, action: &Action) -> Result<ActionOutcome> {
        if item.provider.0 != ID {
            bail!("item is not a clipboard result");
        }
        let id = item
            .payload
            .get("entry")
            .and_then(|value| value.as_u64())
            .ok_or_else(|| anyhow::anyhow!("clipboard item is missing its entry"))?;
        let action_id = action.id.0.as_str();
        // Copy leaves the store untouched, so release the lock before the call out.
        if action_id == COPY {
            let content = {
                let store = self.lock();
                Self::lookup(&store, item)
                    .map(|entry| entry.content.clone())
                    .ok_or_else(|| anyhow::anyhow!("clipboard entry is no longer available"))?
            };
            match content {
                ClipboardContent::Text(text) => self.platform.copy_text(&text)?,
                ClipboardContent::Image(image) => self.platform.copy_image(&image)?,
            }
            return Ok(ActionOutcome::Close);
        }
        let mut store = self.lock();
        let index = store
            .entries
            .iter()
            .position(|entry| entry.id == id)
            .ok_or_else(|| anyhow::anyhow!("clipboard entry is no longer available"))?;
        match action_id {
            PASTE => {
                let Some(text) = store.entries[index].text() else {
                    bail!("direct Paste is only available for text");
                };
                return Ok(ActionOutcome::PasteText(text.to_string()));
            }
            PIN => store.entries[index].pinned = true,
            UNPIN => store.entries[index].pinned = false,
            DELETE => {
                store.entries.remove(index);
            }
            CLEAR => store.entries.clear(),
            other => bail!("unsupported clipboard action: {other}"),
        }
        drop(store);
        match action_id {
            DELETE => self.lock_preview_cache().remove(id),
            CLEAR => self.lock_preview_cache().clear(),
            _ => {}
        }
        self.revision.fetch_add(1, Ordering::Relaxed);
        Ok(ActionOutcome::RefreshSearch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        CancellationToken, HistoryStore, ProviderConfig, ProviderRegistry, SearchCoordinator,
    };
    use std::{path::Path, sync::Mutex};

    #[cfg(target_os = "macos")]
    use crate::macos::clipboard::{ClipboardImage, MAX_IMAGE_BYTES};

    #[derive(Default)]
    struct Fake {
        copied: Mutex<Vec<String>>,
        #[cfg(target_os = "macos")]
        images: Mutex<Vec<ClipboardImage>>,
    }
    impl Platform for Fake {
        fn launch_application(&self, _: &Path) -> Result<()> {
            Ok(())
        }
        fn reveal_in_finder(&self, _: &Path) -> Result<()> {
            Ok(())
        }
        fn open_url(&self, _: &str) -> Result<()> {
            Ok(())
        }
        fn copy_text(&self, text: &str) -> Result<()> {
            self.copied.lock().unwrap().push(text.to_owned());
            Ok(())
        }
        #[cfg(target_os = "macos")]
        fn copy_image(&self, image: &ClipboardImage) -> Result<()> {
            self.images.lock().unwrap().push(image.clone());
            Ok(())
        }
    }

    fn provider(max: usize) -> (ClipboardProvider, Arc<Fake>) {
        let fake = Arc::new(Fake::default());
        (ClipboardProvider::new(fake.clone(), max), fake)
    }
    fn baseline(p: &ClipboardProvider) {
        assert!(!p.capture(1000, None));
    }
    fn query(text: &str) -> SearchQuery {
        SearchQuery {
            raw: text.into(),
            text: text.into(),
        }
    }
    fn ctx(limit: usize) -> SearchContext {
        SearchContext {
            generation: 1,
            cancellation: CancellationToken::default(),
            limit,
        }
    }
    fn action(p: &ClipboardProvider, item: &Item, id: &str) -> Action {
        p.actions(item)
            .into_iter()
            .find(|a| a.id.0 == id)
            .unwrap_or_else(|| panic!("missing action {id} for {}", item.id.0))
    }
    fn entry(text: &str) -> Item {
        Item {
            id: ItemId(format!("clipboard:{}", text.len())),
            provider: ProviderId(ID.into()),
            title: text.into(),
            subtitle: None,
            keywords: vec![],
            icon: None,
            score: 0.0,
            payload: json!({"entry": 1}),
        }
    }

    #[cfg(target_os = "macos")]
    fn capture_image(
        p: &ClipboardProvider,
        change_count: i64,
        image: Option<ClipboardImage>,
    ) -> bool {
        p.capture_snapshot(ClipboardSnapshot {
            change_count,
            content: image.map(ClipboardContent::Image),
        })
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn image_copy_restores_original_type_and_bytes_without_paste_and_renders_preview() {
        let (p, platform) = provider(4);
        let format = ClipboardImageFormat::Png;
        let bytes = include_bytes!("../../tests/fixtures/orientation-alpha.png");
        let image = ClipboardImage::from_bytes(format, bytes).unwrap();
        assert!(
            !capture_image(&p, 1, Some(image.clone())),
            "startup baseline"
        );
        assert!(capture_image(&p, 2, Some(image.clone())));
        assert!(p.capture(3, Some("intervening text")));
        let rows = p.search(&query(""), &ctx(10)).unwrap();
        assert_eq!(rows.len(), 2);
        let row = &rows[1];
        assert_eq!(row.title, "PNG Image");
        assert_eq!(row.payload, json!({"entry": 0}));
        assert_eq!(p.search(&query("intervening"), &ctx(10)).unwrap().len(), 1);
        assert!(p.search(&query("PNG"), &ctx(10)).unwrap().is_empty());
        assert!(p.supports_preview(row));
        let Some(Preview::Pixels {
            bgra,
            width,
            height,
        }) = p.preview(row, &CancellationToken::default()).unwrap()
        else {
            panic!("expected image preview pixels");
        };
        assert_eq!((width, height), (2, 2));
        assert_eq!(
            bgra,
            [0, 0, 255, 255, 0, 255, 0, 128, 255, 0, 0, 255, 0, 0, 0, 0,]
        );
        assert_eq!(p.preview_revision(row), 0);
        // Preview decoding is lazy and never mutates or re-encodes the stored
        // original representation.
        assert_eq!(p.image_metadata(row), Some((format, 2, 2)));
        assert_eq!(p.actions(row)[0].id.0, COPY);
        assert!(p.actions(row).iter().all(|action| action.id.0 != PASTE));
        assert!(
            p.activate(
                row,
                &Action {
                    id: ActionId(PASTE.into()),
                    title: "Paste".into()
                }
            )
            .is_err()
        );
        assert!(matches!(
            p.activate(row, &action(&p, row, COPY)).unwrap(),
            ActionOutcome::Close
        ));
        assert!(platform.copied.lock().unwrap().is_empty());
        {
            let copies = platform.images.lock().unwrap();
            assert_eq!(copies.len(), 1);
            assert_eq!(copies[0].format(), format);
            assert!(copies[0].bytes() == bytes);
        }
        assert!(capture_image(&p, 4, Some(image.clone())));
        let rows = p.search(&query(""), &ctx(10)).unwrap();
        assert_eq!(rows.len(), 2, "duplicate moves to the front");
        assert_eq!(rows[0].id, row.id);
        p.activate(row, &action(&p, row, PIN)).unwrap();
        assert!(capture_image(&p, 5, Some(image.clone())));
        let pinned = p.search(&query(""), &ctx(10)).unwrap().remove(0);
        assert_eq!(pinned.id, row.id);
        assert_eq!(pinned.subtitle.as_deref(), Some("Pinned"));
        p.activate(&pinned, &action(&p, &pinned, DELETE)).unwrap();
        assert!(
            p.activate(
                row,
                &Action {
                    id: ActionId(COPY.into()),
                    title: "Copy".into()
                }
            )
            .is_err()
        );
        assert!(capture_image(&p, 6, Some(image)));
        let row = p.search(&query(""), &ctx(10)).unwrap().remove(0);
        p.activate(&row, &action(&p, &row, PIN)).unwrap();
        p.activate(&row, &action(&p, &row, CLEAR)).unwrap();
        assert!(
            p.search(&query(""), &ctx(10)).unwrap().is_empty(),
            "Clear includes pins"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn image_preview_cache_is_reused_stable_and_invalidated_on_delete() {
        let (p, _) = provider(4);
        baseline(&p);
        let bytes = include_bytes!("../../tests/fixtures/rotated.tiff");
        let image = ClipboardImage::from_bytes(ClipboardImageFormat::Tiff, bytes).unwrap();
        assert!(capture_image(&p, 2, Some(image.clone())));
        let row = p.search(&query(""), &ctx(10)).unwrap().remove(0);
        assert!(p.supports_preview(&row));
        let first = p
            .preview(&row, &CancellationToken::default())
            .unwrap()
            .unwrap();
        let Preview::Pixels {
            bgra,
            width,
            height,
        } = first
        else {
            panic!("expected image preview");
        };
        assert_eq!((width, height), (2, 1));
        assert_eq!(bgra, [255, 0, 0, 255, 0, 0, 255, 255]);
        assert_eq!(p.preview_revision(&row), 0);
        // Unrelated clipboard changes must not invalidate the stable cache key.
        assert!(p.capture(3, Some("intervening text")));
        assert_ne!(p.revision(), 0);
        assert_eq!(p.preview_revision(&row), 0);
        let Preview::Pixels { bgra: second, .. } = p
            .preview(&row, &CancellationToken::default())
            .unwrap()
            .unwrap()
        else {
            panic!("expected cached image preview");
        };
        assert_eq!(second, bgra);
        p.activate(
            &row,
            &Action {
                id: ActionId(DELETE.into()),
                title: "Delete".into(),
            },
        )
        .unwrap();
        assert!(!p.supports_preview(&row));
        assert!(
            p.preview(&row, &CancellationToken::default())
                .unwrap()
                .is_none()
        );
        assert!(p.lock_preview_cache().entries.is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn image_preview_is_single_flight_cancellable_and_prewarmed_when_enabled() {
        let fake = Arc::new(Fake::default());
        let p = Arc::new(ClipboardProvider::new(fake, 4).with_preview_prewarm(true));
        assert!(!p.capture(1000, None));
        let bytes = include_bytes!("../../tests/fixtures/orientation-alpha.png");
        let image = ClipboardImage::from_bytes(ClipboardImageFormat::Png, bytes).unwrap();
        assert!(capture_image(&p, 2, Some(image.clone())));
        let row = p.search(&query(""), &ctx(10)).unwrap().remove(0);
        // The live capture path starts decoding immediately; wait for the cache
        // instead of requiring the selection to pay ImageIO's cold decode.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if let Some(pixels) = p.lock_preview_cache().get(0) {
                assert_eq!((pixels.width, pixels.height), (2, 2));
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "capture prewarm did not populate the preview cache"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut workers = Vec::new();
        for _ in 0..8 {
            let p = p.clone();
            let row = row.clone();
            workers.push(std::thread::spawn(move || {
                p.preview(&row, &CancellationToken::default())
                    .unwrap()
                    .unwrap()
            }));
        }
        for worker in workers {
            let Preview::Pixels {
                bgra,
                width,
                height,
            } = worker.join().unwrap()
            else {
                panic!("expected image preview");
            };
            assert_eq!((width, height), (2, 2));
            assert_eq!(
                bgra,
                [0, 0, 255, 255, 0, 255, 0, 128, 255, 0, 0, 255, 0, 0, 0, 0,]
            );
        }

        // Cancellation before claiming or waiting fails without touching pixels.
        let (fresh, _) = provider(4);
        baseline(&fresh);
        assert!(capture_image(&fresh, 2, Some(image)));
        let row = fresh.search(&query(""), &ctx(10)).unwrap().remove(0);
        let cancelled = CancellationToken::default();
        cancelled.cancel();
        let error = fresh.preview(&row, &cancelled).unwrap_err();
        assert!(error.to_string().contains("cancelled"), "{error}");
    }

    #[test]
    fn preview_cache_evicts_by_entry_count_and_byte_budget() {
        let mut cache = PreviewCache::default();
        for id in 0..MAX_CACHED_PREVIEW_ENTRIES as u64 {
            cache.insert(
                id,
                Arc::new(PreviewPixels {
                    bgra: vec![0; 4],
                    width: 1,
                    height: 1,
                }),
            );
        }
        assert_eq!(cache.entries.len(), MAX_CACHED_PREVIEW_ENTRIES);
        cache.insert(
            MAX_CACHED_PREVIEW_ENTRIES as u64,
            Arc::new(PreviewPixels {
                bgra: vec![0; 4],
                width: 1,
                height: 1,
            }),
        );
        assert_eq!(cache.entries.len(), MAX_CACHED_PREVIEW_ENTRIES);
        assert!(cache.get(0).is_none(), "oldest entry is evicted");
        assert!(cache.get(MAX_CACHED_PREVIEW_ENTRIES as u64).is_some());

        let huge = MAX_CACHED_PREVIEW_BYTES + 1;
        cache.insert(
            999,
            Arc::new(PreviewPixels {
                bgra: vec![0; huge],
                width: 1,
                height: 1,
            }),
        );
        assert!(
            cache.get(999).is_none(),
            "oversized preview is never cached"
        );
        let half = MAX_CACHED_PREVIEW_BYTES / 2 + 1;
        for id in [1000, 1001] {
            cache.insert(
                id,
                Arc::new(PreviewPixels {
                    bgra: vec![0; half],
                    width: 1,
                    height: 1,
                }),
            );
        }
        assert!(cache.get(1000).is_none(), "byte budget evicts oldest");
        assert!(cache.get(1001).is_some());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn image_budget_is_independent_and_rejection_leaves_unpinned_entries_alone() {
        let (p, _) = provider(20);
        baseline(&p);
        assert!(p.capture(1, Some("oldest text")));
        let format = ClipboardImageFormat::Tiff;
        // TIFF strips are addressed by offsets; unreferenced trailing padding
        // keeps the fixture decodable while exercising the exact byte limit.
        let mut bytes = include_bytes!("../../tests/fixtures/rotated.tiff").to_vec();
        bytes.resize(MAX_IMAGE_BYTES, 0);
        let last_byte = bytes.len() - 1;
        let mut pins = Vec::new();
        for index in 0..MAX_TOTAL_IMAGE_BYTES / MAX_IMAGE_BYTES {
            bytes[last_byte] = index as u8;
            assert!(capture_image(
                &p,
                2 + index as i64,
                ClipboardImage::from_bytes(format, &bytes)
            ));
            let row = p.search(&query(""), &ctx(20)).unwrap()[index].clone();
            assert_eq!(row.title, "TIFF Image");
            p.activate(&row, &action(&p, &row, PIN)).unwrap();
            pins.push(row);
        }
        let rows = p.search(&query(""), &ctx(20)).unwrap();
        assert_eq!(rows.len(), pins.len() + 1);
        let revision = p.revision();
        bytes[last_byte] = 0xff;
        let candidate = ClipboardImage::from_bytes(format, &bytes).unwrap();
        assert!(
            !capture_image(&p, 10, Some(candidate.clone())),
            "image budget entirely pinned"
        );
        assert_eq!(p.revision(), revision);
        p.activate(&pins[0], &action(&p, &pins[0], UNPIN)).unwrap();
        assert!(capture_image(&p, 11, Some(candidate)));
        let rows = p.search(&query(""), &ctx(20)).unwrap();
        assert_eq!(rows.len(), pins.len() + 1);
        assert!(rows.iter().all(|row| row.id != pins[0].id));
        assert!(rows.iter().any(|row| row.title == "oldest text"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn invalid_or_oversized_image_does_not_evict_a_full_history() {
        let (p, _) = provider(1);
        baseline(&p);
        assert!(p.capture(1, Some("keep me")));
        let revision = p.revision();
        for (change, bytes) in [
            (2, &b"not an image"[..]),
            (3, &vec![0; MAX_IMAGE_BYTES + 1]),
        ] {
            let rejected = ClipboardImage::from_bytes(ClipboardImageFormat::Png, bytes);
            assert!(rejected.is_none());
            assert!(!capture_image(&p, change, rejected));
        }
        assert_eq!(p.revision(), revision);
        assert_eq!(p.search(&query(""), &ctx(10)).unwrap()[0].title, "keep me");
    }

    #[test]
    fn rejected_insert_does_not_evict_entries_or_change_revision() {
        let (p, _) = provider(1000);
        baseline(&p);
        for n in 0..64 {
            let len = if n == 63 {
                MAX_ENTRY_BYTES - 1
            } else {
                MAX_ENTRY_BYTES
            };
            let text = format!("{n:02}{}", "x".repeat(len - 2));
            assert!(p.capture(n, Some(&text)));
            let item = p
                .search(&query(""), &ctx(1000))
                .unwrap()
                .into_iter()
                .find(|item| item.title.starts_with(&format!("{n:02}")))
                .unwrap();
            p.activate(&item, &action(&p, &item, PIN)).unwrap();
        }
        assert!(p.capture(65, Some("z")));
        let revision = p.revision();
        assert!(!p.capture(66, Some("ab")));
        assert_eq!(p.lock().entries.len(), 65);
        assert_eq!(p.revision(), revision);
    }

    #[test]
    fn coordinator_preserves_pinned_and_newest_order_for_empty_scope() {
        let (p, _) = provider(200);
        baseline(&p);
        p.capture(1, Some("omega pinned"));
        let first = p.search(&query(""), &ctx(50)).unwrap().remove(0);
        p.activate(&first, &action(&p, &first, PIN)).unwrap();
        p.capture(2, Some("beta old"));
        p.capture(3, Some("zulu newest"));
        let mut registry = ProviderRegistry::new();
        registry
            .register(
                Arc::new(p),
                ProviderConfig {
                    prefix: Some(":".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let coordinator = SearchCoordinator::new(
            Arc::new(registry),
            Arc::new(HistoryStore::in_memory().unwrap()),
            50,
        );
        let session = coordinator.start(":".into());
        loop {
            let update = session.receiver.recv_blocking().unwrap();
            if update.complete {
                assert_eq!(
                    update
                        .items
                        .iter()
                        .map(|item| item.title.as_str())
                        .collect::<Vec<_>>(),
                    vec!["omega pinned", "zulu newest", "beta old"]
                );
                break;
            }
        }
    }

    #[test]
    fn first_capture_only_records_baseline_and_skips_preexisting_clipboard() {
        let (p, _) = provider(DEFAULT_MAX_ENTRIES);
        assert!(!p.capture(7, Some("preexisting secret")));
        assert!(p.search(&query(""), &ctx(50)).unwrap().is_empty());
    }

    #[test]
    fn duplicate_change_counts_are_ignored() {
        let (p, _) = provider(DEFAULT_MAX_ENTRIES);
        baseline(&p);
        assert!(p.capture(2, Some("hello")));
        assert!(!p.capture(2, Some("ignored")));
        let items = p.search(&query(""), &ctx(50)).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "hello");
    }

    #[test]
    fn whitespace_only_text_is_ignored_but_real_data_keeps_surrounding_whitespace() {
        let (p, _) = provider(DEFAULT_MAX_ENTRIES);
        baseline(&p);
        assert!(!p.capture(2, Some("   \n\t ")));
        assert!(p.capture(3, Some("  keep me  ")));
        let items = p.search(&query("keep"), &ctx(50)).unwrap();
        assert_eq!(items.len(), 1);
        let Some(Preview::Text { text, .. }) =
            p.preview(&items[0], &CancellationToken::default()).unwrap()
        else {
            panic!("expected text preview");
        };
        assert_eq!(text, "  keep me  ");
    }

    #[test]
    fn oversized_entries_are_rejected_at_the_byte_boundary() {
        let (p, _) = provider(DEFAULT_MAX_ENTRIES);
        baseline(&p);
        assert!(!p.capture(2, Some(&"a".repeat(MAX_ENTRY_BYTES + 1))));
        assert!(p.capture(3, Some(&"b".repeat(MAX_ENTRY_BYTES))));
        assert_eq!(p.search(&query(""), &ctx(50)).unwrap().len(), 1);
    }

    #[test]
    fn unicode_duplicate_moves_to_newest_and_keeps_id_and_pin() {
        let (p, _) = provider(DEFAULT_MAX_ENTRIES);
        baseline(&p);
        assert!(p.capture(2, Some("café ☕")));
        let first = p.search(&query(""), &ctx(50)).unwrap().remove(0);
        let id = first.id.0.clone();
        let pin = action(&p, &first, "pin");
        assert!(matches!(
            p.activate(&first, &pin).unwrap(),
            ActionOutcome::RefreshSearch
        ));
        assert!(p.capture(3, Some("other")));
        assert!(p.capture(4, Some("café ☕")));
        let items = p.search(&query(""), &ctx(50)).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id.0, id, "deduplicated entry must be newest");
        assert_eq!(items[0].subtitle.as_deref(), Some("Pinned"));
        assert_eq!(items.iter().filter(|i| i.id.0 == id).count(), 1);
    }

    #[test]
    fn history_is_bounded_by_max_entries_and_pins_prevent_eviction() {
        let (p, _) = provider(2);
        baseline(&p);
        assert!(p.capture(2, Some("one")));
        assert!(p.capture(3, Some("two")));
        let one = p.search(&query("one"), &ctx(10)).unwrap().remove(0);
        let pin = action(&p, &one, "pin");
        p.activate(&one, &pin).unwrap();
        assert!(p.capture(4, Some("three")));
        let titles: Vec<_> = p
            .search(&query(""), &ctx(10))
            .unwrap()
            .into_iter()
            .map(|i| i.title)
            .collect();
        assert!(titles.contains(&"one".to_string()));
        assert!(titles.contains(&"three".to_string()));
        assert!(!titles.contains(&"two".to_string()));
    }

    #[test]
    fn all_pinned_history_rejects_new_entries() {
        let (p, _) = provider(1);
        baseline(&p);
        assert!(p.capture(2, Some("only")));
        let only = p.search(&query(""), &ctx(10)).unwrap().remove(0);
        let pin = action(&p, &only, "pin");
        p.activate(&only, &pin).unwrap();
        assert!(!p.capture(3, Some("nope")));
        let items = p.search(&query(""), &ctx(10)).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "only");
    }

    #[test]
    fn aggregate_byte_bound_evicts_oldest_unpinned_entry() {
        let (p, _) = provider(MAX_ENTRIES_LIMIT);
        baseline(&p);
        let chunk = "x".repeat(MAX_ENTRY_BYTES - 6);
        let mut change = 2;
        for i in 0..64 {
            let text = format!("{:0>6}{chunk}", i);
            assert!(p.capture(change, Some(&text)));
            change += 1;
        }
        // Exactly MAX_TOTAL_BYTES is retained.
        assert_eq!(p.search(&query(""), &ctx(200)).unwrap().len(), 64);
        let text = format!("{:0>6}{chunk}", 64);
        assert!(p.capture(change, Some(&text)));
        let items = p.search(&query(""), &ctx(200)).unwrap();
        assert_eq!(items.len(), 64, "aggregate bound caps history at 4 MiB");
        assert!(
            !items.iter().any(|i| i.title.starts_with("000000")),
            "oldest entry should have been evicted"
        );
    }

    #[test]
    fn search_matches_mid_text_and_promotes_pinned() {
        let (p, _) = provider(DEFAULT_MAX_ENTRIES);
        baseline(&p);
        assert!(p.capture(2, Some("deploy production cluster")));
        assert!(p.capture(3, Some("grocery list")));
        let grocery = p.search(&query("grocery"), &ctx(10)).unwrap().remove(0);
        let pin = action(&p, &grocery, "pin");
        p.activate(&grocery, &pin).unwrap();
        let items = p.search(&query("list"), &ctx(10)).unwrap();
        assert!(!items.is_empty());
        assert_eq!(items[0].subtitle.as_deref(), Some("Pinned"));
        let items = p.search(&query("production"), &ctx(10)).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "deploy production cluster");
    }

    #[test]
    fn search_obeys_cancellation_and_limit_and_lists_newest_first_when_empty() {
        let (p, _) = provider(DEFAULT_MAX_ENTRIES);
        baseline(&p);
        for (offset, value) in ["one", "two", "three", "four"].iter().enumerate() {
            assert!(p.capture(2 + offset as i64, Some(value)));
        }
        let titles: Vec<_> = p
            .search(&query(""), &ctx(10))
            .unwrap()
            .into_iter()
            .map(|i| i.title)
            .collect();
        assert_eq!(titles, ["four", "three", "two", "one"]);
        assert_eq!(p.search(&query("o"), &ctx(2)).unwrap().len(), 2);
        let cancelled = ctx(10);
        cancelled.cancellation.cancel();
        assert!(p.search(&query("o"), &cancelled).unwrap().is_empty());
    }

    #[test]
    fn history_is_process_local_and_not_restored_by_a_new_provider() {
        let fake = Arc::new(Fake::default());
        let first = ClipboardProvider::new(fake.clone(), DEFAULT_MAX_ENTRIES);
        baseline(&first);
        assert!(first.capture(2, Some("transient")));
        assert_eq!(first.search(&query(""), &ctx(10)).unwrap().len(), 1);
        // A second provider sharing the same platform sees nothing: there is no
        // on-disk or cross-instance store.
        let second = ClipboardProvider::new(fake, DEFAULT_MAX_ENTRIES);
        assert!(second.search(&query(""), &ctx(10)).unwrap().is_empty());
    }

    #[test]
    fn forged_or_foreign_items_are_rejected_by_actions_preview_and_activate() {
        let (p, _) = provider(DEFAULT_MAX_ENTRIES);
        baseline(&p);
        p.capture(2, Some("real"));
        let mut forged = entry("forged");
        forged.payload = json!({"entry": 9999});
        assert!(p.actions(&forged).is_empty());
        assert!(
            p.preview(&forged, &CancellationToken::default())
                .unwrap()
                .is_none()
        );
        assert!(
            p.activate(
                &forged,
                &Action {
                    id: ActionId("copy".into()),
                    title: "Copy".into()
                }
            )
            .is_err()
        );
        let mut non_numeric = entry("forged");
        non_numeric.payload = json!({"entry": "1", "text": "secret"});
        assert!(p.actions(&non_numeric).is_empty());
        let mut foreign = entry("foreign");
        foreign.provider = ProviderId("other".into());
        assert!(p.actions(&foreign).is_empty());
    }

    #[test]
    fn copy_is_the_default_action_and_paste_returns_text_outcome() {
        let (p, fake) = provider(DEFAULT_MAX_ENTRIES);
        baseline(&p);
        p.capture(2, Some("copy me"));
        let item = p.search(&query(""), &ctx(10)).unwrap().remove(0);
        let actions = p.actions(&item);
        assert_eq!(actions[0].id.0, "copy");
        assert!(matches!(
            p.activate(&item, &actions[0]).unwrap(),
            ActionOutcome::Close
        ));
        assert_eq!(fake.copied.lock().unwrap().as_slice(), ["copy me"]);
        let paste = action(&p, &item, "paste");
        assert!(matches!(
            p.activate(&item, &paste).unwrap(),
            ActionOutcome::PasteText(text) if text == "copy me"
        ));
    }

    #[test]
    fn delete_and_clear_return_refresh_search_and_remove_entries() {
        let (p, _) = provider(DEFAULT_MAX_ENTRIES);
        baseline(&p);
        p.capture(2, Some("one"));
        p.capture(3, Some("two"));
        let two = p.search(&query("two"), &ctx(10)).unwrap().remove(0);
        let delete = action(&p, &two, "delete");
        assert!(matches!(
            p.activate(&two, &delete).unwrap(),
            ActionOutcome::RefreshSearch
        ));
        let items = p.search(&query(""), &ctx(10)).unwrap();
        assert_eq!(items.len(), 1);
        let one = items.into_iter().next().unwrap();
        let clear = action(&p, &one, "clear");
        assert!(matches!(
            p.activate(&one, &clear).unwrap(),
            ActionOutcome::RefreshSearch
        ));
        assert!(p.search(&query(""), &ctx(10)).unwrap().is_empty());
    }

    #[test]
    fn pin_toggle_switches_action_label() {
        let (p, _) = provider(DEFAULT_MAX_ENTRIES);
        baseline(&p);
        p.capture(2, Some("toggle"));
        let item = p.search(&query(""), &ctx(10)).unwrap().remove(0);
        let pin = action(&p, &item, "pin");
        p.activate(&item, &pin).unwrap();
        assert!(p.actions(&item).iter().any(|a| a.id.0 == "unpin"));
        let unpin = action(&p, &item, "unpin");
        p.activate(&item, &unpin).unwrap();
        assert!(p.actions(&item).iter().any(|a| a.id.0 == "pin"));
    }

    #[test]
    fn item_payload_never_contains_plaintext() {
        let (p, _) = provider(DEFAULT_MAX_ENTRIES);
        baseline(&p);
        p.capture(2, Some("top secret token"));
        let item = p.search(&query(""), &ctx(10)).unwrap().remove(0);
        let serialized = item.payload.to_string();
        assert!(!serialized.contains("top secret token"));
        assert!(item.payload.get("entry").and_then(|v| v.as_u64()).is_some());
        assert!(item.payload.get("text").is_none());
    }

    #[test]
    fn title_is_a_single_line_excerpt_bounded_to_120_chars() {
        let (p, _) = provider(DEFAULT_MAX_ENTRIES);
        baseline(&p);
        p.capture(2, Some("first line\nsecond line"));
        p.capture(3, Some(&"z".repeat(500)));
        let line = p.search(&query("first"), &ctx(10)).unwrap().remove(0);
        assert_eq!(line.title, "first line");
        let long = p.search(&query("z"), &ctx(10)).unwrap().remove(0);
        assert_eq!(long.title.chars().count(), MAX_TITLE_CHARS);
        assert_eq!(long.title, "z".repeat(MAX_TITLE_CHARS));
    }

    #[test]
    fn new_clamps_configured_history_size() {
        let (p, _) = provider(0);
        baseline(&p);
        assert!(p.capture(2, Some("kept")));
        assert_eq!(p.search(&query(""), &ctx(10)).unwrap().len(), 1);
    }

    #[test]
    fn provider_is_explicit_scope_and_never_records_usage() {
        let (p, _) = provider(DEFAULT_MAX_ENTRIES);
        assert!(p.requires_explicit_scope());
        assert!(!p.records_usage());
    }

    #[test]
    fn coordinator_excludes_clipboard_from_mixed_search_but_includes_scoped() {
        let (p, _) = provider(DEFAULT_MAX_ENTRIES);
        baseline(&p);
        p.capture(2, Some("scoped value"));
        let mut registry = ProviderRegistry::new();
        registry
            .register(
                Arc::new(p),
                ProviderConfig {
                    enabled: true,
                    prefix: Some(":".into()),
                    priority: 10,
                    default_search: true,
                    max_results: 10,
                },
            )
            .unwrap();
        let coordinator = SearchCoordinator::new(
            Arc::new(registry),
            Arc::new(HistoryStore::in_memory().unwrap()),
            50,
        );
        let mixed = coordinator
            .start("scoped value".into())
            .receiver
            .recv_blocking()
            .unwrap();
        assert!(mixed.complete);
        assert!(
            mixed.items.is_empty(),
            "mixed search must not leak clipboard"
        );
        let scoped = coordinator
            .start(": scoped value".into())
            .receiver
            .recv_blocking()
            .unwrap();
        assert_eq!(scoped.items.len(), 1);
        assert_eq!(scoped.items[0].provider.0, ID);
    }
}
