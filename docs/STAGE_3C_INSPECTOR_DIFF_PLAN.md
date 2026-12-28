# Stage 3C Design & Contract Plan — TUI Live Data Inspector + Inline Diff Highlighting

**Status:** LOCKED (Amended after 3-way Parallel Adversarial Staff Review — Step 3 Complete)
**Roadmap Item:** `docs/ROADMAP_RE_NEXT_WAVE.md` — Stage 3C (Final Stage)
**Primary Engineering Goals:**
1. **TUI Live Data Inspector (`i`)** — Instantaneous, zero-allocation scalar & UTF-8 decoding at the cursor (simultaneous Little-Endian + Big-Endian) across all 3 backings (`HeapSnapshot`/`Mmap`/`PagedPread`), `derived://` slots, and all built-in + C-ABI plugin views.
2. **TUI Inline Diff Highlighting** — Live viewport byte-level diff highlighting driven by `FileEngine::compare_state` (`gd`, `]d`, `[d`, and MCP `compare_slots`) across both Hex and Symbol panes (including UTF-8 continuation bytes and unequal-length tail bytes), with strict visual precedence, calm crimson diff styling, clean `Esc`/`Ctrl-c` dismissal, and **0 steady-state heap allocations**.

---

## 1. Architectural Decisions & Trade-off Analysis

### 1.1 Module Decomposition & AST Governance Budgets
Existing modules are close to AST governance caps (`src/ui.rs`: ~2865 raw / 2500 eSLOC cap; `src/config.rs`: ~1167 raw / **1000 eSLOC cap**; `src/ui_overlays.rs`: ~1060 raw / **1000 eSLOC cap**; `src/transformer.rs`: ~1908 raw / 2500 eSLOC cap; per-function cap: **60 eSLOC / 35 statements / nesting depth <= 4**; Rule 2 magic values outside `const` items / `const fn`).
Therefore, Stage 3C isolates new domain and UI code into **two cohesive dedicated modules** while keeping edits to existing modules ultra-minimal:

| Module | Layer | Responsibility | AST Governance |
|---|---|---|---|
| `src/inspector.rs` (NEW) | Core Headless SSOT | `DataInspectorSnapshot`, `Utf8Inspection`, `PeerDiffInfo`, pure stack `[u8; 8]` decoding, `SIGBUS`-safe snapshot capture (`find_fresh_pinned_slice` -> `HeapSnapshot` direct -> `PagedPread` fresh viewport -> `read_at_guarded`), `O(log N)` same-slot-safe `resolve_peer_diff`, zero-alloc `&mut impl Write` formatters (`write_utf8_safe` reusing `is_bidi_or_zero_width`, `write_f32`, `write_f64`). | Registered in `is_core_headless` in `tests/ast_governance.rs` (zero `ratatui`/`ui`/`mcp` imports). Named `const`s for all sizes/thresholds. |
| `src/ui_inspector.rs` (NEW) | TUI Renderer, Layout & `UIApp` Helpers | Inspector height/width breakpoint constants, `inspector_dock_height`, responsive width-tiered dock rendering (`>= 104` wide, `76..103` standard 80-col, `< 76` narrow, compact 4-line height), `UIApp` inspector toggle & layout helper (`compute_layout`, `toggle_data_inspector`, footer badges). | Keeps `src/ui.rs` delta `< 15` eSLOC and `src/config.rs` `< 995` eSLOC. |
| `src/config.rs` (minimal) | Config / Theme / Keys | Add `AppAction::ToggleDataInspector` bound to `i`; add `diff_byte` & `active_diff_byte` `Style` fields to `Theme` with `guibg`-guarded Vim `DiffChange`/`DiffText` parsing extracted into a small helper. **No inspector layout constants added to `src/config.rs`.** | Stays strictly `< 1000` eSLOC; `Theme::from_str_with_source` stays `< 55` eSLOC. |
| `src/transformer.rs` (minimal) | ViewTransformer | Add `SpanToken::DiffByte` & `SpanToken::ActiveDiffByte`, `DiffHighlightRange { start, end, active }`, default no-op `ViewTransformer::set_diff_highlights(&mut self, ranges: &[DiffHighlightRange])`, and zero-alloc implementation on `HexSymbolTransformer`. | Zero `agent_buffer` mutation -> 100% reciprocal parity preserved. |
| `src/engine.rs` & `src/engine_cross_slot.rs` (minimal) | Engine Core | Store `tail_a_start` / `tail_b_start` on `CompareState`, add reusable `diff_highlight_scratch: Vec<DiffHighlightRange>` on `FileEngine`, extract `sync_diff_highlights_for_viewport(...)`, keep cursor visible when viewport rows shrink, add `clear_compare_state()`, support tail-only jump in `jump_diff`. | `transform_active_view` stays `< 55` eSLOC; 0 steady-state allocs. |
| `src/ui.rs` & `src/ui_overlays.rs` & `src/capabilities.rs` (minimal) | TUI Shell & Registry | Add `inspector_visible: bool` on `UIApp`, `inspector_area: Option<Rect>` on `ViewportLayout`, route `CancelSearch | DismissFinder` to `clear_active_search()`, update `CancelSearchPrompt` to accept `DismissFinder`, call `sync_hex_cursor` after `transform_active_view`, update `trigger_compare_slots` / `step_diff_jump` / `HELP_GROUPS` / `CORE_CAPABILITIES`. | Minimal eSLOC delta across all three files. |

