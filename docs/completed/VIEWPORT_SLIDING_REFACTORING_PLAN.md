# Viewport Sliding & Signal Refactoring Plan

## 1. Overview & Problem Statement

The application currently has two conflicting, duplicated code paths for scrolling and adjusting the file viewport:

1. **The Signal Path (Safe & Confirmation-Aware)**:
   - `HexViewComponent` and `PlainTextViewComponent` handle local cursor movement and emit `AppSignal::RequestSlide(row_delta, byte_delta)` when crossing visual boundaries.
   - All emitted signals are checked by `signal_will_reload`, safely intercepting reloads during active background searches and prompting `FooterState::CancelSearchPrompt`.
   - `handle_signal` executes `file_view.slide_view_by_rows` passing `allow_reload = !self.grep_state.is_searching`.

2. **The Imperative Backdoor (`ensure_cursor_visible`)**:
   - `UIApp::ensure_cursor_visible` directly mutates `file_view.slide_view_by_rows(..., true)` with hardcoded `allow_reload = true`, bypassing `AppContext` signals and `signal_will_reload`.
   - It is called arbitrarily when actions are unconsumed (`consumed == false` in `dispatch_action`) and during search result jumps (`NextMatch`, `PrevMatch`, search completion callbacks).
   - Calling this backdoor during an active background search forces a file reload while the search worker holds an `Arc`/lock on the file, causing concurrency assertion panics.

### Additional Structural Flaws
- **Leaky `AppContext`**: `AppContext` exposes `file_size` and `viewport_start_offset` to `HexViewComponent`, forcing the subcomponent to compute global file boundaries instead of remaining a pure local view component.
- **Defensive Unhandled Action Fallback**: Unconsumed actions in `dispatch_action` trigger `ensure_cursor_visible`, causing harmless keypresses (like unmapped characters) to attempt viewport slides and panic during searches.
- **Redundant `AppSignal` Variants**: Multiple overlapping signals (`PlainTextScrollUp`, `JumpToBufferTop`, `RequestJumpToTop`, `ScrollToTop`, etc.) create bizarre indirections instead of unified relative slide / absolute jump signals.

---

## 2. Refactoring Plan

### Phase 1: Clean Up `AppContext` & Decouple Subcomponents
- **Remove File Position Fields**: Delete `file_size` and `viewport_start_offset` from `AppContext`.
- **Retain Local Context**: Keep `cols`, `rows`, `viewport_bytes_len` (visible slice length), `input_mode`, and `signals`.
- **Pure Local Component Boundary Detection**:
  - `HexViewComponent` and `PlainTextViewComponent` no longer query `view_start > 0` or `view_start + len < file_size`.
  - When navigation moves past row 0 or col 0, subcomponents unconditionally emit `AppSignal::RequestSlide(-1, -1)` (or `-cols`).
  - When navigation moves past `viewport_bytes_len`, subcomponents unconditionally emit `AppSignal::RequestSlide(1, 1)` (or `cols`).
  - Page navigation emits `AppSignal::RequestSlide(-rows, -page_size)` or `AppSignal::RequestSlide(rows, page_size)`.

### Phase 2: Consolidate `AppSignal` Enum & Remove Duplicates
- **Remove Redundant Signals**:
  - Delete `PlainTextScrollUp` and `PlainTextScrollDown`.
  - Delete redundant jump signals (`RequestJumpToTop`, `JumpToBufferTop`, `RequestJumpToBottom`, `JumpToBufferBottom`).
- **Unified Navigation Signals**:
  - `AppSignal::RequestSlide(row_delta, byte_delta)`: Relative viewport movement (arrow boundary hits, line scrolling, page up/down).
  - `AppSignal::JumpToOffset(u64)`: Absolute file offset movement (`gg` to file top, `G` to end of file, search result jumps, picker match selection).

### Phase 3: Completely Delete `ensure_cursor_visible`
- **Delete `ensure_cursor_visible`**: Remove the method entirely from `UIApp`.
- **Remove Fallback on Unconsumed Actions**: Delete `else { self.ensure_cursor_visible(...) }` in `dispatch_action`. Unhandled actions do not modify `cursor_offset` and will never trigger viewport checks or reloads.

### Phase 4: Route Absolute Jumps Directly Through `AppSignal::JumpToOffset(u64)`
- **Search Match Jumps (`NextMatch` / `PrevMatch` & Search Completion)**:
  - When jumping to a search match, callers do **zero manual math or visibility checks**.
  - Callers simply push `AppSignal::JumpToOffset(target_offset)` into `signals`.
- **Unified Safety Pipeline (`dispatch_action`)**:
  - `signal_will_reload` checks if `JumpToOffset(target_offset)` requires sliding/reloading the file buffer outside `[view_start, view_end)`.
  - If a reload is required while background search is active $\rightarrow$ cleanly transition to `FooterState::CancelSearchPrompt`.
  - Otherwise $\rightarrow$ `handle_signal(AppSignal::JumpToOffset(target_offset))` executes the viewport slide safely.

### Phase 5: Centralize Execution in `handle_signal`
- **Single Point of Mutation**: `handle_signal` becomes the **only** place in the codebase that calls `file_view.slide_view_by_rows`.
  - For `RequestSlide(row_delta, byte_delta)`: Slides viewport by relative row delta and adjusts `cursor_offset` / `local_cursor`.
  - For `JumpToOffset(target_offset)`: Checks if `target_offset` is outside `[view_start, view_end)`. If outside, slides `file_view` by the computed row difference to bring `target_offset` into view, then syncs `self.cursor_offset` and `component.sync_local_cursor`.

---

## 3. Benefits & Guarantees

1. **Zero Backdoors**: `ensure_cursor_visible` is completely deleted; no direct `file_view` mutations outside `handle_signal`.
2. **Zero Helper Bloat**: Callers push `AppSignal::JumpToOffset(target_offset)` without needing complex helper methods.
3. **Zero Concurrency Crashes**: Every viewport slide (relative or absolute jump) passes through `signal_will_reload` before touching the file view.
4. **Pure Component Encapsulation**: Subcomponents only manage local visual coordinates (`local_row`, `local_col`) and emit relative slides at boundaries.
5. **Single Source of Truth**: All viewport scrolling uses `AppSignal::RequestSlide` or `AppSignal::JumpToOffset`.
