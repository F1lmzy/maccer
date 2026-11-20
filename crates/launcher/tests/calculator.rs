//! The calculator as a shared provider.
//!
//! These are the tests that stand in for frontend work: a provider that is
//! registered is listed, navigable from the home menu, searchable in mixed
//! search, renders as an ordinary row with actions and details, and publishes
//! its own scope command. Nothing here names the provider except the ids the
//! provider itself publishes.
use launcher_agent::client::Client;
use launcher_agent::core::{HistoryStore, ProviderConfig};
use launcher_agent::macos::Platform;
use launcher_agent::protocol::{
    ContentBlock, GetDetailsParams, InvokeActionParams, Presentation, Route,
};
use launcher_agent::providers::calculator::{
    CalculatorProvider, CurrencyRates, CurrencySettings, RateSource, RatesSnapshot,
};
use launcher_agent::service::{CalculatorServiceProvider, Server, Service, ServiceProvider};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread,
    time::Duration,
};

const ECB_SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<gesmes:Envelope xmlns:gesmes="http://www.gesmes.org/xml/2002-08-01" xmlns="http://www.ecb.int/vocabulary/2002-08-01/eurofxref">
<Cube>
<Cube time="2026-06-19">
<Cube currency="USD" rate="1.1467"/>
<Cube currency="JPY" rate="184.88"/>
<Cube currency="GBP" rate="0.86653"/>
<Cube currency="CHF" rate="0.9342"/>
<Cube currency="SEK" rate="11.2345"/>
</Cube>
</Cube>
</gesmes:Envelope>"#;

#[derive(Default)]
struct Desktop(Mutex<Vec<String>>);

impl Platform for Desktop {
    fn launch_application(&self, _: &Path) -> anyhow::Result<()> {
        panic!("a calculation never launches an application")
    }
    fn reveal_in_finder(&self, _: &Path) -> anyhow::Result<()> {
        panic!("a calculation never reveals a file")
    }
    fn open_url(&self, url: &str) -> anyhow::Result<()> {
        self.0.lock().unwrap().push(format!("open:{url}"));
        Ok(())
    }
    fn copy_text(&self, text: &str) -> anyhow::Result<()> {
        self.0.lock().unwrap().push(format!("copy:{text}"));
        Ok(())
    }
}

/// Counts fetches so a test can prove the refresh really ran.
#[derive(Default)]
struct OfflineSource(AtomicU32);

impl RateSource for OfflineSource {
    fn fetch(&self) -> anyhow::Result<Vec<u8>> {
        self.0.fetch_add(1, Ordering::AcqRel);
        Ok(ECB_SAMPLE.as_bytes().to_vec())
    }
}

struct Running {
    dir: tempfile::TempDir,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<anyhow::Result<()>>>,
    desktop: Arc<Desktop>,
    source: Arc<OfflineSource>,
}

impl Running {
    /// A calculator with a cached table (so conversion works offline) and a
    /// refresh that is enabled but served by a fake source.
    fn new(refresh: bool) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let desktop = Arc::new(Desktop::default());
        let source = Arc::new(OfflineSource::default());
        let mut rates = BTreeMap::new();
        rates.insert("EUR".to_string(), 1.0);
        rates.insert("USD".to_string(), 1.1467);
        rates.insert("GBP".to_string(), 0.86653);
        let settings = CurrencySettings {
            cache: None,
            max_age: Duration::from_secs(43_200),
            refresh,
        };
        let rates = CurrencyRates::from_snapshot_with_source(
            settings,
            RatesSnapshot {
                date: "2026-06-19".into(),
                // Fresh enough that a search does not start a refresh behind the
                // test's back; the scope command below is the only trigger.
                fetched_at: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs(),
                rates,
            },
            source.clone(),
        );
        let calculator: Arc<dyn ServiceProvider> = Arc::new(CalculatorServiceProvider::new(
            CalculatorProvider::with_rates(desktop.clone(), rates),
        ));
        let history = Arc::new(HistoryStore::in_memory().unwrap());
        let service = Service::new(
            vec![(
                calculator,
                ProviderConfig {
                    enabled: true,
                    prefix: Some("=".into()),
                    priority: 90,
                    default_search: true,
                    max_results: 1,
                },
            )],
            history,
        )
        .unwrap();
        let dir = tempfile::Builder::new()
            .prefix("mc-calculator-")
            .tempdir_in("/tmp")
            .unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let server = Server::bind(dir.path().join("rpc"), service).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker = Some(thread::spawn(move || server.serve_until(&worker_stop)));
        Self {
            dir,
            stop,
            worker,
            desktop,
            source,
        }
    }

    fn client(&self) -> Client {
        Client::connect(self.dir.path().join("rpc")).unwrap()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.worker.take().unwrap().join().unwrap().unwrap();
    }
}

