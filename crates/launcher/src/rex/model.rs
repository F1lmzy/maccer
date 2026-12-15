//! Pure Rex models shared by discovery, parsing, rows and self-modify state.
//!
//! The state vocabulary is deliberately open: Rex reports `idle`, `working`,
//! `done`, `blocked` and `error`, while maccer adds the synthetic `running`
//! state for a known foreground program that has not reported a status yet.
//! Unknown states stay strings rather than failing deserialization.

use serde::{Deserialize, Serialize};

/// One terminal pane discovered in a Rex session view.
#[derive(Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Terminal {
    pub session_id: String,
    pub session_label: String,
    pub window_id: String,
    pub window_label: String,
    pub block_id: String,
}

/// One Rex agent row. `state`, `app` and `cwd` come from the newest
/// `program_status` report (or the known-program fallback); `title` is the
/// cleaned terminal title with the Claude transcript fallback applied.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub terminal: Terminal,
    pub app: String,
    pub state: String,
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub message: Option<String>,
}

impl Agent {
    /// Stand-in row for a self-modify start that Rex has not reported yet.
    pub fn starting(
        app: impl Into<String>,
        task: impl Into<String>,
        cwd: &str,
        terminal: Option<Terminal>,
        id: u64,
    ) -> Self {
        let terminal = terminal.unwrap_or_else(|| Terminal {
            session_id: String::new(),
            session_label: String::new(),
            window_id: String::new(),
            window_label: String::new(),
            block_id: format!("starting:{id}"),
        });
        Self {
            terminal,
            app: app.into(),
            state: "working".into(),
            cwd: (!cwd.is_empty()).then(|| cwd.to_owned()),
            title: Some(task.into()),
            message: None,
        }
    }
}

/// Presentation fields derived from an agent and self-modify state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentLabel {
    pub title: String,
    pub dir: String,
    pub app: String,
    pub status: String,
    pub place: String,
    pub self_modify: bool,
    pub finished: Option<String>,
}

/// State rank used for the fetched-agent order and display.
pub fn rank(state: &str) -> u8 {
    match state {
        "blocked" => 0,
        "working" | "running" => 1,
        "done" => 2,
        _ => 3,
    }
}

pub fn is_working(state: &str) -> bool {
    matches!(state, "working" | "running")
}

/// Sort agents blocked first, then working/running, done and everything else,
/// with session label and block ID as deterministic tie breakers.
pub fn sort_agents(agents: &mut [Agent]) {
    agents.sort_by(|a, b| {
        rank(&a.state)
            .cmp(&rank(&b.state))
            .then_with(|| a.terminal.session_label.cmp(&b.terminal.session_label))
            .then_with(|| a.terminal.block_id.cmp(&b.terminal.block_id))
    });
}

/// Shorten a folder path for display relative to `home`.
pub fn folder(path: &str, home: &str) -> String {
    if path == home {
        return "~".into();
    }
    let prefix = format!("{home}/");
    match path.strip_prefix(&prefix) {
        Some(rest) => format!("~/{rest}"),
        None => path.to_owned(),
    }
}

/// Directory shown on the right of an agent row, or the session label when
/// the foreground cwd is unknown.
pub fn agent_dir(cwd: Option<&str>, session_label: &str, home: Option<&str>) -> String {
    match cwd {
        Some(cwd) => match home {
            Some(home) => folder(cwd, home),
            None => cwd.to_owned(),
        },
        None => session_label.to_owned(),
    }
}

/// Shorten a folder label to its last path component, then to `limit` chars.
/// A limit of zero disables shortening entirely.
pub fn short_folder(folder: &str, limit: usize) -> String {
    if limit == 0 {
        return folder.to_owned();
    }
    let count = folder.chars().count();
    if count <= limit {
        return folder.to_owned();
    }
    let last = folder.rsplit('/').next().unwrap_or(folder);
    if last.chars().count() <= limit {
        return last.to_owned();
    }
    if limit <= 1 {
        return "…".into();
    }
    let keep = limit - 1;
    let prefix: String = last.chars().take(keep).collect();
    format!("{prefix}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_rank_and_working_predicate() {
        assert!(rank("blocked") < rank("working"));
        assert_eq!(rank("working"), rank("running"));
        assert!(rank("running") < rank("done"));
        assert!(rank("done") < rank("idle"));
        assert_eq!(rank("error"), 3);
        assert_eq!(rank("something-new"), 3);
        assert!(is_working("working"));
        assert!(is_working("running"));
        assert!(!is_working("idle"));
    }

    #[test]
    fn folder_shortens_only_paths_under_home() {
        assert_eq!(folder("/Users/me", "/Users/me"), "~");
        assert_eq!(folder("/Users/me/src", "/Users/me"), "~/src");
        assert_eq!(folder("/Users/other", "/Users/me"), "/Users/other");
        assert_eq!(folder("/Users/me-other", "/Users/me"), "/Users/me-other");
        assert_eq!(
            agent_dir(None, "eager-moor", Some("/Users/me")),
            "eager-moor"
        );
        assert_eq!(
            agent_dir(Some("/Users/me/p"), "eager-moor", Some("/Users/me")),
            "~/p"
        );
    }

    #[test]
    fn short_folder_limit_cases() {
        assert_eq!(short_folder("/a/very/long/path", 0), "/a/very/long/path");
        assert_eq!(short_folder("/a/b", 12), "/a/b");
        assert_eq!(short_folder("/a/very/long/path", 4), "path");
        assert_eq!(short_folder("/a/abcdefghij", 5), "abcd…");
        assert_eq!(short_folder("/a/abcdefghij", 1), "…");
    }

    #[test]
    fn starting_agent_uses_stand_in_terminal_until_rex_reports_one() {
        let made = Agent::starting("claude", "fix tests", "", None, 7);
        assert_eq!(made.terminal.block_id, "starting:7");
        assert_eq!(made.state, "working");
        assert_eq!(made.title.as_deref(), Some("fix tests"));
        assert_eq!(made.cwd, None);
        assert_ne!(
            made.terminal.block_id,
            Agent::starting("claude", "fix tests", "", None, 8)
                .terminal
                .block_id
        );

        let terminal = Terminal {
            block_id: "block:1".into(),
            ..Default::default()
        };
        let made = Agent::starting("claude", "fix tests", "/src", Some(terminal.clone()), 9);
        assert_eq!(made.terminal, terminal);
        assert_eq!(made.cwd.as_deref(), Some("/src"));
    }

    #[test]
    fn sorting_is_stable_and_grouped_by_rank() {
        let agent = |state: &str, session: &str, block: &str| Agent {
            terminal: Terminal {
                session_label: session.into(),
                block_id: block.into(),
                ..Default::default()
            },
            app: "claude".into(),
            state: state.into(),
            cwd: None,
            title: None,
            message: None,
        };
        let mut agents = vec![
            agent("idle", "s", "b"),
            agent("done", "s", "a"),
            agent("working", "z", "a"),
            agent("blocked", "z", "a"),
            agent("working", "a", "z"),
        ];
        sort_agents(&mut agents);
        let order: Vec<_> = agents
            .iter()
            .map(|a| (a.state.as_str(), a.terminal.block_id.as_str()))
            .collect();
        assert_eq!(
            order,
            vec![
                ("blocked", "a"),
                ("working", "z"),
                ("working", "a"),
                ("done", "a"),
                ("idle", "b"),
            ]
        );
    }
}
