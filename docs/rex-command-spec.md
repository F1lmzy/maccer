# Rex command integration spec

| | |
| --- | --- |
| Status | Reference spec, implementation-ready |
| Reference | [`SylvanFranklin/raymarch`](https://github.com/SylvanFranklin/raymarch) at `1dca69f25bf5915a1b1acf441a4402a2c69d43d6` |
| Target | maccer at `e3739768743a504eeea0fff5010b583c69f84973` |
| Rex CLI observed on reference host | `/Applications/Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex`, `rex_version` 1.0.1, `api_revision` 31 |
| Surface | Raymarch's Rex extension, the shared `AgentList`/`AgentRows` model, and the self-modify watcher that depends on it |
| Not covered | Herdr's own extension behavior except where it shares `AgentList`; Raymarch window chrome; Vault; transcription |

This document specifies the `rex` command-line contract Raymarch consumes, the pure parsing
rules applied to its JSON, the extension lifecycle and polling model, what every row and key
does, and the self-modify integration that starts agents through `rex new`. It is a
reimplementation contract: everything in §§3–14 is behavior of the reference at the pinned
commit, and §16 lists the decisions still open for maccer.

The "`rex` command" is not part of the Raymarch repository. Raymarch shells out to the Rex
CLI shipped inside `Rex.app` (bundle id `com.superlogical.rex`) or found on `PATH`, talking to
the Rex server's control API over its local socket. Raymarch owns no Rex client library; every
interaction is a subprocess call whose argv is assembled by a Lua plugin and whose stdout JSON is
parsed in Swift (or, for the small parsers, in Lua and decoded into Swift structs).

---

## 1. Overview

Rex is a terminal multiplexer with a headless server. Terminal panes can report status (for
example "working", "blocked", "idle", "done") through escape sequences, which the server stores
per terminal as `program_status` records (`state`, `app`, `effective_app`, `msg`, `updated_at`,
`owner`). Raymarch turns that into a launcher feature:

1. List every terminal in every Rex session.
2. For each terminal, read its reported program status, its foreground process (`cwd`, `pid`,
   `name`), and its terminal title.
3. Keep terminals that report a status, or whose foreground program is in the configured
   `agents` name list (those get state `running`).
4. Show them as rows — at the top of the root search by default, or behind a `rex:agents`
   command panel — sorted blocked first, then working/running, then done, then the rest.
5. Enter opens a prompt over the agent's live terminal text; typing a message and pressing
   Enter sends it into the pane with `rex send` followed by `rex send-key enter`. With nothing
   typed, Enter (or ⌘↩ anywhere) brings Rex forward on the pane.
6. ⌘W closes the pane. A self-modify agent started by `ai:self_modify` is created with
   `rex new … --json`, tracked by pane ID from the moment it is requested (before Rex reports
   it), followed to completion, and announced with a notification.

The launcher never starts the server for reads or control (`--autostart=false --timeout 3s` on
every call). Only `rex new` for a self-modify agent allows autostart, and the Rex app's own
client is only used for tab mute and session select.

---

## 2. Reference file map

| Path (Raymarch) | Role |
| --- | --- |
| `Sources/Raymarch/RexExtension.swift` | `LauncherExtension` implementation: settings, `AgentList.Source`, CLI discovery, every Rex subprocess call, output reading, mute/show/close |
| `plugins/rex/agents.lua` | All argv construction (`list`, `view`, `method`, `clients`, `send`, `enter`, `close`, `focus`, `mute`, `select`) and JSON interpretation (`sessions`, `terminals`, `created`, `agent`, `rank`, `client`) |
| `Sources/RaymarchCore/RexAgents.swift` | Typed bridge to the Lua plugin: `Terminal`, `Agent`, `agent(in:status:process:known:title:)`, `terminal(new:label:)`, `starting(app:task:cwd:in:id:)`, `rank(_:)` |
| `Sources/RaymarchCore/AgentTitle.swift` | Terminal-title cleaning and folder shortening |
| `Sources/RaymarchCore/ClaudeSessions.swift` | Fallback title from `~/.claude` transcripts when a Claude terminal's title is unusable |
| `Sources/Raymarch/AgentRows.swift` | Shared `AgentList<Agent>` (polling, root/list/prompt modes, output watch) and `AgentRows` row anatomy/colors/symbols; also used by `HerdrExtension` |
| `Sources/Raymarch/HarnessLogo.swift` | Harness name → Simple Icons logo image, dark/light fill |
| `Sources/Raymarch/SelfModifyWatch.swift` | Pending agents, run tracking, notifications for self-modify starts; calls back into the rex extension for reading agents |
| `Sources/RaymarchCore/SelfModifyRuns.swift` | Codable run state machine (by pane) and notification text |
| `Sources/Raymarch/RaymarchExtension.swift` (Self modify, lines ~170–230) | Starts `rex new` for `ai:self_modify`, mutes the tab, closes panes/sessions |
| `Sources/Raymarch/Subprocess.swift` | Subprocess runner used for every `rex` call |
| `Sources/RaymarchCore/LuaPlugin.swift` | Bundled Lua module host; `rex:agents` is a trusted module, fresh VM per call, JSON-style value bridge |
| `Sources/RaymarchCore/Config+DefaultTOML.swift` | `[extensions.rex]`, `[extensions.raymarch]` self-modify, `[search]` agent settings, `[keybinds]`, `[appearance]` agent colors, `[commands.symbols]["rex:agents"]` |
| `Sources/Raymarch/Extension.swift` | `LauncherExtension` and `ExtensionHost` contracts, `AgentList.Source` lives in `AgentRows.swift` |
| `Tests/RaymarchCoreTests/RexAgentsTests.swift` | Reference parser tests |
| `Sources/RaymarchCore/ExtensionSettings.swift` | Typed setting reads that throw on missing/mistyped keys |
| `Sources/Raymarch/AppDelegate.swift`, `AppDelegate+Catalog.swift`, `AppDelegate+Extensions.swift` | `toggle_agents` handler, root ordering of `lead`/`found`/`trail`/`last`, `search.agents_last`/`agent_folder` wiring |

---

## 3. The `rex` command: discovery and invocation

### 3.1 CLI resolution (`RexExtension.findCLI`)

1. If `extensions.rex.cli` (or `extensions.raymarch.self_modify_rex`) is non-empty, it is the
   only candidate: return it if `FileManager.default.isExecutableFile(atPath:)`, else `nil`.
   There is **no fallback** when an explicit setting is wrong.
2. Otherwise try, in order, the first executable file:
   - `/opt/homebrew/bin/rex`
   - `/usr/local/bin/rex`
   - `~/.local/bin/rex`
3. Otherwise look up the macOS application with bundle identifier `com.superlogical.rex`
   (`NSWorkspace.shared.urlForApplication(withBundleIdentifier:)`) and test:
   `Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex`.
4. Otherwise `nil`.

Both `extensions.rex.cli` and `extensions.raymarch.self_modify_rex` feed this same function;
`RaymarchExtension` re-resolves it for self-modify. Re-resolution happens on every use
(`private var cli: String? { Self.findCLI(cliSetting) }`), not cached at apply time.

> Port hazard observed on the reference host: `/opt/homebrew/bin/rex` exists but is an
> unrelated task runner (`rex` 1.16.1 shell script), while the real Rex CLI lives inside
> `Rex.app`. The reference order would pick the wrong binary. Verify a candidate (for example
> `rex --autostart=false whoami --json` returns JSON with `api_revision`/`rex_version`, or
> `rex --help` lists `new`, `api`, `block`, `session`) and prefer a verified binary or the
> bundled helper before falling back to an unverified `PATH` hit.

### 3.2 Subprocess contract (`Subprocess.run`)

- Direct `exec` of the CLI path with an argv array. **No shell.** The user's message text is
  one argv element.
- `stdin` is `/dev/null`; stdout is read incrementally through a pipe while the process runs
  (so tools printing more than the 64 KiB pipe buffer don't deadlock).
- stderr is discarded by default and merged into stdout only with `errors: true` (used for
  `rex new` and for close-all error logging only).
- Reply = `{ ok: terminationStatus == 0, data: stdout bytes }`.
- If the process exits but something it spawned keeps the pipe open, finish after 1 s with what
  was collected.
- Spawn failure → `ok: false`, empty data.
- Every call the extension makes goes through the helper
  `rex(cli, method, input)` which prepends the global flags
  `["--autostart=false", "--timeout", "3s"]` before the argv from Lua. Two paths do not use the
  helper: `rex new` (allows autostart, no `--timeout`) and close-all (`session kill` /
  `block close`, no global flags).
- Those are global flags, so they sit **before** the subcommand:
  `rex --autostart=false --timeout 3s api call session.list`.

`--autostart=false` means a missing server is an error (the fetch fails with `Rex isn't
running`), never a server launch. `--timeout 3s` bounds each connection/non-streaming request.

### 3.3 Lua plugin boundary (`rex:agents`)

`plugins/rex/agents.lua` returns a table of pure functions. Each call gets a fresh Lua state;
inputs/outputs are JSON-like (strings, booleans, integers, arrays, string-keyed tables; `nil`
for absent). Available libraries are base, math, string, table, utf8 — no OS access.
`RexAgents.swift` wraps each in a typed `LuaPlugin.call(...)`. The functions:

| Function | Input | Output |
| --- | --- | --- |
| `list(_, …)` | ignored | argv array: `api call session.list` |
| `view(t)` | `{session}` | argv: `api call -s <session> session.view` |
| `method(t)` | `{session, payload}` | argv: `api call -s <session> block.method <payload>` |
| `clients(_)` | ignored | argv: `client ls --json` |
| `send(t)` | `{session, block, text}` | argv: `send -s <session> -b <block> <text>` |
| `enter(t)` | `{session, block}` | argv: `send-key -s <session> -b <block> enter` |
| `close(t)` | `{session, block}` | argv: `block close -s <session> <block>` |
| `focus(t)` | `{session, block}` | argv: `focus -s <session> <block>` |
| `mute(t)` | `{app, window}` | argv: `-C <app> do client.tab.mute muted=true window_id=<window>` |
| `select(t)` | `{app, session, window}` | argv: `-C <app> do session.select session_id=<session> window_id=<window>` |
| `sessions(list)` | decoded `session.list` reply | array of `session_id` strings |
| `terminals(view)` | decoded `session.view` reply | array of `Terminal` tables |
| `created(input)` | `{reply, label}` where `reply` is decoded `rex new --json` | `Terminal` or nil |
| `agent(input)` | `{status, process, known}` | `{state, app, cwd, message}` or nil |
| `rank(state)` | state string | integer rank |
| `client(clients)` | decoded `client ls --json` reply | `{id}` or nil |

Note the Swift names differ from the Lua function names for the argv builders: Swift calls
`LuaPlugin.call("rex:agents", "list" | "view" | "method" | "clients" | "send" | "enter" | "close" | "focus" | "mute" | "select", input, as: [String].self)`, then runs the returned array.
`RexAgents` wraps the parsers: `sessions(list:)`, `terminals(view:)`, `agent(in:status:process:known:title:)`,
`terminal(new:label:)`, `appClient(_:)`, `rank(_:)`.

A port that does not embed Lua should implement the same split: pure argv builders and pure
JSON-to-model functions, with subprocess execution and UI policy outside.

---

## 4. Rex CLI command contract

Global prefix for rows 1–10: `--autostart=false --timeout 3s`. `S` = session ID, `B` = block
(pane) ID, `W` = window ID, `A` = app client ID, `T` = message text.

| # | Purpose | Full argv (after CLI path) | Parsed reply |
| --- | --- | --- | --- |
| 1 | List sessions | `--autostart=false --timeout 3s api call session.list` | `sessions[].session_id` strings |
| 2 | View one session | `--autostart=false --timeout 3s api call -s S session.view` | terminals from `windows[].layers[].blocks[]` |
| 3 | Block method | `--autostart=false --timeout 3s api call -s S block.method <payload>` | method-specific JSON |
| 4 | List clients | `--autostart=false --timeout 3s client ls --json` | `clients[].{client_id, info.kind, info.platform}` |
| 5 | Send text | `--autostart=false --timeout 3s send -s S -b B T` | exit status only |
| 6 | Press Enter | `--autostart=false --timeout 3s send-key -s S -b B enter` | exit status only |
| 7 | Close pane | `--autostart=false --timeout 3s block close -s S B` | exit status only |
| 8 | Focus pane | `--autostart=false --timeout 3s focus -s S B` | exit status only |
| 9 | Mute tab | `--autostart=false --timeout 3s -C A do client.tab.mute muted=true window_id=W` | exit status only |
| 10 | Select session | `--autostart=false --timeout 3s -C A do session.select session_id=S window_id=W` | exit status only |
| 11 | New self-modify agent | `new self-modify --cwd <dir> --interactive --json -- <agent argv…>` | `session_id`, `initial_windows[0].{window_id, block_ids[0]}` |
| 12 | Kill one session | `session kill <session-id>` | exit status only |
| 13 | Close one pane (no session known) | `block close -s <block-id> <block-id>` | exit status only |

Notes:

- Row 3's payload is compact JSON built in Swift:
  `{"block_id": B, "method": <name>, "args": <object>}` — `args` is omitted when nil. It is
  passed as one argv element after `block.method`. `block.method` is the generic server API
  method that calls a method a block provides; the block's methods used here are
  `program_status`, `process`, `title`, `format`, `blob_read` (see §5, §8).
- Rows 1–3 and 4 use `api call …` rather than the friendly `ls`/`block call`/`client ls`
  output because Raymarch wants the raw JSON; `client ls --json` is documented as the server's
  full reply.
- Row 11 uses `--` so the agent command's own flags (`--model`, `--effort`,
  `--permission-mode`, `--append-system-prompt`, task) are passed to the command after Rex's
  flags. `new` starts the terminal's command through the login shell's environment with
  `--interactive`; `self-modify` is the session label; `--json` prints the created session.
- Row 12 is used when a stored pane ID starts with `session:` (legacy runs saved by session);
  a full `block:…` ID is passed in both `-s` and the block position for row 13. Rex resolves a
  full block ID in the `--session` position to the session holding it (confirmed with the
  bundled CLI: `rex api call -s block:<uuid> session.view` returns that block's session view).
- `rex focus` is a top-level command accepted as `focus -s S B`.
- Client actions are invoked through `do` with `KEY=VALUE` arguments, targeting the Mac app
  client with `-C`. `session.select` and `client.tab.mute` are client-provided actions; they do
  nothing useful for the CLI client, which is why the app client must be resolved first.

### 4.1 Discovery pipeline details

`agents(cli, known, only)`:

1. `list` (row 1). If `!ok`, return `nil` (treated as "Rex isn't running", not as empty).
2. `sessions = sessions(list.data)` — every `sessions[].session_id` that is a string, in order.
3. For every session in parallel (`withTaskGroup`): `view = rex(cli, "view", ["session": s])`,
   parse `RexAgents.terminals(view: view.data)`. Each call's failure yields no terminals
   (decode returns `[]` on error); a failed `view` is not fatal to the whole fetch.
4. Concatenate terminals; if `only: Set<String>?` is non-nil, keep only terminals whose
   `blockID` is in `only`. (`only` exists so self-modify's 3-second watcher reads only the
   panes it tracks. The sessions and views are still fetched; the savings are the three
   per-terminal calls for each pane left out.)
5. For every terminal in parallel: issue three block-method calls concurrently —
   `program_status`, `process`, `title` — with no `args` — and pass the three replies plus
   `known` to `RexAgents.agent(in:status:process:known:title:)`. Nil results are dropped.
6. Sort the resulting agents by the tuple
   `(rank(state) ?? 3, terminal.sessionLabel, terminal.blockID)` ascending, using string
   ordering for the labels/IDs. `rank` is looked up once per distinct state; an unknown state
   gets 3.

Call count per full fetch: `1 + sessions + 3 × terminals`. Everything is concurrent except
the initial list; the UI's single-flight guard prevents overlapping fetches.

`starting` agents (§13) are merged *before* fetched agents and replace any fetched agent with
the same block ID.

---

## 5. Data model

### 5.1 `Terminal` (from `session.view`)

Lua `terminals(view)` walks:

```
view.windows[]                    (object)
  w.window_id: string?
  w.layers[]                      (object)
    layer.blocks[]                (object)
      b.block_id: string?
      b.creator_name: string      must match Lua pattern "%.terminal$"
```

A terminal is emitted only when `view.session_id`, `w.window_id` and `b.block_id` are strings.
Labels default to `""`.

```json
{
  "sessionID": "session:…",
  "sessionLabel": "eager-moor",
  "windowID": "window:…",
  "windowLabel": "Window 0231d8f5",
  "blockID": "block:…"
}
```

`sessionLabel` comes from `view.label`, `windowLabel` from the window object's `label`, not
from the block. Non-terminal blocks (any `creator_name` not ending in `.terminal`) are
ignored; all `layers` kinds are walked, not just `"tiled"`.

### 5.2 `Agent`

| Field | Type | Source |
| --- | --- | --- |
| `terminal` | `Terminal` | §5.1, or stand-in for a pending self-modify agent |
| `app` | `String` | Report: `effective_app ?? app ?? owner.name ?? "agent"`; fallback: `foreground.name` |
| `state` | `String` | Report's newest `state`; fallback `"running"` |
| `cwd` | `String?` | `process.foreground.cwd` (nil when absent) |
| `title` | `String?` | `AgentTitle.clean(titleReply.title, app:)`, or Claude fallback (§6.4); nil when none |
| `message` | `String?` | Newest non-empty trimmed `msg` across status records; nil when none |

States seen in the wild: `"working"`, `"blocked"`, `"idle"`, `"done"`, `"error"` (Rex's
`program_status` schema: `idle`, `working`, `done`, `blocked`, `error`; treat unknown as
`idle` per the schema) plus Raymarch's synthetic `"running"` for a known foreground program
that reports nothing. `AgentTitle`/rows treat unknown states as non-working, symbol
`pause.circle`.

### 5.3 State rank

| State | Rank |
| --- | --- |
| `blocked` | 0 |
| `working` | 1 |
| `running` | 1 |
| `done` | 2 |
| anything else (`idle`, `error`, unknown) | 3 |

`isWorking(status)` is `working || running`.

---

## 6. Parsing rules

All parsing is pure and must be implemented exactly; invalid or missing fields never throw,
they produce empty/nil results.

### 6.1 Sessions

`session.list` reply → `sessions` array (object; missing → `{}`) → each entry's `session_id`
if it is a string. Non-array/missing `sessions` → `[]`. Order preserved.

### 6.2 Terminals

As §5.1: `creator_name` ending in `.terminal` (regex `%.terminal$` in Lua; equivalent to
`s.ends_with(".terminal")`). All fields strings; labels default `""`; emit only when
`session_id`, `window_id`, `block_id` are strings.

### 6.3 Agent from status + process (`agent(input)`)

Inputs: `status` = decoded `program_status` reply (`{records: [...]}`), `process` = decoded
`process` reply (`{foreground: {...}, ...}`), `known` = array of agent names (already
lowercased by the extension when settings are applied). Any non-table value is treated as `{}`.

1. `fg = process.foreground` or `{}`.
2. Scan `status.records` (only entries that are tables):
   - `time = record.updated_at` if string else `""`.
   - **Newest record:** keep the record with the greatest `time` (string comparison).
     Ties keep the earlier record (strict `>`). The first record always becomes newest.
   - **Message:** `msg = trim(record.msg or "")`; if non-empty and
     `messageTime == nil || time > messageTime`, set `message = msg`, `messageTime = time`.
     The message and the newest record can come from different records.
3. If there is a newest record and `newest.state` is a string:
   - `app = newest.effective_app` (string) `?? newest.app` (string) `?? newest.owner.name`
     (string) `?? "agent"`.
   - Return `{state: newest.state, app, cwd: fg.cwd (string or nil), message}`.
   - **Even `idle`/`done`/`error`/unknown states take this branch.** The known-program
     fallback is only consulted when the newest record has no string `state` (e.g. no records).
4. Else if `fg.name` is a string and its lowercased form equals an entry of `known`:
   return `{state: "running", app: fg.name, cwd: fg.cwd}` (message omitted).
5. Else return nil (not an agent).

Notes:

- `updated_at` comparison is lexicographic, which works for Rex's RFC 3339 timestamps with a
  consistent format/offset. It is not parsed as a date.
- Trimming in step 2 means `" Tests pass "` becomes `"Tests pass"`; whitespace-only `msg`
  does not count as a message and does not block an older message from being chosen.
- Duplicate names in `known` have no effect.

### 6.4 Title cleaning (`AgentTitle.clean`) and Claude fallback

Order of operations for `raw = titleReply.title` (string, may be missing/empty):

1. `raw == nil` → nil.
2. **Pi sessions:** if `raw` starts with `"π - "`, split `raw.dropFirst(4)` by `" - "`.
   With more than one part, replace `raw` with all but the last part joined by `" - "`
   (drops the folder suffix; e.g. `"π - session - folder"` → `"session"`, `"π - folder"` →
   nil). With ≤1 part → nil.
3. **Tags:** if `raw.trimmingCharacters(in: .whitespaces)` starts with a tag matching
   `^<[A-Za-z][\w-]*>` (e.g. Claude Code's `"<task-notification>"`) → nil.
4. Drop every leading character that is not a letter or a number (`Character.isLetter ||
   isNumber`), then trim whitespace/newlines at both ends.
5. Empty → nil.
6. Lowercase the result; if it equals `app.lowercased()` or is one of
   `"claude"`, `"claude code"`, `"claude-code"`, `"codex"`, `"zsh"`, `"bash"`, `"fish"` → nil.
7. Return the cleaned text.

In `RexAgents.agent`, if cleaning returns nil **and** `report.app.lowercased()` contains
`"claude"` **and** `process.foreground.pid` exists: use `ClaudeSessions.shared.title(pid:)`:

- Read `~/.claude/sessions/<pid>.json`; require string `sessionId` and `cwd`.
- Transcript = `~/.claude/projects/<projectFolder(cwd)>/<sessionId>.jsonl`, where
  `projectFolder` maps every character that is not an ASCII letter or digit to `-`
  (`/Users/me/p` → `-Users-me-p`). Note this is *not* the same mapping as Claude Code for
  every non-ASCII case; it is the reference's rule.
- Cache by transcript path + file size: body of type `(size, title?)`; a hit with the same
  size returns the cached title (including `nil`) without reading.
- Read the tail `min(size, 512 KiB)` of the file; scan lines in reverse:
  - Line containing `"last-prompt"`: JSON object with `type == "last-prompt"` and string
    `lastPrompt` → first line of the prompt, trimmed; if non-empty and not starting with `<`
    return it.
  - Line containing `"ai-title"`: JSON object with `type == "ai-title"` and non-empty string
    `aiTitle` → remember as `aiTitle` fallback (the newest such line wins, scanning backwards).
  - After the scan return the remembered `aiTitle` (or nil).
- Missing/unparsable session file, transcript or JSON is nil; unreadable files return nil.

The result becomes `Agent.title`; if still nil, the row uses `app` as its title.

### 6.5 App client (`client(clients)`)

Decode `{"clients": [...]}`; return the **first** entry where all hold:

- `client.info.kind == "app"`
- `client.info.platform == "macos"`
- `client.client_id` is a string

Return that `client_id`. Command-line clients (no `info`, or `kind == "cli"`) are skipped.
Missing/malformed → nil. This client is used as `-C <id>` for `mute`/`select`.

### 6.6 Created session (`rex new --json`)

From the decoded reply object:

- require string `session_id`
- `window = initial_windows[0]` (object; missing → fail)
- require string `window.window_id`, and `window.block_ids[0]` is a string
- produce `Terminal(sessionID: session_id, sessionLabel: <label passed in>, windowID:
  window_id, windowLabel: "", blockID: block_ids[0])`

The session label passed in is `"self-modify"` for the self-modify command. Any missing field
or non-JSON output → nil.

Observed reply shape (`session.create` response; `rex new --json` prints the same fields):

```json
{
  "session_id": "session:<uuid>",
  "initial_windows": [
    { "window_id": "window:<uuid>", "block_ids": ["block:<uuid>"], "revision": 1 }
  ]
}
```

### 6.7 Folder presentation and shortening

- `AgentRows.folder(path, home)`: `path == home` → `"~"`; `path` starts with `home + "/"` →
  `"~"` + remainder; else unchanged. The extension applies this to `cwd` only **when `cwd` is
  present**.
- `AgentLabel.dir`: `cwd.map { AgentRows.folder($0) } ?? terminal.sessionLabel` — when `cwd`
  is unknown, the session label is shown on the right instead.
- `AgentTitle.shortFolder(folder, limit)`:
  - `limit <= 0` or `folder.count <= limit` → whole string.
  - else take the last `/`-separated component; if that is still longer than `limit`, return
    `first (limit - 1) characters + "…"` (at least 1 character).
- `limit` is `search.agent_folder` (default 12); `0` means no shortening.
- `AgentLabel.place` (used in the prompt placeholder and messages) is always
  `terminal.sessionLabel` (not the cwd).

---

## 7. Extension surface

### 7.1 Configuration (`[extensions.rex]`, `enabled = false` by default)

| Key | Type | Default | Validation / use |
| --- | --- | --- | --- |
| `enabled` | bool | `false` | Extension runs only when true |
| `agents` | string list | `["claude", "codex", "gemini", "opencode", "aider", "amp", "cursor-agent", "goose", "crush"]` | Lowercased into a set; used only for the foreground-name fallback (§6.3 step 4) |
| `cli` | path string | `""` | `""` = discovery order §3.1; `~` expanded; non-empty path must be executable |
| `refresh` | number | `2` | Seconds between fetches while the list is shown; clamped to `max(0.5, value)` |
| `starting_refresh` | number | `0.4` | Seconds between fetches while a pending self-modify agent is not yet reported; clamped to `max(0.1, value)` |
| `in_root` | bool | `true` | Agents are rows in the root search instead of a `rex:agents` command panel |
| `colors` | bool | `true` | Terminal output read as `vt` (colors/styles) vs `text`; also changes the tail byte budget (§8) |

The extension reads every key with throwing accessors (`ExtensionSettings.string/bool/double/path/strings`).
A missing key or wrong type throws; the extension is then treated as **off** (logged as
`raymarch: extension rex is off: …`), and `disable()` runs. Defaults above come from the
documented default TOML: `Config.parse` merges the user's TOML over the parsed default TOML
(`TOMLValue.merge(defaults, user)`), so a user table that only says `enabled = true` inherits
the full `[extensions.rex]` table and parses; the throwing path is for wrong types (or a
table that bypasses merging in tests).

Related global settings:

- `[search].agents_last` (default `true`): with text typed, agent rows follow apps, settings,
  commands and files; `false` puts them before. Empty query always puts them at the top.
- `[search].agent_folder` (default `12`): the `shortFolder` limit.
- `[keybinds].toggle_agents = ["ctrl+a"]`: toggles hiding agents in the root search; the
  hidden bit is persisted in `UserDefaults` under `"agentsHidden"` and the footer says
  `"Agents hidden"` / `"Agents shown"`. It affects root rows only, not the `rex:agents` panel.
- `[keybinds].open_in_app = ["cmd+return"]`: runs a row's `openInApp` action.
- `[keybinds].close_agent = ["cmd+w"]`: runs a row's `closeAgent` action on an agent row or
  while its terminal preview is open (it is in the actions menu, not the footer).
- `[keybinds].scroll_up` / `scroll_down`: over a terminal preview, scroll it by half a screen
  instead of scrolling the list.
- `[appearance]`: `working` (title/ring of working agent, default `#dbbc7f`),
  `self_modify` (`#d699b6`), `finished_agent` (`#7fbbb3`), `blocked_agent` (`#e67e80`),
  `terminal_fit` (scale preview text to fill width).
- `[commands.symbols]`: `"rex:agents" = "sparkles"` default symbol for the command row.

### 7.2 Command

- id: `rex:agents` (extension id `rex` + command name `agents` qualified by
  `LauncherExtension.qualified`).
- title: shown as its id; description
  `"Show the AI coding agents running in Rex terminals"`.
- `keepsOpen = true` (Enter opens the list panel instead of dismissing).
- Only registered when `in_root = false`; with `in_root = true`, the same rows appear in the
  root search and the command is absent.
- Default symbol under `[commands.symbols]`: `"sparkles"`.

### 7.3 `LauncherExtension` implementation

- `id = "rex"`; one instance created with `ExtensionHost` at app start.
- `apply(settings)` (called on launch and on every config reload while enabled):
  - `known` = lowercased `agents`
  - `cliSetting`, `colors`, `list.interval` (clamped `refresh`), `list.quickInterval` (clamped
    `starting_refresh`), `list.inRoot` (`in_root`)
  - installs `SelfModifyWatch.shared` hooks: `show = { host.root("") }`,
    `showAgent = { show($0.terminal) }`, `fetch = { … agents(cli, known, only:) }`,
    `pendingChanged = { list.sourceChanged() }`.
- `commands`, `lead(for:)`, `last(for:)` delegate to the shared `AgentList`.
- `panelDidClose()` → `list.stop()`.
- `disable()` → `list.stop()`, clears `SelfModifyWatch.shared.fetch = nil`,
  `showAgent = nil`, `pendingChanged = {}` (the reference does not clear `show`).
- `ExtensionHost.refresh(modeName)` re-runs the search for a named mode; `host.refresh("apps")`
  refreshes the root search.

### 7.4 Shared `AgentList` abstraction

`AgentRows.swift` defines `AgentList<Agent>` generically and a `Source` struct supplying what
differs per app (Rex, Herdr):

- `name` ("Rex"), `id` ("rex"), `missing` (`"Rex's command-line tool wasn't found; set
  extensions.rex.cli"`), `stopped` (`"Rex isn't running"`)
- `label: (Agent) -> AgentLabel`
- `fetch: () -> (@Sendable () async -> [Agent]?)?` — outer closure returns nil when the CLI
  can't be found; inner async closure returns nil when the app isn't running / the fetch fails
- `send`, `show`, `read` (returns inner async closure yielding terminal text or nil),
  `opened`, optional `close`, optional `merge` (default identity), optional `hurry` (default
  false)

`AgentLabel` = `{title, dir, app, status, place, selfModify = false, finished: String? = nil}`.
Rex's label closure:

- `title = agent.title ?? agent.app`
- `dir = cwd.map(AgentRows.folder) ?? terminal.sessionLabel`
- `app = agent.app`, `status = agent.state`, `place = terminal.sessionLabel`
- Self-modify overlays by `terminal.blockID`:
  - if `SelfModifyWatch.shared.pending(pane:)` exists → `selfModify = !pending.home`
  - else if `SelfModifyWatch.shared.runs.run(pane:)` exists → `selfModify = (run.kind == nil)`;
    if `run.finished` → `finished = run.task`

`AgentList` defaults: `interval = 2.0`, `quickInterval = 0.4`, `inRoot = true`.

---

## 8. Terminal output reading

`RexExtension.output(cli, terminal, colors)` drives the prompt's preview. All calls are block
methods via row 3 with args. Let `tail = colors ? 120_000 : 24_000`, `format = colors ? "vt" :
"text"`.

1. Call `format` with `{"trim": true, "format": format, "max_bytes": tail}`.
   - If the call fails / reply unparsable → return nil.
2. Let `first` be the parsed object. If `first.id` is an integer **and** `first.total` is an
   integer **and** `first.total > tail`:
   - `offset = total - tail`, `text = ""` (byte offset into the blob).
   - Loop while `offset < total`:
     - call `blob_read` with `{"id": id, "offset": offset, "max_bytes": 65536}`;
     - require a parsed object with a non-empty string `data`; failing that return nil;
     - append `data` to `text`; `offset += data.utf8.count`;
     - stop if `eof == true`.
   - The first line may be cut because reading started mid-stream: drop everything up to and
     including the first `\n` (`text.drop { $0 != "\n" }.dropFirst()`), then return that.
   - If the loop ended without hitting `eof`, the result is still returned.
3. Otherwise return `first.content` if it is a string (nil if missing).
   - This covers a complete short output: with `max_bytes` set, the server returns `content`
     (and possibly `total`) without `id` when everything fit; a reply without `id`/`total` is
     returned whole. If a server returned `total > tail` but no `id`, this returns only the
     first part (reference behavior).

Sizes are UTF-8 bytes. `max_bytes` is measured by Rex once encoded as a JSON string for
`blob_read`; the caller still advances by the UTF-8 byte count of the returned `data`.
`blob_read` results are kept by the server for about 5 minutes.

Prompt-side rules:

- `watchOutput(agent)` increments `watching` (a generation counter), resets `output = nil`,
  and if `source.read(agent)` is nil (no CLI), sets `output = "This terminal can't be read"`
  and stops.
- Otherwise a task loops forever: `text = await read()`; if the generation changed or the
  controller is gone, exit; `shown = text ?? "This terminal can't be read"`; if `shown !=
  output`, set `output = shown` and refresh the prompt mode (`rex-message`); sleep 1 s;
  repeat.
- `stopOutput()` increments `watching`, which makes the running loop exit at its next check
  (the generation is re-checked after the sleep too).
- The detail pane shows `output ?? "Reading the terminal…"` in `PanelDetail` with
  `preview: .terminal(text)`, `id: "agent-output \(watching) \(text.hashValue)"`, and
  `group: "agent-output \(watching)"`. The constant group per prompt keeps the terminal's
  scroll position as the text changes; the hash in the id forces a redraw when the text
  changes. (`text.hashValue` is per-process, only used for identity.)
- Terminal text in `vt` format is parsed by `TerminalText` (SGR colors/styles kept, cursor
  forward becomes spaces, other sequences dropped, xterm palette for indexed colors); see
  `Sources/RaymarchCore/TerminalText.swift`. Plain `text` is used directly.

---

## 9. Lifecycle, polling and state machine

`AgentList` states: `loading`, `loaded(Loaded(agents, labels, index))`,
`failed(message)`. `Loaded.index` is a search index over
`title + " " + dir` (or `title` when `dir` is empty), built once per loaded list.

- **`rows(for query)`** is called from root `lead`/`last`:
  - If `host.warming()` (hidden panel being prepared for its next open): do nothing unless
    `fetched == nil && !polling`, in which case `load()` once. No repeating work during
    warmup.
  - Else start polling when not already polling (`polling = true; load()`).
  - If state is not loaded → `[]`.
  - Shown indices:
    - blank query: all indices whose `label.finished != nil` (in list order), followed by all
      indices whose `finished == nil && isWorking(status)` (in list order). Idle/blocked/done
      non-finished agents are not shown with an empty query in the root search.
    - non-blank query: `index.rank(query)` (matching agents only).
  - Map each index to a row.
- **`lead(for:)`** (root top rows): returns `[]` unless `inRoot && !AgentRows.hidden`; if the
  query is non-blank and `AgentRows.typedLast` is true returns `[]`; otherwise `rows(for:)`.
- **`last(for:)`** (after all trails): returns `[]` unless `inRoot && !hidden &&
  typedLast` and the query is non-blank; otherwise `rows(for:)`.
  Combined with `AppDelegate+Catalog.swift`, root result order is:
  `lead (extensions)` → apps/commands (`found`) → `trail (saved links, extension trails, extensions' last)` →
  fallbacks. With the defaults, a blank query shows agents at the top (working/finished
  self-modify first) and a typed query shows matching agents at the very end.
- **`load()`** is single-flight (`guard !loading`). It cancels any scheduled poll. If
  `source.fetch()` returns nil → `state = .failed(source.missing)` and return (no poll
  scheduled; the next search re-enters `rows` and tries again). Otherwise set `loading = true`,
  start a task: `agents = await fetch()`; `loading = false`; `fetched = agents`;
  `shown = source.merge(agents ?? [])`; `update(agents == nil && shown.isEmpty ? nil : shown)`;
  `schedulePoll()`.
- **`update(_ agents: [Agent]?)`**:
  - non-nil: compute `labels = agents.map(label)`; if the current state is already `.loaded`
    with *identical* `agents` and `labels` (Equatable), return without refreshing. Else store
    `Loaded(agents, labels)`.
  - nil: if state is `.failed` with the same `stopped` text, return; else state =
    `.failed(source.stopped)`.
  - Then `host.refresh(modeName)` and, if `inRoot`, `host.refresh("apps")`.
- **`schedulePoll()`**: only while `polling`. Cancels the prior timer. Delay =
  `source.hurry() ? min(interval, quickInterval) : interval`. A task sleeps, checks
  `!cancelled && polling`, clears the timer and calls `load()`.
- **`stop()`**: `polling = false` (cancels the timer via `didSet`), `stopOutput()`.
- **`sourceChanged()`** (pending merge changed): computes `merge(fetched ?? [])`; if a poll
  timer exists and `hurry()` is true, reschedule now (bring the deadline forward to the quick
  interval); if `fetched != nil || !agents.isEmpty`, `update(agents)` immediately, so pending
  rows appear without waiting for the next fetch.
- **`commands`**: `inRoot ? [] : [Command(id: "agents", keepsOpen: true) { … openList() }]`;
  opening from the command clears a stale `failed` state back to `loading`.
- **`openList()`**: `polling = true; load(); host.present(mode, "")` where `mode` is the
  `rex-agents` panel.
- **`panelDidClose()`** (from the extension) stops polling and output reading. Closing the
  agent panel/list also stops in its `onClose` (`polling = false; host.root("")`) before the
  launcher's own close path calls `panelDidClose`.

`hurry()` for Rex is `!SelfModifyWatch.shared.pending.isEmpty`, so while a requested
self-modify agent has not been confirmed in Rex by a fetch, polling runs at `starting_refresh`
(0.4 s) instead of `refresh` (2 s).

`host.refresh("rex-message")` re-runs the prompt mode's search closure, which reads `output`
and the agent label; `host.refresh("rex-agents")` refreshes the list panel; `host.refresh("apps")`
refreshes the root.

---

## 10. Presentation

### 10.1 Row anatomy (`AgentRows.item`)

Built from `(title: label.title, harness: label.app, status: label.status, dir: label.dir,
selfModify: label.selfModify, finished: label.finished)`:

| Aspect | Rule |
| --- | --- |
| Title | `finished.map { "\($0) · look at it?" } ?? title` (the task text when a self-modify run finished) |
| Icon | `HarnessLogo.image(for: harness)` if known, else the status symbol |
| Status symbol (when no logo image, or as the symbol field) | `finished != nil` → `bell.badge`; else `blocked` → `exclamationmark.bubble`; `working`/`running` → `ellipsis.circle`; `done` → `checkmark.circle`; anything else → `pause.circle` |
| Right meta (`kind`) | `ItemKind(label: AgentTitle.shortFolder(dir, limit: search.agent_folder))` when `dir` is non-empty; none when empty |
| `keepsOpen` | always `true` |
| `working` flag | `finished == nil && isWorking(status)` — draws the turning ring in the working color |
| `selfModify` flag | `label.selfModify` — title/ring in the `self_modify` color instead of `working` |
| `finishedAgent` flag | `finished != nil` — title in `finished_agent` color |
| `blockedAgent` flag | `finished == nil && status == "blocked"` — title in `blocked_agent` color |
| `openInApp` | title `"Show in Rex"`, action described in §12.3 |
| `closeAgent` | title `"Close in Rex"` when the source has `close` (always for Rex) |
| `restoresFocus` | default true for rows (the prompt's `showRow` sets it false) |

`HarnessLogo.image(for:)` matches the lowercased harness string by substring/prefix, in this
order: contains `claude` → Claude; contains `codex`/`openai` or prefix `gpt` → OpenAI;
contains `gemini`/`gemma` → Google Gemini; contains `cursor` → Cursor; contains `opencode` →
opencode; contains `copilot` → GitHub Copilot; contains `qwen` → Qwen (with white background);
equals `amp` or prefix `amp-` → Sourcegraph. Unknown → nil. Logos are SVG paths recolored to
the brand color or white (dark mode) / `#1D1D1F` (light mode), cached by `slug-dark`. The row
uses the image instead of a symbol when present. (In maccer this is an icon mapping, separate
from row logic.)

### 10.2 Activating a row (Enter)

From either the root search or the list panel:

1. `source.opened(agent)` — clears a finished self-modify run for this pane.
2. `polling = false`.
3. `host.present(messageMode(agent, label), "")`.
4. `watchOutput(agent)` begins §8's 1-second read loop.

### 10.3 Message prompt (`rex-message`)

`PanelMode(name: "rex-message", placeholder: "message \(label.app) in \(label.place)",
showsDetail: true, detailOnly: true, onClose: back)`.

- `label.app` is the harness name (e.g. "claude"), `label.place` the session label (e.g.
  "eager-moor"), so a placeholder reads `message claude in eager-moor`.
- Search closure: `text = query.trimmed` (whitespace and newlines).
  - `showRow`: title `"Show \(label.app) in Rex"`, symbol `"macwindow"`, kind label
    `label.status`, `restoresFocus: false`, `detail: outputDetail()`, action = openInApp's
    `run`, `openInApp` = openInApp, `closeAgent` = closeAgent.
  - Empty text → `PanelResults([showRow])`.
  - Non-empty → `sendRow` first: title `"Send to \(label.app): \(text)"`, symbol
    `"paperplane"`, `keepsOpen: true`, `detail: outputDetail()`, action = `source.send(text,
    agent); back()`, plus `openInApp`/`closeAgent`; then `showRow`.
  - Both rows carry the detail pane; the detail is the live terminal (§8), so the overlay
    rows sit over the agent's screen.
- The selected row is the first row (send when typed, show when empty).
- `onClose` → `back()`: `stopOutput()`; if `inRoot` → `host.root("")`, else `openList()`.
- ⌘↩ (open_in_app) on either row runs the `openInApp` action from §12.3.
- ⌘W (close_agent) on either row or over the preview closes the pane and goes back.

### 10.4 List panel (`rex-agents`, only when `in_root = false`)

`PanelMode(name: "rex-agents", placeholder: "search agents")`:

- `loading`: a single busy row `"Looking for agents…"` (`keepsOpen`, `busy`).
- `failed(message)`: a single row with `title: message` (e.g. `Rex isn't running` or the
  missing-CLI message), symbol `"xmark.octagon"`, `keepsOpen`.
- `loaded(found)`:
  - if `found.agents.isEmpty`: single row `"No agents running in Rex"`, symbol `"moon.zzz"`,
    `keepsOpen`.
  - else: blank query → all agents in fetched order; non-blank → `index.rank(q)`; `count`
    equals shown count; each row is `item(found, i)` (§10.1) with the same activation as
    §10.2.
- `onClose`: `polling = false; host.root("")`.

Because fetched agents are already sorted blocked → working/running → done → other
(§4.1), the list shows that order by default.

---

## 11. Settings validation summary

When `apply(_:)` runs for `[extensions.rex]`, the following throw and leave the extension off:

- any of the keys in §7.1 missing from the table or of the wrong TOML type;
- `cli` not a string (it is expanded with `~` before use);
- `agents` not a list whose every element is a string.

No validation is done on the CLI path at apply time; a non-executable explicit `cli` just
makes `findCLI` return nil and rows show the "missing" message.

---

## 12. Actions

### 12.1 Send a message

`send(text, to: terminal)` (called from the prompt's send row; fire-and-forget):

1. If no CLI, return.
2. `rex send -s <session> -b <block> <text>` (args from `send`, through the global prefix). If
   `!ok`, log `raymarch: rex send failed` and stop.
3. Sleep 80 ms (time for the agent's input box to accept the text).
4. `rex send-key -s <session> -b <block> enter`. Result ignored.
5. The prompt immediately calls `back()` when the row activates; sending continues in the
   background.

`rex send` sends text exactly as given with no newline; the separate `send-key enter` submits
it. The text is one argv element, never shell-interpolated.

### 12.2 Close a pane

`close(terminal)` (from `closeAgent`): `rex block close -s <session> <block>`; on `!ok` log
`raymarch: rex block close failed`. The list's `closeAgent` wrapper also calls `back()` and
`SelfModifyWatch.shared.dropPending(pane: blockID)` immediately after invoking `close`.

### 12.3 Show in Rex

`show(terminal)`:

1. Resolve app client: `rex client ls --json` → first macOS app client (§6.5).
2. If found: `rex -C <app> do session.select session_id=<session> window_id=<window>`.
3. `rex focus -s <session> <block>`.
4. Open the application with bundle id `com.superlogical.rex` via
   `NSWorkspace.openApplication` (ignoring errors) to bring Rex forward.

If no app client is found steps 2 and 4 cannot select/focus the app window; step 3 still
runs and step 4 still tries to activate Rex.

The `openInApp` action wrapping this for a row/prompt is titled `"Show in Rex"`; its `run`
sets `polling = false`, `stopOutput()`, then calls `show(terminal)`.

### 12.4 Mute a tab (self-modify only)

`RexExtension.mute(cli, window)`: resolve the app client, then
`rex -C <app> do client.tab.mute muted=true window_id=<window>`. On failure log
`raymarch: rex: tab not muted`. Muting stops Rex sounds/notifications for that window's tab
while Raymarch's own notification still fires.

### 12.5 Close all self-modify agents

`RaymarchExtension.closeSelfModify()`:

1. `panes = SelfModifyWatch.shared.closeAll()` — forgets every run/pane and returns them.
2. For each `id` in `panes` (sequentially, because Rex fails the rest of a list once one is
   gone):
   - `id.hasPrefix("session:")` → `rex session kill <id>`
   - else → `rex block close -s <id> <id>` (full block ID in both positions; see §4)
3. These calls use `Subprocess.run(rex, args, errors: true)` with **no** global prefix. On
   failure log `raymarch: close_self_modify <id>: <stdout+stderr>`.
4. Drops delivered notifications with identifiers `self-modify-<pane>`.

---

## 13. Self-modify integration (`ai:self_modify`)

Self-modify cannot show its agent in the rex rows until Rex reports it, so the reference
shows a **pending** row immediately and reconciles when a fetch reports the pane. This is the
only place that starts Rex sessions, and it also depends on the rex extension for reading
agents and showing them.

### 13.1 Starting an agent (`startSelfModify(task)`)

- `dir = self_modify `.dir` or the build's source directory`; require
  `dir/Package.swift` exists, else fail with
  `"Raymarch's source isn't at <dir>; set extensions.raymarch.self_modify_dir"` (presented in
  the self-modify prompt).
- Resolve CLI via `RexExtension.findCLI(self_modify.rex)`; nil → fail
  `"Rex's command-line tool wasn't found; set extensions.raymarch.self_modify_rex"`.
- Context = `self_modify_context + "\nRaymarch's source: <dir>. The user's config file:
  <config path>."`
- `waking = SelfModifyWatch.shared.starting(task, app: program(self_modify.command), dir:
  dir, home: false)`; `program` is the command's last path component (e.g. `claude`). This
  appends a pending entry with an incrementing `id` and a stand-in terminal
  `blockID = "starting:<id>"`, state `working`, title `task`, cwd `dir`, app `program`; then
  `pendingChanged()` fires `sourceChanged()` in the rex list, so the row appears at once.
- `host.root("")` returns to the root search.
- In a background task, run `rex new` **without** the global prefix:
  `new self-modify --cwd <dir> --interactive --json -- <agent argv…>` with stderr merged.
  Agent argv:
  `[self_modify_command]`, plus `--model <m>` if model non-empty, `--effort <e>` if effort
  non-empty, `--permission-mode <p>` if permission mode non-empty, `--append-system-prompt
  <context>`, then `[task]`.
- Parse the reply with `RexAgents.terminal(new: r.data, label: "self-modify")` (§6.6).
- If a terminal was parsed: `SelfModifyWatch.shared.add(pane: made.blockID, task: task)` (adds
  a run, saves, requests notification auth if applicable, starts the watcher).
- `SelfModifyWatch.shared.started(waking, terminal: made)`:
  - if `made` exists and `waking` is still pending → replace the pending agent's terminal with
    `made` (keeping state `working`, title `task`, cwd, app);
  - else remove the pending entry with that id.
  - `pendingChanged()`.
- If `self_modify_mute` and `made` → `RexExtension.mute(rex, made.windowID)` (§12.4).
- If `r.ok` is false → fail the prompt with
  `"Rex didn't start the agent: " + trimmed(r.data)` (stderr included).
- If `r.ok` but no terminal parsed → run is not added; pending was removed by `started`.

Note `rex new` deliberately does not pass `--autostart=false`: starting a self-modify agent
is allowed to start a missing headless Rex server.

### 13.2 Pending entries

`SelfModifyWatch.Pending = {id, task, home, since, agent}` where `agent` is
`RexAgents.starting(app:task:cwd:in:id:)`:

- stand-in terminal: `Terminal(sessionID: "", sessionLabel: "", windowID: "",
  windowLabel: "", blockID: "starting:<id>")`
- `state = "working"`, `app = program`, `cwd = dir (nil if empty)`, `title = task`

`merge(fetched)` (Rex extension source):

1. `prunePending(statesByPane)` where `statesByPane` maps each fetched agent's
   `terminal.blockID` → its `state`:
   - drop any pending older than 60 s (`since`), or whose pane has a self-modify run with
     `finished == true`, or whose pane is reported with state `working`, `running` or
     `blocked`.
2. Return `starting + fetched.filter { !startingPanes.contains($0.terminal.blockID) }` —
   pending agents first, in pending order, replacing any fetched agent for the same pane.

`dropPending(pane:)` removes a pending entry when its pane is closed.

`pending(pane:)` returns the pending entry for a block ID (used by the Rex source label to
set `selfModify` color: `!p.home`, which is true for self-modify agents).

### 13.3 Runs and completion

`SelfModifyRuns` is a Codable value persisted in `UserDefaults` under `"selfModifyRuns"`
(JSON). It holds `runs: [Run]` and `panes: [String]`:

- `Run = {pane (CodingKey "session"), task, started = false, finished = false, since: Date? =
  nil, kind: String? = nil}`. `kind == "home"` marks legacy home-agent runs; `nil` is
  self-modify.
- `panes` (CodingKey "sessions") remembers every pane started since `closeAll`, including
  finished/opened ones; older decoded data without it derives it from `runs.map(\.pane)`.
- `add(pane:task:kind:now:)`: removes any run for the pane, appends the new run, appends the
  pane to `panes` if new.
- `watching`: panes of runs with `!finished`.
- `update(states: [String: String]) -> [Run]`:
  - for each unfinished run:
    - state missing (`nil`, pane no longer reported): drop the run if `started`, keep it
      otherwise;
    - `working`/`running`/`blocked`: set `started = true`;
    - any other state (`idle`, `done`, `error`, …) **and** `started == true`: set `finished =
      true` and report it as done;
    - otherwise (idle before ever seen working): leave unfinished.
  - finished runs are kept.
- `remove(pane)`: you opened a finished run; `opened(pane:)` calls it only when the run is
  finished and saves.
- `closeAll()` clears runs and panes and returns the panes.
- `run(pane)`, `pending` look up by block ID.

`SelfModifyWatch.watch()` starts when `fetch != nil` and a run is being watched; loops every
**3 s**: for panes = `runs.watching`, call the rex extension's fetch closure with
`only: panes`; if it returns agents, map by `blockID` (only panes in `panes`), call
`runs.update(found.mapValues(\.state))`, save if changed, post a notification for each run
reported done, and if any done call `pendingChanged()` so rows update immediately. A `nil`
fetch result is ignored and the loop keeps sleeping/polling. The loop stops when
`runs.watching` is empty or `fetch` is nil.

### 13.4 Notification

For each finished run, `SelfModifyRuns.notice(run, state: agent?.state ?? "done", message:
agent?.message, doing: agent?.title, session: agent?.terminal.sessionLabel)`:

- `what = run.kind == "home" ? "Agent" : "Self-modify"`
- `ended = what + (state == "error" ? " failed" : " done")`
- `name` = first of `doing`, `label(session)` that is non-nil, non-empty after trim, not
  equal to `run.task`, and contains at least one letter. `label()` replaces `-`/`_` with
  spaces and capitalizes the first character.
- `title = name.map { ended + ": " + $0 } ?? ended`
- `subtitle = run.task`
- `body` lines: `message` if non-empty; then `end` where `end = "Look at it?"` when
  `run.since == nil`, else `(minutes < 1 ? "Took under a minute" : "Took \(minutes) min") +
  ". Look at it?"` with `minutes = round((now - since) / 60)`; joined with `\n`.

Notification request: identifier `"self-modify-" + pane`, title/subtitle/body above, sound
default, `threadIdentifier "self-modify"`, `userInfo ["pane": pane]`. Posted only when
`self_modify_notify` is true and the process is a real app bundle
(`Bundle.main.bundlePath.hasSuffix(".app") && bundleIdentifier != nil`; `swift run` has no
bundle); the authority request is made when `add` is first called and `notify && canNotify`.

Click handling: if `self_modify_notify_opens_agent` (default true), the pane is in userInfo,
`showAgent` is set, and the rex fetch for `only: [pane]` finds an agent with that block ID →
`showAgent(agent)` (Rex brought forward on that pane) and `opened(pane)`. Otherwise
`SelfModifyWatch.show()` opens the launcher root (`host.root("")`). `willPresent` returns
`[.banner, .sound]`.

`self_modify_mute` (default false) mutes the tab via §12.4 right after creation.

Self-modify settings in `[extensions.raymarch]` that the rex integration consumes:
`self_modify_rex`, `self_modify_command` (default `"claude"`), `self_modify_model`,
`self_modify_effort`, `self_modify_permission_mode`, `self_modify_dir`,
`self_modify_notify`, `self_modify_notify_opens_agent`, `self_modify_mute`,
`self_modify_context` (context string; source/config paths appended). Starting an agent
shows the status in the root search via the pending row even when `extensions.rex` is off
(pending is merged only by the Rex source; if rex is off, the row is not shown).

---

## 14. Errors, timing, and edge cases

| Situation | Reference behavior |
| --- | --- |
| CLI not found | Rows show `Rex's command-line tool wasn't found; set extensions.rex.cli` (root rows empty; list panel failed row) |
| Server not running / `session.list` fails | Fetch returns nil → state failed with `Rex isn't running`; retried on next poll/search while the panel is open |
| `session.view` fails for one session | That session contributes no terminals; others still show |
| `program_status`/`process`/`title` fails for one terminal | `agent(in:…)` gets empty data → no report; if `known` matches `foreground` it may still surface (needs `process`), else dropped |
| Terminal not reporting and foreground not in `known` | Not listed (no row) |
| Terminal reports `idle` (or unknown state) after having worked | Still listed, rank 3, not shown in blank-query root rows, visible in the list panel / typed search |
| Status records with equal `updated_at` | Earlier record wins for both newest-record and message |
| Newest record has no `state` | Falls back to known-program check; if not known, nil |
| `msg` whitespace only | Ignored; an older non-empty message can still win |
| Title empty/only program name/shell/tag | Cleaned to nil → row title falls back to `app`; Claude tries the transcript fallback first |
| Output read fails | Preview shows `This terminal can't be read` |
| Output larger than tail | Paged via `blob_read` in 64 KiB chunks from `total - tail` to the end; first partial line dropped |
| Message `send` fails | Logged; the prompt has already returned to the previous mode |
| Close/mute/focus fails | Logged to `NSLog`; no UI error |
| `rex new` fails | Self-modify prompt re-opens with `Rex didn't start the agent: <stderr/stdout>` |
| `rex new` succeeds but reply has no terminal | No run added; pending removed; no error shown |
| `ai:close_self_modify` with a pane already gone | Logs the failure for that pane and continues with the rest |

Timing constants: list poll 2 s (min clamp 0.5), pending hurry 0.4 s (min clamp 0.1),
self-modify watch 3 s, output read 1 s, send→Enter gap 80 ms, pending expiry 60 s (evaluated
on each merge), Rex call
timeout 3 s (default CLI timeout 10 s for `new`/close-all), subprocess pipe-close fallback
1 s, `blob_read` chunk `max_bytes` 65536, text tail 24 000 bytes, vt tail 120 000 bytes,
pending stand-in pane lifetime ≤ 60 s.

Concurrency notes:

- Fetches are single-flight per `AgentList`, and only one poll timer exists; `sourceChanged`
  can move the deadline earlier.
- Views and per-terminal calls use task groups; results are collected after all complete.
- The output read loop and watch loop are unstructured tasks guarded by generation counters;
  stopping increments the counter and they exit on the next check. Closing the prompt stops
  the output loop; the watch loop lives as long as `SelfModifyRuns.watching` is non-empty and
  `fetch` is set.
- Agent equality is value equality over every field including `terminal` and cleaned
  `title`; identical consecutive fetches do not refresh the UI.

---

## 15. Test plan and acceptance criteria

### 15.1 Reference tests (`RexAgentsTests.swift`) to port

1. **Starting agent has Rex's terminal**
   - `session.view`-shaped fixture with one `com.superlogical.terminal` block and one other
     creator (`com.other.web`): only the terminal block is returned; sessionLabel/windowLabel
     populated.
   - `created` from `{session_id, initial_windows:[{window_id, block_ids:[…], revision}]}`
     with label `"self-modify"` yields that terminal; empty `initial_windows` and non-JSON
     yield nil.
   - `starting(app:task:cwd:in:id:)` with a terminal yields that terminal, state `working`,
     title = task, cwd; with nil terminal the block ID is `"starting:<id>"` and cwd `""`
     becomes nil; different ids give different terminals.
2. **Finds terminals and agents**
   - Status fixture with an older `idle`/`codex` record and a newer `working`/`claude` record
     (no `effective_app` on the newest) + process `{foreground:{name:codex,cwd:…}}`: app is
     `claude` (from the newest record, not the foreground name), state `working`, cwd from
     the process, message nil.
   - Status fixture with newest record `done`/`claude`/`msg:" Tests pass "` and a later
     record with no `msg`/no `app`: message is `"Tests pass"` (trimmed; from the non-newest
     record).
   - Empty records + known `["codex"]` + foreground `codex` → state `running`, app `codex`.
   - Empty records + foreground `zsh` + known `["codex"]` → nil.
   - `sessions` from `{"sessions":[{"session_id":"session:1"}]}` → `["session:1"]`.
   - `rank("blocked") < rank("working") < rank("idle")`.
3. **macOS app client**
   - Clients list with a `cli` client and an app/macos client → returns the app client's
     `client_id`; empty data → nil.

### 15.2 Additional coverage to add for a port

- `AgentTitle.clean`: Pi `"π - session - folder"` and `"π - folder"`; tag
  `"<task-notification>"`; spinner/emoji prefixes (`"✳ Fix the login bug"` → `"Fix the
  login bug"`); names equal to app/shells (`"claude"`, `"Claude Code"`, `"codex"`, `"zsh"`,
  `"bash"`, `"fish"` → nil); leading digit kept; empty/whitespace → nil; trailing whitespace
  trimmed.
- `AgentTitle.shortFolder`: limit 0, string shorter/equal, long path → last component,
  long last component → `prefix(limit-1) + "…"`, `limit == 1` → `"…"` (prefix max(1, 0)).
- `AgentRows.folder`: home → `~`, under home → `~/x`, elsewhere unchanged, path that merely
  shares the home prefix without `/` unchanged.
- `agent` tie-breaking: equal `updated_at` earlier record wins; missing `updated_at` sorts
  as `""`; `effective_app` beats `app` beats `owner.name` beats `"agent"`; newest record with
  state `idle` does not fall back to `known`; foreground name match is case-insensitive
  (names lowercased) and uses the foreground's original case as `app`.
- CLI discovery: explicit nonexistent path → nil (no fallback); executable explicit path
  wins; default candidates in order; bundle-id lookup with executable check; unexecutable
  helper path rejected.
- argv builders: exact arrays including global prefix placement, payload JSON without
  `args` when nil, JSON with `args` for `format`/`blob_read`, `--` before the agent command
  in `new`, legacy `session:` prefix branch in close-all, full block ID in both positions.
- `Clients` parser: skips non-app/cli/other-platform, requires string `client_id`, first
  match wins.
- Output pager against a fake `rex`: short output (`total <= tail`, no `id`) returned as-is;
  long output requires `id`+`total > tail`, loops `blob_read` with advancing UTF-8 byte
  offset, stops on `eof`, drops first partial line; failure mid-pagination returns nil; short
  output with `id` absent returns `content`; `colors` toggles tail size (120 000) and format
  (`vt`) vs (24 000, `text`).
- `SelfModifyRuns.update`: idle before started stays unfinished; working → started; idle/done
  after started → finished reported once; missing state drops started runs and keeps
  unstarted; `error` finishes like any non-working state; finished runs remain and are not
  re-reported; `opened` clears finished only; `closeAll` returns panes and persists empty.
- `SelfModifyRuns.notice`: title with/without doing/session name, error suffix, `home` kind,
  body with/without message, duration rounding (`< 1 min` vs minutes), name filtering
  (equals task, no letters).
- `Pending` merge: pending rows come first, replace same-pane fetched rows, prune on 60 s /
  reported working|running|blocked / finished run; `sourceChanged` shows pending immediately
  and shortens poll to `starting_refresh`.
- `AgentList` state machine: unchanged agents+labels produce no `refresh`; loading/failed/
  loaded transitions; fetch nil outer → missing message; fetch inner nil → stopped message;
  warmup does a single fetch without polling; polling starts when rows are requested and
  stops on close; single-flight; hurry delay uses `min(interval, quickInterval)`.
- End-to-end with a fake `rex` script (or fixture-backed runner): full fetch pipeline
  ordering (blocked → working/running → done → other, tie-break sessionLabel then blockID),
  `only` saves 3 calls per excluded pane, message send two-step argv and 80 ms gap, close/
  mute/select/focus argv, self-modify `new` argv and pending → run handoff.

### 15.3 Acceptance checklist

- [ ] `[extensions.rex]` documented defaults exist and parse; clamping and throwing behavior
      match §7.1/§11.
- [ ] `findCLI` matches §3.1 (with verification note from §3.1 if adopted).
- [ ] Every argv matches §4 including `--autostart=false --timeout 3s` placement; `rex new`
      and close-all omit the prefix.
- [ ] Pure parsers match §6 exactly (fixtures from the reference tests pass).
- [ ] Rows render with the title/icon/right-meta/status-flag rules in §10.1.
- [ ] Root ordering: blank query shows finished self-modify then working/running at top;
      typed query respects `agents_last` and searches `title + " " + dir`; `toggle_agents`
      hides root rows and persists.
- [ ] `in_root = false` exposes `rex:agents`, with loading/failed/empty rows and search.
- [ ] Enter opens the message prompt with live terminal preview (1 s refresh, color/text
      mode per `colors`, both rows and key actions work).
- [ ] Send does `rex send` → 80 ms → `rex send-key enter`; ⌘↩ shows in Rex via app client
      select + focus + app activation; ⌘W closes the block and returns.
- [ ] Self-modify: pending row appears immediately, `rex new` reply fills its terminal,
      watch runs every 3 s over only those panes, finish posts notification with §13.4 text,
      click opens agent or launcher, mute and close-all follow §12/§13.
- [ ] All error strings in §14 match.

---

## 16. Port notes for maccer

The reference is Swift/AppKit with an embedded Lua bridge and a shared `AgentList` between
Rex and Herdr. maccer is Rust with GPUI frontends, a shared-service backend and no Lua. The
following are the decisions this port needs; none are settled by the reference alone.

### 16.1 Mechanical mapping

- **Subprocess + JSON:** replace `LuaPlugin.call("rex:agents", …)` with a `rex` module in Rust
  containing the argv builders and parsers as pure functions over `serde_json::Value` /
  typed structs. Keep the same seam so tests can feed recalled JSON fixtures and assert argv.
- **Runner:** an async process runner that captures stdout, optionally merges stderr, reads
  incrementally (or uses a generous pipe drain), returns `{ok: exit==0, stdout}`; argv only,
  stdin null. Apply the 3 s timeout by passing `--timeout 3s`; there is no host-side kill in
  the reference (a hung CLI is bounded by its own `--timeout`; consider a host timeout too).
- **Data types:** `Terminal`, `Agent` as in §5; state strings not an enum newtype (the
  vocabulary is open: `idle`, `working`, `blocked`, `done`, `error`, `running`, unknown).
- **Agent source seam:** mirror `AgentList.Source`/`Agent` with a source struct/trait so a
  future Herdr source can share polling, row building, prompt mode and output preview.
- **Settings:** map `[extensions.rex]` keys and `[search]`/`[keybinds]`/`[appearance]`/
  `[commands.symbols]` entries into maccer's config schema (naming and nesting are maccer's
  choice; see `docs/raymarch-ui-port-spec.md` for the UI-side tokens already planned).
- **Notifications:** macOS `UNUserNotificationCenter` via the app bundle; keep the identifier
  and userInfo-equivalent (`pane`) so click routing behaves the same. For non-bundled dev
  builds, keep the no-bundle guard.
- **Icon mapping:** port `HarnessLogo` only if maccer shows harness logos; otherwise keep the
  status symbol/colour rules and treat the logo table as optional.
- **UI surfaces:** root lead/last rows, a `rex:agents` list mode when `in_root=false`, and the
  message prompt with terminal preview. In shared-service mode decide whether agent polling
  and subprocesses live in the service (one poller for all frontends) or in each frontend;
  the reference is embedded-only. If served, the protocol needs agent row fields, prompt
  state and output updates.

### 16.2 Risks and things the reference leaves implicit

- **Wrong `rex` on `PATH`.** Verified on the reference host: Homebrew's `rex` is a task
  runner; the real CLI is bundled in `Rex.app`. `findCLI`'s order would pick the wrong one.
  Probe the candidate (for example `rex --autostart=false --timeout 2s whoami --json` parses
  and contains `api_revision`, or `--help` lists `api`/`block`/`session`) before accepting it,
  and document a `cli` override.
- **No cancellation of in-flight subprocesses.** Reference fetches can overlap a close or
  config change; results are dropped by state/generation checks. In Rust, cancellation tokens
  plus single-flight are natural; keep the "only refresh on actual change" rule to avoid UI
  churn.
- **Session view fan-out.** One `session.list`, one `session.view` per session, then three
  block calls per terminal. Large session counts multiply subprocesses; the reference has no
  batching. Consider one `api call session.list` + concurrent per-session calls as-is, or
  investigate whether Rex exposes a combined view (not used by the reference).
- **`updated_at` string compare** assumes a consistent timestamp format/offset from one
  server. If mixing hosts/offsets, parse RFC 3339 before comparing; call the deviation out.
- **`blob_read` UTF-8 byte accounting.** Offsets and lengths are UTF-8 bytes; never use
  Rust `String::len()` for characters. Keep `max_bytes` semantics (server counts JSON-encoded
  size in the reference; the CLI returns decoded `data` and the caller advances by
  `data.len()`).
- **Pane identity over session identity.** Runs and pending are keyed by block ID because a
  pane keeps its ID when its tab moves; legacy data has `session:` keys — preserve decoding
  compatibility (or migrate on load) if maccer persists the JSON in the same shape.
- **`--session` accepts full block IDs** (verified with the bundled CLI for `api call`, and
  used by close-all for `block close`). Confirm against the minimum Rex version maccer
  supports; otherwise resolve the session via `session.list`/`session.view` first.
- **`new` uses autostart and no timeout flag.** Do not accidentally add the global prefix;
  that would change the "start a headless server if needed" behavior.
- **Timing constants are load-bearing** for feel: 80 ms before Enter, 1 s output refresh,
  2 s/0.4 s list polling, 3 s watch. The 80 ms gap is a heuristic; an agent whose input box
  is slower can drop the Enter.
- **Security.** `cli` is a user-configured path; only execute if it is a file the user can
  execute. Never route user message text through a shell. The only data written to disk for
  this feature is the runs JSON; notifications carry the pane ID.

### 16.3 Open questions for maccer

1. Config naming: keep `[extensions.rex]` and `[search].agents_last`/`agent_folder` names for
   migration parity, or map to maccer's provider namespace?
2. Should agent polling run in the shared service (single poller, pushed to frontends) or in
   the embedded GPUI frontend (reference-equivalent)? What does the service protocol need to
   carry (rows, prompt overlay, terminal preview text + scroll)?
3. Does maccer already have (or plan) a notification surface for self-modify-style runs, and
   should `agent`/`pane` click routing be added with this feature?
4. Terminal preview rendering: reuse the existing preview pane with styled runs
   (`TerminalText`-equivalent for `vt`), or initially text-only (`colors = false`)?
5. Which harness logo set and icon pipeline to use for agent rows?
6. Minimum Rex CLI/API revision to support; whether to hard-fail or degrade when
   `block.method` / `blob_read` / `do client.tab.mute` are missing.
7. Should the pending self-modify start live here or remain out of scope until maccer has an
   `ai:self_modify`-style command? §13 is independent of the rest except for the shared
   watch/label hooks.

---

## Appendix A. Observed Rex reply samples (reference host)

Trimmed from the running server (`rex` 1.0.1, `api_revision` 31). Use for fixtures.

`api call session.list`:

```json
{"sessions":[{"session_id":"session:01a27552-00bb-716b-a364-c75c98ccab62","label":"eager-moor"}]}
```

`api call -s session:… session.view` (trimmed):

```json
{
  "revision": 18,
  "session_id": "session:01a27552-00bb-716b-a364-c75c98ccab62",
  "label": "eager-moor",
  "active_window_id": "window:01a27552-010a-7df2-8268-7be60231d8f5",
  "windows": [{
    "window_id": "window:01a27552-010a-7df2-8268-7be60231d8f5",
    "label": "Window 0231d8f5",
    "focused_block_id": "block:01a27552-00bc-7d0f-9c0b-1d718b66286b",
    "layers": [{
      "layer_id": "layer:…", "kind": "tiled", "bounds": [0, 0, 1, 1],
      "layout": { "rect": [0, 0, 1, 1], "split": { "…": "…" } },
      "blocks": [
        {
          "block_id": "block:01a27552-00bc-7d0f-9c0b-1d718b66286b",
          "label": "shell",
          "creator_name": "com.superlogical.terminal",
          "flavor": "com.superlogical.terminal.shell",
          "host_id": "6679d719-c16d-4136-b266-a218cc55dbef",
          "owner": "client:01a27556-b6e5-74c6-8f17-702e79e8a05e"
        }
      ]
    }]
  }]
}
```

`api call -s <session> block.method '{"block_id":B,"method":"program_status"}'`:

```json
{"records":[{"state":"working","app":"pi","effective_app":"pi",
  "updated_at":"2026-12-15T19:45:40.899121+08:00","owner":{"pid":50449,"name":"node"}}]}
```

`process` (trimmed):

```json
{"last_exit":null,
 "child":{"pid":47933,"user_id":0,"user":"root","name":"login","path":"/usr/bin/login"},
 "foreground":{"pid":50449,"user_id":501,"user":"srirajkavin","name":"node",
   "path":"/opt/homebrew/Cellar/node/26.0.0/bin/node",
   "invoked_path":"/opt/homebrew/bin/node","argv0":"pi",
   "cwd":"/Users/srirajkavin/Documents/maccer"},
 "ancestors":[{"pid":47934,"…":"…","name":"zsh","argv0":"-zsh","cwd":"/Users/srirajkavin/Documents/maccer"}],
 "home":"/Users/srirajkavin"}
```

`title`:

```json
{"title":"π - maccer","owner":{"pid":50449,"name":"node"}}
```

`format` with `{"trim":true,"format":"text","max_bytes":200}` (long output):

```json
{"content":"…","id":1,"total":31475}
```

`blob_read` schema: input `{id, offset, max_bytes}` → output `{id, data, total, eof}`;
`max_bytes` omitted/0 means 49152 (48 KiB), capped at 983040 (960 KiB); `data` may be shorter
than asked and never splits a character. Results kept ~5 minutes.

`client ls --json` (trimmed):

```json
{"clients":[
  {"client_id":"client:01a27556-b6e5-74c6-8f17-702e79e8a05e",
   "info":{"kind":"app","platform":"macos","name":"Rex","version":"1.0.0","label":"srirajkavin’s MacBook Air"},
   "session_ids":["session:…"]},
  {"client_id":"client:01a27987-7b67-77c8-8a7d-d33143a0e676",
   "info":{"kind":"cli","platform":"macos","name":"rex","version":"1.0.1"}}
]}
```

Block methods (from `rex block inspect <block> --json`; all take no input unless noted):

- `program_status`: output `{records: [{id?, state?, kind?, progress?, app?, effective_app?,
  title?, msg?, updated_at?, owner?}]}`. `state` is `idle|working|done|blocked|error`;
  `msg` is one line; `effective_app` is `app` or the nearest parent record's app.
- `process`: output `{last_exit, child, foreground, ancestors, home}`; `foreground` has `pid`,
  `user_id`, `user?`, `name`, `path?`, `invoked_path?`, `argv0?`, `script?`, `cwd?`.
- `title`: output `{title, owner?}`; `title` is `""` when none.
- `format`: input `{format?: "text"|"html"|"vt", trim?, unwrap?, max_bytes?, extra_*?}`
  (default `"text"`); output `{content, id?, total?, eof?}` (`id`/`total`/`eof` only when
  truncated / when `max_bytes` was set).
- `blob_read`: as above.

`rex --autostart=false --help` confirms global flags `--autostart` (default true),
`-C/--client`, `-S/--server`, `--timeout DURATION` (default 10s), `--color`,
`-v/--verbose`. `new` flags: `-c/--cwd`, `--keep-open`, `--shell`, `--interactive`,
`--env`, `--window`, `--json`. `send` flags: `-b/--block`, `-s/--session`, `-w/--window`.
`send-key` adds `--action press|release|repeat`. `focus`: `-s`, `-w`, `--wrap`.
`client ls --json` includes CLI clients too. `api call -s <selector>` accepts a session
label or ID per its help, and (observed) a full block ID, resolved to that block's session.

## Appendix B. Complete argv matrix (copy-paste ready)

Global prefix `G = ["--autostart=false", "--timeout", "3s"]`.

| Operation | argv (after CLI path) |
| --- | --- |
| list | `G + ["api","call","session.list"]` |
| view(S) | `G + ["api","call","-s",S,"session.view"]` |
| block method(S,B,method,args?) | `G + ["api","call","-s",S,"block.method",json({"block_id":B,"method":method,"args":args})]` |
| clients | `G + ["client","ls","--json"]` |
| send(S,B,T) | `G + ["send","-s",S,"-b",B,T]` |
| enter(S,B) | `G + ["send-key","-s",S,"-b",B,"enter"]` |
| close(S,B) | `G + ["block","close","-s",S,B]` |
| focus(S,B) | `G + ["focus","-s",S,B]` |
| mute(A,W) | `G + ["-C",A,"do","client.tab.mute","muted=true","window_id="+W]` |
| select(A,S,W) | `G + ["-C",A,"do","session.select","session_id="+S,"window_id="+W]` |
| new agent(dir, agentArgs) | `["new","self-modify","--cwd",dir,"--interactive","--json","--"] + agentArgs` |
| kill session(id) | `["session","kill",id]` |
| close pane by id(id) | `["block","close","-s",id,id]` |

`json(...)` is compact JSON with no spaces; `args` omitted when absent. The three read
methods omit `args`: `{"block_id":B,"method":"program_status"}`,
`{"block_id":B,"method":"process"}`, `{"block_id":B,"method":"title"}`. `format` and
`blob_read` include `args` with the objects shown in §8.
