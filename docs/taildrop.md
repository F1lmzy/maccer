# Taildrop extension

The opt-in Taildrop extension lets maccer send files and clipboard text to
Tailscale peers and save or delete files waiting in the daemon's Taildrop
inbox. It follows the Rex extension shape: a pure model layer, a cached
provider handle, registration in every backend, and a service adapter that
publishes provider-owned actions, input fields, confirmations and details.

## Configuration

`[extensions.taildrop]` is disabled by default. Partial tables inherit defaults.

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `enabled` | bool | `false` | Register the provider in embedded, service and agent modes |
| `socket` | path string | `""` | Tailscale local API Unix socket; empty means `/var/run/tailscaled.socket` |
| `refresh` | number | `2.0` | Seconds between local API snapshots while searched; clamped to `max(0.5, value)` |
| `in_root` | bool | `true` | Rows appear in root search; `false` exposes the `taildrop:files` command panel |
| `receive_dir` | path string | `"~/Downloads"` | Destination for **Save to Downloads**; expanded and validated for `~` and no `..` |

`Config::validate` rejects relative or parent-traversing socket/receive paths
even while the extension is disabled. `[commands.symbols]` can override the
`taildrop:files` glyph, defaulting to `arrow.up.arrow.down`.

## Extension contracts

- Provider id: `taildrop`; name: `Taildrop`; kind: `taildrop`; `pre_ranked = true`
  so the provider's own ordering and matching are preserved and the coordinator
  does not re-score rows with nucleo or usage history.
- `records_usage = false`: clipboard contents and Taildrop queries are never
  written to SQLite history.
- Provider configuration: `default_search = true`, `max_results = 50`,
  `priority = 0`, prefix `taildrop:files` only when `in_root = false`.
- Wired into the embedded registry (`main.rs`), the shared service
  (`maccer-service.rs` via `TaildropServiceProvider`), and the embedded C ABI
  agent (`agent/mod.rs`). When disabled, no provider or socket is created.
- Snapshot cache is stale after `refresh`; mutations (save/delete) invalidate
  it. `revision` increments only when targets, inbox files or error status
  change, which keeps service action references from going stale on unrelated
  polls.
- Transport failures surface as a panel status row and `Provider::status`,
  never as a panic. Root search returns no rows while Tailscale is unavailable.

### Rows and actions

Targets come from `GET /localapi/v0/status` on the local API. Only peers with
`Online = true` and `TaildropTarget == 1` (`TaildropTargetAvailable` in
Tailscale 1.102) are shown, sorted by display name. Each target row has:

- **Send Clipboard Text** — reads the general pasteboard only on explicit
  invocation (sensitive/transient/file markers return no text), uploads the
  UTF-8 bytes in memory as `clipboard-<unix-millis>.txt`, and reports size and
  rate in a keep-open message.
- **Send File…** — the service adapter publishes an `ActionInput` text field
  (`id = "path"`, title `Send a file to <device>`, placeholder
  `~/Downloads/document.pdf`). The provider expands `~/`, rejects non-files,
  directories, relative/parent paths and invalid names, then streams the file.

Incoming files come from `GET /localapi/v0/files/`; unsafe names from a daemon
response are ignored. Each row has:

- **Save to Downloads** — streams the local API file GET into a hidden `.part`
  file in `receive_dir`, flushes, renames to a non-clobbering numbered name
  (`photo (1).jpg`), and reports the destination and size.
- **Delete from Inbox** — publishes a provider-owned confirmation prompt
  (`Delete "<name>" from the Taildrop inbox? This cannot be undone.`). The
  service refuses invocation until confirmed; success returns `RefreshSearch`
  after invalidating the cache.

With `in_root = false`, the root row is the `taildrop:files` command; its open
action returns `SetQuery("taildrop:files ")`, which parses into provider mode
and shows the same rows filtered by the remaining query. In the service, details
for target rows are metadata (`Device`, `Tailscale IP`, `OS`, `Relay`) and inbox
rows are metadata (`File`, `Size`, `Source`). Payloads never cross the wire.

