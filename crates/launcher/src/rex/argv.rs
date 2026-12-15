//! Pure argv builders for the Rex CLI contract (Appendix B).
//!
//! Every argv array is passed directly to `exec`; user message text is always
//! one argv element and never routed through a shell.

use serde_json::Value;

/// Global flags shared by rows 1–10 of the CLI contract.
pub const GLOBAL_PREFIX: [&str; 3] = ["--autostart=false", "--timeout", "3s"];

fn with_global(args: &[&str]) -> Vec<String> {
    GLOBAL_PREFIX
        .iter()
        .map(|s| (*s).to_owned())
        .chain(args.iter().map(|s| (*s).to_owned()))
        .collect()
}

/// `1. list` — list all Rex sessions.
pub fn list_args() -> Vec<String> {
    with_global(&["api", "call", "session.list"])
}

/// `2. view(S)` — view one session's blocks.
pub fn view_args(session: &str) -> Vec<String> {
    with_global(&["api", "call", "-s", session, "session.view"])
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).expect("strings always serialize")
}

/// Compact JSON for a block-method payload. Keys keep the contract's order and
/// `args` is omitted entirely when absent.
pub fn block_method_payload(block: &str, method: &str, args: Option<&Value>) -> String {
    let base = format!(
        "{{\"block_id\":{},\"method\":{}}}",
        json_string(block),
        json_string(method)
    );
    match args {
        None => base,
        Some(args) => {
            let formatted = serde_json::to_string(args).expect("JSON values always serialize");
            // Insert `args` before the closing brace to keep the documented
            // `block_id`, `method`, `args` order.
            format!(
                "{},{}",
                &base[..base.len() - 1],
                format_args_field(&formatted)
            )
        }
    }
}

fn format_args_field(formatted: &str) -> String {
    format!("\"args\":{formatted}}}")
}

/// `3. block method(S, B, method, args?)`.
pub fn block_method_args(
    session: &str,
    block: &str,
    method: &str,
    args: Option<&Value>,
) -> Vec<String> {
    let payload = block_method_payload(block, method, args);
    with_global(&["api", "call", "-s", session, "block.method", &payload])
}

/// `4. clients` — list all connected Rex clients.
pub fn clients_args() -> Vec<String> {
    with_global(&["client", "ls", "--json"])
}

/// `5. send(S, B, T)` — send literal text without a newline.
pub fn send_args(session: &str, block: &str, text: &str) -> Vec<String> {
    with_global(&["send", "-s", session, "-b", block, text])
}

/// `6. enter(S, B)` — press Enter in the block.
pub fn enter_args(session: &str, block: &str) -> Vec<String> {
    with_global(&["send-key", "-s", session, "-b", block, "enter"])
}

/// `7. close(S, B)` — close a pane.
pub fn close_args(session: &str, block: &str) -> Vec<String> {
    with_global(&["block", "close", "-s", session, block])
}

/// `8. focus(S, B)` — focus a pane.
pub fn focus_args(session: &str, block: &str) -> Vec<String> {
    with_global(&["focus", "-s", session, block])
}

/// `9. mute(A, W)` — mute one Rex tab through the app client.
pub fn mute_args(app: &str, window: &str) -> Vec<String> {
    let target = format!("window_id={window}");
    with_global(&["-C", app, "do", "client.tab.mute", "muted=true", &target])
}

/// `10. select(A, S, W)` — select a Rex session window through the app client.
pub fn select_args(app: &str, session: &str, window: &str) -> Vec<String> {
    let session_arg = format!("session_id={session}");
    let window_arg = format!("window_id={window}");
    with_global(&["-C", app, "do", "session.select", &session_arg, &window_arg])
}

