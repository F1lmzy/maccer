//! Pins the clipboard preview handoff: a cold selection pays one bounded
//! ImageIO decode, while cached revisits and live capture prewarming are
//! copies. The generated 640x360 PNG keeps the measurement self-contained
//! while staying fast to validate in an unoptimized test build.
#![cfg(target_os = "macos")]

use launcher_agent::core::{CancellationToken, Preview, Provider, SearchContext, SearchQuery};
use launcher_agent::macos::Platform;
use launcher_agent::macos::clipboard::{
    ClipboardContent, ClipboardImage, ClipboardImageFormat, ClipboardSnapshot,
};
use launcher_agent::protocol::MAX_PREVIEW_EDGE;
use launcher_agent::providers::clipboard::ClipboardProvider;
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

struct Inert;
impl Platform for Inert {
    fn launch_application(&self, _: &Path) -> anyhow::Result<()> {
        unreachable!()
    }
    fn reveal_in_finder(&self, _: &Path) -> anyhow::Result<()> {
        unreachable!()
    }
    fn open_url(&self, _: &str) -> anyhow::Result<()> {
        unreachable!()
    }
    fn copy_text(&self, _: &str) -> anyhow::Result<()> {
        unreachable!()
    }
}

fn generated_png() -> Vec<u8> {
    use image::{
        ImageEncoder,
        codecs::png::{CompressionType, FilterType, PngEncoder},
    };
    let (width, height) = (640u32, 360u32);
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    for (x, y, pixel) in pixels
        .chunks_exact_mut(4)
        .enumerate()
        .map(|(index, pixel)| ((index as u32) % width, (index as u32) / width, pixel))
    {
        pixel[0] = ((x * 255) / width) as u8;
        pixel[1] = ((y * 255) / height) as u8;
        pixel[2] = ((x ^ y) & 0xff) as u8;
        pixel[3] = if (x / 80 + y / 80) % 7 == 0 { 128 } else { 255 };
    }
    let mut png = Vec::new();
    PngEncoder::new_with_quality(
        &mut png,
        CompressionType::Uncompressed,
        FilterType::NoFilter,
    )
    .write_image(&pixels, width, height, image::ExtendedColorType::Rgba8)
    .unwrap();
    png
}

fn image() -> ClipboardImage {
    let png = generated_png();
    ClipboardImage::from_bytes(ClipboardImageFormat::Png, &png).expect("fixture validates")
}

fn row_for(provider: &ClipboardProvider) -> launcher_agent::core::Item {
    provider
        .search(
            &SearchQuery {
                raw: ":".into(),
                text: String::new(),
            },
            &SearchContext {
                generation: 1,
                cancellation: CancellationToken::default(),
                limit: 8,
            },
        )
        .unwrap()
        .into_iter()
        .next()
        .expect("clipboard row")
}

fn assert_pixels(preview: Option<Preview>) -> Vec<u8> {
    let Some(Preview::Pixels {
        bgra,
        width,
        height,
    }) = preview
    else {
        panic!("expected bounded BGRA preview pixels");
    };
    assert!(width > 0 && height > 0);
    assert!(width <= MAX_PREVIEW_EDGE && height <= MAX_PREVIEW_EDGE);
    assert_eq!(bgra.len(), width as usize * height as usize * 4);
    bgra
}

#[test]
fn clipboard_preview_cold_decode_is_cached_prewarmed_and_bounded() {
    let image = image();
    let token = CancellationToken::default();
    let mut cold_best = f64::MAX;
    for _ in 0..3 {
        let started = Instant::now();
        let (bgra, width, height) = image.preview_pixels(MAX_PREVIEW_EDGE, &token).unwrap();
        assert!(width > 0 && height > 0);
        assert!(width <= MAX_PREVIEW_EDGE && height <= MAX_PREVIEW_EDGE);
        assert_eq!(bgra.len(), width as usize * height as usize * 4);
        cold_best = cold_best.min(started.elapsed().as_secs_f64() * 1000.);
    }

    // On-demand provider path: first selection decodes, every revisit copies
    // the cached bounded pixels instead of returning to ImageIO.
    let provider = Arc::new(ClipboardProvider::new(Arc::new(Inert), 8));
    provider.capture_snapshot(ClipboardSnapshot {
        change_count: 1,
        content: None,
    });
    provider.capture_snapshot(ClipboardSnapshot {
        change_count: 2,
        content: Some(ClipboardContent::Image(image.clone())),
    });
    let row = row_for(&provider);
    let started = Instant::now();
    let first = assert_pixels(provider.preview(&row, &token).unwrap());
    let provider_cold = started.elapsed().as_secs_f64() * 1000.;
    let mut warm_best = f64::MAX;
    for _ in 0..20 {
        let started = Instant::now();
        let again = assert_pixels(provider.preview(&row, &token).unwrap());
        assert!(again == first);
        warm_best = warm_best.min(started.elapsed().as_secs_f64() * 1000.);
    }

    // Live capture prewarms off the selection path. The first preview after
    // the cache is ready is the same copy hit, even though the provider never
    // decoded during `search`.
    let prewarmed = Arc::new(ClipboardProvider::new(Arc::new(Inert), 8).with_preview_prewarm(true));
    prewarmed.capture_snapshot(ClipboardSnapshot {
        change_count: 1,
        content: None,
    });
    prewarmed.capture_snapshot(ClipboardSnapshot {
        change_count: 2,
        content: Some(ClipboardContent::Image(image)),
    });
    let row = row_for(&prewarmed);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !prewarmed.preview_ready(&row) {
        assert!(
            Instant::now() < deadline,
            "capture-time prewarm did not finish within 5 s"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let select_started = Instant::now();
    let warmed = assert_pixels(prewarmed.preview(&row, &token).unwrap());
    let select_ms = select_started.elapsed().as_secs_f64() * 1000.;
    assert_eq!(warmed, first);
    println!(
        "clipboard preview: cold direct {cold_best:.2} ms, provider cold {provider_cold:.2} ms, warm cache {warm_best:.3} ms, warmed selection {select_ms:.3} ms"
    );
    assert!(
        warm_best * 4. < cold_best.max(provider_cold),
        "cached preview must be far cheaper than decoding: warm={warm_best:.3} ms cold={cold_best:.2}/{provider_cold:.2} ms"
    );
    assert!(
        select_ms * 4. < cold_best.max(provider_cold),
        "prewarmed selection must be far cheaper than decoding: select={select_ms:.3} ms cold={cold_best:.2}/{provider_cold:.2} ms"
    );
}
