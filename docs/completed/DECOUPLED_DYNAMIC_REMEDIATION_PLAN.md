# Decoupled, Mathematically Sound & 100% Dynamic Remediation Plan

This document defines the complete, non-negotiable, end-to-end technical specification for eliminating all hardcoded layout logic, theme stripping, visual truncation, and unintegrated view-switching code across `hexing_unit`.

---

## 1. Executive Summary & Architectural Guarantees

The core issue across the codebase was the premature coupling of UI rendering concerns (Ratatui `Style` objects, `Theme` instances) into headless data formatting pipelines (`FileEngine`, `ViewTransformer::transform`), combined with fragmented, hardcoded pane width formulas (`cols * 2`, `if p.id == PANE_ID_HEX`) duplicated in `ui.rs` and `picker.rs`.

This plan enforces a strict **2-Layer Separation** and a **Single Authoritative Dynamic Calculation Pipeline**:

```
┌───────────────────────────────────────────────────────────────────────────────────┐
│                           2-LAYER SEPARATION ARCHITECTURE                         │
└───────────────────────────────────────────────────────────────────────────────────┘

 1. HEADLESS DATA LAYER (FileEngine / ViewTransformer / PluginTransformer)
    - Operates purely on raw file bytes, cursor offsets, and search match ranges.
    - Generates semantic descriptors (SpanToken) with ZERO Ratatui/Theme dependencies.
    - Exposes `fn pane_widths(&self, cols: usize) -> Vec<usize>` as the SINGLE SOURCE OF TRUTH.

 2. UI RENDER LAYER (UIApp / ViewComponent / PickerComponent)
    - Receives live `&Theme` from `UIApp`.
    - Maps `SpanToken` to Ratatui `Style` objects dynamically at draw time.
    - Derives pane constraints via `compute_pane_constraints(transformer, cols)` with ZERO hardcoded formulas.
```

---

## 2. Detailed Technical Specifications by File

### A. Semantic Span Tokens & Decoupled `ViewTransformer` (`src/transformer.rs`)

1. **`SpanToken` Enum Definition**:
   Replace pre-baked `pub style: Style` in `SpanDescriptor` with a domain token enum:
   ```rust
   #[derive(Debug, Clone, Copy, PartialEq, Eq)]
   pub enum SpanToken {
       Address,
       LineNum,
       Byte(ByteCategory),
       SpecialChar(SpecialCharKind),
       Separator,
       Empty,
       Cursor,
       SearchMatch,
       ActiveSearchMatch,
   }

   impl SpanToken {
       pub fn to_style(self, theme: &Theme) -> Style {
           match self {
               SpanToken::Address | SpanToken::LineNum => theme.address,
               SpanToken::Byte(cat) => theme.get_style(cat),
               SpanToken::SpecialChar(kind) => match kind {
                   SpecialCharKind::Continuation => theme.style_continuation,
                   SpecialCharKind::Null => theme.style_null,
                   SpecialCharKind::Control => theme.style_control,
                   SpecialCharKind::Other => theme.style_other,
                   SpecialCharKind::Printable => theme.style_printable,
               },
               SpanToken::Separator => theme.separator,
               SpanToken::Empty => theme.empty,
               SpanToken::Cursor => theme.style_other.reversed().bold(),
               SpanToken::SearchMatch => theme.search,
               SpanToken::ActiveSearchMatch => theme.inc_search,
           }
       }
   }
   ```

2. **`SpanDescriptor` Refactoring**:
   ```rust
   #[derive(Debug, Clone, Copy, PartialEq, Eq)]
   pub struct SpanDescriptor {
       pub token: SpanToken,
       pub start: usize,
       pub end: usize,
   }
   ```

3. **`ViewTransformer` Trait Trait Updates**:
   - Remove `theme: &Theme` from `transform(...)`.
   - Add `fn pane_widths(&self, cols: usize) -> Vec<usize>`:
     ```rust
     pub trait ViewTransformer: Send + Sync {
         fn clone_box(&self) -> Box<dyn ViewTransformer + 'static>;
         fn id(&self) -> &'static str;
         fn panes(&self) -> &[PaneMetadata];
         fn calculate_cols(&self, total_char_width: usize) -> usize;
         fn pane_widths(&self, cols: usize) -> Vec<usize>;
         
         fn transform(
             &mut self,
             bytes: &[u8],
             cols: usize,
             start_offset: u64,
             cursor_offset: u64,
             matches: &[GrepMatch],
             active_match_idx: Option<usize>,
         ) -> crate::Result<()>;

         fn line_count(&self) -> usize;
         
         fn fill_pane_spans<'a>(
             &'a self,
             pane_idx: usize,
             line_idx: usize,
             theme: &Theme,
             out: &mut Vec<Span<'a>>,
         );

         fn get_pane_line<'a>(&'a self, pane_idx: usize, line_idx: usize) -> Option<&'a str>;
         fn get_agent_representation<'a>(&'a self) -> &'a str;
     }
     ```

4. **`HexSymbolTransformer` Width & Format Implementation**:
   - Pre-format hex bytes with spaces and section separators directly into `hex_buffer` (`"48 65 6c 6c 6f 20 57 6f  72 6c 64 21 00 00 00 00"`).
   - Implement `pane_widths(cols)`:
     ```rust
     fn pane_widths(&self, cols: usize) -> Vec<usize> {
         if cols == 0 {
             return vec![17, 0, 0];
         }
         let step = (layout_consts::HEX_VIEW_SECTION_WIDTH_BYTES as usize).max(1);
         let hex_sections = cols.div_ceil(step);
         let hex_separators = hex_sections.saturating_sub(1);
         let hex_inner = (cols * 2) + (cols.saturating_sub(1)) + hex_separators;
         vec![17, hex_inner, cols]
     }
     ```
     For $C = 16$, `pane_widths` returns `[17, 47, 16]`.

