//! Keystroke-to-results latency for the launcher search pipeline.
//!
//! Every fixture is synthetic and deterministic: no application discovery, no
//! filesystem index, no network, no pasteboard. Each workload owns a freshly
//! built registry and history so no state crosses workload boundaries, and the
//! provider configurations mirror `config/config.example.toml` defaults.

use std::{
    hint::black_box,
    path::{Path, PathBuf},
    sync::Arc,
};

use criterion::{Criterion, criterion_group, criterion_main};
use launcher_agent::core::{
    ActionId, CancellationToken, HistoryStore, ItemId, Provider, ProviderConfig, ProviderId,
    ProviderRegistry, SearchContext, SearchCoordinator, SearchQuery, UsageEvent,
};
use launcher_agent::macos::spotlight::FileSearch;
use launcher_agent::macos::{Application, Platform};
use launcher_agent::providers::apps::ApplicationProvider;
use launcher_agent::providers::calculator::CalculatorProvider;
use launcher_agent::providers::files::FileProvider;

const HOME: &str = "/Users/bench";
const QUERY: &str = "not";
const FILE_QUERY: &str = "report";
const CALC_QUERY: &str = "12*(3+4)^2/3.5";

/// Names chosen to give the mixed query real competition, exact-match
/// candidates, and a couple of non-ASCII titles that exercise nucleo's
/// grapheme path. The remainder of the catalog is generated deterministically.
const CORE_APP_NAMES: &[&str] = &[
    "Safari",
    "Notes",
    "Notion",
    "Notesnook",
    "NotePlan",
    "Notable",
    "Finder",
    "Messages",
    "Music",
    "Photos",
    "Chrome",
    "Chromium",
    "Chart Studio",
    "Xcode",
    "Visual Studio Code",
    "Android Studio",
    "Sublime Text",
    "Firefox",
    "Übersicht",
    "Notes Ünicode",
];

fn app(index: usize, name: &str) -> Application {
    Application {
        path: PathBuf::from(format!("/Applications/{name}.app")),
        bundle_id: Some(format!("com.maccer.demo.{index:03}")),
        display_name: name.to_owned(),
        unlocalized_name: Some(format!("{name} Raw")),
        executable_name: Some(format!(
            "{}bin",
            name.split_whitespace().next().unwrap_or(name)
        )),
        icon_path: None,
    }
}

fn synthetic_applications(total: usize) -> Vec<Application> {
    let mut apps: Vec<_> = CORE_APP_NAMES
        .iter()
        .enumerate()
        .map(|(index, name)| app(index, name))
        .collect();
    let mut index = CORE_APP_NAMES.len();
    while apps.len() < total {
        let name = match (index / 3) % 3 {
            0 => format!("Note Plugin {index:03}"),
            1 => format!("Chart Studio {index:03}"),
            _ => format!("Insta Photo {index:03}"),
        };
        apps.push(app(index, &name));
        index += 1;
    }
    apps
}

fn file_paths(total: usize) -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(total);
    for i in 0..total {
        let name = match i % 4 {
            0 => format!("{FILE_QUERY}-{i:04}.md"),
            1 => format!("notes-{i:04}.txt"),
            2 => format!("invoice-{i:04}.pdf"),
            _ => format!("photo {i:04}.png"),
        };
        let folder = match i % 3 {
            0 => "Documents",
            1 => "Downloads",
            _ => "Desktop",
        };
        paths.push(PathBuf::from(format!("{HOME}/{folder}/{name}")));
    }
    paths
}

/// A deterministic stand-in for the pre-ranked fsearch index. The backend's
/// own matching cost is kept trivial so the suite measures maccer's pipeline,
/// not the fixture.
struct FakeIndex {
    entries: Vec<(PathBuf, String)>,
}

impl FakeIndex {
    fn new(paths: Vec<PathBuf>) -> Self {
        let entries = paths
            .into_iter()
            .map(|path| {
                let lower = path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                (path, lower)
            })
            .collect();
        Self { entries }
    }
}

