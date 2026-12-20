# maccer

A keyboard-first macOS launcher with an independent background service and removable GPUI or Pill/QML frontends. Both embedded GPUI and shared-service mode supply applications, calculations (math, unit conversions and currency conversion), web search, text and image clipboard history, files, themes (including installing and removing packs from a GitHub repository) and a wallpaper picker. Embedded GPUI additionally supports explicitly selected shell commands.

## Run embedded GPUI

This mode requires no `[service.frontend]` selection. For a backend-owned shortcut and Pill or GPUI frontend, follow the [shared-service guide](docs/shared-service.md).

Requires macOS, Rust 1.85 or newer (edition 2024) and a working Apple SDK. The files provider embeds the vendored `fsearch` crate, so it needs no `fd` or separate daemon; set `[providers.files].enabled = false` to disable it. GPUI is pinned to 0.2.2 with runtime shader compilation enabled, so full Xcode is not required merely to compile on machines with Command Line Tools. First build can take a few minutes.

```sh
cargo run -p launcher
```

The launcher starts hidden and stays resident. Press **Option-Space** to toggle it. Use arrows (or Ctrl-N/Ctrl-P) to move, Return to use the default action, Cmd-Return or Cmd-K for the action menu, Tab for the secondary action, Cmd-P or `;` for the provider picker, and Escape to go back, clear the query, or hide the window. Prefixes are configurable; defaults are `/apps`, `/` for files, `=`, `?`, `:` for clipboard history, and `>` for shell commands. Calculations and conversions answer without a prefix; the others stay scoped. If Karabiner remaps your left Option key, use right Option-Space.

The **maccer** menu bar item has **Open Launcher**, **Launch at Login**, and **Quit** actions, even while the launcher is hidden. Open Launcher always shows the window; Option-Space still toggles it. **Cmd-Q** also quits while the launcher is focused.

### Install as a resident app

Launch at Login requires macOS 13 or newer and a signed app bundle. Build one with:

```sh
./scripts/bundle-macos.sh
mkdir -p ~/Applications
cp -R target/release/maccer.app ~/Applications/
open ~/Applications/maccer.app
```

Quit any terminal-launched copy first. Enable **Launch at Login** from the installed app's menu. It is off by default; macOS saves the registration through `SMAppService.mainAppService`, not the TOML config. A checkmark means enabled, a dash means awaiting approval in **System Settings > General > Login Items**. Click either to disable. The app offers to open System Settings when approval is needed. The menu refreshes from macOS each time it opens, so changes in System Settings are reflected.

Terminal builds have the same Open Launcher and Quit actions, but Launch at Login is disabled. The script uses ad-hoc signing for local builds; set `MACCER_SIGNING_IDENTITY` to a signing identity for distribution. Signing/notarization for distribution and the actual login-time launch remain manual verification steps. macOS registration errors appear in an alert rather than setting a false local preference. Keep the app at its installed location; disable Launch at Login before replacing it, then re-enable it afterward.

For a faster development bundle, use `./scripts/bundle-macos.sh debug`, which creates `target/debug/maccer.app`.

### Development flags

```sh
# Open the launcher immediately instead of starting hidden.
cargo run -p launcher -- --show

# Validate configuration and scan application bundles without opening a
# window or registering a hotkey.
cargo run -p launcher -- --check
cargo run -p launcher -- --config ./config/config.example.toml --check
```

`--config PATH` selects a TOML file other than the default.

## Shared service

The backend owns providers, capture, theme state and the global shortcut. Only the selected service-mode native frontend can start; a shared lifetime lock prevents duplicate GPUI/Pill processes. Closing a frontend leaves the backend running. Headless clients remain independent.

See the [setup and operations guide](docs/shared-service.md) for building both frontends, selecting Pill or GPUI, starting the backend, clipboard privacy, one-step theme Apply, verification and known limits. The [architecture contract](docs/provider-service-spec.md) describes IPC, snapshots, action authorization and lifecycle. The protocol is experimental; shell, direct Paste and independent installation have not migrated. Files now run in both embedded and shared-service mode.

