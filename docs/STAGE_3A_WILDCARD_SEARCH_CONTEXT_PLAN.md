# Stage 3A Plan: Masked Hex Wildcard Search + Match Context Chunking + Per-Slot Search History

> **Status:** LOCKED (Amended after 3-Auditor Adversarial Plan Review — Step 3 Complete)  
> **Target Crate:** `hexing_unit` (Core Engine + CLI + Pure-TOON v4.4 MCP + TUI)  
> **Dependencies:** Zero new third-party crates (reuses `regex::bytes::Regex` `memmem` SIMD prefilter, SWAR `u64` nibble scanning, and `BackingReadHandle::read_at_guarded`).

---

## 1. Mission & Architectural Principles

Stage 3A upgrades `hexing-unit`'s search and inspection loop across all 3 modalities (TUI, CLI, Pure-TOON MCP) while preserving our core invariants:
- **10 GiB-scale SIGBUS-safe streaming:** Zero regressions in steady-state RSS, chunked `Mmap`/`PagedPread` eviction, cancel/timeout responsiveness, or truncation downgrade.
- **Single Source of Truth:** One parser/matcher (`src/hex_pattern.rs`), one guarded context reader + history ring (`src/search_context.rs`), and Focus/Ambient-aware `FileEngine` accessors driving TUI, CLI, and MCP identically.
- **Zero Breaking Changes:** Default `search` calls (`context_bytes == 0` / omitted) keep byte-for-byte identical TOON table columns and `structuredContent` JSON. All existing `ParsedSearchQuery` callers continue to compile and pass.
- **Headless Core Decoupling:** `src/hex_pattern.rs` and `src/search_context.rs` have zero dependencies on MCP, CLI, or Ratatui, and are registered in `is_core_headless` in `tests/ast_governance.rs`.
- **Strict AST Governance & Safety:** Zero `.unwrap()`/`.expect()` in production `src/`, bounded fallible allocations (`try_reserve_exact`), `<= 1000` eSLOC per module (`<= 2500` for `ui.rs`), `<= 60` eSLOC / `<= 35` stmts / `<= 4` nesting per function, named `const`s for all thresholds.

---

## 2. Module Map & Verified AST eSLOC Budgets

Measured current eSLOC baselines -> planned Stage 3A deltas:

