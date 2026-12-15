# maccer design rules

The launcher is a fixed, top-anchored Raymarch-style popup: opaque black, warm cream text,
raw app artwork, dense one-line rows, a shared right meta column, outlined keycaps and no chrome.
This folder holds the rules and the values that implement them.

| File | What it is |
| --- | --- |
| `design.html` (repo root) | The reference implementation. Every state at its real size, one `.win` per state. |
| `design/design-system.yaml` | The values: colour, type, geometry, components, copy, motion, signatures. Machine readable, no prose. |
| `design/DESIGN.md` | This file. The rules, and how to add a state without breaking them. |
| `design/check.mjs` | Verifies every card caption, shell size, row/keycap/preview/overlay metric and the YAML states inventory. |

Change a value in **both** `design.html` and `design-system.yaml`, then run the checker. A value
that exists in only one of them is a bug. The authoritative constants live in
`crates/launcher/src/ui/launcher.rs` and `crates/launcher/src/ui/theme.rs`.

---

## 1. What maccer looks like

- **Opaque black field, warm cream text.** `background #000000`, `foreground #D3C6AA`,
  `muted #859289`, sage `accent #A7C080`, `divider #343F44`. Selection is an opaque neutral warm
  grey `#5C5A4D` with `on_selection #F0E6CC`; it is never derived from the accent.
- **One family, one weight.** Menlo regular, with `monospace` fallback. No tracking, no italic,
  no uppercase labels. Minimum text size is 11 pt.
- **Fixed shell.** `750 × 474` by default, top edge `screen.top + 137` (clamped on short screens),
  horizontally centred on the screen under the pointer. A `[launcher].width` override is clamped
  to `600–1200`; every horizontal formula uses that effective width `W`. Preview adds `280` on the
  right (`W + 280`, default `1030 × 474`), keeping the top edge fixed.
- **Dense rows.** `34` pt rows with an 8 pt radius, no gap between them, and `11` visible rows
  (`374` pt) with `10` pt of slack above the bottom-anchored `40` pt footer. Fewer results do not
  resize the window; the lower body stays empty.
- **Raw artwork.** App icons draw at `25.5` pt with no tile or mask. Command items draw a tinted
  SF Symbol at `17.85` pt (fallback text glyph at 19 pt) centred in the slot. The icon slot starts
  at x `12`; with a 6 pt gap the title frame starts at x `43.5`. Text-only rows start at x `14`.
- **One-line rows with a meta column.** Title 16/19, meta 13/15. The meta column is
  start-aligned in a shared column computed over the visible rows, capped at 55% of the row width;
  a row without meta lets the title expand. Never render a subtitle under the title.
- **Outlined keycaps, no legend sentence.** Footer hints are label + outlined 18 pt keycaps.
  Counts live on the left; `Actions ⌘K` is always the right-most hint. Default list footer is just
  count left and `Actions ⌘K` right, plus `Preview ⇧⌘P` when it fits.
- **Actions are an overlay.** A `320` pt menu floats 8 pt from the right edge and 4 pt above the
  footer, over the unchanged result list, with up to seven rows and a search band at its bottom.
- **Almost nothing moves.** Selection, window geometry and preview are instant. The caret blinks
  and the running-action ring turns (`12` pt, 1.5 stroke, 270° arc, 0.9 s linear); the filmstrip
  keeps its 0.07 chase. Reduce Motion snaps the strip and makes the ring static. Hover changes
  nothing but the pointer shape.

---

## 2. Spacing model

Everything is built from three anchors: the `12` pt header/footer inset, the `8` pt row inset and
the `34` pt row height.

```
window (750 × 474)
├─ header 50  field x12 y11 29 high  (18/21 Menlo, caret 1.5 × 24)
├─ body 384
│  ├─ list width 750 (or W)  row frame x8 width 734 height 34 radius 8
│  │  └─ padding left 4 → icon x12 25.5 → gap 6 → title x43.5
│  │     meta column right edge x734, start-aligned, 55% cap
│  └─ preview 280 at x750, 1 pt divider, padding 12/16, content width 248
└─ footer 40  left count/status x12, right hints end x738
```

The 10 pt body slack is deliberate: rows start at y 50, the 11th row ends at 424, and the footer
starts at 434. Do not centre rows in the body or distribute the slack between rows.

A confirmation or provider-input block sits **inline above the list inside the 384 pt body**.
The window never grows and the footer never moves; the remaining list height simply clips.

---

## 3. Anatomy of a state

```html
<figure class="card">
  <figcaption><b>State name</b><span>750 × 474</span></figcaption>
  <div class="stage">
    <div class="win">                        <!-- w1030 / w984 / w760 modifiers -->
      <div class="bar"><div class="field">search apps<span class="caret"></span></div></div>
      <div class="body">
        <div class="list">
          <div class="row sel"> <span class="ico">…</span> <span class="title">…</span>
            <span class="meta-col" style="width:86px">Application</span> </div>
        </div>
        <div class="preview">…</div>          <!-- only when the pane is open -->
      </div>
      <div class="foot"><div class="left"><span class="count">1/42</span></div>
        <div class="right"><span class="hint">Actions <span class="keys">…</span></span></div></div>
      <div class="menu">…</div>               <!-- actions overlay only -->
    </div>
  </div>
</figure>
```

