//! End-to-end shared-service tests for the Taildrop extension. A deterministic
//! backend replaces every socket and clipboard read; the real service session,
//! action authorization, input validation, confirmations and details path run.

use launcher_agent::client::Client;
use launcher_agent::core::HistoryStore;
use launcher_agent::protocol::{
    ContentBlock, GetDetailsParams, InvokeActionParams, Presentation, Route,
};
use launcher_agent::service::{Server, Service, ServiceProvider, TaildropServiceProvider};
use launcher_agent::taildrop::{
    BackendSnapshot, SavedFile, TaildropBackend, TaildropProvider, TaildropSettings, Target,
    UploadOutcome, WaitingFile,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

#[derive(Clone, Debug, PartialEq)]
enum Upload {
    File { name: String, bytes: u64 },
    Bytes { name: String, bytes: Vec<u8> },
}

#[derive(Default)]
struct State {
    waiting: Vec<WaitingFile>,
    uploads: Vec<Upload>,
    deleted: Vec<String>,
    saved: Vec<PathBuf>,
    clipboard: Option<String>,
}

struct FakeBackend {
    state: Arc<Mutex<State>>,
    target: Target,
}

impl TaildropBackend for FakeBackend {
    fn snapshot(&self) -> anyhow::Result<BackendSnapshot> {
        Ok(BackendSnapshot {
            targets: vec![self.target.clone()],
            waiting: self.state.lock().unwrap().waiting.clone(),
        })
    }
    fn upload_file(
        &self,
        _target: &Target,
        path: &Path,
        _cancellation: &launcher_agent::core::CancellationToken,
    ) -> anyhow::Result<UploadOutcome> {
        let bytes = std::fs::metadata(path)?.len();
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_owned();
        self.state
            .lock()
            .unwrap()
            .uploads
            .push(Upload::File { name, bytes });
        Ok(UploadOutcome {
            bytes,
            elapsed: Duration::from_secs(1),
        })
    }
    fn upload_bytes(
        &self,
        _target: &Target,
        name: &str,
        bytes: &[u8],
        _cancellation: &launcher_agent::core::CancellationToken,
    ) -> anyhow::Result<UploadOutcome> {
        self.state.lock().unwrap().uploads.push(Upload::Bytes {
            name: name.into(),
            bytes: bytes.to_vec(),
        });
        Ok(UploadOutcome {
            bytes: bytes.len() as u64,
            elapsed: Duration::from_secs(1),
        })
    }
    fn save_waiting(
        &self,
        file: &WaitingFile,
        destination_dir: &Path,
        _cancellation: &launcher_agent::core::CancellationToken,
    ) -> anyhow::Result<SavedFile> {
        std::fs::create_dir_all(destination_dir)?;
        let path = destination_dir.join(&file.name);
        let bytes = format!("saved {}", file.name);
        std::fs::write(&path, bytes.as_bytes())?;
        self.state.lock().unwrap().saved.push(path.clone());
        Ok(SavedFile {
            path,
            bytes: bytes.len() as u64,
        })
    }
    fn delete_waiting(&self, file: &WaitingFile) -> anyhow::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.deleted.push(file.name.clone());
        state
            .waiting
            .retain(|candidate| candidate.name != file.name);
        Ok(())
    }
    fn clipboard_text(&self) -> anyhow::Result<Option<String>> {
        Ok(self.state.lock().unwrap().clipboard.clone())
    }
}

struct Running {
    dir: tempfile::TempDir,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<anyhow::Result<()>>>,
    state: Arc<Mutex<State>>,
    receive_dir: PathBuf,
}

