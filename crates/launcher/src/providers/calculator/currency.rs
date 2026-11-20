//! Currency conversions backed by cached ECB daily reference rates.
//!
//! The feed is published once per working day, so the provider converts from an
//! in-memory snapshot and refreshes it lazily: a search never waits for the
//! network, a failed refresh keeps the last good table, and the age a user sees
//! is the feed's own date.

use crate::core::CancellationToken;
use crate::macos::process::run_bounded;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The ECB's daily reference feed. No key, no account, one request per day.
pub const ECB_DAILY_URL: &str = "https://www.ecb.europa.eu/stats/eurofxref/eurofxref-daily.xml";

const SCHEMA: u16 = 1;
const BASE: &str = "EUR";
const MAX_FEED_BYTES: usize = 1024 * 1024;
const MAX_CACHE_BYTES: usize = 256 * 1024;
const MAX_CURRENCIES: usize = 200;
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const MIN_BACKOFF: Duration = Duration::from_secs(5 * 60);
const MAX_BACKOFF: Duration = Duration::from_secs(6 * 60 * 60);

/// One published rate table: units of each currency per euro.
#[derive(Clone, Debug, PartialEq)]
pub struct RatesSnapshot {
    /// The feed's publication date, `YYYY-MM-DD`.
    pub date: String,
    /// Unix seconds when this table arrived on this machine.
    pub fetched_at: u64,
    /// Units of each currency per euro, including `EUR` itself.
    pub rates: BTreeMap<String, f64>,
}

impl RatesSnapshot {
    fn rate(&self, code: &str) -> Option<f64> {
        if code == BASE {
            return Some(1.0);
        }
        self.rates.get(code).copied()
    }

    fn is_stale(&self, now: u64, max_age: Duration) -> bool {
        now.saturating_sub(self.fetched_at) >= max_age.as_secs()
    }
}

/// A converted amount and the date of the table it came from.
#[derive(Clone, Debug, PartialEq)]
pub struct Conversion {
    pub value: f64,
    pub date: String,
}

/// Where a rate table may be cached and how often it is refreshed.
#[derive(Clone, Debug)]
pub struct CurrencySettings {
    /// `None` keeps the table in memory only; nothing is read or written.
    pub cache: Option<PathBuf>,
    pub max_age: Duration,
    /// Allow the lazy refresh to use the network. Off keeps conversions to
    /// whatever was cached before.
    pub refresh: bool,
}

impl CurrencySettings {
    pub fn from_config(config: &crate::config::CurrencyConfig) -> Result<Self> {
        let cache = dirs::cache_dir()
            .context("finding the cache directory for currency rates")?
            .join("maccer")
            .join("currency-rates.json");
        Ok(Self {
            cache: Some(cache),
            max_age: Duration::from_secs(config.max_age_seconds),
            refresh: config.refresh,
        })
    }

    /// In-memory only and never fetched: math and unit conversions still work.
    pub fn offline() -> Self {
        Self {
            cache: None,
            max_age: Duration::ZERO,
            refresh: false,
        }
    }
}

/// One place a rate table can be fetched from. Injected so tests never touch
/// the network.
pub trait RateSource: Send + Sync {
    fn fetch(&self) -> Result<Vec<u8>>;
}

/// The ECB daily feed, fetched with the bounded-subprocess helper so the
/// request cannot hang, flood memory or run through a shell.
#[derive(Clone, Copy, Debug, Default)]
pub struct EcbDaily;

impl RateSource for EcbDaily {
    fn fetch(&self) -> Result<Vec<u8>> {
        let mut command = std::process::Command::new("/usr/bin/curl");
        command.args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--max-time",
            "10",
            ECB_DAILY_URL,
        ]);
        let output = run_bounded(
            &mut command,
            &CancellationToken::default(),
            FETCH_TIMEOUT,
            MAX_FEED_BYTES,
        )
        .context("starting curl for ECB reference rates")?;
        if !output.status.success() {
            bail!("curl exited with {}", output.status);
        }
        Ok(output.stdout)
    }
}