## Configuration

Configuration is read from `~/.config/maccer/config.toml`. Start from [`config/config.example.toml`](config/config.example.toml). Partial files inherit defaults, so a file with only `[launcher]` keeps the default providers. Provider tables merge field by field: `[providers.calculator] priority = 123` keeps the calculator prefix, `default_search`, and result limit. Web search engines default to Google and DuckDuckGo; define `[[web.engines]]` tables to replace that list, and set `[web].default_engine` to one of the configured ids. A web result opens in a native panel inside the launcher; `[web].inline_preview = false` hands it to the default browser instead, `prewarm` starts WebKit while a web result is selected, and `idle_release_seconds` releases a hidden page. See [web preview cost](docs/web-preview-performance.md).

Usage history is stored at `~/Library/Application Support/maccer/history.sqlite3`. maccer records an activation only after the action succeeds; each record includes the query text, the provider and item identifiers, the action, and a timestamp. Ranking uses per-item activation counts plus a bounded recency bonus. The database never leaves the machine; delete the file to clear history. Set `RUST_LOG=debug` for diagnostics. Startup failures display a native alert with the error chain and exit nonzero after dismissal. Hotkey conflicts display an alert but leave the app running, so Open Launcher and Quit remain available in the menu bar. Change `[launcher].hotkey` and restart to restore the shortcut. `--check` remains terminal-only and never opens an alert.

### Rex agents

The optional Rex extension lists AI coding agents running in Rex terminal panes.
Enable it with `[extensions.rex] enabled = true`. The extension shells out to the
Rex CLI (never through a shell), verifies PATH candidates so Homebrew's unrelated
`rex` task runner is not picked, and falls back to `Rex.app`'s bundled helper. Set
`extensions.rex.cli` to an explicit executable path to skip discovery.

By default agent rows appear in the root search: with no query, working/running
rows and finished self-modify runs are at the top; with a query, matching rows
follow apps, settings, commands and files (`[search].agents_last = false` moves
them ahead). Set `[extensions.rex] in_root = false` to replace the root rows with
a `rex:agents` command that opens a searchable panel. `Ctrl-A` toggles hiding
agents in the root search and the choice persists. Rows show the terminal title,
harness, shortened folder (`[search].agent_folder`) and status colors from
`[appearance]`; terminals that only report a known foreground program are shown
as `running`. Pi session titles and Claude transcript fallbacks are handled by
the same pure parser tests as the CLI contract.

Return on an agent opens a message prompt over the live terminal output. With
text typed, Return sends it with `rex send` followed by Enter after 80 ms; with
no text, Return brings Rex forward on the pane (`Cmd-Return` also shows in Rex,
`Cmd-W` closes the pane, and `[keybinds]` can change these keys). `Esc` returns to
the root search or `rex:agents` panel. Terminal output is read through Rex's
`format`/`blob_read` pager every second and rendered with `[extensions.rex]
colors` (`vt` parsing keeps SGR colors/styles and maps the xterm palette).

Self-modify helpers start an agent with `rex new self-modify --cwd … --json -- …`
(allowing Rex to autostart a missing server), track the pending row until Rex
reports the pane, watch only those panes every 3 s, persist run state under
`~/Library/Application Support/maccer/self-modify-runs.json`, and notify when a
run finishes. `[extensions.raymarch]` controls the command, model, effort,
permission mode, directory, context, mute and notification settings. The shared
service exposes the same rows and Show/Close actions, plus `rexAgent` domain
data and bounded terminal details so the GPUI frontend still opens the live
message prompt and preview.

### Taildrop extension

The optional Taildrop extension sends files and clipboard text to online Tailscale devices and manages incoming Taildrop files. Enable it with `[extensions.taildrop] enabled = true`. An empty `extensions.taildrop.socket` uses `/var/run/tailscaled.socket`; `receive_dir` defaults to `~/Downloads`; `refresh` is clamped to at least 0.5 s. By default (`in_root = true`) matching devices and incoming files appear in the root search; set `[extensions.taildrop] in_root = false` to replace them with a `taildrop:files` command that opens the searchable panel. Override the optional command glyph with `[commands.symbols] "taildrop:files" = "arrow.up.arrow.down"`.

