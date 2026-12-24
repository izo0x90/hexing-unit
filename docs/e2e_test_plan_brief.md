# Hexing Unit — End-to-End Test Plan Brief (CLI, MCP & TUI)

> **Grounded in:** `docs/capability_and_nav_map.md`
> **Goal:** Execute real end-to-end verification against the compiled `hexing_unit` binary across CLI, MCP (live stdio + blind-agent mission), and TUI (real PTY + visual frame snapshots) — verifying every claimed capability **and** capturing concrete CLI / TUI / MCP fluency improvements for both humans and agents.

---

## Test Fixture Suite (Created in Temporary Sandbox `/tmp/hexing_e2e_sandbox`)

Before running Topics 1–5, generate a deterministic sandbox:
1. `firmware_v1.bin` (256 KiB): ELF-like header (`\x7fELF`), repeated markers (`CFG_KEY=alpha`, `DE AD BE EF`), structured binary blocks.
2. `firmware_v2.bin` (256 KiB + 48 B tail): Identical to `v1` except 3 patched regions (2-byte patch at `0x40`, 128-byte patch straddling `0x1000`, 1-byte patch near end) + 48-byte appended trailer.
3. `notes.txt` (16 KiB): Multi-line UTF-8 text with ASCII, Unicode, mixed-case tokens (`SecretToken`, `secrettoken`), and hex-looking words (`dead`, `beef`).
4. `giant_sparse.bin` (1 GiB sparse file via `truncate -s 1G` + magic markers written at `0x0`, `512 MiB`, and `1 GiB - 64`): Verifies `PagedPread` / `Mmap` streaming, low RSS, and budget/timeout slicing.
5. `outside_secret.bin` (placed outside sandbox root): Verifies workspace boundary enforcement.

---

## Topic 1: CLI & Startup Contract

### 1.1 Help Output, Flag Consistency & Error Handling
- **Steps:**
  1. Run `hexing_unit --help` and capture exact output.
  2. Test invalid `--backing bogus`, `--max-memory 0`, `--max-memory not_a_size`, `--buffer-size 0`, `--search-chunk-size bogus` (observe whether invalid chunk size silently passes!).
  3. Test conflicting/overlapping flags: `--backing pread --snapshot`, `--max-memory 64MB --buffer-size 128MB`.
  4. Test `--cli firmware_v1.bin` and `--cli` (without file) to document current stub behavior.
- **Assertions:** Exit codes, stderr clarity, and exact backing/memory resolution.
- **Human Fluency Notes to Log:** Flag redundancy (`--buffer-size` vs `--max-memory`, `--snapshot` vs `--backing snapshot`, `--no-mmap`), binary name (`hexing_unit` vs `hexing-unit`), multi-file startup support, `--cli` stub fate.

### 1.2 Workspace Boundary & Backing Mode Startup
- **Steps:**
  1. Launch `--mcp --workspace <sandbox>` and attempt `open_file` on `outside_secret.bin` (expect refusal) vs `--allow-outside-workspace` (expect success).
  2. Launch `--mcp --backing snapshot`, `--backing mmap`, `--backing pread`, `--no-mmap` on `firmware_v1.bin` and `giant_sparse.bin`; verify `file_info` reports the exact resolved backing and stays within RAM cap.
  3. Launch from a different `cwd` (`/tmp`) to verify whether theme loading (`./assets/shades_of_purple.vim`) degrades silently.

---

## Topic 2: Live MCP Server Functional & Resilience Drive (Real Binary over `stdin`/`stdout`)

Run a live Python JSON-RPC 2.0 harness against `target/release/hexing_unit --mcp --workspace <sandbox>` (testing both default TOON-only `2024-11-05` and `--structured-content` with `2025-06-18`).

### 2.1 Protocol Lifecycle & Discovery
- **Steps:**
  1. Send `initialize`, `ping`, `tools/list`, unknown method (`foo/bar`), malformed JSON line.
  2. Inspect exact `instructions` string and all 12 tool schemas in `tools/list`.
- **Assertions:** Valid JSON-RPC responses, exact 12 core tools, `-32700` parse error, `-32601` method not found, clean recovery on subsequent valid request.