/// The shared rate table. Cloning the handle is cheap; every search reads the
/// same snapshot and at most one refresh runs at a time.
pub struct CurrencyRates {
    settings: CurrencySettings,
    source: Arc<dyn RateSource>,
    snapshot: Mutex<Option<RatesSnapshot>>,
    generation: AtomicU64,
    refreshing: AtomicBool,
    failures: AtomicU32,
    /// Unix seconds before which no refresh is attempted, after a failure.
    next_attempt: AtomicU64,
}

impl CurrencyRates {
    /// Reads the cached table, if any. Performs no network access.
    pub fn load(settings: CurrencySettings) -> Arc<Self> {
        Self::with_source(settings, Arc::new(EcbDaily))
    }

    pub fn with_source(settings: CurrencySettings, source: Arc<dyn RateSource>) -> Arc<Self> {
        let snapshot = settings
            .cache
            .as_deref()
            .and_then(|path| match read_cache(path) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    eprintln!("Maccer calculator: ignoring currency rate cache: {error:#}");
                    None
                }
            });
        Arc::new(Self {
            settings,
            source,
            snapshot: Mutex::new(snapshot),
            generation: AtomicU64::new(0),
            refreshing: AtomicBool::new(false),
            failures: AtomicU32::new(0),
            next_attempt: AtomicU64::new(0),
        })
    }

    /// A table that is never read from or written to disk and never refreshed.
    pub fn offline() -> Arc<Self> {
        Arc::new(Self {
            settings: CurrencySettings::offline(),
            source: Arc::new(EcbDaily),
            snapshot: Mutex::new(None),
            generation: AtomicU64::new(0),
            refreshing: AtomicBool::new(false),
            failures: AtomicU32::new(0),
            next_attempt: AtomicU64::new(0),
        })
    }

    /// An already-fetched table, for tests and for callers that supply rates.
    pub fn from_snapshot(settings: CurrencySettings, snapshot: RatesSnapshot) -> Arc<Self> {
        Self::from_snapshot_with_source(settings, snapshot, Arc::new(EcbDaily))
    }

    /// The same, with the fetch replaced. A test uses this to prove a refresh
    /// ran without touching the network.
    pub fn from_snapshot_with_source(
        settings: CurrencySettings,
        snapshot: RatesSnapshot,
        source: Arc<dyn RateSource>,
    ) -> Arc<Self> {
        Arc::new(Self {
            settings,
            source,
            snapshot: Mutex::new(Some(snapshot)),
            generation: AtomicU64::new(1),
            refreshing: AtomicBool::new(false),
            failures: AtomicU32::new(0),
            next_attempt: AtomicU64::new(0),
        })
    }

    pub fn snapshot(&self) -> Option<RatesSnapshot> {
        self.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Changes when a new table arrives, so an open view can re-search.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn refresh_enabled(&self) -> bool {
        self.settings.refresh
    }

    pub fn date(&self) -> Option<String> {
        self.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|snapshot| snapshot.date.clone())
    }

    pub fn convert(&self, amount: f64, from: &str, to: &str) -> Option<Conversion> {
        let snapshot = self.snapshot()?;
        let from = snapshot.rate(from)?;
        let to = snapshot.rate(to)?;
        let value = amount / from * to;
        value.is_finite().then_some(Conversion {
            value,
            date: snapshot.date,
        })
    }

    /// Starts a refresh when the table is missing or older than `max_age`.
    ///
    /// Called from search, so it must never block: the fetch runs on its own
    /// thread, concurrent calls join the attempt already running, and a
    /// failure waits out an exponential backoff before it is retried.
    pub fn maybe_refresh(self: &Arc<Self>) {
        if !self.settings.refresh {
            return;
        }
        let now = unix_now();
        if now < self.next_attempt.load(Ordering::Acquire) {
            return;
        }
        let stale = self
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_none_or(|snapshot| snapshot.is_stale(now, self.settings.max_age));
        if stale {
            self.spawn_refresh();
        }
    }

    /// Fetches now, whatever the age, unless a fetch is already running.
    /// Returns `true` when this call started one.
    pub fn refresh_now(self: &Arc<Self>) -> bool {
        if !self.settings.refresh {
            return false;
        }
        self.next_attempt.store(0, Ordering::Release);
        self.spawn_refresh()
    }

    fn spawn_refresh(self: &Arc<Self>) -> bool {
        if self.refreshing.swap(true, Ordering::AcqRel) {
            return false;
        }
        let rates = self.clone();
        let spawned = std::thread::Builder::new()
            .name("maccer-currency-rates".into())
            .spawn(move || {
                rates.refresh_once();
                rates.refreshing.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            self.refreshing.store(false, Ordering::Release);
            return false;
        }
        true
    }

    fn refresh_once(&self) {
        let result = self
            .source
            .fetch()
            .and_then(|bytes| parse_ecb_daily(&bytes));
        match result {
            Ok(mut snapshot) => {
                snapshot.fetched_at = unix_now();
                if let Some(path) = self.settings.cache.as_deref()
                    && let Err(error) = write_cache(path, &snapshot)
                {
                    eprintln!("Maccer calculator: could not cache currency rates: {error:#}");
                }
                let date = snapshot.date.clone();
                let previous = self
                    .snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .replace(snapshot);
                // A refetch of the same publication changes nothing a view needs
                // to re-search for, and must not invalidate its retained actions.
                if previous.as_ref().is_none_or(|old| old.date != date) {
                    self.generation.fetch_add(1, Ordering::AcqRel);
                }
                self.failures.store(0, Ordering::Release);
                self.next_attempt.store(0, Ordering::Release);
            }
            Err(error) => {
                let failures = self.failures.fetch_add(1, Ordering::AcqRel) + 1;
                let backoff = MIN_BACKOFF
                    .saturating_mul(1u32 << failures.min(10).saturating_sub(1))
                    .min(MAX_BACKOFF);
                self.next_attempt.store(
                    unix_now().saturating_add(backoff.as_secs()),
                    Ordering::Release,
                );
                eprintln!(
                    "Maccer calculator: currency rate refresh failed, keeping the last table: {error:#}"
                );
            }
        }
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Reads the cached table. A missing file is not an error; an unreadable or
/// invalid one is reported and ignored so the next refresh replaces it.
fn read_cache(path: &Path) -> Result<Option<RatesSnapshot>> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("reading currency rate cache metadata"),
    };
    if !metadata.is_file() || metadata.len() > MAX_CACHE_BYTES as u64 {
        bail!("currency rate cache is not a bounded regular file");
    }
    let bytes = fs::read(path).context("reading currency rate cache")?;
    let cached: CachedRates =
        serde_json::from_slice(&bytes).context("parsing currency rate cache")?;
    cached.validate()?;
    Ok(Some(RatesSnapshot {
        date: cached.date,
        fetched_at: cached.fetched_at,
        rates: cached.rates.into_iter().collect(),
    }))
}

