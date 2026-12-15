//! End-to-end ordering contracts for the search pipeline.
//!
//! These tests pin the observable ranking semantics through the real
//! coordinator: an independent reimplementation of the documented scoring
//! formula must produce the same result order, exact names must dominate
//! usage, and pre-ranked file results must keep index order with launcher
//! history applied before truncation. Optimizations may not change any of it.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use launcher_agent::core::{
    ActionId, CancellationToken, HistoryStore, Item, ItemId, Provider, ProviderConfig, ProviderId,
    ProviderRegistry, SearchContext, SearchCoordinator, SearchQuery, UsageEvent, UsageStats,
};
use launcher_agent::macos::spotlight::FileSearch;
use launcher_agent::macos::{Application, Platform};
use launcher_agent::providers::apps::ApplicationProvider;
use launcher_agent::providers::calculator::CalculatorProvider;
use launcher_agent::providers::files::FileProvider;
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};

struct TestPlatform;
impl Platform for TestPlatform {
    fn launch_application(&self, _: &Path) -> anyhow::Result<()> {
        Ok(())
    }
    fn reveal_in_finder(&self, _: &Path) -> anyhow::Result<()> {
        Ok(())
    }
    fn open_url(&self, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
    fn copy_text(&self, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

fn app(bundle: &str, name: &str) -> Application {
    Application {
        path: PathBuf::from(format!("/Applications/{name}.app")),
        bundle_id: Some(bundle.to_owned()),
        display_name: name.to_owned(),
        unlocalized_name: None,
        executable_name: None,
        icon_path: None,
    }
}

fn record(
    history: &HistoryStore,
    provider: &str,
    item: &str,
    count: usize,
    age_days: i64,
) -> anyhow::Result<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let timestamp = now - age_days * 86_400;
    for _ in 0..count {
        history.record(&UsageEvent {
            query: "notes".into(),
            provider: ProviderId(provider.into()),
            item: ItemId(item.into()),
            action: ActionId("open".into()),
            timestamp,
        })?;
    }
    Ok(())
}

fn config(
    prefix: Option<&str>,
    priority: i32,
    default_search: bool,
    max_results: usize,
) -> ProviderConfig {
    ProviderConfig {
        enabled: true,
        prefix: prefix.map(str::to_owned),
        priority,
        default_search,
        max_results,
    }
}

/// The documented ranking formula, reimplemented independently. Optimizations
/// inside `core::ranking` must keep this ordering byte-for-byte.
fn reference_order(
    items: &[Item],
    query: &str,
    priority: i32,
    usage: &HashMap<(String, String), UsageStats>,
) -> Vec<String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let mut matcher = Matcher::new(Config::DEFAULT);
    let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let exact_query = query.trim().to_lowercase();
    let mut ranked: Vec<(bool, f64, String, String, String)> = items
        .iter()
        .map(|item| {
            let text = format!("{} {}", item.title, item.keywords.join(" "));
            let mut chars = Vec::new();
            let score = pattern
                .score(Utf32Str::new(&text, &mut chars), &mut matcher)
                .unwrap_or(0) as f64;
            let stats = usage.get(&(item.provider.0.clone(), item.id.0.clone()));
            let uses = stats.map_or(0, |stats| stats.count);
            let recency = stats
                .and_then(|stats| stats.last_used)
                .map_or(0.0, |timestamp| {
                    let age_days = now.saturating_sub(timestamp).max(0) as f64 / 86_400.0;
                    1.0 / (1.0 + age_days / 30.0)
                });
            let exact = !exact_query.is_empty() && item.title.trim().to_lowercase() == exact_query;
            (
                exact,
                score + f64::from(priority) + (uses as f64).ln_1p() + recency,
                item.title.clone(),
                item.provider.0.clone(),
                item.id.0.clone(),
            )
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.total_cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.4.cmp(&b.4))
    });
    ranked.into_iter().map(|entry| entry.4).collect()
}

