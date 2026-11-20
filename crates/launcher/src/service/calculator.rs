//! The calculator in the shared service: math, units and currency conversion
//! behind server-retained action references.
//!
//! Presentation is provider-owned, so a frontend draws the row without knowing
//! what a calculation is: the result is the title, the expression is the
//! subtitle, the answer also travels as `calculation` domain data, and the
//! details panel is built from the facts the provider wrote into the payload.

use crate::core::{
    Action, ActionOutcome, CancellationToken, IconDescriptor, Item, ItemId, Provider, ProviderId,
    SearchContext, SearchQuery,
};
use crate::protocol::{ContentBlock, DomainData, Icon, MetadataEntry};
use crate::providers::calculator::CalculatorProvider;
use crate::service::{ItemPresentation, ServiceProvider};
use anyhow::{Result, bail};
use serde_json::json;

const ID: &str = "calculator";
const REFRESH_ITEM: &str = "calculator:refresh-rates";
/// Most facts one details panel shows. A conversion has fewer than this.
const MAX_FACTS: usize = 8;

pub struct CalculatorServiceProvider {
    inner: CalculatorProvider,
}

impl CalculatorServiceProvider {
    pub fn new(inner: CalculatorProvider) -> Self {
        Self { inner }
    }

    fn payload_text<'a>(&self, item: &'a Item, key: &str) -> Option<&'a str> {
        item.payload.get(key).and_then(|value| value.as_str())
    }
}