fn params(
    snapshot: &launcher_agent::protocol::ViewSnapshot,
    action: &str,
    operation: &str,
) -> InvokeActionParams {
    let descriptor = snapshot
        .sections
        .iter()
        .flat_map(|section| &section.items)
        .find(|item| item.provider_id == "calculator")
        .unwrap()
        .actions
        .iter()
        .find(|action_ref| action_ref.id == action)
        .unwrap();
    InvokeActionParams {
        view_id: snapshot.view_id.clone(),
        revision: snapshot.revision.clone(),
        action_ref: descriptor.action_ref.clone(),
        operation_id: operation.into(),
        confirmed: false,
        input: Default::default(),
    }
}

#[test]
fn a_registered_provider_is_listed_navigable_and_answering_without_frontend_knowledge() {
    let running = Running::new(true);
    let mut client = running.client();

    // 1. The provider list carries everything a frontend needs to draw a menu.
    let providers = client.providers().unwrap();
    let calculator = providers
        .iter()
        .find(|provider| provider.id == "calculator")
        .expect("the calculator is registered");
    assert_eq!(calculator.name, "Calculator");
    assert_eq!(calculator.kind, "calculator");
    assert!(!calculator.explicit_scope);
    assert!(calculator.description.contains("convert"));

    // 2. An empty home query lists it as one navigable row, and naming it routes
    //    into its scope.
    let home = client.open_view(Route::Home, "", 20).unwrap();
    let menu = home
        .sections
        .iter()
        .flat_map(|section| &section.items)
        .find(|item| item.id == "calculator")
        .expect("the provider has a menu row");
    assert_eq!(menu.title, "Calculator");
    assert_eq!(menu.kind, "provider");
    let route = client
        .invoke(&InvokeActionParams {
            view_id: home.view_id.clone(),
            revision: home.revision.clone(),
            action_ref: menu.actions[0].action_ref.clone(),
            operation_id: "open-calculator".into(),
            confirmed: false,
            input: Default::default(),
        })
        .unwrap();
    let Some(Presentation::Navigate { route }) = route.presentation else {
        panic!("a menu row navigates");
    };
    assert_eq!(
        route,
        Route::Provider {
            provider_id: "calculator".into()
        }
    );

    // 3. It answers in mixed search with no prefix at all, which is why its
    //    default is `default_search = true`.
    let mixed = client.query_view(&home.view_id, "5 km to mi").unwrap();
    let row = mixed
        .sections
        .iter()
        .flat_map(|section| &section.items)
        .find(|item| item.provider_id == "calculator")
        .expect("conversions answer in mixed search");
    assert_eq!(row.title, "3.106856 mi");
    assert_eq!(row.subtitle.as_deref(), Some("5 km to mi · Length"));
    assert_eq!(row.kind, "calculation");

    // 4. A query that is not a calculation produces nothing, not an error.
    let quiet = client.query_view(&home.view_id, "safari").unwrap();
    assert!(quiet.errors.is_empty());
    assert!(
        !quiet
            .sections
            .iter()
            .flat_map(|section| &section.items)
            .any(|item| item.provider_id == "calculator")
    );
}

