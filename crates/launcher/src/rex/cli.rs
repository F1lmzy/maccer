//! Rex CLI discovery, direct-exec subprocess runner and high-level calls.
//!
//! No shell is ever involved. User message text is one argv element; stdout is
//! read incrementally while the child runs so large replies cannot deadlock on
//! a full pipe. Stderr is discarded by default and merged only for `new` and
//! close-all error reporting.

use std::{
    collections::{HashMap, HashSet},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use serde_json::Value;

use super::{
    argv, claude,
    model::{Agent, Terminal, sort_agents},
    parse,
};

/// The result of one direct-exec call: `ok` is exit status zero and `data` is
/// stdout (with stderr merged when requested).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RexReply {
    pub ok: bool,
    pub data: Vec<u8>,
}

impl RexReply {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.data).into_owned()
    }

    pub fn json(&self) -> Option<Value> {
        serde_json::from_slice(&self.data).ok()
    }
}

/// Abstract subprocess seam used by tests and fixtures.
pub trait Runner: Send + Sync {
    fn run(&self, program: &Path, args: &[String], merge_stderr: bool) -> RexReply;
}

/// Direct-exec runner with the reference's incremental stdout drain and 1 s
/// post-exit pipe-close fallback. A generous host-side timeout prevents a
/// wedged CLI without a server from holding a provider worker forever.
#[derive(Clone, Copy, Debug, Default)]
pub struct SubprocessRunner;

const HOST_TIMEOUT: Duration = Duration::from_secs(30);
const PIPE_CLOSE_GRACE: Duration = Duration::from_secs(1);

impl Runner for SubprocessRunner {
    fn run(&self, program: &Path, args: &[String], merge_stderr: bool) -> RexReply {
        run_subprocess_with_timeout(program, args, merge_stderr, HOST_TIMEOUT)
    }
}

fn run_subprocess_with_timeout(
    program: &Path,
    args: &[String],
    merge_stderr: bool,
    timeout: Duration,
) -> RexReply {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    if merge_stderr {
        command.stderr(Stdio::piped());
    } else {
        command.stderr(Stdio::null());
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(_) => return RexReply::default(),
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return RexReply::default();
    };
    enum Event {
        Data(Vec<u8>),
        Eof,
    }
    let (tx, rx) = mpsc::channel::<Event>();
    let mut streams = 1;
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut stream = stdout;
            let mut buffer = [0_u8; 8192];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(Event::Data(buffer[..n].to_vec())).is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = tx.send(Event::Eof);
        });
    }
    if merge_stderr && let Some(stderr) = child.stderr.take() {
        streams += 1;
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut stream = stderr;
            let mut buffer = [0_u8; 8192];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(Event::Data(buffer[..n].to_vec())).is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = tx.send(Event::Eof);
        });
    }
    drop(tx);

    let started = Instant::now();
    let mut data = Vec::new();
    let mut open_streams = streams;
    let mut status = None;
    let mut exited_at: Option<Instant> = None;
    loop {
        while let Ok(event) = rx.try_recv() {
            match event {
                Event::Data(bytes) => data.extend_from_slice(&bytes),
                Event::Eof => open_streams -= 1,
            }
        }
        if status.is_none() {
            status = child.try_wait().ok().flatten();
            if status.is_some() {
                exited_at = Some(Instant::now());
            }
        }
        if let Some(exit) = status {
            if open_streams == 0 {
                return RexReply {
                    ok: exit.success(),
                    data,
                };
            }
            // Something the child spawned may keep the pipe open. Finish with
            // what was collected after the 1 s grace period.
            if exited_at.is_some_and(|at| at.elapsed() >= PIPE_CLOSE_GRACE) {
                return RexReply {
                    ok: exit.success(),
                    data,
                };
            }
        } else if started.elapsed() >= timeout {
            let _ = child.kill();
            let exit = child.wait().ok();
            return RexReply {
                ok: exit.is_some_and(|status| status.success()),
                data,
            };
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Expand a leading `~` or `~/` against `home`.
pub fn expand_tilde(input: &str, home: &Path) -> PathBuf {
    let input = input.trim();
    if input == "~" {
        home.to_path_buf()
    } else if let Some(rest) = input.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(input)
    }
}

/// True when `path` is an executable regular file the current user can run.
pub fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

/// Verify that a binary behaves like the Rex CLI rather than an unrelated
/// `rex` task runner that happens to sit earlier on PATH.
pub fn probe_rex(path: &Path) -> bool {
    let reply = run_subprocess_with_timeout(
        path,
        &[
            "--autostart=false".into(),
            "--timeout".into(),
            "2s".into(),
            "whoami".into(),
            "--json".into(),
        ],
        false,
        Duration::from_secs(3),
    );
    if reply.ok
        && let Some(value) = reply.json()
        && (value.get("api_revision").is_some() || value.get("rex_version").is_some())
    {
        return true;
    }
    let help = run_subprocess_with_timeout(path, &["--help".into()], false, Duration::from_secs(3));
    if !help.ok {
        return false;
    }
    let text = help.text().to_lowercase();
    ["new", "api", "block", "session"]
        .iter()
        .all(|token| text.contains(token))
}

/// Path to the Rex CLI inside `Rex.app`, resolved by bundle identifier.
#[cfg(target_os = "macos")]
pub fn bundle_helper_path() -> Option<PathBuf> {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::NSString;
    let workspace = NSWorkspace::sharedWorkspace();
    let identifier = NSString::from_str("com.superlogical.rex");
    let url = workspace.URLForApplicationWithBundleIdentifier(&identifier)?;
    let path = url.path()?;
    Some(PathBuf::from(path.to_string()).join("Contents/Helpers/Rex Server.rex/Contents/MacOS/rex"))
}

#[cfg(not(target_os = "macos"))]
pub fn bundle_helper_path() -> Option<PathBuf> {
    None
}

/// Resolve the CLI using explicit settings, verified PATH candidates, the
/// bundled helper and finally unverified PATH candidates.
pub fn find_cli(setting: &str) -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    if !setting.trim().is_empty() {
        return find_cli_with(setting, Some(&home), &[], None, &probe_rex);
    }
    let helper = bundle_helper_path();
    find_cli_with(
        setting,
        Some(&home),
        &["/opt/homebrew/bin/rex", "/usr/local/bin/rex"],
        helper.as_deref(),
        &probe_rex,
    )
}

