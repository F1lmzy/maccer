//! Terminal output reading with `format` + paged `blob_read` (§8).

use serde_json::Value;

use super::{argv, cli::RexClient, model::Terminal};

pub const TEXT_TAIL: usize = 24_000;
pub const VT_TAIL: usize = 120_000;
pub const BLOB_CHUNK: usize = 65_536;

/// Read a terminal's latest output. `colors` selects the `vt` format and the
/// larger tail budget; plain mode uses `text` and 24 KB.
pub fn read_output(client: &RexClient, terminal: &Terminal, colors: bool) -> Option<String> {
    let (tail, format) = if colors {
        (VT_TAIL, "vt")
    } else {
        (TEXT_TAIL, "text")
    };
    let format_args = argv::format_args_json(format, tail);
    let reply = client.block_method_json(
        &terminal.session_id,
        &terminal.block_id,
        "format",
        Some(&format_args),
    );
    if !reply.ok {
        return None;
    }
    let first: Value = reply.json()?;
    let object = first.as_object()?;

    if let (Some(id), Some(total)) = (
        object.get("id").and_then(Value::as_i64),
        object.get("total").and_then(Value::as_i64),
    ) && total > tail as i64
    {
        let mut offset = total - tail as i64;
        let mut text = String::new();
        while offset < total {
            let blob_args = argv::blob_read_args_json(id, offset, BLOB_CHUNK);
            let reply = client.block_method_json(
                &terminal.session_id,
                &terminal.block_id,
                "blob_read",
                Some(&blob_args),
            );
            if !reply.ok {
                return None;
            }
            let value: Value = reply.json()?;
            let data = value
                .get("data")
                .and_then(Value::as_str)
                .filter(|data| !data.is_empty())?;
            text.push_str(data);
            offset += data.len() as i64;
            if value.get("eof").and_then(Value::as_bool) == Some(true) {
                break;
            }
        }
        // Reading started mid-stream, so the first line may be cut; drop
        // through the first newline.
        let trimmed = match text.find('\n') {
            Some(index) => text[index + 1..].to_owned(),
            None => String::new(),
        };
        return Some(trimmed);
    }

    object
        .get("content")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use std::{
        path::Path,
        sync::{Arc, Mutex},
    };

    use super::*;
    use crate::rex::cli::{RexReply, Runner};

    struct Fake {
        replies: Mutex<Vec<RexReply>>,
        calls: Mutex<Vec<Vec<String>>>,
    }
    impl Fake {
        fn new(replies: Vec<RexReply>) -> Arc<Self> {
            Arc::new(Self {
                replies: Mutex::new(replies),
                calls: Mutex::new(Vec::new()),
            })
        }
        fn calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().unwrap().clone()
        }
    }
    impl Runner for Fake {
        fn run(&self, _: &Path, args: &[String], _: bool) -> RexReply {
            self.calls.lock().unwrap().push(args.to_vec());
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

    fn terminal() -> Terminal {
        Terminal {
            session_id: "session:s".into(),
            block_id: "block:b".into(),
            ..Default::default()
        }
    }

    fn payload(args: &[String]) -> Value {
        serde_json::from_str(args.last().unwrap()).unwrap()
    }

    #[test]
    fn short_output_is_returned_as_is_with_color_selected_format_and_tail() {
        let fake = Fake::new(vec![ok(serde_json::json!({"content":"hello"}))]);
        let client = RexClient::with_runner("/fake/rex", fake.clone(), None, vec![]);
        assert_eq!(
            read_output(&client, &terminal(), false).as_deref(),
            Some("hello")
        );
        let calls = fake.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].last().unwrap(),
            r#"{"block_id":"block:b","method":"format","args":{"trim":true,"format":"text","max_bytes":24000}}"#
        );
    }

    #[test]
    fn colors_toggle_vt_format_and_larger_tail() {
        let fake = Fake::new(vec![ok(serde_json::json!({"content":"hi"}))]);
        let client = RexClient::with_runner("/fake/rex", fake.clone(), None, vec![]);
        read_output(&client, &terminal(), true);
        assert_eq!(
            fake.calls()[0].last().unwrap(),
            r#"{"block_id":"block:b","method":"format","args":{"trim":true,"format":"vt","max_bytes":120000}}"#
        );
    }

    #[test]
    fn long_output_pages_with_advancing_utf8_offsets_and_drops_partial_first_line() {
        let first_chunk = "cut line\nsecond ünicode\n";
        let second_chunk = "tail\n";
        let total = 24_005_i64;
        let fake = Fake::new(vec![
            ok(serde_json::json!({"content":"ignored","id":7,"total":total})),
            ok(serde_json::json!({"id":7,"data":first_chunk,"total":total,"eof":false})),
            ok(serde_json::json!({"id":7,"data":second_chunk,"total":total,"eof":true})),
        ]);
        let client = RexClient::with_runner("/fake/rex", fake.clone(), None, vec![]);
        let got = read_output(&client, &terminal(), false).unwrap();
        assert_eq!(got, "second ünicode\ntail\n");
        let calls = fake.calls();
        assert_eq!(calls.len(), 3);
        let first_blob = payload(&calls[1]);
        assert_eq!(first_blob["method"], "blob_read");
        assert_eq!(first_blob["args"]["id"], 7);
        assert_eq!(first_blob["args"]["offset"], total - 24000);
        assert_eq!(first_blob["args"]["max_bytes"], 65536);
        let second_blob = payload(&calls[2]);
        let expected = (total - 24000) + first_chunk.len() as i64;
        assert_eq!(second_blob["args"]["offset"], expected);
    }

    #[test]
    fn failure_mid_pagination_returns_none() {
        let fake = Fake::new(vec![
            ok(serde_json::json!({"id":1,"total":30_000})),
            RexReply::default(),
        ]);
        let client = RexClient::with_runner("/fake/rex", fake, None, vec![]);
        assert_eq!(read_output(&client, &terminal(), false), None);

        let fake = Fake::new(vec![
            ok(serde_json::json!({"id":1,"total":30_000})),
            ok(serde_json::json!({"id":1,"data":"","eof":true})),
        ]);
        let client = RexClient::with_runner("/fake/rex", fake, None, vec![]);
        assert_eq!(read_output(&client, &terminal(), false), None);
    }

    #[test]
    fn format_failure_or_missing_content_returns_none() {
        let fake = Fake::new(vec![RexReply::default()]);
        let client = RexClient::with_runner("/fake/rex", fake, None, vec![]);
        assert_eq!(read_output(&client, &terminal(), false), None);

        let fake = Fake::new(vec![ok(serde_json::json!({"id":1,"total":100}))]);
        let client = RexClient::with_runner("/fake/rex", fake, None, vec![]);
        assert_eq!(read_output(&client, &terminal(), false), None);
    }

    #[test]
    fn paged_output_without_eof_still_returns_collected_text() {
        let body = format!("drop\n{}\n", "x".repeat(23_994));
        let fake = Fake::new(vec![
            ok(serde_json::json!({"id":1,"total":24_005})),
            ok(serde_json::json!({"id":1,"data":body,"eof":false})),
        ]);
        let client = RexClient::with_runner("/fake/rex", fake, None, vec![]);
        // Offset advances past total after this chunk; loop ends without eof.
        let got = read_output(&client, &terminal(), false).unwrap();
        assert_eq!(got, format!("{}\n", "x".repeat(23_994)));
    }
}
