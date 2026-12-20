//! The maccer `taildrop` extension provider.
//!
//! Rows are published from a short-lived cached snapshot of the Tailscale local
//! API. Search never spawns a process, and only a stale cache performs the
//! bounded Unix-socket reads. The same provider runs embedded, in the shared
//! service, and in the C ABI agent; `service::TaildropServiceProvider` adds the
//! provider-owned input field, confirmation and details that protocol
//! frontends render.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use nucleo_matcher::{
    Config as MatcherConfig, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};
use serde_json::{Value, json};

use crate::config::Config;
use crate::core::{
    Action, ActionId, ActionOutcome, CancellationToken, IconDescriptor, Item, ItemId, Provider,
    ProviderConfig, ProviderId, SearchContext, SearchQuery,
};
use crate::protocol::{ACTION_INPUT_TEXT, ActionInput};

use super::model::{
    COMMAND_DESCRIPTION, COMMAND_ID, COMMAND_PREFIX, DELETE_FILE, OPEN_COMMAND, PROVIDER_ID,
    SAVE_FILE, SEND_CLIPBOARD, SEND_FILE, SEND_PATH_FIELD, Target, WaitingFile, expand_path,
    format_bytes, safe_filename, sent_message,
};
use super::transport::{BackendSnapshot, TaildropBackend};

const PRIORITY: i32 = 0;
const MAX_RESULTS: usize = 50;

#[derive(Clone, Debug)]
pub struct TaildropSettings {
    pub socket: PathBuf,
    pub refresh: Duration,
    pub in_root: bool,
    pub receive_dir: PathBuf,
    pub home: PathBuf,
    pub command_symbol: String,
}

impl TaildropSettings {
    pub fn from_config(config: &Config, home: Option<PathBuf>) -> Result<Self> {
        let home = match home {
            Some(home) => home,
            None => dirs::home_dir().context("finding home directory for Taildrop")?,
        };
        let taildrop = &config.extensions.taildrop;
        Ok(Self {
            socket: taildrop.socket_path(&home)?,
            refresh: Duration::from_secs_f64(taildrop.clamped_refresh()),
            in_root: taildrop.in_root,
            receive_dir: taildrop.receive_dir_path(&home)?,
            home,
            command_symbol: config
                .commands
                .symbols
                .get(COMMAND_ID)
                .cloned()
                .unwrap_or_else(|| super::model::COMMAND_SYMBOL.into()),
        })
    }