fn write_cache(path: &Path, snapshot: &RatesSnapshot) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).context("creating the currency rate cache directory")?;
    }
    let bytes = serde_json::to_vec_pretty(&CachedRates {
        schema: SCHEMA,
        base: BASE.into(),
        date: snapshot.date.clone(),
        fetched_at: snapshot.fetched_at,
        rates: snapshot
            .rates
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect(),
    })?;
    // Rename publishes the new table whole, so a reader never sees half a file.
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&temporary, &bytes).context("writing the currency rate cache")?;
    fs::rename(&temporary, path).context("publishing the currency rate cache")?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct CachedRates {
    schema: u16,
    base: String,
    date: String,
    fetched_at: u64,
    rates: BTreeMap<String, f64>,
}

impl CachedRates {
    fn validate(&self) -> Result<()> {
        if self.schema != SCHEMA || self.base != BASE {
            bail!("currency rate cache schema is not {SCHEMA}/{BASE}");
        }
        if !valid_date(&self.date) {
            bail!("currency rate cache has an invalid date");
        }
        if self.fetched_at > unix_now().saturating_add(86_400) {
            bail!("currency rate cache was fetched in the future");
        }
        validate_rates(self.rates.iter().map(|(code, rate)| (code.as_str(), *rate)))?;
        Ok(())
    }
}

