//! Math, unit and currency conversions in one keyboard interaction.
//!
//! The provider answers with one row: the answer as the title and the typed
//! expression as the caption, which is what Raycast and Spotlight trained
//! people to expect. It is also the provider every other launcher's calculator
//! converged on after adding conversions to a calculator, so the conversion
//! forms sit beside plain arithmetic rather than behind a second command.
//!
//! Interpretation order, first match wins:
//!
//! 1. currency (`100 usd in eur`), when a rate table is cached;
//! 2. units (`5 km to mi`), both sides in the same category;
//! 3. percentages (`15% of 200`, `200 + 10%`);
//! 4. arithmetic (`(1+2)*3`, `sqrt(144)`).
//!
//! Anything else produces no rows, never an error: this provider takes part in
//! mixed search, where a failure would surface as a provider error on every
//! query that is not a calculation.

pub mod currency;
pub mod units;

pub use currency::{Conversion, CurrencyRates, CurrencySettings, RateSource, RatesSnapshot};

use crate::core::{
    Action, ActionId, ActionOutcome, IconDescriptor, Item, ItemId, Provider, ProviderId,
    SearchContext, SearchQuery,
};
use crate::macos::Platform;
use anyhow::{Result, bail};
use serde_json::json;
use std::sync::{Arc, LazyLock};

const ID: &str = "calculator";
const COPY: &str = "copy";
const COPY_NUMBER: &str = "copy-number";
const REFRESH_RATES: &str = "refresh-rates";

/// A query longer than this is prose, not a calculation, and is not parsed.
const MAX_EXPRESSION: usize = 96;

/// Separators that introduce the target of a conversion. The rightmost one that
/// splits into a valid pair wins, so `5 in to cm` reads inches to centimetres.
const SEPARATORS: &[&str] = &[" to ", " in ", " as ", "->", "→", "=>"];

pub struct CalculatorProvider {
    platform: Arc<dyn Platform>,
    rates: Arc<CurrencyRates>,
}

impl CalculatorProvider {
    /// Math and units only: no rate table is read, written or fetched.
    pub fn new(platform: Arc<dyn Platform>) -> Self {
        Self {
            platform,
            rates: CurrencyRates::offline(),
        }
    }

    /// Uses the shared rate table, which also enables currency conversion.
    pub fn with_rates(platform: Arc<dyn Platform>, rates: Arc<CurrencyRates>) -> Self {
        Self { platform, rates }
    }

    /// The live provider: reads this user's rate cache and refreshes it lazily
    /// according to `[currency]`. A cache directory that cannot be resolved
    /// only costs conversions, never the calculator itself.
    pub fn with_cached_rates(
        platform: Arc<dyn Platform>,
        config: &crate::config::CurrencyConfig,
    ) -> Self {
        match CurrencySettings::from_config(config) {
            Ok(settings) => Self::with_rates(platform, CurrencyRates::load(settings)),
            Err(error) => {
                eprintln!("Maccer calculator: currency rates are unavailable: {error:#}");
                Self::new(platform)
            }
        }
    }

    pub fn rates(&self) -> &Arc<CurrencyRates> {
        &self.rates
    }

    fn interpret(&self, expression: &str) -> Option<Outcome> {
        if expression.is_empty() || expression.len() > MAX_EXPRESSION {
            return None;
        }
        conversion(self, expression)
            .or_else(|| percentage(expression))
            .or_else(|| arithmetic(expression))
    }

    /// The scope action that fetches the rates without waiting for the age
    /// threshold. The fetch itself is asynchronous, so this reports what it
    /// started instead of blocking the session on the network.
    fn refresh_rates(&self) -> Result<ActionOutcome> {
        if !self.rates.refresh_enabled() {
            bail!("currency rate refresh is disabled by [currency].refresh");
        }
        if !self.rates.refresh_now() {
            return Ok(ActionOutcome::KeepOpen(
                "A currency rate refresh is already running.".into(),
            ));
        }
        Ok(ActionOutcome::KeepOpen(match self.rates.date() {
            Some(date) => format!(
                "Refreshing currency rates in the background. The current table is the ECB daily release from {date}."
            ),
            None => "Refreshing currency rates in the background; conversions work once the first table arrives.".into(),
        }))
    }
}