    pub fn provider_config(&self) -> ProviderConfig {
        ProviderConfig {
            enabled: true,
            prefix: (!self.in_root).then(|| COMMAND_PREFIX.to_owned()),
            priority: PRIORITY,
            default_search: true,
            max_results: MAX_RESULTS,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Cache {
    targets: Vec<Target>,
    waiting: Vec<WaitingFile>,
    error: Option<String>,
    loaded_at: Option<Instant>,
    revision: u64,
}

#[derive(Clone, Debug)]
pub struct TaildropSnapshot {
    pub targets: Vec<Target>,
    pub waiting: Vec<WaitingFile>,
    pub error: Option<String>,
}

struct Inner {
    settings: TaildropSettings,
    backend: Arc<dyn TaildropBackend>,
    cache: RwLock<Cache>,
    refresh_lock: Mutex<()>,
}

#[derive(Clone)]
pub struct TaildropHandle {
    inner: Arc<Inner>,
}

impl TaildropHandle {
    pub fn new(settings: TaildropSettings, backend: Arc<dyn TaildropBackend>) -> Self {
        Self {
            inner: Arc::new(Inner {
                settings,
                backend,
                cache: RwLock::new(Cache::default()),
                refresh_lock: Mutex::new(()),
            }),
        }
    }

    pub fn settings(&self) -> &TaildropSettings {
        &self.inner.settings
    }

    fn stale(cache: &Cache, refresh: Duration) -> bool {
        cache
            .loaded_at
            .is_none_or(|loaded| loaded.elapsed() >= refresh)
    }

    fn refresh_if_stale(&self) {
        {
            let cache = self.inner.cache.read().unwrap_or_else(|e| e.into_inner());
            if !Self::stale(&cache, self.inner.settings.refresh) {
                return;
            }
        }
        let _guard = self
            .inner
            .refresh_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        {
            let cache = self.inner.cache.read().unwrap_or_else(|e| e.into_inner());
            if !Self::stale(&cache, self.inner.settings.refresh) {
                return;
            }
        }
        let fetched = self.inner.backend.snapshot();
        let mut cache = self.inner.cache.write().unwrap_or_else(|e| e.into_inner());
        let (targets, waiting, error) = match fetched {
            Ok(BackendSnapshot { targets, waiting }) => (targets, waiting, None),
            Err(error) => (Vec::new(), Vec::new(), Some(format!("{error:#}"))),
        };
        let changed = cache.targets != targets || cache.waiting != waiting || cache.error != error;
        cache.targets = targets;
        cache.waiting = waiting;
        cache.error = error;
        cache.loaded_at = Some(Instant::now());
        if changed {
            cache.revision = cache.revision.wrapping_add(1).max(1);
        }
    }

    pub fn snapshot(&self) -> TaildropSnapshot {
        self.refresh_if_stale();
        let cache = self.inner.cache.read().unwrap_or_else(|e| e.into_inner());
        TaildropSnapshot {
            targets: cache.targets.clone(),
            waiting: cache.waiting.clone(),
            error: cache.error.clone(),
        }
    }

    pub fn revision(&self) -> u64 {
        self.inner
            .cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .revision
    }

    pub fn status(&self) -> Option<String> {
        self.inner
            .cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .error
            .clone()
    }

    /// Drop the cached snapshot so the next search reloads the daemon state.
    /// Mutation actions call this after saving or deleting an inbox file.
    pub fn invalidate(&self) {
        self.inner
            .cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .loaded_at = None;
    }
}

pub struct TaildropProvider {
    handle: TaildropHandle,
}

impl TaildropProvider {
    pub fn new(config: &Config, home: Option<PathBuf>) -> Result<Self> {
        let settings = TaildropSettings::from_config(config, home)?;
        let backend = Arc::new(super::transport::NativeBackend::new(
            settings.socket.clone(),
        ));
        Ok(Self {
            handle: TaildropHandle::new(settings, backend),
        })
    }

    pub fn with_backend(settings: TaildropSettings, backend: Arc<dyn TaildropBackend>) -> Self {
        Self {
            handle: TaildropHandle::new(settings, backend),
        }
    }

    pub fn handle(&self) -> TaildropHandle {
        self.handle.clone()
    }

    pub fn provider_config(&self) -> ProviderConfig {
        self.handle.inner.settings.provider_config()
    }

    fn save_action_title(&self) -> String {
        let folder = self
            .handle
            .inner
            .settings
            .receive_dir
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("Folder");
        let folder: String = folder.chars().take(48).collect();
        format!("Save to {folder}")
    }

    fn command_item(&self, score: f64) -> Item {
        let symbol = self.handle.inner.settings.command_symbol.clone();
        Item {
            id: ItemId(COMMAND_ID.into()),
            provider: self.id(),
            title: COMMAND_ID.into(),
            subtitle: Some(COMMAND_DESCRIPTION.into()),
            keywords: vec!["taildrop".into(), "tailscale".into(), "send".into()],
            icon: Some(IconDescriptor::Text("⇅".into())),
            score,
            payload: json!({"kind": "command", "symbol": symbol}),
        }
    }

    fn status_item(&self, id: &str, title: &str, symbol: &str, busy: bool) -> Item {
        Item {
            id: ItemId(format!("{PROVIDER_ID}:status:{id}")),
            provider: self.id(),
            title: title.to_owned(),
            subtitle: None,
            keywords: Vec::new(),
            icon: Some(IconDescriptor::Text("⇅".into())),
            score: 0.0,
            payload: json!({"kind": "status", "symbol": symbol, "busy": busy}),
        }
    }

    fn inbox_item(&self, file: &WaitingFile, score: f64) -> Item {
        Item {
            id: ItemId(format!("{PROVIDER_ID}:inbox:{}", file.name)),
            provider: self.id(),
            title: file.name.clone(),
            subtitle: Some(format!("Incoming Taildrop · {}", format_bytes(file.size))),
            keywords: vec![
                "taildrop".into(),
                "inbox".into(),
                "incoming".into(),
                file.name.clone(),
            ],
            icon: Some(IconDescriptor::Text("⇣".into())),
            score,
            payload: json!({
                "kind": "inbox",
                "name": file.name,
                "size": file.size,
            }),
        }
    }

    fn target_item(&self, target: &Target, score: f64) -> Item {
        let address = target
            .primary_ip()
            .or_else(|| {
                let dns = target.dns_name.trim_end_matches('.');
                (!dns.is_empty()).then_some(dns)
            })
            .unwrap_or(&target.stable_id);
        let mut keywords = vec![
            "taildrop".into(),
            "tailscale".into(),
            "send".into(),
            "device".into(),
        ];
        for value in [
            &target.hostname,
            &target.dns_name,
            &target.os,
            &target.relay,
            &target.stable_id,
        ] {
            let value = value.trim().trim_end_matches('.');
            if !value.is_empty() && !keywords.iter().any(|existing| existing == value) {
                keywords.push(value.to_owned());
            }
        }
        keywords.extend(target.ips.iter().cloned());
        Item {
            id: ItemId(format!("{PROVIDER_ID}:target:{}", target.stable_id)),
            provider: self.id(),
            title: target.display_name().to_owned(),
            subtitle: Some(format!("Taildrop · {address}")),
            keywords,
            icon: Some(IconDescriptor::Text("⇅".into())),
            score,
            payload: json!({
                "kind": "target",
                "target": target,
            }),
        }
    }

    fn matches(query: &str, items: &[Item]) -> Vec<(usize, f64)> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            let total = items.len();
            return (0..total)
                .map(|index| (index, (total - index) as f64))
                .collect();
        }
        let pattern = Pattern::parse(trimmed, CaseMatching::Ignore, Normalization::Smart);
        let mut matcher = Matcher::new(MatcherConfig::DEFAULT);
        let mut buffer = Vec::new();
        let mut scored: Vec<(usize, f64)> = items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                let haystack = if item.keywords.is_empty() {
                    item.title.clone()
                } else {
                    format!("{} {}", item.title, item.keywords.join(" "))
                };
                pattern
                    .score(Utf32Str::new(&haystack, &mut buffer), &mut matcher)
                    .map(|score| (index, f64::from(score)))
            })
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scored
    }

    fn snapshot_items(&self, snapshot: &TaildropSnapshot) -> Vec<Item> {
        let mut items = Vec::with_capacity(snapshot.waiting.len() + snapshot.targets.len());
        for file in &snapshot.waiting {
            items.push(self.inbox_item(file, 0.0));
        }
        for target in &snapshot.targets {
            items.push(self.target_item(target, 0.0));
        }
        items
    }

    fn rows_from_snapshot(
        &self,
        snapshot: &TaildropSnapshot,
        query: &str,
        limit: usize,
        scoped: bool,
    ) -> Vec<Item> {
        if let Some(error) = &snapshot.error {
            return if scoped {
                vec![self.status_item("failed", error, "exclamationmark.triangle", false)]
                    .into_iter()
                    .take(limit)
                    .collect()
            } else {
                Vec::new()
            };
        }
        let items = self.snapshot_items(snapshot);
        if items.is_empty() {
            return if scoped {
                vec![self.status_item(
                    "empty",
                    "No Taildrop devices or incoming files",
                    "tray",
                    false,
                )]
                .into_iter()
                .take(limit)
                .collect()
            } else {
                Vec::new()
            };
        }
        let matches = Self::matches(query, &items);
        matches
            .into_iter()
            .take(limit)
            .map(|(index, score)| {
                let mut item = items[index].clone();
                item.score = score;
                item
            })
            .collect()
    }

    fn panel_rows(&self, query: &SearchQuery, limit: usize) -> Vec<Item> {
        let snapshot = self.handle.snapshot();
        self.rows_from_snapshot(&snapshot, &query.text, limit, true)
    }

    fn root_rows(&self, query: &SearchQuery, limit: usize) -> Vec<Item> {
        let snapshot = self.handle.snapshot();
        self.rows_from_snapshot(&snapshot, &query.text, limit, false)
    }

    fn is_scoped(query: &SearchQuery) -> bool {
        let raw = query.raw.trim_start();
        raw == COMMAND_PREFIX
            || raw
                .strip_prefix(COMMAND_PREFIX)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    }

    fn command_visible(&self, text: &str) -> bool {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return true;
        }
        let pattern = Pattern::parse(trimmed, CaseMatching::Ignore, Normalization::Smart);
        let mut matcher = Matcher::new(MatcherConfig::DEFAULT);
        let haystack = format!("{COMMAND_ID} {COMMAND_DESCRIPTION} taildrop tailscale");
        pattern
            .score(Utf32Str::new(&haystack, &mut Vec::new()), &mut matcher)
            .is_some()
    }

    fn item_kind(item: &Item) -> Option<&str> {
        (item.provider.0 == PROVIDER_ID)
            .then(|| item.payload.get("kind").and_then(Value::as_str))
            .flatten()
    }

    fn item_target(item: &Item) -> Result<Target> {
        let target: Target = serde_json::from_value(
            item.payload
                .get("target")
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("Taildrop target row has no target"))?,
        )
        .map_err(|error| anyhow::anyhow!("Taildrop target row is invalid: {error}"))?;
        if item.id.0 != format!("{PROVIDER_ID}:target:{}", target.stable_id) {
            bail!("Taildrop target identity is invalid");
        }
        Ok(target)
    }

    fn item_waiting(item: &Item) -> Result<WaitingFile> {
        let name = item
            .payload
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let size = item
            .payload
            .get("size")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if !safe_filename(&name) || item.id.0 != format!("{PROVIDER_ID}:inbox:{name}") {
            bail!("Taildrop inbox identity is invalid");
        }
        Ok(WaitingFile { name, size })
    }

    pub fn action_input(&self, item: &Item, action: &Action) -> Option<ActionInput> {
        if Self::item_kind(item) != Some("target") || action.id.0 != SEND_FILE {
            return None;
        }
        let target = Self::item_target(item).ok()?;
        Some(ActionInput {
            id: SEND_PATH_FIELD.into(),
            kind: ACTION_INPUT_TEXT.into(),
            title: format!("Send a file to {}", target.display_name()),
            label: "File path".into(),
            placeholder: Some("~/Downloads/document.pdf".into()),
            submit_label: "Send".into(),
            options: Vec::new(),
        })
    }

    pub fn action_confirmation(&self, item: &Item, action: &Action) -> Option<String> {
        if Self::item_kind(item) != Some("inbox") || action.id.0 != DELETE_FILE {
            return None;
        }
        let file = Self::item_waiting(item).ok()?;
        Some(format!(
            "Delete \"{}\" from the Taildrop inbox? This cannot be undone.",
            file.name
        ))
    }

    fn run_activation(
        &self,
        item: &Item,
        action: &Action,
        input: &BTreeMap<String, String>,
        cancellation: &CancellationToken,
    ) -> Result<ActionOutcome> {
        if cancellation.is_cancelled() {
            bail!("Taildrop action cancelled");
        }
        let kind = Self::item_kind(item)
            .ok_or_else(|| anyhow::anyhow!("item is not a Taildrop result"))?;
        if kind == "command" {
            if action.id.0 != OPEN_COMMAND || !input.is_empty() {
                bail!("unsupported Taildrop command action");
            }
            return Ok(ActionOutcome::SetQuery(format!("{COMMAND_PREFIX} ")));
        }
        if kind == "target" {
            let target = Self::item_target(item)?;
            let needs_input = action.id.0 == SEND_FILE;
            if !needs_input && !input.is_empty() {
                bail!("this action does not take input");
            }
            match action.id.0.as_str() {
                SEND_CLIPBOARD => {
                    let text = self
                        .handle
                        .inner
                        .backend
                        .clipboard_text()?
                        .ok_or_else(|| anyhow::anyhow!("Clipboard has no text to send."))?;
                    if text.is_empty() {
                        bail!("Clipboard has no text to send.");
                    }
                    let millis = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis();
                    let name = format!("clipboard-{millis}.txt");
                    let outcome = self.handle.inner.backend.upload_bytes(
                        &target,
                        &name,
                        text.as_bytes(),
                        cancellation,
                    )?;
                    Ok(ActionOutcome::KeepOpen(sent_message(
                        target.display_name(),
                        &name,
                        outcome.bytes,
                        outcome.elapsed,
                    )))
                }
                SEND_FILE => {
                    let path_text = input
                        .get(SEND_PATH_FIELD)
                        .map(String::as_str)
                        .filter(|value| !value.trim().is_empty())
                        .ok_or_else(|| anyhow::anyhow!("Enter a file path to send."))?;
                    if input.len() != 1 {
                        bail!("Send File takes one path value");
                    }
                    let path =
                        expand_path(path_text, &self.handle.inner.settings.home, "File path")?;
                    if !path.is_file() {
                        bail!("{} is not a file", path.display());
                    }
                    let name = path
                        .file_name()
                        .and_then(|value| value.to_str())
                        .unwrap_or_default()
                        .to_owned();
                    if !safe_filename(&name) {
                        bail!("file name cannot be sent through Taildrop");
                    }
                    let outcome =
                        self.handle
                            .inner
                            .backend
                            .upload_file(&target, &path, cancellation)?;
                    Ok(ActionOutcome::KeepOpen(sent_message(
                        target.display_name(),
                        &name,
                        outcome.bytes,
                        outcome.elapsed,
                    )))
                }
                _ => bail!("unsupported Taildrop target action"),
            }
        } else if kind == "inbox" {
            if !input.is_empty() {
                bail!("this action does not take input");
            }
            let file = Self::item_waiting(item)?;
            match action.id.0.as_str() {
                SAVE_FILE => {
                    let saved = self.handle.inner.backend.save_waiting(
                        &file,
                        &self.handle.inner.settings.receive_dir,
                        cancellation,
                    )?;
                    self.handle.invalidate();
                    Ok(ActionOutcome::KeepOpen(format!(
                        "Saved {} to {} ({})",
                        file.name,
                        saved.path.display(),
                        format_bytes(saved.bytes)
                    )))
                }
                DELETE_FILE => {
                    self.handle.inner.backend.delete_waiting(&file)?;
                    self.handle.invalidate();
                    Ok(ActionOutcome::RefreshSearch)
                }
                _ => bail!("unsupported Taildrop inbox action"),
            }
        } else {
            bail!("Taildrop status rows have no actions")
        }
    }
}

