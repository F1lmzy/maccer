//! Explicit-scope, RAM-only clipboard adapter. Paste requires a future verified
//! previous-application handoff and is deliberately not authorized here.
use crate::core::{
    Action, ActionOutcome, CancellationToken, Item, Preview, Provider, ProviderId, SearchContext,
    SearchQuery,
};
use crate::macos::clipboard::ClipboardImageFormat;
use crate::protocol::{AssetRef, ContentBlock, Icon};
use crate::providers::clipboard::ClipboardProvider;
use crate::service::{AssetStore, ItemPresentation, ServiceProvider};
use anyhow::{Result, bail};
use std::{collections::VecDeque, sync::Arc};

/// Main-thread backend capture only; frontends never own a second timer.
/// `new` does not inspect the pasteboard. The first tick establishes a baseline.
pub struct ClipboardMonitor {
    provider: Arc<ClipboardProvider>,
    previous: Option<i64>,
    next_poll: std::time::Instant,
}
impl ClipboardMonitor {
    pub fn new(provider: Arc<ClipboardProvider>) -> Self {
        Self {
            provider,
            previous: None,
            next_poll: std::time::Instant::now(),
        }
    }
    pub fn tick(&mut self) {
        self.poll_with(
            std::time::Instant::now(),
            crate::macos::clipboard::snapshot_if_changed,
        );
    }
    fn poll_with(
        &mut self,
        now: std::time::Instant,
        read: impl FnOnce(Option<i64>) -> Result<Option<crate::macos::clipboard::ClipboardSnapshot>>,
    ) {
        if now < self.next_poll {
            return;
        }
        self.next_poll = now + std::time::Duration::from_millis(300);
        // Ignore read errors and forward even rejected changes to advance
        // the baseline without logging or persisting clipboard contents.
        if let Ok(Some(snapshot)) = read(self.previous) {
            self.previous = Some(snapshot.change_count);
            self.provider.capture_snapshot(snapshot);
        }
    }
}

const MAX_CACHED_PREVIEW_ASSETS: usize = 8;

pub struct ClipboardServiceProvider {
    inner: Arc<ClipboardProvider>,
    assets: Option<Arc<AssetStore>>,
    /// Stable asset references per (item, provider revision) keep repeated
    /// details requests from re-registering and re-transferring identical
    /// preview pixels while a view snapshot is still current.
    preview_assets: std::sync::Mutex<VecDeque<(String, String, AssetRef)>>,
}
impl ClipboardServiceProvider {
    pub fn new(inner: Arc<ClipboardProvider>) -> Self {
        Self {
            inner,
            assets: None,
            preview_assets: std::sync::Mutex::new(VecDeque::new()),
        }
    }

    /// Attach the shared lazily fetched preview asset store. Without one, image
    /// details fall back to text and the service advertises no preview assets.
    pub fn with_assets(inner: Arc<ClipboardProvider>, assets: Arc<AssetStore>) -> Self {
        Self {
            inner,
            assets: Some(assets),
            preview_assets: std::sync::Mutex::new(VecDeque::new()),
        }
    }

    fn cached_preview_asset(&self, item_id: &str, revision: &str) -> Option<AssetRef> {
        let mut cached = self
            .preview_assets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let index = cached
            .iter()
            .position(|(id, cached_revision, _)| id == item_id && cached_revision == revision)?;
        let entry = cached.remove(index)?;
        let valid = self
            .assets
            .as_ref()
            .is_some_and(|assets| assets.has_preview_pixels(&entry.2));
        if valid {
            let asset = entry.2.clone();
            cached.push_back(entry);
            Some(asset)
        } else {
            None
        }
    }