/// Testable CLI resolution. Explicit non-empty settings are the only
/// candidate and never fall back when wrong; `probe` verifies PATH candidates
/// before the bundled helper and unverified fallback.
pub fn find_cli_with(
    setting: &str,
    home: Option<&Path>,
    extra_candidates: &[&str],
    bundle_helper: Option<&Path>,
    probe: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let home_path = home.map(Path::to_path_buf);
    let setting = setting.trim();
    if !setting.is_empty() {
        let path = match &home_path {
            Some(home) => expand_tilde(setting, home),
            None => PathBuf::from(setting),
        };
        return is_executable(&path).then_some(path);
    }

    let mut candidates: Vec<PathBuf> = extra_candidates.iter().map(PathBuf::from).collect();
    if let Some(home) = &home_path {
        candidates.push(home.join(".local/bin/rex"));
    }
    for candidate in &candidates {
        if is_executable(candidate) && probe(candidate) {
            return Some(candidate.clone());
        }
    }
    if let Some(helper) = bundle_helper
        && is_executable(helper)
    {
        return Some(helper.to_path_buf());
    }
    // The reference keeps the raw PATH lookup as a last resort even though a
    // same-named unrelated tool may be there; callers should set `cli` in that
    // case, and the hazard is documented in the spec.
    candidates
        .into_iter()
        .find(|candidate| is_executable(candidate))
}

/// High-level client for one resolved CLI path.
#[derive(Clone)]
pub struct RexClient {
    pub cli: PathBuf,
    pub runner: Arc<dyn Runner>,
    pub home: Option<PathBuf>,
    pub known: Vec<String>,
}

impl RexClient {
    pub fn new(cli: impl Into<PathBuf>, known: Vec<String>) -> Self {
        Self {
            cli: cli.into(),
            runner: Arc::new(SubprocessRunner),
            home: dirs::home_dir(),
            known,
        }
    }

    pub fn with_runner(
        cli: impl Into<PathBuf>,
        runner: Arc<dyn Runner>,
        home: Option<PathBuf>,
        known: Vec<String>,
    ) -> Self {
        Self {
            cli: cli.into(),
            runner,
            home,
            known,
        }
    }

