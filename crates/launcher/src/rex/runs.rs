//! Self-modify run state, notification text and pending rows (§13).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::model::{Agent, AgentLabel, Terminal};

/// One self-modify (or legacy home-agent) run keyed by pane / block ID.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Run {
    #[serde(rename = "session")]
    pub pane: String,
    pub task: String,
    #[serde(default)]
    pub started: bool,
    #[serde(default)]
    pub finished: bool,
    #[serde(default)]
    pub since: Option<i64>,
    #[serde(default)]
    pub kind: Option<String>,
}

/// Codable run collection persisted under `selfModifyRuns`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct SelfModifyRuns {
    pub runs: Vec<Run>,
    #[serde(rename = "sessions")]
    pub panes: Vec<String>,
}

impl<'de> Deserialize<'de> for SelfModifyRuns {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(default)]
            runs: Vec<Run>,
            #[serde(default, rename = "sessions")]
            panes: Option<Vec<String>>,
        }
        let raw = Raw::deserialize(deserializer)?;
        let panes = raw.panes.unwrap_or_else(|| {
            raw.runs
                .iter()
                .map(|run| run.pane.clone())
                .collect::<Vec<_>>()
        });
        Ok(Self {
            runs: raw.runs,
            panes,
        })
    }
}

impl SelfModifyRuns {
    pub fn from_json(text: &str) -> Self {
        serde_json::from_str(text).unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }

    pub fn add(&mut self, pane: &str, task: &str, kind: Option<&str>, now: i64) -> &Run {
        self.runs.retain(|run| run.pane != pane);
        self.runs.push(Run {
            pane: pane.to_owned(),
            task: task.to_owned(),
            started: false,
            finished: false,
            since: Some(now),
            kind: kind.map(str::to_owned),
        });
        if !self.panes.iter().any(|existing| existing == pane) {
            self.panes.push(pane.to_owned());
        }
        self.runs.last().expect("just pushed")
    }

    /// Panes of runs that have not finished yet; the watch loop polls these.
    pub fn watching(&self) -> Vec<String> {
        self.runs
            .iter()
            .filter(|run| !run.finished)
            .map(|run| run.pane.clone())
            .collect()
    }

    /// Apply a state map keyed by pane. Returns the runs that finished on this
    /// update, in run order, without reporting finished runs again.
    pub fn update(&mut self, states: &HashMap<String, String>) -> Vec<Run> {
        let mut kept = Vec::with_capacity(self.runs.len());
        let mut done = Vec::new();
        for mut run in std::mem::take(&mut self.runs) {
            if run.finished {
                kept.push(run);
                continue;
            }
            match states.get(&run.pane).map(String::as_str) {
                None => {
                    // A pane that was actually seen working and then vanishes
                    // is dropped; an unconfirmed pending run stays watchable.
                    if !run.started {
                        kept.push(run);
                    }
                }
                Some("working" | "running" | "blocked") => {
                    run.started = true;
                    kept.push(run);
                }
                Some(_) if run.started => {
                    run.finished = true;
                    done.push(run.clone());
                    kept.push(run);
                }
                Some(_) => kept.push(run),
            }
        }
        self.runs = kept;
        done
    }

    pub fn remove(&mut self, pane: &str) {
        self.runs.retain(|run| run.pane != pane);
    }

    /// Opening a finished run clears its finished row. Non-finished runs stay.
    pub fn opened(&mut self, pane: &str) -> bool {
        let Some(index) = self
            .runs
            .iter()
            .position(|run| run.pane == pane && run.finished)
        else {
            return false;
        };
        self.runs.remove(index);
        true
    }

    pub fn run(&self, pane: &str) -> Option<&Run> {
        self.runs.iter().find(|run| run.pane == pane)
    }

    /// Forget every run and remembered pane, returning the panes so the
    /// caller can close each one sequentially.
    pub fn close_all(&mut self) -> Vec<String> {
        let panes = std::mem::take(&mut self.panes);
        self.runs.clear();
        panes
    }
}

/// Text payload for one finished-run notification.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Notice {
    pub title: String,
    pub subtitle: String,
    pub body: String,
}

fn labelled(session: Option<&str>) -> Option<String> {
    let session = session?;
    let replaced: String = session
        .chars()
        .map(|c| if c == '-' || c == '_' { ' ' } else { c })
        .collect();
    let replaced = replaced.trim();
    if replaced.is_empty() {
        return None;
    }
    let mut chars = replaced.chars();
    let first = chars.next()?;
    let mut out = String::new();
    out.extend(first.to_uppercase());
    out.push_str(chars.as_str());
    Some(out)
}