### 1.2 Why a Bottom Dock (Not a Right Sidebar) for Live Data Inspector?
- **Terminal Width Preservation:** Hex + Symbol views adapt across 3 address breakpoints (`<54`, `54..79`, `>=80` cols) and C-ABI plugins (`disassembler`, `struct_lens`, `file_inspector`) render 3–5 horizontal panes. A right sidebar would crush Hex bytes-per-row and plugin columns.
- **Simultaneous LE + BE Clarity:** A full-width bottom dock cleanly displays **both Little-Endian and Big-Endian** simultaneously across every scalar width without toggling endianness.
- **Adaptive Height Collapse (Zero Panic / Zero Crushed Viewport):**
  - **Full dock (`area.height >= 16`):** `INSPECTOR_FULL_HEIGHT = 8` lines (2 borders + 6 content rows: Raw/Bits/u8/i8/UTF-8, u16/i16, u32/i32, u64, i64, f32/f64). On `80x24`, `data_area` retains `24 - 1 - 1 - 8 = 14` lines (**12 visible hex rows**), and ALL 12 scalar types fit cleanly inside **78 inner columns** with zero clipping!
  - **Compact dock (`11 <= area.height < 16`):** `INSPECTOR_COMPACT_HEIGHT = 4` lines (2 borders + 2 dense summary rows `<= 68` cols), leaving `data_area` with `>= 5` lines (`>= 3` data rows).
  - **Ultra-short terminal (`area.height < 11`):** Dock gracefully suspended (`inspector_area = None`, footer displays `[Insp:h>=11]` hint) so `data_area` never collapses below 5 lines.
- **Cursor Visibility Guarantee on Dock Toggle / Resize:**
  - When `dims_changed` (or viewport resync) causes `self.cursor_offset >= start + cols * rows` (e.g. cursor was on row 19 of `80x24`, user presses `i`, shrinking rows to 12), `FileEngine::transform_active_view` re-anchors `start` so the cursor lands cleanly on the bottom visible row:
    `new_start = align_to_row_start(cursor_offset, cols).saturating_sub((rows.saturating_sub(1) * cols) as u64)`.
  - `UIApp::render_view` invokes `self.sync_hex_cursor(cols)` **after** `self.engine.transform_active_view(cols, rows)` so `local_row < rows` is always preserved.
  - All 4 `ViewportLayout` computation sites (`new`, `render_view`, `ensure_builtin_fallback_on_error`, `execute_jump_to_slot_offset`) go through a single helper `UIApp::compute_layout(&self, area: Rect)`.