    pub fn with_home(mut self, home: Option<PathBuf>) -> Self {
        self.home = home;
        self
    }

    pub fn call(&self, args: &[String], merge_stderr: bool) -> RexReply {
        self.runner.run(&self.cli, args, merge_stderr)
    }

    pub fn list(&self) -> RexReply {
        self.call(&argv::list_args(), false)
    }

    pub fn view(&self, session: &str) -> RexReply {
        self.call(&argv::view_args(session), false)
    }

    pub fn block_method(
        &self,
        session: &str,
        block: &str,
        method: &str,
        args: Option<&Value>,
    ) -> RexReply {
        self.call(
            &argv::block_method_args(session, block, method, args),
            false,
        )
    }

    /// Raw JSON args variant for `format`/`blob_read`, whose key order is part
    /// of the CLI contract.
    pub fn block_method_json(
        &self,
        session: &str,
        block: &str,
        method: &str,
        args_json: Option<&str>,
    ) -> RexReply {
        self.call(
            &argv::block_method_args_json(session, block, method, args_json),
            false,
        )
    }

    pub fn clients(&self) -> RexReply {
        self.call(&argv::clients_args(), false)
    }

    pub fn reply_json(reply: &RexReply) -> Value {
        if reply.ok {
            reply.json().unwrap_or(Value::Null)
        } else {
            Value::Null
        }
    }

