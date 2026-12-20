//! Shared web/clipboard acceptance with owned fixtures and fake desktop effects.
use launcher_agent::client::{Client, RemoteError};
use launcher_agent::core::{HistoryStore, Provider, ProviderConfig};
use launcher_agent::macos::Platform;
#[cfg(target_os = "macos")]
use launcher_agent::macos::clipboard::{
    ClipboardContent, ClipboardImage, ClipboardImageFormat, ClipboardSnapshot, MAX_IMAGE_BYTES,
};
use launcher_agent::protocol::{
    ContentBlock, GetDetailsParams, InvokeActionParams, Presentation, Route, ViewSnapshot,
};
use launcher_agent::providers::clipboard::ClipboardProvider;
use launcher_agent::providers::web::WebProvider;
use launcher_agent::service::{
    AssetStore, ClipboardServiceProvider, NativeIconResolver, Server, Service, ServiceProvider,
    WebServiceProvider,
};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

#[derive(Default)]
struct Desktop(
    Mutex<Vec<String>>,
    #[cfg(target_os = "macos")] Mutex<Vec<ClipboardImage>>,
);
impl Platform for Desktop {
    fn launch_application(&self, _: &Path) -> anyhow::Result<()> {
        panic!("unexpected app launch")
    }
    fn reveal_in_finder(&self, _: &Path) -> anyhow::Result<()> {
        panic!("unexpected reveal")
    }
    fn open_url(&self, url: &str) -> anyhow::Result<()> {
        self.0.lock().unwrap().push(format!("open:{url}"));
        Ok(())
    }
    fn copy_text(&self, text: &str) -> anyhow::Result<()> {
        self.0.lock().unwrap().push(format!("copy:{text}"));
        Ok(())
    }
    #[cfg(target_os = "macos")]
    fn copy_image(&self, image: &ClipboardImage) -> anyhow::Result<()> {
        self.1.lock().unwrap().push(image.clone());
        Ok(())
    }
}
struct Running {
    dir: tempfile::TempDir,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<anyhow::Result<()>>>,
    clipboard: Arc<ClipboardProvider>,
    desktop: Arc<Desktop>,
    history: Arc<HistoryStore>,
}
impl Running {
    fn new(enabled: bool) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let desktop = Arc::new(Desktop::default());
        let clipboard = Arc::new(ClipboardProvider::new(desktop.clone(), 20));
        clipboard.capture(1, Some("pre-launch content"));
        clipboard.capture(2, Some("private entry\nsecond line"));
        let web: Arc<dyn ServiceProvider> = Arc::new(WebServiceProvider::new(
            WebProvider::new(
                desktop.clone(),
                WebProvider::default_engines(),
                "google".into(),
            )
            .unwrap(),
        ));
        let assets = AssetStore::new(Arc::new(NativeIconResolver));
        let clips: Arc<dyn ServiceProvider> = Arc::new(ClipboardServiceProvider::with_assets(
            clipboard.clone(),
            assets.clone(),
        ));
        let config = |prefix: &str| ProviderConfig {
            enabled,
            prefix: Some(prefix.into()),
            default_search: true,
            max_results: 20,
            ..Default::default()
        };
        let history = Arc::new(HistoryStore::in_memory().unwrap());
        let service = Service::with_assets(
            vec![(web, config("?")), (clips, config(":"))],
            history.clone(),
            assets,
        )
        .unwrap();
        let dir = tempfile::Builder::new()
            .prefix("mc-shared-")
            .tempdir_in("/tmp")
            .unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let server = Server::bind(dir.path().join("rpc"), service).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker = Some(thread::spawn(move || server.serve_until(&worker_stop)));
        Self {
            dir,
            stop,
            worker,
            clipboard,
            desktop,
            history,
        }
    }
    fn client(&self) -> Client {
        Client::connect(self.dir.path().join("rpc")).unwrap()
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.worker.take().unwrap().join().unwrap().unwrap();
    }
}
fn params(
    snapshot: &ViewSnapshot,
    provider: &str,
    action: &str,
    operation: &str,
) -> InvokeActionParams {
    let item = snapshot
        .sections
        .iter()
        .flat_map(|s| &s.items)
        .find(|i| i.provider_id == provider)
        .unwrap();
    item_params(snapshot, item, action, operation)
}
fn item_params(
    snapshot: &ViewSnapshot,
    item: &launcher_agent::protocol::ResultItem,
    action: &str,
    operation: &str,
) -> InvokeActionParams {
    let descriptor = item.actions.iter().find(|a| a.id == action).unwrap();
    InvokeActionParams {
        view_id: snapshot.view_id.clone(),
        revision: snapshot.revision.clone(),
        action_ref: descriptor.action_ref.clone(),
        operation_id: operation.into(),
        confirmed: false,
        input: Default::default(),
    }
}
#[test]
fn web_is_shared_encoded_and_deduplicated_without_payloads() {
    let running = Running::new(true);
    let mut client = running.client();
    let providers = client.providers().unwrap();
    assert!(providers.iter().any(|p| p.id == "web"));
    assert!(
        providers
            .iter()
            .any(|p| p.id == "clipboard" && p.explicit_scope)
    );
    let home = client.open_view(Route::Home, "", 20).unwrap();
    assert_eq!(
        home.sections
            .iter()
            .flat_map(|s| &s.items)
            .filter(|i| i.kind == "provider")
            .count(),
        2
    );
    let view = client.query_view(&home.view_id, "café & tea").unwrap();
    let web: Vec<_> = view
        .sections
        .iter()
        .flat_map(|s| &s.items)
        .filter(|i| i.provider_id == "web")
        .collect();
    assert_eq!(web.len(), 2);
    assert_eq!(web[0].title, "Search with Google");
    let encoded = serde_json::to_string(&view).unwrap();
    assert!(!encoded.contains("payload"));
    assert!(!encoded.contains("private entry"));
    let request = params(&view, "web", "search", "search-once");
    client.invoke(&request).unwrap();
    client.invoke(&request).unwrap();
    assert_eq!(
        *running.desktop.0.lock().unwrap(),
        ["open:https://www.google.com/search?q=caf%C3%A9+%26+tea"]
    );
    let mut other = running.client();
    assert!(other.invoke(&request).is_err());
    let next = client.query_view(&home.view_id, "new query").unwrap();
    let mut stale = request;
    stale.operation_id = "stale-web".into();
    assert!(client.invoke(&stale).is_err());
    client
        .invoke(&params(&next, "web", "copy-url", "copy-url"))
        .unwrap();
    assert!(running.desktop.0.lock().unwrap()[1].starts_with("copy:https://www.google.com/"));
}
#[test]
fn clipboard_stays_scoped_and_mutations_refresh_without_paste_or_history() {
    let running = Running::new(true);
    let mut client = running.client();
    let global = client.open_view(Route::Home, "private entry", 20).unwrap();
    assert!(
        !global
            .sections
            .iter()
            .flat_map(|s| &s.items)
            .any(|i| i.provider_id == "clipboard")
    );
    let scoped = client
        .open_view(
            Route::Provider {
                provider_id: "clipboard".into(),
            },
            "private",
            20,
        )
        .unwrap();
    let item = &scoped.sections[0].items[0];
    assert_eq!(item.title, "private entry");
    assert!(!serde_json::to_string(item).unwrap().contains("second line"));
    assert!(!item.actions.iter().any(|a| a.id == "paste"));
    let details = client
        .get_details(&GetDetailsParams {
            view_id: scoped.view_id.clone(),
            revision: scoped.revision.clone(),
            provider_id: "clipboard".into(),
            item_id: item.id.clone(),
        })
        .unwrap();
    assert!(
        matches!(&details.content[0], ContentBlock::Text { text, .. } if text == "private entry\nsecond line")
    );
    let pin = params(&scoped, "clipboard", "pin", "pin-once");
    let outcome = client.invoke(&pin).unwrap();
    client.invoke(&pin).unwrap();
    assert!(
        matches!(outcome.presentation, Some(Presentation::SetQuery { query }) if query == "private")
    );
    let fresh = client.query_view(&scoped.view_id, "private").unwrap();
    assert_eq!(
        fresh.sections[0].items[0].subtitle.as_deref(),
        Some("Pinned")
    );
    client
        .invoke(&params(&fresh, "clipboard", "copy", "copy-entry"))
        .unwrap();
    assert_eq!(
        *running.desktop.0.lock().unwrap(),
        ["copy:private entry\nsecond line"]
    );
    let count = running
        .history
        .stats(
            &launcher_agent::core::ProviderId("clipboard".into()),
            &launcher_agent::core::ItemId(item.id.clone()),
        )
        .unwrap()
        .count;
    assert_eq!(count, 0);
    client
        .invoke(&params(&fresh, "clipboard", "delete", "delete-entry"))
        .unwrap();
    assert!(
        client
            .query_view(&scoped.view_id, "")
            .unwrap()
            .sections
            .is_empty()
    );
    // A second frontend sees the same RAM store, including management changes.
    running.clipboard.capture(3, Some("owned first"));
    running.clipboard.capture(4, Some("owned second"));
    let mut other = running.client();
    let shared = other
        .open_view(
            Route::Provider {
                provider_id: "clipboard".into(),
            },
            "",
            20,
        )
        .unwrap();
    assert_eq!(shared.sections[0].items.len(), 2);
    other
        .invoke(&params(&shared, "clipboard", "pin", "pin-shared"))
        .unwrap();
    let pinned = client.query_view(&scoped.view_id, "").unwrap();
    assert_eq!(
        pinned.sections[0].items[0].subtitle.as_deref(),
        Some("Pinned")
    );
    client
        .invoke(&params(&pinned, "clipboard", "unpin", "unpin-shared"))
        .unwrap();
    let unpinned = other.query_view(&shared.view_id, "").unwrap();
    assert!(
        unpinned.sections[0]
            .items
            .iter()
            .all(|item| item.subtitle.as_deref() != Some("Pinned"))
    );
    let clear = params(&unpinned, "clipboard", "clear", "clear-shared");
    other.invoke(&clear).unwrap();
    // Replaying an accepted Clear cannot erase later captures.
    running.clipboard.capture(5, Some("after clear"));
    other.invoke(&clear).unwrap();
    let after = client.query_view(&scoped.view_id, "").unwrap();
    assert_eq!(after.sections[0].items.len(), 1);
    assert_eq!(after.sections[0].items[0].title, "after clear");
    let paste = launcher_agent::core::Action {
        id: launcher_agent::core::ActionId("paste".into()),
        title: "Paste".into(),
    };
    let core_item = launcher_agent::core::Item {
        id: launcher_agent::core::ItemId("clipboard:0".into()),
        provider: launcher_agent::core::ProviderId("clipboard".into()),
        title: "".into(),
        subtitle: None,
        keywords: vec![],
        icon: None,
        score: 0.,
        payload: serde_json::json!({"entry":0}),
    };
    assert!(
        ClipboardServiceProvider::new(running.clipboard.clone())
            .activate(&core_item, &paste)
            .is_err()
    );
}
#[cfg(target_os = "macos")]
#[test]
fn shared_clipboard_copies_image_and_exposes_only_a_bounded_preview_asset() {
    let running = Running::new(true);
    let format = ClipboardImageFormat::Tiff;
    let bytes = include_bytes!("fixtures/rotated.tiff");
    // Warm ImageIO's process-wide first-call setup outside the socket path.
    // Without a bundled Info.plist, that one-time CoreFoundation lookup scans
    // the test binary's (potentially large) directory and can outlast the
    // client's five-second socket deadline.
    let _ = ClipboardImage::from_bytes(format, bytes)
        .unwrap()
        .preview_pixels(
            launcher_agent::protocol::MAX_PREVIEW_EDGE,
            &launcher_agent::core::CancellationToken::default(),
        )
        .unwrap();
    let capture = |change_count, bytes: &[u8]| {
        running.clipboard.capture_snapshot(ClipboardSnapshot {
            change_count,
            content: ClipboardImage::from_bytes(format, bytes).map(ClipboardContent::Image),
        })
    };
    assert!(capture(3, bytes));
    assert!(running.clipboard.capture(4, Some("intervening text")));
    let revision = running.clipboard.revision();
    assert!(!capture(5, b"not a TIFF"));
    assert!(!capture(6, &vec![0; MAX_IMAGE_BYTES + 1]));
    assert_eq!(running.clipboard.revision(), revision);

    let mut first = running.client();
    let mut second = running.client();
    let home = first.open_view(Route::Home, "TIFF Image", 20).unwrap();
    assert!(
        home.sections
            .iter()
            .flat_map(|section| &section.items)
            .all(|item| item.provider_id != "clipboard")
    );
    let route = Route::Provider {
        provider_id: "clipboard".into(),
    };
    let viewed = first.open_view(route.clone(), "", 20).unwrap();
    let actionable = second.open_view(route, "", 20).unwrap();
    let rows = &viewed.sections[0].items;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].title, "intervening text");
    let row = &rows[1];
    assert_eq!(row.title, "TIFF Image");
    assert_eq!(actionable.sections[0].items[1].id, row.id);
    assert_eq!(
        row.actions
            .iter()
            .map(|action| action.id.as_str())
            .collect::<Vec<_>>(),
        ["copy", "pin", "delete", "clear"]
    );
    assert!(row.data.is_none());
    assert!(row.content.is_empty());
    assert!(row.details_available);
    let details_request = GetDetailsParams {
        view_id: viewed.view_id.clone(),
        revision: viewed.revision.clone(),
        provider_id: "clipboard".into(),
        item_id: row.id.clone(),
    };
    let details = first.get_details(&details_request).unwrap();
    assert!(serde_json::to_vec(&details).unwrap().len() < 4096);
    let ContentBlock::Image {
        asset,
        alt,
        fallback_text,
    } = &details.content[0]
    else {
        panic!("expected a bounded image preview block");
    };
    assert_eq!(alt, "TIFF image · 2 × 1");
    assert_eq!(fallback_text, "Clipboard image preview");
    assert_eq!(asset.representations, ["previewBgra8"]);
    let preview = first.get_asset(asset).expect("preview asset is fetchable");
    assert_eq!(preview.metadata.representation, "previewBgra8");
    assert_eq!((preview.metadata.width, preview.metadata.height), (2, 1));
    assert_eq!(preview.bytes, [255, 0, 0, 255, 0, 0, 255, 255]);
    // Re-selecting the same row while the snapshot is current reuses the same
    // asset reference so the frontend can answer from its pixel cache.
    let again = first.get_details(&details_request).unwrap();
    let ContentBlock::Image { asset: again, .. } = &again.content[0] else {
        panic!("expected image preview again");
    };
    assert_eq!(again.id, asset.id);
    assert_eq!(again.revision, asset.revision);
    assert!(!serde_json::to_string(&viewed).unwrap().contains("255,0,0"));

    // Select the image rather than the newer text row in the second session.
    let copied = second
        .invoke(&item_params(
            &actionable,
            &actionable.sections[0].items[1],
            "copy",
            "copy-tiff",
        ))
        .unwrap();
    assert!(matches!(copied.presentation, Some(Presentation::Close)));
    assert!(running.desktop.0.lock().unwrap().is_empty());
    let images = running.desktop.1.lock().unwrap();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].format(), format);
    assert!(images[0].bytes() == bytes);
    assert_eq!(
        running
            .history
            .stats(
                &launcher_agent::core::ProviderId("clipboard".into()),
                &launcher_agent::core::ItemId(row.id.clone()),
            )
            .unwrap()
            .count,
        0
    );
}