Class names map one-to-one onto the GPUI calls in `crates/launcher/src/ui/launcher.rs`:

| Design | Rust |
| --- | --- |
| `.win` | root div (`WINDOW_W/H/TOP/RADIUS`, `anchored_bounds`, `WindowBackgroundAppearance::Transparent`) |
| `.bar` | 50 pt header, field 29 high, 18/21 Menlo (`ui/search_input.rs`) |
| `.row` | `ROW_H` 34, radius 8, `result_row`, icon 25.5, title 16/19, meta 13/15 |
| `.menu` | 320 pt actions overlay, 7-row window, 34 pt search band |
| `.preview` | 280 pt additive pane, `preview_panel` + `service_preview.rs` |
| `.foot` | 40 pt footer, 13/15 count/status left, outlined keycaps right (`ui/keycaps.rs`) |
| `.strip` | `StripGeometry` ladders, 16 pt air, 50/40 chrome |

### Adding a state

1. Work out the real size: `750 × 474` for every list/search/actions/output/confirm/input state,
   `1030 × 474` when preview is open, `984 × 348` for the wallpaper strip, `760 × 298` for the
   theme strip, `750 × 560` only for the inline web preview exception.
2. Copy the nearest card. Keep the shell fixed; put inline blocks inside `.list`; put overlays
   inside `.win`.
3. Use only the documented classes and tokens. Add a new token to `design-system.yaml` first.
4. Use real data shapes from this repo and plausible counts.
5. Run `node design/check.mjs`; a red line means a caption, token, size or position drifted.

---

## 4. Colour and contrast

Nine explicit roles: `background`, `foreground`, `muted`, `accent`, `divider`, `selection`,
`on_selection`, `symbol`, `error`. Derived values:

- `panel()` = foreground 6% over background — distant theme filmstrip cards only.
- `text_selection` = accent 35% — selected text inside search fields.
- `metadata_stripe` = selection 45% over background — alternating preview metadata rows.
- `keycap_border` = muted.

Contrast targets: foreground 12.43:1, muted 6.47:1, accent/error > 7.6:1, selection fill 3.02:1
and on-selection 5.59:1 over the fill. Rules:

1. Never paint `muted` on `selection`; selected meta and titles use `on_selection`.
2. Never derive selection from the accent. The accent marks command symbols, the focused strip
   frame and rare success status.
3. Palette mapping follows §12 of the port spec: `surface` → background, `bar.label` →
   foreground, `bar.muted` → muted, `palette.accent` → accent, `outline_variant` → divider,
   `selection_background` → selection, `selection_foreground` → on_selection, `error` → error.
   Guard on_selection to ≥ 4.5:1 by choosing black or white if needed.
4. If a palette's selection is below 3:1 from its surface, keep the palette and draw the 2 pt
   accent bar as the second selection cue.
5. The palette `alpha_byte` is validated but never painted: the window is opaque; only the window
   backing is transparent so the 12 pt corners and native shadow antialias.

No gradients, gradient text, glows, coloured shadows, blobs, neon borders or blur.

---

## 5. Type and copy

| Role | Size / line | Colour |
| --- | --- | --- |
| search | 18 / 21 | foreground; placeholder muted |
| row title | 16 / 19 | foreground; on_selection selected |
| row meta | 13 / 15 | muted; on_selection selected |
| footer / actions status | 13 / 15 | foreground labels; muted status |
| actions label | 14 / 16 | foreground; on_selection selected |
| keycaps | 11 / 13 | foreground, 1.5 pt muted outline |
| preview body | 13 / 17 | foreground |
| preview caption | 11 / 14 | muted |
| preview value | 18 / 24 | foreground |
| terminal / output | 12 / 16 | foreground |
| filmstrip name | 13 / 16 | theme foreground focused, muted distant |
| empty state | 13 / 17 | muted |

- Row kinds and footer labels are title case (`Application`, `Command`, `Actions`, `Preview`).
- Placeholders, statuses and empty states are lowercase or sentence case: `search apps`,
  `search files`, `search walls`, `search themes`, `search clipboard`, `run a command`,
  `Search actions`, `Searching…`, `No results`, `Loading preview…`.
- Counts are `1/42`, tabular, left-aligned. Never `42 results`, never a badge.
- No trailing period on labels/titles; no exclamation mark; no emoji labels; no uppercase tracking.
- Provider/action strings are never rewritten.

---

## 6. Components

