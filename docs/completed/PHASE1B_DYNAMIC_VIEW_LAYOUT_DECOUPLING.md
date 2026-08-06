# Phase 1B Implementation Plan: Dynamic View Layout Decoupling & UI Engine Cleanup

## Executive Summary & Objectives
Phase 1 established the `ViewTransformer` trait (`HexSymbolTransformer`, `PlainTextTransformer`) and declarative `PaneMetadata`. However, `MainView::calculate_layouts` in `src/ui.rs` retained hardcoded 3-column assumptions (`address`, `hex_view`, `str_view`) and duplicated the byte/column calculation math already present in `ViewTransformer::calculate_cols`. Furthermore, `mcp_agent_stream_request` in `src/mcp.rs` mutated active TUI state during rendering passes.

Phase 1B completely decouples the TUI layout engine from specific view types, purges hardcoded column layout math from `src/ui.rs`, delegates column & pane calculation to `ViewTransformer`, and isolates MCP representation generation.

---

## Technical Audit & Key Issues Resolved

1. **Hardcoded Column Layouts in `src/ui.rs`:**
   `LayoutSections` explicitly defined `address: Rect`, `hex_view: Rect`, and `str_view: Rect`. Rendering 2-pane transformers (e.g. `PlainTextTransformer`) required hacking around `LayoutSections` by re-using `address` and `hex_view` rects while ignoring `str_view`.
2. **Duplicated Column Math:**
   `MainView::calculate_layouts` in `src/ui.rs` ran a hardcoded while-loop calculating `bytes_per_line` using `ViewLayoutMetrics`. `HexSymbolTransformer::calculate_cols` already implements this exact logic on the transformer itself.
3. **Misplaced Responsibilities:**
   `MainView` is an ephemeral Ratatui `Widget` struct created on the fly in `render_view`. A static `MainView::calculate_layouts` method on `MainView` forced `UIApp` to invoke layout calculations on a widget before instantiation, ignoring the active `ViewTransformer`.
4. **Active TUI State Mutation in `src/mcp.rs`:**
   `mcp_agent_stream_request` called `engine.transform_active_view(16, 24)` on the live `FileEngine` instance, corrupting grid layout metrics set by the active TUI session.

---

## Architectural Specification & API Changes

### 1. `ViewportLayout` Value Struct (`src/ui.rs`)
Replaces `LayoutSections`. Stores dynamic horizontal pane allocations in a `Vec<Rect>` rather than named struct fields:

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportLayout {
    pub header: Rect,
    pub data_area: Rect,
    pub data_panes: Vec<Rect>, // Dynamically holds 1..N pane rects
    pub footer: Rect,
    pub cols: usize,
    pub rows: usize,
}
```

### 2. Decoupled `ViewportLayout::compute` API
Computed by combining the **Terminal Geometry (`Rect`)** with the **Active Visualizer (`&dyn ViewTransformer`)**:

```rust
impl ViewportLayout {
    pub fn compute(area: Rect, transformer: &dyn ViewTransformer) -> Self {
        let root = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(layout_consts::HEADER_HEIGHT_LINES),
                Constraint::Min(1),
                Constraint::Length(layout_consts::FOOTER_HEIGHT_LINES),
            ])
            .split(area);

        let data_area = root[1];
        let rows = (data_area.height as usize).saturating_sub(
            layout_consts::BLOCK_VERTICAL_OVERHEAD as usize
        );

        let cols = transformer.calculate_cols(data_area.width as usize);

        let constraints: Vec<Constraint> = transformer
            .panes()
            .iter()
            .map(|p| pane_width_to_constraint(p.suggested_width))
            .collect();

        let data_panes = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(constraints)
            .split(data_area)
            .to_vec();

        Self {
            header: root[0],
            data_area,
            data_panes,
            footer: root[2],
            cols,
            rows,
        }
    }
}
```

### 3. Dynamic Pane Rendering in `MainView::render`
Iterate over `transformer.panes()` and zip directly with `layout.data_panes`:

```rust
let transformer_panes = self.engine.transformer.panes();
let max_draw_rows = self.layout.rows;

