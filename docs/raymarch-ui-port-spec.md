# Raymarch → maccer UI port spec

| | |
| --- | --- |
| Status | Proposed, implementation-ready |
| Reference | [`SylvanFranklin/raymarch`](https://github.com/SylvanFranklin/raymarch) at `9237a850aaf26efc081e1548f099c4465d81b104` |
| Target | maccer at `e3739768743a504eeea0fff5010b583c69f84973` |
| Surface | Embedded GPUI and the GPUI frontend of the shared service |
| Not covered | Pill/QML, service protocol semantics, providers, Vault, transcription |
| Design authority | Raymarch source defaults at the pinned commit, then the target decisions in §4 |

This is a visual and interaction port, not a feature port. maccer keeps its providers, action
authority, confirmations, previews and keyboard model. The popup adopts Raymarch’s density,
palette, typography, row anatomy, icon treatment, keycaps and window placement.

The reference screenshot in Raymarch is `docs/screenshots/apps.png` (1500 × 948, i.e. 750 × 474
at 2×). It is useful for composition only: it was captured with a blue accent (`#4996EF`) and
slightly different greys than the current Raymarch defaults. The current source defaults are the
canonical starting point and are listed in §5.1.

---

## 1. What changes, in one table

| Property | maccer today | Raymarch target |
| --- | --- | --- |
| Window | 480 wide, centered, height `84 + rows × 44`, max 400 | 750 × 474 default, top edge 137 below the screen top, horizontal center |
| Rows | 44 pt, 6 visible | 34 pt, 11 visible |
| Header | 52 pt, 16 pt text | 50 pt, 18 pt text |
| Footer | 22 pt, left legend, right count | 40 pt, status/count left, outlined keycaps right |
| Font | SF Mono / generic monospace | Menlo 16, search 18 |
| Row title | 14 pt with an 11 pt subtitle below | 16 pt single line, right-side meta column |
| Selection | accent wash + 2 pt accent bar | solid opaque warm grey, no bar, 8 pt radius |
| Icons | 24 pt tile, text glyph fallback | 25.5 pt native app icon / raw SF Symbol, no tile |
| Actions | full-screen list | 320 pt overlay above the footer, up to 7 rows |
| Preview | 280 pt pane added to the window | same additive 280 pt pane, restyled (deviation D2) |
| Motion | caret, running arc, filmstrip chase | no selection/window tween; keep arc and chase |
| Palette | neutral grey | black + warm cream + sage + green |

The result should read as “Raymarch’s popup with maccer’s data”, not “Raymarch with different
providers bolted on”.

---

## 2. Scope and principles

### In scope

1. The shell: window geometry, placement, radius, border, header, body, footer.
2. Result rows: density, icon treatment, title, right meta, selection, running state.
3. The actions surface as a Raymarch-style overlay, including its search field.
4. Preview, output, confirmation and provider-input surfaces restyled with the same primitives.
5. Home/provider index and the two filmstrip modes.
6. Theme tokens, theme-pack mapping, accessibility, motion and the design gallery.
7. Tests and documentation that pin the above.

### Out of scope

- Raymarch’s extensions, Vault, transcription, coding-agent rows, aliases, per-item hotkey
  badges, per-row shortcut caps, symbol grid, liquid-glass eye and grid mode. These have no
  corresponding maccer state. Do not render empty controls for them.
- Raymarch’s 40%/60% list/detail split. See D2.
- Any provider, protocol or action-authority change. The right meta column is derived from
  existing `Item` data (see §7), not from a new provider contract.
- The Pill frontend. It can adopt the tokens later; this spec is about the GPUI surface.

### Port principles

1. **Grammar over feature parity.** Copy what makes Raymarch look like Raymarch: black field,
   warm text, dense rows, raw artwork, a right-hand descriptor column, outlined keys, no chrome.
2. **maccer semantics survive.** Confirmation, preview, scope actions, search authority and
   keyboard paths are unchanged.
3. **One density.** Do not mix 34 and 44 pt rows. If subtitles later prove essential, switch the
   whole list to a comfortable density in a separate decision.
4. **No dead affordances.** If maccer has no aliases, running-app state or per-item shortcut,
   leave the space empty rather than faking it.
5. **Tokens, not literals.** Every component reads from the theme and the constants in §6. No
   `#000000`, `#d3c6aa` or `px(34.)` inside a component.
6. **The reference is evidence, not a waiver.** Where the reference fails contrast or clarity,
   the port fixes it and records the deviation (§5.1 and §11).

---

## 3. Reference measurements

These values come from Raymarch’s source, not from eyeballing the screenshot.

### 3.1 Window and shell

| Item | Value | Source |
| --- | --- | --- |
| Window | 750 × 474 | `Config+DefaultTOML.swift` |
| Top edge | screen top + 137 | `Config+DefaultTOML.swift`, `LauncherPanel+Showing.swift` |
| Row height | 34 | `Config+DefaultTOML.swift` |
| Padding token | 8 | `Config+DefaultTOML.swift` |
| Font | Menlo 16 | `Config+DefaultTOML.swift` |
| Search font | 18 (`16 × 1.15`, rounded) | `LauncherPanel+Layout.swift` |
| Header height | 50 (`max(34, 29) + 8 × 2`) | `LauncherPanel+Layout.swift` |
| Field height | 29 intrinsic | measured with AppKit Menlo 18 |
| Footer height | 40 (`max(18, 15) + 11 × 2`) | `LauncherPanel+Layout.swift` |
| Body | 384 (`474 − 50 − 40`) | layout arithmetic |
| Visible rows | 11 (`floor(384 / 34)`) | `LauncherPanel+Results.swift` |
| Row stack | 374, with 10 pt of air above the footer | layout arithmetic |
| Corner radius | 12 | `Config+DefaultTOML.swift` |
| Border | 1 pt | `Config+DefaultTOML.swift` |
| Window shadow | native panel shadow, no custom glow | `LauncherPanel.swift` |

Menlo metrics used for the arithmetic: 16 pt line 19; 18 pt line 21; 12.8 pt line 15; 11.2 pt
line 13; 14.4 pt line 16.

### 3.2 Row and footer positions

Coordinates are relative to the 750 × 474 window, including its 1 pt border.

| Element | Position |
| --- | --- |
| Row frame | x 8, width 734, height 34, radius 8 |
| Icon frame | x 12, 25.5 × 25.5 (`34 × .75`) |
| Title frame, with icon | x 43.5 (icon end 37.5 + 6) |
| Title frame, text only | x 14 (visible ink ≈ 15) |
| Right meta column | right edge 734; ink ends at 732 (18 from the window edge) |
| Selection fill | x 8..742; no accent bar, no border |
| Footer text | x 12; right edge 738 (12 from the window edge) |
| Keycap height | 18; stroke 1.5; min width 18; gap 4; inner x inset 5; radius 4 |
| Actions overlay | width 320, right 8, bottom 4 above the footer, radius 10, padding 4 |
| Action row | 34 high, radius 6; label 14.4; keycaps end 20 from the window edge |

The right meta column is **start-aligned**, not right-aligned text. All labels with the same
column width begin at the same x and shorter labels leave air at the right. The column’s right
edge is fixed, so the reader sees a single column. The title is truncated before this column.

### 3.3 Reference states not carried over

- `DetailView` splits the panel 40% list / 60% detail. D2 keeps maccer’s additive preview instead.
- `PanelGridView` uses a 52 pt target cell. maccer has no grid; filmstrips are the only non-list
  body.
- Raymarch’s row can carry aliases, a shortcut, a badge and running-app accent. maccer has none
  of those data sources; the corresponding geometry is omitted, not reserved.

---

## 4. Target decisions

### D1 — Fixed 474 shell, 750 default, top-anchored

Use a fixed-height window for search, actions, output, confirmation and preview. The top edge
stays at `screen.top + 137` (clamped for short displays) and the window stays horizontally
centered. Do not shrink to the number of results and do not distribute the 10 pt of slack; rows
are top-aligned and the footer is bottom-anchored.

Why: this is Raymarch’s default `search.expanded = true` shape, and it prevents the popup from
jumping while typing. maccer’s current content-fitted height is the single biggest visual
difference after row density.

The existing `[launcher].width` override remains for compatibility: the default is 750, values
are clamped to 600–1200, and every horizontal formula uses the effective width `W`. The preview
is `W + 280`, so the default preview window is 1030. Height, row height, fonts and spacing are
not configurable in v1. If a local config pins the old 480, remove the override to get the
intended 750; widths below 600 are clamped.

The filmstrip keeps its own content height (§8.9). The inline web preview keeps its existing
560 pt exception. Every 750-based measurement in this spec is the default; substitute the
effective width `W` when the override is in use.

### D2 — Preview is an added 280 pt pane (deviation)

Raymarch shrinks the list to 40% and gives the detail 60% inside the same 750 pt width. maccer’s
preview is an additive file/image viewer; shrinking the list from 734 to 300 would regress both
browsing and title width.

Target: keep the list at 750 (or `W` if overridden), add 280 on the right, total width 1030 by
default. The pane keeps maccer’s 280 pt contract and adopts Raymarch’s divider, typography,
padding and metadata stripes. The window grows symmetrically about the screen center while its
top edge remains fixed.

This is the only intentional composition mismatch. It must be called out in review; do not
“fix” it back to 40/60 without also rethinking file previews.

### D3 — One-line rows with a right meta column

Rows are 34 pt and carry exactly one line of title. The existing subtitle is promoted into the
right meta column when it is the most useful descriptor; otherwise the provider’s kind is used.
The exact mapping is in §7.

Do not render the subtitle beneath the title. If a future provider needs a true second line,
change the whole list to a 44 pt comfortable density in a separate design change. Mixed row
heights break the 34 pt rhythm.

### D4 — Actions are an overlay, not a screen

Replace `Screen::Actions` visually with a 320 pt menu anchored 8 pt from the right edge and 4 pt
above the footer. The result list remains visible behind it. The menu supports up to seven rows
and a search field at its bottom. Keyboard and pointer paths still route through the same
authorized actions.

`Screen::Output` and the provider dialog remain separate surfaces; only their styling changes.

### D5 — Accessible selection variant

Raymarch’s `selection #4D4C43` on `#000000` is 2.43:1, below the 3:1 non-text contrast needed to
identify the selected row. Its dimmed meta at 2.66:1 is below 4.5:1 for normal text.

Target: keep the fill-only selection, but use `selection #5C5A4D` and `on_selection #F0E6CC`.
That gives 3.02:1 for the fill and 5.59:1 for selected text/meta. Selected meta always uses
`on_selection`, never `muted`. If exact `#4D4C43` is required for visual sign-off, restore a
2 pt accent bar as the second selection cue and use `foreground` for selected meta; do not ship a
fill-only 2.43:1 state with 2.66:1 meta.

### D6 — No eye, glass or grid in v1

The eye depends on Raymarch’s transcription/recording state, which maccer does not have. A
decorative pointer-following eye would be noise. Glass is off by default in Raymarch and would
require a second surface system. Grid mode has no maccer provider.

Keep the interior visually opaque; use a transparent window background only so the 12 pt corners
antialias (§6.1). Revisit the eye only if maccer gains a real listening/sending state.

### D7 — Native app icons, raw symbols

App icons are drawn at 25.5 pt with no tile, rounded mask or tint. Command-style items use SF
Symbols tinted with the theme’s symbol colour and no tile. A provider without a symbol falls
back to its existing text glyph, tinted and centered, not to the title’s first letter.

If GPUI cannot render an SF Symbol directly, add a native rasterizer in `macos/` that produces
straight-alpha BGRA at the requested size and colour, cached by `(name, size, colour)`. Do not
bundle a second icon set just for this port.

### D8 — Do not port affordances without data

No aliases, no per-row shortcut caps, no badge icon, no running-app accent, no agent status
colours. The `accent` still appears in command symbols, the focused filmstrip frame and rare
success status. maccer has no `RunningApps` state; do not guess it from app names.

---

## 5. Tokens

### 5.1 Colour

The default palette is the current Raymarch config:

| Role | Value | Use |
| --- | --- | --- |
| `background` | `#000000` | window, menu, body |
| `foreground` | `#D3C6AA` | titles, values, footer hints |
| `muted` | `#859289` | meta, placeholders, captions, secondary icons |
| `accent` | `#A7C080` | command symbols, focused strip border, success |
| `divider` | `#343F44` | window border, header/footer rules, menu border |
| `selection` | `#5C5A4D` | selected row, confirmation fill (accessible variant) |
| `on_selection` | `#F0E6CC` | title and meta on a selected row |
| `symbol` | `#A7C080` | SF Symbol tint; defaults to `accent` |
| `error` | `#E67E80` | inline error text |

Reference values that are changed on purpose: Raymarch’s `selection` is `#4D4C43`; the accessible
value above is used instead (D5). Reference `foreground`/`muted` differ by one or two RGB steps
in the old screenshot; use the config values.

Derived values:

| Name | Formula | Use |
| --- | --- | --- |
| `panel` | `mix(foreground 6%, background)` | distant theme filmstrip cards only |
| `text_selection` | `accent` at 35% alpha | selected text inside the search field |
| `metadata_stripe` | `selection` at 45% over `background` | alternating preview metadata rows |
| `keycap_border` | `muted` | 1.5 pt keycap outline |

Do not derive the row selection from the accent. Raymarch’s selected row is a neutral warm grey;
the accent is not a selection tint.

Contrast targets:

| Pair | Ratio | Requirement |
| --- | --- | --- |
| foreground / background | 12.43:1 | ≥ 4.5 |
| muted / background | 6.47:1 | ≥ 4.5 |
| accent / background | 10.49:1 | ≥ 4.5 for symbols/text |
| error / background | 7.66:1 | ≥ 4.5 |
| selection / background | 3.02:1 | ≥ 3 for the selected state |
| on_selection / selection | 5.59:1 | ≥ 4.5 |
| divider / background | 1.94:1 | decorative only; never the sole state cue |

`muted` must never be painted on `selection`: 2.14:1 on the target fill (2.66:1 on Raymarch’s
source fill). Anything on a selection fill uses `on_selection`. The accent is 3.47:1 on the
target selection fill, so do not use accent text there.

### 5.2 Typography

Family: **Menlo**. If unavailable, fall back to `monospace`; do not switch to a proportional
font. One weight: regular. No italic, no letter-spacing, no uppercase labels.

| Role | Size / line | Colour |
| --- | --- | --- |
| Search | 18 / 21 | foreground; placeholder muted |
| Row title | 16 / 19 | foreground; `on_selection` when selected |
| Row meta | 13 / 15 | muted; `on_selection` when selected |
| Footer, actions label | 13 / 15 | foreground for labels, muted for status |
| Keycaps | 11 / 13 | foreground, outlined in muted |
| Actions menu | 14 / 16 | foreground; `on_selection` selected |
| Preview body | 13 / 17 | foreground |
| Preview caption | 11 / 14 | muted |
| Preview value | 18 / 24 | foreground |
| Terminal / output | 12 / 16 | foreground |
| Filmstrip name | 13 / 16 | theme foreground or muted |
| Empty state | 13 / 17 | muted |

Source sub-point sizes were 12.8, 14.4 and 11.2; they are rounded to whole points for GPUI.
Do not go below 11 pt anywhere.

### 5.3 Geometry

| Token | Value |
| --- | --- |
| `WINDOW_W` | 750 |
| `WINDOW_H` | 474 |
| `WINDOW_TOP` | 137 |
| `WINDOW_RADIUS` | 12 |
| `BORDER` | 1 |
| `HEADER_H` | 50 |
| `FOOTER_H` | 40 |
| `ROW_H` | 34 |
| `ROW_RADIUS` | 8 |
| `ROW_X` | 8 |
| `ROW_W` | 734 |
| `ICON` | 25.5 |
| `ICON_X` | 12 |
| `TITLE_X` | 43.5 |
| `TEXT_ONLY_X` | 14 |
| `BODY_H` | 384 |
| `LIST_H` | 374 |
| `BODY_SLACK` | 10 |
| `PREVIEW_W` | 280 |
| `PREVIEW_WINDOW_W` | 1030 |
| `MENU_W` | 320 |
| `MENU_ROW_H` | 34 |
| `MENU_PAD` | 4 |
| `MENU_MAX_ROWS` | 7 |
| `KEYCAP_H` | 18 |
| `KEYCAP_STROKE` | 1.5 |
| `KEYCAP_MIN_W` | 18 |
| `KEYCAP_GAP` | 4 |
| `FILMSTRIP_CHROME` | 90 (`50 + 40`) |

The 10 pt body slack is deliberate: rows start at y 50, the 11th row ends at 424, and the footer
starts at 434. Do not center the rows in the body or add the slack between rows.

### 5.4 Motion

| Element | Motion |
| --- | --- |
| Caret | native blink, foreground, 1.5 × 24 |
| Running action | 12 pt ring, 1.5 stroke, 270° arc, 0.9 s linear, muted; at the title’s leading edge |
| Filmstrip | existing exponential chase, time constant 0.07; snap under Reduce Motion |
| Selection, window resize, preview | instant; no tween, fade, slide or spring |
| Hover/press | colour only, or nothing; no scale, lift or glow |

No window-open animation. No blur or backdrop. No infinite pulse except the caret and the
essential running spinner.

Under Reduce Motion, the filmstrip jumps to the selected frame and the spinner may become a
static three-quarter ring with no rotation. Hover must never move content.

---

## 6. Shell anatomy

```
750 × 474
┌──────────────────────────────────────────────────────────────┐
│  search apps                                                 │  50
├──────────────────────────────────────────────────────────────┤
│  [icon] Slack                                    Application │  34
│  [icon] Safari                                   Application │  34
│  ...                                                         │
│                                                              │
│                                                              │
├──────────────────────────────────────────────────────────────┤
│  1/42                                    Actions  [⌘] [K]      │  40
└──────────────────────────────────────────────────────────────┘
```

### 6.1 Window

- 750 × 474; 12 pt radius; 1 pt `divider`; `background` fill; native system shadow.
- Top edge at screen top + 137; horizontal center. On short screens clamp the top offset to
  `max(24, screenHeight − height − 24)`. Use the screen under the pointer.
- Keep the top edge fixed when the preview opens or the height class changes. Do not use
  `resize_centered`; implement an anchored move+resize helper.
- Root fills the window. Use `WindowBackgroundAppearance::Transparent` with a fully opaque root
  so the 12 pt corners and system shadow are antialiased. No desktop shows through the interior.
- No custom border glow, gradient, inner highlight or background image.

### 6.2 Header

- 50 pt high, 1 pt bottom rule, no separate bar fill.
- Search field frame: x 12, y 11, 29 high (10.5 pt optical center, rounded like the reference);
  width 726 (656 with the optional eye). The eye is out of scope.
- 18 pt Menlo, line 21, foreground; placeholder muted.
- Placeholder: lowercase, one phrase, no ellipsis unless the current scope genuinely needs one.
  Default `search apps`; scope examples in §9.
- Caret 1.5 × 24, foreground. Full IME/composition behaviour is unchanged from `SearchInput`.
- No focus ring, underline, box or accent line. The caret is the focus indicator.

### 6.3 Footer

- 40 pt high, 1 pt top rule, 12 pt left/right inset, vertically centered.
- Left cluster: `n/total` count in 13 pt tabular mono, then status after a 12 pt gap. If a status
  replaces the count, the count returns when the status clears. In subviews, `Esc` keycap +
  `Back` label leads, then status.
- Right cluster: action hints built from labels + outlined keycaps, right-aligned, ending at
  x 738. Groups are separated by 16; label-to-keycaps gap 8; keycap gap 4.
- `Actions` + `⌘K` is always the last group. Other hints fit from right to left in priority
  order and are dropped when they do not fit. Default list footer is intentionally sparse:
  count left, `Actions ⌘K` right. Do not restore the old `↵ Open · ⌘K Actions · Esc Close`
  sentence.
- Status: muted by default; `accent` for a positive transient status; `error` for failure.
  Truncate at half the window width before it reaches the right cluster.
- Clicking a hint runs the same action as its keyboard path.

### 6.4 Body

- Starts at y 50, ends at y 434; 384 high.
- Rows start at y 50, x 8, 734 wide, 34 high, no gap.
- The 10 pt slack sits between the last row and the footer. The footer stays anchored at bottom.
- When there are fewer than 11 results, do not stretch rows; leave the lower body empty.
- The body is where the preview pane is attached (D2) and where the actions overlay floats.

---

## 7. Result rows and meta

### 7.1 Row anatomy

```
x 8                                                              x 742
┌──────────────────────────────────────────────────────────────┐
│ 12   [25.5 icon]  43.5  Title…                  meta column  │ 34
└──────────────────────────────────────────────────────────────┘
```

- Row: 34 high, 8 radius, transparent normally, `selection` when selected. No accent bar, no
  border, no shadow, no gap between rows.
- Selected title and meta: `on_selection`. Unselected title: `foreground`; meta: `muted`.
- Icon: 25.5 square at x 12, vertically centered. Raw app artwork; no background tile, no
  clipping beyond the artwork’s own shape. Command symbols are tinted `symbol` and centered
  at 17.85 pt (0.7 × 25.5).
- If `show_icons` is false, remove the icon and set the title frame to x 14.
- If an app icon is still loading, keep the 25.5 slot empty so the title does not jump. If the
  icon is permanently unavailable, use a generic app symbol, not the title initial.
- Title: 16/19, one line, end ellipsis. It truncates before the meta column; do not shrink the
  font and do not wrap.
- Meta: 13/15, one line, muted/on-selection, start-aligned inside a shared column. Compute the
  column width over the visible rows; cap at 55% of the row width; end-ellipsis. A row without
  meta expands the title to the right; do not reserve an empty column.
- Right breathing room: 16 to the column edge, 18 to the meta ink. No per-row keycaps or alias
  boxes in v1.

### 7.2 What the meta column says

Use existing `Item.provider` and `Item.subtitle`; no core model change is required for v1.

| Provider | Meta | Notes |
| --- | --- | --- |
| `apps` | `Application` | `Item.subtitle` already says this |
| `files` | compact parent path, else `File`/`Folder` | replace the home prefix with `~`; head-truncate long paths |
| `calculator` | expression when ≤ 32 chars, else `Calculation` | expression is the useful descriptor |
| `clipboard` | `Pinned`, `Text`, `PNG Image`, `TIFF Image` | existing subtitle/label |
| `web` | `Web`, or engine name when known | keep short |
| `shell` | `Command` | — |
| `themes` | `Theme`, or the short variant subtitle | — |
| `wallpapers` | theme name, or `Wallpaper` | — |
| `menu` | none | home rows use icon + title only |
| unknown | provider display name | fall back, do not invent a count |

Meta is a descriptor, not a status. Do not put action names such as “Open” there; those belong
in the footer or action menu. Do not put a sentence there.

### 7.3 Running action

The row that launched an in-flight action carries a 12 pt spinner at the leading edge of its
title, not at the far right. Reserve 18 pt before the title so the row does not shift when the
spinner appears. The icon and meta stay in place. This borrows Raymarch’s working-ring position,
but uses maccer’s single action wait.

Do not add a spinner to every row, a panel-level loader, or a dimming scrim.

### 7.4 Home / provider index

Home is the one place where the meta column is omitted. Use the provider’s symbol at 25.5 and
the provider name at 16. No subtitle, no icon tile. Known symbols:

| Provider | SF Symbol |
| --- | --- |
| apps | `square.grid.2x2` |
| calculator | `plus.forwardslash.minus` |
| files | `folder` |
| clipboard | `doc.on.clipboard` |
| shell | `terminal` |
| web | `globe` |
| themes | `paintpalette` |
| wallpapers | `photo` |
| menu/unknown | `command` |

This deliberately supersedes the old “home rows are title-only” rule: the symbol gives the home
screen Raymarch’s colour and identity. If SF Symbols are not yet available, use the existing
glyph without a tile, tinted with `symbol`.

---

## 8. Components

### 8.1 Icon and symbol primitives

- App icons: existing native icon pipeline, target 25.5 pt; request `ceil(25.5 × scale)` pixels.
- SF Symbols: native rasterizer at 17.85 pt regular, palette-tinted `symbol`; straight-alpha
  BGRA; bounded cache keyed by `(name, size, colour)`; clear on backing-scale or theme change.
- Text glyph fallback: 19 pt (0.75 × 25.5) at `symbol`, centered; never a background tile.
- Missing app icon: generic `app` symbol; no title initial.
- Do not recolor app artwork. Do not add a rounded-rectangle mask to app icons; macOS artwork
  already includes its plate.

Current providers publish text glyphs (`›`, `=`, `↗`, `▸`, `▤`, `↻`), not SF Symbol names. Resolve
an icon in this order:

1. an application bundle or file path → the native icon;
2. a glyph with a specific mapping: `▸` → `folder`, `▤` → `doc`, `=` → `plus.forwardslash.minus`,
   `↗` → `arrow.up.right`, `↻` → `arrow.clockwise`, `›` → `terminal` for shell;
3. a provider-specific fallback from the home table (`clipboard`, `themes`, `wallpapers`, the
   provider menu, etc.);
4. the existing text glyph, tinted `symbol` and centered.

Do not add a new icon field to `Item` for this; the mapping is a frontend concern.

### 8.2 Keycaps

Reusable component for the footer and actions menu:

- height 18; 1.5 stroke; radius 4; border `muted`; text `foreground`; 11 pt Menlo.
- minimum width 18; horizontal inset 5; key gap 4.
- widths measured per glyph; `⌘`/`K` are 18 each, `Esc` is 31, `⌘K` total 40.
- labels are visual only. Expose an accessibility label such as “Command K”.
- Order modifiers `⌃⌥⇧⌘` before the key, matching Raymarch (`⇧⌘P`, not `⌘⇧P`).
- Keycap labels are not buttons by themselves; the containing hint is the click target.

### 8.3 Actions overlay

- Width `min(320, windowWidth − 16)`; right 8; bottom `footerTop − 4`; radius 10; 1 pt
  `divider`; `background`; no shadow, no scrim.
- Padding 4 top/bottom. Up to 7 rows. Row 34; radius 6; row frame x +4, width 312; label
  14/16 at x +12; keycaps end at menu x +308 (12 from the menu’s right edge). Selected row
  `selection`; selected label/keycaps `on_selection`; unselected `foreground`.
- `No actions` is a single muted row only when a search filtered everything out or the item has
  no actions. Do not add a heading.
- If more than seven entries exist, keep the menu at seven rows and move the visible window with
  the selection. Do not grow the menu or hide the overflow without a way to reach it; the search
  band is the fallback.
- Search band at the bottom (on by default, no v1 setting): 34 high, 1 pt top rule, field x +10,
  width 300, 14/16, placeholder `Search actions`. Typing filters the entries with the existing
  fuzzy matcher. The main search caret stops blinking while this field owns focus.
- Close on `Esc`, `⌘K` or a click outside. Arrow keys wrap within the visible actions. `Return`
  runs. The list behind stays visible and unchanged.
- The overlay sits above the preview if one is open. It may cover part of the preview; that is
  acceptable. Do not shrink the preview to make room.
- Scope actions (provider commands with no row) appear after the row’s own actions, in provider
  order. They are authorized exactly as today.

### 8.4 Preview pane

- Added 280 pt pane, 1 pt left divider at x 750; total window 1030. The list keeps its 734 pt
  row width. Top edge fixed; grow/shrink horizontally about the screen centre. The pane spans
  the body only (y 50..434); the header and footer remain full-width.
- Content: x 16, y 12; width 248; 13/17 body. 1 pt divider at the left edge only. No card,
  header bar, shadow or background fill.
- Captions 11/14 muted. Values 18/24. Metadata rows 31 high with `metadata_stripe` on
  alternating rows (first row striped), radius 6; label 40%, value 60% right-aligned, both 13.
  Long values truncate at the head.
- Text preview: `foreground`; preserve line wrapping; 64 KiB cap note 11 muted. Images fit
  within the pane, preserve aspect, and never enlarge past the pane. PDF thumbnails behave as
  images.
- Loading appears only after 150 ms: `Loading preview…`, 13 muted. Unavailable: 13 muted.
- Preview scroll uses the existing scroll handle; no custom scrollbar.
- `⌘⇧P` toggles the pane. The indicator in the footer is `Preview` + `⇧⌘P` when it fits.
- Do not show an application-details preview; maccer already excludes apps. Do not add the
  Raymarch “Information” heading if the provider did not publish metadata.

### 8.5 Confirmation and provider input

These remain inline blocks above the list, not sheets. They share the fixed 474 height; the
visible result count shrinks but the window does not resize.

Confirmation:

- Margin 8, full content width 734, padding 8, gap 4, radius 8, 1 pt `divider`, `selection`
  fill. Body text 13/17 `on_selection` (never muted on selection). Max height 128 with scroll.
- Action line 13/15: action title flexes, then `↵ Apply` and `Esc Cancel` as small keycap +
  label groups. The whole group is clickable and routes through the existing confirm path.
- This block must not look like a selected row: it has a border and is inset above the list.

Provider input:

- Surface fill, 1 pt `divider`, radius 8, margin 8 top/8 sides, padding 12, gap 8.
- Title 16/19 foreground; label 13/15 muted; field 34 high, 1 pt border, radius 6, 16/19.
- Selectable options: 34 high rows, radius 6; selected `selection` + `on_selection`; others
  `foreground`; at most six visible, then `N more…` 11 muted.
- Footer line 13/15 with `↵ <submit label>` and `Esc Cancel` keycaps. Every string comes from
  the provider; do not rewrite it.
- While this block is open, it owns focus and arrows; results and actions beneath are inert.

### 8.6 Output

- Same 750 × 474 shell and header. `Output` head 24 high at x 12, 13 muted; body fills the
  remaining 336 (384 − 24 − 24), margin 12, 1 pt border, radius 8, padding 12, no fill.
- Terminal text 12/16, foreground, monospace, wraps, scrolls. `⌘C` copies; `Esc` goes back.
- Footer: `Esc Back` left, `Copy` + `⌘C` right. No count.
- Window does not resize to output length.

### 8.7 Filmstrip

The filmstrip is maccer’s non-Raymarch body, so it keeps its frame ladder and chase but adopts
the new chrome:

| Variant | Window | Band | Frames |
| --- | --- | --- | --- |
| Wallpapers | 984 × 348 | 258 | 320×226, 190×160, 142×120 |
| Themes | 760 × 298 | 208 | 248×176, 146×124, 110×92 |

- Header 50, footer 40; the rest is the existing 16 pt air above/below the band, butt-joined
  frames, distance dimming, palette dots and live dot.
- Focused frame border `accent` 1 pt; distant border `divider` 1 pt; radii 8/6.
- Header placeholder: `search walls` or `search themes`; query still filters.
- Footer: count left; hints right in priority order, e.g. `←→ Browse`, `↵ Set` / `↵ Apply`,
  `Actions ⌘K`. Drop lower-priority hints rather than wrapping.
- Keep the 0.07 chase. Under Reduce Motion, snap.
- The theme card itself keeps its own surface, foreground and accent when focused; at distance
  it uses the derived `panel`. Do not retint palette swatches.

### 8.8 Empty, searching and error states

- Body is always 384 high. Center `Searching…`, `No results` or the inline error in the body
  at 13 muted. No icon, no illustration, no button.
- Inline error: 24 high at y 50, x 12, 12/16 `error`, end-truncated. Rows start below it. Do not
  shift the footer.
- A running action does not replace the empty state; the row carries the wait.
- Error text is a real message, not a slug. Provider errors remain visible until the next query
  or dismissal.

---

## 9. Copy and state inventory

### Copy rules

- Row titles and kind/meta labels: title case for kinds (`Application`, `Command`, `Theme`);
  real names keep their own casing.
- Placeholders, statuses and empty states: lowercase or sentence case; no trailing period; no
  exclamation mark; no “results” count badge.
- Counts: `1/42`, tabular, left footer. Never “42 results”.
- Footer labels: title case (`Actions`, `Browse`, `Set`, `Apply`, `Copy`, `Back`, `Preview`).
- Action names in the overlay come from the provider/action, not from the UI; do not rewrite
  them.
- No uppercase tracking, no “smart” marketing words, no emoji labels.

### Placeholders

| State | Placeholder |
| --- | --- |
| Root | `search apps` |
| Files | `search files` |
| Clipboard | `search clipboard` |
| Themes | `search themes` |
| Wallpapers | `search walls` |
| Shell | `run a command` |
| Actions overlay | `Search actions` |
| Provider input | provider’s `label`, lowercased only if it reads naturally |

### State matrix

| State | Window | Body |
| --- | --- | --- |
| Search, results | 750 × 474 | 11 rows |
| Search, home | 750 × 474 | 11 provider rows, symbol + title |
| Searching | 750 × 474 | centered `Searching…` |
| No results | 750 × 474 | centered `No results` |
| Inline error | 750 × 474 | 24 pt error bar + rows |
| Preview | 1030 × 474 | 750 list + 280 pane |
| Actions overlay | 750 or 1030 × 474 | results + 320 menu |
| Confirmation | 750 or 1030 × 474 | block + fewer rows |
| Provider input | 750 or 1030 × 474 | block + fewer rows |
| Output | 750 × 474 | head + 336 terminal |
| Wallpaper strip | 984 × 348 | band 258 |
| Theme strip | 760 × 298 | band 208 |
| Inline web preview | 750 × 560 | existing native preview (height exception) |

There is no 120/128/172/216 etc. content height anymore. If a state needs a different body,
it is an overlay or a fixed exception, not a window resize.

---

## 10. Interaction and motion

Preserve maccer’s keyboard model:

- Arrows / Ctrl-N / Ctrl-P move; Return runs; Cmd-K opens actions; Tab picks the next action;
  Cmd-P or `;` opens the provider picker; Esc goes back, clears or hides; Cmd-Shift-P toggles
  preview; Cmd-C copies output.
- Single click selects a row; double click opens it. This is a deliberate maccer behaviour
  difference from Raymarch’s single-click launch.
- Actions overlay: Cmd-K toggles; arrows wrap; Return runs; Esc closes; typing filters the menu
  when its search field is focused; click outside closes.
- Clicking footer hints, confirmation actions and menu rows follows the same handlers as the
  keyboard paths. Never fork action authority for the pointer.
- Hover does nothing beyond the pointer shape; no hover fill, scale, lift or glow.
- Window geometry is instant. No content animation when switching query, provider or screen.
- Running spinner starts with the in-flight action and stops when the row no longer owns it.
- Filmstrip chase is the only positional animation; keep 0.07 and snap under Reduce Motion.

---

## 11. Accessibility

1. Selection: fill-only is allowed only with the D5 contrast values. If product insists on
   `#4D4C43`, restore a 2 pt accent bar and use `foreground` for selected meta.
2. Never paint `muted` on `selection`; use `on_selection`.
3. Keycap outline is decorative; the key’s accessible label is the full key name.
4. Rows expose title + meta as the accessibility label; selected state is `.selected`.
5. Minimum text size is 11 pt. Search is 18, rows 16, so the primary reading path is large
   enough.
6. Respect Reduce Motion for the filmstrip. The caret and running spinner are the only loops.
7. Respect Increase Contrast: if the user enables it, use `foreground` for all muted text and
   remove the `panel` fill distinction. Do not change layout.
8. Focus is always visible through the caret; do not add a focus ring that fights the borderless
   design. The actions overlay’s search field gets its own caret.
9. Hit targets: row 34 high (≥ 24), keycap hint groups at least 18 high; pad clickable groups
   to 24 where they sit in the footer.
10. Check all theme packs with a light surface: selected fill, on-selection and muted must be
    re-evaluated per palette, not inherited from the dark default.

---

## 12. Theme packs

Extend `Theme` (currently five roles) to:

```rust
pub(crate) struct Theme {
    pub background: Hsla,
    pub foreground: Hsla,
    pub muted: Hsla,
    pub accent: Hsla,
    pub divider: Hsla,
    pub selection: Hsla,       // opaque
    pub on_selection: Hsla,    // opaque
    pub symbol: Hsla,
    pub error: Hsla,
}
```

Derived helpers: `panel()`, `text_selection()`, `metadata_stripe()`. Remove the old
`selection_fill()` 14% mix and the old `panel_fill()` accent wash; `selection` is now explicit.
Keep `selection` opaque because the interior is opaque and rows composite over it.

Map a validated mac-themer palette as follows:

| Target | Palette source | Fallback |
| --- | --- | --- |
| `background` | `tokens.surface` | default black |
| `foreground` | `bar.label` | `tokens.on_surface` |
| `muted` | `bar.muted` | `tokens.muted` |
| `accent` | `palette.accent` | `border.active` |
| `divider` | `tokens.outline_variant` | default border |
| `selection` | `palette.selection_background` | mix accent into surface |
| `on_selection` | `palette.selection_foreground` | best of foreground/background |
| `symbol` | `accent` | accent |
| `error` | `tokens.error` | `bar.red` |

If the chosen `on_selection` has < 4.5:1 against the chosen selection, replace it with black or
white, whichever has more contrast. If the palette’s selection is < 3:1 from its surface, keep
the palette but draw the 2 pt accent bar for that theme (the D5 fallback). A broken theme must
never make the selected row invisible.

The theme card filmstrip keeps its own `background`, `foreground`, `accent` and swatches. Only
the distant card background uses the derived `panel`. Every light theme pack must be checked
with the same selected-row and keycap rules.

Update `theme.rs` tests: replace the old 14% mix and five-role fallback assertions with tests for
the explicit selection, on-selection contrast and palette mapping. Keep the assertion that a
palette’s alpha byte is ignored.

---

## 13. Implementation plan

### Phase 0 — Freeze the target

- Land this spec and get sign-off on D2 (preview expansion), D3 (single-line rows) and D5
  (selection variant). Everything else is mechanical.
- Add the new values to `design/design-system.yaml` in the same change that starts Phase 1.

### Phase 1 — Tokens and primitives

- Expand `ui/theme.rs` and its palette mapping; update tests.
- Add `ui/keycaps.rs`: measure, render, cache, accessible labels.
- Add `macos/symbols.rs`: SF Symbol → BGRA at size/colour with a bounded cache.
- Add `ui/row_meta.rs` (or private helpers in `launcher.rs`) for the policy in §7.2.
- Keep the old UI compiling; do not mix old and new selection tokens.

### Phase 2 — The shell

- Constants: `WINDOW_W`, `WINDOW_H`, `HEADER_H`, `FOOTER_H`, `ROW_H`, `ICON`, etc.
- Replace `Bounds::centered` / `resize_centered` with a top-anchored placement helper.
- Header: 50 pt, 18 pt Menlo, x 12 field, placeholder.
- Footer: 40 pt, count/status left, keycaps + Actions right.
- Rows: 34 pt, raw icons, shared meta column, selection fill, no accent bar.
- `MAX_VISIBLE_RESULTS` 6 → 11.
- Keep actions as the old screen temporarily, but render it in the new shell so there is no
  intermediate visual hybrid.
- Update `design.html`, `DESIGN.md`, `design-system.yaml`, `check.mjs`, README at the end of this
  phase, not before.

### Phase 3 — Secondary surfaces

- Actions overlay (320, 7 rows, search band, focus).
- Preview pane (1030 window, 280 additive, metadata stripes, loading).
- Confirmation/input blocks (fixed height, inline).
- Output (336 terminal).
- Inline web preview height remains 560; verify the top edge and centering.

### Phase 4 — Filmstrip and home

- Recompute strip heights to 348/298 with 50/40 chrome.
- Provider symbols on home.
- Footer hint priority and fitting.

### Phase 5 — Hardening

- Accessibility pass, light-theme pack pass, Reduce Motion pass.
- Update all stale tests and docs. Remove old constants and dead helpers.
- Capture 1× and 2× screenshots for review.

### File map

| File | Work |
| --- | --- |
| `crates/launcher/src/ui/theme.rs` | new roles, palette mapping, derived helpers |
| `crates/launcher/src/ui/launcher.rs` | constants, geometry, header/footer, rows, actions, preview, output, tests |
| `crates/launcher/src/ui/search_input.rs` | 18/21 search, 24 caret, 29 field, placeholder |
| `crates/launcher/src/ui/state.rs` | `MAX_VISIBLE_RESULTS = 11` |
| `crates/launcher/src/ui/service_preview.rs` | 13/17 body, captions, metadata stripes |
| `crates/launcher/src/ui/keycaps.rs` | new component |
| `crates/launcher/src/macos/symbols.rs` | new native symbol rasterizer/cache |
| `design/DESIGN.md` | replace, not append, the old rules |
| `design/design-system.yaml` | new tokens, states, positions, signatures |
| `design.html` | rebuild the gallery at 750/1030/984/760 |
| `design/check.mjs` | new gutters, widths, heights, row/bar/footer checks |
| `README.md` | dimensions, density, screenshots, design references |
| `config/config.example.toml` | comment/default width if the default changes |

Do not change `Item` or the service protocol for the meta column in v1. The provider id and
subtitle already contain the needed data. A future `Item.kind` is allowed if other providers
need richer descriptors, but it is not a prerequisite.

---

## 14. Test plan and acceptance

### Automated

- Unit tests for the geometry: 750 × 474, header 50, footer 40, body 384, 11 rows, row 34,
  icon 25.5, top anchor.
- Placement test: showing/hiding preview changes width 750 ↔ 1030 but keeps centre x and top y;
  output/confirmation never change height.
- Row layout test: icon x 12, title x 43.5, meta column shared start, title truncates before it,
  selected row has no accent bar.
- Keycap test: 18 high, min 18, `⌘K` 40, `Esc` 31, correct gaps and accessible labels.
- Actions overlay test: width 320, right 8, bottom 4 above footer, max 7 rows, search filters,
  Escape returns.
- Preview test: pane 280, divider at 750, list remains 734, loading delay 150 ms, metadata
  stripes.
- Filmstrip test: 984 × 348 and 760 × 298; focused border accent; 16 pt air; chase still bounded.
- Theme tests: explicit selection/on-selection, contrast guard, light palette fallback.
- `node design/check.mjs`: every card caption matches, header/search/icon/title/footer positions,
  widths 750/1030/984/760, bar 50, footer 40, row 34, preview 280.

### Existing tests that will fail and must be updated

These currently pin the old shell (search `480`, `ROW_HEIGHT`, `52.`, `22.`, `960`, `680`,
`334`, `284`):

- the preview/centering test that expects 680/960 and whole-window centre;
- the filmstrip tests that expect heights 334/284 and widths 984/760;
- the hidden-launcher/empty-state tests expecting 480 × 120/372;
- the actions test expecting the panel to start at 52;
- the design checker’s `480/760/984`, 16 gutter, 50 title, 52 bar, 22 footer, 44 row constants;
- README and design docs that describe “six visible rows”, “480”, “44pt”, “A row is 44pt tall”.

### Manual acceptance

1. On a 1440 × 900 display at 2×, the popup is 750 × 474 with its top at screen top + 137,
   horizontally centred. Preview opens to 1030 while the top stays fixed.
2. At 100%, a screenshot reads as Raymarch: black field, warm cream text, raw colourful app
   icons, green command symbols, a single shared meta column, outlined keycaps, no accent bar,
   no card, no glow.
3. Eleven rows fit; the 10 pt slack is above the footer. Fewer results do not resize the window.
4. Selected row is obvious without the accent bar and its meta is readable (D5 ratios).
5. Actions overlay: Cmd-K opens at 320 wide in the bottom-right, list remains visible, typing
   filters, Return runs, Escape closes.
6. Preview: 280 pane, 16 gutter, 13/17 text; text/image/PDF/loading/unavailable all behave.
7. Confirmation and provider input remain modal, readable and inside 474.
8. Filmstrip: 984 × 348 / 760 × 298, 16 air above/below, palette cards unchanged, chase smooth.
9. Light theme pack: selection, meta, keycaps and divider remain legible.
10. Reduce Motion: no chase; spinner does not pulse content.
11. IME, dead keys, selection, copy/paste, drag, double-click and keyboard paths unchanged.
12. `cargo fmt`, `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`
    and `node design/check.mjs` pass.

---

## 15. Risks and mitigations

| Risk | Mitigation |
| --- | --- |
| Single-line rows lose subtitle context | Meta policy promotes the most useful descriptor; preview holds detail. If review rejects, switch all rows to 44 in a separate change. |
| 300 pt list if D2 is overridden | Do not silently adopt 40/60; it breaks title width. Re-open D2 with screenshots. |
| Fixed 474 feels empty with one result | It is the reference’s expanded default. If undesirable, add an explicit compact mode later; do not shrink per state. |
| SF Symbol bridge is platform work | Keep text-glyph fallback; symbols are not a blocker for geometry. Cache and clear on scale/theme changes. |
| Selection contrast deviates from source | Document as D5. Exact source color requires the 2 pt bar. |
| Theme packs produce bad on-selection contrast | Derive/guard on-selection; test every fixture palette, including light. |
| Transparent window corners regress | Root stays opaque; if the platform misbehaves, fall back to Opaque and accept square backing, never blur. |
| Existing tests and docs drift | Update the design gallery and check script in the same PR as the constants; delete old rules instead of layering. |
| Actions overlay focus/IME complexity | Reuse the existing second `SearchInput` pattern; test composition and Escape/back paths. |
| Pill is left visually behind | Explicitly out of scope; share tokens later if the QML frontend is updated. |

---

## Appendix A — Arithmetic

```
header      = max(34, 29) + 8 × 2        = 50
footer      = max(18, 15) + 11 × 2       = 40
body        = 474 − 50 − 40              = 384
capacity    = floor(384 / 34)             = 11
row stack   = 11 × 34                     = 374
slack       = 384 − 374                   = 10
icon        = 34 × .75                    = 25.5
icon x      = 8 + 8/2                     = 12
title x     = 8 + 8/2 + 25.5 + 6          = 43.5
text-only x = 8 + 8/2 + 2                 = 14
meta right  = 750 − 8 − 8                 = 734
footer x    = 12
footer right= 750 − 12                    = 738
preview w   = 750 + 280                   = 1030
film wall   = 226 + 16 × 2 + 50 + 40      = 348
film theme  = 176 + 16 × 2 + 50 + 40      = 298
```

`title x` includes the 2 pt bearing the reference adds before drawing the CTLine. The visible ink
starts around 45.5; the frame is 43.5. Do not move the title to 47.5.

## Appendix B — Source map

Raymarch:

- `Sources/RaymarchCore/Config+DefaultTOML.swift` — default appearance, size, colors, keybinds.
- `Sources/Raymarch/LauncherPanel+Layout.swift` — header, footer, field, glass, menu base.
- `Sources/Raymarch/LauncherPanel+Results.swift` — row placement, capacity, list width, detail.
- `Sources/Raymarch/RowView.swift` — row layout, icon, baselines, selection, ring.
- `Sources/Raymarch/Keycaps.swift` — keycap measurements, stroke, drawing.
- `Sources/Raymarch/LauncherPanel+Actions.swift` — footer and actions menu geometry.
- `Sources/Raymarch/LauncherPanel+Showing.swift` — top placement and presentation.
- `Sources/Raymarch/DetailView.swift` — 40% detail pane, metadata table, terminal.
- `Sources/Raymarch/PanelItem.swift` — item kinds and panel modes.
- `Sources/Raymarch/PanelGridView.swift` — grid metrics (not ported).
- `docs/screenshots/apps.png` — composition evidence only.

maccer:

- `crates/launcher/src/ui/launcher.rs` — current shell, rows, preview, actions, tests.
- `crates/launcher/src/ui/theme.rs` — current five roles and palette mapping.
- `crates/launcher/src/ui/search_input.rs` — 16 pt search and caret.
- `crates/launcher/src/ui/state.rs` — six visible results.
- `crates/launcher/src/ui/service_preview.rs` — preview blocks.
- `design/DESIGN.md`, `design/design-system.yaml`, `design.html`, `design/check.mjs` — current
  design authority and gallery.
- `README.md` — current dimensions and behaviour claims.
