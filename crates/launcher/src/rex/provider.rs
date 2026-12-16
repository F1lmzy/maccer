//! Shared Rex agent state, polling/self-modify watch and the maccer provider.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, bail};
use nucleo_matcher::{
    Config as MatcherConfig, Matcher,
    pattern::{CaseMatching, Normalization, Pattern},
};
use serde_json::{Value, json};

use crate::config::{AppearanceConfig, Config, SelfModifyConfig};
use crate::core::{
    Action, ActionId, ActionOutcome, CancellationToken, IconDescriptor, Item, ItemId, Preview,
    Provider, ProviderConfig, ProviderId, SearchContext, SearchQuery,
};

use super::{
    cli::{RexClient, find_cli},
    model::{Agent, AgentLabel, Terminal, agent_dir, is_working, short_folder},
    output::read_output,
    runs::{Notice, PendingList, Run, SelfModifyRuns, notice, overlay_label},
};

pub const PROVIDER_ID: &str = "rex";
pub const COMMAND_ID: &str = "rex:agents";
pub const COMMAND_PREFIX: &str = "rex:agents";
pub const COMMAND_DESCRIPTION: &str = "Show the AI coding agents running in Rex terminals";
pub const MISSING_CLI: &str = "Rex's command-line tool wasn't found; set extensions.rex.cli";
pub const STOPPED: &str = "Rex isn't running";

/// Resolved extension settings used by the provider and UI handle.
#[derive(Clone, Debug)]
pub struct RexSettings {
    pub cli_setting: String,
    pub known: Vec<String>,
    pub refresh: Duration,
    pub starting_refresh: Duration,
    pub in_root: bool,
    pub colors: bool,
    pub agents_last: bool,
    pub agent_folder: usize,
    pub home: Option<PathBuf>,
    pub self_modify: SelfModifyConfig,
    pub appearance: AppearanceConfig,
    pub command_symbol: String,
    pub config_path: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
}

impl RexSettings {
    pub fn from_config(config: &Config, home: Option<PathBuf>) -> Self {
        let rex = &config.extensions.rex;
        let state_dir = dirs::data_local_dir().map(|dir| dir.join("maccer"));
        Self {
            cli_setting: rex.cli.clone(),
            known: rex.known_agents(),
            refresh: Duration::from_secs_f64(rex.clamped_refresh()),
            starting_refresh: Duration::from_secs_f64(rex.clamped_starting_refresh()),
            in_root: rex.in_root,
            colors: rex.colors,
            agents_last: config.search.agents_last,
            agent_folder: config.search.agent_folder,
            home,
            self_modify: config.extensions.raymarch.clone(),
            appearance: config.appearance.clone(),
            command_symbol: config
                .commands
                .symbols
                .get(COMMAND_ID)
                .cloned()
                .unwrap_or_else(|| "sparkles".into()),
            config_path: None,
            state_dir,
        }
    }

    pub fn provider_config(&self) -> ProviderConfig {
        ProviderConfig {
            enabled: true,
            prefix: (!self.in_root).then(|| COMMAND_PREFIX.to_owned()),
            priority: 0,
            default_search: true,
            max_results: 50,
        }
    }

    fn hidden_path(&self) -> Option<PathBuf> {
        self.state_dir.as_ref().map(|dir| dir.join("agents-hidden"))
    }

    fn runs_path(&self) -> Option<PathBuf> {
        self.state_dir
            .as_ref()
            .map(|dir| dir.join("self-modify-runs.json"))
    }

