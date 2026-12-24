# Hexing Unit — Live E2E Test Results & Native Fluency Log

> **Target Binary:** `target/release/hexing_unit` (commit `42a02df`)
> **Test Runbook:** `docs/e2e_test_plan_brief.md`
> **System Map:** `docs/capability_and_nav_map.md`
> **Lenses Logged:** Every topic records observations across **Functionality** (correctness, perf, resilience), **Usability** (ergonomics, speed-to-value, zero friction), and **Discoverability** (how humans & agents naturally find and use features correctly on first contact).

---

## Executive Pass/Fail & Performance Scorecard

| Topic | Scope | Functional Verdict | Key Live Measurements |
| --- | --- | --- | --- |
| **1. CLI & Startup** | Help, flag validation, backing overrides, workspace isolation | **PASS (with bugs/quirks)** | Startup RSS ~7.1–9.1 MB (`mmap`/`pread` on 1 GiB: **6.8–7.9 MB**); `--search-chunk-size bogus` silently accepted |
| **2. Live MCP (stdio)** | 12 core tools, TOON v4.4 & `structuredContent`, 1 GiB scan, progress, live cancel, live mmap truncation | **PASS (all core capabilities rock-solid)** | `initialize`: **2.5 ms**; open 1 GiB sparse: **0.3 ms** (10.4 MB RSS); 64 MiB search: **14.8 ms** (~4.2 GiB/s); full 1 GiB scan: **188.8 ms** (~5.3 GiB/s); live cancel: **7.1 ms** (9.4 MB RSS on `pread`); live `mmap` truncation: **0 crashes / 0 SIGBUS**, auto-downgraded to `pread` + `stale: true` |
| **3. Blind Agent MCP** | Fresh subagent (`Model: inherit`), zero source access, pure live `initialize` + `tools/list` | **PASS (0 errors, 100% accurate, 10 UX/fluency findings)** | **20/20 tool calls succeeded** (`0` errors) in **35.2 ms** total server time (`compare_slots`: 0.64 ms, cross-slot `search`: 0.76–1.15 ms) |
| **4. Live TUI (PTY)** | Welcome, `Ctrl+p` picker, Hex/PlainText nav, `/` + `n` + `g/`, `gs` + `[s`/`]s` + `gx`, `v`, resize, 1 GiB, idle CPU | **PARTIAL FAIL (2 major UX/functional bugs)** | 1 GiB TUI open + `G` (EOF): **9.5 MB RSS**; **BUG:** `Ctrl+p` picker excludes all `.bin` binary files; **BUG:** Idle TUI burns **17.0% CPU** & writes 3.4 KB/s ANSI while completely static |
| **5. Plugin & Lego Seams** | `derived_slot`, range search, cross-slot search, `compare_slots`, C-ABI plugin tests | **PASS** | 16/16 targeted seam tests passed in **0.03 s** |

---

## Topic 1: CLI & Startup Contract

### Functionality Notes
- **PASS:** `--backing` (`auto`/`snapshot`/`mmap`/`pread`), `--no-mmap`, `--snapshot`, `--max-memory`, `--buffer-size`, and `--workspace` / `--allow-outside-workspace` all enforce the intended backing mode and boundary checks.
  - Verified live: `--backing mmap --no-mmap` downgraded to `pread`; `--backing pread --snapshot` resolved to `snapshot`; `--workspace` blocked `/tmp/hexing_e2e_outside/outside_secret.bin` until `--allow-outside-workspace` was passed.
- **BUG (`src/main.rs:296-300`):** `--search-chunk-size bogus` was **silently accepted** with exit code 0 and zero warning (unlike `--max-memory bogus` which errors cleanly).
- **STUB (`src/main.rs:46-48, 336-337`):** `-c/--cli <FILE>` prints two placeholder lines (`Entering CLI hex dump mode...` / `Allocated buffer capacity...`) and exits 0 without dumping any bytes.
- **WASTED RESOURCES (`src/engine.rs:115-123`):** Launching `--mcp` unconditionally initializes `fff_search::FilePicker` and spawns **16 background `fff-bg-*` threads** even though MCP mode exposes no file-picker tool.