fn notice_name(run: &Run, doing: Option<&str>, session: Option<&str>) -> Option<String> {
    for candidate in [doing, labelled(session).as_deref()] {
        let Some(candidate) = candidate else {
            continue;
        };
        let candidate = candidate.trim();
        if candidate.is_empty()
            || candidate == run.task
            || !candidate.chars().any(char::is_alphabetic)
        {
            continue;
        }
        return Some(candidate.to_owned());
    }
    None
}

/// Build the notification title/subtitle/body for a finished run (§13.4).
pub fn notice(
    run: &Run,
    state: &str,
    message: Option<&str>,
    doing: Option<&str>,
    session: Option<&str>,
    now: i64,
) -> Notice {
    let what = if run.kind.as_deref() == Some("home") {
        "Agent"
    } else {
        "Self-modify"
    };
    let ended = format!(
        "{what} {}",
        if state == "error" { "failed" } else { "done" }
    );
    let title = match notice_name(run, doing, session) {
        Some(name) => format!("{ended}: {name}"),
        None => ended,
    };
    let end = match run.since {
        None => "Look at it?".to_owned(),
        Some(since) => {
            let minutes = ((now - since) as f64 / 60.0).round() as i64;
            if minutes < 1 {
                "Took under a minute. Look at it?".to_owned()
            } else {
                format!("Took {minutes} min. Look at it?")
            }
        }
    };
    let mut lines = Vec::new();
    if let Some(message) = message.map(str::trim).filter(|m| !m.is_empty()) {
        lines.push(message.to_owned());
    }
    lines.push(end);
    Notice {
        title,
        subtitle: run.task.clone(),
        body: lines.join("\n"),
    }
}

/// A self-modify start that Rex has not reported in a fetch yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub id: u64,
    pub task: String,
    pub home: bool,
    pub since: i64,
    pub agent: Agent,
}

/// Pending self-modify entries, in start order with incrementing IDs.
#[derive(Clone, Debug, Default)]
pub struct PendingList {
    entries: Vec<Pending>,
    next_id: u64,
}

impl PendingList {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &[Pending] {
        &self.entries
    }

    /// Append a pending row and return its incrementing ID.
    pub fn starting(&mut self, task: &str, app: &str, dir: &str, home: bool, now: i64) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let agent = Agent::starting(app, task, dir, None, id);
        self.entries.push(Pending {
            id,
            task: task.to_owned(),
            home,
            since: now,
            agent,
        });
        id
    }

    pub fn pending(&self, pane: &str) -> Option<&Pending> {
        self.entries
            .iter()
            .find(|pending| pending.agent.terminal.block_id == pane)
    }

    /// `rex new` returned (or failed to return) a terminal. A parsed terminal
    /// replaces the pending row's stand-in terminal; otherwise the pending row
    /// is removed.
    pub fn started(&mut self, id: u64, terminal: Option<Terminal>) {
        let Some(index) = self.entries.iter().position(|pending| pending.id == id) else {
            return;
        };
        match terminal {
            Some(terminal) => self.entries[index].agent.terminal = terminal,
            None => {
                self.entries.remove(index);
            }
        }
    }

    pub fn drop_pending(&mut self, pane: &str) {
        self.entries
            .retain(|pending| pending.agent.terminal.block_id != pane);
    }

    /// Drop stale entries (older than 60 s), entries whose run finished, and
    /// entries Rex now reports as working/running/blocked.
    pub fn prune(&mut self, fetched: &[Agent], runs: &SelfModifyRuns, now: i64) {
        let states: HashMap<&str, &str> = fetched
            .iter()
            .map(|agent| (agent.terminal.block_id.as_str(), agent.state.as_str()))
            .collect();
        self.entries.retain(|pending| {
            if now.saturating_sub(pending.since) > 60 {
                return false;
            }
            let pane = pending.agent.terminal.block_id.as_str();
            if runs.run(pane).is_some_and(|run| run.finished) {
                return false;
            }
            !matches!(
                states.get(pane).copied(),
                Some("working" | "running" | "blocked")
            )
        });
    }

    /// Pending rows first (in pending order), then fetched rows, replacing any
    /// fetched agent whose block ID is still pending.
    pub fn merge(&mut self, fetched: Vec<Agent>, runs: &SelfModifyRuns, now: i64) -> Vec<Agent> {
        self.prune(&fetched, runs, now);
        let starting: Vec<Agent> = self
            .entries
            .iter()
            .map(|pending| pending.agent.clone())
            .collect();
        let panes: Vec<String> = starting
            .iter()
            .map(|agent| agent.terminal.block_id.clone())
            .collect();
        let mut merged = starting;
        merged.extend(
            fetched
                .into_iter()
                .filter(|agent| !panes.contains(&agent.terminal.block_id)),
        );
        merged
    }
}