### 1.3 Keybinding & Dismissal Semantics
- **Binding:** `i` (Normal mode) -> `AppAction::ToggleDataInspector` (`"ToggleDataInspector"` in `KeyBindings::parse_action`).
  - Verified completely unbound in `src/config.rs`.
  - Layer-guarded: only toggles when `self.engine.active_view().is_some() && matches!(self.layers.last(), Some(AppLayer::View(_)))` (no-op on `Welcome`, inside `FuzzyFinder`, or inside text-input modals/prompts where `InputMode::Insert` types `'i'` normally).
  - Remappable via Vim-style `keymap_path` file (`nmap <key> ToggleDataInspector`); live shortcut queried dynamically from `&KeyBindings` in title/help modal (zero hardcoded key strings).
- **`Esc` (`DismissFinder`) & `Ctrl-c` (`CancelSearch`) Dismissal Hierarchy:**
  - In `src/config.rs`, `Esc` in Normal mode maps to `AppAction::DismissFinder` while `<C-c>` maps to `AppAction::CancelSearch`.
  - Pending chords, modals, `SearchPrompt`, and `PickerComponent` already intercept and consume `DismissFinder` before global dispatch.
  - In `handle_cancel_search_prompt_action`, add `| AppAction::DismissFinder` alongside `AppAction::CancelSearch` so `Esc` cancels the Y/N prompt cleanly.
  - In `handle_global_unconsumed_action`, route `AppAction::CancelSearch | AppAction::DismissFinder => self.clear_active_search()` with a clean 3-step fallback hierarchy:
    1. If search is active (`is_searching`), OR `grep_state.matches` is non-empty, OR `!grep_state.query.is_empty()`, OR `grep_state.error.is_some()`: clear search state (100% preserving all existing search behavior & tests).
    2. Else if `self.engine.compare_state.is_some()`: call `self.engine.clear_compare_state()` to dismiss inline diff highlighting cleanly.
    3. Else if `matches!(self.engine.status(), EngineStatus::ErrorBanner(_))`: clear the status banner back to `EngineStatus::Ready`.

---

## 2. Core Headless SSOT: `src/inspector.rs`

### 2.1 Data Structures (100% Stack-Allocated, Zero Heap in Snapshot Capture)

```rust
pub const INSPECTOR_WINDOW_BYTES: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Utf8Inspection {
    Empty,
    Valid { ch: char, byte_len: u8 },
    Invalid { lead_byte: u8, truncated_at_eof: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerDiffInfo {
    pub focus_slot: SlotId,
    pub peer_slot: SlotId,
    pub peer_offset: Option<u64>,
    pub peer_byte: Option<u8>,
    pub is_tail: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataInspectorSnapshot {
    pub offset: u64,
    pub file_size: u64,
    pub bytes: [u8; INSPECTOR_WINDOW_BYTES],
    pub len: u8,
    pub read_error: bool,
    pub peer_diff: Option<PeerDiffInfo>,
}
```

### 2.2 Exact Decoding Contract (Zero Fabricated Bytes at EOF)
Every multi-byte accessor checks `(self.len as usize) >= core::mem::size_of::<T>()` and returns `Option<T>` (`None` renders as `"—"`):
- `u8_val`, `i8_val` (1B)
- `u16_le`, `u16_be`, `i16_le`, `i16_be` (2B)
- `u32_le`, `u32_be`, `i32_le`, `i32_be`, `f32_le`, `f32_be` (4B)
- `u64_le`, `u64_be`, `i64_le`, `i64_be`, `f64_le`, `f64_be` (8B)
- `utf8(&self) -> Utf8Inspection`:
  - `len == 0` -> `Empty`.
  - Inspects `&self.bytes[..avail.min(UTF8_MAX_BYTES)]` (`const UTF8_MAX_BYTES: usize = 4`) via `core::str::from_utf8`:
    - `Ok(s)` or `Err(e)` with `e.valid_up_to() > 0` -> decodes leading `char` + `byte_len`.
    - `Err(e)` with `e.valid_up_to() == 0` -> `Invalid { lead_byte: bytes[0], truncated_at_eof: e.error_len().is_none() }`.