    fn home_string(&self) -> Option<String> {
        self.home
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RexListStatus {
    Loading,
    Loaded,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct RexSnapshot {
    pub status: RexListStatus,
    pub agents: Vec<Agent>,
    pub labels: Vec<AgentLabel>,
    pub hidden: bool,
}

impl RexSnapshot {
    pub fn loading() -> Self {
        Self {
            status: RexListStatus::Loading,
            agents: Vec::new(),
            labels: Vec::new(),
            hidden: false,
        }
    }
}

/// Build the row label for one agent, applying self-modify overlays.
pub fn label_for(
    agent: &Agent,
    home: Option<&str>,
    pending: &PendingList,
    runs: &SelfModifyRuns,
) -> AgentLabel {
    let mut label = AgentLabel {
        title: agent.title.clone().unwrap_or_else(|| agent.app.clone()),
        dir: agent_dir(agent.cwd.as_deref(), &agent.terminal.session_label, home),
        app: agent.app.clone(),
        status: agent.state.clone(),
        place: agent.terminal.session_label.clone(),
        self_modify: false,
        finished: None,
    };
    overlay_label(&mut label, &agent.terminal.block_id, pending, runs);
    label
}

/// Notification delivery seam. Production uses a bundled-app `osascript`
/// notification; tests inject a recorder.
pub trait Notifier: Send + Sync {
    fn request_authorization(&self) {}
    fn notify(&self, _pane: &str, _notice: &Notice) {}
}

pub struct SystemNotifier {
    enabled: bool,
    bundled: bool,
}

impl SystemNotifier {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            bundled: current_process_is_bundle(),
        }
    }
}

fn current_process_is_bundle() -> bool {
    #[cfg(target_os = "macos")]
    {
        let path = std::env::current_exe()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !path.contains(".app/Contents/MacOS/") {
            return false;
        }
        use objc2_foundation::NSBundle;
        NSBundle::mainBundle().bundleIdentifier().is_some()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

impl Notifier for SystemNotifier {
    fn notify(&self, _pane: &str, notice: &Notice) {
        if !self.enabled || !self.bundled {
            return;
        }
        let script = "on run argv\n display notification (item 3 of argv) with title (item 1 of argv) subtitle (item 2 of argv)\nend run";
        let _ = Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(script)
            .arg(&notice.title)
            .arg(&notice.subtitle)
            .arg(&notice.body)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

struct RexData {
    status: RexListStatus,
    agents: Vec<Agent>,
    labels: Vec<AgentLabel>,
    fetched: Option<Vec<Agent>>,
    pending: PendingList,
    runs: SelfModifyRuns,
    hidden: bool,
    revision: u64,
}

struct RexInner {
    settings: RexSettings,
    fixed_client: Option<RexClient>,
    /// Resolution runs probes and a bundle lookup; the prompt reads every
    /// second, so resolve once per handle for the main and self-modify CLIs.
    cli: OnceLock<Option<PathBuf>>,
    self_modify_cli: OnceLock<Option<PathBuf>>,
    data: RwLock<RexData>,
    fetching: AtomicBool,
    poll_started: AtomicBool,
    watch_started: AtomicBool,
    poll_wake: (Mutex<u64>, Condvar),
    notifier: Arc<dyn Notifier>,
}

/// Shared handle used by the provider, self-modify helpers and the GPUI
/// message prompt.
#[derive(Clone)]
pub struct RexHandle {
    inner: Arc<RexInner>,
}

impl RexHandle {
    pub fn new(settings: RexSettings, fixed_client: Option<RexClient>) -> Self {
        let enabled = settings.self_modify.self_modify_notify;
        Self::with_notifier(
            settings,
            fixed_client,
            Arc::new(SystemNotifier::new(enabled)),
        )
    }

    pub fn with_notifier(
        settings: RexSettings,
        fixed_client: Option<RexClient>,
        notifier: Arc<dyn Notifier>,
    ) -> Self {
        let hidden = settings
            .hidden_path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|text| matches!(text.trim(), "1" | "true" | "yes"))
            .unwrap_or(false);
        let runs = settings
            .runs_path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|text| SelfModifyRuns::from_json(&text))
            .unwrap_or_default();
        Self {
            inner: Arc::new(RexInner {
                settings,
                fixed_client,
                cli: OnceLock::new(),
                self_modify_cli: OnceLock::new(),
                data: RwLock::new(RexData {
                    status: RexListStatus::Loading,
                    agents: Vec::new(),
                    labels: Vec::new(),
                    fetched: None,
                    pending: PendingList::default(),
                    runs,
                    hidden,
                    revision: 0,
                }),
                fetching: AtomicBool::new(false),
                poll_started: AtomicBool::new(false),
                watch_started: AtomicBool::new(false),
                poll_wake: (Mutex::new(0), Condvar::new()),
                notifier,
            }),
        }
    }

    pub fn settings(&self) -> &RexSettings {
        &self.inner.settings
    }

    pub fn revision(&self) -> u64 {
        self.inner
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .revision
    }

    pub fn snapshot(&self) -> RexSnapshot {
        let data = self.inner.data.read().unwrap_or_else(|e| e.into_inner());
        RexSnapshot {
            status: data.status.clone(),
            agents: data.agents.clone(),
            labels: data.labels.clone(),
            hidden: data.hidden,
        }
    }

    pub fn hidden(&self) -> bool {
        self.inner
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .hidden
    }

    pub fn toggle_hidden(&self) -> bool {
        let hidden = {
            let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
            data.hidden = !data.hidden;
            data.revision = data.revision.wrapping_add(1);
            data.hidden
        };
        if let Some(path) = self.inner.settings.hidden_path() {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(path, if hidden { "1" } else { "0" });
        }
        hidden
    }

    pub fn client(&self) -> Option<RexClient> {
        if let Some(client) = &self.inner.fixed_client {
            return Some(client.clone());
        }
        let cli = self
            .inner
            .cli
            .get_or_init(|| find_cli(&self.inner.settings.cli_setting))
            .as_ref()?
            .clone();
        Some(
            RexClient::new(cli, self.inner.settings.known.clone())
                .with_home(self.inner.settings.home.clone()),
        )
    }

    /// Resolve the CLI for a self-modify launch. `self_modify_rex` feeds the
    /// same resolution function as `extensions.rex.cli`.
    pub fn self_modify_client(&self) -> Option<RexClient> {
        if let Some(client) = &self.inner.fixed_client {
            return Some(client.clone());
        }
        let cli = self
            .inner
            .self_modify_cli
            .get_or_init(|| find_cli(&self.inner.settings.self_modify.self_modify_rex))
            .as_ref()?
            .clone();
        Some(
            RexClient::new(cli, self.inner.settings.known.clone())
                .with_home(self.inner.settings.home.clone()),
        )
    }

    /// Start the background list poller once. Construction does not spawn it
    /// so fixture handles stay hermetic.
    pub fn start_polling(&self) {
        if self.inner.poll_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let inner = self.inner.clone();
        let _ = std::thread::Builder::new()
            .name("maccer-rex-poll".into())
            .spawn(move || {
                let handle = RexHandle { inner };
                handle.refresh_now();
                let mut notified = handle
                    .inner
                    .poll_wake
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                loop {
                    let delay = if handle.hurry() {
                        handle
                            .inner
                            .settings
                            .refresh
                            .min(handle.inner.settings.starting_refresh)
                    } else {
                        handle.inner.settings.refresh
                    };
                    let generation = *notified;
                    let (guard, _) = handle
                        .inner
                        .poll_wake
                        .1
                        .wait_timeout(notified, delay)
                        .unwrap_or_else(|e| e.into_inner());
                    notified = guard;
                    if *notified != generation {
                        // A pending row changed; loop to recompute the delay
                        // and fetch at the quick interval.
                        let quick = handle
                            .inner
                            .settings
                            .refresh
                            .min(handle.inner.settings.starting_refresh);
                        let (guard, _) = handle
                            .inner
                            .poll_wake
                            .1
                            .wait_timeout(notified, quick)
                            .unwrap_or_else(|e| e.into_inner());
                        notified = guard;
                    }
                    drop(notified);
                    handle.refresh_now();
                    notified = handle
                        .inner
                        .poll_wake
                        .0
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                }
            });
    }

    fn wake_poll(&self) {
        let mut generation = self
            .inner
            .poll_wake
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *generation = generation.wrapping_add(1);
        self.inner.poll_wake.1.notify_all();
    }

    pub fn hurry(&self) -> bool {
        !self
            .inner
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .pending
            .is_empty()
    }

    /// Run one fetch now, single-flight, and update the snapshot. Returns true
    /// when the revision advanced.
    pub fn refresh_now(&self) -> bool {
        if self.inner.fetching.swap(true, Ordering::AcqRel) {
            return false;
        }
        let revision = self.refresh_locked();
        self.inner.fetching.store(false, Ordering::Release);
        revision
    }

    fn refresh_locked(&self) -> bool {
        let Some(client) = self.client() else {
            return self.apply_failure(MISSING_CLI);
        };
        let result = client.fetch_agents(&self.inner.settings.known, None);
        match result {
            Some(fetched) => {
                {
                    let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
                    data.fetched = Some(fetched.clone());
                }
                let merged = self.merge_agents(fetched);
                self.update(Some(merged))
            }
            None => {
                let merged = {
                    let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
                    data.fetched = None;
                    let runs = data.runs.clone();
                    data.pending.merge(Vec::new(), &runs, now_seconds())
                };
                if merged.is_empty() {
                    self.apply_failure(STOPPED)
                } else {
                    self.update(Some(merged))
                }
            }
        }
    }

    fn apply_failure(&self, message: &str) -> bool {
        let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
        if let RexListStatus::Failed(current) = &data.status
            && current == message
        {
            return false;
        }
        data.status = RexListStatus::Failed(message.to_owned());
        data.agents.clear();
        data.labels.clear();
        data.revision = data.revision.wrapping_add(1);
        true
    }

    fn merge_agents(&self, fetched: Vec<Agent>) -> Vec<Agent> {
        let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
        let runs = data.runs.clone();
        data.pending.merge(fetched, &runs, now_seconds())
    }

    fn build_labels_locked(&self, data: &RexData, agents: &[Agent]) -> Vec<AgentLabel> {
        let home = self.inner.settings.home_string();
        agents
            .iter()
            .map(|agent| label_for(agent, home.as_deref(), &data.pending, &data.runs))
            .collect()
    }

    fn update(&self, agents: Option<Vec<Agent>>) -> bool {
        let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
        match agents {
            Some(agents) => {
                let labels = self.build_labels_locked(&data, &agents);
                if data.status == RexListStatus::Loaded
                    && data.agents == agents
                    && data.labels == labels
                {
                    return false;
                }
                data.status = RexListStatus::Loaded;
                data.agents = agents;
                data.labels = labels;
                data.revision = data.revision.wrapping_add(1);
                true
            }
            None => {
                if let RexListStatus::Failed(current) = &data.status
                    && current == STOPPED
                {
                    return false;
                }
                data.status = RexListStatus::Failed(STOPPED.to_owned());
                data.agents.clear();
                data.labels.clear();
                data.revision = data.revision.wrapping_add(1);
                true
            }
        }
    }

    /// Pending rows or run state changed: rebuild the merged list immediately
    /// when there is anything to fold into, and wake the poller.
    pub fn source_changed(&self) -> bool {
        let merged = {
            let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
            let fetched = data.fetched.clone().unwrap_or_default();
            let has = data.fetched.is_some() || !data.agents.is_empty();
            if !has {
                None
            } else {
                let runs = data.runs.clone();
                Some(data.pending.merge(fetched, &runs, now_seconds()))
            }
        };
        self.wake_poll();
        match merged {
            Some(agents) => self.update(Some(agents)),
            None => false,
        }
    }

    fn save_runs(&self) {
        let Some(path) = self.inner.settings.runs_path() else {
            return;
        };
        let runs = self
            .inner
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .runs
            .clone();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, runs.to_json());
    }

    /// Clear a finished run when its prompt is opened.
    pub fn opened(&self, pane: &str) {
        let changed = {
            let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
            data.runs.opened(pane)
        };
        if changed {
            self.save_runs();
            self.source_changed();
        }
    }

    pub fn drop_pending(&self, pane: &str) {
        let changed = {
            let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
            let before = data.pending.entries().len();
            data.pending.drop_pending(pane);
            before != data.pending.entries().len()
        };
        if changed {
            self.source_changed();
        }
    }

    pub fn runs_for_pane(&self, pane: &str) -> Option<Run> {
        self.inner
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .runs
            .run(pane)
            .cloned()
    }

    pub fn pending_for_pane(&self, pane: &str) -> Option<super::runs::Pending> {
        self.inner
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .pending
            .pending(pane)
            .cloned()
    }

    /// Read terminal output through the configured client. `None` covers both
    /// a missing CLI and an unreadable terminal.
    pub fn read_output(&self, terminal: &Terminal) -> Option<String> {
        let client = self.client()?;
        let settings = self.inner.settings.clone();
        read_output(&client, terminal, settings.colors)
    }

    pub fn read_output_with_client(
        &self,
        client: &RexClient,
        terminal: &Terminal,
    ) -> Option<String> {
        read_output(client, terminal, self.inner.settings.colors)
    }

    pub fn send_async(&self, terminal: Terminal, text: String) {
        let Some(client) = self.client() else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("maccer-rex-send".into())
            .spawn(move || client.send(&terminal, &text));
    }

    pub fn show_async(&self, terminal: Terminal) {
        let Some(client) = self.client() else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("maccer-rex-show".into())
            .spawn(move || client.show(&terminal));
    }

    pub fn close_async(&self, terminal: Terminal) {
        let pane = terminal.block_id.clone();
        if let Some(client) = self.client() {
            let _ = std::thread::Builder::new()
                .name("maccer-rex-close".into())
                .spawn(move || client.close(&terminal));
        }
        self.drop_pending(&pane);
    }

    /// Close all remembered self-modify panes sequentially.
    pub fn close_self_modify(&self) -> Vec<String> {
        let panes = {
            let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
            data.runs.close_all()
        };
        self.save_runs();
        if let Some(client) = self.client() {
            client.close_all(&panes);
        }
        self.source_changed();
        panes
    }

    /// Start a self-modify agent synchronously. Returns the parsed created
    /// terminal (when Rex reported one), or the error message shown by the
    /// prompt.
    pub fn start_self_modify_blocking(
        &self,
        task: &str,
    ) -> std::result::Result<Option<Terminal>, String> {
        let dir = self.self_modify_dir()?;
        let dir_text = dir.to_string_lossy().into_owned();
        let client = self.self_modify_client().ok_or_else(|| {
            "Rex's command-line tool wasn't found; set extensions.raymarch.self_modify_rex"
                .to_owned()
        })?;
        let context = self.self_modify_context(&dir_text);
        let command = if self
            .inner
            .settings
            .self_modify
            .self_modify_command
            .trim()
            .is_empty()
        {
            "claude"
        } else {
            self.inner.settings.self_modify.self_modify_command.trim()
        };
        let program = Path::new(command)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(command);
        let now = now_seconds();
        let id = {
            let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
            data.pending.starting(task, program, &dir_text, false, now)
        };
        self.source_changed();
        if self.inner.settings.self_modify.self_modify_notify {
            self.inner.notifier.request_authorization();
        }
        let mut agent_args = vec![command.to_owned()];
        let model = self.inner.settings.self_modify.self_modify_model.trim();
        if !model.is_empty() {
            agent_args.push("--model".into());
            agent_args.push(model.to_owned());
        }
        let effort = self.inner.settings.self_modify.self_modify_effort.trim();
        if !effort.is_empty() {
            agent_args.push("--effort".into());
            agent_args.push(effort.to_owned());
        }
        let permission = self
            .inner
            .settings
            .self_modify
            .self_modify_permission_mode
            .trim();
        if !permission.is_empty() {
            agent_args.push("--permission-mode".into());
            agent_args.push(permission.to_owned());
        }
        agent_args.push("--append-system-prompt".into());
        agent_args.push(context);
        agent_args.push(task.to_owned());

        let (reply, made) = client.start_self_modify(&dir_text, &agent_args);
        if let Some(terminal) = &made {
            {
                let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
                data.runs.add(&terminal.block_id, task, None, now);
                data.pending.started(id, Some(terminal.clone()));
            }
            self.save_runs();
            self.source_changed();
            if self.inner.settings.self_modify.self_modify_mute {
                let _ = client.mute(&terminal.window_id);
            }
            self.ensure_watch_thread();
        } else {
            {
                let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
                data.pending.started(id, None);
            }
            self.source_changed();
        }
        if !reply.ok {
            return Err(format!(
                "Rex didn't start the agent: {}",
                reply.text().trim()
            ));
        }
        Ok(made)
    }

    fn self_modify_dir(&self) -> std::result::Result<PathBuf, String> {
        let configured = self.inner.settings.self_modify.self_modify_dir.trim();
        let dir = if configured.is_empty() {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
        } else if configured == "~" {
            self.inner
                .settings
                .home
                .clone()
                .or_else(dirs::home_dir)
                .unwrap_or_else(|| PathBuf::from("~"))
        } else if let Some(rest) = configured.strip_prefix("~/") {
            self.inner
                .settings
                .home
                .clone()
                .or_else(dirs::home_dir)
                .unwrap_or_else(|| PathBuf::from("~"))
                .join(rest)
        } else {
            PathBuf::from(configured)
        };
        let text = dir.to_string_lossy().into_owned();
        if !dir.is_dir()
            || (!dir.join("Package.swift").exists() && !dir.join("Cargo.toml").exists())
        {
            return Err(format!(
                "Raymarch's source isn't at {text}; set extensions.raymarch.self_modify_dir"
            ));
        }
        Ok(dir)
    }

    fn self_modify_context(&self, dir: &str) -> String {
        let config_path = self
            .inner
            .settings
            .config_path
            .clone()
            .or_else(|| dirs::home_dir().map(|home| home.join(".config/maccer/config.toml")))
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        format!(
            "{}\nRaymarch's source: {dir}. The user's config file: {config_path}.",
            self.inner.settings.self_modify.self_modify_context
        )
    }

    fn ensure_watch_thread(&self) {
        if cfg!(test) {
            return;
        }
        if self.inner.watch_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let handle = self.clone();
        let _ = std::thread::Builder::new()
            .name("maccer-rex-watch".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(3));
                    handle.watch_once();
                    let watching_empty = handle
                        .inner
                        .data
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .runs
                        .watching()
                        .is_empty();
                    if watching_empty {
                        handle.inner.watch_started.store(false, Ordering::Release);
                        // Re-check after clearing to avoid racing a new add.
                        let still_empty = handle
                            .inner
                            .data
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .runs
                            .watching()
                            .is_empty();
                        if still_empty || handle.inner.watch_started.swap(true, Ordering::AcqRel) {
                            break;
                        }
                    }
                }
            });
    }

    /// One 3-second watch iteration: fetch only watched panes, update run
    /// states, save, notify finished runs and refresh rows. Exposed for tests.
    pub fn watch_once(&self) -> Vec<(String, Notice)> {
        let panes = self
            .inner
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .runs
            .watching();
        if panes.is_empty() {
            return Vec::new();
        }
        let Some(client) = self.client() else {
            return Vec::new();
        };
        let only: HashSet<String> = panes.iter().cloned().collect();
        let Some(fetched) = client.fetch_agents(&self.inner.settings.known, Some(&only)) else {
            return Vec::new();
        };
        let by_pane: HashMap<String, Agent> = fetched
            .iter()
            .filter(|agent| panes.contains(&agent.terminal.block_id))
            .map(|agent| (agent.terminal.block_id.clone(), agent.clone()))
            .collect();
        let states: HashMap<String, String> = by_pane
            .iter()
            .map(|(pane, agent)| (pane.clone(), agent.state.clone()))
            .collect();
        let notices = {
            let mut data = self.inner.data.write().unwrap_or_else(|e| e.into_inner());
            let before = data.runs.clone();
            let done = data.runs.update(&states);
            let changed = data.runs != before;
            let mut notices = Vec::new();
            for run in done {
                let agent = by_pane.get(&run.pane);
                let notice = notice(
                    &run,
                    agent.map(|a| a.state.as_str()).unwrap_or("done"),
                    agent.and_then(|a| a.message.as_deref()),
                    agent.and_then(|a| a.title.as_deref()),
                    agent.map(|a| a.terminal.session_label.as_str()),
                    now_seconds(),
                );
                notices.push((run.pane.clone(), notice));
            }
            (changed, notices)
        };
        if notices.0 {
            self.save_runs();
        }
        if !notices.1.is_empty() {
            let notify = self.inner.settings.self_modify.self_modify_notify;
            for (pane, notice) in &notices.1 {
                if notify {
                    self.inner.notifier.notify(pane, notice);
                }
            }
            self.source_changed();
        }
        notices.1
    }

    pub fn label_for_agent(&self, agent: &Agent) -> AgentLabel {
        let data = self.inner.data.read().unwrap_or_else(|e| e.into_inner());
        let home = self.inner.settings.home_string();
        label_for(agent, home.as_deref(), &data.pending, &data.runs)
    }

    /// Batch fetch pipeline exposed for tests and one-shot callers.
    pub fn fetch_once_for_test(&self) -> Option<Vec<Agent>> {
        let client = self.client()?;
        client.fetch_agents(&self.inner.settings.known, None)
    }
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// The maccer `rex` provider. Agent rows are pre-ranked by the provider so
/// root placement and `agents_last` ordering are deterministic.
pub struct RexProvider {
    handle: RexHandle,
}