impl Provider for CalculatorProvider {
    fn id(&self) -> ProviderId {
        ProviderId(ID.into())
    }
    fn name(&self) -> &str {
        "Calculator"
    }
    /// A successful rate refresh changes this, so an open view re-searches.
    fn revision(&self) -> u64 {
        self.rates.generation()
    }
    fn search(&self, query: &SearchQuery, ctx: &SearchContext) -> Result<Vec<Item>> {
        if ctx.cancellation.is_cancelled() || ctx.limit == 0 {
            return Ok(Vec::new());
        }
        // Lazy and non-blocking: this never waits for the network.
        self.rates.maybe_refresh();
        let expression = query.text.trim();
        let Some(outcome) = self.interpret(expression) else {
            return Ok(Vec::new());
        };
        let mut facts = serde_json::Map::new();
        for (key, value) in &outcome.facts {
            facts.insert((*key).into(), json!(value));
        }
        Ok(vec![Item {
            id: ItemId(format!("calculator:{expression}")),
            provider: ProviderId(ID.into()),
            title: outcome.display.clone(),
            subtitle: Some(outcome.subtitle.clone()),
            keywords: vec![expression.into(), outcome.kind.into()],
            icon: Some(IconDescriptor::Text("=".into())),
            score: 0.0,
            payload: json!({
                "expression": expression,
                "result": outcome.display,
                "value": outcome.value,
                "kind": outcome.kind,
                "facts": facts,
            }),
        }])
    }
    fn actions(&self, item: &Item) -> Vec<Action> {
        if item.provider != ProviderId(ID.into()) {
            return Vec::new();
        }
        if item.payload.get("refreshRates").is_some() {
            return vec![Action {
                id: ActionId(REFRESH_RATES.into()),
                title: "Refresh Currency Rates".into(),
            }];
        }
        let Some(result) = item.payload.get("result").and_then(|v| v.as_str()) else {
            return Vec::new();
        };
        let value = item.payload.get("value").and_then(|v| v.as_str());
        let mut actions = vec![Action {
            id: ActionId(COPY.into()),
            title: "Copy Result".into(),
        }];
        if value.is_some_and(|value| value != result) {
            actions.push(Action {
                id: ActionId(COPY_NUMBER.into()),
                title: "Copy Number".into(),
            });
        }
        actions
    }
    fn activate(&self, item: &Item, action: &Action) -> Result<ActionOutcome> {
        if item.provider != ProviderId(ID.into()) {
            bail!("item is not a calculator result");
        }
        match action.id.0.as_str() {
            REFRESH_RATES if item.payload.get("refreshRates").is_some() => self.refresh_rates(),
            COPY => {
                let result = item
                    .payload
                    .get("result")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("calculator result is missing"))?;
                self.platform.copy_text(result)?;
                Ok(ActionOutcome::Close)
            }
            COPY_NUMBER => {
                let value = item
                    .payload
                    .get("value")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("calculator value is missing"))?;
                self.platform.copy_text(value)?;
                Ok(ActionOutcome::Close)
            }
            other => bail!("unsupported calculator action: {other}"),
        }
    }
}