### 2.3 Security: SSOT Terminal-Safe UTF-8 & Bounded Float Formatting (Zero-Alloc `&mut impl Write`)
- **`write_utf8_safe(out: &mut impl fmt::Write, insp: Utf8Inspection, compact: bool) -> fmt::Result`:**
  - Reuses `crate::buffered_file::is_bidi_or_zero_width(ch)` as the single source of truth!
  - Classification order:
    1. `ch.is_control()` (covers all C0 `U+0000..=001F`, `DEL` `U+007F`, and all C1 `U+0080..=009F` including 8-bit CSI/OSC): named labels (`NUL`, `TAB`, `LF`, `CR`, `ESC`, `DEL`) or `CTRL`.
    2. Explicit Bidi controls (`const` range checks for `U+061C`, `U+200E..=200F`, `U+202A..=202E`, `U+2066..=2069`) -> `BIDI`.
    3. Remaining `crate::buffered_file::is_bidi_or_zero_width(ch)` (covers `U+00AD` soft hyphen, `U+200B..=200D`, `U+2028..=2029`, `U+2060..=2065`, `U+FEFF`, `U+E0000..=E007F` tags) -> `FMT`.
    4. `ch == ' '` -> `' '`; other `ch.is_whitespace()` (NBSP, ideographic space, etc.) -> `WS`; `ch == '\u{FFFD}'` -> `REPL`.
    5. Printable `UnicodeWidthChar::width(ch)` in `Some(1) | Some(2)` -> `'{ch}'`; any other width-0/unknown char -> `ZW`.
  - Emits `<label> U+XXXX` (compact) or `<label> (U+XXXX, NB)` (wide).
- **`write_f32` / `write_f64` (zero-alloc into `&mut impl fmt::Write`, width-bounded):**
  - Strict check order:
    1. `val.is_nan()` -> `"-NaN"` if `val.is_sign_negative()` else `"NaN"`.
    2. `val.is_infinite()` -> `"-inf"` if `val.is_sign_negative()` else `"+inf"`.
    3. `val == 0.0` -> `"-0.0"` if `val.is_sign_negative()` else `"0.0"`.
    4. `abs < 1e-4 || abs >= 1e7`: scientific notation with `prec = 3` (standard 80-col) or `prec = 5` (wide), trimming trailing fractional zeros ONLY on the mantissa before `'e'` (never touching the exponent!).
    5. Otherwise fixed-point decimal, trimming trailing fractional zeros while preserving at least one digit after `'.'` (e.g. `42.0`, `1.5`).

### 2.4 Unconditionally `SIGBUS`-Safe, Zero-Allocation Snapshot Capture (`inspect_focus_slot`)
**CRITICAL SAFETY RULE:** Never call `slot.active_viewport_bytes()` (which can read stale pins or unguarded `Mmap` slices!). Instead, follow this strictly safe 4-tier order:
1. **Tier 1 — Fresh Pin (`0` syscalls, `0` allocs, `SIGBUS`-immune):**
   - `if let Some(pinned) = slot.find_fresh_pinned_slice(offset, need)` -> copy into stack `buf[..need]`.
2. **Tier 2 — `HeapSnapshot` (`0` syscalls, `0` allocs, works across viewport edges):**
   - `if slot.backing_kind() == BackingKind::HeapSnapshot` -> `slot.read_handle().read_at(offset, &mut buf[..need])`.
3. **Tier 3 — Fresh `PagedPread` Viewport Cache (`0` syscalls, `0` allocs):**
   - `if slot.backing_kind() == BackingKind::PagedPread && !slot.stale && !slot.view.needs_viewport_resync()`:
     check `offset >= view_start` and `rel.saturating_add(need) <= vp.len()` on `slot.view.active_bytes()` (private heap `viewport_scratch`).
4. **Tier 4 — `SIGBUS`-Guarded Positional Read (`0` heap allocs; ALWAYS used for `Mmap`, stale slots, and `PagedPread` viewport edges):**
   - `slot.read_handle().read_at_guarded(offset, &mut buf[..need])`:
     - Runs `guard_before_read_shared()` (`fstat`) before dereferencing `Mmap`, revoking and falling back to `pread` on truncation.
     - `Ok(n)` -> `len = n as u8` (clean short read on truncation).
     - `Err(_)` -> `len = 0, read_error = true`.