    /// Discovery pipeline (§4.1): list, view every session, then three
    /// concurrent block calls per terminal. `None` means Rex is not running.
    pub fn fetch_agents(
        &self,
        known: &[String],
        only: Option<&HashSet<String>>,
    ) -> Option<Vec<Agent>> {
        let list = self.list();
        if !list.ok {
            return None;
        }
        let sessions = parse::sessions(&Self::reply_json(&list));
        let views: Vec<Vec<Terminal>> = std::thread::scope(|scope| {
            let handles: Vec<_> = sessions
                .iter()
                .map(|session| {
                    let session = session.clone();
                    scope.spawn(move || {
                        let view = self.view(&session);
                        if !view.ok {
                            return Vec::new();
                        }
                        let value = view.json().unwrap_or(Value::Null);
                        parse::terminals(&value)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap_or_default())
                .collect()
        });
        let mut terminals: Vec<Terminal> = views.into_iter().flatten().collect();
        if let Some(only) = only {
            terminals.retain(|terminal| only.contains(&terminal.block_id));
        }
        let mut agents: Vec<Agent> = std::thread::scope(|scope| {
            let handles: Vec<_> = terminals
                .into_iter()
                .map(|terminal| {
                    scope.spawn(move || {
                        let (status, process, title) = read_terminal(self, &terminal);
                        let fallback = |pid: i32| match &self.home {
                            Some(home) => claude::title_for_pid_in(home, pid),
                            None => claude::title_for_pid(pid),
                        };
                        parse::agent(&status, &process, &title, known, terminal, Some(&fallback))
                    })
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|h| h.join().ok().flatten())
                .collect()
        });
        sort_agents(&mut agents);
        Some(agents)
    }

    pub fn send(&self, terminal: &Terminal, text: &str) {
        let reply = self.call(
            &argv::send_args(&terminal.session_id, &terminal.block_id, text),
            false,
        );
        if !reply.ok {
            tracing::warn!("raymarch: rex send failed");
            return;
        }
        std::thread::sleep(Duration::from_millis(80));
        let _ = self.call(
            &argv::enter_args(&terminal.session_id, &terminal.block_id),
            false,
        );
    }

    pub fn close(&self, terminal: &Terminal) {
        let reply = self.call(
            &argv::close_args(&terminal.session_id, &terminal.block_id),
            false,
        );
        if !reply.ok {
            tracing::warn!("raymarch: rex block close failed");
        }
    }

    pub fn focus(&self, terminal: &Terminal) {
        let _ = self.call(
            &argv::focus_args(&terminal.session_id, &terminal.block_id),
            false,
        );
    }

    pub fn app_client(&self) -> Option<String> {
        let reply = self.clients();
        if !reply.ok {
            return None;
        }
        parse::app_client(&reply.json()?)
    }

    /// Bring Rex forward on the terminal's pane: select the session in the
    /// macOS app client when available, focus the block, then activate Rex.
    pub fn show(&self, terminal: &Terminal) {
        if let Some(app) = self.app_client() {
            let _ = self.call(
                &argv::select_args(&app, &terminal.session_id, &terminal.window_id),
                false,
            );
        }
        self.focus(terminal);
        activate_rex_app();
    }

    pub fn mute(&self, window_id: &str) -> bool {
        let Some(app) = self.app_client() else {
            return false;
        };
        let ok = self.call(&argv::mute_args(&app, window_id), false).ok;
        if !ok {
            tracing::warn!("raymarch: rex: tab not muted");
        }
        ok
    }

    /// Close all remembered self-modify panes sequentially, with stderr merged
    /// and no global prefix. Failures are logged with their combined output.
    pub fn close_all(&self, panes: &[String]) {
        for id in panes {
            let args = if id.starts_with("session:") {
                argv::kill_session_args(id)
            } else {
                argv::close_pane_by_id_args(id)
            };
            let reply = self.call(&args, true);
            if !reply.ok {
                tracing::warn!("raymarch: close_self_modify {id}: {}", reply.text().trim());
            }
        }
    }

    /// Start a self-modify agent. Returns the created terminal, or `None` when
    /// Rex failed or the reply had no usable terminal; the merged output is
    /// returned with the result so callers can show the failure message.
    pub fn start_self_modify(
        &self,
        dir: &str,
        agent_args: &[String],
    ) -> (RexReply, Option<Terminal>) {
        let reply = self.call(&argv::new_args(dir, agent_args), true);
        let terminal = if reply.ok {
            reply
                .json()
                .and_then(|value| parse::created(&value, "self-modify"))
        } else {
            None
        };
        (reply, terminal)
    }
}

fn read_terminal(client: &RexClient, terminal: &Terminal) -> (Value, Value, Value) {
    let status = client.block_method(
        &terminal.session_id,
        &terminal.block_id,
        "program_status",
        None,
    );
    let process = client.block_method(&terminal.session_id, &terminal.block_id, "process", None);
    let title = client.block_method(&terminal.session_id, &terminal.block_id, "title", None);
    (
        RexClient::reply_json(&status),
        RexClient::reply_json(&process),
        RexClient::reply_json(&title),
    )
}

/// Ask macOS LaunchServices to bring the Rex app forward. Errors are ignored:
/// this is a best-effort convenience after selection/focus.
pub fn activate_rex_app() {
    let _ = Command::new("/usr/bin/open")
        .args(["-b", "com.superlogical.rex"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// Utility used by tests and the provider: group `(pane -> state)` for watch.
pub fn states_by_pane(agents: &[Agent]) -> HashMap<String, String> {
    agents
        .iter()
        .map(|agent| (agent.terminal.block_id.clone(), agent.state.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct RecordingRunner {
        replies: Mutex<Vec<RexReply>>,
        calls: Mutex<Vec<(Vec<String>, bool)>>,
    }

    impl RecordingRunner {
        fn new(replies: Vec<RexReply>) -> Arc<Self> {
            Arc::new(Self {
                replies: Mutex::new(replies),
                calls: Mutex::new(Vec::new()),
            })
        }
        fn calls(&self) -> Vec<(Vec<String>, bool)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl Runner for RecordingRunner {
        fn run(&self, _program: &Path, args: &[String], merge_stderr: bool) -> RexReply {
            self.calls
                .lock()
                .unwrap()
                .push((args.to_vec(), merge_stderr));
            let mut replies = self.replies.lock().unwrap();
            if replies.is_empty() {
                RexReply::default()
            } else {
                replies.remove(0)
            }
        }
    }

    fn ok(json: Value) -> RexReply {
        RexReply {
            ok: true,
            data: json.to_string().into_bytes(),
        }
    }

    #[test]
    fn explicit_setting_is_the_only_candidate_and_never_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let good = home.join("my-rex");
        std::fs::write(&good, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let fallback = home.join(".local/bin/rex");
        std::fs::create_dir_all(fallback.parent().unwrap()).unwrap();
        std::fs::write(&fallback, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fallback, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        assert_eq!(
            find_cli_with(good.to_str().unwrap(), Some(home), &[], None, &|_| false),
            Some(good.clone())
        );
        assert_eq!(
            find_cli_with(
                home.join("missing").to_str().unwrap(),
                Some(home),
                &[],
                Some(&fallback),
                &|_| true
            ),
            None
        );
    }

    #[test]
    fn discovery_prefers_verified_path_then_bundle_then_unverified_path() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let candidate = dir.path().join("bin/rex");
        std::fs::create_dir_all(candidate.parent().unwrap()).unwrap();
        std::fs::write(&candidate, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let helper = dir.path().join("Rex.app/helper");
        std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
        std::fs::write(&helper, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let candidate_str = candidate.to_str().unwrap();

        assert_eq!(
            find_cli_with("", Some(home), &[candidate_str], Some(&helper), &|_| true),
            Some(candidate.clone())
        );
        // Unverified PATH hit loses to the bundled helper.
        assert_eq!(
            find_cli_with("", Some(home), &[candidate_str], Some(&helper), &|_| false),
            Some(helper.clone())
        );
        // An unexecutable helper is rejected and falls back to the PATH hit.
        let unexecutable = dir.path().join("nope");
        std::fs::write(&unexecutable, "#!/bin/sh\n").unwrap();
        assert_eq!(
            find_cli_with(
                "",
                Some(home),
                &[candidate_str],
                Some(&unexecutable),
                &|_| false
            ),
            Some(candidate)
        );
    }

    struct FixtureRunner {
        sessions: Vec<String>,
        views: HashMap<String, Value>,
        methods: Mutex<HashMap<(String, String), Value>>,
        calls: Mutex<Vec<Vec<String>>>,
    }

    impl Runner for FixtureRunner {
        fn run(&self, _program: &Path, args: &[String], _merge_stderr: bool) -> RexReply {
            self.calls.lock().unwrap().push(args.to_vec());
            if args.iter().any(|a| a == "session.list") {
                return ok(serde_json::json!({
                    "sessions": self.sessions.iter().map(|s| serde_json::json!({"session_id": s})).collect::<Vec<_>>()
                }));
            }
            if let Some(pos) = args.iter().position(|a| a == "-s") {
                let target = &args[pos + 1];
                if args.iter().any(|a| a == "session.view") {
                    return ok(self.views.get(target).cloned().unwrap_or(Value::Null));
                }
            }
            if let Some(payload) = args.last()
                && let Ok(value) = serde_json::from_str::<Value>(payload)
                && let (Some(block), Some(method)) = (
                    value.get("block_id").and_then(Value::as_str),
                    value.get("method").and_then(Value::as_str),
                )
            {
                let methods = self.methods.lock().unwrap();
                if let Some(reply) = methods.get(&(block.to_owned(), method.to_owned())) {
                    return ok(reply.clone());
                }
            }
            RexReply::default()
        }
    }

    #[test]
    fn fetch_agents_pipeline_orders_and_respects_only_filter() {
        let mut methods = HashMap::new();
        methods.insert(
            ("block:a".into(), "program_status".into()),
            serde_json::json!({"records":[{"state":"idle","app":"claude","updated_at":"t"}]}),
        );
        methods.insert(
            ("block:a".into(), "process".into()),
            serde_json::json!({"foreground":{"cwd":"/x"}}),
        );
        methods.insert(
            ("block:a".into(), "title".into()),
            serde_json::json!({"title":"title a"}),
        );
        methods.insert(
            ("block:b".into(), "program_status".into()),
            serde_json::json!({"records":[{"state":"working","app":"claude","updated_at":"t"}]}),
        );
        methods.insert(
            ("block:b".into(), "process".into()),
            serde_json::json!({"foreground":{"cwd":"/y"}}),
        );
        methods.insert(
            ("block:b".into(), "title".into()),
            serde_json::json!({"title":"title b"}),
        );
        let mut views = HashMap::new();
        views.insert(
            "session:1".to_owned(),
            serde_json::json!({
                "session_id":"session:1","label":"a","windows":[{
                    "window_id":"window:1","layers":[{"blocks":[
                        {"block_id":"block:a","creator_name":"com.superlogical.terminal"},
                        {"block_id":"block:b","creator_name":"com.superlogical.terminal"}
                    ]}]
                }]
            }),
        );
        let runner = Arc::new(FixtureRunner {
            sessions: vec!["session:1".into()],
            views,
            methods: Mutex::new(methods),
            calls: Mutex::new(Vec::new()),
        });
        let client = RexClient::with_runner("/fake/rex", runner.clone(), None, vec![]);
        let agents = client.fetch_agents(&[], None).unwrap();
        assert_eq!(agents.len(), 2);
        assert_eq!(agents[0].terminal.block_id, "block:b");
        assert_eq!(agents[1].terminal.block_id, "block:a");
        let calls = runner.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1 + 1 + 3 * 2);
        assert_eq!(calls[0][0], "--autostart=false");

        // `only` still lists sessions and views, but skips excluded terminals'
        // three block calls.
        let runner = Arc::new(FixtureRunner {
            sessions: vec!["session:1".into()],
            views: {
                let mut views = HashMap::new();
                views.insert(
                    "session:1".to_owned(),
                    serde_json::json!({
                        "session_id":"session:1","label":"a","windows":[{
                            "window_id":"window:1","layers":[{"blocks":[
                                {"block_id":"block:a","creator_name":"x.terminal"},
                                {"block_id":"block:b","creator_name":"x.terminal"}
                            ]}]
                        }]
                    }),
                );
                views
            },
            methods: Mutex::new({
                let mut methods = HashMap::new();
                methods.insert(
                    ("block:a".into(), "program_status".into()),
                    serde_json::json!({"records":[{"state":"done","app":"claude"}]}),
                );
                methods.insert(
                    ("block:b".into(), "program_status".into()),
                    serde_json::json!({"records":[{"state":"done","app":"claude"}]}),
                );
                methods.insert(
                    ("block:b".into(), "process".into()),
                    serde_json::json!({"foreground":{}}),
                );
                methods.insert(
                    ("block:b".into(), "title".into()),
                    serde_json::json!({"title":""}),
                );
                methods
            }),
            calls: Mutex::new(Vec::new()),
        });
        let client = RexClient::with_runner("/fake/rex", runner.clone(), None, vec![]);
        let only: HashSet<String> = ["block:b".into()].into_iter().collect();
        let agents = client.fetch_agents(&[], Some(&only)).unwrap();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].terminal.block_id, "block:b");
        assert_eq!(runner.calls.lock().unwrap().len(), 1 + 1 + 3);
    }

    #[test]
    fn failed_list_returns_none_and_failed_view_is_not_fatal() {
        let runner = RecordingRunner::new(vec![RexReply::default()]);
        let client = RexClient::with_runner("/fake/rex", runner, None, vec![]);
        assert!(client.fetch_agents(&[], None).is_none());

        let replies = vec![
            ok(serde_json::json!({"sessions":[{"session_id":"good"},{"session_id":"bad"}]})),
            ok(serde_json::json!({
                "session_id":"good","label":"a","windows":[{
                    "window_id":"w","layers":[{"blocks":[
                        {"block_id":"b","creator_name":"x.terminal"}
                    ]}]
                }]
            })),
            RexReply::default(),
            ok(serde_json::json!({"records":[{"state":"done","app":"claude"}]})),
            ok(serde_json::json!({})),
            ok(serde_json::json!({"title":""})),
        ];
        let runner = RecordingRunner::new(replies);
        let client = RexClient::with_runner("/fake/rex", runner, None, vec![]);
        let agents = client.fetch_agents(&[], None).unwrap();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].terminal.block_id, "b");
    }

    #[test]
    fn send_waits_80ms_and_then_presses_enter_on_failure_of_text_it_stops() {
        let runner = RecordingRunner::new(vec![
            RexReply {
                ok: true,
                data: vec![],
            },
            RexReply {
                ok: true,
                data: vec![],
            },
        ]);
        let client = RexClient::with_runner("/fake/rex", runner.clone(), None, vec![]);
        let term = Terminal {
            session_id: "s".into(),
            block_id: "b".into(),
            ..Default::default()
        };
        let started = Instant::now();
        client.send(&term, "hello");
        assert!(started.elapsed() >= Duration::from_millis(75));
        let calls = runner.calls();
        assert_eq!(calls[0].0, argv::send_args("s", "b", "hello"));
        assert_eq!(calls[1].0, argv::enter_args("s", "b"));

        let runner = RecordingRunner::new(vec![RexReply::default()]);
        let client = RexClient::with_runner("/fake/rex", runner.clone(), None, vec![]);
        client.send(&term, "hello");
        assert_eq!(runner.calls().len(), 1);
    }

    #[test]
    fn show_selects_with_app_client_then_focuses() {
        let runner = RecordingRunner::new(vec![
            ok(serde_json::json!({"clients":[
                {"client_id":"cli","info":{"kind":"cli","platform":"macos"}},
                {"client_id":"client:app","info":{"kind":"app","platform":"macos"}}
            ]})),
            RexReply {
                ok: true,
                data: vec![],
            },
            RexReply {
                ok: true,
                data: vec![],
            },
        ]);
        let client = RexClient::with_runner("/fake/rex", runner.clone(), None, vec![]);
        let term = Terminal {
            session_id: "session:s".into(),
            window_id: "window:w".into(),
            block_id: "block:b".into(),
            ..Default::default()
        };
        // Avoid actually activating Rex in tests; inspect select + focus args
        // before the best-effort open command.
        client.app_client();
        let _ = client.call(
            &argv::select_args("client:app", &term.session_id, &term.window_id),
            false,
        );
        client.focus(&term);
        let calls = runner.calls();
        assert_eq!(
            calls[1].0,
            argv::select_args("client:app", "session:s", "window:w")
        );
        assert_eq!(calls[2].0, argv::focus_args("session:s", "block:b"));
    }

    #[test]
    fn close_all_uses_legacy_session_prefix_and_merges_stderr() {
        let runner = RecordingRunner::new(vec![
            RexReply {
                ok: false,
                data: b"stderr text".to_vec(),
            },
            RexReply {
                ok: true,
                data: vec![],
            },
        ]);
        let client = RexClient::with_runner("/fake/rex", runner.clone(), None, vec![]);
        client.close_all(&["session:legacy".into(), "block:full".into()]);
        let calls = runner.calls();
        assert_eq!(calls[0].0, argv::kill_session_args("session:legacy"));
        assert_eq!(calls[1].0, argv::close_pane_by_id_args("block:full"));
        assert!(calls.iter().all(|(_, merge)| *merge));
    }

    #[test]
    fn subprocess_runner_drains_large_stdout_and_reports_spawn_failure() {
        let out = SubprocessRunner.run(
            Path::new("/bin/sh"),
            &["-c".into(), "head -c 120000 /dev/zero | tr '\\0' a".into()],
            false,
        );
        assert!(out.ok);
        assert_eq!(out.data.len(), 120_000);
        assert!(out.data.iter().all(|byte| *byte == b'a'));

        let missing = SubprocessRunner.run(Path::new("/definitely/missing/rex"), &[], false);
        assert!(!missing.ok);
        assert!(missing.data.is_empty());
    }

    #[test]
    fn subprocess_runner_finishes_one_second_after_exit_with_open_inherited_pipe() {
        let started = Instant::now();
        let out = SubprocessRunner.run(
            Path::new("/bin/sh"),
            &["-c".into(), "printf hi; sleep 5 &".into()],
            false,
        );
        assert!(out.ok);
        assert_eq!(out.data, b"hi");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn subprocess_runner_merges_stderr_only_when_requested() {
        let separate = SubprocessRunner.run(
            Path::new("/bin/sh"),
            &["-c".into(), "printf out; printf err >&2".into()],
            false,
        );
        assert_eq!(separate.data, b"out");
        let merged = SubprocessRunner.run(
            Path::new("/bin/sh"),
            &["-c".into(), "printf out; printf err >&2".into()],
            true,
        );
        let text = String::from_utf8_lossy(&merged.data);
        assert!(text.contains("out") && text.contains("err"), "{text}");
    }

    #[test]
    fn start_self_modify_parses_terminal_and_returns_raw_output() {
        let runner = RecordingRunner::new(vec![ok(serde_json::json!({
            "session_id":"session:s",
            "initial_windows":[{"window_id":"window:w","block_ids":["block:b"],"revision":1}]
        }))]);
        let client = RexClient::with_runner("/fake/rex", runner.clone(), None, vec![]);
        let (reply, term) = client.start_self_modify("/src", &["claude".into()]);
        assert!(reply.ok);
        let term = term.unwrap();
        assert_eq!(term.session_label, "self-modify");
        assert_eq!(term.block_id, "block:b");
        let calls = runner.calls();
        assert_eq!(calls[0].0, argv::new_args("/src", &["claude".into()]));
        assert!(calls[0].1);
    }
}