impl RexProvider {
    pub fn new(config: &Config, home: Option<PathBuf>) -> Self {
        let settings = RexSettings::from_config(config, home);
        let handle = RexHandle::new(settings, None);
        handle.start_polling();
        Self { handle }
    }

    pub fn from_handle(handle: RexHandle) -> Self {
        Self { handle }
    }

    pub fn handle(&self) -> RexHandle {
        self.handle.clone()
    }

    fn item_for_agent(
        &self,
        agent: &Agent,
        label: &AgentLabel,
        score: f64,
        place: Option<&str>,
    ) -> Item {
        let settings = &self.handle.inner.settings;
        let finished_title = label
            .finished
            .as_ref()
            .map(|task| format!("{task} · look at it?"));
        let base_title = label.title.clone();
        let title = finished_title.unwrap_or_else(|| base_title.clone());
        let meta = if label.dir.is_empty() {
            String::new()
        } else {
            short_folder(&label.dir, settings.agent_folder)
        };
        let row_title = if label.finished.is_some() {
            title.clone()
        } else {
            base_title
        };
        let symbol = if label.finished.is_some() {
            "bell.badge"
        } else {
            match label.status.as_str() {
                "blocked" => "exclamationmark.bubble",
                "working" | "running" => "ellipsis.circle",
                "done" => "checkmark.circle",
                _ => "pause.circle",
            }
        };
        let working = label.finished.is_none() && is_working(&label.status);
        let mut payload = json!({
            "kind": "agent",
            "terminal": agent.terminal,
            "app": label.app,
            "status": label.status,
            "state": agent.state,
            "title": label.title,
            "rowTitle": row_title,
            "message": agent.message,
            "cwd": agent.cwd,
            "dir": label.dir,
            "dirShort": meta,
            "place": label.place,
            "selfModify": label.self_modify,
            "finished": label.finished,
            "working": working,
            "blocked": label.finished.is_none() && label.status == "blocked",
            "finishedAgent": label.finished.is_some(),
            "symbol": symbol,
        });
        if let Some(place) = place {
            payload["placement"] = Value::String(place.to_owned());
        }
        Item {
            id: ItemId(format!("{PROVIDER_ID}:agent:{}", agent.terminal.block_id)),
            provider: ProviderId(PROVIDER_ID.into()),
            title,
            subtitle: Some(label.app.clone()),
            keywords: vec![label.dir.clone()],
            icon: Some(IconDescriptor::Text("•".into())),
            score,
            payload,
        }
    }

