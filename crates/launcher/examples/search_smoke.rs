//! Read-only file-index diagnostic. Does not open files or record usage.
//!
//!   cargo run -p launcher --example search_smoke -- [--backend fd|fsearch]
//!       [--runs N] <query> <absolute/root>
//!   cargo run -p launcher --example search_smoke -- --backend fsearch
//!       --quality queries.json <root>
//!
//! `--quality` reads the JSON array from fsearch's examples/quality.py `gen`
//! (each entry has `kind`, `q`, `want`) and reports top-1/top-5/MRR.
use launcher_agent::core::{CancellationToken, Provider, SearchContext, SearchQuery};
use launcher_agent::macos::{
    NativePlatform,
    fd_index::{FdConfig, FdIndex},
    fsearch_index::{FsearchConfig, FsearchIndex, default_index_dir},
    spotlight::FileSearch,
};
use launcher_agent::providers::files::FileProvider;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq)]
enum Backend {
    Fd,
    Fsearch,
}

fn main() -> anyhow::Result<()> {
    let mut backend = Backend::Fd;
    let mut runs = 2usize;
    let mut quality: Option<PathBuf> = None;
    let mut index_dir: Option<PathBuf> = None;
    let mut positional = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--backend" => match args.next().as_deref() {
                Some("fd") => backend = Backend::Fd,
                Some("fsearch") => backend = Backend::Fsearch,
                other => anyhow::bail!("--backend expects fd or fsearch, got {other:?}"),
            },
            "--runs" => {
                runs = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--runs needs a count"))?
                    .parse()?;
            }
            "--quality" => {
                quality = Some(
                    args.next()
                        .ok_or_else(|| anyhow::anyhow!("--quality needs a JSON file"))?
                        .into(),
                );
            }
            "--index" => {
                index_dir = Some(
                    args.next()
                        .ok_or_else(|| anyhow::anyhow!("--index needs a directory"))?
                        .into(),
                );
            }
            other => positional.push(other.to_string()),
        }
    }
    let root = positional
        .get(1)
        .map(PathBuf::from)
        .unwrap_or(std::env::current_dir()?)
        .canonicalize()?;
    let text = positional.first().cloned().unwrap_or_default();
    let token = CancellationToken::default();
    let search: Arc<dyn FileSearch> = match backend {
        Backend::Fd => {
            let cache = tempfile::tempdir()?;
            let started = Instant::now();
            let index = FdIndex::open(
                FdConfig {
                    roots: vec![root.clone()],
                    excluded: vec![],
                    ignored_dirs: vec![],
                    watch: false,
                },
                &cache.path().join("files.db"),
            )?;
            index.refresh(&token)?;
            let cold = started.elapsed().as_millis();
            println!(
                "backend=fd fd_index_ms={cold} indexed_entries={}",
                index.entry_count()
            );
            index
        }
        Backend::Fsearch => {
            let home = dirs::home_dir()
                .ok_or_else(|| anyhow::anyhow!("home directory unavailable"))?
                .canonicalize()?;
            let started = Instant::now();
            let index = FsearchIndex::open(FsearchConfig {
                roots: vec![root.clone()],
                excluded: vec![],
                ignored_dirs: vec![],
                index_dir: index_dir
                    .clone()
                    .unwrap_or_else(|| default_index_dir(&home)),
                home: home.clone(),
                legacy_cache: None,
                watch: true,
            })?;
            let deadline = Instant::now() + Duration::from_secs(300);
            let mut last_status = Instant::now();
            while !index.is_ready() {
                if Instant::now() > deadline {
                    anyhow::bail!(
                        "fsearch index did not become ready: {}",
                        index.status().unwrap_or_default()
                    );
                }
                if last_status.elapsed() >= Duration::from_secs(5) {
                    println!(
                        "status={}",
                        index.status().unwrap_or_else(|| "ready".into())
                    );
                    last_status = Instant::now();
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let cold = started.elapsed().as_millis();
            println!(
                "backend=fsearch fsearch_ready_ms={cold} indexed_entries={} index_mib={:.1} owner={} full_disk_access={} index_dir={}",
                index.entry_count(),
                index.index_bytes() as f64 / (1024.0 * 1024.0),
                index.is_owner(),
                index.has_full_disk_access(),
                index.index_dir().display()
            );
            index
        }
    };

    if let Some(quality) = quality {
        return report_quality(search, &root, &quality, &token);
    }

    let started = Instant::now();
    let candidates = search.search(&text, Some(&root), &token, usize::MAX)?;
    println!(
        "candidate_count={} discovery_ms={}",
        candidates.len(),
        started.elapsed().as_millis()
    );
    for path in candidates.iter().take(10) {
        println!("candidate_top={}", path.display());
    }
    let provider = FileProvider::new(search, Arc::new(NativePlatform), root.clone());
    let request = SearchQuery {
        raw: text.clone(),
        text: text.clone(),
    };
    let context = SearchContext {
        generation: 1,
        cancellation: token.clone(),
        limit: 50,
    };
    let started = Instant::now();
    let warmup = provider.search(&request, &context)?;
    println!(
        "warmup_ms={:.3} warmup_results={}",
        started.elapsed().as_secs_f64() * 1e3,
        warmup.len()
    );
    let mut timings = Vec::new();
    let mut last = Vec::new();
    for _ in 0..runs.max(1) {
        let started = Instant::now();
        let results = provider.search(&request, &context)?;
        timings.push(started.elapsed().as_secs_f64() * 1e3);
        assert!(results.len() <= 50);
        assert!(
            results
                .windows(2)
                .all(|pair| pair[0].score >= pair[1].score)
        );
        assert!(results.iter().all(|item| {
            PathBuf::from(item.payload["path"].as_str().unwrap()).starts_with(&root)
        }));
        last = results;
    }
    let (p50, p95) = percentiles(&mut timings);
    println!(
        "results={} p50_ms={p50:.3} p95_ms={p95:.3} runs={}",
        last.len(),
        timings.len()
    );
    for item in last.iter().take(5) {
        println!("top={}", item.payload["path"].as_str().unwrap_or_default());
    }
    Ok(())
}

fn report_quality(
    search: Arc<dyn FileSearch>,
    root: &Path,
    file: &Path,
    token: &CancellationToken,
) -> anyhow::Result<()> {
    let queries: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(file)?)?;
    let provider = FileProvider::new(search, Arc::new(NativePlatform), root.to_path_buf());
    let mut by_kind: BTreeMap<String, Vec<(usize, f64)>> = BTreeMap::new();
    for query in &queries {
        let text = query["q"].as_str().unwrap_or_default();
        let want: Vec<PathBuf> = query["want"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|path| root.join(path))
            .collect();
        let started = Instant::now();
        let results = provider.search(
            &SearchQuery {
                raw: text.into(),
                text: text.into(),
            },
            &SearchContext {
                generation: 1,
                cancellation: token.clone(),
                limit: 50,
            },
        )?;
        let ms = started.elapsed().as_secs_f64() * 1e3;
        let rank = results
            .iter()
            .position(|item| {
                let path = PathBuf::from(item.payload["path"].as_str().unwrap_or_default());
                want.contains(&path)
            })
            .map_or(0, |index| index + 1);
        by_kind
            .entry(query["kind"].as_str().unwrap_or("unknown").into())
            .or_default()
            .push((rank, ms));
    }
    let all: Vec<_> = by_kind.values().flatten().copied().collect();
    let mut rows: Vec<(String, Vec<(usize, f64)>)> = by_kind.into_iter().collect();
    rows.push(("ALL".into(), all));
    for (kind, values) in rows {
        let n = values.len();
        if n == 0 {
            continue;
        }
        let top1 = values.iter().filter(|(rank, _)| *rank == 1).count() as f64 / n as f64;
        let top5 = values
            .iter()
            .filter(|(rank, _)| (1..=5).contains(rank))
            .count() as f64
            / n as f64;
        let mrr = values
            .iter()
            .map(|(rank, _)| if *rank == 0 { 0.0 } else { 1.0 / *rank as f64 })
            .sum::<f64>()
            / n as f64;
        let mut ms: Vec<_> = values.iter().map(|(_, ms)| *ms).collect();
        let (p50, p95) = percentiles(&mut ms);
        println!(
            "quality kind={kind} n={n} top1={:.1}% top5={:.1}% mrr={:.3} p50_ms={p50:.3} p95_ms={p95:.3}",
            top1 * 100.0,
            top5 * 100.0,
            mrr
        );
    }
    Ok(())
}

fn percentiles(values: &mut [f64]) -> (f64, f64) {
    values.sort_by(f64::total_cmp);
    let at = |q: f64| -> f64 {
        if values.is_empty() {
            return 0.0;
        }
        let index = ((values.len() - 1) as f64 * q).round() as usize;
        values[index]
    };
    (at(0.50), at(0.95))
}