/// One answer, and the words the row and details are built from.
struct Outcome {
    /// `math`, `unit`, `currency` or `percentage`.
    kind: &'static str,
    /// The answer as written, including a unit or currency code.
    display: String,
    /// The same answer as a bare number.
    value: String,
    subtitle: String,
    facts: Vec<(&'static str, String)>,
}

/// Currency first, then units. Both need a separator word, so a plain
/// expression falls through untouched.
fn conversion(provider: &CalculatorProvider, expression: &str) -> Option<Outcome> {
    for (start, end) in separator_splits(expression) {
        let left = expression[..start].trim();
        let right = expression[end..].trim();
        if left.is_empty() || right.is_empty() {
            continue;
        }
        if let Some(outcome) = money(provider, left, right, expression) {
            return Some(outcome);
        }
        if let Some(outcome) = measurement(left, right, expression) {
            return Some(outcome);
        }
    }
    None
}

fn money(
    provider: &CalculatorProvider,
    left: &str,
    right: &str,
    expression: &str,
) -> Option<Outcome> {
    let (amount, from) = currency::parse_amount(left)?;
    let to = currency::code(right)?;
    let conversion = provider.rates.convert(amount, from, to)?;
    let value = format_money(conversion.value)?;
    let mut facts = vec![
        ("From", format!("{amount} {from}")),
        ("To", to.to_string()),
        ("Rate date", conversion.date.clone()),
    ];
    // A zero amount has no meaningful pair rate to publish.
    if let Some(rate) = format_number(conversion.value / amount) {
        facts.push(("Rate", format!("1 {from} = {rate} {to}")));
    }
    Some(Outcome {
        kind: "currency",
        display: format!("{value} {to}"),
        value,
        subtitle: format!("{expression} · ECB {date}", date = conversion.date),
        facts,
    })
}

fn measurement(left: &str, right: &str, expression: &str) -> Option<Outcome> {
    let (amount, from) = units::parse_quantity(left)?;
    let to = units::lookup(right)?;
    let converted = units::convert(amount, from, to)?;
    let value = format_number(converted)?;
    let display = format!("{value} {suffix}", suffix = to.suffix);
    Some(Outcome {
        kind: "unit",
        display,
        value,
        subtitle: format!("{expression} · {}", to.category.label()),
        facts: vec![
            ("Quantity", format!("{amount} {}", from.suffix)),
            ("Category", to.category.label().into()),
        ],
    })
}

/// `15% of 200`, `200 + 10%`, `200 - 10%`.
fn percentage(expression: &str) -> Option<Outcome> {
    static OF: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)^\s*([-+]?[0-9][0-9,._]*(?:\.[0-9]+)?)\s*%\s*of\s+(.+?)\s*$")
            .expect("percentage-of pattern")
    });
    static ADJUST: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)^\s*(.+?)\s*([-+])\s*([-+]?[0-9][0-9,._]*(?:\.[0-9]+)?)\s*%\s*$")
            .expect("percentage-adjust pattern")
    });
    let outcome = |value: f64, facts: Vec<(&'static str, String)>| -> Option<Outcome> {
        let value = format_number(value)?;
        Some(Outcome {
            kind: "percentage",
            display: value.clone(),
            value,
            subtitle: expression.to_string(),
            facts,
        })
    };
    if let Some(captures) = OF.captures(expression) {
        let percent = units::parse_number(captures.get(1)?.as_str())?;
        let base = value_of(captures.get(2)?.as_str())?;
        return outcome(
            percent / 100.0 * base,
            vec![
                ("Percent", format!("{percent}%")),
                ("Of", format_number(base)?),
            ],
        );
    }
    let captures = ADJUST.captures(expression)?;
    let base = value_of(captures.get(1)?.as_str())?;
    let sign = captures.get(2)?.as_str();
    let percent = units::parse_number(captures.get(3)?.as_str())?;
    let change = base * percent / 100.0;
    let value = if sign == "-" {
        base - change
    } else {
        base + change
    };
    outcome(
        value,
        vec![
            ("Base", format_number(base)?),
            (
                if sign == "-" { "Less" } else { "Plus" },
                format!("{percent}%"),
            ),
            ("Change", format_number(change)?),
        ],
    )
}

/// A number or a small arithmetic expression, e.g. `0.15 * 200`.
fn value_of(text: &str) -> Option<f64> {
    let text = text.trim();
    if let Some(value) = units::parse_number(text) {
        return Some(value);
    }
    evaluate(text)
}

/// Arithmetic through the existing expression engine.
fn arithmetic(expression: &str) -> Option<Outcome> {
    let normalized = normalize(expression);
    // A bare number is not a calculation, so mixed search stays quiet while the
    // user is typing something else that happens to contain digits.
    if !normalized.chars().any(|c| "+-*/^()!".contains(c)) {
        return None;
    }
    let value = evaluate_normalized(&normalized)?;
    let value = format_number(value)?;
    Some(Outcome {
        kind: "math",
        display: value.clone(),
        value,
        subtitle: expression.to_string(),
        facts: Vec::new(),
    })
}

fn evaluate(expression: &str) -> Option<f64> {
    evaluate_normalized(&normalize(expression))
}

fn evaluate_normalized(normalized: &str) -> Option<f64> {
    if normalized.is_empty() {
        return None;
    }
    let value = meval::eval_str(normalized).ok()?;
    value.is_finite().then_some(value)
}

/// Rewrites the characters a keyboard produces into the ones the expression
/// engine understands.
fn normalize(expression: &str) -> String {
    let mut text = String::with_capacity(expression.len());
    for character in expression.trim().trim_end_matches('=').trim().chars() {
        match character {
            '×' | '·' => text.push('*'),
            '÷' => text.push('/'),
            '−' | '–' | '—' => text.push('-'),
            // A comma groups thousands in the way people type them, and the
            // expression engine has no argument lists to preserve.
            ',' => continue,
            '\u{a0}' | '\u{2009}' | '\u{202f}' => text.push(' '),
            other => text.push(other),
        }
    }
    text.trim().to_string()
}