| File | Baseline eSLOC | Limit | Stage 3A Role & Delta Discipline |
|---|---|---|---|
| `src/hex_pattern.rs` *(new)* | 0 | 1000 | Masked hex constants, parser, normalizer, smart anchor selector, SIMD-anchored + SWAR `u64` nibble-masked `MaskedHexPattern`, `CompiledSearchMatcher`, `MatchStep` (~320 eSLOC) |
| `src/search_context.rs` *(new)* | 0 | 1000 | Context/history constants, `MatchContext`, `ContextReadResult`, `SearchHistoryEntry`, `SearchHistory`, fallible `try_reserve_exact` guarded reader helpers (~280 eSLOC) |
| `src/config.rs` | 992 | 1000 | **+1 line only:** `pub history: crate::search_context::SearchHistory` on `GrepSearchState` (all new Stage 3A constants live in `hex_pattern.rs` & `search_context.rs`) |
| `src/search.rs` | 777 | 1000 | Wire `CompiledSearchMatcher` into `ParsedSearchQuery`, delegate hex/auto-wildcard parsing to `hex_pattern.rs`, enrich `GrepSearchResult` metadata, delegate `execute_search` to `stream_search_compiled_range` |
| `src/search_stream.rs` | 877 | 1000 | Replace `&Regex` with `&CompiledSearchMatcher`; `sanitize_budget_for_matcher` bumps `chunk_bytes >= 2 * min_overlap`; handle `MatchStep::{Found, None, Cancelled, TimedOut}` |
| `src/cross_slot.rs` | 376 | 1000 | Compile `CompiledSearchMatcher` once across slots; emit `slot_stats: Vec<CrossSlotScanStat>` per scanned slot for accurate per-slot history recording |
| `src/engine.rs` | 884 | 1000 | Tiny hooks only: record history in `poll_search_results`, `search_sync`, `search_slot_sync` via `engine_cross_slot.rs` helpers |
| `src/engine_cross_slot.rs` | 548 | 1000 | Single-source Focus/Ambient `slot_grep_state_ref`/`mut`, `record_slot_search_history`, `slot_search_history`, `clear_slot_search_history`, `read_slot_context`, batch `read_match_contexts` |
| `src/toon.rs` | 609 | 1000 | Add `ToonWriter::write_cell_opt_u64(&mut self, value: Option<u64>)` (~8 lines) |
| `src/mcp_schemas.rs` | 805 | 1000 | Add `context_bytes` to `search`; add `read_context` and `search_history` schemas + strict parsers; add both to `is_core_tool_name` |
| `src/mcp_toon.rs` | 614 | 1000 | Conditional `context_bytes`/`ctx_*` on `StreamSearchDto` & `CrossSlotSearchDto` (`skip_serializing_if`); `ReadContextDto`; `SearchHistoryRowDto`/`SearchHistoryDto`; `search_history_total` + `search_history` on `SlotInfoDto` & `EmptyFileInfoDto` |
| `src/mcp_tools.rs` & `src/mcp_cross_slot.rs` & `src/mcp.rs` | 380 / 280 / 901 | 1000 | `mcp.rs`: +2 dispatch lines only (`read_context`, `search_history`). `mcp_tools.rs`: implement `tool_read_context`, `tool_search_history`, wire Focus-safe history into `build_slot_info_response`. `mcp_cross_slot.rs`: batch context enrichment for single & multi-slot `search` |
| `src/cli.rs` & `src/cli_ops.rs` & `src/main.rs` | 861 / 501 / 460 | 1000 | `cli.rs`: `-C/--context-bytes` on `SearchArgs`, `ContextArgs` struct (`-o` required, `-B`, `-A`, `-f`). `cli_ops.rs`: pre-compile matcher once, streaming human `search -C`, capped buffered `toon`/`json`, `run_context_command`. `main.rs`: `Command::Context` dispatch passing `app_config.mcp.max_read_bytes` |
| `src/capabilities.rs` | 310 | 1000 | Update `CORE_CAPABILITIES`, `render_cli_human_footer`, and `render_mcp_instructions` for wildcards, `context_bytes`, `read_context`, and `search_history` |
| `src/ui.rs` & `src/ui_overlays.rs` | 2483 / 833 | 2500 / 1000 | `ui.rs`: +8 lines (`search_history_cursor`/`draft` fields + dispatch to helper + `_ => true` key isolation in `handle_search_prompt_action`). `ui_overlays.rs`: `cycle_search_prompt_history` helper (deduped consecutive queries, `MoveCursorUp`/`MoveCursorDown`) |
| `tests/` | — | — | Comprehensive unit, streaming boundary, TOON-oracle roundtrip, MCP protocol, and CLI integration tests |

---

## 3. Feature 1: Masked Hex Wildcard Search (`src/hex_pattern.rs`)

### 3.1 Constants & Grammar
- Named constants in `src/hex_pattern.rs`:
  - `pub const MAX_HEX_PATTERN_BYTES: usize = 2048;`
  - `pub const HEX_EXACT_MASK: u8 = 0xFF;`
  - `pub const HEX_HIGH_NIBBLE_MASK: u8 = 0xF0;`
  - `pub const HEX_LOW_NIBBLE_MASK: u8 = 0x0F;`
  - `const HEX_NIBBLE_SHIFT: u32 = 4;`
  - `const NIBBLE_SWAR_LANES: usize = 8;`
  - `const SWAR_LSB_MASK: u64 = 0x0101_0101_0101_0101;`
  - `const SWAR_MSB_MASK: u64 = 0x8080_8080_8080_8080;`
  - `const NIBBLE_CANCEL_BLOCK_BYTES: usize = 4096;`