impl Provider for TaildropProvider {
    fn id(&self) -> ProviderId {
        ProviderId(PROVIDER_ID.into())
    }

    fn name(&self) -> &str {
        "Taildrop"
    }

    fn revision(&self) -> u64 {
        self.handle.revision()
    }

    fn status(&self) -> Option<String> {
        self.handle.status()
    }

    fn pre_ranked(&self) -> bool {
        true
    }

    fn records_usage(&self) -> bool {
        false
    }

    fn search(&self, query: &SearchQuery, ctx: &SearchContext) -> Result<Vec<Item>> {
        if ctx.cancellation.is_cancelled() || ctx.limit == 0 {
            return Ok(Vec::new());
        }
        if !self.handle.inner.settings.in_root {
            if Self::is_scoped(query) {
                return Ok(self.panel_rows(query, ctx.limit));
            }
            if self.command_visible(&query.text) {
                return Ok(vec![self.command_item(0.0)]);
            }
            return Ok(Vec::new());
        }
        Ok(self.root_rows(query, ctx.limit))
    }

    fn actions(&self, item: &Item) -> Vec<Action> {
        if item.provider.0 != PROVIDER_ID {
            return Vec::new();
        }
        match Self::item_kind(item) {
            Some("target") => vec![
                Action {
                    id: ActionId(SEND_CLIPBOARD.into()),
                    title: "Send Clipboard Text".into(),
                },
                Action {
                    id: ActionId(SEND_FILE.into()),
                    title: "Send File…".into(),
                },
            ],
            Some("inbox") => vec![
                Action {
                    id: ActionId(SAVE_FILE.into()),
                    title: self.save_action_title(),
                },
                Action {
                    id: ActionId(DELETE_FILE.into()),
                    title: "Delete from Inbox".into(),
                },
            ],
            Some("command") => vec![Action {
                id: ActionId(OPEN_COMMAND.into()),
                title: "Open Taildrop".into(),
            }],
            _ => Vec::new(),
        }
    }