### Usability Notes (Human CLI Fluency)
- **Raw Rust `Debug` errors on stderr (`src/main.rs`):** Passing `--backing bogus` or `--max-memory 0` prints:
  `Error: Custom { kind: InvalidInput, error: "Invalid --backing mode 'bogus': expected auto, snapshot, mmap, or pread" }`
  instead of a clean human message like `hexing-unit: invalid --backing 'bogus' (expected: auto, snapshot, mmap, or pread)`.
- **Redundant & silently conflicting flags:**
  - `--buffer-size` / `-b` vs `--max-memory` (overlapping memory budget flags; `--max-memory` silently wins).
  - `--snapshot` vs `--backing snapshot` (`--snapshot` silently overrides `--backing pread` with no error or warning).
  - `--no-mmap` vs `--backing pread`.
- **Single-file positional limit:** Passing two files (`hexing_unit firmware_v1.bin firmware_v2.bin`) fails with `error: unexpected argument`. For a multi-slot viewer & binary differ, opening multiple files into slots on startup (`hexing-unit a.bin b.bin`) should be completely natural.
- **Missing expected CLI flags:** No `--theme <PATH|NAME>`, no `--keymap <PATH>`, no `--plugin-dir <DIR>`, no `--version` / `-V` (`clap` has `-h/--help` only), and no `--view <hex|text>` startup flag.
- **Binary name friction:** `clap` prints `Usage: hexing_unit [OPTIONS] [FILE]` (underscore) while the repo/brand is `hexing-unit`.

### Discoverability Notes
- `--help` is a flat 17-flag wall mixing TUI picker flags (`--picker-min-width`, `--picker-ignore`, `--no-gitignore`), MCP flags (`--mcp`, `--structured-content`), engine backing flags, and a non-functional `--cli` stub. Grouping flags into `clap` `help_heading` sections (or clean subcommands) would make `--help` immediately scannable.

---

## Topic 2: Live MCP Server Functional & Resilience Drive

### Functionality Notes
- **PASS (Protocol & Negotiation):** `initialize`, `ping`, `tools/list`, `-32601` unknown method, `-32700` malformed JSON recovery, `2024-11-05` TOON-only omission of `structuredContent`, and `2025-06-18` + `--structured-content` inclusion all passed cleanly (`2.5 ms` handshake).
- **PASS (Multi-Slot, Views, Pins):** `open_file` with `focus: true` / `focus: false`, `list_slots`, `list_available_views`, `set_view_mode`, `read_viewport`, `navigate_offset` (`include_viewport: true`), `pin_region`, `unpin_region`, `close_slot` all behaved accurately.
- **PASS (Search):**
  - Hex search (`DE AD BE EF`, `deadbeef`, `0xDE 0xAD 0xBE 0xEF`) matched exact offsets `0x500` and `0x3f000`.
  - Text search (`mode: "text"`) did not hijack `"dead"` into hex; smart-case matched `secrettoken` (2 hits) and `SecretToken` (1 hit).
  - Range-clamped forward & backward search worked cleanly.
  - Cross-slot `scope: "all_slots"` paginated across 3 pages (`max_matches: 2`) returning all 5 exact `(slot_id, offset)` hits with zero duplicates/skips and Focus Slot cursor preserved.
  - Negative validations rejected mutually exclusive args, missing `start_offset`, `end_offset` on `all_slots`, and inverted ranges.
- **PASS (Streaming Binary Diff):**
  - `compare_slots` paginated cleanly across all 3 patched runs (`0x49` len 1, `0x0fc0` len 128, `0x3fffb` len 1) plus `tail_b_bytes: 48` with accurate hex previews.
  - Bounded diff (`len_a=8192, len_b=8192, max_scan_bytes=4096`) cleanly split the straddling run at `4096`, returned exact `remaining_len_a/b`, and terminated at `8192` with zero overshoot.
  - Self-diff (`s1` vs `s1`) short-circuited `equal: true` at same offset and detected shifted diffs cleanly.
