//! Shared-service adapter for Rex agent rows.
//!
//! Rows carry provider-owned presentation, the `rexAgent` terminal identity for
//! the GPUI message prompt, bounded terminal details for service previews, and
//! show/close actions.

use crate::core::{
    Action, ActionOutcome, CancellationToken, Item, Preview, Provider, ProviderId, SearchContext,
    SearchQuery,
};
use crate::protocol::{ContentBlock, DomainData, Icon, RexAgentData, RexAgentTerminal};
use crate::rex::RexProvider;
use crate::service::{ItemPresentation, ServiceProvider};
use anyhow::Result;

pub struct RexServiceProvider {
    inner: RexProvider,
}

impl RexServiceProvider {
    pub fn new(inner: RexProvider) -> Self {
        Self { inner }
    }

    pub fn handle(&self) -> crate::rex::RexHandle {
        self.inner.handle()
    }
}

impl Provider for RexServiceProvider {
    fn id(&self) -> ProviderId {
        self.inner.id()
    }
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn revision(&self) -> u64 {
        self.inner.revision()
    }
    fn status(&self) -> Option<String> {
        self.inner.status()
    }
    fn pre_ranked(&self) -> bool {
        self.inner.pre_ranked()
    }
    fn records_usage(&self) -> bool {
        self.inner.records_usage()
    }
    fn supports_preview(&self, item: &Item) -> bool {
        self.inner.supports_preview(item)
    }
    fn preview_revision(&self, item: &Item) -> u64 {
        self.inner.preview_revision(item)
    }
    fn preview(&self, item: &Item, cancellation: &CancellationToken) -> Result<Option<Preview>> {
        self.inner.preview(item, cancellation)
    }
    fn search(&self, query: &SearchQuery, ctx: &SearchContext) -> Result<Vec<Item>> {
        self.inner.search(query, ctx)
    }
    fn actions(&self, item: &Item) -> Vec<Action> {
        self.inner.actions(item)
    }
    fn activate(&self, item: &Item, action: &Action) -> Result<ActionOutcome> {
        self.inner.activate(item, action)
    }
}

impl ServiceProvider for RexServiceProvider {
    fn description(&self) -> &str {
        "AI coding agents running in Rex terminals"
    }
    fn kind(&self) -> &str {
        "agent"
    }
    fn presentation(&self, item: &Item) -> ItemPresentation {
        let kind = item
            .payload
            .get("kind")
            .and_then(|value| value.as_str())
            .unwrap_or("agent");
        let symbol = item
            .payload
            .get("symbol")
            .and_then(|value| value.as_str())
            .unwrap_or("sparkles");
        let fallback = match kind {
            "command" => "✦",
            "status" => "•",
            _ => "●",
        };
        ItemPresentation {
            kind: if kind == "command" {
                "command".into()
            } else {
                "agent".into()
            },
            icon: Some(Icon::Glyph {
                name: symbol.to_owned(),
                fallback_text: fallback.to_owned(),
            }),
            content: Vec::new(),
            data: rex_agent_data(item, symbol),
        }
    }
    fn details_available(&self, item: &Item) -> bool {
        item.provider.0 == "rex"
            && item.payload.get("kind").and_then(|value| value.as_str()) == Some("agent")
    }
    fn details(&self, item: &Item) -> Result<Vec<ContentBlock>> {
        if !self.details_available(item) {
            return Ok(Vec::new());
        }
        let Some(terminal) = item
            .payload
            .get("terminal")
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok())
        else {
            return Ok(Vec::new());
        };
        let text = self
            .handle()
            .read_output(&terminal)
            .unwrap_or_else(|| "This terminal can't be read".into());
        Ok(vec![bounded_terminal_detail(text)])
    }
}

