# Files provider: fsearch backend

## Objective
Provide fast full-path file/folder search, previews, opening, native drag-and-drop, copying files/paths and regex `ignored_dirs` without per-keystroke filesystem work. The original implementation followed Elephant `internal/providers/files` at commit `a35b3b54ae8bfddaa3bae82d1409cf2d6dfebf3b` and used `fd`; it now embeds [fsearch](https://github.com/noahdunnagan/fsearch) 0.2.2 behind the same `FileSearch` seam.

## Index ownership
There is one fsearch index, at `~/Library/Application Support/FSearch` (`default_index_dir(home)`). maccer uses fsearch's in-process `Engine` rather than the daemon socket or `fsearch stdio`:

- `Engine::start(Options { dir, home, skip })` is the crate's embedding API; no external binary or per-keystroke IPC is required.
- fsearch's `daemon.lock` chooses one owner. A second maccer/Pill frontend, `fsearch serve`, or `fsearch stdio` becomes a follower of the same saved index and FSEvents stream, and takes over if the owner exits. This is fsearch's designed multi-frontend behavior, not a maccer-specific lock.
- On `--check`, maccer does not start an Engine and does not crawl. It mmaps `index.bin` long enough to report entry/byte counts, reads `skipped`, and probes the lock to say whether another process owns it.
- On a second launch, the new process follows the existing owner; if none exists it owns the index. maccer's own frontend lock still limits the UI to one window, but the resident service, Pill and the `fsearch` CLI can share the backend.
- On a frontend restart, `index.bin` is mapped and FSEvents are replayed from the saved event id. No recrawl happens; only a missing/incompatible index triggers `full_build`.
- Because the directory is shared, a separately running fsearch daemon's skip and Full Disk Access decisions define what was crawled. maccer's `exclude_paths` still filters results, but cannot retroactively remove paths from an index another owner built. Running maccer as the owner (no `fsearch serve`) applies `exclude_paths` during the crawl.

The crate is vendored under `vendor/fsearch` at tag `v0.2.2` (commit `4bc11cef...`). One source patch removes an eager `b - a` in a debug-only overflow path; `vendor/fsearch/PATCHES.md` records it. `Cargo.lock` gains only the `fsearch` package and the launcher dependency edge; `libc`, `rayon`, `memchr`, `memmap2`, `regex`, `regex-syntax`, `serde` and `serde_json` were already locked at compatible versions.

## Shared service adapter

`service/files.rs` wraps the same `FileProvider` in `FilesServiceProvider` and registers it with the other live providers when `maccer-service` starts with `--apps`. The service now owns the fsearch engine when it is the index owner; an embedded frontend started alongside it follows the shared index as usual. File rows, `file:{path}` identities, the fsearch score, launcher history, actions and `ignore_previews` all pass through unchanged. Text previews become `ContentBlock::Text`; image previews become opaque lazy preview assets; Quick Look-generated PDF thumbnails become generated BGRA assets through `AssetStore::store_preview_pixels`. Native file dragging remains embedded-GPUI-only because the service protocol has no drag capability. The service's normal 2 s search deadline applies; after the first fsearch crawl, file search is in-memory.

## Ranking
`FsearchIndex` is `pre_ranked`: the provider takes `Found.score` into `Item.score` and the coordinator adds only the provider priority. It does not re-score files with nucleo or add coordinator usage/recency, which would discard fsearch's typo budget, word-boundary/exactness bonuses and location priors. The file provider still adds `HistoryStore` activations exactly once, so opening a file raises it on the next search. fsearch's daemon-only `Frecency`/`git.rs` reranker is not exposed by the in-process `Engine`; maccer's own history is the frecency signal here. Using the daemon socket would add fsearch's frecency but replace in-process search with IPC and an external process dependency.

For identical paths, `Found.score` is the score; malformed or absent cache entries fall back to zero/low priority rather than a second matcher. The exact-query title tie-break in `core/ranking.rs` remains.

## Configuration mapping
- `search_dirs` / `roots`: per-query `in:` scopes. The crawl is whole-disk, so a narrow root saves result work but not index space. A user-typed `in:` is overwritten by the configured root; file search cannot escape `[files]`.
- `exclude_paths`: passed to `Options.skip` and applied as a result filter. These are literal path prefixes, matching fsearch's skip rule.
- `ignored_dirs`: compiled as a `RegexSet` and applied to result paths. It does not become a crawl skip: fsearch skips path prefixes, and a regex like `/Library/(Caches|Logs)/` cannot be safely widened to `/Library`.
- `watch`: accepted for old configs, but ignored; fsearch always follows FSEvents and compacts its overlay.
- `ignore_previews`: unchanged in `providers/files.rs`; previews, drag, copy and `file:{path}` identity are untouched.
- `fsearch`'s `content-skip.txt` applies to its content index only. The launcher performs name search, so it is not used.

## Index size, browse and limits
The 64 MiB stdout cap and ~470k-path ceiling belonged to `FdIndex`'s `fd --print0` subprocess. fsearch stores a whole-disk name index instead (2.87M entries, 113 MiB here; fsearch's content index adds 39 MiB). Its entry indices are `u32`, so the practical ceiling is memory/disk and roughly 4.29B entries, not a fixed output size. On a first run without a saved index the crawl is a long background job (32.9 s release on this machine; 668 MiB peak RSS) and `status()` reports `indexing: N entries so far` rather than pretending to be scanning a 200 ms directory.

Empty-query browsing keeps 100 files. It asks fsearch for `kind:file` in widening mtime windows (1 h, 1 day, 7 days, 30 days, all), takes the top 1,000 by fsearch score, sorts them by mtime and presents the newest 100. Non-empty searches keep the 1,000-candidate budget per root, but candidates are fsearch's ranked results rather than fd's first scan rows. `tests/large_candidate_history.rs` still exercises a 20,000-item history lookup independently of this budget.

## Full Disk Access
`fsearch::has_full_disk_access()` is checked at startup. Without it, `Options.skip` includes the consent-gated folders (`Desktop`, `Documents`, `Downloads`, Library containers, Photos/Music/TV, `/Volumes`) so fsearch does not block on privacy prompts or silently open them. fsearch records skipped/denied folders in `~/Library/Application Support/FSearch/skipped`; the provider excludes configured paths from that count and reports, for example, `Full Disk Access is off (53 folders skipped) ...` in `status()`. `--check` prints the same warning and the skipped count. Granting access requires an app restart (fsearch rescans previously skipped folders on the next owner save).

## Tests and verification
Unit coverage in `macos::fsearch_index` covers scope normalization (including `/`), config validation, preview stamp changes, skipped-path accounting, hidden-path filtering, and the Full Disk Access message. Provider coverage checks that pre-ranked scores survive without nucleo rematching and that `open` uses the same canonical path reported in `row.payload["path"]`. `service::files` covers the service projection: text previews, lazy image assets, generated BGRA assets and file/directory presentation. `search_smoke` gained `--backend fd|fsearch`, `--runs`, `--quality`, `--index`, candidate top paths and p50/p95 output; the measured comparison and parity commands are in [application-search.md](application-search.md#file-search-backend-fsearch).

```sh
cargo fmt --all -- --check
cargo test -p launcher -- --test-threads=1
cargo clippy -p launcher --all-targets --no-deps -- -D warnings
target/debug/maccer --check
```

The old rebuildable SQLite cache (`~/Library/Caches/maccer/files.sqlite3`) is deleted after the fsearch index reports ready. It is not kept as a fallback: the provider no longer constructs `FdIndex`, and retaining a dead 72 MB cache would not make a failed fsearch startup searchable.