- **Tokenization in `QueryMode::Hex`** (delimiters: ASCII whitespace, `:`, `,`):
  - Before splitting, split around `\x`/`\X` while **preserving the `\x` prefix** on its token (never blind `.replace("\\x", " ")`!). That way `\x48\x??` cleanly becomes `["\x48", "\x??"]`, while bare `"\x"` or odd `"\x?"` / `"\x4"` is **strictly rejected** just like bare `"0x"` and `"0x?"`!
  - Per token:
    - If raw token is literally `"?"` (no `0x`/`\x` prefix): accepted as full-byte wildcard `(0x00, 0x00)` (IDA/x64dbg ergonomics).
    - Otherwise strip optional `0x`/`0X`/`\x`/`\X` prefix; stripped remainder MUST be non-empty and even-length; every char MUST be `[0-9a-fA-F?]`.
    - Each 2-char pair `(hi, lo)` compiles to:
      - exact `hi` -> `val |= h << 4; mask |= 0xF0`
      - exact `lo` -> `val |= l; mask |= 0x0F`
      - `'?'` contributes `0` to both `val` and `mask`.
  - **Hard Validations:**
    - Reject empty pattern (`Error::InvalidOperation`).
    - Reject `bytes.len() > MAX_HEX_PATTERN_BYTES` (`2048`).
    - Reject all-wildcard patterns where every byte has `mask == 0x00` (`Error::InvalidOperation("Hex pattern must contain at least one concrete hex nibble")`).
  - **Canonical normalized string:** lowercase space-separated 2-char pairs (e.g. `"48 8b ?? 4? c3"`).

### 3.2 `QueryMode::Auto` Safe Detection (TUI `/` and `gS`)
- Preserves existing guard: `opts.mode == QueryMode::Auto && forced_case.is_none() && opts.case_insensitive.is_none()`.
- Exact space-separated hex (`"49 6d 70"`, `"ff"`) and exact `\xNN` escapes (`"\xff\xd8"`) work identically to before.
- **Wildcard `\x` sequence auto-detection:** If query starts with `\x`/`\X` and consists **solely** of valid `\xHH` / `\x??` / `\xH?` / `\x?H` tokens (with at least one concrete hex nibble), parse as `MaskedHexPattern` (fixes `\x48\x??` corruption!).
- **Space-separated wildcard auto-detection:** Triggered **if and only if**:
  1. `>= 2` whitespace-separated tokens,
  2. Every token has `len == 2` with chars in `[0-9a-fA-F?]` (NO standalone `?` in `Auto` mode — keeps `a? b?`, `ab ?`, `??` as text/regex!),
  3. At least ONE token is a concrete 2-hex-digit byte `[0-9a-fA-F]{2}` (prevents hijacking `0? 1?` or `a? b?` regexes!).

### 3.3 Cancel-Responsive, Zero-Panic SIMD & SWAR Matcher
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchStep {
    Found(usize, usize),
    None,
    Cancelled,
    TimedOut,
}