/// `11. new(self-modify, dir, agent argv)` — start a self-modify agent.
/// Deliberately omits the global prefix so Rex may autostart a headless server.
pub fn new_args(dir: &str, agent_args: &[String]) -> Vec<String> {
    let mut args: Vec<String> = [
        "new",
        "self-modify",
        "--cwd",
        dir,
        "--interactive",
        "--json",
        "--",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    args.extend(agent_args.iter().cloned());
    args
}

/// `12. kill one session` — no global prefix (close-all path).
pub fn kill_session_args(session_id: &str) -> Vec<String> {
    vec!["session".into(), "kill".into(), session_id.to_owned()]
}

/// `13. close one pane by id` — full block ID in both positions, no prefix.
pub fn close_pane_by_id_args(id: &str) -> Vec<String> {
    vec![
        "block".into(),
        "close".into(),
        "-s".into(),
        id.to_owned(),
        id.to_owned(),
    ]
}

/// Compact JSON for the `format` method arguments, keeping the documented order.
pub fn format_args_json(format: &str, max_bytes: usize) -> String {
    format!(
        "{{\"trim\":true,\"format\":{},\"max_bytes\":{}}}",
        json_string(format),
        max_bytes
    )
}

/// Compact JSON for the `blob_read` method arguments, keeping the documented order.
pub fn blob_read_args_json(id: i64, offset: i64, max_bytes: usize) -> String {
    format!("{{\"id\":{id},\"offset\":{offset},\"max_bytes\":{max_bytes}}}")
}

/// Build a block-method payload from pre-serialized JSON args. Used by the two
/// methods whose argument object order is part of the CLI contract.
pub fn block_method_args_json(
    session: &str,
    block: &str,
    method: &str,
    args_json: Option<&str>,
) -> Vec<String> {
    let base = format!(
        "{{\"block_id\":{},\"method\":{}}}",
        json_string(block),
        json_string(method)
    );
    let payload = match args_json {
        None => base,
        Some(args) => format!("{},\"args\":{}}}", &base[..base.len() - 1], args),
    };
    with_global(&["api", "call", "-s", session, "block.method", &payload])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn global(rest: &[&str]) -> Vec<String> {
        GLOBAL_PREFIX
            .iter()
            .chain(rest.iter())
            .map(|s| (*s).to_owned())
            .collect()
    }

    #[test]
    fn global_prefix_sits_before_every_read_and_control_subcommand() {
        assert_eq!(list_args(), global(&["api", "call", "session.list"]));
        assert_eq!(
            view_args("session:1"),
            global(&["api", "call", "-s", "session:1", "session.view"])
        );
        assert_eq!(clients_args(), global(&["client", "ls", "--json"]));
        assert_eq!(
            send_args("s", "b", "hello world\nline 2"),
            global(&["send", "-s", "s", "-b", "b", "hello world\nline 2"])
        );
        assert_eq!(
            enter_args("s", "b"),
            global(&["send-key", "-s", "s", "-b", "b", "enter"])
        );
        assert_eq!(
            close_args("s", "b"),
            global(&["block", "close", "-s", "s", "b"])
        );
        assert_eq!(focus_args("s", "b"), global(&["focus", "-s", "s", "b"]));
        assert_eq!(
            mute_args("client:a", "window:w"),
            global(&[
                "-C",
                "client:a",
                "do",
                "client.tab.mute",
                "muted=true",
                "window_id=window:w"
            ])
        );
        assert_eq!(
            select_args("client:a", "session:s", "window:w"),
            global(&[
                "-C",
                "client:a",
                "do",
                "session.select",
                "session_id=session:s",
                "window_id=window:w"
            ])
        );
    }

    #[test]
    fn block_method_payload_omits_args_and_is_compact() {
        assert_eq!(
            block_method_payload("block:1", "program_status", None),
            r#"{"block_id":"block:1","method":"program_status"}"#
        );
        let args = serde_json::json!({"trim": true, "format": "text", "max_bytes": 24000});
        let payload = block_method_payload("block:1", "format", Some(&args));
        assert!(payload.starts_with(r#"{"block_id":"block:1","method":"format","args":"#));
        assert!(payload.ends_with('}'));
        assert!(!payload.contains('\n'));
        assert!(payload.contains(r#""args":{"#));
    }

    #[test]
    fn ordered_format_and_blob_read_args_match_the_contract() {
        assert_eq!(
            block_method_args_json(
                "session:1",
                "block:2",
                "format",
                Some(&format_args_json("vt", 120_000))
            )
            .last()
            .unwrap(),
            r#"{"block_id":"block:2","method":"format","args":{"trim":true,"format":"vt","max_bytes":120000}}"#
        );
        assert_eq!(
            block_method_args_json(
                "session:1",
                "block:2",
                "blob_read",
                Some(&blob_read_args_json(7, 1024, 65536))
            )
            .last()
            .unwrap(),
            r#"{"block_id":"block:2","method":"blob_read","args":{"id":7,"offset":1024,"max_bytes":65536}}"#
        );
    }

    #[test]
    fn new_agent_args_include_double_dash_and_omits_global_prefix() {
        let args = new_args(
            "/src",
            &[
                "claude".into(),
                "--model".into(),
                "opus".into(),
                "task".into(),
            ],
        );
        assert_eq!(
            args,
            vec![
                "new",
                "self-modify",
                "--cwd",
                "/src",
                "--interactive",
                "--json",
                "--",
                "claude",
                "--model",
                "opus",
                "task",
            ]
        );
        assert!(!args.iter().any(|arg| arg == "--autostart=false"));
    }

    #[test]
    fn close_all_forms_omit_global_prefix() {
        assert_eq!(
            kill_session_args("session:s"),
            vec!["session", "kill", "session:s"]
        );
        assert_eq!(
            close_pane_by_id_args("block:b"),
            vec!["block", "close", "-s", "block:b", "block:b"]
        );
    }

    #[test]
    fn read_methods_have_no_args_field() {
        for method in ["program_status", "process", "title"] {
            assert_eq!(
                block_method_payload("B", method, None),
                format!(r#"{{"block_id":"B","method":"{method}"}}"#)
            );
        }
    }
}
