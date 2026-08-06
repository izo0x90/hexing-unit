# EOF Sideways Cursor Walk-Off and `gg` Top Navigation Analysis & Solutions

Comprehensive root cause analysis and step-by-step resolution plan for the TUI cursor navigation issues (EOF cursor walk-off/disappearance, `gg` top navigation truncation, and cursor calculation desynchronization).

---

## 1. Executive Summary & Observed Anomalies

1. **EOF Cursor Walk-off & Disappearance**:
   - **Symptom**: Moving Right or Down at the end of the file causes the visual cursor to disappear from the screen.
   - **Root Cause**: `handle_slide_signal` in `src/engine.rs` clamped `cursor_offset` against `file_size` ($N$) instead of the last valid 0-based byte index $N - 1$ (`file_size.saturating_sub(1)`).
   - **Effect**: `cursor_offset` reached $N$ (past the last byte). Since rendered bytes span $0 \dots N - 1$, the rendering condition `byte_file_offset == cursor_offset` evaluated to `false` for all rendered cells, hiding the cursor highlight.

2. **`gg` Top Navigation Truncation**:
   - **Symptom**: Pressing `gg` (`ScrollToTop`) jumped toward the top of the file but failed to reach byte `0`, leaving byte `0` hidden off-screen above the viewport.
   - **Root Cause**: `handle_jump_signal` in `src/engine.rs` calculated `row_delta` using truncated integer division (`current_abs_start / cols`). When `current_abs_start` was not an exact multiple of `cols` (e.g. `10`), sliding by `row_delta` rows left `viewport_start_offset` at `current_abs_start % cols` (e.g. `10`), preventing `viewport_start_offset` from reaching `0`.

3. **Top Cursor Calculation Mismatch**:
   - **Symptom**: Cursor rendering or position calculation at the top of the file became corrupted or invisible.
   - **Root Causes**:
     - **Desynchronization**: `engine.cursor_offset` was set to `0` while `viewport_start_offset` remained at `> 0`.
     - **Post-Dispatch Overwrite**: `dispatch_action_with_signals` in `src/ui.rs` recalculated `engine.cursor_offset` from pre-jump local row/col positions before executing signals, clobbering the target offset `0`.
     - **PlainText Cursor Invisibility**: `render_pane` passed `is_symbol = pane.id == PANE_ID_SYMBOL` to `render_symbol_pane`. In PlainText mode (`PANE_ID_CONTENT`), `is_symbol` evaluated to `false`, disabling cursor highlighting entirely.

---

## 2. Refactored Step-by-Step Implementation Plan

### Step 1: Purify `BufferedFileView` to a Pure 1D Byte Engine (`src/buffered_file.rs`)

1. **Add Direct 1D Absolute Positioning API**:
   ```rust
   pub fn set_viewport_start(&mut self, target_offset: u64) -> Result<()> {
       let current_abs = self.viewport_start_offset();
       let by_bytes = target_offset as i64 - current_abs as i64;
       self.slide_view(by_bytes)
   }
   ```
2. **Remove 2D Leakage**:
   - Deprecate/remove `slide_view_by_rows(row_delta, cols, ...)` and `row_start_offset(row_idx, cols)` from `BufferedFileView`.
   - Remove all `cols` parameters from `BufferedFileView` operations.
3. **Implement `ViewTransformer` Trait Directly on `AppTransformer`**:
   - Replace manual wrapper methods on `AppTransformer` with `impl ViewTransformer for AppTransformer`, presenting a single polymorphic dispatch trait.

### Step 2: Make `ViewTransformer` the 2D Geometry Authority (`src/transformer.rs`)

1. **Add Row Alignment Method to `ViewTransformer` Trait**:
   ```rust
   pub trait ViewTransformer: Send + Sync {
       ...
       /// Given a target file byte offset and column density, returns the exact byte
       /// offset where the containing display row/record starts.
       fn align_to_row_start(&self, offset: u64, cols: usize) -> u64 {
           if cols == 0 {
               return offset;
           }
           (offset / cols as u64) * cols as u64
       }
   }
   ```
2. **Implementations**:
   - **`HexSymbolTransformer`**: Aligns strictly to fixed byte stride boundaries: `(offset / cols) * cols`.
   - **`PlainTextTransformer`**: Aligns to line/segment start boundaries.

### Step 3: Refactor `FileEngine` to a Pure Coordinator (`src/engine.rs`)

1. **Refactor `handle_jump_signal` (Fixes `gg`)**:
   ```rust
   fn handle_jump_signal(&mut self, target_offset: u64, cols: usize, rows: usize) -> Result<()> {
       if let Some(ref mut fv) = self.file_view {
           if cols > 0 && rows > 0 {
               fv.resize(cols, rows);
           }
           let file_len = fv.file_size().unwrap_or(0);
           if file_len == 0 {
               self.cursor_offset = 0;
               return Ok(());
           }

           let clamped_target = target_offset.min(file_len.saturating_sub(1));

           // 1. Delegate 2D row-start byte calculation to ViewTransformer
           let target_view_start = self.transformer.align_to_row_start(clamped_target, cols);

           // 2. Command 1D viewport to jump directly to the target byte
           fv.set_viewport_start(target_view_start)?;

           // 3. Update canonical cursor
           self.cursor_offset = clamped_target;
           self.is_dirty = true;
       }
       Ok(())
   }
   ```
2. **Fix EOF Clamping in `handle_slide_signal`**:
   - Clamp `cursor_offset` against `file_size.saturating_sub(1)` so `cursor_offset` never exceeds $N - 1$.

### Step 4: Clean Up UI Layer Synchronization (`src/ui.rs`)

1. **Remove Pre-Signal Coordinate Overwrite**:
   - In `dispatch_action_with_signals`, restrict local component coordinate updates strictly to directional moves (`h`/`j`/`k`/`l`/arrows). Jump/scroll actions (`gg`, `G`, `gb`) pass through directly without being overwritten.
2. **Enable PlainText Cursor Highlight**:
   - Update `render_pane` to treat `PANE_ID_CONTENT` as eligible for cursor highlighting alongside `PANE_ID_SYMBOL`.

---

## 3. Verification & Governance Suite

1. **`gg` Navigation**:
   - `viewport_start_offset` becomes `0`.
   - `cursor_offset` becomes `0`.
   - The top line (byte 0) is rendered at row 0, col 0 and highlighted as active cursor.
2. **EOF Boundary Navigation**:
   - Moving right or down on the last byte (`file_size - 1`) stays clamped to `file_size - 1`.
   - Cursor remains visible and highlighted on the last byte.
3. **PlainText Navigation**:
   - Navigation and cursor highlighting work identically in PlainText mode.
4. **Automated Governance & Test Suite**:
   - `cargo test --test ast_governance`
   - `cargo test` across all unit and integration tests.