#[derive(Debug, Clone)]
pub enum CompiledSearchMatcher {
    Regex(regex::bytes::Regex),
    MaskedHex(MaskedHexPattern),
}
```
- **Smart Anchor Selection:**
  1. Scan `masks` for maximal contiguous runs of `HEX_EXACT_MASK` (`0xFF`).
  2. Pick longest run; break ties by preferring **fewer common padding bytes (`0x00` / `0xFF`)**, then earliest offset. Compile anchor bytes to literal `regex::bytes::Regex` (SIMD `memchr`/`memmem` inside `regex`).
  3. Pre-store `verify_ops: Vec<(usize, u8, u8)>` for all indices outside `[anchor_offset..anchor_offset + anchor_len)` where `mask != 0x00`.
  4. Fallback when NO byte has `mask == 0xFF`: `HexAnchor::NibbleByte { offset, value, mask }`, picking a non-zero-mask byte whose masked nibble is neither `0x0` nor `0xF` (if one exists) to minimize false hits on `0x00`/`0xFF` padding.
- **Mathematically Panic-Free `find_in_range`:**
  - Given `(haystack, start_local, accept_end_local, cancel_token, deadline)`:
  - `let slice_end = haystack.len().min(accept_end_local.saturating_add(pat_len.saturating_sub(1)));`
  - `let bounded = &haystack[..slice_end];`
  - `let tail_after_anchor = pat_len - anchor_offset;`
  - `let Some(max_hit) = bounded.len().checked_sub(tail_after_anchor) else { return MatchStep::None; };`
  - `let Some(mut search_pos) = start_local.checked_add(anchor_offset) else { return MatchStep::None; };`
  - **`ExactRun` loop:** `while search_pos <= max_hit`:
    - Every `SEARCH_CANCEL_CHECK_MASK` (4096) mismatch retries, check `cancel_token` / `deadline` -> `Cancelled` / `TimedOut`.
    - `let Some(m) = finder.find_at(bounded, search_pos) else { return MatchStep::None; };`
    - `let hit = m.start(); if hit > max_hit { return MatchStep::None; }`
    - `let cand = hit - anchor_offset;` (guaranteed `cand >= start_local`, `cand < accept_end_local`, `cand + pat_len <= bounded.len()`).
    - Verify `verify_ops` against `&bounded[cand..cand + pat_len]`; on match return `MatchStep::Found(cand, cand + pat_len)`; else `search_pos = hit + 1`.
  - **`NibbleByte` SWAR `u64` loop:**
    - Scans `search_pos..=max_hit` in 8-byte `u64::from_ne_bytes` chunks (`let x = (word & mask_splat) ^ val_splat; let has_hit = x.wrapping_sub(SWAR_LSB_MASK) & !x & SWAR_MSB_MASK;`), checking `cancel_token` / `deadline` every `NIBBLE_CANCEL_BLOCK_BYTES` (4096 bytes) so cancellation is instant even on 10 GiB files with zero matches!
- **Overlap & Chunk Budget Sanitization (`search_stream.rs`):**
  - `sanitize_budget_for_matcher(mut budget, min_overlap)`:
    1. `chunk_bytes`: `0 -> DEFAULT_STREAM_CHUNK_BYTES`, clamp `<= MAX_STREAM_CHUNK_BYTES`, then `chunk_bytes = chunk_bytes.max(min_overlap.saturating_mul(2).max(1)).min(MAX_STREAM_CHUNK_BYTES)`.
    2. `overlap_bytes`: clamp caller value to `chunk_bytes / 2`, then `overlap_bytes = overlap_bytes.max(min_overlap)`.
  - `execute_search` in `src/search.rs` delegates to `stream_search_compiled_range` over `BackingReadHandle::from_shared_bytes` so legacy buffer search shares exact overlap and wildcard semantics.

### 3.4 Backwards Compatibility on `ParsedSearchQuery`
- `pub matcher: Option<CompiledSearchMatcher>`, `pub normalized_hex: Option<String>`, plus `pub fn is_empty(&self) -> bool` and `pub fn is_match(&self, bytes: &[u8]) -> bool`.
- `pub regex: Option<regex::bytes::Regex>` stays populated for `Regex` and exact (non-wildcard) `Hex` queries; `None` for wildcard hex queries.
- All internal callers (`search.rs`, `search_stream.rs`, `cross_slot.rs`, `cli_ops.rs`) migrate to `parsed.matcher` / `parsed.is_empty()`.

---

## 4. Feature 2: Match Context Chunking (`src/search_context.rs`)

### 4.1 Constants & Core Types
- `pub const MAX_SEARCH_CONTEXT_BYTES: usize = 512;`
- `pub const MAX_SEARCH_CONTEXT_MATCH_BYTES: usize = 256;`
- `pub const DEFAULT_READ_CONTEXT_BEFORE: usize = 64;`
- `pub const DEFAULT_READ_CONTEXT_AFTER: usize = 64;`
- `pub const MAX_CLI_BUFFERED_CONTEXT_BYTES: usize = 16 * 1024 * 1024;`
- `pub const MAX_SEARCH_HISTORY_PER_SLOT: usize = 32;`
- `pub const SLOT_INFO_SEARCH_HISTORY_LIMIT: usize = 8;`
- `pub const MAX_SEARCH_HISTORY_QUERY_BYTES: usize = 512;`

### 4.2 Safe Context Readers (Zero Underflow, Fallible Allocation, Batch Fast Path)
1. **Shared fallible reader `read_handle_slice_into(handle, offset, len, buf: &mut Vec<u8>)`:**
   - Clears and resizes reusable `buf` using `try_reserve_exact` (never panics on OOM), reads in bounded chunks via `handle.read_at_guarded`, truncates to actual bytes read.
2. **Match context extraction (`compute_match_context_window` + batch `FileEngine::read_match_contexts`):**
   - Never clamps with a stale `file_size` before subtraction!
   - `ctx_start = match_start.saturating_sub(context_bytes as u64)`
   - `leading_len = match_start.saturating_sub(ctx_start)`
   - `capped_match_len = match_end.saturating_sub(match_start).min(MAX_SEARCH_CONTEXT_MATCH_BYTES as u64)`
   - `desired_len = (leading_len + capped_match_len + context_bytes as u64) as usize` (statically bounded `<= 1280` bytes).
   - **MCP single-slot & multi-slot batch path:** `FileEngine::read_match_contexts(slot_id, &[(u64, u64)], context_bytes)` probes freshness **once per slot**, checks `slot.find_pinned_slice` per match, clones handle **once**, and reuses a **single scratch `Vec<u8>`** across all matches on that slot! In multi-slot search, caches/reuses per unique `slot_id`.
   - Encodes actual read `&bytes` cleanly (`ctx_hex = encode_hex_lower`, `ctx_ascii = printable_ascii_preview`), handling mid-scan file truncation safely without assuming `bytes.len() >= match_len`.
3. **Dedicated `read_context` (`FileEngine::read_slot_context` & CLI `read_context_from_handle`):**
   - Converts `before_bytes` and `after_bytes` via `usize::try_from`, validates `before.checked_add(after) <= Some(max_read_bytes)` BEFORE allocation.
   - Omitted MCP `offset` resolves via `engine.resolve_slot_cursor_offset(slot_id)` (syncing focus cursor + clamping to live `file_size`).
   - If `anchor_offset > file_size`: returns empty `before_bytes`/`after_bytes`, `window_start = anchor_offset`, `window_end = anchor_offset`, `bof = false`, `eof = true`.
   - Otherwise reads `[window_start, window_end_want)` via `read_slot_slice` (engine, using pins + guarded chunks + freshness) or `read_handle_slice_into` (CLI, propagating `stale = freshness != Fresh`).
   - On live truncation: sets `actual_end = window_start.saturating_add(bytes.len() as u64)`, **`window_end = actual_end`** (guaranteeing `window_end - window_start == before_bytes.len() + after_bytes.len()`), `split = anchor_offset.saturating_sub(window_start).min(bytes.len() as u64) as usize`, `before_bytes = bytes[..split]`, `after_bytes = bytes[split..]`, `bof = window_start == 0`, `eof = actual_end >= updated_file_size || bytes.len() < desired_len`.

### 4.3 MCP & CLI Contracts (Strict TOON v4.4 & `structuredContent` Parity)
- **MCP `search`:**
  - Adds optional `context_bytes: 0..=512` (default `0`; values `> 512` strictly rejected with `McpError::InvalidArgs`).
  - `context_bytes == 0`: exact existing TOON headers (`matches[N\t]{offset\tlength\tend}:` / `{slot_id\toffset\tlength\tend}:`) and `#[serde(skip_serializing_if = "Option::is_none")]` so `--structured-content` JSON is 100% backwards-compatible.
  - `context_bytes > 0`: emits `context_bytes: N` and `{[slot_id\t]offset\tlength\tend\tctx_start\tctx_hex\tctx_ascii}:` using `write_cell_str` (properly quoting empty or all-digit hex strings per TOON v4.4!).
