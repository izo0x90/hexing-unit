# Hexing Unit - Adversarial Review & Audit Report

**Date**: August 2, 2026  
**Status**: Audit Complete & Findings Documented  

---

## Executive Summary

A comprehensive multi-agent adversarial audit of `hexing_unit` was conducted across five specialized research sub-agents:
1. **Invariants & Architectural Governance Sub-Agent**
2. **Top-Down Dynamic Configuration & Wiring Sub-Agent**
3. **End-to-End Feature Wiring & Completeness Sub-Agent**
4. **Historical Capability & Non-Regression Sub-Agent**
5. **Edge Cases, Boundary Safety & Resilience Sub-Agent**

### Invariants Verification Summary
* **Zero-Allocation Hot Paths**: **HELD** — No allocations in `fill_pane_spans` or hot transform loops.
* **2-Layer Headless Separation**: **HELD** — Data layer generates `SpanToken`s completely headless; `ratatui` styling is isolated to UI rendering.
* **AST Governance**: **PASSED** — 100% compliant (`tests/ast_governance.rs`).

---

## Detailed Findings & Discovered Issues

### 1. Runtime Safety, Offsets & Slicing Edge Cases

#### Issue 1.1: Runtime Slice Index Panic on Small Files Initialized at Non-Zero Offset
* **File Path**: `src/buffered_file.rs` (lines 218–221, 427)
* **Description**: When a file is small (e.g. 5 bytes) and loaded at an offset > file length, `offset_in_buffer` is clamped to `buffer_capacity_usize.saturating_sub(1)` (e.g. 1023) instead of `new_size.saturating_sub(1)` (e.g. 4). `active_bytes()` subsequently executes `&buffer[100..5]`, triggering a runtime slice panic (`start > end`).
* **Remediation**: Clamp `offset_in_buffer` to `new_size.saturating_sub(1)` in `BufferedFile::load_offset_absolute`.

#### Issue 1.2: Unchecked Arithmetic Overflow on Exabyte Offsets & Slide Multiplication
* **File Paths**: `src/buffered_file.rs` (line 441), `src/ui.rs` (line 1000), `src/engine.rs` (line 315)
* **Description**: Unchecked `+` addition in `row_start_offset` and unchecked `row_delta * cols as i64` multiplication risk integer overflow on multi-exabyte file offsets or large scrolling deltas.
* **Remediation**: Replace unchecked arithmetic with `.saturating_add()` and `.saturating_mul()`.

#### Issue 1.3: Unbounded Slice Indexing in Search Preview Extraction
* **File Path**: `src/search.rs` (lines 546–570)
* **Description**: In `extract_preview`, search match offsets are converted from `u64` to `usize` without clamping against `bytes.len()`, risking out-of-bounds slice panics on malformed match coordinates.
* **Remediation**: Clamp `start_idx` and `end_idx` against `bytes.len()`.

#### Issue 1.4: Plugin TUI Span Text Bleed on Narrow Terminal Screens
* **File Path**: `src/plugin.rs` (lines 524–531)
* **Description**: `PluginTuiView::render_data_area` does not truncate span text content to `remaining_width`. On narrow screens or panes, text writes past `max_x`, overwriting right pane borders and adjacent UI columns.
* **Remediation**: Truncate span strings to `max_x - local_x` before rendering.

---

### 2. UI Layout, Dynamic Configuration & Picker Flow

#### Issue 2.1: Stale Layout Cache on View Switch
* **File Path**: `src/ui.rs` (lines 911–921, 1092–1099)
* **Description**: `UIApp::render_view` only recalculates `self.cached_layout` when screen dimensions change (`if Some(current_area) != self.last_area`). When switching views (e.g. from Hex to Plain Text via `v`), `self.last_area` remains unchanged, causing the app to use the old view's layout constraints until the window is manually resized.
* **Remediation**: Invalidate `self.cached_layout = None` on view switching and `SelectView` signals.

#### Issue 2.2: Character Input Filter Lockout in View Switcher and Grep Pickers
* **File Path**: `src/picker.rs` (lines 567–591)
* **Description**: `handle_type_char` and `handle_backspace` contain hardcoded guards `if self.mode == PickerMode::FileSearch { ... } else { Ok(false) }`. Typing to filter items in View Switcher (`v`) or Grep (`g/`) pickers is disabled and input is ignored despite displaying a `"Type to search..."` header.
* **Remediation**: Remove the mode check guard to allow interactive query filtering across all picker modes.

