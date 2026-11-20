use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use crate::core::{
    CancellationToken, HistoryStore, Item, ParsedQuery, ProviderId, ProviderRegistry, QueryMode,
    SearchContext, SearchQuery,
};

#[derive(Clone, Debug)]
pub struct ProviderFailure {
    pub provider: ProviderId,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct SearchUpdate {
    pub generation: u64,
    pub items: Vec<Item>,
    pub errors: Vec<ProviderFailure>,
    pub complete: bool,
}

pub struct SearchSession {
    pub generation: u64,
    pub receiver: UpdateReceiver,
    pub cancellation: CancellationToken,
}

/// Receiving end of a search. Dropping it cancels the search, so a
/// consumer that walks away stops provider work deterministically,
/// without any watcher polling for receiver loss.
pub struct UpdateReceiver {
    receiver: async_channel::Receiver<SearchUpdate>,
    cancellation: CancellationToken,
}

impl UpdateReceiver {
    pub fn recv(&self) -> async_channel::Recv<'_, SearchUpdate> {
        self.receiver.recv()
    }
    pub fn recv_blocking(&self) -> Result<SearchUpdate, async_channel::RecvError> {
        self.receiver.recv_blocking()
    }
    pub fn try_recv(&self) -> Result<SearchUpdate, async_channel::TryRecvError> {
        self.receiver.try_recv()
    }
}

impl Drop for UpdateReceiver {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

pub struct SearchCoordinator {
    pub registry: Arc<ProviderRegistry>,
    history: Arc<HistoryStore>,
    limit: usize,
    generation: AtomicU64,
    active: std::sync::Mutex<Option<CancellationToken>>,
    pool: std::sync::Mutex<Option<Arc<ProviderPool>>>,
    fan_in: std::sync::Mutex<Option<Arc<ProviderPool>>>,
}

impl SearchCoordinator {
    pub fn new(registry: Arc<ProviderRegistry>, history: Arc<HistoryStore>, limit: usize) -> Self {
        Self {
            registry,
            history,
            limit,
            generation: AtomicU64::new(0),
            active: std::sync::Mutex::new(None),
            pool: std::sync::Mutex::new(None),
            fan_in: std::sync::Mutex::new(None),
        }
    }
    /// Worker threads reused across searches; provider jobs are short and
    /// token-checked, so parked workers beat a fresh thread per keystroke.
    /// Dispatch never blocks on a saturated pool: a full queue falls back
    /// to a dedicated thread, preserving spawn-per-provider liveness.
    fn pool_or_init(
        &self,
        slot: &std::sync::Mutex<Option<Arc<ProviderPool>>>,
        workers: usize,
    ) -> Arc<ProviderPool> {
        slot.lock()
            .unwrap_or_else(|error| error.into_inner())
            .get_or_insert_with(|| Arc::new(ProviderPool::spawn_pool(workers)))
            .clone()
    }
    fn provider_pool(&self) -> Arc<ProviderPool> {
        self.pool_or_init(&self.pool, provider_worker_count())
    }
    /// The fan-in runs on its own small executor so concurrent searches
    /// never serialize and provider dispatch never waits on fan-in jobs.
    fn fan_in_pool(&self) -> Arc<ProviderPool> {
        self.pool_or_init(&self.fan_in, 2)
    }
    pub fn start(&self, raw: String) -> SearchSession {
        let parsed = self.registry.parse(&raw);
        self.start_parsed(parsed)
    }
    /// Starts a search scoped to a provider without requiring a configured query prefix.
    /// Used by explicit frontend routes such as the searchable home menu.
    pub fn start_provider(&self, raw: String, provider: ProviderId) -> SearchSession {
        self.start_parsed(ParsedQuery {
            raw: raw.clone(),
            search_text: raw,
            mode: QueryMode::Provider(provider),
        })
    }
    fn start_parsed(&self, parsed: ParsedQuery) -> SearchSession {
        let raw = parsed.raw.clone();
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let cancellation = CancellationToken::default();
        if let Ok(mut active) = self.active.lock()
            && let Some(previous) = active.replace(cancellation.clone())
        {
            previous.cancel();
        }
        let (sender, receiver) = async_channel::bounded(32);
        let providers: Vec<_> = match &parsed.mode {
            QueryMode::Mixed => self
                .registry
                .providers
                .values()
                .filter(|p| {
                    p.config.enabled
                        && p.config.default_search
                        && !p.provider.requires_explicit_scope()
                })
                .cloned()
                .collect(),
            QueryMode::Provider(id) => self
                .registry
                .providers
                .get(&id.0)
                .filter(|p| p.config.enabled)
                .cloned()
                .into_iter()
                .collect(),
            QueryMode::ProviderPicker => Vec::new(),
        };
        if matches!(parsed.mode, QueryMode::ProviderPicker) {
            let items = self
                .registry
                .descriptors()
                .into_iter()
                .filter(|p| p.config.enabled && p.config.prefix.is_some())
                .map(|p| Item {
                    id: crate::core::ItemId(p.id.0.clone()),
                    provider: ProviderId("picker".into()),
                    title: p.name,
                    subtitle: p.prefix.clone(),
                    keywords: vec![],
                    icon: None,
                    score: f64::from(p.config.priority),
                    payload: serde_json::json!({"provider":p.id.0,"prefix":p.prefix}),
                })
                .collect();
            let _ = sender.try_send(SearchUpdate {
                generation,
                items,
                errors: vec![],
                complete: true,
            });
            return SearchSession {
                generation,
                receiver: UpdateReceiver {
                    receiver,
                    cancellation: cancellation.clone(),
                },
                cancellation,
            };
        }
        let registry_priorities: HashMap<String, i32> = providers
            .iter()
            .map(|p| (p.provider.id().0, p.config.priority))
            .collect();
        let pre_ranked: std::collections::HashSet<String> = providers
            .iter()
            .filter(|p| p.provider.pre_ranked())
            .map(|p| p.provider.id().0)
            .collect();
        if providers.is_empty() {
            let _ = sender.try_send(SearchUpdate {
                generation,
                items: Vec::new(),
                errors: Vec::new(),
                complete: true,
            });
            return SearchSession {
                generation,
                receiver: UpdateReceiver {
                    receiver,
                    cancellation: cancellation.clone(),
                },
                cancellation,
            };
        }
        let worker_cancel = cancellation.clone();
        let history = self.history.clone();
        let limit = self.limit;
        let query = SearchQuery {
            raw,
            text: parsed.search_text,
        };
        let pool = self.provider_pool();
        let fan_in = self.fan_in_pool();
        fan_in.dispatch(Box::new(move || {
            let (updates_tx, updates_rx) = async_channel::unbounded();
            let total = providers.len();
            for registered in providers {
                let tx = updates_tx.clone();
                let query = query.clone();
                let token = worker_cancel.clone();
                let request_generation = generation;
                pool.dispatch(Box::new(move || {
                    if token.is_cancelled() {
                        return;
                    }
                    let context = SearchContext {
                        generation: request_generation,
                        cancellation: token.clone(),
                        limit: registered.config.max_results,
                    };
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        registered.provider.search(&query, &context)
                    }))
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("provider panicked")));
                    if !token.is_cancelled() {
                        let _ = tx.send_blocking((
                            registered.provider.id(),
                            registered.config,
                            result,
                            registered.provider.status(),
                        ));
                    }
                }));
            }
            drop(updates_tx);
            let mut finished = 0;
            let mut raw_items: Vec<Item> = Vec::new();
            let mut errors = Vec::new();
            while finished < total && !worker_cancel.is_cancelled() {
                if sender.is_closed() {
                    worker_cancel.cancel();
                    break;
                }
                match updates_rx.recv_blocking() {
                    Ok((provider, config, result, status)) => {
                        finished += 1;
                        if let Some(message) = status {
                            errors.push(ProviderFailure {
                                provider: provider.clone(),
                                message,
                            });
                        }
                        match result {
                            Ok(mut found) => {
                                found.truncate(config.max_results);
                                raw_items.retain(|old| old.provider != provider);
                                raw_items.extend(found);
                            }
                            Err(error) => errors.push(ProviderFailure {
                                provider,
                                message: format!("{error:#}"),
                            }),
                        }
                        // Populate provider priorities for every result; later batches remain globally ranked.
                        let usage = history.snapshot_for(&raw_items).unwrap_or_default();
                        let mut ranked = raw_items.clone();
                        crate::core::ranking::rank(
                            &mut ranked,
                            &query.text,
                            &registry_priorities,
                            &usage,
                            &pre_ranked,
                        );
                        let mut seen = std::collections::HashSet::new();
                        ranked.retain(|item| {
                            seen.insert((item.provider.0.clone(), item.id.0.clone()))
                        });
                        ranked.truncate(limit);
                        // A failed delivery means the receiver is gone:
                        // cancel so lingering provider work stops promptly.
                        if sender
                            .send_blocking(SearchUpdate {
                                generation,
                                items: ranked,
                                errors: errors.clone(),
                                complete: finished == total,
                            })
                            .is_err()
                        {
                            worker_cancel.cancel();
                            break;
                        }
                    }
                    Err(async_channel::RecvError) => break,
                }
            }
        }));
        SearchSession {
            generation,
            receiver: UpdateReceiver {
                receiver,
                cancellation: cancellation.clone(),
            },
            cancellation,
        }
    }
}