- **MCP `read_context`:**
  - `slot_id?`, `offset?` (defaults to slot cursor via `resolve_slot_cursor_offset`), `before_bytes?` (default 64), `after_bytes?` (default 64).
  - Returns `ReadContextDto` (`slot_id`, `anchor_offset`, `window_start`, `window_end`, `length`, `before_len`, `after_len`, `file_size`, `bof`, `eof`, `stale`, `before_hex`, `before_ascii`, `after_hex`, `after_ascii`) using `write_field_str` everywhere.
- **CLI `search`:**
  - Adds `-C, --context-bytes <N>` (default `0`, validated `<= 512`, exit `2` on invalid).
  - Pre-compiles `CompiledSearchMatcher` once before file/batch loops; reads context inside `search_single_file` using the open `&handle` + reusable scratch `Vec<u8>`.
  - `OutputFormat::Human`: streams hits (+ indented `  ctx [0x..+NB]: <hex> | <ascii>`) directly to `out` per batch (zero unbounded RAM buffering!).
  - `OutputFormat::Toon`: formats `ctx_start` via `write_hex_u64` (matching `offset` column radix) and quotes `ctx_hex`/`ctx_ascii` via `write_cell_str`.
  - `OutputFormat::Toon`/`Json` with `-C > 0`: caps cumulative buffered context bytes at `MAX_CLI_BUFFERED_CONTEXT_BYTES` (16 MiB) using `try_reserve`, setting `truncated = true` instead of OOMing.