    fn activate(&self, item: &Item, action: &Action) -> Result<ActionOutcome> {
        self.activate_with_input(item, action, &BTreeMap::new())
    }

    fn activate_with_input(
        &self,
        item: &Item,
        action: &Action,
        input: &BTreeMap<String, String>,
    ) -> Result<ActionOutcome> {
        self.run_activation(item, action, input, &CancellationToken::default())
    }

    fn activate_with_cancellation(
        &self,
        item: &Item,
        action: &Action,
        cancellation: &CancellationToken,
    ) -> Result<ActionOutcome> {
        self.run_activation(item, action, &BTreeMap::new(), cancellation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::taildrop::model::{SAVE_FILE, unique_destination};
    use crate::taildrop::transport::{BackendSnapshot, SavedFile, UploadOutcome};
    use std::{
        collections::BTreeMap,
        path::Path,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
        time::Duration,
    };

    #[derive(Clone, Debug, PartialEq)]
    enum UploadCall {
        File {
            target: String,
            name: String,
            bytes: u64,
        },
        Bytes {
            target: String,
            name: String,
            bytes: Vec<u8>,
        },
    }

    struct FakeBackend {
        snapshot: Mutex<BackendSnapshot>,
        error: Mutex<Option<String>>,
        uploads: Mutex<Vec<UploadCall>>,
        clipboard: Mutex<Option<String>>,
        deleted: Mutex<Vec<String>>,
        saved: Mutex<Vec<PathBuf>>,
        snapshot_calls: AtomicUsize,
        fail_send: AtomicBool,
    }

    impl FakeBackend {
        fn new(targets: Vec<Target>, waiting: Vec<WaitingFile>) -> Self {
            Self {
                snapshot: Mutex::new(BackendSnapshot { targets, waiting }),
                error: Mutex::new(None),
                uploads: Mutex::new(Vec::new()),
                clipboard: Mutex::new(None),
                deleted: Mutex::new(Vec::new()),
                saved: Mutex::new(Vec::new()),
                snapshot_calls: AtomicUsize::new(0),
                fail_send: AtomicBool::new(false),
            }
        }

        fn set_targets(&self, targets: Vec<Target>) {
            self.snapshot.lock().unwrap().targets = targets;
        }
    }

    impl TaildropBackend for FakeBackend {
        fn snapshot(&self) -> Result<BackendSnapshot> {
            self.snapshot_calls.fetch_add(1, Ordering::AcqRel);
            if let Some(error) = self.error.lock().unwrap().clone() {
                bail!(error);
            }
            Ok(self.snapshot.lock().unwrap().clone())
        }

        fn upload_file(
            &self,
            target: &Target,
            path: &Path,
            cancellation: &CancellationToken,
        ) -> Result<UploadOutcome> {
            if cancellation.is_cancelled() {
                bail!("cancelled");
            }
            if self.fail_send.load(Ordering::Acquire) {
                bail!("simulated send failure");
            }
            let bytes = std::fs::metadata(path)?.len();
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or_default()
                .to_owned();
            self.uploads.lock().unwrap().push(UploadCall::File {
                target: target.stable_id.clone(),
                name,
                bytes,
            });
            Ok(UploadOutcome {
                bytes,
                elapsed: Duration::from_secs(1),
            })
        }

        fn upload_bytes(
            &self,
            target: &Target,
            name: &str,
            bytes: &[u8],
            cancellation: &CancellationToken,
        ) -> Result<UploadOutcome> {
            if cancellation.is_cancelled() {
                bail!("cancelled");
            }
            if self.fail_send.load(Ordering::Acquire) {
                bail!("simulated send failure");
            }
            self.uploads.lock().unwrap().push(UploadCall::Bytes {
                target: target.stable_id.clone(),
                name: name.to_owned(),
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
            cancellation: &CancellationToken,
        ) -> Result<SavedFile> {
            if cancellation.is_cancelled() {
                bail!("cancelled");
            }
            std::fs::create_dir_all(destination_dir)?;
            let destination = unique_destination(destination_dir, &file.name);
            let bytes = format!("saved {}", file.name);
            std::fs::write(&destination, bytes.as_bytes())?;
            self.saved.lock().unwrap().push(destination.clone());
            Ok(SavedFile {
                path: destination,
                bytes: bytes.len() as u64,
            })
        }

        fn delete_waiting(&self, file: &WaitingFile) -> Result<()> {
            self.deleted.lock().unwrap().push(file.name.clone());
            self.snapshot
                .lock()
                .unwrap()
                .waiting
                .retain(|candidate| candidate.name != file.name);
            Ok(())
        }

        fn clipboard_text(&self) -> Result<Option<String>> {
            Ok(self.clipboard.lock().unwrap().clone())
        }
    }

    fn target(stable: &str, host: &str) -> Target {
        Target {
            stable_id: stable.into(),
            hostname: host.into(),
            dns_name: format!("{}.tail.ts.net.", host.to_lowercase()),
            os: "linux".into(),
            ips: vec!["100.1.2.3".into()],
            peer_api_urls: vec!["http://100.1.2.3:41641".into()],
            relay: "sin".into(),
        }
    }

    fn settings(in_root: bool, dir: &Path) -> TaildropSettings {
        TaildropSettings {
            socket: dir.join("tailscaled.sock"),
            refresh: Duration::from_secs(60),
            in_root,
            receive_dir: dir.join("Downloads"),
            home: dir.to_path_buf(),
            command_symbol: "arrow.up.arrow.down".into(),
        }
    }

    fn q(raw: &str, text: &str) -> SearchQuery {
        SearchQuery {
            raw: raw.into(),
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

    fn action(id: &str) -> Action {
        Action {
            id: ActionId(id.into()),
            title: id.into(),
        }
    }

    fn provider(
        dir: &Path,
        in_root: bool,
        backend: Arc<FakeBackend>,
    ) -> (TaildropProvider, Arc<FakeBackend>) {
        let provider = TaildropProvider::with_backend(settings(in_root, dir), backend.clone());
        (provider, backend)
    }

    #[test]
    fn root_rows_are_cached_filtered_and_reload_after_invalidation() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(FakeBackend::new(
            vec![target("stable-1", "Laptop")],
            vec![WaitingFile {
                name: "note.txt".into(),
                size: 5,
            }],
        ));
        let (provider, backend) = provider(dir.path(), true, backend);
        assert_eq!(backend.snapshot_calls.load(Ordering::Acquire), 0);
        let rows = provider.search(&q("", ""), &ctx(50)).unwrap();
        let ids: Vec<_> = rows.iter().map(|item| item.id.0.as_str()).collect();
        assert_eq!(ids, ["taildrop:inbox:note.txt", "taildrop:target:stable-1"]);
        assert_eq!(rows[0].title, "note.txt");
        assert_eq!(rows[1].title, "Laptop");
        assert_eq!(rows[1].subtitle.as_deref(), Some("Taildrop · 100.1.2.3"));
        assert_eq!(provider.revision(), 1);
        assert_eq!(backend.snapshot_calls.load(Ordering::Acquire), 1);

        // Within the refresh interval a new keystroke does not touch the daemon.
        let filtered = provider.search(&q("laptop", "laptop"), &ctx(50)).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id.0, "taildrop:target:stable-1");
        assert_eq!(backend.snapshot_calls.load(Ordering::Acquire), 1);
        assert!(
            provider
                .search(&q("nothing", "nothing"), &ctx(50))
                .unwrap()
                .is_empty()
        );

        // A mutation invalidates the cache; a changed snapshot bumps revision.
        provider.handle.invalidate();
        backend.set_targets(vec![
            target("stable-1", "Laptop"),
            target("stable-2", "Phone"),
        ]);
        let updated = provider.search(&q("", ""), &ctx(50)).unwrap();
        assert_eq!(updated.len(), 3);
        assert_eq!(provider.revision(), 2);
        assert_eq!(backend.snapshot_calls.load(Ordering::Acquire), 2);
    }

    #[test]
    fn unavailable_backend_is_reported_without_root_rows_and_with_a_panel_status() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(FakeBackend::new(Vec::new(), Vec::new()));
        *backend.error.lock().unwrap() = Some("Tailscale isn't running: no socket".into());
        let (root, _) = provider(dir.path(), true, backend.clone());
        assert!(root.search(&q("", ""), &ctx(50)).unwrap().is_empty());
        assert!(root.status().unwrap().contains("Tailscale isn't running"));

        let (panel, _) = provider(dir.path(), false, backend);
        let rows = panel.search(&q("taildrop:files", ""), &ctx(50)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].payload["kind"], "status");
        assert!(rows[0].title.contains("Tailscale isn't running"));
    }

    #[test]
    fn out_of_root_mode_publishes_the_command_and_opens_the_panel() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(FakeBackend::new(
            vec![target("stable-1", "Laptop")],
            Vec::new(),
        ));
        let (provider, _) = provider(dir.path(), false, backend);
        assert_eq!(
            provider.provider_config().prefix.as_deref(),
            Some(COMMAND_PREFIX)
        );
        assert!(provider.provider_config().default_search);

        let rows = provider.search(&q("send", "send"), &ctx(50)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id.0, COMMAND_ID);
        assert_eq!(provider.actions(&rows[0])[0].id.0, "open");
        let outcome = provider.activate(&rows[0], &action("open")).unwrap();
        assert!(matches!(outcome, ActionOutcome::SetQuery(query) if query == "taildrop:files "));

        let panel = provider.search(&q("taildrop:files", ""), &ctx(50)).unwrap();
        assert_eq!(panel.len(), 1);
        assert_eq!(panel[0].payload["kind"], "target");
        assert!(
            provider
                .search(&q("zzzz", "zzzz"), &ctx(50))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn actions_publish_an_input_field_confirm_delete_and_activate_with_validation() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(FakeBackend::new(
            vec![target("stable-1", "Laptop")],
            vec![WaitingFile {
                name: "note.txt".into(),
                size: 5,
            }],
        ));
        let (provider, backend) = provider(dir.path(), true, backend);
        let rows = provider.search(&q("", ""), &ctx(50)).unwrap();
        let inbox = rows
            .iter()
            .find(|item| item.payload["kind"] == "inbox")
            .unwrap()
            .clone();
        let peer = rows
            .iter()
            .find(|item| item.payload["kind"] == "target")
            .unwrap()
            .clone();

        let target_actions = provider.actions(&peer);
        assert_eq!(
            target_actions
                .iter()
                .map(|action| action.id.0.as_str())
                .collect::<Vec<_>>(),
            ["send-clipboard", "send-file"]
        );
        let inbox_actions = provider.actions(&inbox);
        assert_eq!(
            inbox_actions
                .iter()
                .map(|action| action.id.0.as_str())
                .collect::<Vec<_>>(),
            [SAVE_FILE, DELETE_FILE]
        );

        let field = provider
            .action_input(&peer, &action("send-file"))
            .expect("send-file asks for a path");
        assert_eq!(field.id, SEND_PATH_FIELD);
        assert_eq!(field.kind, ACTION_INPUT_TEXT);
        assert_eq!(field.title, "Send a file to Laptop");
        assert!(
            provider
                .action_input(&peer, &action("send-clipboard"))
                .is_none()
        );
        assert!(provider.action_input(&inbox, &action(SAVE_FILE)).is_none());
        assert!(
            provider
                .action_confirmation(&inbox, &action(DELETE_FILE))
                .unwrap()
                .contains("note.txt")
        );
        assert!(
            provider
                .action_confirmation(&inbox, &action(SAVE_FILE))
                .is_none()
        );

        // Clipboard send uses an in-memory upload and reports throughput.
        let error = provider
            .activate(&peer, &action("send-clipboard"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("Clipboard has no text"), "{error}");
        *backend.clipboard.lock().unwrap() = Some("secret clipboard".into());
        let ActionOutcome::KeepOpen(message) =
            provider.activate(&peer, &action("send-clipboard")).unwrap()
        else {
            panic!("expected keep-open message");
        };
        assert!(message.starts_with("Sent clipboard-"), "{message}");
        assert!(message.contains("to Laptop"), "{message}");
        assert!(message.ends_with("MB/s)"), "{message}");
        let uploads = backend.uploads.lock().unwrap().clone();
        assert_eq!(uploads.len(), 1);
        let UploadCall::Bytes {
            target,
            name,
            bytes,
        } = &uploads[0]
        else {
            panic!("expected bytes upload");
        };
        assert_eq!(target, "stable-1");
        assert!(name.ends_with(".txt"));
        assert_eq!(bytes, b"secret clipboard");

        let mut input = BTreeMap::new();
        input.insert("unexpected".into(), "value".into());
        assert!(
            provider
                .activate_with_input(&peer, &action("send-clipboard"), &input)
                .is_err()
        );

        // File send needs exactly the dialog's path, expanded and readable.
        let empty = BTreeMap::new();
        assert!(
            provider
                .activate_with_input(&peer, &action("send-file"), &empty)
                .is_err()
        );
        let file = dir.path().join("report.txt");
        std::fs::write(&file, b"hello file").unwrap();
        let mut input = BTreeMap::new();
        input.insert(SEND_PATH_FIELD.into(), file.display().to_string());
        let ActionOutcome::KeepOpen(message) = provider
            .activate_with_input(&peer, &action("send-file"), &input)
            .unwrap()
        else {
            panic!("expected keep-open message");
        };
        assert!(message.contains("Sent report.txt to Laptop"), "{message}");
        assert_eq!(backend.uploads.lock().unwrap().len(), 2);
        let mut relative = BTreeMap::new();
        relative.insert(SEND_PATH_FIELD.into(), "relative.txt".into());
        assert!(
            provider
                .activate_with_input(&peer, &action("send-file"), &relative)
                .is_err()
        );
        let mut directory = BTreeMap::new();
        directory.insert(SEND_PATH_FIELD.into(), dir.path().display().to_string());
        assert!(
            provider
                .activate_with_input(&peer, &action("send-file"), &directory)
                .is_err()
        );
        let mut extra = input.clone();
        extra.insert("other".into(), "value".into());
        assert!(
            provider
                .activate_with_input(&peer, &action("send-file"), &extra)
                .is_err()
        );

        // Save writes into the configured directory and invalidates the cache.
        let ActionOutcome::KeepOpen(message) =
            provider.activate(&inbox, &action(SAVE_FILE)).unwrap()
        else {
            panic!("expected keep-open message");
        };
        assert!(message.contains("Saved note.txt to"), "{message}");
        let saved = backend.saved.lock().unwrap().clone();
        assert_eq!(saved.len(), 1);
        assert!(saved[0].starts_with(dir.path().join("Downloads")));
        assert_eq!(
            std::fs::read_to_string(&saved[0]).unwrap(),
            "saved note.txt"
        );

        // Delete needs the service confirmation path, then asks for refresh.
        let outcome = provider.activate(&inbox, &action(DELETE_FILE)).unwrap();
        assert!(matches!(outcome, ActionOutcome::RefreshSearch));
        assert_eq!(*backend.deleted.lock().unwrap(), ["note.txt"]);

        // Cancellation is checked before any side effect.
        let token = CancellationToken::default();
        token.cancel();
        let error = provider
            .activate_with_cancellation(&peer, &action("send-clipboard"), &token)
            .unwrap_err()
            .to_string();
        assert!(error.contains("cancelled"), "{error}");

        // Items from another provider cannot borrow Taildrop actions.
        let mut foreign = peer.clone();
        foreign.provider = ProviderId("other".into());
        assert!(provider.actions(&foreign).is_empty());
        assert!(
            provider
                .activate(&foreign, &action("send-clipboard"))
                .is_err()
        );
    }

    #[test]
    fn empty_panels_explain_the_state_and_status_rows_have_no_actions() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(FakeBackend::new(Vec::new(), Vec::new()));
        let (panel, _) = provider(dir.path(), false, backend);
        let rows = panel.search(&q("taildrop:files", ""), &ctx(50)).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].title.contains("No Taildrop devices"));
        assert!(panel.actions(&rows[0]).is_empty());
        assert!(panel.activate(&rows[0], &action("x")).is_err());
    }
}