## Transport and optimization

Discovery/control use a small HTTP/1.1 client over the Unix socket with bounded
response sizes, 1 s control timeouts and chunked/Content-Length parsing. No
`tailscale` process is spawned per search or send.

Sending has two real paths:

1. **Direct PeerAPI** (production primary): `PUT /v0/put/<escaped-name>` to the
   target's `PeerAPIURL` (IPv4 first, then IPv6), with `Content-Length`, on a
   nodelay TCP connection. On macOS the body is streamed with
   `libc::sendfile(file_fd, socket_fd, ...)` so file bytes never cross user
   space; other Unix targets use a 1 MiB buffered read/write loop. Clipboard
   bytes are written in 1 MiB-capped cancellable chunks.
2. **Local API fallback**: `PUT /localapi/v0/file-put/<stable-id>/<escaped-name>`
   through the same streaming helper. `UploadMode::Auto` tries direct PeerAPI
   and falls back here if every peer URL fails.

Cancellation is checked before connecting, between sendfile chunks and before
each non-file write chunk. Response bodies are capped at 64 KiB and status
codes outside 2xx are reported as actionable errors with a short body excerpt.

### Measurements

`cargo test -p launcher --test taildrop_performance -- --nocapture` runs the
real `NativeBackend` HTTP upload against a loopback server and compares it with
the kernel's raw file-to-socket `sendfile` baseline for the same 64 MiB payload.
Both sides wait for the receiver to drain the whole body and acknowledge it,
and each side takes its best of five alternating trials so scheduler noise does
not decide the contract. The test fails if the production path is below 85% of
the raw ceiling or below 50 MiB/s in an unoptimized test build. Repeated Apple
Silicon runs land at 97–100% of the simultaneously measured raw baseline at
about 10.3–11.6 GiB/s, for example:

```
taildrop upload (best of 5): 11444.7 MiB/s in 5.59 ms; raw sendfile baseline: 11511.7 MiB/s in 5.56 ms; upload is 99.4% of raw baseline
taildrop upload (best of 5): 11565.0 MiB/s in 5.53 ms; raw sendfile baseline: 11944.8 MiB/s in 5.36 ms; upload is 96.8% of raw baseline
```

The production HTTP path is at the kernel transport ceiling within measurement
noise; there is no remaining userspace copy to remove.

Live measurement to the online `kavin-ThinkPad` peer via the `sin` DERP relay
(`cargo run -p launcher --example taildrop_bench -- --peer kavin-thinkpad --mib 16 --runs 2`):

| Path | Run 0 | Run 1 |
| --- | --- | --- |
| Direct PeerAPI (`sendfile`) | 2.60 MiB/s | 2.50 MiB/s |
| Local API `file-put` fallback | 2.66 MiB/s | 2.71 MiB/s |
| `tailscale file cp` CLI | 2.06 MiB/s | 2.67 MiB/s |

At this peer's ~2.5 MiB/s relay-limited link all three implementations are
within run-to-run relay variance; the direct path avoids the CLI process and
local API proxy copy, and the loopback test proves the sender itself saturates
the transport. Re-run the example on a direct LAN/tailnet connection to compare
absolute throughput; the test suite pins the implementation ceiling.

### Iteration notes

Earlier checks compared `tailscale file cp` (26.27 s for 64 MiB, ~2.57 MB/s),
`curl --unix-socket` to local API `file-put` (26.10 s, ~2.57 MB/s) and direct
PeerAPI `curl` (24.43 s, ~2.75 MB/s) on the same relay-limited peer. That led to
choosing direct PeerAPI as primary with local API fallback, and moving the
uploader to `sendfile` after the loopback test showed buffered copies could not
improve on the kernel path. If a future transport changes, first rerun
`taildrop_performance`; if it falls under the 85% threshold, profile buffer
size vs zero-copy and re-run the live example, not an assumed dead end.