for (pane_idx, (pane_meta, col_rect)) in transformer_panes
    .iter()
    .zip(self.layout.data_panes.iter())
    .enumerate()
{
    self.render_pane(buf, pane_meta, pane_idx, *col_rect, max_draw_rows, file_view);
}
```

### 4. Isolated MCP Transformer Pass (`src/mcp.rs`)
Decouple `mcp_agent_stream_request` from mutating the active TUI engine state:

```rust
pub fn mcp_agent_stream_request(engine: &mut FileEngine) -> Option<&str> {
    let file_view = engine.file_view.as_ref()?;
    let buffer = file_view.buffer();
    let start_offset = file_view.view_start_offset();
    let cursor_offset = engine.cursor_offset;
    let cols = engine.transformer.calculate_cols(80);

    // Perform transform on an isolated/cloned transformer pass to avoid mutating active TUI state
    engine.transformer.transform(
        buffer,
        cols,
        start_offset,
        cursor_offset,
        &engine.grep_state.matches,
        engine.grep_state.active_match_idx,
        &crate::config::Theme::default(),
    );

    Some(engine.active_agent_representation())
}
```

---

## Detailed Step-by-Step Task Breakdown

### Task 1: Refactor Layout Structures & Delete Hardcoded Math in `src/ui.rs`
- **File:** `src/ui.rs`
- **Actions:**
  1. Remove `struct LayoutSections` and `struct ViewLayoutMetrics`.
  2. Define `pub struct ViewportLayout` with `data_panes: Vec<Rect>`.
  3. Remove static method `MainView::calculate_layouts`.
  4. Implement `ViewportLayout::compute(area: Rect, transformer: &dyn ViewTransformer) -> ViewportLayout`.
  5. Update `UIApp` fields from `cached_layout: Option<LayoutSections>` to `cached_layout: Option<ViewportLayout>`.

### Task 2: Update `UIApp` Layout Lifecycle Calls in `src/ui.rs`
- **File:** `src/ui.rs`
- **Actions:**
  1. Update `UIApp::new` to calculate initial layout using `ViewportLayout::compute(initial_size, engine.transformer.as_ref())`.
  2. Update `UIApp::render_view` to compute new layout on resize using `ViewportLayout::compute(current_area, self.engine.transformer.as_ref())`.
  3. Update `bytes_per_line` and `visible_rows` helper methods on `UIApp` to pull directly from `ViewportLayout`.

### Task 3: Refactor `MainView` Widget Rendering Logic in `src/ui.rs`
- **File:** `src/ui.rs`
- **Actions:**
  1. Change `MainView` field `layout: &'a LayoutSections` to `layout: &'a ViewportLayout`.
  2. Update `MainView::render` to iterate dynamically over `self.engine.transformer.panes().iter().zip(self.layout.data_panes.iter())`.
  3. Pass `self.layout.rows` as `max_draw_rows` to `render_pane`.

### Task 4: Decouple MCP Stream Generation in `src/mcp.rs`
- **File:** `src/mcp.rs`
- **Actions:**
  1. Update `mcp_agent_stream_request` to calculate columns via `engine.transformer.calculate_cols(...)`.
  2. Ensure stream calls do not permanently set dirty bits or overwrite TUI terminal dimensions.

### Task 5: Unit Tests & Verification
- **Files:** `src/ui.rs`, `src/mcp.rs`
- **Actions:**
  1. Update existing UI unit tests that construct or test `LayoutSections` to use `ViewportLayout`.
  2. Add unit test `test_viewport_layout_compute_hex_transformer_3_panes` validating 3 pane rects generated for Hex view.
  3. Add unit test `test_viewport_layout_compute_plain_text_transformer_2_panes` validating 2 pane rects generated for Plain Text view.
  4. Run `cargo test` to confirm 100% test pass rate across the entire codebase.

---

## Verification Strategy
- **Compiler Checks:** `cargo check`
- **Unit & Integration Test Suite:** `cargo test`
- **Lint & Safety Checks:** `cargo clippy --all-targets`