impl Running {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let receive_dir = home.path().join("Downloads");
        let target = Target {
            stable_id: "stable-laptop".into(),
            hostname: "Laptop".into(),
            dns_name: "laptop.tail.ts.net.".into(),
            os: "linux".into(),
            ips: vec!["100.1.2.3".into()],
            peer_api_urls: vec!["http://100.1.2.3:41641".into()],
            relay: "sin".into(),
        };
        let state = Arc::new(Mutex::new(State {
            waiting: vec![WaitingFile {
                name: "note.txt".into(),
                size: 5,
            }],
            clipboard: Some("clipboard body".into()),
            ..State::default()
        }));
        let backend = Arc::new(FakeBackend {
            state: state.clone(),
            target,
        });
        let settings = TaildropSettings {
            socket: home.path().join("tailscaled.sock"),
            refresh: Duration::from_secs(60),
            in_root: true,
            receive_dir: receive_dir.clone(),
            home: home.path().to_path_buf(),
            command_symbol: "arrow.up.arrow.down".into(),
        };
        let provider = TaildropProvider::with_backend(settings.clone(), backend);
        let service: Arc<dyn ServiceProvider> = Arc::new(TaildropServiceProvider::new(provider));
        let service = Service::new(
            vec![(service, settings.provider_config())],
            Arc::new(HistoryStore::in_memory().unwrap()),
        )
        .unwrap();
        let dir = tempfile::Builder::new()
            .prefix("mc-taildrop-")
            .tempdir_in("/tmp")
            .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = dir.path().join("rpc");
        // Keep the home whose receive_dir is used alive via the path; the
        // tempdir for the socket is the only resource dropped on exit.
        std::mem::forget(home);
        let server = Server::bind(&socket, service).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker = Some(thread::spawn(move || server.serve_until(&worker_stop)));
        Self {
            dir,
            stop,
            worker,
            state,
            receive_dir,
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

fn invoke_with(
    snapshot: &launcher_agent::protocol::ViewSnapshot,
    item: &launcher_agent::protocol::ResultItem,
    action_id: &str,
    operation: &str,
    confirmed: bool,
    input: BTreeMap<String, String>,
) -> InvokeActionParams {
    let descriptor = item
        .actions
        .iter()
        .find(|action| action.id == action_id)
        .unwrap_or_else(|| panic!("missing action {action_id}"));
    InvokeActionParams {
        view_id: snapshot.view_id.clone(),
        revision: snapshot.revision.clone(),
        action_ref: descriptor.action_ref.clone(),
        operation_id: operation.into(),
        confirmed,
        input,
    }
}

#[test]
fn taildrop_extension_is_listed_navigable_and_projects_provider_owned_contracts() {
    let running = Running::new();
    let mut client = running.client();

    // 1. The provider descriptor carries the extension identity.
    let providers = client.providers().unwrap();
    let descriptor = providers
        .iter()
        .find(|provider| provider.id == "taildrop")
        .expect("Taildrop is registered");
    assert_eq!(descriptor.name, "Taildrop");
    assert_eq!(descriptor.kind, "taildrop");
    assert!(descriptor.description.contains("Taildrop"));
    assert!(!descriptor.explicit_scope);

    // 2. The home provider menu navigates into its scope.
    let home = client.open_view(Route::Home, "", 20).unwrap();
    let menu = home
        .sections
        .iter()
        .flat_map(|section| &section.items)
        .find(|item| item.id == "taildrop")
        .expect("provider menu row");
    let open = invoke_with(&home, menu, "open", "open-taildrop", false, BTreeMap::new());
    let outcome = client.invoke(&open).unwrap();
    let Some(Presentation::Navigate { route }) = outcome.presentation else {
        panic!("expected provider navigation");
    };
    assert_eq!(
        route,
        Route::Provider {
            provider_id: "taildrop".into()
        }
    );

    // 3. Scoped rows include the inbox file and the available peer. Payloads
    //    stay server-side and never travel in the snapshot.
    let view = client
        .open_view(
            Route::Provider {
                provider_id: "taildrop".into(),
            },
            "",
            20,
        )
        .unwrap();
    let encoded = serde_json::to_string(&view).unwrap();
    assert!(!encoded.contains("payload"));
    assert!(!encoded.contains("peer_api_urls"));
    assert!(!encoded.contains(&running.receive_dir.display().to_string()));
    let items = &view.sections[0].items;
    assert_eq!(items.len(), 2);
    let inbox = items
        .iter()
        .find(|item| item.kind == "taildropFile")
        .unwrap();
    let peer = items
        .iter()
        .find(|item| item.kind == "taildropTarget")
        .unwrap();
    assert_eq!(inbox.title, "note.txt");
    assert!(
        inbox
            .subtitle
            .as_deref()
            .unwrap()
            .contains("Incoming Taildrop")
    );
    assert_eq!(peer.title, "Laptop");
    assert!(peer.subtitle.as_deref().unwrap().contains("100.1.2.3"));

    // 4. The send-file action publishes provider-authored input metadata;
    //    send-clipboard needs none, and delete publishes a confirmation.
    let send_file = peer
        .actions
        .iter()
        .find(|action| action.id == "send-file")
        .unwrap();
    let field = send_file.input.as_ref().expect("send-file asks for a path");
    assert_eq!(field.id, "path");
    assert_eq!(field.kind, "text");
    assert_eq!(field.title, "Send a file to Laptop");
    assert_eq!(field.submit_label, "Send");
    assert!(
        peer.actions
            .iter()
            .find(|action| action.id == "send-clipboard")
            .unwrap()
            .input
            .is_none()
    );
    let delete = inbox
        .actions
        .iter()
        .find(|action| action.id == "delete")
        .unwrap();
    assert!(delete.confirmation.as_deref().unwrap().contains("note.txt"));
    let save = inbox
        .actions
        .iter()
        .find(|action| action.id == "save")
        .unwrap();
    assert!(save.confirmation.is_none());

    // 5. Details are provider-projected metadata without private payloads.
    let peer_details = client
        .get_details(&GetDetailsParams {
            view_id: view.view_id.clone(),
            revision: view.revision.clone(),
            provider_id: "taildrop".into(),
            item_id: peer.id.clone(),
        })
        .unwrap();
    match &peer_details.content[0] {
        ContentBlock::Metadata { entries, .. } => {
            assert!(
                entries
                    .iter()
                    .any(|entry| entry.label == "Device" && entry.value == "Laptop")
            );
            assert!(entries.iter().any(|entry| entry.label == "Tailscale IP"));
        }
        other => panic!("expected metadata, got {other:?}"),
    }
    let inbox_details = client
        .get_details(&GetDetailsParams {
            view_id: view.view_id.clone(),
            revision: view.revision.clone(),
            provider_id: "taildrop".into(),
            item_id: inbox.id.clone(),
        })
        .unwrap();
    match &inbox_details.content[0] {
        ContentBlock::Metadata { entries, .. } => {
            assert!(
                entries
                    .iter()
                    .any(|entry| entry.label == "File" && entry.value == "note.txt")
            );
            assert!(entries.iter().any(|entry| entry.label == "Size"));
        }
        other => panic!("expected metadata, got {other:?}"),
    }

    // 6. Sending a file validates the dialog's value and returns the provider
    //    summary without exposing operations to the frontend.
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), b"file contents").unwrap();
    let mut input = BTreeMap::new();
    input.insert("path".into(), file.path().display().to_string());
    let send = invoke_with(&view, peer, "send-file", "send-file", false, input);
    let outcome = client.invoke(&send).unwrap();
    let Some(Presentation::KeepOpen { message }) = outcome.presentation else {
        panic!("expected a keep-open message");
    };
    assert!(
        message.contains("Sent") && message.contains("Laptop"),
        "{message}"
    );
    assert!(message.contains("MB/s"), "{message}");