type ProviderJob = Box<dyn FnOnce() + Send>;

struct ProviderPool {
    jobs: async_channel::Sender<ProviderJob>,
    _workers: Vec<std::thread::JoinHandle<()>>,
}

fn provider_worker_count() -> usize {
    std::thread::available_parallelism()
        .map_or(4, std::num::NonZeroUsize::get)
        .clamp(2, 8)
}

impl ProviderPool {
    fn spawn_pool(worker_count: usize) -> Self {
        let (jobs, queue) = async_channel::bounded::<ProviderJob>(64);
        let mut workers = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let queue = queue.clone();
            workers.push(
                std::thread::Builder::new()
                    .name("maccer-provider".into())
                    .spawn(move || loop {
                        match queue.recv_blocking() {
                            Ok(job) => {
                                // Provider panics are already contained inside the job;
                                // this guard only keeps the worker itself alive.
                                let _ = std::panic::catch_unwind(
                                    std::panic::AssertUnwindSafe(job),
                                );
                            }
                            Err(async_channel::RecvError) => break,
                        }
                    })
                    .expect("spawning provider worker"),
            );
        }
        Self {
            jobs,
            _workers: workers,
        }
    }

    fn dispatch(&self, job: ProviderJob) {
        if let Err(full) = self.jobs.try_send(job) {
            std::thread::spawn(move || full.into_inner());
        }
    }
}
