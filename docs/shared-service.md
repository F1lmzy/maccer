# Shared service setup and operation

Maccer runs one independent background service with either GPUI or Pill/QML as its selected native frontend. Closing or removing a frontend does not stop the backend. This path is opt-in; embedded mode remains available for providers that have not migrated.

## Supported features

| Feature | Shared service |
| --- | --- |
| Applications | Discovery, fuzzy search, Open/Reveal, native icons and metadata previews |
| Calculator | Math, everyday unit conversions and currency conversion from cached ECB rates, in mixed search and behind `=` |
| Web search | Configured engines, Google by default, encoded URLs and Copy Search URL |
| Clipboard | RAM-only text and PNG/TIFF capture, scoped text search and bounded text/image previews, Copy, Pin/Unpin, Delete and Clear History |
| Themes | Shared active palette, catalog search with each pack's wallpapers, palette previews, one-step Apply, and its own Install/Uninstall options that ask for a repository link or a pack to remove |
| Wallpapers | `/walls` filmstrip of the active theme's wallpapers with thumbnails, and a one-step Set wallpaper action |
| Files | fsearch whole-disk name index, scoped search/browse, Open/Reveal/Quick Look/Copy Path/Copy File/Refresh, and bounded text/image/PDF previews |
| Shell | Embedded mode only |
| Direct Paste, plugins | Not available through the service |

Home is a searchable backend view. An empty query lists enabled providers; selecting one enters its scope. Typing a provider's name or id keeps that provider row first. Other provider matches come from descriptions, so they only appear when no search result matched. Clipboard contents never appear in mixed home search. Both frontends retain displayed results, icons and preview geometry while a replacement query loads, but immediately invalidate old actions, details and staged confirmations. Reopening the GPUI launcher paints its last home menu immediately while the backend refreshes it, and always leaves any previous provider scope.

## Build

Use macOS with a working Rust toolchain and Apple SDK:

```sh
cargo build -p launcher
# Optional signed GPUI bundle:
./scripts/bundle-macos.sh release
```

