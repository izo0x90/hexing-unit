# Phase 1: Dynamic Host Layout Engine & Pre-Styled Span TUI Renderer (Final Verified Specification)

This document defines the authoritative technical specification, core abstractions, non-negotiable invariants, exact mathematical formulas, and step-by-step implementation plan for the dynamic host layout engine and TUI renderer.

---

## 1. Non-Negotiable System Invariants

1. **Zero Heap Allocations in 60 FPS Render Loop (Rule 1)**:
   - `MainView::render`, `fill_pane_spans`, and buffer population MUST NOT execute heap allocations (`Vec::new`, `String::from`, `Box::new`).
   - Scratch vectors (`span_scratch: Vec<Span<'a>>`) MUST be frame-scoped on `MainView<'a>` and re-used via `.clear()`.
2. **Centralized Constants & Zero Magic Values (Rule 2)**:
   - All string identifiers (`TRANSFORMER_ID_HEX_SYMBOL`, `PANE_ID_ADDRESS`, etc.) MUST be defined in `src/config.rs`.
   - Layout geometry constants MUST be imported from `crate::config::layout_consts`.
3. **Single Source of Truth for Cursor Offset (Rules 5 & 10)**:
   - `FileEngine.cursor_offset` (1D file byte offset) is the SOLE canonical cursor state.
   - 2D cursor fields (`local_row`, `local_col`) inside components MUST be completely eliminated.
4. **Strict Module Boundary & Single Responsibility**:
   - `src/config.rs` contains pure data declarations and NO GUI framework imports (`ratatui::layout::Rect`, `Block::bordered()`).
   - Layout width solving is driven directly by `ViewTransformer::calculate_cols` in `src/transformer.rs`.
   - `MainView::render` in `src/ui.rs` is a 100% view-agnostic generic shell.

---

## 2. Dynamic Layout Engine & Math Specifications

### A. 64-Bit Address Formatting
- Addresses represent range `start-end` using full 64-bit (`u64`) hexadecimal numbers (`ADDRESS_SECTION_WIDTH_CHAR = 16`).
- **Format**: `{:016x}{}{:016x}` using `HEX_SECTION_SEPARATOR` (`"-"`).
- **Inner Address Width**: $16 + 1 + 16 = \mathbf{33 \text{ characters}}$ (`0000000000000000-000000000000000f`).
- **Total Address Pane Width**: $33 + 2 \text{ borders} = \mathbf{35 \text{ columns}}$ (`Borders::ALL`).

### B. Collapsed Border Geometry (Eliminating Doubled Borders `││`)
To prevent adjacent vertical borders from doubling up (`││`):
- **Pane 0 (Address / LineNum)**: Draws all 4 borders (`Borders::ALL`). Width = $33 + 2 = 35$.
- **Pane 1 (Hex View)**: Shares the right border of Pane 0 as its left edge. Draws Top, Bottom, and Right separator (`Borders::TOP | Borders::BOTTOM | Borders::RIGHT`). Outer width = Inner width $+ 1$.
- **Pane 2 (Symbol View)**: Shares the right border of Pane 1 as its left edge. Draws Top, Bottom, and Right outer border (`Borders::TOP | Borders::BOTTOM | Borders::RIGHT`). Outer width = Inner width $+ 1$.

### C. Hex & Symbol Pane Width Formulas ($B$ bytes per line)
For $B$ bytes per line (even integer $B \ge 8$):
- **Hex Pane Inner Width**:
  $$\text{hex\_sections}(B) = \lceil B / 2 \rceil$$
  $$\text{hex\_separators}(B) = \text{hex\_sections}(B).saturating\_sub(1)$$
  $$\text{hex\_inner\_width}(B) = (B \times 2) + (\text{hex\_separators}(B) \times \text{separator\_width})$$
- **Hex Pane Outer Width**: $\text{hex\_inner\_width}(B) + 1$.
- **Symbol Pane Inner Width**: $B \times 1 = B$.
- **Symbol Pane Outer Width**: $B + 1$.

### D. Exact Constraint Layout Solver & Slack Absorber (`calculate_cols` & `calculate_layouts`)
Total required width for $B$ bytes per line across all panes:
$$\text{total\_required}(B) = 35 + (\text{hex\_inner\_width}(B) + 1) + (B + 1) = 37 + 3B + \left\lfloor \frac{B-1}{2} \right\rfloor$$