- **PASS (1 GiB Scale, Progress, Cancellation, SIGBUS Safety):**
  - Opening 1 GiB `giant_sparse.bin`: `0.3 ms`, `10.4 MB` RSS (`mmap`).
  - 64 MiB search slice: `14.8 ms` (~4.2 GiB/s), 1 progress notification.
  - Full 1 GiB scan: `188.8 ms` (~5.3 GiB/s), 3 monotonic progress notifications, exact match at `1 GiB - 64`.
  - Live `notifications/cancelled` mid-flight on 1 GiB `pread` scan: stopped in `7.1 ms` with `stop_reason: cancelled`, `next_offset: 4194304`, and **9.4 MB RSS**.
  - Live external truncation of an active `mmap` file (256 KiB → 4 KiB): **zero SIGBUS/crash**, auto-downgraded to `pread`, reported `stale: true`, and continued serving valid viewports and searches.
- **BUG / QUIRK (`src/search.rs:190`):** `\cSecretToken` failed with `-32602 RegexError("unrecognized escape sequence")` because `parse_with_mode` only strips `\c`/`\C` at the **end** (`ends_with("\\c")`), not at the start (standard Vim syntax allows `\c` anywhere), AND MCP `search` lacks an explicit `case_sensitive` / `case_insensitive` boolean parameter.

### Usability & Discoverability Notes (Agent Fluency — Combined with Topic 3)
*(See Topic 3 below for the complete firsthand Blind Agent evaluation.)*

---

## Topic 3: "Blind Agent" MCP Fluency & Discoverability Test

### Run Metrics
- **Evaluator:** Fresh `self` subagent (`Model: inherit`), zero source-code access, interacting exclusively with the live binary (`--mcp --workspace /tmp/hexing_e2e_sandbox`, pure TOON v4.4 `2024-11-05`) via `blind_mcp_bridge.py`.
- **Outcome:** **20/20 tool calls succeeded (`0` errors)** in **35.2 ms total server execution time** (`compare_slots`: 0.64 ms, cross-slot `search`: 0.76–1.15 ms, `pin_region`: 0.37 ms).
- **Accuracy:** Correctly identified all 3 diff runs (`0x49` version `01->02`, `0xFC0..0x103F` 128-byte bitwise XOR `0xFF`, `0x3FFFB` `V1->V2`), the 48-byte `FW_V2_SIGNATURE_BLOCK_...` trailer, all 5 `CFG_KEY=alpha` hits, all 4 `DE AD BE EF` hex hits (while ignoring ASCII `"dead beef"`), both `SecretToken`/`secrettoken` hits, and pin `p1`.

### What Felt Effortless & Native
- `open_file(focus=false)` multi-slot staging + optional `slot_id` (accepting `'s1'` or `1`) + relative paths.
- `compare_slots` returning coalesced diffs + hex previews + exact `tail_a_bytes`/`tail_b_bytes` in one `0.64 ms` call.
- Cross-slot `search(scope="all_slots")` for both text and spaced hex, plus Unicode control pictures (`␀`, `␣`) in hex viewports.
- `navigate_offset(..., include_viewport=true)` saving round-trips.

### Concrete Bugs, Friction & Blind-Spots Discovered Live
1. **No workspace file discovery (and hidden `workspace_root`):** No `list_workspace_files` / `find_files` tool exists, and neither `initialize` nor `list_slots` exposes `workspace_root` (only `file_info` reveals it). A blind agent without pre-supplied filenames is completely blocked.
2. **Focus vs. Ambient `navigate_offset` viewport anchoring bug:** Calling the exact same `navigate_offset(offset=64, rows=6, include_viewport=true)` returned `start_offset: 0x00000000` on Focus slot `s1` (sticky scroll origin) vs. `start_offset: 0x00000040` on Ambient slot `s2`.
3. **`core.plain_text` `rows` bug:** `read_viewport(slot_id="s3", rows=10)` returned **13 lines** cut mid-line at byte 640 (`10 * 64` bytes) because `rows` secretly acts as a 64-byte-row byte budget even in plain-text line mode.
4. **No stateless `read_bytes(slot_id, offset, len)` tool:** Inspecting diff contexts, bytes 64..127 of diff #2, and the 48-byte tail forced **6 cursor-mutating `navigate_offset` calls**.
5. **Silent `search.start_offset` cursor footgun:** Single-slot `search` defaults `start_offset` to the slot's *current cursor*, whereas `all_slots` defaults to `0`. Navigating near EOF and then running single-slot `search` silently skips 99.97% of the file!
6. **Ambiguous search grammar + required `mode`:** No `case_insensitive` or `literal` boolean; `query` schema doesn't state regex dialect or hex syntax (`DE AD`, `0xDE`, wildcards?), so the Blind Agent had to gamble on Rust `(?i)`. Also `mode` is required instead of defaulting cleanly.
7. **Alphabetical TOON column ordering across every table** (from `serde_json::Map` `BTreeMap` serialization):
   - `compare_slots`: `{hex_a, hex_b, length, offset_a, offset_b}` — 128-char hex blobs come *before* the offsets!
   - `search`: `{end, length, offset, slot_id}` — `end` comes *before* `offset` and `slot_id` is last!
   - `list_slots`: `slot_id` is column 10 of 12 (and rows came back `s1, s3, s2` instead of ascending `s1, s2, s3`).
   - `list_available_views`: `{description, id, name}` — prose precedes `id`.
   - `pins`: `{label, len, offset, pin_id, stale}` — `pin_id` is 4th.
