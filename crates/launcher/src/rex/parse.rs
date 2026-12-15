//! Pure JSON-to-model parsing for Rex API replies (§6).
//!
//! Missing, malformed or non-object values never panic and never throw; they
//! produce empty lists or `None`.

use serde_json::Value;

use super::model::{Agent, Terminal};
use super::title::clean_title;

/// The part of an agent derived from `program_status` and `process` replies.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentReport {
    pub state: String,
    pub app: String,
    pub cwd: Option<String>,
    pub message: Option<String>,
}

fn object(value: &Value) -> Option<&serde_json::Map<String, Value>> {
    value.as_object()
}

fn string_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `session.list` reply -> ordered `session_id` strings.
pub fn sessions(value: &Value) -> Vec<String> {
    value
        .get("sessions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|session| string_at(session, "session_id"))
        .map(str::to_owned)
        .collect()
}

/// `session.view` reply -> every terminal block under any window/layer.
pub fn terminals(view: &Value) -> Vec<Terminal> {
    let Some(session_id) = string_at(view, "session_id") else {
        return Vec::new();
    };
    let session_label = string_at(view, "label").unwrap_or_default();
    let mut found = Vec::new();
    let windows = view
        .get("windows")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    for window in windows {
        let Some(window_id) = string_at(window, "window_id") else {
            continue;
        };
        let window_label = string_at(window, "label").unwrap_or_default();
        let layers = window
            .get("layers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten();
        for layer in layers {
            let blocks = layer
                .get("blocks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten();
            for block in blocks {
                let Some(creator) = string_at(block, "creator_name") else {
                    continue;
                };
                if !creator.ends_with(".terminal") {
                    continue;
                }
                let Some(block_id) = string_at(block, "block_id") else {
                    continue;
                };
                found.push(Terminal {
                    session_id: session_id.to_owned(),
                    session_label: session_label.to_owned(),
                    window_id: window_id.to_owned(),
                    window_label: window_label.to_owned(),
                    block_id: block_id.to_owned(),
                });
            }
        }
    }
    found
}

/// Apply §6.3's status/forward-program rules.
pub fn agent_report(status: &Value, process: &Value, known: &[String]) -> Option<AgentReport> {
    let fg = process
        .get("foreground")
        .filter(|fg| object(fg).is_some())
        .cloned()
        .unwrap_or_else(|| Value::Object(Default::default()));

    let mut newest: Option<&Value> = None;
    let mut message: Option<String> = None;
    let mut message_time: Option<String> = None;

    if let Some(records) = status.get("records").and_then(Value::as_array) {
        for record in records {
            if object(record).is_none() {
                continue;
            }
            let time = string_at(record, "updated_at").unwrap_or("").to_owned();
            let replace = match newest {
                None => true,
                Some(previous) => {
                    let previous_time = string_at(previous, "updated_at").unwrap_or("");
                    time.as_str() > previous_time
                }
            };
            if replace {
                newest = Some(record);
            }
            let msg = string_at(record, "msg").unwrap_or("").trim().to_owned();
            if !msg.is_empty()
                && message_time
                    .as_deref()
                    .is_none_or(|previous_time| time.as_str() > previous_time)
            {
                message = Some(msg);
                message_time = Some(time);
            }
        }
    }

    if let Some(record) = newest
        && let Some(state) = string_at(record, "state")
    {
        let app = string_at(record, "effective_app")
            .or_else(|| string_at(record, "app"))
            .or_else(|| {
                record
                    .get("owner")
                    .and_then(|owner| string_at(owner, "name"))
            })
            .unwrap_or("agent");
        return Some(AgentReport {
            state: state.to_owned(),
            app: app.to_owned(),
            cwd: string_at(&fg, "cwd").map(str::to_owned),
            message,
        });
    }

    if let Some(name) = string_at(&fg, "name") {
        let lower = name.to_lowercase();
        if known.iter().any(|known| known == &lower) {
            return Some(AgentReport {
                state: "running".into(),
                app: name.to_owned(),
                cwd: string_at(&fg, "cwd").map(str::to_owned),
                message: None,
            });
        }
    }
    None
}

/// Full §6.3/§6.4 agent row: status, process, cleaned title and optional
/// Claude transcript fallback.
pub fn agent(
    status: &Value,
    process: &Value,
    title_reply: &Value,
    known: &[String],
    terminal: Terminal,
    claude_fallback: Option<&dyn Fn(i32) -> Option<String>>,
) -> Option<Agent> {
    let report = agent_report(status, process, known)?;
    let raw_title = string_at(title_reply, "title");
    let mut title = clean_title(raw_title, &report.app);
    if title.is_none()
        && report.app.to_lowercase().contains("claude")
        && let Some(pid) = process
            .get("foreground")
            .and_then(|fg| fg.get("pid"))
            .and_then(Value::as_i64)
        && let Ok(pid) = i32::try_from(pid)
    {
        title = claude_fallback.and_then(|fallback| fallback(pid));
    }
    Some(Agent {
        terminal,
        app: report.app,
        state: report.state,
        cwd: report.cwd,
        title,
        message: report.message,
    })
}

/// `rex new --json` reply -> created terminal, or `None` when any required
/// field is missing or malformed.
pub fn created(value: &Value, label: &str) -> Option<Terminal> {
    let session_id = string_at(value, "session_id")?;
    let window = value
        .get("initial_windows")
        .and_then(Value::as_array)?
        .first()?;
    let window_id = string_at(window, "window_id")?;
    let block_id = window
        .get("block_ids")
        .and_then(Value::as_array)?
        .first()?
        .as_str()?;
    Some(Terminal {
        session_id: session_id.to_owned(),
        session_label: label.to_owned(),
        window_id: window_id.to_owned(),
        window_label: String::new(),
        block_id: block_id.to_owned(),
    })
}

/// `client ls --json` reply -> first macOS app client's `client_id`.
pub fn app_client(value: &Value) -> Option<String> {
    for client in value
        .get("clients")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let info = client.get("info");
        if info.and_then(|i| i.get("kind")).and_then(Value::as_str) == Some("app")
            && info.and_then(|i| i.get("platform")).and_then(Value::as_str) == Some("macos")
            && let Some(id) = string_at(client, "client_id")
        {
            return Some(id.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sessions_preserve_order_and_require_string_ids() {
        assert_eq!(
            sessions(
                &json!({"sessions":[{"session_id":"session:1"},{"session_id":2},{"session_id":"session:2"}]})
            ),
            vec!["session:1", "session:2"]
        );
        assert!(sessions(&json!({})).is_empty());
        assert!(sessions(&json!({"sessions":"no"})).is_empty());
    }

    #[test]
    fn terminals_walk_all_layers_and_only_terminal_creators() {
        let view = json!({
            "session_id": "session:1",
            "label": "eager-moor",
            "windows": [{
                "window_id": "window:1",
                "label": "Window 0231d8f5",
                "layers": [
                    {"blocks": [{
                        "block_id": "block:t",
                        "creator_name": "com.superlogical.terminal"
                    }, {
                        "block_id": "block:web",
                        "creator_name": "com.other.web"
                    }]},
                    {"blocks": [{
                        "block_id": "block:floating",
                        "creator_name": "foo.terminal"
                    }]}
                ]
            }, {
                "window_id": "window:2",
                "layers": [{"blocks": [{"block_id": "missing-window"}]}]
            }, {
                "window_id": "window:3",
                "blocks": []
            }]
        });
        let got = terminals(&view);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].session_label, "eager-moor");
        assert_eq!(got[0].window_label, "Window 0231d8f5");
        assert_eq!(got[0].block_id, "block:t");
        assert_eq!(got[1].block_id, "block:floating");
        assert_eq!(got[1].window_label, "Window 0231d8f5");
        assert!(terminals(&json!({"session_id": 1})).is_empty());
    }

    #[test]
    fn created_requires_session_window_and_block_ids() {
        let reply = json!({
            "session_id": "session:1",
            "initial_windows": [{
                "window_id": "window:1",
                "block_ids": ["block:1"],
                "revision": 1
            }]
        });
        let term = created(&reply, "self-modify").unwrap();
        assert_eq!(term.session_label, "self-modify");
        assert_eq!(term.block_id, "block:1");
        assert_eq!(term.window_label, "");
        assert!(created(&json!({"session_id":"s","initial_windows":[]}), "x").is_none());
        assert!(
            created(
                &json!({"session_id":"s","initial_windows":[{"window_id":"w","block_ids":[]}]}),
                "x"
            )
            .is_none()
        );
        assert!(
            created(
                &json!({"session_id":"s","initial_windows":[{"window_id":2,"block_ids":["b"]}]}),
                "x"
            )
            .is_none()
        );
    }

    fn known(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn newest_record_wins_even_when_older_record_has_message() {
        let status = json!({"records": [
            {"state":"idle","app":"codex","updated_at":"2026-01-01T00:00:00Z"},
            {"state":"working","app":"claude","updated_at":"2026-01-01T00:00:01Z"}
        ]});
        let process = json!({"foreground":{"name":"codex","cwd":"/Users/me/p"}});
        let report = agent_report(&status, &process, &known(&["codex"])).unwrap();
        assert_eq!(report.state, "working");
        assert_eq!(report.app, "claude");
        assert_eq!(report.cwd.as_deref(), Some("/Users/me/p"));
        assert_eq!(report.message, None);
    }

    #[test]
    fn message_comes_from_newest_non_empty_trimmed_record() {
        let status = json!({"records": [
            {"state":"done","app":"claude","msg":" Tests pass ","updated_at":"2026-01-01T00:00:01Z"},
            {"state":"working","app":"claude","updated_at":"2026-01-01T00:00:02Z"},
            {"state":"working","msg":"   ","updated_at":"2026-01-01T00:00:03Z"}
        ]});
        let process = json!({"foreground":{}});
        let report = agent_report(&status, &process, &known(&[])).unwrap();
        assert_eq!(report.state, "working");
        assert_eq!(report.message.as_deref(), Some("Tests pass"));
    }

    #[test]
    fn ties_keep_earlier_record_and_missing_time_sorts_earliest() {
        let status = json!({"records": [
            {"state":"blocked","app":"first","updated_at":"2026-01-01T00:00:01Z"},
            {"state":"done","app":"second","updated_at":"2026-01-01T00:00:01Z"},
            {"state":"working","app":"none"}
        ]});
        let report = agent_report(&status, &json!({}), &known(&[])).unwrap();
        assert_eq!(report.state, "blocked");
        assert_eq!(report.app, "first");
    }

    #[test]
    fn record_without_state_falls_back_to_known_matching_case_insensitively() {
        let status = json!({"records": [{"app":"stale","updated_at":"t"}]});
        let process = json!({"foreground":{"name":"Codex","cwd":"/x"}});
        let report = agent_report(&status, &process, &known(&["codex"])).unwrap();
        assert_eq!(report.state, "running");
        assert_eq!(report.app, "Codex");
        assert_eq!(report.cwd.as_deref(), Some("/x"));
        assert_eq!(report.message, None);

        let process = json!({"foreground":{"name":"zsh"}});
        assert_eq!(agent_report(&json!({}), &process, &known(&["codex"])), None);
    }

    #[test]
    fn app_precedence_and_idle_status_does_not_fall_back() {
        let status = json!({"records": [{
            "state":"idle",
            "effective_app":"eff",
            "app":"app",
            "owner":{"name":"owner"},
            "updated_at":"t"
        }]});
        let process = json!({"foreground":{"name":"claude"}});
        let report = agent_report(&status, &process, &known(&["claude"])).unwrap();
        assert_eq!(report.state, "idle");
        assert_eq!(report.app, "eff");
        let report = agent_report(
            &json!({"records":[{"state":"idle","app":"app","owner":{"name":"owner"}}]}),
            &json!({}),
            &known(&[]),
        )
        .unwrap();
        assert_eq!(report.app, "app");
        let report = agent_report(
            &json!({"records":[{"state":"idle","owner":{"name":"owner"}}]}),
            &json!({}),
            &known(&[]),
        )
        .unwrap();
        assert_eq!(report.app, "owner");
        let report = agent_report(
            &json!({"records":[{"state":"idle"}]}),
            &json!({}),
            &known(&[]),
        )
        .unwrap();
        assert_eq!(report.app, "agent");
    }

    #[test]
    fn agent_cleans_title_and_uses_claude_fallback_only_when_needed() {
        let status = json!({"records": [{"state":"working","app":"claude","updated_at":"t"}]});
        let process = json!({"foreground":{"pid":42,"name":"node","cwd":"/x"}});
        let term = Terminal {
            block_id: "b".into(),
            ..Default::default()
        };
        let clean = agent(
            &status,
            &process,
            &json!({"title":"✳ Fix login"}),
            &known(&[]),
            term.clone(),
            Some(&|_| Some("transcript".into())),
        )
        .unwrap();
        assert_eq!(clean.title.as_deref(), Some("Fix login"));

        let fallback = agent(
            &status,
            &process,
            &json!({"title":"claude"}),
            &known(&[]),
            term.clone(),
            Some(&|pid| (pid == 42).then(|| "Transcript title".into())),
        )
        .unwrap();
        assert_eq!(fallback.title.as_deref(), Some("Transcript title"));

        let non_claude = json!({"records": [{"state":"working","app":"codex","updated_at":"t"}]});
        let used = std::sync::atomic::AtomicBool::new(false);
        let title = agent(
            &non_claude,
            &process,
            &json!({"title":"codex"}),
            &known(&[]),
            term,
            Some(&|_| {
                used.store(true, std::sync::atomic::Ordering::Relaxed);
                Some("nope".into())
            }),
        )
        .unwrap();
        assert_eq!(title.title, None);
        assert!(!used.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn app_client_skips_cli_and_non_macos_and_returns_first_match() {
        let clients = json!({"clients": [
            {"client_id":"cli","info":{"kind":"cli","platform":"macos"}},
            {"client_id":"linux-app","info":{"kind":"app","platform":"linux"}},
            {"client_id":7,"info":{"kind":"app","platform":"macos"}},
            {"client_id":"client:first","info":{"kind":"app","platform":"macos"}},
            {"client_id":"client:second","info":{"kind":"app","platform":"macos"}}
        ]});
        assert_eq!(app_client(&clients).as_deref(), Some("client:first"));
        assert_eq!(app_client(&json!({})), None);
        assert_eq!(app_client(&json!([])), None);
    }

    #[test]
    fn malformed_inputs_are_empty_or_none() {
        assert!(terminals(&json!(null)).is_empty());
        assert!(sessions(&json!(null)).is_empty());
        assert_eq!(agent_report(&json!([]), &json!("no"), &known(&[])), None);
        assert_eq!(created(&json!(null), "x"), None);
        assert_eq!(app_client(&json!(null)), None);
    }
}