    fn cache_preview_asset(&self, item_id: &str, revision: &str, asset: AssetRef) {
        let mut cached = self
            .preview_assets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cached.retain(|(id, _, _)| id != item_id);
        while cached.len() >= MAX_CACHED_PREVIEW_ASSETS {
            cached.pop_front();
        }
        cached.push_back((item_id.to_owned(), revision.to_owned(), asset));
    }
}
impl Provider for ClipboardServiceProvider {
    fn id(&self) -> ProviderId {
        self.inner.id()
    }
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn revision(&self) -> u64 {
        self.inner.revision()
    }
    fn requires_explicit_scope(&self) -> bool {
        true
    }
    fn records_usage(&self) -> bool {
        false
    }
    fn search(&self, query: &SearchQuery, ctx: &SearchContext) -> Result<Vec<Item>> {
        self.inner.search(query, ctx)
    }
    fn actions(&self, item: &Item) -> Vec<Action> {
        self.inner
            .actions(item)
            .into_iter()
            .filter(|action| {
                matches!(
                    action.id.0.as_str(),
                    "copy" | "pin" | "unpin" | "delete" | "clear"
                )
            })
            .collect()
    }
    fn activate(&self, item: &Item, action: &Action) -> Result<ActionOutcome> {
        if !self
            .actions(item)
            .iter()
            .any(|allowed| allowed.id == action.id)
        {
            bail!("clipboard action is unavailable");
        }
        self.inner.activate(item, action)
    }
}
impl ServiceProvider for ClipboardServiceProvider {
    fn description(&self) -> &str {
        "Text and image clipboard history, captured in memory by the backend"
    }
    fn kind(&self) -> &str {
        "clipboard"
    }
    fn presentation(&self, item: &Item) -> ItemPresentation {
        let image = self.inner.image_metadata(item).is_some();
        ItemPresentation {
            kind: "clipboard".into(),
            icon: Some(Icon::Glyph {
                name: if image { "photo" } else { "clipboard" }.into(),
                fallback_text: if image { "▧" } else { "▤" }.into(),
            }),
            content: vec![],
            data: None,
        }
    }
    fn details_available(&self, item: &Item) -> bool {
        self.inner.supports_preview(item)
    }
    fn details(&self, item: &Item) -> Result<Vec<ContentBlock>> {
        let Some(preview) = self.inner.preview(item, &CancellationToken::default())? else {
            return Ok(vec![]);
        };
        match preview {
            Preview::Text { text, .. } => {
                // Bound encoded size, including worst-case JSON escaping of control
                // characters. Keep ample room under the 64 KiB details envelope.
                let mut encoded_bytes = 0;
                let mut end = 0;
                for (offset, ch) in text.char_indices() {
                    let cost = match ch {
                        '"' | '\\' => 2,
                        '\u{0000}'..='\u{001f}' => 6,
                        _ => ch.len_utf8(),
                    };
                    if encoded_bytes + cost > 48 * 1024 {
                        break;
                    }
                    encoded_bytes += cost;
                    end = offset + ch.len_utf8();
                }
                Ok(vec![ContentBlock::Text {
                    text: text[..end].into(),
                    truncated: end < text.len(),
                    fallback_text: "Clipboard text preview".into(),
                }])
            }
            Preview::Pixels {
                bgra,
                width,
                height,
            } => {
                let alt = self
                    .inner
                    .image_metadata(item)
                    .map(|(format, source_width, source_height)| {
                        let label = match format {
                            ClipboardImageFormat::Png => "PNG",
                            ClipboardImageFormat::Tiff => "TIFF",
                        };
                        // Orientation metadata may swap the decoded axes. Report
                        // the source dimensions as they are displayed.
                        let swapped = source_width != source_height
                            && (width > height) != (source_width > source_height);
                        let (display_width, display_height) = if swapped {
                            (source_height, source_width)
                        } else {
                            (source_width, source_height)
                        };
                        format!("{label} image · {display_width} × {display_height}")
                    })
                    .unwrap_or_else(|| item.title.clone());
                let revision = self.inner.revision();
                let revision_text = revision.to_string();
                if let Some(asset) = self.cached_preview_asset(&item.id.0, &revision_text) {
                    return Ok(vec![ContentBlock::Image {
                        asset,
                        alt,
                        fallback_text: "Clipboard image preview".into(),
                    }]);
                }
                let Some(assets) = &self.assets else {
                    return Ok(vec![ContentBlock::Text {
                        text: "Image preview is unavailable in this service.".into(),
                        truncated: false,
                        fallback_text: "Image preview is unavailable in this service.".into(),
                    }]);
                };
                let Ok(asset) = assets.store_preview_pixels(bgra, width, height, revision) else {
                    return Ok(vec![ContentBlock::Text {
                        text: "Image preview is too large for the service panel.".into(),
                        truncated: false,
                        fallback_text: "Image preview is too large for the service panel.".into(),
                    }]);
                };
                self.cache_preview_asset(&item.id.0, &revision_text, asset.clone());
                Ok(vec![ContentBlock::Image {
                    asset,
                    alt,
                    fallback_text: "Clipboard image preview".into(),
                }])
            }
            _ => Ok(vec![]),
        }
    }
}