### 2.2 Multi-Slot Lifecycle, Views & Pinned Regions
- **Steps:**
  1. `file_info` while empty (`file_open: false`, `is_derived: false`).
  2. `open_file` `firmware_v1.bin` (`focus: true` → `s1`), `firmware_v2.bin` (`focus: false` → `s2`), `notes.txt` (`focus: false` → `s3`).
  3. `list_slots` → verify focus stays on `s1`, RAM totals accurate, tabular TOON format valid.
  4. `list_available_views`, `set_view_mode("core.plain_text", slot_id="s3")`, `read_viewport(slot_id="s3", cols=80, rows=20)`, `navigate_offset(slot_id="s1", offset=0x40, include_viewport=true)`.
  5. `pin_region(slot_id="s1", offset=0, len=64, label="elf_hdr")` → verify `p1` in `file_info` and `list_slots` → `unpin_region(slot_id="s1", pin_id="p1")`.
  6. `close_slot(slot_id="s3")` → verify remaining slots and RAM drop.

### 2.3 Single-Slot, Range-Clamped & Cross-Slot Resumable Search
- **Steps:**
  1. Single-slot hex search (`mode: "hex"`, `query: "DE AD BE EF"` and `"deadbeef"` and `"0xDE 0xAD"`).
  2. Single-slot text search on `notes.txt`: verify `mode: "text"` does NOT hijack `"dead"` into hex, and verify case rules (`\c`/`\C`/smart-case).
  3. Range-clamped search (`start_offset`, `end_offset`) both `forward` and `backward`.
  4. Cross-slot `scope: "all_slots"` and `scope: "slots"` with small `max_matches: 2` → paginate using `resume_slot_id = next_slot_id`, `start_offset = next_offset` until `done: true`; verify zero duplicates/skips and Focus Slot cursor unchanged.
  5. Strict validation negative tests: `slot_id` + `slot_ids` together, `resume_slot_id` without `start_offset`, `end_offset` with `all_slots`, inverted range.

### 2.4 Streaming Binary Diff (`compare_slots`) & Bounded Pagination
- **Steps:**
  1. `compare_slots(slot_a="s1", slot_b="s2", max_diffs=1, preview_bytes=16)` → paginate until `done: true`; verify all 3 patched runs, exact `hex_a`/`hex_b` previews, and `tail_b_bytes == 48`.
  2. Bounded diff (`offset_a=0, len_a=8192, offset_b=0, len_b=8192, max_scan_bytes=4096`) → resume with `next_offset_a/b` and `len_a=remaining_len_a, len_b=remaining_len_b`; verify zero overshoot past `8192`.
  3. Self-diff (`slot_a="s1", slot_b="s1"`) at equal offsets (`equal: true`) and shifted offsets (`offset_a=0, offset_b=64`).
  4. Negative validation: `max_diffs: 0`, `preview_bytes: 65`, missing `slot_b`, unknown `slot_a`.

### 2.5 Giant File (1 GiB), Live Progress, Live Cancellation & Mid-Scan Truncation
- **Steps:**
  1. Open `giant_sparse.bin` (verify auto-picks `Mmap` or `PagedPread`, RSS stays low via `/proc/<pid>/status`).
  2. Run `search` on `giant_sparse.bin` with `_meta.progressToken` and `max_scan_bytes: 67108864` (64 MiB) → verify monotonic `notifications/progress` frames + exact `next_offset` resumption + wall-clock latency.
  3. Send `notifications/cancelled` mid-flight on a 1 GiB scan → verify prompt `stop_reason: "cancelled"` and clean continuation cursor.
  4. Externally truncate a live `Mmap` file mid-session and call `read_viewport` / `search` / `compare_slots` → verify zero crash/SIGBUS, `stale: true`, and graceful `PagedPread` downgrade.

---

## Topic 3: "Blind Agent" MCP Fluency & Discoverability Test

### 3.1 Zero-Source-Code Agent Mission
- **Steps:**
  1. Spawn a fresh subagent given **ONLY**:
     - The raw `initialize` + `tools/list` JSON output from the live server (zero source code access).
     - A realistic reverse-engineering prompt: *"Inside `/tmp/hexing_e2e_sandbox`, inspect `firmware_v1.bin`, `firmware_v2.bin`, and `notes.txt`. Find every byte difference between v1 and v2, locate all occurrences of `DE AD BE EF` across the files, and summarize what changed."*
  2. Execute every tool call the blind agent requests against the live server and feed back the exact raw TOON v4.4 responses.
- **Agent Fluency Metrics to Log:**
  - Total tool calls & wasted/failed calls (and *why* each failed).
  - Did the agent naturally discover how to open multiple files with `focus: false`?
  - Did the agent naturally paginate `compare_slots` and cross-slot `search` without guessing wrong param names?
  - Did `MCP_TOON_INSTRUCTIONS` and tool descriptions bias the agent toward the cleanest, lowest-token path?
  - Where did missing tools (e.g. workspace file listing) or terse error messages create friction?