#[test]
fn disabled_shared_providers_are_unavailable() {
    let running = Running::new(false);
    let mut client = running.client();
    assert!(client.providers().unwrap().is_empty());
    assert!(
        client
            .open_view(Route::Home, "private", 20)
            .unwrap()
            .sections
            .is_empty()
    );
    assert!(
        client
            .open_view(
                Route::Provider {
                    provider_id: "clipboard".into()
                },
                "",
                20
            )
            .is_err()
    );
    assert!(running.desktop.0.lock().unwrap().is_empty());
}
#[test]
fn clipboard_escaped_details_remain_within_protocol_bound_and_expire_on_capture() {
    let running = Running::new(true);
    let mut client = running.client();
    let text = "\u{0001}".repeat(launcher_agent::providers::clipboard::MAX_ENTRY_BYTES);
    assert!(running.clipboard.capture(3, Some(&text)));
    let scoped = client
        .open_view(
            Route::Provider {
                provider_id: "clipboard".into(),
            },
            "",
            20,
        )
        .unwrap();
    let item = &scoped.sections[0].items[0];
    let request = GetDetailsParams {
        view_id: scoped.view_id.clone(),
        revision: scoped.revision.clone(),
        provider_id: "clipboard".into(),
        item_id: item.id.clone(),
    };
    let details = client.get_details(&request).unwrap();
    assert!(serde_json::to_vec(&details.content).unwrap().len() <= 64 * 1024);
    assert!(matches!(
        &details.content[0],
        ContentBlock::Text {
            truncated: true,
            ..
        }
    ));
    running.clipboard.capture(4, Some("new capture"));
    let error = client.get_details(&request).unwrap_err();
    assert_eq!(
        error.downcast_ref::<RemoteError>().unwrap().0.data.code,
        "STALE_DETAILS"
    );
}