/// Byte ranges of every conversion separator, rightmost first.
fn separator_splits(expression: &str) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    for (index, _) in expression.char_indices() {
        for separator in SEPARATORS {
            let Some(window) = expression.get(index..index + separator.len()) else {
                continue;
            };
            if !window.eq_ignore_ascii_case(separator) {
                continue;
            }
            // `->` and the arrow carry no spaces, so they may abut a digit.
            found.push((index, index + separator.len()));
            break;
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.dedup();
    found
}

/// Formats a computed number: integers stay integers, everything else keeps at
/// most six decimals, and tiny or huge magnitudes use exponent notation.
fn format_number(value: f64) -> Option<String> {
    if !value.is_finite() {
        return None;
    }
    let magnitude = value.abs();
    if magnitude != 0.0 && !(1e-9..1e15).contains(&magnitude) {
        let text = format!("{value:.6e}");
        let (mantissa, exponent) = text.split_once('e')?;
        let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
        return Some(format!("{mantissa}e{exponent}"));
    }
    let rounded = (value * 1e6).round() / 1e6;
    if rounded == 0.0 {
        return Some("0".into());
    }
    if rounded.fract() == 0.0 {
        return Some(format!("{rounded:.0}"));
    }
    Some(format!("{rounded:.6}").trim_end_matches('0').to_string())
}

/// Formats money: cents for everyday amounts, more precision only when the
/// answer would otherwise round away to nothing.
fn format_money(value: f64) -> Option<String> {
    if !value.is_finite() {
        return None;
    }
    let magnitude = value.abs();
    let decimals: usize = if magnitude == 0.0 || magnitude >= 0.01 {
        2
    } else {
        6
    };
    let scale = 10f64.powi(decimals as i32);
    let rounded = (value * scale).round() / scale;
    if rounded == 0.0 {
        return Some("0".into());
    }
    let mut text = format!("{rounded:.decimals$}");
    if text.contains('.') {
        text = text.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, path::Path, sync::Mutex};

    #[derive(Default)]
    struct Fake(Mutex<Vec<String>>);
    impl Platform for Fake {
        fn launch_application(&self, _: &Path) -> Result<()> {
            Ok(())
        }
        fn reveal_in_finder(&self, _: &Path) -> Result<()> {
            Ok(())
        }
        fn open_url(&self, _: &str) -> Result<()> {
            Ok(())
        }
        fn copy_text(&self, text: &str) -> Result<()> {
            self.0.lock().unwrap().push(text.into());
            Ok(())
        }
    }

    fn table() -> RatesSnapshot {
        let mut rates = BTreeMap::new();
        rates.insert("EUR".to_string(), 1.0);
        rates.insert("USD".to_string(), 1.1467);
        rates.insert("GBP".to_string(), 0.86653);
        RatesSnapshot {
            date: "2026-06-19".into(),
            fetched_at: 1,
            rates,
        }
    }

    fn provider() -> (CalculatorProvider, Arc<Fake>) {
        let fake = Arc::new(Fake::default());
        let rates = CurrencyRates::from_snapshot(CurrencySettings::offline(), table());
        (CalculatorProvider::with_rates(fake.clone(), rates), fake)
    }

    fn offline() -> (CalculatorProvider, Arc<Fake>) {
        let fake = Arc::new(Fake::default());
        (CalculatorProvider::new(fake.clone()), fake)
    }

    fn query(text: &str) -> SearchQuery {
        SearchQuery {
            raw: text.into(),
            text: text.into(),
        }
    }

    fn context() -> SearchContext {
        SearchContext {
            generation: 1,
            cancellation: Default::default(),
            limit: 10,
        }
    }

    fn answer(provider: &CalculatorProvider, text: &str) -> Option<(String, String)> {
        let items = provider.search(&query(text), &context()).unwrap();
        items.first().map(|item| {
            (
                item.title.clone(),
                item.subtitle.clone().unwrap_or_default(),
            )
        })
    }

    #[test]
    fn arithmetic_keeps_working_including_percentages_and_normalisation() {
        let (provider, _) = provider();
        for (expression, want) in [
            ("2+2", "4"),
            ("100*1.15", "115"),
            ("sqrt(144)", "12"),
            ("2^10", "1024"),
            ("(1+2)*3", "9"),
            ("1,000 + 500", "1500"),
            ("2 × 3", "6"),
            ("10 ÷ 4", "2.5"),
            ("15% of 200", "30"),
            ("200 + 10%", "220"),
            ("200 - 10%", "180"),
        ] {
            assert_eq!(
                answer(&provider, expression).unwrap().0,
                want,
                "{expression}"
            );
        }
    }

    #[test]
    fn a_bare_number_is_not_a_calculation() {
        let (provider, _) = provider();
        assert!(answer(&provider, "100").is_none());
        assert!(answer(&provider, "calculator").is_none());
        assert!(answer(&provider, "not code").is_none());
        assert!(answer(&provider, "").is_none());
        assert!(answer(&provider, "1/0").is_none());
        assert!(answer(&provider, &"9".repeat(200)).is_none());
    }

    #[test]
    fn converts_units_including_temperatures() {
        let (provider, _) = provider();
        let (title, subtitle) = answer(&provider, "5 km to mi").unwrap();
        assert_eq!(title, "3.106856 mi");
        assert_eq!(subtitle, "5 km to mi · Length");
        assert_eq!(answer(&provider, "100 c to f").unwrap().0, "212 °F");
        assert_eq!(answer(&provider, "2 GB in MB").unwrap().0, "2000 MB");
        // Separators are resolved right to left, so `in` stays inches.
        assert_eq!(answer(&provider, "5 in to cm").unwrap().0, "12.7 cm");
        assert!(answer(&provider, "5 km to kg").is_none());
        assert!(answer(&provider, "5 furlongs to m").is_none());
    }

    #[test]
    fn converts_currencies_with_the_cached_table() {
        let (provider, _) = provider();
        let (title, subtitle) = answer(&provider, "100 usd in eur").unwrap();
        assert_eq!(title, "87.21 EUR");
        assert_eq!(subtitle, "100 usd in eur · ECB 2026-06-19");
        assert_eq!(answer(&provider, "£100 to $").unwrap().0, "132.33 USD");
        assert_eq!(
            answer(&provider, "100 dollars to pounds").unwrap().0,
            "75.57 GBP"
        );
        // Without a table there is no currency answer at all, and no error.
        let (offline, _) = offline();
        assert!(answer(&offline, "100 usd in eur").is_none());
        // A mass word on the far side keeps `pound` a unit.
        assert_eq!(answer(&offline, "1 pound to kg").unwrap().0, "0.453592 kg");
    }

    #[test]
    fn copies_the_result_and_the_bare_number() {
        let (provider, fake) = provider();
        let item = provider
            .search(&query("100 usd in eur"), &context())
            .unwrap()
            .remove(0);
        let actions = provider.actions(&item);
        assert_eq!(actions[0].title, "Copy Result");
        assert_eq!(actions[1].title, "Copy Number");
        provider.activate(&item, &actions[0]).unwrap();
        provider.activate(&item, &actions[1]).unwrap();
        assert_eq!(
            fake.0.lock().unwrap().as_slice(),
            ["87.21 EUR".to_string(), "87.21".to_string()]
        );
        assert!(
            provider
                .activate(
                    &item,
                    &Action {
                        id: ActionId("run".into()),
                        title: "Run".into()
                    }
                )
                .is_err()
        );
    }

    #[test]
    fn refresh_is_a_scope_command_that_never_blocks_on_the_network() {
        let (provider, _) = offline();
        let refresh = Item {
            id: ItemId("calculator:refresh-rates".into()),
            provider: ProviderId(ID.into()),
            title: "Refresh Currency Rates".into(),
            subtitle: None,
            keywords: Vec::new(),
            icon: None,
            score: 0.0,
            payload: json!({"refreshRates": true}),
        };
        let actions = provider.actions(&refresh);
        assert_eq!(actions.len(), 1);
        // Offline providers never fetch, so the command reports the setting.
        assert!(
            provider
                .activate(&refresh, &actions[0])
                .unwrap_err()
                .to_string()
                .contains("disabled")
        );
    }

    #[test]
    fn formats_numbers_without_trailing_noise() {
        assert_eq!(format_number(4.0).unwrap(), "4");
        assert_eq!(format_number(2.5).unwrap(), "2.5");
        assert_eq!(format_number(1.0 / 3.0).unwrap(), "0.333333");
        assert_eq!(format_number(1e-10).unwrap(), "1e-10");
        assert_eq!(format_number(1e20).unwrap(), "1e20");
        assert_eq!(format_money(87.206_766_809).unwrap(), "87.21");
        assert_eq!(format_money(0.000123).unwrap(), "0.000123");
        assert_eq!(format_money(0.0).unwrap(), "0");
        assert!(format_number(f64::NAN).is_none());
    }
}