    // Clipboard text sends in memory.
    let send = invoke_with(
        &view,
        peer,
        "send-clipboard",
        "send-clipboard",
        false,
        BTreeMap::new(),
    );
    let outcome = client.invoke(&send).unwrap();
    let Some(Presentation::KeepOpen { message }) = outcome.presentation else {
        panic!("expected a keep-open message");
    };
    assert!(message.contains("Sent clipboard-"), "{message}");
    {
        let state = running.state.lock().unwrap();
        assert_eq!(state.uploads.len(), 2);
        assert_eq!(
            state.uploads[0],
            Upload::File {
                name: file
                    .path()
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                bytes: 13
            }
        );
        match &state.uploads[1] {
            Upload::Bytes { name, bytes } => {
                assert!(name.ends_with(".txt"));
                assert_eq!(bytes, b"clipboard body");
            }
            other => panic!("expected clipboard upload, got {other:?}"),
        }
    }

    // Input that an action did not ask for is refused by the provider.
    let mut bad_input = BTreeMap::new();
    bad_input.insert("other".into(), "value".into());
    let send = invoke_with(
        &view,
        peer,
        "send-clipboard",
        "send-clipboard-extra-input",
        false,
        bad_input,
    );
    let error = client.invoke(&send).unwrap_err().to_string();
    assert!(error.contains("does not take input"), "{error}");