Device rows offer **Send Clipboard Text** and **Send File…**. Clipboard sends upload in memory as `clipboard-<timestamp>.txt`; the shared service's action dialog collects a path for **Send File…** and reports transfer size and rate when done. Incoming file rows offer **Save to Downloads** (atomic temporary file, non-clobbering destination) and **Delete from Inbox**, which asks for explicit confirmation first. The extension never records query or activation history in SQLite (`records_usage = false`).

Targets and the inbox are cached from Tailscale's local API; sending uses the target's PeerAPI TCP endpoint directly with a zero-copy `sendfile` body on macOS (and a fallback to the local API `file-put` endpoint), so no `tailscale` CLI subprocess is spawned. The shared service, embedded GPUI provider and C ABI agent all register the same provider when enabled. See [Taildrop extension design, transport and measurements](docs/taildrop.md); run the live comparison with `cargo run -p launcher --example taildrop_bench -- --peer <name>` and the loopback ceiling test with `cargo test -p launcher --test taildrop_performance -- --nocapture`.

### Application search and icons

Application metadata and fuzzy-match strings are indexed once at startup. Each query matches in memory and clones only the ranked results; it does no filesystem access or native icon extraction.

Results carry `IconDescriptor::ApplicationBundle` paths. The GUI displays placeholders immediately, then resolves Finder icons through four bounded background workers with visible-row priority and per-bundle single-flight. Render-ready straight-alpha BGRA icons are at most 64x64. Embedded GPUI caches them for its process lifetime; the service and adapters use bounded caches. Icon loading never delays search completion.

See [application-search measurements and upstream comparisons](docs/application-search.md). To measure discovery, cold/warm matching, and coordinator result delivery without opening a window:

```sh
cargo run -p launcher --example app_search_bench -- safari
cargo run -p launcher --example app_search_bench -- a
```

### File search