5. **Overflow-Free, `O(log N)`, Same-Slot-Safe `resolve_peer_diff`:**
   - Only runs when `engine.compare_state` is `Some(cs)` and `focus_id == cs.slot_a || focus_id == cs.slot_b`.
   - Containment always checked overflow-free: `offset >= run_start && (offset - run_start) < run.len`, and peer offset computed with `peer_run_start.checked_add(delta)`.
   - Search order:
     1. Check `cs.active_diff_index` run first (A-side if `focus_id == cs.slot_a`, then B-side if `focus_id == cs.slot_b`) — ensures deterministic resolution when same-slot regions overlap!
     2. If `focus_id == cs.slot_a`: `O(log N)` `partition_point(|r| r.offset_a <= offset)` over `cs.diffs`.
     3. If not matched AND `focus_id == cs.slot_b`: `O(log N)` `partition_point(|r| r.offset_b <= offset)` over `cs.diffs`.
     4. For a matched run: read `peer_byte` from `peer_preview.get(delta as usize)` (0 I/O), else from `peer_slot.read_handle().read_at_guarded(peer_offset, &mut one_byte)` — setting `Some(one_byte[0])` **ONLY** when `Ok(1)` is returned!
     5. If no run matched AND `cs.done`: check A-tail (`focus_id == cs.slot_a && cs.tail_a_bytes > 0 && offset >= cs.tail_a_start && (offset - cs.tail_a_start) < cs.tail_a_bytes`), then B-tail symmetrically -> `PeerDiffInfo { ..., peer_offset: None, peer_byte: None, is_tail: true }`.

---

## 3. Inline Diff Highlighting Architecture

### 3.1 `SpanToken` & `Theme` Extension
- In `src/transformer.rs`: add `SpanToken::DiffByte` and `SpanToken::ActiveDiffByte`.
- Strict Visual Precedence (enforced in BOTH `determine_byte_tokens` AND `transform_continuation_byte` for BOTH Hex and Symbol panes):
  `Cursor` > `ActiveSearchMatch` > `SearchMatch` > `ActiveDiffByte` > `DiffByte` > normal `Byte`/`SpecialChar`/`Continuation`.
- **Theme Colors (`src/config.rs`):**
  - Add `pub diff_byte: Style` and `pub active_diff_byte: Style` to `Theme`.
  - Calibrated crimson defaults (distinct from purple `search` and yellow `inc_search`):
    - `diff_byte`: `Style::default().fg(Color::Rgb(255, 210, 215)).bg(Color::Rgb(105, 30, 42))`
    - `active_diff_byte`: `Style::default().fg(Color::Rgb(255, 255, 255)).bg(Color::Rgb(185, 45, 62)).bold()`
  - In `Theme::from_str_with_source` (via concise helper `resolve_diff_styles`):
    - **CRITICAL (`assets/shades_of_purple.vim` fix):** Only adopt a Vim theme's `diffchange` / `diffdelete` or `difftext` highlight group if `get_color(group, "guibg").is_some()` (i.e. non-`NONE` background!). When `guibg` is `NONE` or absent (as in `shades_of_purple.vim`, where `DiffText` has `guifg=#E1EFFF guibg=NONE` = identical to `Normal`!), fall back cleanly to the calibrated crimson defaults above.

### 3.2 Zero-Allocation `ViewTransformer` Hook & `DiffHighlightRange`
- Signature of `ViewTransformer::transform` / `transform_bounded` is **unchanged**.
- Add `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct DiffHighlightRange { pub start: u64, pub end: u64, pub active: bool }` and default no-op trait method `fn set_diff_highlights(&mut self, _ranges: &[DiffHighlightRange]) {}`.
- In `HexSymbolTransformer`:
  - Add `diff_ranges: Vec<DiffHighlightRange>` (`clone_box` creates an **empty** `Vec::with_capacity(self.diff_ranges.capacity())` so picker previews never inherit stale diff highlights).
  - **`clear_all()` MUST NOT clear `self.diff_ranges`** (`diff_ranges` is input config, like `width_mode`/`address_layout`).
  - `set_diff_highlights(&mut self, ranges: &[DiffHighlightRange])`: pre-reserve at least `const DIFF_RANGES_INIT_CAP: usize = 64` on first non-empty call, then `clear()` + `extend_from_slice(ranges)` -> **0 steady-state heap allocations**!
  - `classify_diff_offset(&self, abs_byte_offset: u64) -> Option<SpanToken>`: empty fast-path returns `None` immediately; scans visible ranges and returns `ActiveDiffByte` if ANY overlapping range has `active == true`, else `DiffByte` if ANY range contains `abs_byte_offset`.
  - **Reciprocal Parity Guarantee:** `self.agent_buffer` (TOON output) is NEVER mutated by `DiffByte`/`ActiveDiffByte`.