In `MainView::calculate_layouts`:
```rust
let data_layout = Layout::default()
    .direction(ratatui::layout::Direction::Horizontal)
    .constraints(vec![
        Constraint::Length(address_total), // 35
        Constraint::Length(hex_total),     // Exactly hex_inner_width(B) + 1
        Constraint::Length(symbol_total),  // Exactly B + 1
        Constraint::Min(0),                // Absorbs remaining slack, preventing symbol stretching
    ])
    .split(data_area);
```
By adding `Constraint::Min(0)`, Ratatui allocates **EXACTLY $B + 1$** columns to Symbol Pane. Its inner rect is **EXACTLY $B$ characters wide**.
- Exactly $B$ symbol characters are rendered.
- The cursor is constrained to indices $0 \dots B-1$, eliminating cursor over-run past rendered bytes.

### E. Picker Preview Overlay Solver (`src/picker.rs`)
Address format in preview is 16 hex characters (`{:016x}`).
Overhead before and after hex/symbol panes:
$$\text{overhead} = 16 (\text{address}) + 2 (\text{sep1}) + 2 (\text{sep2}) = 20 \text{ columns}$$
`PREVIEW_ADDRESS_WIDTH` = 16. `PREVIEW_HEX_OFFSET_X` = 18 ($16 + 2$).
Max preview bytes $C$:
$$C = \left\lfloor \frac{\text{preview\_inner.width} - 20}{4} \right\rfloor$$
Clamped between `MIN_BYTES_PER_LINE` (8) and `DEFAULT_MCP_COLS` (16).

---

## 3. Generic View-Agnostic TUI Render Shell (`src/ui.rs`)

`MainView::render` eliminates all hardcoded string re-parsing (`u8::from_str_radix`), `render_hex_pane`, and `render_symbol_pane`. It iterates `layout.pane_rects` and writes pre-styled spans directly:

```rust
impl<'a> Widget for &MainView<'a> {
    fn render(self, _area: Rect, buf: &mut Buffer) {
        let file_view = match self.engine.file_view {
            Some(ref fv) => fv,
            None => return,
        };

        // Header & Footer
        self.render_header(buf);
        self.render_footer(buf, file_view);

        let transformer_panes = self.engine.transformer.panes();
        let max_draw_rows = self.layout.visible_rows;
        let scratch = &mut self.span_scratch;

        for (pane_idx, col_rect) in self.layout.pane_rects.iter().enumerate() {
            if pane_idx >= transformer_panes.len() {
                break;
            }

            let pane = &transformer_panes[pane_idx];
            let border_sides = if pane_idx == 0 {
                Borders::ALL
            } else {
                Borders::TOP | Borders::BOTTOM | Borders::RIGHT
            };

            let block = Block::default()
                .title(pane.header)
                .borders(border_sides)
                .border_set(border::THICK)
                .border_style(self.theme.title);

            let inner_rect = block.inner(*col_rect);
            block.render(*col_rect, buf);

            for line_idx in 0..max_draw_rows {
                scratch.clear();
                self.engine.transformer.fill_pane_spans(pane_idx, line_idx, scratch);
                if scratch.is_empty() {
                    continue;
                }

                let y = inner_rect.y + line_idx as u16;
                let mut local_x = inner_rect.x;
                let max_x = inner_rect.x + inner_rect.width;

                for span in scratch.iter() {
                    if local_x >= max_x {
                        break;
                    }
                    let (next_x, _) = buf.set_string(local_x, y, &span.content, span.style);
                    local_x = next_x;
                }
            }
        }
    }
}
```

---

## 4. Execution Plan

1. **`src/config.rs`**:
   - `ADDRESS_SECTION_WIDTH_CHAR = 16`
   - `PREVIEW_ADDRESS_WIDTH = 16`
   - `PREVIEW_HEX_OFFSET_X = 18`
   - `PREVIEW_OVERHEAD = 20`
   - Clean centralized constants.
2. **`src/transformer.rs`**:
   - Update `HexSymbolTransformer::calculate_cols` to use exact 64-bit 35-col address pane, $B$ density solver, and collapsed border math.
   - Update `PlainTextTransformer::calculate_cols` for line wrap solver.
   - Update `transform_single_hex_row` to format `{:016x}{}{:016x}` addresses.
3. **`src/ui.rs`**:
   - Update `calculate_layouts` to delegate to `transformer.calculate_cols(...)` and pass `Constraint::Min(0)` spacer.
   - Remove `render_hex_pane`, `render_symbol_pane`, `u8::from_str_radix`, `classify_byte`, and local 2D cursor fields (`local_row`, `local_col`).
   - Implement single-pass generic `fill_pane_spans` render shell with collapsed `border_sides`.
4. **`src/picker.rs`**:
   - Update preview column math with 16-char address offset (20 col overhead), restoring full symbol preview pane.
5. **Verification**:
   - `cargo test --test ast_governance`
   - `cargo test` across all 105 unit and integration tests.