The files provider is backed by [fsearch](https://github.com/noahdunnagan/fsearch) 0.2.2, vendored under `vendor/fsearch` with one debug-overflow fix recorded in `vendor/fsearch/PATCHES.md`. The same provider runs in the embedded app and the shared service; in service mode the backend owns the in-process fsearch `Engine` and projects file rows, actions and bounded previews through the protocol. It keeps a persistent whole-disk name index, so no `fd` subprocess, 64 MiB output cap or per-refresh recrawl is involved. It searches full paths with typo tolerance, so project/directory names work as well as filenames. File results appear only in the `/` scope; ordinary mixed searches and the empty embedded view do not include them, even if an older configuration enables `default_search` for files. The shared-service home view lists a Files row. Type `/` alone to browse recent files. `/ ~/Documents rpt pdf` narrows a query to an existing indexed directory; fsearch filters such as `ext:pdf`, `type:image`, `size:>5mb` and `mtime:<7d` also work. Configured roots default to your home directory.

The index lives at `~/Library/Application Support/FSearch` and is shared with the `fsearch` daemon and CLI. fsearch's file lock chooses one owner; other processes (a second maccer/Pill frontend, the daemon, or `fsearch stdio`) follow the saved index, receive live FSEvents updates and take over if the owner exits. A maccer process that starts while `fsearch serve` is already running follows it instead of crawling. `--check` reads the index header and lock state without starting a crawl. A restart mmaps `index.bin` and replays only the events since the saved id; only a missing/foreign index triggers the first whole-disk crawl. The first crawl is a long background job (about 33 s on this machine, not a 200 ms scan); searches that name a scope use fsearch's early per-folder index meanwhile. `status()` shows `indexing: N entries so far` until the whole index lands.

`[files].search_dirs` (`roots` is still an alias) become per-query scopes and never widen the crawl; a typed `in:` cannot escape them. Literal `exclude_paths` become fsearch crawl skips and result filters. Regex `ignored_dirs` remain result filters: fsearch's skip rule is a path prefix, so maccer does not guess a broader prefix from a regex. `watch` is accepted but ignored because fsearch always follows FSEvents; `use_zoxide`/`use_fzf` are accepted and ignored. `content-skip.txt` only affects fsearch's grep index, which the launcher does not use. When a separately running fsearch daemon owns the shared index, its skip and Full Disk Access rules decide what was crawled; maccer's configured exclusions still hide results.

fsearch's ranked score is carried into `Item.score` and the coordinator does not re-score file items with nucleo. That preserves typo tolerance, word-boundary and location priors instead of replacing them with a different matcher over `filename + path`. maccer's own activation history is still added once by the file provider; the in-process `Engine` does not expose the daemon-only frecency/git reranker, so launcher history remains the frecency signal here. Empty-query browsing returns up to 100 recent files by searching `kind:file` in widening mtime windows (1 h, 1 day, 7 days, 30 days, all) and sorting fsearch's top 1,000 by modification time. Non-empty searches keep a 1,000-candidate budget per root, but those are fsearch's top-ranked candidates rather than fd's scan order.

The index covers the whole disk (about 2.9 million entries and 113 MiB here, plus fsearch's 39 MiB content index) and needs the usual fsearch memory budget: the first release crawl peaked at about 668 MiB. There is no 64 MiB stdout cap or ~470k-path ceiling; fd's equivalent whole-disk request fails with `fd index exceeds 64 MiB`. The old rebuildable `~/Library/Caches/maccer/files.sqlite3` is deleted after the fsearch index reports ready; it is not kept as a fallback because the file provider no longer constructs `FdIndex`. Missing Full Disk Access is surfaced in `--check` and in the provider status instead of silently returning fewer rows; maccer skips the consent-gated folders rather than prompting.

Live updates are inherent to fsearch: renames, creates, deletes and edits arrive through FSEvents and the open result list refreshes on the provider revision. The Refresh File Index action asks fsearch to compact and save its overlay; it does not trigger a full recrawl. Previews, `ignore_previews`, native file/path copying, and `file:{path}` identity are unchanged; native drag remains an embedded-GPUI path, while service rows expose the same Open/Reveal/Quick Look/Copy actions and text/image previews through the backend. See [files backend design and mapping](docs/elephant-files.md) and [file-search measurements](docs/application-search.md#file-search-backend-fsearch).

Selected files show inline UTF-8 text, image or first-page PDF previews. Cmd-Shift-P toggles the preview panel. Text is limited to 64 KiB. Images up to 64 MiB and 100 megapixels use in-process ImageIO on background workers, producing thumbnails up to 800 pixels per side; PDFs use Quick Look thumbnails. The UI reuses a 16-entry/32 MiB decoded-image cache synchronously, invalidated by the file index's change stamps. Native images avoid the PNG encode/decode round trip; PDFs retain a separate 16-entry/16 MiB PNG thumbnail cache. Cold loads start without a debounce, and the loading label appears only after 150 ms. See [image preview measurements and Vicinae comparison](docs/image-preview-performance.md). No preview contents are cached on disk. Binary/unsupported files show a message and retain the Quick Look action. Configure `ignore_previews` with absolute or `~/` directory paths to prevent content previews in sensitive folders. Previews run off the UI thread and cancel on selection/query changes.

Open files/folders with Return or a double click. The action menu includes Open Containing Folder, Reveal in Finder, Quick Look, Copy Path, Copy File and Refresh File Index. Copy File writes a native file URL that Finder and other apps can paste. In embedded GPUI, dragging a result row into another program starts a native copy-only file drag; the shared-service protocol exposes the same file actions but no native drag. LocalSend is not included.

The GPUI popup uses the Raymarch-style shell: an opaque black field, warm cream Menlo text, raw native app icons, green SF Symbol command icons, dense one-line rows with a shared right meta column, outlined keycaps and no card or glow. The UI renders at 80% of the 750 × 474 design grid, so the default popup is 600 × 379 with eleven visible 27.2-point rows and the footer anchored at the bottom. When it opens it is centred on both axes of the display with the cursor; switching between menus keeps that top edge fixed while width stays horizontally centred, so height changes grow downward. `Cmd-Shift-P` adds the 224-point preview pane (824 × 379) and the Cmd-K action menu floats as a 256-point overlay over the result list. The design rules and gallery live in [`design/DESIGN.md`](design/DESIGN.md), [`design/design-system.yaml`](design/design-system.yaml) and [`design.html`](design.html) at the 100% reference scale; run `node design/check.mjs` after changing them.

The default keeps 50 results with eleven visible rows. Scroll with the trackpad/mouse wheel or use arrow keys to reach later results. Existing configurations setting either `[launcher].max_results` or `[providers.files].max_results` to 8 still cap results at eight; raise both to 50. `[launcher].width` is expressed in the 100% design grid: it defaults to 750 and is clamped to 600–1200 (rendered as 600 points wide and 480–960 points wide at the current 80% UI scale).

### Clipboard history

Type `:` to browse recent text and image copies, or `: words` to search text. To recover a screenshot or an image copied in Preview, select its **PNG Image** or **TIFF Image** row and press Return (or choose **Copy** in the Cmd-K action menu). The launcher closes and restores the original image type and bytes. Use Cmd-V in the target app. Selecting an image also renders a bounded, straight-alpha thumbnail in the preview pane; it is decoded off the UI thread, cached per entry, and prewarmed after capture so opening `:` is a cache hit. Images have no direct Paste action. See [clipboard image preview performance](docs/clipboard-image-preview.md).

Cmd-K also offers Pin/Unpin, Delete, and Clear History for both kinds of entry. Cmd-Shift-P toggles the preview pane for text and images. Embedded mode also offers direct Paste for text (Tab); it requires **System Settings > Privacy & Security > Accessibility** and only sends Cmd-V if the previous app can be confirmed. Copy does not need Accessibility permission. Shared GPUI and Pill offer Copy but not direct Paste.

History stays in RAM, including pins. It disappears when its owner exits (the backend in shared-service mode, not either frontend). Capture polls every 300 ms and ignores whatever was already on the clipboard at startup; rapid copies between polls may be missed. New captures appear on the next query or when you reopen history. Exact duplicates move to the front and keep their pin. Pins prevent automatic eviction, but Delete and Clear History still remove them.

The combined limit is 200 entries by default, configurable with `[clipboard].max_entries` from 1 to 1,000. Text is limited to 64 KiB per entry and 4 MiB total. Images have separate limits: 16 MiB encoded per entry, 64 MiB encoded total, and 24,000,000 pixels per image. Only single-image PNG and TIFF are supported. Invalid or oversized images leave existing history untouched, as do copies that cannot fit around pins.

File copies and content marked concealed, transient, or autogenerated are skipped. **Unmarked passwords and sensitive images can still enter history.** History does not appear in ordinary app search, and clipboard contents are not logged or written to SQLite. In-memory storage does not prevent OS swapping. Set `[providers.clipboard].enabled = false` to disable capture. See the [clipboard operations guide](docs/shared-service.md#clipboard-privacy) for mixed-format behavior.

### Calculations and conversions

Type an expression and the answer is the first row: `2+2`, `(1+2)*3`, `sqrt(144)`, `15% of 200`, `200 - 10%`. Unit conversions follow the same shape, in either direction and with or without a space: `5 km to mi`, `5ft in m`, `100 c to f`, `2 GB in MB`, `5 in to cm`. Currencies use ISO codes, symbols or names: `100 usd in eur`, `£100 to $`, `100 dollars to pounds`. `to`, `in`, `as`, `->` and `→` all work. The prefix `=` scopes to the calculator, which is useful when a query could also be an application or a file.

Return copies the answer (`Copy Result`); Cmd-K also offers `Copy Number` for the bare value, and the details panel shows the expression, the answer and the rate or unit facts. Calculations never open anything else.

Currency conversion reads the ECB daily reference rates. The table is cached at `~/Library/Caches/maccer/currency-rates.json`, refreshed in the background at most once per `[currency].max_age_seconds` (12 hours by default) and refreshed on demand with the scope's `Refresh Currency Rates` command. Searches never wait for the network: they convert from the cached table, show its publication date, and keep it when a refresh fails. With no cache and no network, currency rows simply do not appear while math and unit conversions keep working. Set `[currency].refresh = false` to stay offline entirely. Your expressions, amounts and currencies are never sent anywhere; the only request leaves the machine with the rate URL. See the [conversion decisions and prior art](docs/calculator-conversions.md).

Both frontends and embedded mode share one provider, so a new provider is integrated by being registered: the service publishes it in `providers.list`, lists it on the empty home screen, and its rows carry their own titles, subtitles, glyphs, actions and details.

### Shell and custom commands

Type `> printf 'hello world'`, then Return to execute. Normal mixed search never invokes the shell provider, even if its configuration enables `default_search`. Typing or searching a command does not run it. To define named commands, add `[[shell.commands]]` entries with `name`, `command` and optional `keywords`, as shown in the example configuration. Type `>` alone to list them.

Commands run through `/bin/sh -c` in your home directory, not an interactive login shell. Your shell aliases and startup scripts are not loaded. Execution has a 30-second deadline and retains at most 64 KiB of stdout and 64 KiB of stderr. Nonzero exit status appears with the output. Use arrow keys or the wheel to scroll output, Cmd-C to copy it, and Escape to return to results. Return on the output screen does not repeat execution.

Escape while an action is running cancels it. Query changes and launcher dismissal also cancel cooperative actions. Shell cancellation/timeout kills its process group; it cannot undo side effects already performed. These commands run with your user permissions and are not sandboxed. Only configure and execute commands you trust.

Shell command text and activations are excluded from SQLite history. The launcher keeps a bounded output cache in memory for its Copy Last Output action; it disappears on restart. Set `[providers.shell].enabled = false` to disable shell execution.

## Current scope

Included:

- Resident floating launcher window, global hotkey, menu bar controls, and native launch-at-login support.
- Application discovery, native icons, open, and reveal in Finder (via NSWorkspace).
- Fuzzy application/file search, calculations and conversions, and configurable web search providers.
- fsearch-indexed file/folder discovery in embedded GPUI and the shared service, live updates, text/image/PDF previews, native file/path copying and external dragging (embedded GPUI).
- Explicit shell execution, named custom commands, bounded output and cancellation.
- In-memory text and PNG/TIFF clipboard history with Copy, pins, deletion, and clearing; text search and bounded text/image previews.
- Generic action menu and provider picker.
- SQLite usage history with counts and bounded recency ranking.
- Full text input: cursor movement, selection, clipboard cut/copy/paste, Unicode/grapheme handling, and IME composition, adapted from GPUI's `EntityInputHandler` example.

Not included yet:

- File clipboard history and emoji/symbols.
- Settings GUI.
- Multi-monitor placement and embedded GPUI theme reload.
- Plugin protocol, accessibility review, code signing/notarization, automatic updates.

## Development

```sh
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build -p launcher
```

The whole launcher is one package, `crates/launcher`. Its former `launcher-*` and `provider-*` crates are now modules under `src` (`core`, `protocol`, `client`, `config`, `macos`, `agent`, `service`, `ui`, `providers`). The package builds the `maccer`, `maccer-service` and `maccer-client` binaries plus the `liblauncher_agent.dylib` C ABI consumed by Pill; the header is at `crates/launcher/include/maccer_agent.h`.

`gpui` is patched locally to fix a retained-window reactivation deadlock. See [`docs/gpui-patch.md`](docs/gpui-patch.md). The native regression check is:

```sh
cargo run -p launcher --example retained_window_smoke
```

It performs 20 show/hide cycles and exits nonzero if the main thread stalls. See the [shared-service verification limits](docs/shared-service.md#verification-and-remaining-limits) before treating scoped checks as a clean workspace-wide gate. Physical hotkey/remapper behavior, real IME input, native desktop theme Apply, login-time launch and notarization still require manual acceptance.