/// Parses the ECB daily reference feed.
///
/// The document is a fixed, small envelope of `<Cube currency='USD' rate='…'/>`
/// elements, so it is scanned directly instead of adding an XML parser for one
/// request per day. An incomplete or reshaped document is rejected whole, which
/// leaves the last good table in place.
pub fn parse_ecb_daily(document: &[u8]) -> Result<RatesSnapshot> {
    let document = std::str::from_utf8(document).context("ECB rates are not UTF-8")?;
    if document.len() > MAX_FEED_BYTES {
        bail!("ECB rate feed is larger than {MAX_FEED_BYTES} bytes");
    }
    if !document.trim_end().ends_with("</gesmes:Envelope>") {
        bail!("ECB rate feed is incomplete");
    }
    let date = attribute(document, "time=\"")
        .or_else(|| attribute(document, "time='"))
        .context("ECB rate feed has no publication date")?;
    let date = date.to_string();
    if !valid_date(&date) {
        bail!("ECB rate feed has an invalid publication date");
    }
    let quotes: Vec<(&str, f64)> = document
        .match_indices("currency=")
        .filter_map(|(index, _)| {
            let rest = &document[index + "currency=".len()..];
            let quote = rest.chars().next()?;
            if quote != '\'' && quote != '"' {
                return None;
            }
            let rest = &rest[1..];
            let code_end = rest.find(quote)?;
            let code = &rest[..code_end];
            let rate = rest[code_end..].strip_prefix(quote)?.trim_start();
            let rate = rate.strip_prefix("rate=")?;
            let rate_quote = rate.chars().next()?;
            if rate_quote != '\'' && rate_quote != '"' {
                return None;
            }
            let rate = &rate[1..];
            let rate_end = rate.find(rate_quote)?;
            Some((code, rate[..rate_end].parse::<f64>().ok()?))
        })
        .collect();
    if quotes.len() < 5 {
        bail!("ECB rate feed carries too few currencies");
    }
    validate_rates(quotes.iter().copied())?;
    let mut rates = BTreeMap::new();
    rates.insert(BASE.to_string(), 1.0);
    for (code, rate) in quotes {
        rates.insert(code.to_string(), rate);
    }
    Ok(RatesSnapshot {
        date,
        fetched_at: unix_now(),
        rates,
    })
}

/// Reads the first flow attribute value that follows `marker`.
fn attribute<'a>(document: &'a str, marker: &str) -> Option<&'a str> {
    let start = document.find(marker)? + marker.len();
    let rest = &document[start..];
    let end = rest.find(['\'', '"'])?;
    Some(&rest[..end])
}

fn valid_date(date: &str) -> bool {
    date.len() == 10
        && date.as_bytes()[4] == b'-'
        && date.as_bytes()[7] == b'-'
        && date
            .bytes()
            .enumerate()
            .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit())
}

fn validate_rates<'a>(rates: impl Iterator<Item = (&'a str, f64)>) -> Result<()> {
    let mut count = 0;
    for (code, rate) in rates {
        count += 1;
        if code.len() != 3 || !code.bytes().all(|byte| byte.is_ascii_uppercase()) {
            bail!("currency code {code:?} is not three upper-case letters");
        }
        if !rate.is_finite() || rate <= 0.0 {
            bail!("currency {code} has an invalid rate");
        }
    }
    if count == 0 || count > MAX_CURRENCIES {
        bail!("currency table holds {count} entries, which is out of bounds");
    }
    Ok(())
}