---

## Topic 4: Live TUI Drive (Real PTY + Visual Frame Audit)

Build a reusable scratch PTY harness (`scratch/tui_pty_driver.py`) with a lightweight VT100/ANSI screen buffer that spawns the real `target/release/hexing_unit` binary inside `pty.openpty()` at multiple terminal sizes (`80x24`, `120x35`, `160x45`).

### 4.1 Welcome Screen, Startup & Idle Resource Profile
- **Steps:**
  1. Launch `hexing_unit --workspace <sandbox>` (no file) at `120x35` and `80x24`.
  2. Capture rendered screen frames at `t = 0.5s` and `t = 1.5s`.
  3. Measure idle CPU% and RSS over 2 seconds (verifying the ~166 FPS redraw issue).
  4. Test `Ctrl+p` from Welcome → verify file picker opens, preview renders cleanly, `Enter` loads `firmware_v1.bin`.
- **Human Fluency Notes to Log:** ASCII logo proportion at 80×24 vs 120×35, missing onboarding hints on Welcome screen, startup crispness.

### 4.2 Core Hex & Plain Text Navigation & Viewport Rendering
- **Steps:**
  1. Launch `hexing_unit firmware_v1.bin` at `80x24`, `120x35`, and `160x45`; capture frames.
  2. Drive keys: `l`, `j`, `k`, `h`, arrows, `Ctrl+d`, `Ctrl+u`, `G`, `gg`, `gb`, `gB`.
  3. Trigger live `SIGWINCH` resize (`120x35` → `80x24` → `160x45`) and verify zero visual corruption/border bleed.
  4. Press `v` → verify View Switcher picker renders, switch to `Plain Text Viewer`, test scrolling, switch back to `Hex Viewer`.
- **Human Fluency Notes to Log:** Status bar legibility (current `EXIT VIEWER` prominence!), address/hex/ASCII spacing, cursor visibility, missing goto-offset & `?` help.

### 4.3 Interactive Search, Match Picker & Multi-Slot Workflow
- **Steps:**
  1. Press `/`, type `CFG_KEY`, press `Enter` → capture search highlight rendering & footer match counter.
  2. Press `n`, `N`, then `g/` (Matches Picker) → navigate with `Ctrl+n`/`Ctrl+p`, confirm with `Enter` → verify jump.
  3. Press `/` and test hex search `de ad be ef` → verify match highlight.
  4. Press `Ctrl+c` → verify search highlights clear cleanly.
  5. Press `Ctrl+p`, open `firmware_v2.bin` and `notes.txt` → test `]s`, `[s`, `gs` (Slot Switcher preview), `gx` (Close Slot → MRU promotion).
  6. Test `q` quit → verify clean exit code `0`, alternate screen restored, terminal sane.

### 4.4 Large File (1 GiB) TUI Feel
- **Steps:**
  1. Launch `hexing_unit giant_sparse.bin` in PTY; measure time-to-first-frame, `G` (jump to 1 GiB EOF), `gg`, `/` search + `Ctrl+c` cancel, and peak RSS.

---

## Topic 5: Plugin & Lego Seam Smoke Check

### 5.1 Built-in & Plugin Discovery Paths
- **Steps:**
  1. Verify `PluginManager` built-ins (`core.hex_symbol`, `core.plain_text`) match between TUI `v` switcher and MCP `list_available_views`.
  2. Verify behavior when `./plugins` is missing vs empty vs contains non-library files (zero errors/noise).
  3. Confirm documented Lego gaps to schedule into Track 4/5 (`PluginTuiView` cursor/scroll handling, mutable host callback for plugin `open_derived_slot`, TUI wiring for cross-slot search / `compare_slots` / `pin_region`).

---

## Deliverable From Executing This Brief
When Topics 1–5 are executed, produce a concise **Test & Fluency Report** with:
1. **Pass / Fail Matrix** for every subtopic (with real benchmark numbers: 1 GiB open/search/diff latency, RSS, idle CPU%).
2. **Ranked Bug List** (anything broken in the real binary).
3. **Prioritized Native Fluency Upgrade Plan** split cleanly into:
   - **CLI Cleanup** (consistent flags, multi-file open, `--cli` fate, theme/keymap/plugin-dir flags)
   - **TUI Human Fluency** (Welcome & logo sizing, status bar redesign, `?` help overlay, goto-offset `:`, cross-slot search & diff UI, idle CPU fix)
   - **MCP Agent Fluency** (self-teaching `initialize` instructions, schema/error nudges, workspace file discovery, zero-wasted-turn defaults)