#### Issue 2.3: Directory Selected Error Flash in View Switcher Preview
* **File Path**: `src/picker.rs` (lines 37–43, 259–262, 525–539)
* **Description**: `PickerItem::View::target_path` returns `base_dir.to_path_buf()`. `update_preview` detects a directory path and sets `preview_view = None`, causing `render_preview_panel` to display `"Directory selected"` in RED text in the preview pane for every view item.
* **Remediation**: Render a dedicated view metadata/description panel for View Switcher items rather than performing file/dir checks.

#### Issue 2.4: Hardcoded Preview Transformer in Picker Component
* **File Path**: `src/picker.rs` (lines 97, 115, 158, 187, 472)
* **Description**: `PickerComponent` hardcodes `pub preview_transformer: HexSymbolTransformer` and instantiates `HexSymbolTransformer::new()` in all constructors. It cannot preview files using `PlainTextTransformer` or a configured default view from `Config`.
* **Remediation**: Allow `PickerComponent` to dynamically use the active `ViewTransformer` for previews.

#### Issue 2.5: Disconnected Keybinding and Theme Dynamic Config Propagation
* **File Paths**: `src/ui.rs` (lines 358, 496) & `src/picker.rs` (lines 94, 112)
* **Description**: Keybindings and theme configs are cloned into view components and pickers upon construction. Dynamic runtime updates to `UIApp.bindings` or `UIApp.theme` are not automatically propagated down to active child components.
* **Remediation**: Pass `&Theme` and `&ViewKeyBindings` dynamically during render/event handling or update child component state on config reload.

---

### 3. Rendering Parity & Navigational Flaws

#### Issue 3.1: Continuation Byte Hex Spacing Omission & Column Alignment Drift
* **File Path**: `src/transformer.rs` (lines 627–635)
* **Description**: In `HexSymbolTransformer::transform_continuation_byte`, continuation bytes of multi-byte UTF-8 sequences write hex pairs directly (`write!(..., "{:02x}", cont_b)`) without trailing spaces. Subsequent hex byte pairs on that line shift left by 1–2 columns per continuation byte, causing alignment drift against the ASCII symbol column and right border.
* **Remediation**: Append proper trailing spaces (`' '` or `"  "`) for continuation bytes in `transform_continuation_byte`.

#### Issue 3.2: Plain Text View Cursor Highlight Loss on UTF-8 Continuation Bytes
* **File Path**: `src/transformer.rs` (line 1174)
* **Description**: `PlainTextTransformer::process_plain_text_char` checks `file_offset == cursor_offset` only at character boundary start offsets. If `cursor_offset` points to a continuation byte inside a multi-byte UTF-8 sequence, no `SpanToken::Cursor` is generated, causing the cursor highlight to disappear.
* **Remediation**: Check if `cursor_offset` falls anywhere within `[file_offset .. file_offset + ch_len]`.

#### Issue 3.3: Plain Text View Line Number Byte Offset Misinterpretation
* **File Path**: `src/transformer.rs` (line 1117)
* **Description**: Plain text row headers compute line numbers from `start_offset.saturating_add(i)` (file byte offset) rather than counting actual newlines, displaying byte offset numbers (e.g. `"1001"`) instead of true line numbers.
* **Remediation**: Track line number state from newline scans or buffer metadata.

#### Issue 3.4: Unhandled Cursor Navigation Keys in Plain Text View Component
* **File Path**: `src/ui.rs` (lines 502–550)
* **Description**: `PlainTextViewComponent` does not handle `MoveCursorLeft` / `MoveCursorRight`, and vertical arrows (`MoveCursorUp` / `MoveCursorDown`) scroll the entire viewport instead of moving the cursor within the visible screen rows.
* **Remediation**: Implement horizontal and vertical cursor positioning in `PlainTextViewComponent`.

#### Issue 3.5: Exabyte Jump Truncation in `set_viewport_start`
* **File Paths**: `src/buffered_file.rs` (lines 508–516) & `src/engine.rs` (lines 329–355)
* **Description**: Jumping to `u64::MAX` on files > `i64::MAX` bytes (~9.22 EB) clamps slide deltas to `i64::MAX`, leaving the viewport short of the true end of the file while `cursor_offset` jumps to the end, desynchronizing cursor and viewport.
* **Remediation**: Support full `u64` viewport start positioning without `i64` casting truncation.