    fn status_item(&self, id: &str, title: &str, symbol: &str, busy: bool) -> Item {
        Item {
            id: ItemId(format!("{PROVIDER_ID}:status:{id}")),
            provider: ProviderId(PROVIDER_ID.into()),
            title: title.to_owned(),
            subtitle: None,
            keywords: Vec::new(),
            icon: Some(IconDescriptor::Text("•".into())),
            score: 0.0,
            payload: json!({"kind": "status", "symbol": symbol, "busy": busy, "status": id}),
        }
    }

    fn command_item(&self, score: f64) -> Item {
        Item {
            id: ItemId(COMMAND_ID.into()),
            provider: ProviderId(PROVIDER_ID.into()),
            title: COMMAND_ID.into(),
            subtitle: Some(COMMAND_DESCRIPTION.into()),
            keywords: vec![COMMAND_DESCRIPTION.into()],
            icon: Some(IconDescriptor::Text("•".into())),
            score,
            payload: json!({
                "kind": "command",
                "symbol": self.handle.inner.settings.command_symbol,
            }),
        }
    }

    fn is_scoped(query: &SearchQuery) -> bool {
        let raw = query.raw.trim_start();
        raw == COMMAND_PREFIX
            || raw
                .strip_prefix(COMMAND_PREFIX)
                .is_some_and(|rest| rest.starts_with(char::is_whitespace))
    }

