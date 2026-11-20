# Calculator, unit and currency conversions

This note records how other launchers handle inline calculations and conversions, the decisions
taken from that research, and the contract the shared-service calculator provider implements. The
provider exists so that math, everyday unit conversions and currency conversion are one keyboard
interaction rather than three commands, in both embedded and shared-service mode.

## What other launchers do

| Launcher | Math | Currency | Units | Notable behaviour |
| --- | --- | --- | --- | --- |
| Raycast | natural language, in root search | live, incl. crypto | yes, natural language | expression left / answer right, answers copy on Enter, `Swap Units` and `Refresh Currencies` actions, history |
| Alfred | built-in calculator, simple math only | official *Currency Converter* workflow, community *Calculate Anything* (deprecated) | official *Unit Converter* workflow | conversions are separate workflows, not built in |
| Spotlight | `956*23.94` | yes, network-backed | yes, incl. temperature | no explicit command; the answer appears inline in the result list |
| PowerToys Run | separate Calculator plugin behind `=` | not built in | separate Unit Converter plugin, UnitsNet, 13 categories, offline | one plugin per capability |
| ueli | mathjs, `55.3 - 22.912`, some units | separate extension, `{amount} {from} in/to {to}`, Enter copies | via mathjs | extensions are independent modules |
| Flow Launcher | plugin | *Currency Converter* plugin on the ECB daily feed, cached with a configurable maximum age | plugin | rates are cached to disk and refreshed on age |

Two shapes recur:

- **Natural-language calculator in root search.** Raycast and Spotlight both answer without a
  command and put the answer where a result row would be. PowerToys and Alfred instead require a
  prefix or a workflow.
- **Daily reference rates, cached on disk.** The ECB daily reference feed is the de-facto free
  source for launchers (Flow Launcher, Kvaesitso, and several Mac calculator apps); it needs no key
  and is published once per working day around 16:00 CET. Launchers cache it for hours, keep the
  last good copy when a refresh fails, and convert offline from that copy. Crypto and historical
  rates come from paid or different APIs and are out of scope here.

Yardsticks taken from that prior art:

1. One row, answer first. Title is the answer, the typed expression is the caption.
2. Copy is the primary action; nothing else about a conversion is worth a dialog.
3. Never make the user wait for the network mid-query: convert from the in-memory copy of the last
   good rates, and surface the rate date instead of a spinner.

## Decisions for maccer

### One provider, three interpretations

The existing embedded calculator already owns the `=` prefix and the `providers.calculator` config
table, so the conversions join it instead of creating a second, competing provider whose rows would
collide with it. The provider keeps:

- id `calculator`, name `Calculator`, kind `calculator`;
- prefix `=` (default), priority 90, one row per query;
- `[providers.calculator]` for enable/prefix/priority/limit as before.

One behaviour default changes: `default_search` becomes `true`, so a conversion answers in ordinary
search like Raycast and Spotlight do. The provider therefore never reports an error for input it
does not understand — it returns no rows — which is the requirement for any provider that
participates in mixed search.

### Parse order

Each interpretation needs its own shape, so the provider tries them in order and stops at the first
match. Everything is evaluated against the whole trimmed query; a query that is not a calculation
simply produces nothing.

1. **Currency**: `<amount> <currency> (in|to|as|->|→) <currency>`, where a currency is an ISO code
   (`usd`), a symbol (`$`, `€`, `£`, `¥`) or a name (`dollars`, `euros`). Needs a cached rate table.
2. **Unit**: `<amount> <unit> (in|to|as|->|→) <unit>`, both units in the same category. Separator
   candidates are tried right-to-left so `5 in to cm` reads inch → centimetre instead of splitting
   on `in`.
3. **Percentage**: `N% of M`, `M + N%`, `M - N%`.
4. **Math**: the remaining expressions, evaluated by the existing `meval` engine after normalising
   `× ÷ −`, thousands separators, and Unicode minus.

### Rates: cached, offline-first, refreshed lazily

`CurrencyRates` holds one immutable snapshot: `{date, fetched_at, rates to EUR}`.

- **Source.** `https://www.ecb.europa.eu/stats/eurofxref/eurofxref-daily.xml`, the daily reference
  rates. No key, no account, no per-user quota.
- **Cache.** `~/Library/Caches/maccer/currency-rates.json`, written atomically, bounded at 256 KiB
  when read back. It is a cache, never a source of truth: deleting it is always safe.
- **Refresh.** Triggered lazily from search, never in the search path: when the snapshot is older
  than `[currency].max_age_seconds` (default 12 hours), one background thread fetches, and
  concurrent searches join the existing attempt instead of starting another. A failed attempt backs
  off (5 minutes, doubling, capped at 6 hours) and keeps the last good table, so offline use keeps
  working and a broken network never turns into a query error.
- **Fetch transport.** `/usr/bin/curl` through the bounded subprocess helper, fixed arguments, 10 s
  deadline and 1 MiB cap: the same rule the theme catalog and `fd` already follow, and no TLS stack
  is added to the launcher for one request per day.
- **Freshness is presented, not enforced.** Rows carry the rate date in the subtitle and in details.
  A conversion is never refused for being stale, and nothing is invented when no table exists —
  currency queries return no row until a table has been cached.
- **Revision.** A successful refresh bumps the provider revision, so an open view re-searches and
  picks up new rates.

### Presentation, actions and details

- Row: `DomainData::Calculation { expression, result }` (already in the protocol, previously emitted
  only by fixtures), title `90.24 EUR`, subtitle `100 usd in eur · ECB 2026-11-12`.
- Glyph name `calculator`, fallback text `=`.
- Actions: `Copy Result` (primary, copies `90.24 EUR`) and `Copy Number` (copies `90.24`). Both
  close the frontend, exactly like the embedded calculator.
- Details: expression, result, kind, rate date, and the rate used. Read from the item payload the
  provider wrote, never recomputed from client text.
- Scope action: `Refresh Currency Rates`, published for the provider's own page, so a stale table
  can be refreshed on demand without waiting for the age threshold. It returns a `KeepOpen` message
  because the fetch is asynchronous.

### Frontend integration

Nothing in the frontend knows the word "calculator". A provider is integrated by being registered:

- `providers.list` publishes `{id, name, description, kind}`;
- an empty home query lists it as a navigable `menu` row, and naming it (`calculator`, `calc`)
  routes into its scope;
- its rows are ordinary `ResultItem`s, so title, subtitle, glyph fallback text, actions,
  confirmation/input fields, `ContentBlock` details and domain data all travel the same path as
  applications, themes and wallpapers;
- row labels come from the provider's own subtitle; `provider_label` only capitalises an id when a
  row has no subtitle at all.

The native web preview is the one capability that was gated on a provider id (`web`). It is now
driven by the item's `webLink` domain data plus the action being the row's primary action, so any
provider that publishes a validated `webLink` gets the same preview without a frontend change.

## Limits

- No crypto, stocks or historical rates; no time-zone, date or duration arithmetic.
- Unit tables are a curated everyday set (length, mass, temperature, volume, area, speed, time,
  data, energy, power, pressure, angle), not a general units library. US customary values are used
  for gallons, cups and teaspoons.
- Rates are daily reference rates, not a trading quote; ECB discourages transaction use.
- Alias localisation is English-only, and there is no natural-language date parsing.
