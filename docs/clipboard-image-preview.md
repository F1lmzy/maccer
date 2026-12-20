# Clipboard image preview

Copied PNG and TIFF clipboard entries render in the same preview pane as file
and text previews, in both embedded GPUI and the shared service. The original
encoded bytes stay untouched in RAM and are still restored on **Copy**; the
preview is a separate, bounded BGRA thumbnail decoded off the UI thread.

## What changed

- `ClipboardImage` records the source dimensions it already validated and
  decodes a preview directly from its shared `Arc<[u8]>` with Apple ImageIO.
  No PNG encode/decode round trip or `public.tiff` conversion is involved.
- `ClipboardProvider::supports_preview` now includes image rows, `preview`
  returns `Preview::Pixels` for them, and `preview_revision` is stable (`0`)
  per immutable entry so unrelated clipboard captures do not invalidate the
  UI's decoded-image cache.
- Decoded previews are single-flight and cached per entry in a bounded LRU
  (8 entries / 8 MiB). A live backend opts into capture-time prewarming, so
  the ImageIO decode runs on a background thread right after the 300 ms
  pasteboard poll stores a new image. Selecting the row is then a cache hit.
- The shared-service clipboard adapter registers a `previewBgra8` asset (the
  existing 384 px preview size class) only when details are requested, keeps
  the asset reference stable for the current provider revision, and returns a
  small `ContentBlock::Image` with the displayed format and dimensions as its
  alt caption. Original encoded bytes never cross IPC.
- The service client resolves both `bgra8` and `previewBgra8` detail assets,
  reuses its cached preview token instead of re-downloading pixels, and the
  GPUI preview renderer accepts `image://maccer-previews/` sources. The C ABI
  adds `maccer_agent_preview` for QML/Pill consumers of the same preview
  namespace.
- Clipboard image rows use the existing `photo` SF Symbol and the meta label
  `Image`, avoiding the previous duplicate `PNG Image` title/meta pair. The
  preview pane keeps its existing 280 pt design width, 12/16 padding and no new
  chrome; the shared-service image captions use the existing 11/14 muted
  caption style.

## Optimization iterations

Release build on the same Apple M1 MacBook Air (8 GB), macOS 26.4, using a real
2880×1800 RGBA screenshot PNG (8,885,289 encoded bytes). `RUST_LOG=debug`
timings come from:

```sh
cargo run --release -p launcher --example clipboard_preview_bench -- /path/to/image.png
```

| Iteration | Measured effect |
| --- | --- |
| Validate PNG rows into one reusable buffer instead of per-row scratch copies | `from_bytes` validation 69.18 ms → 54.89 ms on the first before/after pair (~21% faster); later runs varied 46–65 ms with host load |
| Decode straight to BGRA at a 384 px edge instead of producing/decoding a PNG preview | Removes an encode + decode round trip; the production stage is one ImageIO thumbnail decode and one CoreGraphics draw |
| Keep the validated `Arc<[u8]>` as zero-copy `CFData` (`from_arc`) | Removes a full 8.9 MB encoded-image allocation/copy on every selection; steady-state `source_open` is 0.008 ms and total decode is at the codec bound (below) |
| Skip alpha unpremultiply when the thumbnail has no alpha channel; keep the exact loop for alpha images | `alpha_unpremultiply` is 0.045 ms on the opaque screenshot and 0.085 ms on a synthetic partial-alpha image; drawing is 0.15–0.50 ms |
| Cache decoded preview pixels per entry, single-flight concurrent requests, and use a stable per-entry preview revision | First provider selection 57.7 ms → cached revisit **0.01 ms** (release bench); unrelated captures keep the cached revision valid |
| Prewarm the newest image on a background worker after live capture | Selection after capture-time decode is **0.04 ms**; capture-to-ready is 62.82 ms off the interaction path. In the unoptimized performance test, cache hits are ~0.014 ms and prewarmed selection ~0.008 ms |
| Reuse shared-service preview asset references and frontend cache tokens | Re-selecting the same row while the snapshot is current returns the same asset id/revision, so the client re-announces its cached token instead of re-fetching pixels |