/// Maps a typed currency (ISO code, symbol or English name) to its ISO code.
pub fn code(token: &str) -> Option<&'static str> {
    let token = token.trim().trim_end_matches('.');
    if token.is_empty() || token.len() > 24 {
        return None;
    }
    let folded = token.to_lowercase();
    CURRENCIES
        .iter()
        .find(|(alias, _)| *alias == folded)
        .map(|(_, code)| *code)
}

/// Splits `100 usd`, `$100` or `100€` into an amount and a currency code.
pub fn parse_amount(text: &str) -> Option<(f64, &'static str)> {
    let text = text.trim();
    if let Some((amount, token)) = split_number(text)
        && let Some(code) = code(token)
    {
        return Some((amount, code));
    }
    // A symbol before the number, as people actually write money.
    let index = text
        .char_indices()
        .find(|(_, c)| c.is_ascii_digit() || matches!(c, '+' | '-'))?
        .0;
    let (symbol, rest) = text.split_at(index);
    let code = code(symbol)?;
    Some((
        crate::providers::calculator::units::parse_number(rest)?,
        code,
    ))
}

/// Splits a leading number from the text that follows it.
fn split_number(text: &str) -> Option<(f64, &str)> {
    let text = text.trim();
    if text.is_empty() || text.len() > 96 {
        return None;
    }
    let end = text
        .char_indices()
        .take_while(|(_, c)| c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | ',' | '_'))
        .last()
        .map_or(0, |(index, c)| index + c.len_utf8());
    if end == 0 {
        return None;
    }
    let amount = crate::providers::calculator::units::parse_number(&text[..end])?;
    Some((amount, text[end..].trim()))
}