### 3.3 Exact Diff Projection & Lifecycle in `FileEngine`
- Extend `CompareState` with:
  - `pub tail_a_start: u64`
  - `pub tail_b_start: u64`
  - Computed in `compare_slots` as:
    `let rem_common = result.remaining_len_a.min(result.remaining_len_b);`
    `tail_a_start = result.start_offset_a.saturating_add(result.bytes_compared).saturating_add(rem_common);`
    `tail_b_start = result.start_offset_b.saturating_add(result.bytes_compared).saturating_add(rem_common);`
    (Exact for BOTH `done == true` and `done == false`, bounded and unbounded!)
- Pre-reserve `self.diff_highlight_scratch` in `compare_slots()` (and set `self.is_dirty = true`).
- `clear_compare_state(&mut self)` & `invalidate_stale_compare_state(&mut self)`:
  - When clearing/invalidating, clear `compare_state`, clear `diff_highlight_scratch`, call `self.transformer.set_diff_highlights(&[])`, clear `slot.transformer` diff highlights on ambient slots too, and set `self.is_dirty = true` (only when actually invalidated!).
- In `FileEngine::transform_active_view(cols, rows)`:
  1. Call `let read_ok = self.guard_active_slot_before_read();`
  2. Call `self.invalidate_stale_compare_state();` **right after `guard_active_slot_before_read()` and before returning on `!read_ok`**!
  3. Ensure cursor stays visible when viewport resyncs/shrinks (`dims_changed` or `desired_size` changed).
  4. When transforming, call helper `self.sync_diff_highlights_for_viewport(start_offset, bytes_len)` to populate `self.diff_highlight_scratch` (projecting `slot_a` runs, `slot_b` runs — both for same-slot diffs — and `cs.done` tails clipped to `[view_start, view_end)`), call `self.transformer.set_diff_highlights(&self.diff_highlight_scratch)`, then `transform_bounded(...)`.
- In `jump_diff` & `trigger_compare_slots`:
  - Support tail-only diffs (`cs.diffs.is_empty() && cs.done && (cs.tail_a_bytes > 0 || cs.tail_b_bytes > 0)`) by jumping to `tail_a_start` (on `slot_a`) or focusing `slot_b` and jumping to `tail_b_start`!
  - In `step_diff_jump`, if focus changed across slots/transformers, recompute layout `cols` before `sync_hex_cursor`.

---

## 4. TUI Dock Layout & Rendering (`src/ui_inspector.rs`)

### 4.1 `ViewportLayout` Extension
- Add `pub inspector_area: Option<Rect>` to `ViewportLayout` (updating the 3 test struct literals in `src/ui.rs`).
- Keep `ViewportLayout::compute(area, transformer)` delegating to `compute_with_inspector(area, transformer, false)`.
- `UIApp::compute_layout(&self, area: Rect) -> ViewportLayout` (defined in `src/ui_inspector.rs`) calls `ViewportLayout::compute_with_inspector(area, self.engine.transformer.as_ref(), self.inspector_visible)` and is used at all 4 call sites in `src/ui.rs`.
- Layout slice destructuring (`let [header, data_area, inspector, footer] = ...`) avoids magic index literals (AST Rule 2).

### 4.2 Responsive Width-Tiered Dock Rendering (Zero Clipping at `80x24`, `70x20`, `50x16`, `120x30`)
Guard: `if rect.height < MIN_RENDER_HEIGHT || rect.width < MIN_RENDER_WIDTH { return; }`.
Every row is rendered through `unicode_width`-safe truncation so double-width UTF-8 glyphs never split across borders.