/// Apply the self-modify color/finished overlay to a row label (§7.4).
pub fn overlay_label(
    label: &mut AgentLabel,
    pane: &str,
    pending: &PendingList,
    runs: &SelfModifyRuns,
) {
    if let Some(pending) = pending.pending(pane) {
        label.self_modify = !pending.home;
        return;
    }
    if let Some(run) = runs.run(pane) {
        label.self_modify = run.kind.is_none();
        if run.finished {
            label.finished = Some(run.task.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(block: &str, state: &str) -> Agent {
        Agent {
            terminal: Terminal {
                block_id: block.into(),
                ..Default::default()
            },
            app: "claude".into(),
            state: state.into(),
            cwd: None,
            title: None,
            message: None,
        }
    }

    fn states(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(pane, state)| ((*pane).to_owned(), (*state).to_owned()))
            .collect()
    }

    #[test]
    fn idle_before_started_stays_unfinished_then_working_then_finishes_once() {
        let mut runs = SelfModifyRuns::default();
        runs.add("block:1", "fix tests", None, 100);
        assert!(runs.update(&states(&[("block:1", "idle")])).is_empty());
        let run = runs.run("block:1").unwrap();
        assert!(!run.started && !run.finished);
        assert_eq!(run.since, Some(100));

        assert!(runs.update(&states(&[("block:1", "working")])).is_empty());
        assert!(runs.run("block:1").unwrap().started);

        let done = runs.update(&states(&[("block:1", "done")]));
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].pane, "block:1");
        assert!(runs.run("block:1").unwrap().finished);
        assert!(runs.update(&states(&[("block:1", "done")])).is_empty());
        assert_eq!(runs.runs.len(), 1);
    }

    #[test]
    fn error_finishes_like_any_non_working_state() {
        let mut runs = SelfModifyRuns::default();
        runs.add("b", "task", None, 0);
        runs.update(&states(&[("b", "running")]));
        let done = runs.update(&states(&[("b", "error")]));
        assert_eq!(done.len(), 1);
        assert!(runs.run("b").unwrap().finished);
    }

    #[test]
    fn missing_state_drops_started_runs_and_keeps_unstarted() {
        let mut runs = SelfModifyRuns::default();
        runs.add("started", "a", None, 0);
        runs.add("unstarted", "b", None, 0);
        runs.update(&states(&[("started", "working")]));
        assert!(runs.update(&HashMap::new()).is_empty());
        assert!(runs.run("started").is_none());
        assert!(runs.run("unstarted").is_some());
    }

    #[test]
    fn opened_clears_only_finished_and_close_all_returns_panes() {
        let mut runs = SelfModifyRuns::default();
        runs.add("a", "task", None, 0);
        runs.add("b", "task", None, 0);
        runs.update(&states(&[("a", "working"), ("b", "idle")]));
        runs.update(&states(&[("a", "done")]));
        assert!(!runs.opened("b"));
        assert!(runs.opened("a"));
        assert!(runs.run("a").is_none());
        assert!(runs.run("b").is_some());
        assert_eq!(runs.panes, vec!["a", "b"]);
        assert_eq!(runs.close_all(), vec!["a", "b"]);
        assert!(runs.runs.is_empty());
        assert!(runs.panes.is_empty());
    }

    #[test]
    fn legacy_json_without_panes_derives_them_from_runs() {
        let legacy =
            r#"{"runs":[{"session":"block:1","task":"t","started":true,"finished":false}]}"#;
        let runs = SelfModifyRuns::from_json(legacy);
        assert_eq!(runs.panes, vec!["block:1"]);
        assert_eq!(runs.run("block:1").unwrap().task, "t");
    }

    #[test]
    fn notice_title_and_body_variants() {
        let run = Run {
            pane: "b".into(),
            task: "Fix the tests".into(),
            started: true,
            finished: true,
            since: None,
            kind: None,
        };
        let n = notice(
            &run,
            "done",
            None,
            Some("Fix login"),
            Some("eager-moor"),
            1000,
        );
        assert_eq!(n.title, "Self-modify done: Fix login");
        assert_eq!(n.subtitle, "Fix the tests");
        assert_eq!(n.body, "Look at it?");

        let n = notice(&run, "error", Some("boom"), None, Some("eager-moor"), 1000);
        assert_eq!(n.title, "Self-modify failed: Eager moor");
        assert_eq!(n.body, "boom\nLook at it?");

        // Doing equal to the task falls through to the session label; strings
        // without letters are ignored too.
        let n = notice(
            &run,
            "done",
            Some("done!"),
            Some("Fix the tests"),
            Some("123"),
            1000,
        );
        assert_eq!(n.title, "Self-modify done");
        let n = notice(&run, "done", None, Some("—"), Some("my_session"), 1000);
        assert_eq!(n.title, "Self-modify done: My session");

        let home = Run {
            kind: Some("home".into()),
            ..run.clone()
        };
        assert_eq!(
            notice(&home, "done", None, None, None, 0).title,
            "Agent done"
        );
    }

    #[test]
    fn notice_duration_rounds_minutes() {
        let mut run = Run {
            pane: "b".into(),
            task: "t".into(),
            started: true,
            finished: true,
            since: Some(1000),
            kind: None,
        };
        assert_eq!(
            notice(&run, "done", None, None, None, 1029).body,
            "Took under a minute. Look at it?"
        );
        assert_eq!(
            notice(&run, "done", None, None, None, 1030).body,
            "Took 1 min. Look at it?"
        );
        assert_eq!(
            notice(&run, "done", None, None, None, 1090).body,
            "Took 2 min. Look at it?"
        );
        run.since = None;
        assert_eq!(
            notice(&run, "done", None, None, None, 1090).body,
            "Look at it?"
        );
    }

    #[test]
    fn pending_merge_replaces_same_pane_and_prunes_on_state_age_and_finished_run() {
        let mut pending = PendingList::default();
        let id1 = pending.starting("task 1", "claude", "/src", false, 100);
        let _id2 = pending.starting("task 2", "claude", "/src", false, 100);
        assert_eq!(pending.entries()[0].agent.terminal.block_id, "starting:1");
        let made1 = Terminal {
            block_id: "block:1".into(),
            ..Default::default()
        };
        pending.started(id1, Some(made1));
        assert_eq!(pending.entries()[0].agent.terminal.block_id, "block:1");
        assert_eq!(pending.entries()[0].agent.state, "working");

        let merged = pending.merge(
            vec![agent("block:1", "idle"), agent("block:2", "working")],
            &SelfModifyRuns::default(),
            120,
        );
        let ids: Vec<_> = merged.iter().map(|a| a.terminal.block_id.clone()).collect();
        assert_eq!(ids, vec!["block:1", "starting:2", "block:2"]);

        // A later fetch reporting block:1 working prunes its pending row, so
        // the fetched row takes over rather than being replaced.
        let merged = pending.merge(
            vec![agent("block:1", "working")],
            &SelfModifyRuns::default(),
            121,
        );
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].terminal.block_id, "starting:2");
        assert_eq!(merged[1].terminal.block_id, "block:1");

        // Pending older than 60 s is pruned; unparsed `started(_, None)` removes.
        let merged = pending.merge(vec![], &SelfModifyRuns::default(), 162);
        assert!(merged.is_empty());

        let mut pending = PendingList::default();
        let id = pending.starting("t", "claude", "", false, 0);
        pending.started(id, None);
        assert!(pending.is_empty());
    }

    #[test]
    fn pending_prunes_when_run_finished() {
        let mut pending = PendingList::default();
        let id = pending.starting("t", "claude", "", false, 0);
        pending.started(
            id,
            Some(Terminal {
                block_id: "block:9".into(),
                ..Default::default()
            }),
        );
        let mut runs = SelfModifyRuns::default();
        runs.add("block:9", "t", None, 0);
        runs.run("block:9");
        runs.runs[0].finished = true;
        let merged = pending.merge(vec![], &runs, 1);
        assert!(merged.is_empty());
        assert!(pending.is_empty());
    }

    #[test]
    fn pending_has_stand_in_terminal_with_empty_cwd_nil() {
        let mut pending = PendingList::default();
        pending.starting("task", "claude", "", false, 5);
        let entry = &pending.entries()[0];
        assert!(entry.agent.cwd.is_none());
        assert_eq!(entry.agent.title.as_deref(), Some("task"));
        assert_eq!(entry.agent.terminal.block_id, "starting:1");
    }

    #[test]
    fn overlay_label_marks_self_modify_and_finished() {
        let mut pending = PendingList::default();
        let id = pending.starting("task", "claude", "", false, 0);
        pending.started(
            id,
            Some(Terminal {
                block_id: "block:1".into(),
                ..Default::default()
            }),
        );
        let mut label = AgentLabel {
            title: "title".into(),
            dir: "t".into(),
            app: "claude".into(),
            status: "working".into(),
            place: "s".into(),
            self_modify: false,
            finished: None,
        };
        overlay_label(&mut label, "block:1", &pending, &SelfModifyRuns::default());
        assert!(label.self_modify);
        assert_eq!(label.finished, None);

        let mut runs = SelfModifyRuns::default();
        runs.add("block:2", "my task", None, 0);
        runs.runs[0].finished = true;
        let mut label = AgentLabel {
            title: "title".into(),
            dir: "t".into(),
            app: "claude".into(),
            status: "done".into(),
            place: "s".into(),
            self_modify: false,
            finished: None,
        };
        overlay_label(&mut label, "block:2", &pending, &runs);
        assert!(label.self_modify);
        assert_eq!(label.finished.as_deref(), Some("my task"));
    }
}