Build [Pill](https://github.com/F1lmzy/mac-qml-bar) separately. Its `MACCER_SOURCE` build variable must point to this checkout so the bundled agent library and header match the backend:

```sh
cd /path/to/mac-qml-bar
MACCER_SOURCE=/path/to/maccer ./scripts/build.sh
```

Theme integration requires a compatible mac-themer installation providing `catalog --json`, guarded `apply SLUG --expected-palette JSON --json`, and for installation `theme-install URL --json` and `theme-uninstall SLUG --json`. It is maintained separately and is not bundled here. `MACTHEMER_BIN` names the directory containing `mac-themer`, not the executable itself. Without that override, helper resolution uses `MACTHEMER_HOME` or the user's home plus `.local/bin`. Set `MACTHEMER_STATE` on the backend to override the published palette directory.

## Select a frontend and start the backend

Quit old GPUI and Pill instances and stop the old backend before switching. For Pill, place this in `~/.config/maccer/config.toml`:

```toml
[launcher]
hotkey = "alt-space"

[service.frontend]
kind = "pill"
path = "~/pill-macos-spike/build/app/PillSpike.app"
```

For GPUI, set `kind = "gpui"` and use an executable path, such as `~/Documents/maccer/target/release/maccer.app/Contents/MacOS/maccer` or an absolute development `target/debug/maccer` path. Pill requires an existing `.app` directory.

From the Maccer checkout:

```sh
# The socket parent must be owned by you and inaccessible to other users.
mkdir -m 700 -p "$HOME/Library/Caches/maccer-service"

MACTHEMER_BIN="$HOME/Documents/mac-themer/bin" \
./target/debug/maccer-service --apps \
  --socket "$HOME/Library/Caches/maccer-service/rpc"
```

Keep the service in its own terminal or supervise it independently. It does not install a login item or launch agent. A socket already present at startup is an error; do not remove it while its backend is running. The backend removes its own socket on graceful shutdown.

Press Option-Space. The backend opens or refocuses the selected frontend and launches it if absent. Repeated presses never hide an open launcher. Paired `--frontend pill --frontend-path ABSOLUTE_APP_PATH` flags override the config; use `gpui` and an executable for GPUI. Fixture mode rejects these launch flags. No selection means no backend-owned global shortcut.

Both service-mode native entry points acquire a private per-socket `.frontend.lock` for their process lifetime and check the selected kind before constructing windows or providers. A second native process of either kind is refused. The selected-kind check also refuses GPUI while Pill is selected but closed. GPUI refuses accidental embedded startup when its config selects a shared frontend. Headless probes and ordinary IPC clients can still connect simultaneously.

The process lock is separate from the renewable presentation lease, so lease expiry and backend restarts cannot allow duplicate native frontends. No frontend is killed automatically. Restart frontends after restarting the backend; clients do not reconnect or replay mutations automatically.

Pill's environment-unset embedded mode remains available. Quit an embedded Pill before using the shared-service shortcut: LaunchServices cannot replace an existing process's environment. These startup guarantees cover the supplied service-mode native applications, not arbitrary third-party clients or separately configured embedded instances.

## Explicit frontend launch and diagnostics

When no frontend is selected, or for development, launch a frontend against an existing socket:

```sh
./target/debug/maccer --service-socket "$HOME/Library/Caches/maccer-service/rpc" --show

# After quitting any existing Pill instance:
/usr/bin/open -a "$HOME/pill-macos-spike/build/app/PillSpike.app" \
  --env "MACCER_SERVICE_SOCKET=$HOME/Library/Caches/maccer-service/rpc" \
  --args --show-launcher
```

The selected-kind and single-process checks still apply. These commands never start a backend or fall back to embedded providers. A refused native startup logs a diagnostic and exits without a launcher window. GPUI `--check` bypasses native admission and is safe while Pill is running:

```sh
./target/debug/maccer --service-socket "$HOME/Library/Caches/maccer-service/rpc" --check
./target/debug/maccer-client --socket "$HOME/Library/Caches/maccer-service/rpc" providers
```

Pass provider config and helper environment to the backend, not a service frontend. A configured shortcut conflict prevents backend startup. If a keyboard remapper changes Left Option into a chord, test Right Option-Space and inspect the remapping separately.

## Clipboard privacy

The backend polls `NSPasteboard` every 300 ms, even with no frontend connected. The first poll records only the change count, and a change during a read discards the snapshot. File types and concealed/transient/autogenerated markers suppress the entire change. Unmarked passwords and sensitive images can still enter history.

For a change that offers images, the backend looks at the first pasteboard item declaring `public.png` or `public.tiff`. It stores one representation: valid PNG first, otherwise valid TIFF. It does not record accompanying text, even if neither image representation is usable. Without an image item, the existing plain-text path applies. Selecting an image row requests details, which lazily register a bounded `previewBgra8` asset (straight-alpha BGRA, at most 384 px on edge) decoded from the original and cached on both sides; the detail block carries only that opaque reference, alt caption and fallback, never the encoded original. GPUI and Pill still receive only the labeled row, action references and, after selection, that preview asset ref—not original image bytes. Copy runs in the backend, writes the stored type and original bytes back to the native pasteboard, and works without ever sending preview pixels. Use Copy, then Cmd-V in the target app; the shared service does not offer direct Paste for any entry. Preview decoding, caching and service asset reuse are documented in [clipboard image preview](clipboard-image-preview.md).

History is RAM-only, scoped to `:` (or the Clipboard menu), and excluded from logs and SQLite usage recording. The shared entry limit defaults to 200 and is configurable from 1 to 1,000. Text keeps its 64 KiB per-entry and 4 MiB total limits. An image must be a decodable single PNG or TIFF, at most 24,000,000 pixels and 16 MiB encoded, with a separate 64 MiB encoded image budget. A rejected capture leaves history intact. Byte pressure can evict only unpinned entries of the same kind, while the entry-count limit is shared. Exact images deduplicate by type and bytes. Delete and Clear History can remove pins; restarting the backend clears everything, while closing a frontend does not. New captures appear on the next query or when reopening history. Disable `[providers.clipboard].enabled` to stop capture.

To check on macOS, copy an image selection in Preview, wait at least one poll, then open `:`. Confirm the image row shows its preview, choose its **Copy** action, and use **File → New from Clipboard** in Preview. Automated tests use a private pasteboard and owned fixtures for native round trips, a live preview asset fetch for shared image details, and fake desktop effects for shared actions.

## Calculator, units and currency

`[providers.calculator]` is searched with everything else, so `2+2`, `15% of 200`, `5 km to mi` and `100 usd in eur` answer without a prefix; `=` still scopes to the calculator. Any query that is not a calculation returns no rows rather than an error. Return copies the answer (`Copy Result`), and a conversion also offers `Copy Number`.

Currency conversion is the only part that touches the network. Rates are the ECB daily reference feed, fetched at most once per `[currency].max_age_seconds` (default 12 hours) on a background thread and written atomically to `~/Library/Caches/maccer/currency-rates.json`. Searches never wait for a fetch: they convert from the in-memory table, show its publication date in the subtitle and in details, and keep the last good table when a refresh fails. With no cached table, currency queries simply return nothing while math and unit conversions keep working. The `Refresh Currency Rates` scope command fetches immediately; `refresh = false` disables fetching entirely, and deleting the cache file is always safe. Amounts, currencies and expressions stay local; only the rate request leaves the machine, and it carries nothing but the URL. See the [conversion decisions and prior art](calculator-conversions.md).


## Files

Headed by the same `FileProvider` as embedded GPUI, the service registers `[providers.files]` with its `/` prefix. The backend owns the in-process fsearch engine and the shared `~/Library/Application Support/FSearch` index; the frontend receives only provider-projected rows, opaque preview assets and action references. Home lists a Files row; selecting it searches or browses the provider scope. `FileProvider`'s fsearch score and launcher history are preserved, and the service enforces the same query, result, detail and asset bounds as every other provider. `ignore_previews` still disables content previews. Native file dragging remains embedded-GPUI-only; Open, Reveal, Open Containing Folder, Quick Look, Copy Path, Copy File and Refresh File Index run in the service. Missing Full Disk Access or an indexing crawl is reported as the provider status/error instead of an empty result list.

## Themes and action safety

The backend watches mac-themer's published state, validates bounded palettes and retains last-good colors on invalid replacements. Catalog reads have a three-second deadline, two-MiB output cap and 128-theme limit. Selection previews do not change active colors.

The catalog also publishes each pack's wallpapers as path-free identities. They are validated, take part in the catalog revision, and travel with the theme row, so a frontend can show what Apply will set without reading the pack.

Apply is one deliberate step: choosing a palette's Apply action is the consent, and neither frontend asks for it twice. Accepted operations run once independently of query changes or frontend disconnect. A shared executor permits one Apply at a time, with a 30-second helper deadline and 64 KiB output cap. The expected palette, the wallpaper identity and the catalog revision are revalidated. Apply names the theme's first wallpaper, and the result reports whether the desktop picture changed; wallpaper failure is reported separately from a partial theme apply, and helper errors warn about possible partial effects.

The Themes scope publishes two commands of its own: "Install a theme from GitHub…" and "Uninstall a theme…". They belong to the page, not to a row, so they never take a frame in the strip: ⌘K in the Themes scope lists them under the selected palette's own Apply, and with nothing installed — an empty collection has no cards at all — that panel is where Install still lives. Choosing one opens a dialog the *provider* describes: a text field for the repository link, or a list of the installed packs to remove. Removing carries a confirmation prompt, and the chosen pack is only sent after that consent. The GPUI frontend implements a text field and a choice list and nothing else — the field id, its label, its placeholder, its choices and the submit button all come from the provider, so a new option needs no frontend change. A failed option is reported on a status line above the strip, because a strip has no result list to hang one on. Pill does not draw the field yet: its rows carry the same record, but invoking one without a value is refused with a message rather than silently running.

Packs can also be acquired from a repository without going through a row, which is a mutation outside the action table because it needs an input no retained action carries: a URL. `themes.install` takes one whole `https://github.com/<owner>/<repo>` URL, with `all` for a repository that states several themes and `force` to replace a pack mac-themer did not install itself; `themes.uninstall` takes one exact catalog slug. The service revalidates both and refuses any other host, scheme, port, credentials, query or path depth before a helper runs, and mac-themer's clone refuses every transport but https. Installation keeps the repository's `colors.toml` and `backgrounds/` and drops everything else; nothing from a repository is executed. Install has a 120-second deadline, removal 30 seconds, one single-flight lock and a 64 KiB output cap, and the catalog is reloaded before the reply so the new pack is searchable at once. A failed install may have fetched a repository but never publishes a half-made pack; a removal refuses the active pack.

Do not retry an uncertain operation after disconnect or restart. Deduplication is session-local, not durable. Apply is not transactional, concurrent external tools are not locked out, and concurrent theme-pack replacement after validation remains a producer write-boundary risk. The helper can outlive a daemon crash; its timeout requires a living supervisor. Native desktop Apply acceptance remains manual.

## Wallpaper picker

Type `/walls` (or the configured prefix) to browse the wallpapers of the theme the desktop is currently wearing. Switching theme switches the strip; a pack with no wallpapers says so instead of showing an empty row. The backend publishes one result per wallpaper with a lazily decoded `previewBgra8` thumbnail, in catalog order; the frontend draws exactly five frames — the focused one enlarged, two shrinking neighbours on each side, butt-joined so the row reads as one continuous strip.

The strip rotates without end: every frame has two neighbours on each side, and stepping past the last wallpaper wraps to the first and keeps travelling the same way instead of rewinding. Left/right (plain arrows, as well as `alt-left`/`alt-right`, up/down, the wheel, or a click) moves the focus, and Enter sets that wallpaper. The picker is scoped to the active theme because a wallpaper outside it would contradict the palette in effect. Setting a picture is one deliberate step — the user picked the tile — so it carries no confirmation prompt, exactly like theme Apply, which also runs from the single step that invoked it. It runs `mac-themer wallpaper SLUG --id ID --json` under the same single-flight lock and reports a failed picture separately from a rejected identity.

The backend resolves a wallpaper's private path the way mac-themer's own `paths.py` does: `MACTHEMER_THEMES`, then `MACTHEMER_REPO` plus `/themes`, then the checkout the installed `mac-themer` symlink points into. Every component of a published identity is revalidated and the resolved file must stay inside that pack's `backgrounds` directory. Paths never reach a frontend; only opaque asset references do. If the pack directory cannot be found the picker still lists wallpapers, with a status line instead of thumbnails.

Thumbnails are decoded once per file revision and cached on both sides. The first browse of a fresh catalog pays that decode cost on the session that requests them, so a very large collection can feel slow until the cache is warm. Video and animated wallpapers are not supported; only the still image is shown.

## Verification and remaining limits

The test suites cover socket permissions and ownership, framing and bounds, independent sessions, stale/cross-session authority, retained mutation results, confirmation, shared providers, rich previews, palette updates and native admission. See the [architecture contract](provider-service-spec.md) and `crates/launcher/schema/protocol.schema.json` for wire details.

```sh
cargo fmt --all -- --check
cargo check --workspace
cargo test -p launcher -- --test-threads=1
cargo test -p launcher --lib clipboard -- --test-threads=1
cargo test -p launcher --test shared_providers -- --test-threads=1
cargo test -p launcher --lib frontend_instance
cargo test -p launcher --test service_hotkey
cargo clippy -p launcher --all-targets --no-deps -- -D warnings
```

The launcher is one package. The former `launcher-*` and `provider-*` crates are modules under `crates/launcher/src`, so the whole launcher builds and tests as a unit. The C ABI header is `crates/launcher/include/maccer_agent.h`, and `cargo build -p launcher --lib` still produces `liblauncher_agent.dylib`; Pill's `MACCER_SOURCE` scripts must use those two paths.

Pill's `scripts/test.sh` includes QML-to-IPC owned-data web/clipboard acceptance, native geometry, Swift integration and relocated-bundle checks. Its latest full run passed 22 launcher C++ and 80 QML tests with no skips. Rust startup tests cover both kinds, C ownership and GPUI process refusal. Injected Option-Space has opened/refocused Pill without GPUI, and closing/reopening Pill preserved the backend instance and four providers. This is not physical keyboard/IME or native desktop mutation acceptance.

The consolidated workspace passes `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, the full Rust test run with `--test-threads=1`, and the two native harness checks (`resident_menu` and `service_hotkey`). Timing-sensitive FSEvents watcher tests can flake on a loaded host and should be rerun when changing debounce or filesystem behavior. Service file acceptance additionally exercised the Files home row, scoped `report` results, hidden-path filtering and details projection through the client. GPUI's retained-window patch has its own [native regression instructions](gpui-patch.md).

Independent installation, login lifecycle, complete JSON Schema validator conformance, streaming, larger service previews, remaining provider migration and retirement of embedded ownership are unfinished.