#[test]
fn a_conversion_row_carries_its_actions_details_and_no_private_payload() {
    let running = Running::new(true);
    let mut client = running.client();
    let view = client
        .open_view(
            Route::Provider {
                provider_id: "calculator".into(),
            },
            "100 usd in eur",
            20,
        )
        .unwrap();
    let row = view
        .sections
        .iter()
        .flat_map(|section| &section.items)
        .next()
        .expect("the conversion is answered")
        .clone();
    assert_eq!(row.title, "87.21 EUR");
    let Some(launcher_agent::protocol::DomainData::Calculation {
        schema_version,
        expression,
        result,
    }) = &row.data
    else {
        panic!("a calculation publishes calculation domain data");
    };
    assert_eq!(*schema_version, 1);
    assert_eq!(expression, "100 usd in eur");
    assert_eq!(result, "87.21 EUR");
    assert!(row.details_available);
    assert_eq!(
        row.actions
            .iter()
            .map(|action| action.title.as_str())
            .collect::<Vec<_>>(),
        ["Copy Result", "Copy Number"]
    );
    // The provider's payload stays on the service side.
    let encoded = serde_json::to_string(&view).unwrap();
    assert!(!encoded.contains("payload"));

    // Details are provider-authored display blocks, not recomputed maths.
    let details = client
        .get_details(&GetDetailsParams {
            view_id: view.view_id.clone(),
            revision: view.revision.clone(),
            provider_id: "calculator".into(),
            item_id: row.id.clone(),
        })
        .unwrap();
    assert!(matches!(
        &details.content[0],
        ContentBlock::Value { value, .. } if value == "87.21 EUR"
    ));
    assert!(matches!(
        &details.content[2],
        ContentBlock::Metadata { entries, .. }
            if entries.iter().any(|entry| entry.label == "Rate date" && entry.value == "2026-06-19")
    ));

    // Actions copy exactly what the row shows, then close the frontend.
    let result = client
        .invoke(&params(&view, "copy", "copy-result-once"))
        .unwrap();
    assert!(matches!(result.presentation, Some(Presentation::Close)));
    client
        .invoke(&params(&view, "copy-number", "copy-number-once"))
        .unwrap();
    assert_eq!(
        *running.desktop.0.lock().unwrap(),
        ["copy:87.21 EUR".to_string(), "copy:87.21".to_string()]
    );
}

#[test]
fn the_scope_publishes_a_rate_refresh_command_that_never_waits_for_the_network() {
    let running = Running::new(true);
    let mut client = running.client();
    let view = client
        .open_view(
            Route::Provider {
                provider_id: "calculator".into(),
            },
            "100 usd in eur",
            1,
        )
        .unwrap();
    let command = view
        .scope_actions
        .iter()
        .find(|command| command.title == "Refresh Currency Rates")
        .expect("the scope publishes its refresh command")
        .clone();
    assert!(command.confirmation.is_none() && command.input.is_none());
    let result = client
        .invoke(&InvokeActionParams {
            view_id: view.view_id.clone(),
            revision: view.revision.clone(),
            action_ref: command.action_ref.clone(),
            operation_id: "refresh-rates".into(),
            confirmed: false,
            input: Default::default(),
        })
        .unwrap();
    let Some(Presentation::KeepOpen { message }) = &result.presentation else {
        panic!("a background refresh reports what it started");
    };
    assert!(message.contains("background"), "{message}");
    // The fetch runs on its own thread, so a second command joins it instead of
    // blocking the session on the network.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while running.source.0.load(Ordering::Acquire) == 0 && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(running.source.0.load(Ordering::Acquire), 1);
}

#[test]
fn a_service_that_may_not_refresh_publishes_no_command() {
    let running = Running::new(false);
    let mut client = running.client();
    let view = client
        .open_view(
            Route::Provider {
                provider_id: "calculator".into(),
            },
            "2+2",
            1,
        )
        .unwrap();
    assert!(view.scope_actions.is_empty());
    assert_eq!(
        view.sections
            .iter()
            .flat_map(|section| &section.items)
            .next()
            .unwrap()
            .title,
        "4"
    );
    assert_eq!(running.source.0.load(Ordering::Acquire), 0);
}