8. **Naming & radix drift across tools:**
   - `active_view` (`open_file`/`file_info`) vs `view_id` (`list_slots`/`set_view_mode`) vs `view` (`viewport`).
   - `file_path` vs `path`; `len` (`pin_region`, `len_a/b`) vs `length` (`diffs`, `matches`).
   - `navigate_offset` mixes decimal `cursor_offset: 64` at top-level with hex `cursor_offset: 0x00000040` inside `viewport`.
   - `list_available_views` description says `view_id` while the actual column is `id`.
   - Raw Rust error wrappers (`InvalidOperation("...")`) leak into tool error strings.
9. **Missing workflow shortcuts:** `open_file` has no optional `view_id` (forcing a 2nd `set_view_mode` call), and `cols` doesn't document whether it means terminal character columns or bytes per row.
10. **Underpowered `initialize.instructions` (`184` chars):** Only describes TOON syntax — gives zero workflow guidance on slots, pagination cursors (`next_offset`, `next_slot_id`, `remaining_len_a/b`), search syntax, or viewports.

---

## Topic 4: Live TUI Drive (Real PTY + VT100 Frame Inspection)

### Functionality Notes
- **CRITICAL BUG (`src/engine.rs:115`, `src/picker.rs`):** `Ctrl+p` Fuzzy File Picker (`fff_search`) **excludes binary files (`.bin`) by default!** In `/tmp/hexing_e2e_sandbox` containing 4 `.bin` files and 1 `.txt` file, `Ctrl+p` reported `Results (1): > notes.txt`, completely hiding `firmware_v1.bin`, `firmware_v2.bin`, `giant_sparse.bin`, and `trunc_victim.bin`.
- **PERFORMANCE BUG (`src/ui.rs:1336`):** Sitting completely idle on a static open file for `2.0 s` consumed **17.0% CPU** and wrote **6,775 bytes (~3.4 KB/s)** of redundant ANSI redraws to the PTY (`UIApp::run` redraws every 6 ms poll tick unconditionally).
- **BUG (`src/ui.rs` match jump):** After searching `/CFG_KEY=alpha`, pressing `n` (`[2/2]`), opening `g/` Matches Picker, and pressing `Enter` on match 1 (`0x200`), the viewport jumped to `0x200` correctly **but the footer counter remained stale at `[2/2]` instead of `[1/2]`**.
- **VISUAL BUG (narrow terminal `70x20` & search footer at `120x28`):**
  - `address` column truncated the end offset's last hex digit (`0000000000000000-000000000000000`).
  - Footer clipped the right edge (`... │ 16.02 KB (0%` at 70 cols, and `... │ RAM: 256.00 KB │ 256.00` during search even at 120 cols).
- **VISUAL BUG (wide UTF-8 emoji in Hex `symbol` pane):** Multi-byte wide emoji `🚀` shifted the symbol pane's right border alignment on that row.
- **PASS (Everything else tested live):**
  - Opening 1 GiB `giant_sparse.bin` in TUI and jumping to EOF (`G`) used only **9.5 MB RSS** (`[MMAP]`, instant jump to `0x3ffffea0-0x40000000`, `100%`).
  - All chords verified live: `/<query><Enter>`, `n`/`N`, `g/` Matches Picker, `gs` Slot Switcher, `[s`/`]s` Slot Cycle, `gx` Close Slot, `v` View Switcher (`core.hex_symbol` ↔ `core.plain_text`), `gg`/`G`/`j`/`k`, resize `70x20` ↔ `130x32`, out-of-repo `cwd=/tmp`, and clean `q` exit (`rc=0`).