#### Issue 3.6: Cursor Synchronization Downcast Restriction
* **File Path**: `src/ui.rs` (lines 1307–1318)
* **Description**: `UIApp::sync_cursor_after_directional_move` attempts to downcast `layer_view.component` strictly to `HexViewComponent`. Directional cursor moves in `PlainTextViewComponent` or `PluginTuiView` fail downcasting and do not update `engine.cursor_offset`.
* **Remediation**: Expose a polymorphic `sync_local_cursor` method on the `ViewComponent` trait.

#### Issue 3.7: Dynamic Plugin Buffer Overwrite (>3 Panes)
* **File Path**: `src/plugin.rs` (lines 169–190, 329–343)
* **Description**: `PluginTransformer::push_pane_line` matches `pane_idx` 0 $\rightarrow$ address, 1 $\rightarrow$ hex, `_` $\rightarrow$ `str_esc_buffer`. For dynamic plugins defining >3 panes, pane indices 2, 3, and 4 overwrite `str_esc_buffer`, corrupting pane output.
* **Remediation**: Support dynamically sized vectors of pane buffers in `PluginTransformer`.

#### Issue 3.8: MCP Agent Stream Column Calculation Underflow
* **File Path**: `src/mcp.rs` (line 81)
* **Description**: `mcp_agent_stream_request` passes `DEFAULT_MCP_COLS` (16) into `calculate_cols(16)`, which subtracts `ADDRESS_WIDTH_CHAR` (33), underflowing to 0 and falling back to 8 columns per line instead of 16 columns per line.
* **Remediation**: Pass available character terminal width to `calculate_cols` rather than desired byte column count.

---

### 4. Unrequested I/O & Event Loop

#### Issue 4.1: Production Search Debug Disk Logging
* **File Path**: `src/search.rs` (lines 235, 255, 739–747)
* **Description**: Every search match appends debug logs to `search_debug.log` in the CWD, generating unrequested disk I/O.
* **Remediation**: Remove or gate `debug_log` under `#[cfg(test)]`.

#### Issue 4.2: Mouse Event Dropping
* **File Path**: `src/ui.rs` (lines 1501–1533)
* **Description**: `UIApp::handle_events` matches exclusively on `Event::Key` and `Event::Resize`. Mouse events (`Event::Mouse`) fall through and are silently dropped.
* **Remediation**: Add `Event::Mouse` matching for scroll wheel and click actions.

---

## Remediation Plan

### Phase 1: Dynamic Layout, Cache Invalidation & Picker Filtering
- Invalidate `self.cached_layout = None` on view switching and `SelectView` signals.
- Enable interactive query filtering in `PickerComponent` across `ViewSwitcher` and `GrepMatches` modes.
- Replace directory selected error messages in View Switcher preview with view description metadata.
- Allow `PickerComponent` to utilize active `ViewTransformer` for previews.

### Phase 2: Rendering Parity & Navigation Fixes
- Fix continuation byte trailing space formatting in `HexSymbolTransformer::transform_continuation_byte`.
- Fix UTF-8 continuation byte cursor detection in `PlainTextTransformer`.
- Implement horizontal and vertical cursor movement in `PlainTextViewComponent`.
- Add polymorphic cursor sync to `ViewComponent` trait.
- Refactor exabyte offset calculations to use saturating arithmetic.

### Phase 3: Slicing Safety, Boundaries & Plugin Buffer Parity
- Clamp `offset_in_buffer` to `new_size.saturating_sub(1)` in `BufferedFile::load_offset_absolute`.
- Clamp match preview offsets in `search.rs::extract_preview`.
- Add span length truncation in `PluginTuiView::render_data_area`.
- Support dynamic pane buffer arrays in `PluginTransformer`.
- Fix MCP viewport stream width calculation.

### Phase 4: Clean Up & Regression Testing
- Gate `search_debug.log` file creation.
- Clean up dead `LayerView.transformer` state.
- Add regression unit tests for all findings.
- Run full build and test suite (`cargo test --all-targets`).
