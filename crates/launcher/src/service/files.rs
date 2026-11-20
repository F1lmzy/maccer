//! File search in the shared service. The embedded and service backends use
//! the same `FileProvider` and fsearch index; this adapter projects file rows,
//! actions and bounded previews through the provider-neutral protocol.
use crate::core::{
    Action, ActionOutcome, CancellationToken, Item, Preview, Provider, ProviderId, SearchContext,
    SearchQuery,
};
use crate::protocol::{ContentBlock, Icon};
use crate::providers::files::FileProvider;
use crate::service::{AssetStore, ItemPresentation, ServiceProvider};
use anyhow::{Result, bail};
use std::{path::Path, sync::Arc};

pub struct FilesServiceProvider {
    inner: FileProvider,
    assets: Arc<AssetStore>,
}
impl FilesServiceProvider {
    pub fn new(inner: FileProvider, assets: Arc<AssetStore>) -> Self {
        Self { inner, assets }
    }

    fn image_block(
        &self,
        bgra: Vec<u8>,
        width: u32,
        height: u32,
        item: &Item,
    ) -> Vec<ContentBlock> {
        let Ok(asset) =
            self.assets
                .store_preview_pixels(bgra, width, height, self.inner.revision())
        else {
            return vec![fallback("Preview is too large for the service panel.")];
        };
        vec![ContentBlock::Image {
            asset,
            alt: item.title.clone(),
            fallback_text: format!("Preview of {}", item.title),
        }]
    }
}

impl Provider for FilesServiceProvider {
    fn id(&self) -> ProviderId {
        self.inner.id()
    }
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn revision(&self) -> u64 {
        self.inner.revision()
    }
    fn pre_ranked(&self) -> bool {
        self.inner.pre_ranked()
    }
    fn status(&self) -> Option<String> {
        self.inner.status()
    }
    fn requires_explicit_scope(&self) -> bool {
        self.inner.requires_explicit_scope()
    }
    fn records_usage(&self) -> bool {
        self.inner.records_usage()
    }
    fn supports_preview(&self, item: &Item) -> bool {
        self.inner.supports_preview(item)
    }
    fn preview_revision(&self, item: &Item) -> u64 {
        self.inner.preview_revision(item)
    }
    fn preview(&self, item: &Item, cancellation: &CancellationToken) -> Result<Option<Preview>> {
        self.inner.preview(item, cancellation)
    }
    fn search(&self, query: &SearchQuery, context: &SearchContext) -> Result<Vec<Item>> {
        self.inner.search(query, context)
    }
    fn actions(&self, item: &Item) -> Vec<Action> {
        self.inner.actions(item)
    }
    fn activate(&self, item: &Item, action: &Action) -> Result<ActionOutcome> {
        self.inner.activate(item, action)
    }
    fn activate_with_cancellation(
        &self,
        item: &Item,
        action: &Action,
        cancellation: &CancellationToken,
    ) -> Result<ActionOutcome> {
        self.inner
            .activate_with_cancellation(item, action, cancellation)
    }
}

impl ServiceProvider for FilesServiceProvider {
    fn description(&self) -> &str {
        "Search files and folders with fsearch"
    }
    fn kind(&self) -> &str {
        "files"
    }
    fn presentation(&self, item: &Item) -> ItemPresentation {
        let directory = item.title.ends_with('/');
        ItemPresentation {
            kind: if directory { "directory" } else { "file" }.into(),
            icon: Some(Icon::Glyph {
                name: if directory { "folder" } else { "file" }.into(),
                fallback_text: if directory { "▸" } else { "▤" }.into(),
            }),
            content: vec![],
            data: None,
        }
    }
    fn details_available(&self, item: &Item) -> bool {
        self.inner.supports_preview(item)
    }
    fn details(&self, item: &Item) -> Result<Vec<ContentBlock>> {
        // Images are registered as lazy preview assets: details must return
        // promptly and the service decodes them only when the frontend asks.
        if let Some(path) = item.payload.get("path").and_then(|value| value.as_str()) {
            let path = Path::new(path);
            if is_image(path) {
                if self.inner.preview_disabled(path) {
                    return Ok(vec![fallback("Preview disabled for this directory")]);
                }
                let asset = self.assets.reference_preview(path, self.inner.revision());
                return Ok(vec![ContentBlock::Image {
                    asset,
                    alt: item.title.clone(),
                    fallback_text: format!("Preview of {}", item.title),
                }]);
            }
        }
        let preview = match self.inner.preview(item, &CancellationToken::default()) {
            Ok(preview) => preview,
            Err(error) => {
                tracing::debug!(%error, path = %item.title, "file preview unavailable");
                return Ok(vec![fallback("Preview unavailable. Use Quick Look.")]);
            }
        };
        Ok(match preview {
            Some(Preview::Text { text, truncated }) => vec![text_block(text, truncated)],
            Some(Preview::Info(text)) => vec![text_block(text, false)],
            Some(Preview::Pixels {
                bgra,
                width,
                height,
            }) => self.image_block(bgra, width, height, item),
            Some(Preview::Image { png }) => match png_pixels(&png) {
                Ok((bgra, width, height)) => self.image_block(bgra, width, height, item),
                Err(_) => vec![fallback("Preview unavailable. Use Quick Look.")],
            },
            None => vec![],
        })
    }
}

fn fallback(text: &str) -> ContentBlock {
    ContentBlock::Text {
        text: text.into(),
        truncated: false,
        fallback_text: text.into(),
    }
}

