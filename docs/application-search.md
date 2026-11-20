# Application search performance

## Cause and fix

Application metadata is discovered at startup and refreshed after debounced filesystem changes. The first icon implementation called `NSWorkspace::iconForFile`, exported TIFF, and decoded/downscaled/encoded PNG for each result **inside `ApplicationProvider::search`**. Search held the icon-cache mutex during native work and returned the application batch only after all icons were ready. Broad queries requested up to 50 sequential icon conversions. Cancellation could not interrupt a native call already in progress.

Search now uses prebuilt item templates, UTF-32 fuzzy-match strings, and normalized exact titles. It performs no native icon calls or filesystem access, ranks references to those records, and clones only the retained results. Name, path, bundle-id and executable matching, exact-name priority and deterministic tie-breaking are preserved.

The live application catalog uses bounded directory discovery and immutable snapshot refresh. Finder-localized names keep their raw bundle names as search aliases, and configured app roots take precedence over default roots. Catalog refresh builds new searchable records on the watcher thread and publishes an immutable snapshot; unchanged catalogs do not increment the revision. The UI's existing revision poll refreshes current results after catalog changes. Static providers remain available when `[apps].watch = false`.

Results carry `IconDescriptor::ApplicationBundle(PathBuf)`. The UI now fills at most four background icon-load slots. Each bundle has at most one active load, even across query changes. The uniform list reports its actual viewport after mouse or keyboard scrolling; those rows take priority over offscreen warming. Completion selects new work from current results instead of retaining an old query's queue. Hidden, action and output screens stop new loads. Existing loads may finish and populate the process-lifetime cache.

The native worker obtains an NSWorkspace icon and a retained CGImage snapshot under a short AppKit lock, because NSImage backing representations may be shared and thread-unsafe. CoreGraphics then draws outside that lock into a 64x64 BGRA buffer. The worker converts premultiplied alpha to straight alpha and creates an `Arc<gpui::RenderImage>`. This bypasses TIFF export, ImageIO resize/PNG encoding, PNG hashing and GPUI PNG decoding. Rows only look up cached render-ready images; missing images use placeholders. Each pixel buffer is 16 KiB. The legacy PNG API remains available for compatibility and comparison, but application rows no longer use it.

## Catalog discovery and refresh

Standard roots include CoreServices/Applications and Finder. Discovery scans root entries, one subfolder level and immediate companions under `Contents/Applications`, not arbitrary internal helpers. Earlier roots win duplicate bundle IDs. Finder-localized names retain differing raw bundle names as searchable aliases. No upstream GPL implementation was copied.

Existing roots are watched recursively; missing roots use a nonrecursive watch on the nearest existing ancestor. A bounded event channel coalesces changes after 500 ms of quiet, capped at two seconds per burst. Failed watches retry on a timer. Refresh publishes an immutable index snapshot only when metadata changes; searches never scan the filesystem or decode icons. Initial discovery failure stops startup, while background failure retains the last-good snapshot. A 30,000-entry budget rejects exhaustion rather than publishing partial results. Shutdown stops and joins the worker.

Activation checks the current item identity and path, rejecting removed, moved or replaced entries from stale results. The UI polls provider revisions, so visible refresh includes notification latency, debounce, scanning and the UI poll.

```toml
[apps]
paths = ["/opt/apps", "~/Applications/Setapp"]
watch = true
```

Up to 64 extra roots precede built-in roots. Paths must be absolute or begin with `~/`, without parent traversal or control characters. `watch = false` uses a single startup scan. Configuration changes require a restart. Regression coverage includes discovery bounds, aliases, precedence, add/remove/rename, unchanged revisions, stale activation, failed-watch recovery and worker shutdown.

## Measurements

Measured on this macOS development machine with **101 installed applications**, debug builds, a fresh provider for each query, a 50-result limit, and no GUI window. Before and after use the same example and machine; results are not universal latency guarantees.

| Query | Results | Cold search before | Cold search after | Warm search after, p95 |
| --- | ---: | ---: | ---: | ---: |
| `safari` | 5 | 1,350.43 ms | 0.57 ms | 0.25 ms |
| `a` | 50 | 30,232.96 ms | 0.66 ms | 0.37 ms |

Before: warm p95 was 0.71 ms (`safari`) and 1.26 ms (`a`). After: startup discovery was 115–201 ms and index construction 0.69 ms; neither runs on each query. Coordinator delivery of complete application results, including worker startup and ranking/history, was 2.92 ms p95 (`safari`) and 2.90 ms p95 (`a`), over 20 runs per query.

Reproduce with:

```sh
cargo run -p launcher --example app_search_bench -- safari
cargo run -p launcher --example app_search_bench -- a
# Use --release for production-build measurements; numbers above are debug.
```

