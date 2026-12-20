//! Measures clipboard image validation and in-memory preview decoding.
//!
//! ```sh
//! cargo run --release -p launcher --example clipboard_preview_bench -- path/to/image.png
//! RUST_LOG=debug cargo run --release -p launcher --example clipboard_preview_bench
//! ```
//!
//! With no path, a deterministic 2880x1800 RGBA PNG is generated in memory so
//! repeated runs compare the same source on any machine. Direct preview timing
//! bypasses any cache; the final pair shows the provider's cached revisit.
use anyhow::{Context, Result, bail};
use launcher_agent::core::{CancellationToken, Preview, Provider, SearchContext, SearchQuery};
use launcher_agent::macos::Platform;
use launcher_agent::macos::clipboard::{ClipboardContent, ClipboardImage, ClipboardImageFormat};
use launcher_agent::protocol::MAX_PREVIEW_EDGE;
use launcher_agent::providers::clipboard::ClipboardProvider;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

struct Inert;
impl Platform for Inert {
    fn launch_application(&self, _: &Path) -> Result<()> {
        unreachable!()
    }
    fn reveal_in_finder(&self, _: &Path) -> Result<()> {
        unreachable!()
    }
    fn open_url(&self, _: &str) -> Result<()> {
        unreachable!()
    }
    fn copy_text(&self, _: &str) -> Result<()> {
        unreachable!()
    }
}

fn generated_png() -> Result<Vec<u8>> {
    use image::{ImageEncoder, codecs::png::PngEncoder};
    let (width, height) = (2880u32, 1800u32);
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            let r = ((x * 255) / width) as u8;
            let g = ((y * 255) / height) as u8;
            let b = ((x ^ y) & 0xff) as u8;
            let a = if (x / 120 + y / 120) % 5 == 0 {
                128
            } else {
                255
            };
            pixels.extend_from_slice(&[r, g, b, a]);
        }
    }
    let mut png = Vec::new();
    PngEncoder::new(&mut png).write_image(
        &pixels,
        width,
        height,
        image::ExtendedColorType::Rgba8,
    )?;
    Ok(png)
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();
    let (bytes, format) = match std::env::args_os().nth(1).map(PathBuf::from) {
        Some(path) => {
            let format = match path
                .extension()
                .and_then(|extension| extension.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("png") => ClipboardImageFormat::Png,
                Some("tif" | "tiff") => ClipboardImageFormat::Tiff,
                other => bail!("expected .png or .tif/.tiff, got {other:?}"),
            };
            (
                std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?,
                format,
            )
        }
        None => (generated_png()?, ClipboardImageFormat::Png),
    };
    let token = CancellationToken::default();
    let started = Instant::now();
    let image = ClipboardImage::from_bytes(format, &bytes).context("validating clipboard image")?;
    println!(
        "validated {format:?} {}x{} from {} bytes in {:.2} ms",
        image.width(),
        image.height(),
        bytes.len(),
        started.elapsed().as_secs_f64() * 1000.
    );

    for attempt in 1..=6 {
        let started = Instant::now();
        let (bgra, width, height) = image.preview_pixels(MAX_PREVIEW_EDGE, &token)?;
        println!(
            "decode attempt {attempt}: {:.2} ms, raw BGRA {width}x{height} ({} bytes)",
            started.elapsed().as_secs_f64() * 1000.,
            bgra.len()
        );
    }

    // Provider path: the first selection decodes and caches; a revisit copies
    // the cached pixels instead of calling ImageIO again.
    let provider = Arc::new(ClipboardProvider::new(Arc::new(Inert), 8));
    provider.capture_snapshot(launcher_agent::macos::clipboard::ClipboardSnapshot {
        change_count: 1,
        content: None,
    });
    provider.capture_snapshot(launcher_agent::macos::clipboard::ClipboardSnapshot {
        change_count: 2,
        content: Some(ClipboardContent::Image(image)),
    });
    let rows = provider.search(
        &SearchQuery {
            raw: ":".into(),
            text: String::new(),
        },
        &SearchContext {
            generation: 1,
            cancellation: CancellationToken::default(),
            limit: 8,
        },
    )?;
    let row = rows.first().context("no clipboard image row")?;
    for attempt in 1..=3 {
        let started = Instant::now();
        let Some(Preview::Pixels {
            bgra,
            width,
            height,
        }) = provider.preview(row, &token)?
        else {
            bail!("expected an image preview");
        };
        println!(
            "provider selection {attempt}: {:.2} ms, raw BGRA {width}x{height} ({} bytes)",
            started.elapsed().as_secs_f64() * 1000.,
            bgra.len()
        );
    }

    // Show that live capture prewarming hides the cold decode from selection.
    let image_for_prewarm =
        ClipboardImage::from_bytes(format, &bytes).context("validating clipboard image")?;
    let prewarmed = Arc::new(ClipboardProvider::new(Arc::new(Inert), 8).with_preview_prewarm(true));
    let capture_started = Instant::now();
    prewarmed.capture_snapshot(launcher_agent::macos::clipboard::ClipboardSnapshot {
        change_count: 1,
        content: None,
    });
    prewarmed.capture_snapshot(launcher_agent::macos::clipboard::ClipboardSnapshot {
        change_count: 2,
        content: Some(ClipboardContent::Image(image_for_prewarm)),
    });
    let rows = prewarmed.search(
        &SearchQuery {
            raw: ":".into(),
            text: String::new(),
        },
        &SearchContext {
            generation: 1,
            cancellation: CancellationToken::default(),
            limit: 8,
        },
    )?;
    let row = rows.first().context("no prewarmed clipboard row")?;
    while !prewarmed.preview_ready(row) {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let ready_ms = capture_started.elapsed().as_secs_f64() * 1000.;
    let started = Instant::now();
    let Some(Preview::Pixels {
        bgra,
        width,
        height,
    }) = prewarmed.preview(row, &token)?
    else {
        bail!("expected a prewarmed image preview");
    };
    println!(
        "prewarmed selection: {:.2} ms after capture+decode in {ready_ms:.2} ms, raw BGRA {width}x{height} ({} bytes)",
        started.elapsed().as_secs_f64() * 1000.,
        bgra.len()
    );
    Ok(())
}