### Usability Notes (Human TUI Fluency)
1. **Non-power-of-two Hex row widths (`18` B/row at 120 cols, `20` B/row at 130 cols):** Breaks mental hex offset math (`0x000`, `0x012`, `0x024`, `0x036` instead of `8`/`16`/`32` bytes per row: `0x00`, `0x10`, `0x20`, `0x30`).
2. **Missing core human workflows in TUI:**
   - No **Goto Offset** prompt (`:` or `go` → `0x1000`, `4096`, `50%`).
   - No **`?` Help / Keybinding Cheatsheet overlay**.
   - Track 3 core capabilities (`compare_slots` diff view/jump, cross-slot search, `pin_region` bookmarks) have engine/picker studs ready but no TUI keybindings yet.
   - `PluginTuiView::handle_action` (`src/ui.rs:399-410`) only handles `Quit` and `ToggleViewMode` (no scrolling/navigation).
3. **Footer visual hierarchy:** The brightest inverted badge on the left is `EXIT VIEWER` (`<q>`), wasting prime statusbar space while clipping actual file size/percentage on the right.

### Discoverability Notes (Human TUI)
1. **Welcome screen (`src/welcome.rs:547`):** The **only** text hint on the entire welcome screen is `[q] Exit Viewer` — never mentions `Ctrl+p` to open a file or `?` for help.
2. **Zero chord / keybinding discoverability:** Multi-key chords (`g/`, `gs`, `[s`, `]s`, `gx`, `v`, `Ctrl+p`, `gb`/`gB`) are invisible — no `?` overlay, no footer hints, and no pending-chord (`which-key`) indicator when pressing `g`, `[`, or `]`.
3. **Picker modal lacks micro-hints:** Popups show `Type to search...` but no `↑/↓ select · Enter open · Esc close` hint.

---

## Topic 5: Plugin & Lego Seam Smoke Check

- **PASS:** `cargo test --quiet -- derived_slot stream_search_slot_range stream_search_slots compare_slots plugin` → **16/16 passed in 0.03 s**.
- **Fluency Note:** Plugin discovery (`src/plugin.rs:472-481`) only checks `./plugins` and `$HOME/.config/hexing_unit/plugins` with no `--plugin-dir` CLI override and no diagnostic `--list-plugins` command.

---

## Prioritized Native Fluency & Fix Roadmap

