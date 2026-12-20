//! Native smoke check for the embedded clipboard image preview.
//!
//! ```sh
//! cargo run -p launcher --example clipboard_preview_smoke -- /path/to/image.png
//! ```
//!
//! Seeds a clipboard history with the supplied PNG/TIFF, opens the launcher,
//! types `:` through GPUI's key path, lets the preview worker prepare pixels,
//! and keeps the window visible briefly so it can be captured or inspected.
use anyhow::{Context, Result};
use gpui::{Application, Keystroke, Timer};
use launcher_agent::core::{HistoryStore, ProviderConfig, ProviderRegistry, SearchCoordinator};
use launcher_agent::macos::Platform;
use launcher_agent::macos::clipboard::{
    ClipboardContent, ClipboardImage, ClipboardImageFormat, ClipboardSnapshot,
};
use launcher_agent::providers::clipboard::ClipboardProvider;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

struct Inert;
impl Platform for Inert {
    fn launch_application(&self, _: &Path) -> Result<()> {
        anyhow::bail!("unexpected app launch")
    }
    fn reveal_in_finder(&self, _: &Path) -> Result<()> {
        anyhow::bail!("unexpected reveal")
    }
    fn open_url(&self, _: &str) -> Result<()> {
        anyhow::bail!("unexpected open")
    }
    fn copy_text(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();
    let mut args = std::env::args().skip(1);
    let mut image_path = None;
    let mut service_socket = None;
    let mut seconds = 6u64;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--seconds" => {
                seconds = args
                    .next()
                    .context("--seconds requires a number")?
                    .parse()
                    .context("--seconds must be a number")?;
            }
            "--service-socket" => {
                service_socket = Some(PathBuf::from(
                    args.next().context("--service-socket requires a path")?,
                ));
            }
            other => image_path = Some(PathBuf::from(other)),
        }
    }
    let label = if let Some(socket) = &service_socket {
        (format!("service:{}", socket.display()), None)
    } else {
        let path = image_path
            .as_ref()
            .context("usage: clipboard_preview_smoke IMAGE.png|IMAGE.tif [--seconds N] [--service-socket PATH]")?;
        let format = match path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("png") => ClipboardImageFormat::Png,
            Some("tif" | "tiff") => ClipboardImageFormat::Tiff,
            other => anyhow::bail!("expected .png or .tif/.tiff, got {other:?}"),
        };
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let image =
            ClipboardImage::from_bytes(format, &bytes).context("validating fixture image")?;
        let provider =
            Arc::new(ClipboardProvider::new(Arc::new(Inert), 8).with_preview_prewarm(true));
        provider.capture_snapshot(ClipboardSnapshot {
            change_count: 1,
            content: None,
        });
        provider.capture_snapshot(ClipboardSnapshot {
            change_count: 2,
            content: Some(ClipboardContent::Image(image)),
        });
        (path.display().to_string(), Some(provider))
    };
    let (label, provider) = label;
    let (coordinator, history) = if let Some(provider) = provider {
        let mut registry = ProviderRegistry::new();
        registry.register(
            provider,
            ProviderConfig {
                prefix: Some(":".into()),
                default_search: false,
                max_results: 8,
                ..Default::default()
            },
        )?;
        let history = Arc::new(HistoryStore::in_memory()?);
        let coordinator = Arc::new(SearchCoordinator::new(
            Arc::new(registry),
            history.clone(),
            8,
        ));
        (Some(coordinator), Some(history))
    } else {
        (None, None)
    };
    let watchdog = seconds + 6;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(watchdog));
        eprintln!("clipboard preview smoke timed out");
        std::process::exit(2);
    });
    Application::new().run(move |cx| {
        let options = launcher_agent::ui::LauncherOptions {
            width: 750.,
            max_results: 8,
            ..Default::default()
        };
        let window = match service_socket {
            Some(socket) => launcher_agent::ui::open_service_launcher(&socket, options, cx)
                .expect("open service launcher window"),
            None => launcher_agent::ui::open_launcher(
                coordinator.expect("embedded coordinator"),
                history.expect("embedded history"),
                options,
                cx,
            )
            .expect("open launcher window"),
        };
        window
            .update(cx, |launcher, window, cx| launcher.show(window, cx))
            .expect("show launcher");
        eprintln!(
            "clipboard preview smoke pid={} source={label}",
            std::process::id()
        );
        cx.spawn(async move |cx| {
            // Let the initial home query settle before typing the clipboard scope.
            Timer::after(Duration::from_millis(700)).await;
            cx.update(|cx| {
                window
                    .update(cx, |_, window, cx| {
                        window.dispatch_keystroke(Keystroke::parse(":").unwrap(), cx);
                    })
                    .unwrap()
            })
            .unwrap();
            Timer::after(Duration::from_secs(seconds)).await;
            cx.update(|cx| cx.quit()).unwrap();
        })
        .detach();
    });
    Ok(())
}