/// Keep the newest tail of the terminal inside the service's 64 KiB encoded
/// details budget. `ContentBlock::Text` carries the text twice (`text` and
/// `fallbackText`), and JSON escaping expands control-heavy VT output, so the
/// cut is measured on the encoded block rather than raw bytes.
fn bounded_terminal_detail(text: String) -> ContentBlock {
    const MAX_ENCODED: usize = 60 * 1024;
    let build = |value: String, truncated: bool| ContentBlock::Text {
        fallback_text: value.clone(),
        text: value,
        truncated,
    };
    let encoded_len = |block: &ContentBlock| {
        serde_json::to_vec(std::slice::from_ref(block))
            .map(|bytes| bytes.len())
            .unwrap_or(usize::MAX)
    };
    let whole = build(text.clone(), false);
    if encoded_len(&whole) <= MAX_ENCODED {
        return whole;
    }
    let mut positions: Vec<usize> = text.char_indices().map(|(index, _)| index).collect();
    positions.push(text.len());
    let mut low = 0;
    let mut high = positions.len() - 1;
    while low < high {
        let middle = (low + high) / 2;
        let candidate = build(text[positions[middle]..].to_owned(), true);
        if encoded_len(&candidate) <= MAX_ENCODED {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    let mut start = positions[low];
    // Like the Rex pager, drop a partial first line when the cut landed inside one.
    if start > 0
        && let Some(newline) = text[start..].find('\n')
    {
        let next = start + newline + 1;
        if next < text.len() {
            let candidate = build(text[next..].to_owned(), true);
            if encoded_len(&candidate) <= MAX_ENCODED {
                start = next;
            }
        }
    }
    build(text[start..].to_owned(), true)
}

fn rex_agent_data(item: &Item, symbol: &str) -> Option<DomainData> {
    if item.provider.0 != "rex"
        || item.payload.get("kind").and_then(|value| value.as_str()) != Some("agent")
    {
        return None;
    }
    let payload = &item.payload;
    let terminal: crate::rex::Terminal =
        serde_json::from_value(payload.get("terminal")?.clone()).ok()?;
    let text = |key: &str| {
        payload
            .get(key)
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let flag = |key: &str| {
        payload
            .get(key)
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
    };
    let app = {
        let value = text("app");
        if value.is_empty() {
            "agent".to_owned()
        } else {
            value
        }
    };
    let place = {
        let value = text("place");
        if value.is_empty() {
            terminal.session_label.clone()
        } else {
            value
        }
    };
    Some(DomainData::RexAgent {
        schema_version: 1,
        agent: RexAgentData {
            terminal: RexAgentTerminal {
                session_id: terminal.session_id,
                session_label: terminal.session_label,
                window_id: terminal.window_id,
                window_label: terminal.window_label,
                block_id: terminal.block_id,
            },
            app,
            place,
            status: text("status"),
            symbol: {
                let value = text("symbol");
                if value.is_empty() {
                    symbol.to_owned()
                } else {
                    value
                }
            },
            dir_short: text("dirShort"),
            working: flag("working"),
            blocked: flag("blocked"),
            self_modify: flag("selfModify"),
            finished_agent: flag("finishedAgent"),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_len(block: &ContentBlock) -> usize {
        serde_json::to_vec(std::slice::from_ref(block))
            .unwrap()
            .len()
    }

    #[test]
    fn bounded_terminal_detail_keeps_the_tail_within_the_service_budget() {
        let text = format!(
            "{}\n{}",
            "old line\n".repeat(2000),
            "\x1b[31mnewest line\x1b[0m\n".repeat(2000)
        );
        let block = bounded_terminal_detail(text);
        assert!(text_len(&block) <= 60 * 1024);
        let ContentBlock::Text {
            text,
            truncated,
            fallback_text,
        } = block
        else {
            panic!("expected text");
        };
        assert!(truncated);
        assert!(text.contains("newest line"));
        assert!(!text.contains("old line"));
        assert_eq!(text, fallback_text);
    }

    #[test]
    fn agent_rows_publish_their_terminal_identity_to_frontends() {
        let item = crate::core::Item {
            id: crate::core::ItemId("rex:agent:block:1".into()),
            provider: crate::core::ProviderId("rex".into()),
            title: "Fix tests".into(),
            subtitle: Some("claude".into()),
            keywords: Vec::new(),
            icon: None,
            score: 0.0,
            payload: serde_json::json!({
                "kind": "agent",
                "terminal": {
                    "sessionId": "session:1",
                    "sessionLabel": "work",
                    "windowId": "window:1",
                    "windowLabel": "Rex",
                    "blockId": "block:1"
                },
                "app": "claude",
                "place": "work",
                "status": "working",
                "symbol": "ellipsis.circle",
                "dirShort": "~/src",
                "working": true,
                "blocked": false,
                "selfModify": false,
                "finishedAgent": false
            }),
        };
        let Some(DomainData::RexAgent {
            schema_version,
            agent,
        }) = rex_agent_data(&item, "fallback")
        else {
            panic!("expected rexAgent data");
        };
        assert_eq!(schema_version, 1);
        assert_eq!(agent.terminal.session_id, "session:1");
        assert_eq!(agent.terminal.block_id, "block:1");
        assert_eq!(agent.app, "claude");
        assert_eq!(agent.place, "work");
        assert_eq!(agent.status, "working");
        assert_eq!(agent.symbol, "ellipsis.circle");
        assert_eq!(agent.dir_short, "~/src");
        assert!(agent.working);
        assert!(!agent.finished_agent);
    }

    #[test]
    fn bounded_terminal_detail_leaves_short_output_exact() {
        let block = bounded_terminal_detail("short output".into());
        let ContentBlock::Text {
            text,
            truncated,
            fallback_text,
        } = block
        else {
            panic!("expected text");
        };
        assert_eq!(text, "short output");
        assert_eq!(fallback_text, "short output");
        assert!(!truncated);
    }
}