Steady-state cold decode stages for the 2880×1800 screenshot (attempts 2–6,
after ImageIO framework warm-up) are:

| Stage | Measured |
| --- | --- |
| `source_open` | 0.007–0.009 ms (zero-copy) |
| `metadata` | 0.38–0.45 ms |
| `imageio_decode_resize` | **56.7–61.5 ms** (attempt 1 includes framework setup: 75–115 ms) |
| `bgra_draw` | 0.43–0.50 ms |
| `alpha_unpremultiply` | 0.045 ms opaque / 0.085 ms partial alpha |

## Why this is the optimization limit

The remaining ~57–62 ms is ImageIO decompressing the PNG's deflate stream and
resizing it. Direct probes of ImageIO on the same bytes showed that adding
`kCGImageSourceSubsampleFactor = 4` (56.95–57.35 ms), `ShouldCache = true`
(56.99–57.12 ms), or `CreateThumbnailFromImageIfAbsent` (57.69–60.35 ms) does
not improve on the baseline (57.19–58.39 ms): PNG has no cheaper scaled decode
path in ImageIO. Switching to the pure-Rust PNG decoder for validation already
runs at a similar codec cost and is needed because ImageIO accepts truncated
PNG data that this fail-closed capture path must reject.

Cold decoding is therefore pinned to the codec, and the interaction path no
longer waits on it: live capture prewarms the preview off-thread, the provider
cache answer is a sub-millisecond pixel copy, the UI caches the render-ready
`RenderImage`, and the service path reuses the same asset reference and token.
There is no remaining user-space transformation or copy to remove from the
selection path. Re-run `clipboard_preview_bench` and the performance test if
the source format, resize budget, or ImageIO availability changes.

## Verification

```sh
cargo test -p launcher --lib clipboard -- --test-threads=1
cargo test -p launcher --lib macos::image_thumbnail -- --test-threads=1
cargo test -p launcher --test shared_providers -- --test-threads=1
cargo test -p launcher --test clipboard_image_performance -- --test-threads=1 --nocapture
cargo test -p launcher --lib shared_clipboard_image_renders_a_preview_asset_in_gpui
node design/check.mjs
```

The performance test asserts that cached and prewarmed selection is at least
4× cheaper than a cold decode while all previews stay within the 384 px edge
and exact BGRA byte length. Unit and integration tests cover orientation and
straight-alpha conversion for PNG/TIFF, validation failures, cancellable
decoding, cache count/byte eviction, delete/clear invalidation, single-flight
prewarming, shared-service asset bounds and reuse, and the GPUI preview-cache
handoff.

Visual captures of the real GPUI window at 2× Retina scale:

- [`docs/screenshots/clipboard-preview.png`](screenshots/clipboard-preview.png):
  embedded GPUI after typing `:` in `clipboard_preview_smoke`; the window is
  824×380 points (600 base + 224 preview pane), the row uses the photo SF
  Symbol with `PNG Image` / `Image`, and the copied image is contained in the
  preview pane.
- [`docs/screenshots/clipboard-service-preview.png`](screenshots/clipboard-service-preview.png):
  shared-service GPUI frontend against a live `maccer-service --apps` process;
  the same row shows the lazy `previewBgra8` asset with the muted caption
  `PNG image · 2880 × 1800`.

```sh
# Re-capture embedded GPUI, then screencapture its window id.
cargo run -p launcher --example clipboard_preview_smoke -- /path/to/image.png --seconds 8

# Re-capture the shared-service frontend against an owned service socket.
cargo run -p launcher --bin maccer-service -- --apps --config config.toml --socket /tmp/role/rpc
cargo run -p launcher --example clipboard_preview_smoke -- --service-socket /tmp/role/rpc --seconds 8
```