- **CLI `context`:**
  - `hexing-unit context <FILE> -o/--offset <OFFSET> [-B/--before <SIZE>] [-A/--after <SIZE>] [-f/--format human|toon|json]`
  - `-o/--offset` is required; `-B` defaults to `64`, `-A` defaults to `64`; uses global `app_config.mcp.max_read_bytes` (no duplicate `--max-read-bytes` flag!).
  - Human formatter cleanly handles `offset > file_size`, `before == 0 && after == 0`, and `anchor_offset == window_end` (putting `>` on the final row when `after == 0` without panicking).
  - `toon` / `json` emit the exact `ReadContextDto` fields with `file` instead of `slot_id`.

---

## 5. Feature 3: Per-Slot Stateful Search History

### 5.1 Focus-Mirror-Safe Ownership
- `SearchHistory` lives inside `GrepSearchState` (`pub history: SearchHistory`), automatically swapped with Focus Slot on focus changes (`save_focus_slot_state` / `load_focus_slot_state`).
- **CRITICAL INVARIANT:** Because `load_focus_slot_state` moves `slot.grep_state` into `engine.grep_state`, ALL history reads, writes, and clears MUST go through `FileEngine::slot_grep_state_ref(slot_id)` / `slot_grep_state_mut(slot_id)` (which branch on `Some(resolved_id) == self.slots.focus_id()` to access `self.grep_state` vs `slot.grep_state`).
- `SearchHistoryEntry` fields (identical across Rust struct, `serde::Serialize`, and TOON headers):
  - `seq: u64`, `query: String` (UTF-8-safely clamped to 512B), `mode: String`, `direction: SearchDirection`, `start_offset: u64`, `next_offset: Option<u64>`, `match_count: usize`, `first_match_offset: Option<u64>`, `last_match_offset: Option<u64>`, `bytes_scanned: u64`, `stop_reason: SearchStopReason`, `done: bool`.
- Recorded from ALL entry points:
  1. `FileEngine::stream_search_slot_range` (MCP single-slot search)
  2. `FileEngine::stream_search_slots` (MCP multi-slot search — iterates `result.slot_stats` and records per-slot history via `record_slot_search_history` without clobbering active `grep_state.matches`)
  3. `FileEngine::poll_search_results`, `search_sync`, `search_slot_sync` (TUI `/` search — `GrepSearchResult` carries `start_offset`, `bytes_scanned`, `stop_reason`, `done`, `is_hex`; `LoadMoreGrepMatches` skips duplicate history spam)