impl FileSearch for FakeIndex {
    fn is_indexed(&self) -> bool {
        true
    }
    fn pre_ranked(&self) -> bool {
        true
    }
    fn hit_score(&self, path: &Path) -> Option<f64> {
        let name = path.file_name()?.to_string_lossy();
        let sum: u32 = name.bytes().map(u32::from).sum();
        Some(f64::from(sum % 128))
    }
    /// Mirrors fsearch: directory flags come from the index, not the disk.
    fn is_directory(&self, _path: &Path) -> bool {
        false
    }
    fn search(
        &self,
        text: &str,
        root: Option<&Path>,
        _token: &CancellationToken,
        limit: usize,
    ) -> anyhow::Result<Vec<PathBuf>> {
        let needle = text.trim().to_lowercase();
        let mut selected = Vec::new();
        for (path, lower_name) in &self.entries {
            if let Some(root) = root
                && !path.starts_with(root)
            {
                continue;
            }
            if needle.is_empty() || lower_name.contains(&needle) {
                selected.push(path.clone());
                if selected.len() >= limit {
                    break;
                }
            }
        }
        Ok(selected)
    }
}

struct BenchPlatform;
impl Platform for BenchPlatform {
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

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn record_app(
    history: &HistoryStore,
    app: &Application,
    query: &str,
    count: usize,
    age_days: i64,
) -> anyhow::Result<()> {
    let item = ItemId(
        app.bundle_id
            .as_deref()
            .map(|bundle| format!("apps:{bundle}"))
            .unwrap_or_else(|| format!("apps:{}", app.path.display())),
    );
    let timestamp = now_secs() - age_days * 86_400;
    for _ in 0..count {
        history.record(&UsageEvent {
            query: query.to_owned(),
            provider: ProviderId("apps".into()),
            item: item.clone(),
            action: ActionId("open".into()),
            timestamp,
        })?;
    }
    Ok(())
}

fn record_file(
    history: &HistoryStore,
    path: &Path,
    count: usize,
    age_days: i64,
) -> anyhow::Result<()> {
    let timestamp = now_secs() - age_days * 86_400;
    for _ in 0..count {
        history.record(&UsageEvent {
            query: format!("{FILE_QUERY} files"),
            provider: ProviderId("files".into()),
            item: ItemId(format!("file:{}", path.display())),
            action: ActionId("open".into()),
            timestamp,
        })?;
    }
    Ok(())
}

/// Seeds usage rows the way a real launcher accumulates them: one heavy
/// favorite, a spread of light users, and history on a slice of the file pool.
fn seed_history(history: &HistoryStore, apps: &[Application], files: &[PathBuf]) {
    if apps.len() > CORE_APP_NAMES.len() {
        record_app(history, &apps[1], QUERY, 24, 0).unwrap();
        record_app(history, &apps[2], QUERY, 3, 12).unwrap();
        for (index, app) in apps.iter().enumerate().skip(CORE_APP_NAMES.len()) {
            if index % 9 == 0 {
                record_app(history, app, QUERY, (index % 13) + 1, (index % 45) as i64).unwrap();
            }
        }
    }
    for (index, path) in files.iter().enumerate().step_by(50) {
        record_file(history, path, (index % 7) + 1, (index % 30) as i64).unwrap();
    }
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

fn query(text: &str) -> SearchQuery {
    SearchQuery {
        raw: text.to_owned(),
        text: text.to_owned(),
    }
}

fn context(limit: usize) -> SearchContext {
    SearchContext {
        generation: 1,
        cancellation: CancellationToken::default(),
        limit,
    }
}

fn apps_files_calculator_registry(
    apps: Vec<Application>,
    files: Vec<PathBuf>,
    history: &Arc<HistoryStore>,
) -> Arc<ProviderRegistry> {
    let platform: Arc<dyn Platform> = Arc::new(BenchPlatform);
    let mut registry = ProviderRegistry::new();
    registry
        .register(
            Arc::new(ApplicationProvider::new(apps, platform.clone())),
            config(Some("/apps"), 100, true, 10),
        )
        .unwrap();
    registry
        .register(
            Arc::new(CalculatorProvider::new(platform.clone())),
            config(Some("="), 90, true, 1),
        )
        .unwrap();
    registry
        .register(
            Arc::new(
                FileProvider::new(
                    Arc::new(FakeIndex::new(files)),
                    platform,
                    PathBuf::from(HOME),
                )
                .with_roots(vec![PathBuf::from(HOME)])
                .with_history(history.clone()),
            ),
            config(Some("/"), 80, false, 50),
        )
        .unwrap();
    Arc::new(registry)
}

/// The most common user action: typing a few letters of an application name
/// while apps and the calculator are in the mixed pool.
fn bench_typical(c: &mut Criterion) {
    let apps = synthetic_applications(240);
    let files = file_paths(2000);
    let history = Arc::new(HistoryStore::in_memory().unwrap());
    seed_history(&history, &apps, &files);
    let registry = apps_files_calculator_registry(apps, files, &history);
    let coordinator = SearchCoordinator::new(registry, history, 50);
    c.bench_function("typical", |b| {
        b.iter(|| {
            let session = coordinator.start(QUERY.to_owned());
            loop {
                let update = session.receiver.recv_blocking().unwrap();
                black_box(&update.items);
                black_box(&update.errors);
                if update.complete {
                    break;
                }
            }
        });
    });
}

/// Opening the launcher without typing: every app matches the empty pattern.
fn bench_small_empty(c: &mut Criterion) {
    let apps = synthetic_applications(240);
    let history = Arc::new(HistoryStore::in_memory().unwrap());
    seed_history(&history, &apps, &[]);
    let platform: Arc<dyn Platform> = Arc::new(BenchPlatform);
    let mut registry = ProviderRegistry::new();
    registry
        .register(
            Arc::new(ApplicationProvider::new(apps, platform.clone())),
            config(Some("/apps"), 100, true, 10),
        )
        .unwrap();
    registry
        .register(
            Arc::new(CalculatorProvider::new(platform)),
            config(Some("="), 90, true, 1),
        )
        .unwrap();
    let coordinator = SearchCoordinator::new(Arc::new(registry), history, 50);
    c.bench_function("small_empty", |b| {
        b.iter(|| {
            let session = coordinator.start(String::new());
            loop {
                let update = session.receiver.recv_blocking().unwrap();
                black_box(&update.items);
                if update.complete {
                    break;
                }
            }
        });
    });
}

/// The pure application fuzzy-match path, isolated from coordinator threads.
fn bench_apps_warm(c: &mut Criterion) {
    let provider = ApplicationProvider::new(synthetic_applications(240), Arc::new(BenchPlatform));
    let search = query("chr");
    let ctx = context(10);
    c.bench_function("apps_warm", |b| {
        b.iter(|| black_box(provider.search(&search, &ctx).unwrap()));
    });
}

/// The pre-ranked file pipeline in isolation: pool construction, history
/// aggregation over the pool, scoring and truncation.
fn bench_files_pool(c: &mut Criterion) {
    let history = Arc::new(HistoryStore::in_memory().unwrap());
    let files = file_paths(2000);
    seed_history(&history, &[], &files);
    let provider = FileProvider::new(
        Arc::new(FakeIndex::new(files)),
        Arc::new(BenchPlatform),
        PathBuf::from(HOME),
    )
    .with_roots(vec![PathBuf::from(HOME)])
    .with_history(history);
    let search = query(FILE_QUERY);
    let ctx = context(50);
    c.bench_function("files_pool", |b| {
        b.iter(|| black_box(provider.search(&search, &ctx).unwrap()));
    });
}

/// A scoped file query through the coordinator, as issued by the file route.
fn bench_files_scope(c: &mut Criterion) {
    let files = file_paths(2000);
    let history = Arc::new(HistoryStore::in_memory().unwrap());
    seed_history(&history, &[], &files);
    let platform: Arc<dyn Platform> = Arc::new(BenchPlatform);
    let mut registry = ProviderRegistry::new();
    registry
        .register(
            Arc::new(
                FileProvider::new(
                    Arc::new(FakeIndex::new(files)),
                    platform,
                    PathBuf::from(HOME),
                )
                .with_roots(vec![PathBuf::from(HOME)])
                .with_history(history.clone()),
            ),
            config(Some("/"), 80, false, 50),
        )
        .unwrap();
    let coordinator = SearchCoordinator::new(Arc::new(registry), history, 50);
    let scoped = format!("/ {FILE_QUERY}");
    c.bench_function("files_scope", |b| {
        b.iter(|| {
            let session = coordinator.start(scoped.clone());
            loop {
                let update = session.receiver.recv_blocking().unwrap();
                black_box(&update.items);
                black_box(&update.errors);
                if update.complete {
                    break;
                }
            }
        });
    });
}

/// Expression evaluation and answer construction, without rates fetching.
fn bench_calculator(c: &mut Criterion) {
    let provider = CalculatorProvider::new(Arc::new(BenchPlatform));
    let search = query(CALC_QUERY);
    let ctx = context(1);
    c.bench_function("calculator", |b| {
        b.iter(|| black_box(provider.search(&search, &ctx).unwrap()));
    });
}

criterion_group!(
    benches,
    bench_typical,
    bench_small_empty,
    bench_apps_warm,
    bench_files_pool,
    bench_files_scope,
    bench_calculator
);
criterion_main!(benches);