    // 7. Save writes into the configured receive directory and keeps the view
    //    alive with a completion message.
    let save = invoke_with(&view, inbox, "save", "save-inbox", false, BTreeMap::new());
    let outcome = client.invoke(&save).unwrap();
    let Some(Presentation::KeepOpen { message }) = outcome.presentation else {
        panic!("expected keep-open");
    };
    assert!(message.contains("Saved note.txt to"), "{message}");
    assert_eq!(
        std::fs::read_to_string(running.receive_dir.join("note.txt")).unwrap(),
        "saved note.txt"
    );

    // 8. Delete requires explicit consent, then refreshes the current view.
    let delete_without_consent = invoke_with(
        &view,
        inbox,
        "delete",
        "delete-inbox-unconfirmed",
        false,
        BTreeMap::new(),
    );
    let error = client
        .invoke(&delete_without_consent)
        .unwrap_err()
        .to_string();
    assert!(error.contains("CONFIRMATION_REQUIRED"), "{error}");
    let delete = invoke_with(
        &view,
        inbox,
        "delete",
        "delete-inbox-confirmed",
        true,
        BTreeMap::new(),
    );
    let outcome = client.invoke(&delete).unwrap();
    let Some(Presentation::SetQuery { query }) = outcome.presentation else {
        panic!("expected a refresh through SetQuery");
    };
    assert_eq!(query, "");
    assert_eq!(*running.state.lock().unwrap().deleted, ["note.txt"]);

    let refreshed = client.query_view(&view.view_id, "").unwrap();
    assert_eq!(refreshed.sections[0].items.len(), 1);
    assert_eq!(refreshed.sections[0].items[0].kind, "taildropTarget");
}

#[test]
fn out_of_root_taildrop_scope_exposes_the_command_and_panel() {
    let home = tempfile::tempdir().unwrap();
    let state = Arc::new(Mutex::new(State::default()));
    let backend = Arc::new(FakeBackend {
        state: state.clone(),
        target: Target {
            stable_id: "stable-laptop".into(),
            hostname: "Laptop".into(),
            dns_name: "laptop.tail.ts.net.".into(),
            os: "linux".into(),
            ips: vec!["100.1.2.3".into()],
            peer_api_urls: vec!["http://100.1.2.3:41641".into()],
            relay: "sin".into(),
        },
    });
    let settings = TaildropSettings {
        socket: home.path().join("tailscaled.sock"),
        refresh: Duration::from_secs(60),
        in_root: false,
        receive_dir: home.path().join("Downloads"),
        home: home.path().to_path_buf(),
        command_symbol: "arrow.up.arrow.down".into(),
    };
    let provider = TaildropProvider::with_backend(settings.clone(), backend);
    let service: Arc<dyn ServiceProvider> = Arc::new(TaildropServiceProvider::new(provider));
    let service = Service::new(
        vec![(service, settings.provider_config())],
        Arc::new(HistoryStore::in_memory().unwrap()),
    )
    .unwrap();
    let dir = tempfile::Builder::new()
        .prefix("mc-taildrop-root-")
        .tempdir_in("/tmp")
        .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let server = Server::bind(dir.path().join("rpc"), service).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = stop.clone();
    let worker = thread::spawn(move || server.serve_until(&worker_stop));
    let mut client = Client::connect(dir.path().join("rpc")).unwrap();
    let providers = client.providers().unwrap();
    assert!(providers.iter().any(|p| p.id == "taildrop"));

    // The command row is searchable and returns the scoped query.
    let home_view = client.open_view(Route::Home, "taildrop", 20).unwrap();
    let command = home_view
        .sections
        .iter()
        .flat_map(|section| &section.items)
        .find(|item| item.provider_id == "taildrop")
        .expect("command row");
    assert_eq!(command.id, "taildrop:files");
    let open = invoke_with(
        &home_view,
        command,
        "open",
        "open-command",
        false,
        BTreeMap::new(),
    );
    let outcome = client.invoke(&open).unwrap();
    let Some(Presentation::SetQuery { query }) = outcome.presentation else {
        panic!("expected scoped query");
    };
    assert_eq!(query, "taildrop:files ");

    let panel = client
        .query_view(&home_view.view_id, "taildrop:files ")
        .unwrap();
    assert_eq!(panel.sections[0].items.len(), 1);
    assert_eq!(panel.sections[0].items[0].title, "Laptop");
    assert_eq!(panel.sections[0].items[0].kind, "taildropTarget");

    stop.store(true, Ordering::Release);
    worker.join().unwrap().unwrap();
}
