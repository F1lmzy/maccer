//! Shared-service adapter for Rex agent rows.
//!
//! The embedded GPUI frontend owns the richer message prompt; over the service
//! protocol the same rows are projected with provider-owned presentation,
//! terminal details and show/close actions.

use crate::core::{
    Action, ActionOutcome, CancellationToken, Item, Preview, Provider, ProviderId, SearchContext,
    SearchQuery,
};
use crate::protocol::{ContentBlock, Icon};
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
            data: None,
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
        let mut text = text;
        let truncated = text.len() > 60_000;
        if truncated {
            let mut boundary = 60_000;
            while !text.is_char_boundary(boundary) {
                boundary -= 1;
            }
            text.truncate(boundary);
        }
        Ok(vec![ContentBlock::Text {
            fallback_text: text.clone(),
            text,
            truncated,
        }])
    }
}