fn text_block(text: String, already_truncated: bool) -> ContentBlock {
    // Keep the JSON worst case under the service's 64 KiB details envelope.
    let mut encoded = 0;
    let mut end = 0;
    for (offset, ch) in text.char_indices() {
        let cost = match ch {
            '"' | '\\' => 2,
            '\u{0000}'..='\u{001f}' => 6,
            _ => ch.len_utf8(),
        };
        if encoded + cost > 48 * 1024 {
            break;
        }
        encoded += cost;
        end = offset + ch.len_utf8();
    }
    ContentBlock::Text {
        text: text[..end].into(),
        truncated: already_truncated || end < text.len(),
        fallback_text: "File preview".into(),
    }
}

fn is_image(path: &Path) -> bool {
    matches!(
        path.extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
            .as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "tiff" | "tif" | "heic" | "bmp" | "avif"
    )
}

fn png_pixels(png: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)?;
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        bail!("preview image has no pixels");
    }
    let mut bgra = Vec::with_capacity(rgba.as_raw().len());
    for pixel in rgba.pixels() {
        let [red, green, blue, alpha] = pixel.0;
        bgra.extend_from_slice(&[blue, green, red, alpha]);
    }
    Ok((bgra, width, height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{CancellationToken, SearchContext, SearchQuery};
    use crate::macos::Platform;
    use crate::macos::spotlight::FileSearch;
    use crate::service::NativeIconResolver;
    use std::path::{Path, PathBuf};

    struct Return(PathBuf);
    impl FileSearch for Return {
        fn is_indexed(&self) -> bool {
            true
        }
        fn pre_ranked(&self) -> bool {
            true
        }
        fn hit_score(&self, _: &Path) -> Option<f64> {
            Some(42.0)
        }
        fn search(
            &self,
            _: &str,
            _: Option<&Path>,
            _: &CancellationToken,
            _: usize,
        ) -> Result<Vec<PathBuf>> {
            Ok(vec![self.0.clone()])
        }
    }
    struct Desktop;
    impl Platform for Desktop {
        fn launch_application(&self, _: &Path) -> Result<()> {
            Ok(())
        }
        fn reveal_in_finder(&self, _: &Path) -> Result<()> {
            Ok(())
        }
        fn open_url(&self, _: &str) -> Result<()> {
            Ok(())
        }
        fn copy_text(&self, _: &str) -> Result<()> {
            Ok(())
        }
    }
    fn provider(path: &Path, home: &Path) -> FilesServiceProvider {
        let inner = FileProvider::new(
            Arc::new(Return(path.to_path_buf())),
            Arc::new(Desktop),
            home.to_path_buf(),
        );
        FilesServiceProvider::new(inner, AssetStore::new(Arc::new(NativeIconResolver)))
    }
    fn item(provider: &FilesServiceProvider) -> Item {
        provider
            .search(
                &SearchQuery {
                    raw: "report".into(),
                    text: "report".into(),
                },
                &SearchContext {
                    generation: 1,
                    cancellation: CancellationToken::default(),
                    limit: 10,
                },
            )
            .unwrap()
            .remove(0)
    }

    #[test]
    fn text_preview_is_projected_without_frontend_file_access() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("report.txt");
        std::fs::write(&file, "hello from a file").unwrap();
        let p = provider(&file, dir.path());
        let item = item(&p);
        assert_eq!(p.presentation(&item).kind, "file");
        assert!(p.details_available(&item));
        let details = p.details(&item).unwrap();
        let ContentBlock::Text { text, .. } = &details[0] else {
            panic!("expected text");
        };
        assert!(text.contains("hello from a file"));
    }

    #[test]
    fn image_preview_becomes_a_service_asset() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("report.png");
        image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]))
            .save(&file)
            .unwrap();
        let p = provider(&file, dir.path());
        let item = item(&p);
        let details = p.details(&item).unwrap();
        let ContentBlock::Image { asset, .. } = &details[0] else {
            panic!("expected image, got {details:?}");
        };
        assert_eq!(asset.representations, ["previewBgra8"]);
        assert_eq!(asset.revision, p.inner.revision().to_string());
    }

    #[test]
    fn provider_pixels_become_fetchable_preview_assets() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("report.txt");
        std::fs::write(&file, "x").unwrap();
        let p = provider(&file, dir.path());
        let bgra = vec![0u8, 0, 255, 255, 255, 0, 0, 255];
        let asset = p
            .assets
            .store_preview_pixels(bgra.clone(), 2, 1, 7)
            .unwrap();
        let (metadata, bytes) = p
            .assets
            .get(&asset.id, &asset.revision, "previewBgra8")
            .unwrap();
        assert_eq!((metadata.width, metadata.height), (2, 1));
        assert_eq!(bytes, bgra);
    }

    #[test]
    fn ignored_previews_are_honored_before_image_assets_are_registered() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = root.join("report.png");
        image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 2, 3, 255]))
            .save(&file)
            .unwrap();
        let inner = FileProvider::new(
            Arc::new(Return(file.clone())),
            Arc::new(Desktop),
            root.clone(),
        )
        .with_ignored_previews(vec![root]);
        let p = FilesServiceProvider::new(inner, AssetStore::new(Arc::new(NativeIconResolver)));
        let item = item(&p);
        let details = p.details(&item).unwrap();
        let ContentBlock::Text { text, .. } = &details[0] else {
            panic!("expected disabled-preview text");
        };
        assert!(text.contains("disabled"));
    }

    #[test]
    fn directory_rows_are_named_as_directories() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Reports");
        std::fs::create_dir(&folder).unwrap();
        let p = provider(&folder, dir.path());
        let item = item(&p);
        assert_eq!(p.presentation(&item).kind, "directory");
        assert_eq!(item.title, "Reports/");
    }
}