#[cfg(test)]
mod capture_tests {
    use super::*;
    use crate::macos::clipboard::{ClipboardContent, ClipboardSnapshot};
    use std::time::{Duration, Instant};

    #[test]
    fn capture_baseline_throttle_and_filtered_changes_are_backend_owned() {
        struct Inert;
        impl crate::macos::Platform for Inert {
            fn launch_application(&self, _: &std::path::Path) -> Result<()> {
                unreachable!()
            }
            fn reveal_in_finder(&self, _: &std::path::Path) -> Result<()> {
                unreachable!()
            }
            fn open_url(&self, _: &str) -> Result<()> {
                unreachable!()
            }
            fn copy_text(&self, _: &str) -> Result<()> {
                unreachable!()
            }
        }
        let provider = Arc::new(ClipboardProvider::new(Arc::new(Inert), 20));
        let mut monitor = ClipboardMonitor::new(provider.clone());
        let now = Instant::now();
        monitor.poll_with(now, |previous| {
            assert_eq!(previous, None);
            Ok(Some(ClipboardSnapshot {
                change_count: 10,
                content: Some(ClipboardContent::Text("before launch".into())),
            }))
        });
        assert_eq!(provider.revision(), 0);
        monitor.poll_with(now + Duration::from_millis(100), |_| {
            panic!("poll must be throttled")
        });
        monitor.poll_with(now + Duration::from_millis(300), |previous| {
            assert_eq!(previous, Some(10));
            Ok(Some(ClipboardSnapshot {
                change_count: 11,
                content: Some(ClipboardContent::Text("new owned text".into())),
            }))
        });
        assert_eq!(provider.revision(), 1);
        monitor.poll_with(now + Duration::from_millis(600), |_| {
            Ok(Some(ClipboardSnapshot {
                change_count: 12,
                content: None,
            }))
        });
        assert_eq!(provider.revision(), 1, "filtered data cannot enter history");
        monitor.poll_with(now + Duration::from_millis(900), |_| {
            Err(anyhow::anyhow!("owned read failure"))
        });
        monitor.poll_with(now + Duration::from_millis(1200), |previous| {
            assert_eq!(previous, Some(12));
            Ok(Some(ClipboardSnapshot {
                change_count: 13,
                content: Some(ClipboardContent::Text("recovered".into())),
            }))
        });
        assert_eq!(provider.revision(), 2);
        #[cfg(target_os = "macos")]
        {
            use crate::macos::clipboard::{ClipboardImage, ClipboardImageFormat};
            let bytes = include_bytes!("../../tests/fixtures/rotated.tiff");
            let image = ClipboardImage::from_bytes(ClipboardImageFormat::Tiff, bytes).unwrap();
            monitor.poll_with(now + Duration::from_millis(1500), |previous| {
                assert_eq!(previous, Some(13));
                Ok(Some(ClipboardSnapshot {
                    change_count: 14,
                    content: Some(ClipboardContent::Image(image)),
                }))
            });
            assert_eq!(provider.revision(), 3);
            let rows = provider
                .search(
                    &SearchQuery {
                        raw: ":".into(),
                        text: "".into(),
                    },
                    &SearchContext {
                        generation: 0,
                        cancellation: CancellationToken::default(),
                        limit: 10,
                    },
                )
                .unwrap();
            assert_eq!(rows[0].title, "TIFF Image");
        }
    }
}
