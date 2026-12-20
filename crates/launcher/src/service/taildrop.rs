//! Shared-service adapter for the Taildrop extension.
//!
//! Subscription rows and commands are projected with provider-owned glyphs,
//! metadata details, action input fields and destructive-action confirmation
//! through the same service contracts as built-in providers.

use crate::core::{
    Action, ActionOutcome, CancellationToken, Item, Preview, Provider, ProviderId, SearchContext,
    SearchQuery,
};
use crate::protocol::{ActionInput, ContentBlock, Icon, MetadataEntry};
use crate::service::{ItemPresentation, ServiceProvider};
use crate::taildrop::model::{PROVIDER_ID, format_bytes};
use crate::taildrop::{TaildropProvider, WaitingFile};
use anyhow::Result;

pub struct TaildropServiceProvider {
    inner: TaildropProvider,
}

impl TaildropServiceProvider {
    pub fn new(inner: TaildropProvider) -> Self {
        Self { inner }
    }

    pub fn handle(&self) -> crate::taildrop::TaildropHandle {
        self.inner.handle()
    }

    fn kind_of(item: &Item) -> Option<&str> {
        (item.provider.0 == PROVIDER_ID)
            .then(|| item.payload.get("kind").and_then(|value| value.as_str()))
            .flatten()
    }
}

impl Provider for TaildropServiceProvider {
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
    fn search(&self, query: &SearchQuery, context: &SearchContext) -> Result<Vec<Item>> {
        self.inner.search(query, context)
    }
    fn actions(&self, item: &Item) -> Vec<Action> {
        self.inner.actions(item)
    }
    fn activate(&self, item: &Item, action: &Action) -> Result<ActionOutcome> {
        self.inner.activate(item, action)
    }
    fn activate_with_input(
        &self,
        item: &Item,
        action: &Action,
        input: &std::collections::BTreeMap<String, String>,
    ) -> Result<ActionOutcome> {
        self.inner.activate_with_input(item, action, input)
    }
    fn activate_with_cancellation(
        &self,
        item: &Item,
        action: &Action,
        cancellation: &CancellationToken,
    ) -> Result<ActionOutcome> {
        self.inner
            .activate_with_cancellation(item, action, cancellation)
    }
}

impl ServiceProvider for TaildropServiceProvider {
    fn description(&self) -> &str {
        "Send files to Tailscale devices and manage incoming Taildrop files"
    }
    fn kind(&self) -> &str {
        "taildrop"
    }
    fn presentation(&self, item: &Item) -> ItemPresentation {
        match Self::kind_of(item) {
            Some("target") => ItemPresentation {
                kind: "taildropTarget".into(),
                icon: Some(Icon::Glyph {
                    name: "arrow.up.arrow.down".into(),
                    fallback_text: "⇅".into(),
                }),
                content: Vec::new(),
                data: None,
            },
            Some("inbox") => ItemPresentation {
                kind: "taildropFile".into(),
                icon: Some(Icon::Glyph {
                    name: "arrow.down.circle".into(),
                    fallback_text: "⇣".into(),
                }),
                content: Vec::new(),
                data: None,
            },
            Some("command") => ItemPresentation {
                kind: "command".into(),
                icon: Some(Icon::Glyph {
                    name: item
                        .payload
                        .get("symbol")
                        .and_then(|value| value.as_str())
                        .unwrap_or("arrow.up.arrow.down")
                        .into(),
                    fallback_text: "⇅".into(),
                }),
                content: Vec::new(),
                data: None,
            },
            _ => ItemPresentation {
                kind: "taildrop".into(),
                icon: Some(Icon::Glyph {
                    name: "arrow.up.arrow.down".into(),
                    fallback_text: "⇅".into(),
                }),
                content: Vec::new(),
                data: None,
            },
        }
    }
    fn details_available(&self, item: &Item) -> bool {
        matches!(Self::kind_of(item), Some("target" | "inbox"))
    }
    fn details(&self, item: &Item) -> Result<Vec<ContentBlock>> {
        match Self::kind_of(item) {
            Some("target") => {
                let target: crate::taildrop::Target = serde_json::from_value(
                    item.payload
                        .get("target")
                        .cloned()
                        .ok_or_else(|| anyhow::anyhow!("Taildrop target row has no target"))?,
                )?;
                if item.id.0 != format!("{PROVIDER_ID}:target:{}", target.stable_id) {
                    anyhow::bail!("Taildrop target identity is invalid");
                }
                let mut entries = vec![MetadataEntry {
                    label: "Device".into(),
                    value: target.display_name().to_owned(),
                }];
                if let Some(ip) = target.primary_ip() {
                    entries.push(MetadataEntry {
                        label: "Tailscale IP".into(),
                        value: ip.to_owned(),
                    });
                }
                if !target.os.trim().is_empty() {
                    entries.push(MetadataEntry {
                        label: "OS".into(),
                        value: target.os.clone(),
                    });
                }
                if !target.relay.trim().is_empty() {
                    entries.push(MetadataEntry {
                        label: "Relay".into(),
                        value: target.relay.clone(),
                    });
                }
                let fallback = entries
                    .iter()
                    .map(|entry| format!("{}: {}", entry.label, entry.value))
                    .collect::<Vec<_>>()
                    .join(", ");
                Ok(vec![ContentBlock::Metadata {
                    entries,
                    fallback_text: fallback,
                }])
            }
            Some("inbox") => {
                let file: WaitingFile = WaitingFile {
                    name: item
                        .payload
                        .get("name")
                        .and_then(|value| value.as_str())
                        .unwrap_or_default()
                        .to_owned(),
                    size: item
                        .payload
                        .get("size")
                        .and_then(|value| value.as_u64())
                        .unwrap_or(0),
                };
                if file.name.is_empty() || item.id.0 != format!("{PROVIDER_ID}:inbox:{}", file.name)
                {
                    anyhow::bail!("Taildrop inbox identity is invalid");
                }
                let entries = vec![
                    MetadataEntry {
                        label: "File".into(),
                        value: file.name.clone(),
                    },
                    MetadataEntry {
                        label: "Size".into(),
                        value: format_bytes(file.size),
                    },
                    MetadataEntry {
                        label: "Source".into(),
                        value: "Incoming Taildrop".into(),
                    },
                ];
                let fallback = format!(
                    "{} ({}) in the Taildrop inbox",
                    file.name,
                    format_bytes(file.size)
                );
                Ok(vec![ContentBlock::Metadata {
                    entries,
                    fallback_text: fallback,
                }])
            }
            _ => Ok(Vec::new()),
        }
    }
    fn action_input(&self, item: &Item, action: &Action) -> Option<ActionInput> {
        self.inner.action_input(item, action)
    }
    fn action_confirmation(&self, item: &Item, action: &Action) -> Option<String> {
        self.inner.action_confirmation(item, action)
    }
    fn public_id(&self, item: &Item) -> String {
        item.id.0.clone()
    }
}