5. **`PlainTextTransformer` Implementation**:
   - `pane_widths(cols)` returns `[8, cols]`.

6. **`PluginTransformer` Implementation**:
   - `pane_widths(cols)` queries C-ABI pane metadata dynamically.

---

### B. Headless `FileEngine` Alignment (`src/engine.rs`)

1. **Remove `Theme` from `FileEngine`**:
   `FileEngine::transform_active_view` becomes 100% headless.
2. **Pass Full State to `transform`**:
   ```rust
   pub fn transform_active_view(&mut self, cols: usize, rows: usize) {
       if let Some(ref mut fv) = self.file_view {
           fv.resize(cols, rows);
           let start_offset = fv.viewport_start_offset();
           if self.is_dirty || self.transformer.line_count() == 0 {
               let bytes = fv.active_bytes();
               self.transformer.transform(
                   bytes,
                   cols,
                   start_offset,
                   self.cursor_offset,
                   &self.grep_state.matches,
                   self.grep_state.active_match_index,
               );
               self.is_dirty = false;
           }
       }
   }
   ```

---

### C. Single Authoritative Dynamic Layout Engine (`src/ui.rs` & `src/picker.rs`)

1. **Helper Function `compute_pane_constraints` (`src/ui.rs`)**:
   ```rust
   pub fn compute_pane_constraints(
       transformer: &dyn ViewTransformer,
       cols: usize,
   ) -> Vec<Constraint> {
       let widths = transformer.pane_widths(cols);
       let panes = transformer.panes();
       widths
           .into_iter()
           .enumerate()
           .map(|(idx, inner_w)| {
               let border_overhead = if idx == 0 { 2 } else { 1 };
               let total_w = (inner_w + border_overhead).min(u16::MAX as usize) as u16;
               if idx == panes.len() - 1 {
                   Constraint::Min(total_w)
               } else {
                   Constraint::Length(total_w)
               }
           })
           .collect()
   }
   ```

2. **Refactor `ViewportLayout::compute` (`src/ui.rs`)**:
   Delete manual `match p.suggested_width` and `cols * 2` logic. Call `compute_pane_constraints(transformer, cols)` directly.

3. **Refactor `PickerComponent::build_preview_constraints` (`src/picker.rs`)**:
   Delete duplicate `preview_cols * 2` and `if p.id == PANE_ID_HEX` logic. Call `compute_pane_constraints(self.preview_transformer.as_ref(), preview_cols)` directly.

---

### D. Host `PluginManager` & Modal View Switcher Integration (`src/ui.rs` & `src/picker.rs`)

1. **Add `PluginManager` to `UIApp` (`src/ui.rs`)**:
   Add `pub plugin_manager: PluginManager` field to `UIApp`. Initialize `plugin_manager = PluginManager::new()` in `UIApp::new`.

2. **Implement Modal View Switcher Picker (`src/picker.rs`)**:
   Add `PickerComponent::new_view_switcher(plugin_manager: &PluginManager, picker_config: &PickerConfig)` displaying all registered built-in (`core.hex_symbol`, `core.plain_text`) and dynamic `.dylib` views.

3. **Refactor `v` Key Handling (`src/ui.rs`)**:
   In `UIApp::handle_lifecycle_signal`, update `AppSignal::ToggleViewMode` to open the modal view switcher `PickerComponent` overlay. Selecting a view executes `PluginManager::set_active_view(selected_id)`, updating `FileEngine` and `UIApp` atomically.

---

### E. Pass-Through Alignment (`src/buffered_file.rs`)

1. Update `AppTransformer` enum wrappers for `transform`, `pane_widths`, and `fill_pane_spans` to pass `theme` and parameters cleanly without default fallbacks.

---

## 3. The 3 Automated Proof Tests

To guarantee correctness without guesswork, the following automated tests will be added:

1. **`test_theme_and_cursor_rendering` (`src/ui.rs`)**:
   Renders a frame into a Ratatui `TestBackend` buffer with a custom theme and `cursor_offset = 5`. Asserts that cell at offset 5 receives `theme.style_other.reversed().bold()` style and non-cursor bytes receive theme-specific styles.
2. **`test_exact_cell_layout_alignment` (`src/ui.rs`)**:
   Renders a 16-column Hex view into a `TestBackend` buffer. Asserts that `layout.data_panes[1].width == 48` (Hex pane inner width 47 + border 1) and that every byte aligns 1:1 with its corresponding symbol cell without string truncation or border corruption.
3. **`test_view_switcher_picker_modal` (`src/ui.rs`)**:
   Dispatches `AppAction::ToggleViewMode` in `UIApp`. Asserts that `plugin_manager.available_views()` is queried and a modal `PickerComponent` is pushed onto `UIApp.layers`.

---

## 4. Summary of Files to Modify

| File | Primary Modification |
| :--- | :--- |
| `src/transformer.rs` | Define `SpanToken`, update `SpanDescriptor`, decouple `transform`, add `pane_widths` to trait. |
| `src/engine.rs` | Remove `Theme` parameter from `transform_active_view`, pass live `cursor_offset` and `grep_matches`. |
| `src/ui.rs` | Implement `compute_pane_constraints`, integrate `PluginManager`, wire modal view switcher for `v` key, pass `&Theme` in `fill_pane_spans`. |
| `src/picker.rs` | Implement `new_view_switcher`, delegate preview pane layout via `compute_pane_constraints`. |
| `src/buffered_file.rs` | Update `AppTransformer` delegation methods for `pane_widths`, `transform`, and `fill_pane_spans`. |
| `system_architecture.json` | Update Architecture Registry component contracts and specifications to match. |