- **Title Bar (`<= inner_w`):**
  - Wide (`>= 104`): ` Data Inspector @ 0x00000100 (256) [EOF: 3/8B] │ s1:41 != s2:42 [i: hide] `
  - Standard (`76..103`, covers `80x24` = 78 inner): ` Insp @ 0x00000100 (256) │ s1:41 != s2:42 [i] ` (with `[EOF 3/8]` only if `len < 8`)
  - Narrow (`< 76`): ` Insp @ 0x100 [i] `
  - Peer diff variants: `s1:41 != s2:42`, `s1:41 vs s2:??` (peer unreadable), `Tail +s1` (unequal-length tail).
- **Full Mode (Height = 8 -> 6 content rows, `area.height >= 16`):**
  - **Standard (`76..103`, exact max <= 78 cols!) & Wide (`>= 104`, adds `(0x...)` hex parentheticals + `(NB)` UTF-8 len + `{:.5e}` floats):**
    - Row 1: `Raw: 7f454c46 02010100 │ Bin: 0111 1111 │ u8/i8: 127/127 │ UTF8: DEL U+007F` (<= 75 cols)
    - Row 2: `u16 L: 17791 (457f)  B: 32581 (7f45)  │ i16 L: 17791        B: 32581` (<= 74 cols)
    - Row 3: `u32 L: 1179403647    B: 2135247942    │ i32 L: 1179403647   B: -2147483648` (<= 74 cols)
    - Row 4: `u64 L: 18446744073709551615           │ u64 B: 18446744073709551615` (<= 70 cols; wide adds `(0x...)`)
    - Row 5: `i64 L: -9223372036854775808           │ i64 B: -9223372036854775808` (<= 70 cols)
    - Row 6: `f32 L: -1.234e-38   B: -1.234e-38     │ f64 L: -1.234e-308  B: -1.234e-308` (<= 75 cols; wide uses `{:.5e}`)
  - **Narrow (`inner_w < 76`, e.g. `70x20` = 68, `50x16` = 48):** Tight labels (`u8/i8`, `Bin`, `UTF8`, `u16 L/B`, `u32 L/B`, `u64 L/B` hex, `i64 L/B`, `f32/f64 L`) safely width-clipped via `render_pane_line`.
- **Compact Height Mode (Height = 4 -> 2 content rows, `11 <= area.height < 16`, both <= 68 cols):**
  - Row 1: `u8/i8: 127/127 │ Bin: 0111 1111 │ UTF8: DEL U+007F │ 7f454c46 02010100`
  - Row 2: `u16: 17791/32581 │ u32: 464c457f/7f454c46 │ u64L: 00010102464c457f`
- **Footer Integration (`build_footer_left_sub`):**
  - `compare_state`:
    - `!cs.diffs.is_empty()` -> `Diff [i/N] │ ` (or `Diff [i/N+] │ ` when `!cs.done`)
    - `else if !cs.done` -> `Diff [partial] │ `
    - `else if cs.tail_a_bytes > 0 || cs.tail_b_bytes > 0` -> `Diff [tail] │ `
    - `else if cs.equal` -> `Diff [equal] │ `
  - Inspector badge: ONLY shown when suppressed by short terminal (`inspector_visible && inspector_area.is_none()` -> `[Insp:h>=11] │ `) so 80-col footers are never pushed off-screen when the dock is already visible!

### 4.3 Help Modal & Capability Registry Sync
- `HELP_GROUPS` (`src/ui_overlays.rs`): add `AppAction::ToggleDataInspector` under `"Slots, Pins & Views"`.
- `CORE_CAPABILITIES` (`src/capabilities.rs`):
  - Add `"data_inspector"` (`tui_action: Some(AppAction::ToggleDataInspector)`, `agent_hint: "TUI-only live cursor scalar decoder; agents should call read_bytes/read_context to decode raw integers/floats"`).
  - Update `"diff"` `human_hint` to note inline Hex/Symbol diff highlighting + `Esc`/`Ctrl-c` dismissal.

---