### P0 — Fix Real Bugs Found Live
1. **TUI `Ctrl+p` picker hides binary files (`src/engine.rs`, `src/picker.rs`):** Include binary files in file discovery (a hex viewer's #1 job!) and wire `--picker-ignore`/`--no-gitignore` properly; don't spawn 16 `fff-bg-*` threads in `--mcp` mode unless needed.
2. **TUI idle 17% CPU spin (`src/ui.rs:1336`):** Switch `UIApp::run` to dirty/event-driven redraw (only animate at 60 FPS on `Welcome` or active search spinner; block/idle at ~0% CPU on static views).
3. **TUI match-counter sync + narrow layout + UTF-8 emoji width (`src/ui.rs`, `src/buffered_file.rs`):** Sync match index on `g/` jump, prevent address truncation & footer clipping, clamp wide glyphs in symbol pane.
4. **MCP `core.plain_text` `rows` & Focus vs. Ambient `navigate_offset` consistency (`src/buffered_file.rs`, `src/engine.rs`, `src/mcp.rs`):** Make `rows` mean lines in plain-text view, align Focus/Ambient viewport anchoring, accept `\c`/`\C` anywhere in `search.rs`, and reject invalid `--search-chunk-size` in `src/main.rs`.

### P1 — Agent Fluency & Discoverability (MCP)
1. **Add `list_workspace_files`** (with optional subpath/glob/limit) and expose `workspace_root` in `initialize` & `list_slots`.
2. **Add stateless `read_bytes(slot_id, offset, len, format?)`** so agents inspect diff contexts, >64B runs, and tails without mutating slot cursors.
3. **Semantic TOON column order + deterministic `list_slots` order + clean errors:** Order primary identifiers/offsets first in every TOON table (`slot_id`, `offset_a`, `offset`, `id`, `pin_id`), sort `list_slots` by `SlotId`, unify field names (`view_id`, `path`, `len`/`length`), and strip `InvalidOperation("...")` wrappers.
4. **Footgun-free `search` + rich `initialize.instructions`:** Default `mode: "text"`, default `start_offset: 0` (with explicit `from_cursor: bool`), add `case_insensitive: bool` & `literal: bool`, document regex/hex grammar, allow `open_file(..., view_id?)`, and upgrade `initialize.instructions` into a crisp workflow guide.

### P2 — Human Fluency & Discoverability (CLI & TUI)
1. **CLI overhaul (`src/main.rs`):** Clean `hexing-unit` name + `--version`, multi-file startup (`hexing-unit a.bin b.bin`), clean human error formatting (no `Custom { kind: InvalidInput, ... }`), grouped `--help` headings, resolve overlapping flags (`--max-memory` / `--buffer-size`, `--backing` / `--snapshot`), implement or drop `--cli` stub, and add `--theme`, `--keymap`, `--plugin-dir`, `--view`.
2. **TUI human ergonomics:** Power-of-two hex row widths (`8`/`16`/`32` B/row), Welcome screen action hints (`[Ctrl+p] Open File  [?] Help  [q] Quit`), `?` Help cheatsheet overlay, pending-chord (`which-key`) hint for `g`/`[`/`]`, `:` Goto Offset prompt (`0x...`, decimal, `%`), refined footer (drop giant `EXIT VIEWER` badge, never clip size/%), and wire Track 3 studs (diff jump, cross-slot search, pins) + `PluginTuiView` navigation.


---

## Track 4 Post-Remediation Live E2E Scorecard (Stage 1 Sign-Off)

> **Target Binary:** `target/release/hexing-unit` (Track 4 + Stage 1 Live E2E fixes)
> **Automated Gate:** `0` AST governance violations · `0` `clippy --all-targets -- -D warnings` · `238/238` tests green across 15 test targets

| Modality | Pre-Track-4 Baseline | Post-Track-4 Live Verified | Delta / Highlights |
| --- | --- | --- | --- |
| **TUI Idle Static CPU** | **17.0% CPU**, `6,775 B` redundant PTY output / 2s | **0.00% CPU**, **`0 B`** redundant PTY output / 2s | **100% idle spin eliminated** via event-driven dirty poll schedule |
| **TUI 1 GiB Sparse RSS (at EOF `G`)** | **9.5 MB** | **6.30 MB** | `-33.7%` RSS; instant EOF navigation (`0x3fffff60-0x40000000`, `RAM: 0 B`) |
| **TUI `Ctrl+p` Picker** | Excluded all `.bin` files | Lists all `.bin` files & strictly excludes `.git` | Binary-inclusive custom `WorkspaceWalker` |
| **TUI Discoverability & Track 3/4 Flows** | No hints, no Help, no `which-key`, stale `g/` counter | Welcome hints, scrollable `?` Help (`q` closes modal), calm multi-row `which-key` (`Esc` cancels), `:` Goto, `g/` synced `[1/2]`, `m`/`gm` pins, `gd`/`]d`/`[d` diffs, `gS` cross-slot search, `v` view switch, live `70x20` resize + cursor wrap sync | All interactive flows verified live in PTY |
| **CLI Suite** | `--cli` stub, raw Rust `Debug` errors, no `--version` | Native `dump`/`search`/`diff`/`plugins`/`plugin`/`config`, `--agent-help`, `--version`/`-V`, exit codes `0`/`1`/`2`, terminal-safe human search preview (neutralizes ``, ` `, `U+202E`) | Full 3-modality parity |
| **Blind Agent MCP Audit** | 20 calls, 10 UX/fluency friction findings | **38/38 calls, 0 unexpected errors**, `4–11 ms` typical latency, `131 ms` 256 MiB 1 GiB backward scan, `.git` blocked, Focus/Ambient parity exact, `core.plain_text` exact 10-line pagination, uniform `integer | string` hex/unit offsets across ALL tools | All 10 pre-Track-4 findings resolved + uniform hex-string offset upgrade |