The example times discovery, index construction, first search, 100 warm searches, and 20 coordinator searches. It does not time UI input-to-paint, mixed-provider completion, icon throughput, or rapid-typing behavior. Provider tests assert that even a real Finder bundle returns a lazy descriptor rather than PNG bytes. UI tests cover the four-load limit, per-bundle single-flight, selection from current results and actual scrolled viewport, hidden-window behavior, and native background loading/caching. Timing assertions are intentionally not embedded in unit tests because native hosts and CI load vary.

## Direct-pixel icon measurements

The next optimization addressed icons appearing after the result text. Measurements used the same first six discovered applications, debug builds and a fresh process per invocation. Native framework initialization and OS cache state vary between runs.

| Pipeline | First six-icon batch | Repeated native batch, p50 |
| --- | ---: | ---: |
| Old serial TIFF/PNG path | 1,337 ms initially; 4,112 ms on a later run | 560–643 ms |
| Direct pixels, four worker slots | 231 ms on the final synchronized-snapshot implementation | 3.43 ms |

These are native preparation timings, not input-to-paint or GPU-upload latency. The old measurement includes encoded-image hashing but excludes GPUI's subsequent PNG decode. The pixel measurement excludes RenderImage buffer wrapping. UI tests separately confirm that cached application icons are render-ready 64x64 buffers. No comparison benchmark against Vicinae was run.

```sh
cargo run -p launcher --example app_icon_bench -- --png
cargo run -p launcher --example app_icon_bench -- --pixels --parallel
```

Verification passed 89 native library tests, 43 UI tests and 12 application-provider tests, along with affected-target clippy and formatting checks. The asymmetric real-CGImage fixture checks row orientation, color channels, alpha and transparent pixels; a preliminary row-flip assumption failed that test and was removed. Native tests exercise four concurrent calls, while UI tests verify that query changes cannot exceed four slots and that wheel/keyboard scrolling changes viewport priority.

The rebuilt native launcher was restarted successfully. Its first four icon preparation events completed in 29–34 ms each, followed by 3–8 ms preparation events, with `encoded_decode_required=false`. Its 480x348 window was present. Window capture was unavailable, so this task does not claim a screenshot or measured paint latency.