    fn match_scores(query: &str, agents: &[Agent], labels: &[AgentLabel]) -> Vec<(usize, f64)> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return (0..agents.len()).map(|i| (i, 0.0)).collect();
        }
        let pattern = Pattern::parse(trimmed, CaseMatching::Ignore, Normalization::Smart);
        let mut matcher = Matcher::new(MatcherConfig::DEFAULT);
        let mut buffer = Vec::new();
        let mut scored: Vec<(usize, f64)> = agents
            .iter()
            .enumerate()
            .filter_map(|(index, _)| {
                let label = &labels[index];
                let haystack = format!("{} {}", label.title, label.dir);
                pattern
                    .score(
                        nucleo_matcher::Utf32Str::new(&haystack, &mut buffer),
                        &mut matcher,
                    )
                    .map(|score| (index, f64::from(score)))
            })
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scored
    }

    fn panel_rows(&self, query: &SearchQuery, limit: usize) -> Vec<Item> {
        let settings = &self.handle.inner.settings;
        let snapshot = self.handle.snapshot();
        match snapshot.status {
            RexListStatus::Loading => {
                return vec![self.status_item(
                    "loading",
                    "Looking for agents…",
                    "ellipsis.circle",
                    true,
                )]
                .into_iter()
                .take(limit)
                .collect();
            }
            RexListStatus::Failed(message) => {
                return vec![self.status_item("failed", &message, "xmark.octagon", false)]
                    .into_iter()
                    .take(limit)
                    .collect();
            }
            RexListStatus::Loaded => {}
        }
        if snapshot.agents.is_empty() {
            return vec![self.status_item("empty", "No agents running in Rex", "moon.zzz", false)]
                .into_iter()
                .take(limit)
                .collect();
        }
        let matches = Self::match_scores(&query.text, &snapshot.agents, &snapshot.labels);
        let total = matches.len();
        matches
            .into_iter()
            .take(limit)
            .map(|(index, matched)| {
                let score = if query.text.trim().is_empty() {
                    // Preserve fetched order through the coordinator's score sort.
                    (total - index) as f64
                } else {
                    matched
                };
                let _ = settings;
                self.item_for_agent(
                    &snapshot.agents[index],
                    &snapshot.labels[index],
                    score,
                    None,
                )
            })
            .collect()
    }

    fn root_rows(&self, query: &SearchQuery, limit: usize) -> Vec<Item> {
        let settings = &self.handle.inner.settings;
        let snapshot = self.handle.snapshot();
        if snapshot.hidden {
            return Vec::new();
        }
        let RexListStatus::Loaded = snapshot.status else {
            return Vec::new();
        };
        if snapshot.agents.is_empty() {
            return Vec::new();
        }
        let blank = query.text.trim().is_empty();
        let place = if blank {
            "lead"
        } else if settings.agents_last {
            "trail"
        } else {
            "lead"
        };
        if blank {
            let mut order: Vec<usize> = (0..snapshot.agents.len())
                .filter(|&i| snapshot.labels[i].finished.is_some())
                .collect();
            order.extend((0..snapshot.agents.len()).filter(|&i| {
                snapshot.labels[i].finished.is_none() && is_working(&snapshot.labels[i].status)
            }));
            let total = order.len();
            return order
                .into_iter()
                .take(limit)
                .enumerate()
                .map(|(position, index)| {
                    self.item_for_agent(
                        &snapshot.agents[index],
                        &snapshot.labels[index],
                        (total - position) as f64,
                        Some(place),
                    )
                })
                .collect();
        }
        let matches = Self::match_scores(&query.text, &snapshot.agents, &snapshot.labels);
        matches
            .into_iter()
            .take(limit)
            .map(|(index, score)| {
                self.item_for_agent(
                    &snapshot.agents[index],
                    &snapshot.labels[index],
                    score,
                    Some(place),
                )
            })
            .collect()
    }
}

fn terminal_from_item(item: &Item) -> Option<Terminal> {
    let value = item.payload.get("terminal")?;
    serde_json::from_value(value.clone()).ok()
}

impl Provider for RexProvider {
    fn id(&self) -> ProviderId {
        ProviderId(PROVIDER_ID.into())
    }

    fn name(&self) -> &str {
        "Rex Agents"
    }

    fn revision(&self) -> u64 {
        self.handle.revision()
    }