/// Every alias the provider accepts. A symbol that several currencies share
/// stays with the most common one (`$` is the US dollar, `¥` the yen).
const CURRENCIES: &[(&str, &str)] = &[
    ("usd", "USD"),
    ("$", "USD"),
    ("dollar", "USD"),
    ("dollars", "USD"),
    ("usdollar", "USD"),
    ("eur", "EUR"),
    ("€", "EUR"),
    ("euro", "EUR"),
    ("euros", "EUR"),
    ("gbp", "GBP"),
    ("£", "GBP"),
    ("pound", "GBP"),
    ("pounds", "GBP"),
    ("pound sterling", "GBP"),
    ("sterling", "GBP"),
    ("jpy", "JPY"),
    ("¥", "JPY"),
    ("yen", "JPY"),
    ("円", "JPY"),
    ("chf", "CHF"),
    ("franc", "CHF"),
    ("francs", "CHF"),
    ("cad", "CAD"),
    ("aud", "AUD"),
    ("nzd", "NZD"),
    ("cny", "CNY"),
    ("rmb", "CNY"),
    ("yuan", "CNY"),
    ("inr", "INR"),
    ("₹", "INR"),
    ("rupee", "INR"),
    ("rupees", "INR"),
    ("krw", "KRW"),
    ("₩", "KRW"),
    ("won", "KRW"),
    ("sek", "SEK"),
    ("nok", "NOK"),
    ("dkk", "DKK"),
    ("isk", "ISK"),
    ("pln", "PLN"),
    ("czk", "CZK"),
    ("huf", "HUF"),
    ("ron", "RON"),
    ("bgn", "BGN"),
    ("rub", "RUB"),
    ("₽", "RUB"),
    ("ruble", "RUB"),
    ("rubles", "RUB"),
    ("brl", "BRL"),
    ("real", "BRL"),
    ("mxn", "MXN"),
    ("peso", "MXN"),
    ("pesos", "MXN"),
    ("zar", "ZAR"),
    ("try", "TRY"),
    ("₺", "TRY"),
    ("ils", "ILS"),
    ("₪", "ILS"),
    ("hkd", "HKD"),
    ("sgd", "SGD"),
    ("thb", "THB"),
    ("฿", "THB"),
    ("idr", "IDR"),
    ("myr", "MYR"),
    ("php", "PHP"),
    ("₱", "PHP"),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// The published document's own shape: single-quoted attributes, tabs and a
    /// nested Cube envelope. It is what the parser must survive, not a cleaned
    /// up version of it.
    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<gesmes:Envelope xmlns:gesmes="http://www.gesmes.org/xml/2002-08-01" xmlns="http://www.ecb.int/vocabulary/2002-08-01/eurofxref">
	<gesmes:subject>Reference rates</gesmes:subject>
	<gesmes:Sender>
		<gesmes:name>European Central Bank</gesmes:name>
	</gesmes:Sender>
	<Cube>
		<Cube time='2026-06-19'>
			<Cube currency='USD' rate='1.1467'/>
			<Cube currency='JPY' rate='184.88'/>
			<Cube currency='GBP' rate='0.86653'/>
			<Cube currency='CHF' rate='0.9342'/>
			<Cube currency='SEK' rate='11.2345'/>
		</Cube>
	</Cube>
</gesmes:Envelope>"#;

    fn snapshot() -> RatesSnapshot {
        parse_ecb_daily(SAMPLE.as_bytes()).unwrap()
    }

    fn rates(snapshot: RatesSnapshot) -> Arc<CurrencyRates> {
        CurrencyRates::from_snapshot(CurrencySettings::offline(), snapshot)
    }

    #[test]
    fn parses_the_ecb_envelope_into_a_table() {
        let snapshot = snapshot();
        assert_eq!(snapshot.date, "2026-06-19");
        assert_eq!(snapshot.rates["USD"], 1.1467);
        assert_eq!(snapshot.rates[BASE], 1.0);
        // Double-quoted attributes are accepted too, so a producer-side
        // serialization change is not a silent outage.
        let double = SAMPLE.replace('\'', "\"");
        assert_eq!(
            parse_ecb_daily(double.as_bytes()).unwrap().rates,
            snapshot.rates
        );
    }

    #[test]
    fn rejects_incomplete_reshaped_or_empty_documents() {
        assert!(parse_ecb_daily(b"").is_err());
        assert!(parse_ecb_daily(b"<gesmes:Envelope></gesmes:Envelope>").is_err());
        let truncated = &SAMPLE[..SAMPLE.len() - 20];
        assert!(parse_ecb_daily(truncated.as_bytes()).is_err());
        let no_date = SAMPLE.replace("time='2026-06-19'", "");
        assert!(parse_ecb_daily(no_date.as_bytes()).is_err());
        let bad_rate = SAMPLE.replace("rate='1.1467'", "rate='-1'");
        assert!(parse_ecb_daily(bad_rate.as_bytes()).is_err());
        let few = SAMPLE.replace("\n\t\t\t<Cube currency='SEK' rate='11.2345'/>", "");
        assert!(parse_ecb_daily(few.as_bytes()).is_err());
    }

    #[test]
    fn converts_through_the_euro() {
        let rates = rates(snapshot());
        let conversion = rates.convert(100.0, "USD", "EUR").unwrap();
        assert!((conversion.value - 87.206_766_809).abs() < 1e-6);
        assert_eq!(conversion.date, "2026-06-19");
        let round = rates.convert(conversion.value, "EUR", "USD").unwrap();
        assert!((round.value - 100.0).abs() < 1e-9);
        assert_eq!(rates.convert(1.0, "USD", "XYZ"), None);
        assert!(
            CurrencyRates::offline()
                .convert(1.0, "USD", "EUR")
                .is_none()
        );
    }

    #[test]
    fn reads_amounts_before_after_and_without_a_space() {
        assert_eq!(parse_amount("100 usd"), Some((100.0, "USD")));
        assert_eq!(parse_amount("100€"), Some((100.0, "EUR")));
        assert_eq!(parse_amount("€100"), Some((100.0, "EUR")));
        assert_eq!(parse_amount("$1,000.50"), Some((1000.5, "USD")));
        assert_eq!(parse_amount("dollars"), None);
        assert_eq!(parse_amount("100 kg"), None);
        // `pound` is a currency alias and a mass unit; which one applies is
        // decided by the other side of the conversion.
        assert_eq!(code("POUNDS"), Some("GBP"));
    }

    #[test]
    fn currency_aliases_are_lowercase_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for (alias, _) in CURRENCIES {
            assert_eq!(*alias, alias.to_lowercase(), "{alias}");
            assert!(seen.insert(*alias), "{alias} is listed twice");
        }
    }

    #[test]
    fn cache_round_trips_and_rejects_corrupt_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rates.json");
        let snapshot = snapshot();
        write_cache(&path, &snapshot).unwrap();
        let loaded = read_cache(&path).unwrap().unwrap();
        assert_eq!(loaded.date, snapshot.date);
        assert_eq!(loaded.rates, snapshot.rates);
        assert!(
            read_cache(&dir.path().join("missing.json"))
                .unwrap()
                .is_none()
        );

        fs::write(&path, b"{\"schema\":2}").unwrap();
        assert!(read_cache(&path).is_err());
        fs::write(&path, b"not json").unwrap();
        assert!(read_cache(&path).is_err());
        fs::write(&path, vec![b'x'; MAX_CACHE_BYTES + 1]).unwrap();
        assert!(read_cache(&path).is_err());
    }

    #[test]
    fn a_stale_table_refreshes_once_and_keeps_the_last_good_copy_on_failure() {
        #[derive(Default)]
        struct Source {
            calls: AtomicU32,
            fail: AtomicBool,
        }
        impl RateSource for Source {
            fn fetch(&self) -> Result<Vec<u8>> {
                self.calls.fetch_add(1, Ordering::AcqRel);
                if self.fail.load(Ordering::Acquire) {
                    bail!("offline");
                }
                Ok(SAMPLE.as_bytes().to_vec())
            }
        }
        let source = Arc::new(Source::default());
        let settings = CurrencySettings {
            cache: None,
            max_age: Duration::from_secs(3_600),
            refresh: true,
        };
        let stale = RatesSnapshot {
            date: "2026-06-18".into(),
            fetched_at: 1,
            rates: snapshot().rates,
        };
        let rates = CurrencyRates::with_source(settings.clone(), source.clone());
        *rates.snapshot.lock().unwrap() = Some(stale.clone());
        rates.maybe_refresh();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while source.calls.load(Ordering::Acquire) == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        while rates.generation() == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let stored = rates.snapshot().unwrap();
        assert_eq!(stored.date, "2026-06-19");
        assert!(stored.fetched_at > 1);
        assert_eq!(rates.generation(), 1);

        // A failure keeps the table and moves the next attempt out.
        source.fail.store(true, Ordering::Release);
        let failing = CurrencyRates::with_source(settings, source.clone());
        *failing.snapshot.lock().unwrap() = Some(stale.clone());
        failing.refresh_now();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while failing.refreshing.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let kept = failing.snapshot().unwrap();
        assert_eq!(kept.date, stale.date);
        assert_eq!(kept.fetched_at, stale.fetched_at);
        assert!(failing.next_attempt.load(Ordering::Acquire) > unix_now());
    }

    #[test]
    fn a_fresh_table_is_not_refreshed() {
        let source = Arc::new(EcbDaily);
        let settings = CurrencySettings {
            cache: None,
            max_age: Duration::from_secs(43_200),
            refresh: true,
        };
        let fresh = RatesSnapshot {
            date: "2026-06-19".into(),
            fetched_at: unix_now(),
            rates: snapshot().rates,
        };
        let rates = CurrencyRates::with_source(settings, source);
        *rates.snapshot.lock().unwrap() = Some(fresh);
        rates.maybe_refresh();
        assert!(!rates.refreshing.load(Ordering::Acquire));
    }
}