impl Provider for CalculatorServiceProvider {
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
    fn requires_explicit_scope(&self) -> bool {
        self.inner.requires_explicit_scope()
    }
    fn records_usage(&self) -> bool {
        self.inner.records_usage()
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

impl ServiceProvider for CalculatorServiceProvider {
    fn description(&self) -> &str {
        "Calculate expressions and convert units and currencies"
    }
    fn kind(&self) -> &str {
        ID
    }
    fn presentation(&self, item: &Item) -> ItemPresentation {
        let data = match (
            self.payload_text(item, "expression"),
            self.payload_text(item, "result"),
        ) {
            (Some(expression), Some(result)) => Some(DomainData::Calculation {
                schema_version: 1,
                expression: expression.to_owned(),
                result: result.to_owned(),
            }),
            _ => None,
        };
        ItemPresentation {
            kind: if data.is_some() {
                "calculation".into()
            } else {
                "calculator".into()
            },
            icon: Some(Icon::Glyph {
                name: "calculator".into(),
                fallback_text: "=".into(),
            }),
            content: vec![],
            data,
        }
    }
    fn details_available(&self, item: &Item) -> bool {
        self.payload_text(item, "result").is_some()
    }
    fn details(&self, item: &Item) -> Result<Vec<ContentBlock>> {
        if item.provider != ProviderId(ID.into()) {
            bail!("item is not a calculator result");
        }
        let expression = self
            .payload_text(item, "expression")
            .ok_or_else(|| anyhow::anyhow!("calculator details need an expression"))?;
        let result = self
            .payload_text(item, "result")
            .ok_or_else(|| anyhow::anyhow!("calculator details need a result"))?;
        let mut blocks = vec![
            ContentBlock::Value {
                value: result.to_owned(),
                label: Some("Result".into()),
                fallback_text: format!("{expression} = {result}"),
            },
            ContentBlock::Value {
                value: expression.to_owned(),
                label: Some("Expression".into()),
                fallback_text: expression.to_owned(),
            },
        ];
        let entries: Vec<MetadataEntry> = item
            .payload
            .get("facts")
            .and_then(|facts| facts.as_object())
            .into_iter()
            .flatten()
            .filter_map(|(label, value)| {
                Some(MetadataEntry {
                    label: label.clone(),
                    value: value.as_str()?.to_owned(),
                })
            })
            .take(MAX_FACTS)
            .collect();
        if !entries.is_empty() {
            let fallback = entries
                .iter()
                .map(|entry| format!("{}: {}", entry.label, entry.value))
                .collect::<Vec<_>>()
                .join(", ");
            blocks.push(ContentBlock::Metadata {
                entries,
                fallback_text: fallback,
            });
        }
        Ok(blocks)
    }
    /// Rates are cached, so a stale table is refreshed by a command of the
    /// scope rather than automatically behind the user's back. A service whose
    /// configuration forbids refreshing publishes no command at all.
    fn scope_actions(&self) -> Vec<Item> {
        let rates = self.inner.rates();
        if !rates.refresh_enabled() {
            return Vec::new();
        }
        let subtitle = match rates.date() {
            Some(date) => format!("Fetch the ECB daily rates now; the cached table is from {date}"),
            None => "Fetch the ECB daily reference rates now".into(),
        };
        vec![Item {
            id: ItemId(REFRESH_ITEM.into()),
            provider: ProviderId(ID.into()),
            title: "Refresh Currency Rates".into(),
            subtitle: Some(subtitle),
            keywords: vec!["currency".into(), "rates".into(), "refresh".into()],
            icon: Some(IconDescriptor::Text("↻".into())),
            score: 0.0,
            payload: json!({"refreshRates": true}),
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::calculator::{CurrencyRates, CurrencySettings, RatesSnapshot};
    use crate::service::ServiceProvider;
    use anyhow::Result;
    use serde_json::json;
    use std::{collections::BTreeMap, path::Path, sync::Arc};

    #[derive(Default)]
    struct Desktop;
    impl crate::macos::Platform for Desktop {
        fn launch_application(&self, _: &Path) -> Result<()> {
            Ok(())
        }
        fn reveal_in_finder(&self, _: &Path) -> Result<()> {
            Ok(())
        }
        fn open_url(&self, _: &str) -> Result<()> {
            Ok(())
        }
        fn copy_text(&self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    fn provider(refresh: bool) -> CalculatorServiceProvider {
        let mut rates = BTreeMap::new();
        rates.insert("EUR".into(), 1.0);
        rates.insert("USD".into(), 1.1467);
        let settings = CurrencySettings {
            cache: None,
            max_age: std::time::Duration::from_secs(43_200),
            refresh,
        };
        CalculatorServiceProvider::new(CalculatorProvider::with_rates(
            Arc::new(Desktop),
            CurrencyRates::from_snapshot(
                settings,
                RatesSnapshot {
                    date: "2026-06-19".into(),
                    fetched_at: 1,
                    rates,
                },
            ),
        ))
    }

    fn item() -> Item {
        Item {
            id: ItemId("calculator:100 usd in eur".into()),
            provider: ProviderId(ID.into()),
            title: "87.21 EUR".into(),
            subtitle: Some("100 usd in eur · ECB 2026-06-19".into()),
            keywords: vec![],
            icon: None,
            score: 0.0,
            payload: json!({
                "expression": "100 usd in eur",
                "result": "87.21 EUR",
                "value": "87.21",
                "kind": "currency",
                "facts": {"Rate date": "2026-06-19"},
            }),
        }
    }

    #[test]
    fn publishes_the_answer_as_versioned_calculation_data() {
        let provider = provider(true);
        let presentation = provider.presentation(&item());
        assert_eq!(presentation.kind, "calculation");
        let Some(DomainData::Calculation {
            schema_version,
            expression,
            result,
        }) = presentation.data
        else {
            panic!("expected calculation data");
        };
        assert_eq!(schema_version, 1);
        assert_eq!(expression, "100 usd in eur");
        assert_eq!(result, "87.21 EUR");
        assert_eq!(provider.kind(), "calculator");
        assert!(provider.description().contains("convert"));
    }

    #[test]
    fn details_come_from_the_payload_not_from_client_text() {
        let provider = provider(true);
        let blocks = provider.details(&item()).unwrap();
        assert!(provider.details_available(&item()));
        assert!(matches!(&blocks[0], ContentBlock::Value { value, .. } if value == "87.21 EUR"));
        assert!(
            matches!(&blocks[2], ContentBlock::Metadata { entries, .. } if entries[0].label == "Rate date")
        );
        let mut without = item();
        without.payload = json!({});
        assert!(!provider.details_available(&without));
        assert!(provider.details(&without).is_err());
    }

    #[test]
    fn refresh_is_published_as_a_scope_command_unless_refreshing_is_off() {
        let provider_with = provider(true);
        let commands = provider_with.scope_actions();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].id.0, REFRESH_ITEM);
        assert!(
            commands[0]
                .subtitle
                .as_deref()
                .unwrap()
                .contains("2026-06-19")
        );
        let actions = provider_with.actions(&commands[0]);
        assert_eq!(actions[0].id.0, "refresh-rates");
        assert!(provider(false).scope_actions().is_empty());
    }
}