## 5. Verification & Test Matrix (`tests/stage3c_inspector_diff_tests.rs` + `tests/zero_allocation_steady_state.rs`)

1. **Core Headless Inspector Unit & Security Tests:**
   - Exact LE & BE values for all 12 scalar types (signed negatives, `i64::MIN`, `u64::MAX`).
   - IEEE-754 `f32`/`f64`: normal, `+0.0`, `-0.0`, `+inf`, `-inf`, `NaN`, `-NaN`, subnormals, scientific notation mantissa-only trimming (never corrupting `1e10` -> `1e1`).
   - Strict EOF truncation: 0B, 1B, 3B, 7B, 8+B (`None` when insufficient bytes).
   - UTF-8 & terminal security: ASCII, 2B/3B/4B valid UTF-8, truncated multi-byte at EOF, invalid lead byte (`0x80`/`0xFF`), C0/DEL/C1 controls, Bidi (`U+202E`, `U+2066`), soft hyphen (`U+00AD`), line sep (`U+2028`), BOM (`U+FEFF`), tag char (`U+E0001`), NBSP (`U+00A0`) — none emitted raw!
   - Viewport-edge read across all 3 backings (`HeapSnapshot`, `Mmap`, `PagedPread`): cursor at `viewport_end - 2` decodes full `u64`/`f64`.
   - External `ftruncate` on `Mmap` backing: `inspect_focus_slot` succeeds with truncated byte count and **zero `SIGBUS`**!
   - Stale pin immunity: modified file does NOT return stale pin bytes.
   - `derived://` slot inspection + peer diff lookup (cross-slot, beyond preview window, same-slot diff A-side & B-side & overlapping active run, unequal-length tail).
2. **Inline Diff Highlighting & Theme Tests:**
   - `Theme::default_embedded()`: assert `diff_byte.bg.is_some()`, `active_diff_byte.bg.is_some()`, `active_diff_byte != style_other`.
   - `slot_a`, `slot_b`, same-slot (`slot_a == slot_b`), unrelated slot `s3` (zero diff spans), unequal-length tail bytes (`done == true`), partial scan (`done == false`, no false tail highlight).
   - Visual precedence matrix: `Cursor > ActiveSearchMatch > SearchMatch > ActiveDiffByte > DiffByte > normal`.
   - UTF-8 continuation bytes inside diff runs highlighted in both Hex & Symbol panes.
   - `]d` / `[d` updates `ActiveDiffByte` vs `DiffByte`; tail-only diff jumps to tail start.
   - `Esc` (`DismissFinder`) AND `Ctrl-c` (`CancelSearch`) 3-tier hierarchy: clears search -> clears diff -> clears `ErrorBanner`.
   - Stale/closed slot invalidation removes all diff spans; view switching (`PlainText` -> `Hex`) restores diff spans.
   - Reciprocal parity: `agent_buffer` byte-for-byte identical with/without diff highlights.
   - Zero-allocation steady-state: add active-`diff_ranges` verification in `tests/zero_allocation_steady_state.rs` (0 heap allocs!).
3. **TUI Layout, Cursor Visibility & Breakpoint Tests (`TestBackend`):**
   - `i` toggles inspector, cursor on bottom row (row 19 of `80x24`) stays visible on-screen (`local_row < rows`) after toggling `i` ON!
   - `i` ignored on `Welcome` layer and inside `FuzzyFinder`.
   - Breakpoints: `120x30` (wide), `80x24` (standard, 0 clipped scalar types), `70x20` (narrow), `70x13` (compact 4-line), `80x9` (gracefully suppressed, `[Insp:h>=11]` footer hint), `40x16` (ultra-narrow, no panic).
   - Works alongside `PlainText` and C-ABI plugin views.
4. **Live Release 3-Modality & Controlling-PTY E2E (Step 6):**
   - Full PTY E2E (`setsid` + `TIOCSCTTY` + `TIOCSWINSZ`) exercising `i` inspector + cursor movement + `gt` derive + `gd` diff + `]d`/`[d` + `Esc` dismiss + `v` compiled `.so` plugins + `q` clean exit 0, plus CLI & MCP release sanity.