AppKit API/threading references: [NSWorkspace icon lookup](https://developer.apple.com/documentation/appkit/nsworkspace/icon(forfile:)), [NSImage CGImage snapshot](https://developer.apple.com/documentation/appkit/nsimage/cgimage(forproposedrect:context:hints:)), and [Apple's thread-safety summary](https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/Multithreading/ThreadSafetySummary/ThreadSafetySummary.html). The code serializes AppKit snapshot calls and parallelizes work on retained immutable CoreGraphics images. Persistent disk caching and GPU-atlas eviction policy are unchanged.

## Upstream implementations examined

Sources were inspected at pinned commits; neither upstream launcher was benchmarked here.

### Vicinae

Commit `b66cc7241a33bf1b1181cbac6de4f9e00042d9cb`:

- [mac-app-database.mm](https://github.com/vicinaehq/vicinae/blob/b66cc7241a33bf1b1181cbac6de4f9e00042d9cb/src/server/src/services/app-service/macos/mac-app-database.mm): scans bundle metadata to build the application database.
- [root-item-manager.cpp](https://github.com/vicinaehq/vicinae/blob/b66cc7241a33bf1b1181cbac6de4f9e00042d9cb/src/server/src/services/root-item-manager/root-item-manager.cpp): `updateIndex` prebuilds searchable records; `search` fuzzy-matches in memory using a thread-local matcher and sorts scores. This is not filesystem discovery per keystroke.
- [mac-app.mm](https://github.com/vicinaehq/vicinae/blob/b66cc7241a33bf1b1181cbac6de4f9e00042d9cb/src/server/src/services/app-service/macos/mac-app.mm): `iconUrl` returns a bundle-path image identifier, not decoded icon bytes.
- [image-stream.cpp](https://github.com/vicinaehq/vicinae/blob/b66cc7241a33bf1b1181cbac6de4f9e00042d9cb/src/server/src/ui/image/image-stream.cpp): checks image caches and dispatches `MacBundle` icon rendering to a decoding pool, separate from matching.
- [mac-file-icon-loader.mm](https://github.com/vicinaehq/vicinae/blob/b66cc7241a33bf1b1181cbac6de4f9e00042d9cb/src/server/src/ui/image/mac-file-icon-loader.mm): resolves NSWorkspace icons in the image-rendering worker.

maccer adopts the separation between matching and icons, not Vicinae's matcher, complete cache hierarchy, or rendering implementation.

### Sol

Commit `5a3034b511ba83c3225f662496f78fe5e3b8f661` in [ospfranco/sol](https://github.com/ospfranco/sol/tree/5a3034b511ba83c3225f662496f78fe5e3b8f661): `ApplicationSearcher.getAllApplications` enumerates native application metadata, the JSI bridge returns name/localized name/URL/running state without icon bytes, and `src/stores/ui.store.tsx` builds and searches a MiniSearch index. Filesystem events trigger application re-indexing rather than rediscovery on every query.

The common principle is to keep the keystroke path in memory and defer expensive presentation assets. Switching fuzzy-match libraries would not have fixed maccer's measured icon bottleneck.

## File search backend (fsearch)

The files provider now implements the `FileSearch` seam with an in-process `fsearch::Engine` (`crates/launcher/src/macos/fsearch_index.rs`) instead of `fd` plus SQLite. `Spotlight`, `FdIndex` and `FsearchIndex` remain available behind the trait; `providers/files.rs` still owns previews, `ignore_previews`, drag/copy, the `file:{path}` identity and the `/` prefix. The same provider is registered in the shared service through `service/files.rs`, so the service home menu now has a Files entry and projects rows, actions and bounded previews through the protocol; only native dragging remains embedded-only.

### Ownership and ranking decisions

- **Owner:** in-process `Engine`, sharing fsearch's default data directory with its daemon and CLI. The first process with `daemon.lock` owns the index; maccer, Pill, a second frontend, `fsearch serve` and `fsearch stdio` can all follow the same index and take over if the owner exits. We did not choose the socket or `stdio` frontend because they require an external fsearch process and put IPC on the keystroke path; the in-process crate is fsearch's embedding API and still interoperates with the daemon.
- **`--check`:** reads `index.bin` (entry/byte counts), `skipped`, and the lock state. It does not start an Engine or crawl. A second launch follows the owner; the next frontend restart mmaps the saved index and replays FSEvents since its saved id, with no recrawl.
- **Ranking:** `FsearchIndex` is `pre_ranked`. `Found.score` is placed in `Item.score`, the provider adds maccer history once, and `core::ranking::rank` adds only the provider priority. It deliberately skips nucleo re-scoring over `title + keywords` and the coordinator's own usage/recency, which would discard fsearch's typo budget, word-boundary/exactness bonuses and location priors. fsearch's daemon-only `Frecency`/`git.rs` reranker is not exposed by `Engine`, so launcher history is the in-process frecency signal.

### Configuration

`search_dirs`/`roots` are per-query `in:` scopes and cannot be escaped by a typed `in:`. Literal `exclude_paths` become crawl skips and result filters. Regex `ignored_dirs` remain result filters because fsearch's skip rule is a path prefix. `watch` is accepted but fsearch is always live. `content-skip.txt` only affects fsearch's content index, which the launcher does not use. If an `fsearch serve` daemon owns the shared index, its skip/FDA rules define what was crawled; maccer still filters configured exclusions from results.

### Measurements

Release build, same machine, one process per backend/query, one warmup query then **21 timed runs per query**, 50-result limit, root `/Users/srirajkavin`. `fd` rebuilds its full index in each process; `fsearch` loads the persistent index and replays events. Times in ms.

| Query | Results | fd cold index | fd p50 | fd p95 | fsearch cold load | fsearch p50 | fsearch p95 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `report` | 50 | 6,360 | 40.85 | 41.10 | 113 | 2.81 | 3.12 |
| `screenshot` | 50 | 10,970 | 46.42 | 47.64 | 2,170 | 0.31 | 0.36 |
| `main` | 50 | 10,934 | 39.80 | 41.50 | 490 | 4.40 | 4.70 |
| `pdf` | 50 | 6,440 | 37.24 | 37.52 | 493 | 7.90 | 9.76 |
| `a` | 50 | 11,995 | 1.85 | 2.00 | 490 | 2.12 | 2.17 |
| empty (`/` browse) | 50 | 10,760 | 0.154 | 0.184 | 502 | 1.54 | 1.60 |

The fsearch cold-load times are index map + FSEvents replay for an existing index (0.1–2.2 s here). A first run with no index is a different job: 32.9 s wall and 668 MiB peak RSS on this machine, producing a 114.7 MiB name index for 2.9M entries. The empty-query path returns the newest 100 files from fsearch's top 1,000 in widening mtime windows; fd answers an empty query from the recent files already in its snapshot, hence its faster sub-millisecond browse. fsearch's advantage is on ordinary name queries and typo tolerance; the 1,000-candidate budget per root is unchanged, but candidates are ranked instead of scan-ordered.

Reproduce:

```sh
cargo build --release -p launcher --example search_smoke
for q in report screenshot main pdf a ""; do
  ./target/release/examples/search_smoke --backend fd --runs 21 "$q" /Users/srirajkavin
  ./target/release/examples/search_smoke --backend fsearch --runs 21 "$q" /Users/srirajkavin
done
# first run, saved index absent:
rm -rf /tmp/maccer-fsearch-fresh
./target/release/examples/search_smoke --backend fsearch --index /tmp/maccer-fsearch-fresh --runs 1 report /Users/srirajkavin
```

### Right-file-first quality

`vendor/fsearch/examples/quality.py` generated 1,939 queries over the 326 tracked files in this repository; `search_smoke --quality` ran both backends with the same 50-result limit. Release build, top-1/top-5/MRR:

| Query kind | n | fd top-1 | fd top-5 | fd MRR | fsearch top-1 | fsearch top-5 | fsearch MRR |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| all | 1,939 | 73.7% | 80.2% | 0.767 | **89.9%** | **97.4%** | **0.932** |
| exact | 120 | 97.5% | 100% | 0.988 | **100%** | 100% | **1.000** |
| one typo, last letter | 120 | 27.5% | 30.8% | 0.291 | **76.7%** | **90.8%** | **0.833** |
| two typos | 83 | 15.7% | 18.1% | 0.169 | **92.8%** | **95.2%** | **0.938** |
| typo in the folder | 77 | 42.9% | 44.2% | 0.435 | **92.2%** | **100%** | **0.961** |

```sh
python3 vendor/fsearch/examples/quality.py gen /Users/srirajkavin/Documents/maccer 120 /tmp/maccer-queries.json
./target/release/examples/search_smoke --backend fd --quality /tmp/maccer-queries.json /Users/srirajkavin/Documents/maccer
./target/release/examples/search_smoke --backend fsearch --quality /tmp/maccer-queries.json /Users/srirajkavin/Documents/maccer
```

The quality corpus is repo-scoped, where fd's 416-entry index is tiny (quality-query p50 0.12 ms vs fsearch 1.76 ms). The home-root table above is the latency comparison that matters for the launcher's default scope.

### Additional proof

- **Index ceiling:** `./target/release/examples/search_smoke --backend fd --runs 1 report /` exits with `fd index exceeds 64 MiB; narrow files.search_dirs or use fd ignore rules`. The fsearch backend answers the same `/` query in 2.76 ms p50 (50 results). The name index is 113 MiB for 2,871,838 entries; there is no stdout cap or ~470k-path limit. The practical ceiling is disk/memory and fsearch's `u32` entry indices.
- **Disk and legacy cache:** before deletion, `du -sh ~/Library/Caches/maccer/files.sqlite3` was 72M and `select count(*) from files` returned 191,597 (152,423 files + 39,174 dirs, average path 141.7 bytes). The fsearch directory is 152M (`index.bin` 113M, `content/` 39M) with 2,871,838 entries. The SQLite cache is removed after the fsearch index reports ready; it is not kept as a fallback, because `FileProvider` no longer constructs `FdIndex`.
- **Parity:** in-process `Engine` and the daemon's `fsearch stdio` returned the same 10/10 top paths for `report in:/Users/srirajkavin`:

```sh
./target/release/examples/search_smoke --backend fsearch --runs 1 report /Users/srirajkavin | grep candidate_top
printf '{"q":"report in:/Users/srirajkavin","limit":10}\n' | fsearch stdio
```

- **Full Disk Access:** `fsearch::has_full_disk_access()` is true on this machine and `search_smoke` prints `full_disk_access=true`; `maccer --check` reports no skipped-folder warning. A scoped search in the protected Safari folder returns `~/Library/Safari/History.db` and its companions, so the index really contains the consent-gated data. Without access, `Options.skip` includes fsearch's gated folders, the provider reports `Full Disk Access is off (N folders skipped) ...`, and `--check` prints the same warning. The skipped count excludes configured `exclude_paths`.
- **Open identity:** `open_uses_the_canonical_path_the_row_reported` searches a real canonical temp path, reads the path from `row.payload["path"]`, and asserts that activating `open` sends that exact path to the platform. Previews, drag and copy continue to use the same `file:{path}` identity.
- **Tests:** all `macos::fsearch_index`, `providers::files`, pre-ranked-ranking, search-input and `--test large_candidate_history` (20,000 items) tests pass. `cargo fmt --all -- --check`, `cargo clippy -p launcher --all-targets --no-deps -- -D warnings`, and `target/debug/maccer --check` are clean. The full suite still shows pre-existing FSEvents/GPUI timing failures (the old fd watcher, the application watcher, and two service-theme palette tests); the same tests fail or flake on the unchanged `HEAD` after `git stash -u`, and are unrelated to file search.