    fn status(&self) -> Option<String> {
        let data = self
            .handle
            .inner
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner());
        match &data.status {
            RexListStatus::Failed(message) => Some(message.clone()),
            _ => None,
        }
    }

    fn pre_ranked(&self) -> bool {
        true
    }

    fn records_usage(&self) -> bool {
        false
    }

    fn supports_preview(&self, item: &Item) -> bool {
        item.provider.0 == PROVIDER_ID
            && item.payload.get("kind").and_then(Value::as_str) == Some("agent")
    }

    fn preview_revision(&self, _item: &Item) -> u64 {
        self.handle.revision()
    }

    fn preview(&self, item: &Item, cancellation: &CancellationToken) -> Result<Option<Preview>> {
        if cancellation.is_cancelled() {
            return Ok(None);
        }
        let Some(terminal) = terminal_from_item(item) else {
            return Ok(None);
        };
        Ok(Some(match self.handle.read_output(&terminal) {
            Some(text) => Preview::Text {
                text,
                truncated: false,
            },
            None => Preview::Info("This terminal can't be read".into()),
        }))
    }

    fn search(&self, query: &SearchQuery, ctx: &SearchContext) -> Result<Vec<Item>> {
        if ctx.cancellation.is_cancelled() || ctx.limit == 0 {
            return Ok(Vec::new());
        }
        let settings = &self.handle.inner.settings;
        if !settings.in_root {
            if Self::is_scoped(query) {
                return Ok(self.panel_rows(query, ctx.limit));
            }
            let trimmed = query.text.trim();
            let visible = if trimmed.is_empty() {
                true
            } else {
                let pattern = Pattern::parse(trimmed, CaseMatching::Ignore, Normalization::Smart);
                let mut matcher = Matcher::new(MatcherConfig::DEFAULT);
                let haystack = format!("{COMMAND_ID} {COMMAND_DESCRIPTION}");
                pattern
                    .score(
                        nucleo_matcher::Utf32Str::new(&haystack, &mut Vec::new()),
                        &mut matcher,
                    )
                    .is_some()
            };
            return Ok(if visible {
                vec![self.command_item(0.0)]
            } else {
                Vec::new()
            });
        }
        Ok(self.root_rows(query, ctx.limit))
    }

    fn actions(&self, item: &Item) -> Vec<Action> {
        if item.provider.0 != PROVIDER_ID {
            return Vec::new();
        }
        match item.payload.get("kind").and_then(Value::as_str) {
            Some("agent") => vec![
                Action {
                    id: ActionId("show".into()),
                    title: "Show in Rex".into(),
                },
                Action {
                    id: ActionId("close".into()),
                    title: "Close in Rex".into(),
                },
            ],
            Some("command") => vec![Action {
                id: ActionId("open".into()),
                title: "Open Rex agents".into(),
            }],
            _ => Vec::new(),
        }
    }

    fn activate(&self, item: &Item, action: &Action) -> Result<ActionOutcome> {
        if item.provider.0 != PROVIDER_ID {
            bail!("item is not a Rex result");
        }
        match item
            .payload
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "command" if action.id.0 == "open" => {
                Ok(ActionOutcome::SetQuery(format!("{COMMAND_PREFIX} ")))
            }
            "agent" => {
                let Some(terminal) = terminal_from_item(item) else {
                    bail!("Rex agent row has no terminal");
                };
                match action.id.0.as_str() {
                    "show" => {
                        self.handle.opened(&terminal.block_id);
                        self.handle.show_async(terminal);
                        Ok(ActionOutcome::Close)
                    }
                    "close" => {
                        self.handle.close_async(terminal);
                        Ok(ActionOutcome::RefreshSearch)
                    }
                    _ => bail!("unsupported Rex action: {}", action.id.0),
                }
            }
            _ => bail!("Rex row has no actions"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::SearchContext;
    use crate::rex::cli::{RexReply, Runner};
    use crate::rex::runs::PendingList;
    use serde_json::json;
    use std::path::Path;

    fn settings(in_root: bool, agents_last: bool) -> RexSettings {
        let mut config = Config::default();
        config.extensions.rex.enabled = true;
        config.extensions.rex.in_root = in_root;
        config.search.agents_last = agents_last;
        let mut settings = RexSettings::from_config(&config, None);
        settings.state_dir = None;
        settings
    }

    fn agent(block: &str, state: &str, title: &str, dir: &str, session: &str) -> Agent {
        Agent {
            terminal: Terminal {
                session_id: format!("session:{session}"),
                session_label: session.into(),
                window_id: "window:1".into(),
                window_label: "W".into(),
                block_id: block.into(),
            },
            app: "claude".into(),
            state: state.into(),
            cwd: Some(dir.into()),
            title: Some(title.into()),
            message: None,
        }
    }

    fn ctx(limit: usize) -> SearchContext {
        SearchContext {
            generation: 1,
            cancellation: CancellationToken::default(),
            limit,
        }
    }

    fn q(raw: &str, text: &str) -> SearchQuery {
        SearchQuery {
            raw: raw.into(),
            text: text.into(),
        }
    }

    fn seeded_handle(agents: Vec<Agent>) -> RexHandle {
        let handle = RexHandle::new(settings(true, true), None);
        {
            let mut data = handle.inner.data.write().unwrap();
            data.status = RexListStatus::Loaded;
            data.revision = 1;
            data.fetched = Some(agents.clone());
            data.labels = agents
                .iter()
                .map(|agent| label_for(agent, None, &data.pending, &data.runs))
                .collect();
            data.agents = agents;
        }
        handle
    }

    #[test]
    fn label_and_short_folder_rules_apply_to_agent_rows() {
        let agent = agent(
            "block:1",
            "working",
            "Fix login",
            "/Users/me/project",
            "eager-moor",
        );
        let mut pending = PendingList::default();
        let mut runs = SelfModifyRuns::default();
        let label = label_for(&agent, Some("/Users/me"), &pending, &runs);
        assert_eq!(label.title, "Fix login");
        assert_eq!(label.dir, "~/project");
        assert_eq!(label.place, "eager-moor");
        assert!(!label.self_modify);

        runs.add("block:1", "task", None, 0);
        runs.runs[0].finished = true;
        let label = label_for(&agent, Some("/Users/me"), &pending, &runs);
        assert!(label.self_modify);
        assert_eq!(label.finished.as_deref(), Some("task"));

        runs.runs.clear();
        let id = pending.starting("task", "claude", "", true, 0);
        pending.started(
            id,
            Some(Terminal {
                block_id: "block:1".into(),
                ..Default::default()
            }),
        );
        let label = label_for(&agent, Some("/Users/me"), &pending, &runs);
        // home pending is not self-modify.
        assert!(!label.self_modify);
    }

    #[test]
    fn blank_root_shows_finished_then_working_and_filters_idle_blocked_done() {
        let agents = vec![
            agent("block:1", "blocked", "blocked one", "/a", "a"),
            agent("block:2", "working", "working one", "/b", "b"),
            agent("block:3", "done", "done one", "/c", "c"),
            agent("block:4", "running", "running one", "/d", "d"),
            agent("block:5", "idle", "idle one", "/e", "e"),
        ];
        let handle = seeded_handle(agents);
        // Mark the done agent as a finished self-modify run so it leads.
        {
            let mut data = handle.inner.data.write().unwrap();
            data.runs.add("block:3", "finished task", None, 0);
            data.runs.runs[0].finished = true;
            data.labels = data
                .agents
                .iter()
                .map(|a| label_for(a, None, &data.pending, &data.runs))
                .collect();
        }
        let provider = RexProvider::from_handle(handle);
        let rows = provider.search(&q("", ""), &ctx(50)).unwrap();
        let ids: Vec<_> = rows.iter().map(|item| item.title.as_str()).collect();
        assert_eq!(
            ids,
            vec!["finished task · look at it?", "working one", "running one"]
        );
        for row in &rows {
            assert_eq!(row.payload["placement"], "lead");
            assert_eq!(row.payload["kind"], "agent");
        }
        // The finished row is working=false; the working rows spin.
        assert_eq!(rows[0].payload["working"], false);
        assert_eq!(rows[1].payload["working"], true);
        assert_eq!(rows[1].payload["symbol"], "ellipsis.circle");
        assert_eq!(rows[0].payload["symbol"], "bell.badge");
    }

    #[test]
    fn typed_search_matches_title_and_dir_and_places_lead_or_trail() {
        let agents = vec![
            agent("block:1", "blocked", "Fix login", "/proj/alpha", "a"),
            agent("block:2", "idle", "Write docs", "/proj/beta", "b"),
        ];
        let provider = RexProvider::from_handle(seeded_handle(agents));
        let rows = provider.search(&q("login", "login"), &ctx(50)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].payload["placement"], "trail");
        let rows = provider.search(&q("beta", "beta"), &ctx(50)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Write docs");
        assert_eq!(rows[0].keywords, vec!["/proj/beta"]);

        // agents_last=false puts matches in the lead group.
        let mut settings = settings(true, false);
        settings.state_dir = None;
        let handle = RexHandle::new(settings, None);
        {
            let mut data = handle.inner.data.write().unwrap();
            data.status = RexListStatus::Loaded;
            data.agents = vec![agent("block:1", "blocked", "Fix login", "/proj/alpha", "a")];
            data.labels = data
                .agents
                .iter()
                .map(|a| label_for(a, None, &data.pending, &data.runs))
                .collect();
        }
        let provider = RexProvider::from_handle(handle);
        let rows = provider.search(&q("login", "login"), &ctx(50)).unwrap();
        assert_eq!(rows[0].payload["placement"], "lead");
    }

    #[test]
    fn hidden_toggle_hides_root_rows_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = settings(true, true);
        settings.state_dir = Some(dir.path().to_path_buf());
        let handle = RexHandle::new(settings.clone(), None);
        {
            let mut data = handle.inner.data.write().unwrap();
            data.status = RexListStatus::Loaded;
            data.agents = vec![agent("b", "working", "T", "/x", "s")];
            data.labels = data
                .agents
                .iter()
                .map(|a| label_for(a, None, &data.pending, &data.runs))
                .collect();
        }
        let provider = RexProvider::from_handle(handle.clone());
        assert_eq!(provider.search(&q("", ""), &ctx(10)).unwrap().len(), 1);
        assert!(handle.toggle_hidden());
        assert!(provider.search(&q("", ""), &ctx(10)).unwrap().is_empty());
        // Reloading from disk keeps the hidden bit.
        let reloaded = RexHandle::new(settings, None);
        assert!(reloaded.hidden());
    }

    #[test]
    fn in_root_false_shows_command_in_root_and_panel_states() {
        let provider = RexProvider::from_handle(RexHandle::new(settings(false, true), None));
        let rows = provider.search(&q("", ""), &ctx(10)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id.0, COMMAND_ID);
        assert_eq!(rows[0].payload["kind"], "command");
        assert_eq!(provider.actions(&rows[0])[0].id.0, "open");
        assert_eq!(provider.actions(&rows[0])[0].title, "Open Rex agents");
        // Non-matching text hides the command.
        assert!(
            provider
                .search(&q("zzz", "zzz"), &ctx(10))
                .unwrap()
                .is_empty()
        );
        // Typing the command id routes to the scoped panel.
        let panel = provider.search(&q("rex:agents ", ""), &ctx(10)).unwrap();
        assert_eq!(panel.len(), 1);
        assert_eq!(panel[0].title, "Looking for agents…");
        assert_eq!(panel[0].payload["kind"], "status");
    }

    #[test]
    fn in_root_false_panel_failed_empty_and_list_content() {
        let handle = RexHandle::new(settings(false, true), None);
        let provider = RexProvider::from_handle(handle.clone());
        {
            let mut data = handle.inner.data.write().unwrap();
            data.status = RexListStatus::Failed(STOPPED.into());
        }
        let rows = provider.search(&q("rex:agents", ""), &ctx(10)).unwrap();
        assert_eq!(rows[0].title, STOPPED);
        assert_eq!(rows[0].payload["symbol"], "xmark.octagon");

        {
            let mut data = handle.inner.data.write().unwrap();
            data.status = RexListStatus::Loaded;
            data.agents.clear();
            data.labels.clear();
        }
        let rows = provider.search(&q("rex:agents", ""), &ctx(10)).unwrap();
        assert_eq!(rows[0].title, "No agents running in Rex");
        assert_eq!(rows[0].payload["symbol"], "moon.zzz");

        let agents = vec![
            agent("b", "working", "B", "/b", "s"),
            agent("a", "idle", "A", "/a", "s"),
        ];
        {
            let mut data = handle.inner.data.write().unwrap();
            data.agents = agents;
            data.labels = data
                .agents
                .iter()
                .map(|a| label_for(a, None, &data.pending, &data.runs))
                .collect();
        }
        let rows = provider.search(&q("rex:agents", ""), &ctx(10)).unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| row.title.as_str())
                .collect::<Vec<_>>(),
            vec!["B", "A"]
        );
        let rows = provider.search(&q("rex:agents a", "a"), &ctx(10)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "A");
    }

    #[test]
    fn registry_once_only_and_unchanged_snapshots_do_not_bump_revision() {
        let handle = RexHandle::new(settings(true, true), None);
        let agents = vec![agent("b", "working", "T", "/x", "s")];
        assert!(handle.update(Some(agents.clone())));
        let rev = handle.revision();
        assert!(!handle.update(Some(agents.clone())));
        assert_eq!(handle.revision(), rev);
        assert!(handle.toggle_hidden() && handle.revision() == rev + 1);
    }

    struct FixtureRunner {
        methods: HashMap<(String, String), Value>,
        calls: Mutex<Vec<Vec<String>>>,
    }
    impl Runner for FixtureRunner {
        fn run(&self, _: &Path, args: &[String], _: bool) -> RexReply {
            self.calls.lock().unwrap().push(args.to_vec());
            if args.iter().any(|a| a == "session.list") {
                return RexReply {
                    ok: true,
                    data: b"{\"sessions\":[{\"session_id\":\"session:1\"}]}".to_vec(),
                };
            }
            if args.iter().any(|a| a == "session.view") {
                return RexReply {
                    ok: true,
                    data: json!({
                        "session_id":"session:1","label":"s","windows":[{
                            "window_id":"w","label":"W","layers":[{"blocks":[
                                {"block_id":"block:1","creator_name":"x.terminal"}
                            ]}]
                        }]
                    })
                    .to_string()
                    .into_bytes(),
                };
            }
            if let Some(payload) = args.last()
                && let Ok(value) = serde_json::from_str::<Value>(payload)
                && let (Some(block), Some(method)) = (
                    value.get("block_id").and_then(Value::as_str),
                    value.get("method").and_then(Value::as_str),
                )
                && let Some(reply) = self.methods.get(&(block.into(), method.into()))
            {
                return RexReply {
                    ok: true,
                    data: reply.to_string().into_bytes(),
                };
            }
            RexReply::default()
        }
    }

    #[test]
    fn refresh_failure_and_server_stopped_states_report_config_messages() {
        let runner = Arc::new(FixtureRunner {
            methods: HashMap::new(),
            calls: Mutex::new(Vec::new()),
        });
        let client = RexClient::with_runner("/fake/rex", runner, None, vec![]);
        let mut settings = settings(true, true);
        settings.state_dir = None;
        let handle = RexHandle::new(settings, Some(client));
        // Server list fails? FixtureRunner succeeds; make a failing one.
        let failing = Arc::new(FixtureRunner {
            methods: HashMap::new(),
            calls: Mutex::new(Vec::new()),
        });
        struct Failing;
        impl Runner for Failing {
            fn run(&self, _: &Path, _: &[String], _: bool) -> RexReply {
                RexReply::default()
            }
        }
        let client = RexClient::with_runner("/fake/rex", Arc::new(Failing), None, vec![]);
        let handle2 = RexHandle::new(handle.settings().clone(), Some(client));
        assert!(handle2.refresh_now());
        assert_eq!(
            handle2.snapshot().status,
            RexListStatus::Failed(STOPPED.into())
        );
        assert!(!handle2.refresh_now());
        drop(failing);
    }

    #[test]
    fn fetch_pipeline_polls_through_provider_and_reports_not_stopped() {
        let mut methods = HashMap::new();
        methods.insert(
            ("block:1".into(), "program_status".into()),
            json!({"records":[{"state":"working","app":"claude","updated_at":"t"}]}),
        );
        methods.insert(
            ("block:1".into(), "process".into()),
            json!({"foreground":{"cwd":"/x"}}),
        );
        methods.insert(
            ("block:1".into(), "title".into()),
            json!({"title":"Fix it"}),
        );
        let runner = Arc::new(FixtureRunner {
            methods,
            calls: Mutex::new(Vec::new()),
        });
        let client = RexClient::with_runner("/fake/rex", runner, None, vec![]);
        let mut settings = settings(true, true);
        settings.state_dir = None;
        let handle = RexHandle::new(settings, Some(client));
        assert!(handle.refresh_now());
        let snap = handle.snapshot();
        assert_eq!(snap.status, RexListStatus::Loaded);
        assert_eq!(snap.agents.len(), 1);
        assert_eq!(snap.agents[0].title.as_deref(), Some("Fix it"));
        let provider = RexProvider::from_handle(handle);
        let rows = provider.search(&q("", ""), &ctx(10)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].payload["terminal"]["blockId"], "block:1");
    }

    struct FakeNotifier(Mutex<Vec<(String, Notice)>>);
    impl Notifier for FakeNotifier {
        fn notify(&self, pane: &str, notice: &Notice) {
            self.0.lock().unwrap().push((pane.into(), notice.clone()));
        }
    }

    #[test]
    fn self_modify_pending_start_new_and_watch_finish_notification() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("Cargo.toml"), "[package]\nname='x'\n").unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        struct SelfModifyRunner {
            calls: Arc<Mutex<Vec<Vec<String>>>>,
            state: Mutex<&'static str>,
        }
        impl Runner for SelfModifyRunner {
            fn run(&self, _: &Path, args: &[String], _: bool) -> RexReply {
                self.calls.lock().unwrap().push(args.to_vec());
                if args.first().map(String::as_str) == Some("new") {
                    return RexReply {
                        ok: true,
                        data: json!({
                            "session_id":"session:s",
                            "initial_windows":[{"window_id":"window:w","block_ids":["block:b"],"revision":1}]
                        })
                        .to_string()
                        .into_bytes(),
                    };
                }
                if args.iter().any(|a| a == "session.list") {
                    return RexReply {
                        ok: true,
                        data: json!({"sessions":[{"session_id":"session:s"}]})
                            .to_string()
                            .into_bytes(),
                    };
                }
                if args.iter().any(|a| a == "session.view") {
                    return RexReply {
                        ok: true,
                        data: json!({
                            "session_id":"session:s","label":"self-modify","windows":[{
                                "window_id":"window:w","label":"W","layers":[{"blocks":[
                                    {"block_id":"block:b","creator_name":"x.terminal"}
                                ]}]
                            }]
                        })
                        .to_string()
                        .into_bytes(),
                    };
                }
                if let Some(payload) = args.last()
                    && let Ok(value) = serde_json::from_str::<Value>(payload)
                {
                    if value.get("method").and_then(Value::as_str) == Some("program_status") {
                        return RexReply {
                            ok: true,
                            data: json!({"records":[{"state":*self.state.lock().unwrap(),"app":"claude","msg":"done"}]})
                                .to_string()
                                .into_bytes(),
                        };
                    }
                    if value.get("method").and_then(Value::as_str) == Some("process") {
                        return RexReply {
                            ok: true,
                            data: json!({"foreground":{"cwd":"/x"}}).to_string().into_bytes(),
                        };
                    }
                }
                if args.last().map(String::as_str)
                    == Some("{\"block_id\":\"block:b\",\"method\":\"title\"}")
                {
                    return RexReply {
                        ok: true,
                        data: b"{\"title\":\"Fix the failing tests\"}".to_vec(),
                    };
                }
                RexReply::default()
            }
        }
        let runner = Arc::new(SelfModifyRunner {
            calls: calls.clone(),
            state: Mutex::new("working"),
        });
        let client =
            RexClient::with_runner("/fake/rex", runner.clone(), None, vec!["claude".into()]);
        let mut settings = settings(true, true);
        settings.state_dir = Some(temp.path().join("state"));
        settings.self_modify.self_modify_dir = project.to_string_lossy().into_owned();
        settings.self_modify.self_modify_model = "opus".into();
        let notifier = Arc::new(FakeNotifier(Mutex::new(Vec::new())));
        let handle = RexHandle::with_notifier(settings, Some(client), notifier.clone());
        handle.inner.data.write().unwrap().fetched = Some(Vec::new());
        // Pending appears immediately when `start` creates it; here we drive
        // the blocking start and inspect the resulting run/pending handoff.
        let made = handle
            .start_self_modify_blocking("Fix tests")
            .unwrap()
            .unwrap();
        assert_eq!(made.block_id, "block:b");
        let pending = handle.pending_for_pane("block:b").unwrap();
        assert_eq!(pending.agent.state, "working");
        assert!(handle.runs_for_pane("block:b").is_some());
        let new_call = calls
            .lock()
            .unwrap()
            .iter()
            .find(|args| args.first().map(String::as_str) == Some("new"))
            .cloned()
            .unwrap();
        assert_eq!(new_call[0], "new");
        assert!(new_call.contains(&"--model".to_owned()));
        assert!(new_call.contains(&"--append-system-prompt".to_owned()));
        assert_eq!(new_call.last().unwrap(), "Fix tests");

        // State still working: no notice, run stays unfinished.
        assert!(handle.watch_once().is_empty());
        assert!(!handle.runs_for_pane("block:b").unwrap().finished);
        // Transition to done: one notice, finished run, pending pruned.
        *runner.state.lock().unwrap() = "done";
        let notices = handle.watch_once();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].0, "block:b");
        assert_eq!(
            notices[0].1.title,
            "Self-modify done: Fix the failing tests"
        );
        assert_eq!(notifier.0.lock().unwrap().len(), 1);
        assert!(handle.runs_for_pane("block:b").unwrap().finished);
        assert!(handle.pending_for_pane("block:b").is_none());
        // Second watch does not report it again; watching list is empty.
        assert!(handle.watch_once().is_empty());
        assert!(notifier.0.lock().unwrap().len() == 1);
    }

    #[test]
    fn start_self_modify_requires_source_and_cli() {
        let mut settings = settings(true, true);
        settings.state_dir = None;
        settings.self_modify.self_modify_dir = "/definitely/not/here".into();
        let handle = RexHandle::new(settings.clone(), None);
        let err = handle.start_self_modify_blocking("task").unwrap_err();
        assert!(err.contains("Raymarch's source isn't at /definitely/not/here"));

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "x").unwrap();
        settings.self_modify.self_modify_dir = dir.path().to_string_lossy().into_owned();
        settings.self_modify.self_modify_rex = dir
            .path()
            .join("missing-rex")
            .to_string_lossy()
            .into_owned();
        settings.state_dir = None;
        let handle = RexHandle::new(settings, None);
        assert_eq!(
            handle.start_self_modify_blocking("task").unwrap_err(),
            "Rex's command-line tool wasn't found; set extensions.raymarch.self_modify_rex"
        );
    }

    #[test]
    fn start_failure_restores_error_and_success_without_terminal_adds_no_run() {
        struct NewRunner {
            reply: RexReply,
        }
        impl Runner for NewRunner {
            fn run(&self, _: &Path, args: &[String], _: bool) -> RexReply {
                if args.first().map(String::as_str) == Some("new") {
                    self.reply.clone()
                } else {
                    RexReply::default()
                }
            }
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "x").unwrap();
        let mut settings = settings(true, true);
        settings.state_dir = Some(dir.path().join("state"));
        settings.self_modify.self_modify_dir = dir.path().to_string_lossy().into_owned();

        let failing = RexHandle::new(
            settings.clone(),
            Some(RexClient::with_runner(
                "/fake/rex",
                Arc::new(NewRunner {
                    reply: RexReply {
                        ok: false,
                        data: b"boom".to_vec(),
                    },
                }),
                None,
                vec![],
            )),
        );
        assert_eq!(
            failing.start_self_modify_blocking("task").unwrap_err(),
            "Rex didn't start the agent: boom"
        );
        assert!(failing.runs_for_pane("block:b").is_none());

        let no_terminal = RexHandle::new(
            settings,
            Some(RexClient::with_runner(
                "/fake/rex",
                Arc::new(NewRunner {
                    reply: RexReply {
                        ok: true,
                        data: b"{}".to_vec(),
                    },
                }),
                None,
                vec![],
            )),
        );
        assert_eq!(
            no_terminal.start_self_modify_blocking("task").unwrap(),
            None
        );
        assert!(no_terminal.inner.data.read().unwrap().runs.runs.is_empty());
    }
}