#[test]
fn mixed_query_matches_the_documented_ranking_formula() {
    let apps = vec![
        app("com.test.notes", "Notes"),
        app("com.test.notesy", "Notesy"),
        app("com.test.notebooks", "Notebooks"),
        app("com.test.parade", "Notes Parade"),
        app("com.test.stonotes", "Stonotes"),
    ];
    let history = Arc::new(HistoryStore::in_memory().unwrap());
    // The exact name carries almost no usage; a fuzzy neighbour carries a lot.
    // Exactness must still win.
    record(&history, "apps", "apps:com.test.notes", 1, 90).unwrap();
    record(&history, "apps", "apps:com.test.notesy", 30, 0).unwrap();
    record(&history, "apps", "apps:com.test.parade", 2, 60).unwrap();

    let platform: Arc<dyn Platform> = Arc::new(TestPlatform);
    let apps_provider = Arc::new(ApplicationProvider::new(apps, platform.clone()));
    let mut registry = ProviderRegistry::new();
    registry
        .register(apps_provider.clone(), config(Some("/apps"), 100, true, 10))
        .unwrap();
    registry
        .register(
            Arc::new(CalculatorProvider::new(platform)),
            config(Some("="), 90, true, 1),
        )
        .unwrap();

    let coordinator = SearchCoordinator::new(Arc::new(registry), history.clone(), 50);
    let session = coordinator.start("notes".into());
    let final_items;
    loop {
        let update = session.receiver.recv_blocking().unwrap();
        assert!(
            update.errors.is_empty(),
            "provider errors: {:?}",
            update.errors
        );
        if update.complete {
            final_items = update.items;
            break;
        }
    }

    // The provider runs directly, exactly as the coordinator invoked it.
    let ctx = SearchContext {
        generation: 1,
        cancellation: CancellationToken::default(),
        limit: 10,
    };
    let search = SearchQuery {
        raw: "notes".into(),
        text: "notes".into(),
    };
    let produced = apps_provider.search(&search, &ctx).unwrap();
    assert!(!produced.is_empty());
    let usage = history.snapshot_for(&produced).unwrap();
    let expected = reference_order(&produced, "notes", 100, &usage);

    let got: Vec<String> = final_items.iter().map(|item| item.id.0.clone()).collect();
    assert_eq!(got, expected);
    assert_eq!(
        got[0], "apps:com.test.notes",
        "exact name must outrank usage"
    );
}

/// Pre-ranked files in registration order; scores descend with position.
struct OrderedIndex {
    paths: Vec<PathBuf>,
}

impl FileSearch for OrderedIndex {
    fn is_indexed(&self) -> bool {
        true
    }
    fn pre_ranked(&self) -> bool {
        true
    }
    fn hit_score(&self, path: &Path) -> Option<f64> {
        self.paths
            .iter()
            .position(|candidate| candidate == path)
            .map(|position| 100.0 - position as f64)
    }
    fn search(
        &self,
        text: &str,
        _root: Option<&Path>,
        _token: &CancellationToken,
        limit: usize,
    ) -> anyhow::Result<Vec<PathBuf>> {
        let needle = text.trim().to_lowercase();
        let selected = self
            .paths
            .iter()
            .filter(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().to_lowercase().contains(&needle))
                    .unwrap_or(false)
            })
            .take(limit)
            .cloned()
            .collect();
        Ok(selected)
    }
}

#[test]
fn scoped_file_query_keeps_index_order_plus_history_and_truncates() {
    let paths: Vec<_> = (0..80)
        .map(|i| PathBuf::from(format!("/Users/bench/Documents/report-{i:04}.md")))
        .collect();
    let history = Arc::new(HistoryStore::in_memory().unwrap());
    // Heavy recent usage on a mid-table file must lift it above every
    // index-only score, while the rest keeps descending index order.
    record(
        &history,
        "files",
        &format!("file:{}", paths[10].display()),
        20,
        0,
    )
    .unwrap();

    let mut registry = ProviderRegistry::new();
    let index_paths = paths.clone();
    registry
        .register(
            Arc::new(
                FileProvider::new(
                    Arc::new(OrderedIndex { paths: index_paths }),
                    Arc::new(TestPlatform),
                    PathBuf::from("/Users/bench"),
                )
                .with_roots(vec![PathBuf::from("/Users/bench")])
                .with_history(history),
            ),
            config(Some("/"), 80, false, 50),
        )
        .unwrap();
    let coordinator = SearchCoordinator::new(
        Arc::new(registry),
        Arc::new(HistoryStore::in_memory().unwrap()),
        50,
    );

    let session = coordinator.start("/ report".into());
    let final_items;
    loop {
        let update = session.receiver.recv_blocking().unwrap();
        assert!(
            update.errors.is_empty(),
            "provider errors: {:?}",
            update.errors
        );
        if update.complete {
            final_items = update.items;
            break;
        }
    }

    assert_eq!(final_items.len(), 50, "results must truncate to the limit");
    assert_eq!(
        final_items[0].id.0,
        format!("file:{}", paths[10].display()),
        "history must lift a favorite above index-only scores"
    );
    let rest: Vec<String> = final_items[1..]
        .iter()
        .map(|item| item.id.0.clone())
        .collect();
    let expected: Vec<_> = (0..50)
        .filter(|position| *position != 10)
        .map(|position| format!("file:{}", paths[position].display()))
        .collect();
    // Positions 50..80 are cut by the limit; the survivors are the first 50
    // positions except the favorite, in descending index order.
    assert_eq!(expected.len(), 49);
    assert_eq!(rest, expected);
    assert!(final_items.iter().all(|item| item.provider.0 == "files"));
}