| Component | Height | Key rules |
| --- | --- | --- |
| header | 50 | 1 pt bottom rule; field x12 y11 29 high; 18/21 Menlo; caret 1.5 × 24; no focus ring |
| row | 34 | radius 8; frame x8 w734; icon 25.5 at x12; title x43.5; no accent bar by default |
| running row | 34 | 12 pt ring at the leading edge of the title; 18 pt shift reserved; icon/meta stay |
| keycap | 18 | 1.5 stroke, radius 4, min width 18, inset 5, gap 4; `⌘K` 40, `Esc` 31 |
| actions overlay | auto | width 320, right 8, bottom footerTop−4, radius 10, 4 padding, max 7 rows, search band 34 |
| preview | 384 | width 280 at x750, 1 pt left divider, padding 12/16, body 13/17, caption 11/14, value 18/24 |
| metadata row | 31 | radius 6, alternating stripe (first striped), label 40% value 60% right, head-truncated |
| confirmation | auto | margin 8, padding 8, gap 4, radius 8, divider border, selection fill, body 13/17 on_selection |
| provider input | auto | margin 8, padding 12, gap 8, radius 8, divider border, field/options 34, options max 6 |
| output | 384 | head 24 at x12; terminal 336 high, margin 12, padding 12, radius 8, border, no fill, 12/16 |
| footer | 40 | 1 pt top rule, x12, count/status left, hint groups right (gap 16, label gap 8) |
| filmstrip | band | wallpapers 984×348 band 258 frames 320/190/142; themes 760×298 band 208 frames 248/146/110 |

- Footer hints are built from labels + outlined keycaps and fit from right to left; `Actions ⌘K`
  is always the last group. Clicking a hint runs the same handler as its keyboard path.
- Selected title and meta always use `on_selection`. Selected keycaps use `on_selection` for text
  and border on selection fill.
- The actions overlay's search band lives at its bottom (34 high, 1 pt top rule); typing filters
  with the fuzzy matcher. `No actions` is a single muted row when empty.
- The filmstrip keeps its 16 pt air above/below the focused frame; frames butt-join and shrink
  with distance. Focused border is `accent` 1 pt; distant is `divider` 1 pt; radii 8/6.

---

## 7. Motion

- Caret blink and the in-flight ring are the only loops. The ring is 12 pt, 1.5 stroke, 270° arc,
  0.9 s linear, muted; it lives at the leading edge of the row that launched the action.
- Filmstrip chase: time constant 0.07. Under Reduce Motion, snap to the selected frame.
- Selection, window resize, preview, and screen changes are instant: no tween, fade, slide,
  spring or open animation.
- Hover and press change colour only or nothing; no scale, lift, glow or movement.
- Reduce Motion: snap filmstrip and render a static three-quarter ring.
- Increase Contrast: muted text uses foreground and distant cards drop the panel wash. Layout
  never changes.

---

## 8. Theme packs

`Theme` has nine explicit roles (see `crates/launcher/src/ui/theme.rs`). The theme card filmstrip
keeps its own background, foreground and accent when focused; at distance it uses derived
`panel()` (or background under Increase Contrast). Palette swatches are never retinted. Every
light palette must be checked for selected-row, meta and keycap legibility using the same rules:
guarded `on_selection` and, if needed, the 2 pt accent bar. The palette's alpha byte is ignored.

---

## 9. Verify before handing over

```bash
node design/check.mjs
```

It loads `design.html` in Chromium and fails when:

- a caption's `width × height` differs from the rendered `.win`,
- a window width is not `750`, `1030`, `984` or `760`,
- the header is not 50, footer not 40, body not 384, row not 34,
- search field, error, footer left start not at 12; row not at 8; icon not at 12;
  title after an icon not at 43.5,
- selected rows carry an accent bar without the palette fallback,
- meta columns in a card do not share a start, or titles overlap them,
- keycaps are not 18 high with 1.5 stroke and a 4 pt gap, or `⌘K` is not 40 / `Esc` not 31,
- preview is not 280 wide at x750 with 16 padding, or metadata rows are not 31 high,
- actions overlay is not 320 wide, 8 from the right, 4 above the footer, or has more than 7 rows,
- a filmstrip focused frame does not sit 16 pt inside its band,
- a card is missing from, or sized differently in, the `states` inventory in
  `design-system.yaml`.

Then read a card at 100%: one selected row, no accent bar, no text under 11 px, one shared meta
column, warm cream on black, outlined keys.

---

## 10. Changing the system

1. Change `design.html` first; it is what people look at.
2. Change the same value in `design-system.yaml`.
3. Run `node design/check.mjs`.
4. Mirror it in the GPUI constants and `theme.rs` (and `keycaps.rs` / `row_meta.rs` / `symbols.rs`
   where applicable), then run `cargo fmt`, `cargo test --workspace` and
   `cargo clippy --workspace --all-targets -- -D warnings`.

If a state needs a value outside the grid, add the token to `design-system.yaml` and explain it
there; do not bury magic numbers in a single card or component.