- TUI `Esc` / clear search clears `matches`/`active_match_index`/`query`/`error` while **preserving `history`**.

### 5.2 Exposure Across Modalities
1. **MCP `slot_info` / `file_info`:**
   - Fetches history via `self.engine.slot_search_history(Some(resolved_id), SLOT_INFO_SEARCH_HISTORY_LIMIT)`.
   - Both `SlotInfoDto` and `EmptyFileInfoDto` include `search_history_total: usize` and `search_history: Vec<SlotSearchHistoryRowDto>` (using `write_empty_array_field("search_history")` -> `search_history[0\t]:` when empty, and `search_history[N\t]{seq\tquery\tmode\tdirection\tmatch_count\tnext_offset\tstop_reason\tdone}:` when populated).
2. **MCP `search_history` tool:**
   - Parameters: `slot_id?`, `limit?` (`1..=32`, default `32`), `clear?` (`bool`, default `false`).
   - Returns `SearchHistoryDto` (`slot_id`, `total`, `cleared_count?` with `skip_serializing_if`, and `entries[N\t]{seq\tquery\tmode\tdirection\tstart_offset\tnext_offset\tmatch_count\tfirst_match_offset\tlast_match_offset\tbytes_scanned\tstop_reason\tdone}:` using `write_cell_opt_u64` and `write_empty_array_field`).
3. **TUI `/` Search Prompt History Recall:**
   - In `handle_search_prompt_action`: match `AppAction::MoveCursorUp` / `AppAction::MoveCursorDown` (covering `<Up>/<Down>` and `<C-p>/<C-n>` in `InputMode::Insert`), delegate to `cycle_search_prompt_history` in `src/ui_overlays.rs` (deduplicating consecutive identical queries, restoring draft on moving past index 0), and return `true` on `_ => true` so unhandled Insert keys never leak into the hex viewport.
   - Reset `search_history_cursor` / `search_history_draft` on prompt open, `TypeChar`, `Backspace`, `ConfirmSelection`, `CancelSearch`/`DismissFinder`, and focus-slot switches.

---

## 6. Verification Plan (Step 4 -> Step 6)
1. **Unit & Integration Tests (`tests/`):**
   - Masked hex grammar, `\x48\x??`, bare `\x`/`0x`/`0x?` rejection, all-wildcard rejection, `Auto` mode safety (`a? b?` stays regex, `48 8b ?? 4? c3` becomes `MaskedHex`), SWAR `NibbleByte` + `ExactRun` anchor selection + overlapping anchor `AA AA ??` in `AA AA AA 01`, cancel/timeout inside mismatch-heavy loops.
   - Forward & Backward streaming across `HeapSnapshot`, `Mmap`, `PagedPread` with tiny `chunk_bytes` forcing boundary straddling (`sanitize_budget_for_matcher`).
   - `read_context` BOF/EOF/`offset == file_size`/`offset > file_size`/`before + after > max_read_bytes`/live truncation/`PinnedRegion` fast path.
   - `search(context_bytes)` single-slot & multi-slot, `context_bytes == 0` backwards-compatibility, `context_bytes > 512` rejection, large regex match cap, TOON-format oracle roundtrip on every new/extended DTO.
   - Per-slot search history across Focus & Ambient slots, Focus switches, multi-slot search, `slot_info` history preview, `search_history(clear=true)`, and TUI `/` prompt Up/Down recall + key isolation.
2. **Adversarial Code Audit (Step 5):** 3 parallel read-only `research` auditors (`Model: "inherit"`).
3. **Live 3-Modality Release E2E + Gate (Step 6):** Build `--release`, verify live CLI (`search --hex '48 8b ?? 4? c3' -C 16`, `context /bin/ls -o 0x0 -B 16 -A 32`), live MCP stdio (`search`, `read_context`, `search_history`, `slot_info`), live TUI PTY (`/` masked hex + Up-arrow recall), and pass `checkpoint_gate.sh --verify`.
