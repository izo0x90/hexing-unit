# Dynamic Layout System Architecture & Verification Plan (Post-Critique)

## 1. Architectural Principles & Responsibilities

1. **`src/config.rs` (Declarative Only)**:
   - Contains pure data literals and configuration types (`HEX_SECTION_SEPARATOR`, `ADDRESS_SECTION_WIDTH_CHAR`, `ADDRESS_SECTION_COUNT`, `CHARS_PER_HEX_BYTE`, `HEX_VIEW_SECTION_WIDTH_BYTES`, `MIN_BYTES_PER_LINE`).
   - Contains NO GUI framework imports (e.g. `ratatui::layout::Rect` or `ratatui::widgets::Block`).

2. **`src/ui.rs` (`ViewLayoutMetrics` & `calculate_layouts`)**:
   - Defines `ViewLayoutMetrics` struct in `src/ui.rs` to measure border overheads, separator string widths, and address widths using pure runtime calculations.
   - Provides $O(1)$ pane width resolvers for both `HexSymbol` view (3 panes) and `PlainText` view (2 panes).
   - `calculate_layouts` runs **ONLY ON WINDOW RESIZE**, evaluating exact `Constraint::Length` values for each pane based on `ViewLayoutMetrics`.

3. **`src/picker.rs` (`PreviewMetrics` & `draw_preview_rows`)**:
   - Corrects picker preview column math to use an 8-character address (`{:08x}`), 3-character separators (`" │ "`), 3-character hex byte strides (`{:02x} `), and 1-character symbol strides.
   - Restores the missing symbol pane in fuzzy finder preview overlays.

---

## 2. Mathematical Formulas & Lookahead Guards

### A. Border Overhead Measurement (`src/ui.rs`)
```rust
pub fn block_horizontal_overhead() -> u16 {
    let outer = ratatui::layout::Rect::new(0, 0, 100, 100);
    let inner = ratatui::widgets::Block::bordered().inner(outer);
    outer.width.saturating_sub(inner.width) // Exactly 2
}
```

### B. Address Pane Width
$$\text{address\_inner\_width} = (8 \times 2) + 1 \times 1 = 17 \text{ characters ("{:08x}-{:08x}")}$$
$$\text{address\_total\_width} = 17 + \text{border\_h\_overhead} = 19$$

### C. Hex View Pane Width ($B$ bytes per line)
$$\text{hex\_sections}(B) = \lceil B / 2 \rceil$$
$$\text{hex\_separators}(B) = \text{hex\_sections}(B).saturating\_sub(1)$$
$$\text{hex\_inner\_width}(B) = (B \times 2) + (\text{hex\_separators}(B) \times \text{separator\_width})$$
$$\text{hex\_total\_width}(B) = \text{hex\_inner\_width}(B) + \text{border\_h\_overhead}$$

### D. Symbol View Pane Width ($B$ bytes per line)
$$\text{symbol\_inner\_width}(B) = B \times 1 = B$$
$$\text{symbol\_total\_width}(B) = B + \text{border\_h\_overhead}$$

### E. Trailing Dash Lookahead Guard (`render_hex_pane` in `src/ui.rs`)
To prevent an orphaned separator dash (`"-"`) from printing when hex digits don't fit:
```rust
if byte_idx > 0 && byte_idx % layout_consts::HEX_VIEW_SECTION_WIDTH_BYTES as usize == 0 {
    let sep_str = layout_consts::HEX_SECTION_SEPARATOR;
    let sep_w = sep_str.chars().count() as u16;
    // CRITICAL LOOKAHEAD GUARD: Ensure BOTH separator AND hex digits (2 chars) fit!
    if (local_x - inner_rect.x + sep_w + 2) <= inner_rect.width {
        buf.set_string(local_x, y, sep_str, self.theme.separator);
        local_x += sep_w;
    }
}
```

### F. Picker Preview Column Formula (`src/picker.rs`)
$$\text{overhead} = \text{address\_width}(8) + \text{sep1\_width}(3) + \text{sep2\_width}(3) = 14$$
$$\text{bytes\_per\_row } C = \left\lfloor \frac{\text{preview\_inner.width} - 14}{4} \right\rfloor$$

---

## 3. Step-by-Step Implementation Strategy

1. **Update `src/config.rs`**:
   - Update `ADDRESS_WIDTH_CHAR` to `19`.
   - Ensure clean constants without unused legacy divisor values.

2. **Update `src/ui.rs`**:
   - Add `ViewLayoutMetrics` struct and `compute()` constructor.
   - Refactor `calculate_layouts` to compute `bytes_per_line` and assign exact `Constraint::Length` values.
   - Update `render_hex_pane` with the lookahead guard `(local_x - inner_rect.x + sep_w + 2) <= inner_rect.width`.
   - Update `render_symbol_pane` to use exact `inner_rect.width = B`.

3. **Update `src/picker.rs`**:
   - Refactor preview layout math to use 8-char address offset and 14-col total overhead, restoring symbol pane rendering in fuzzy finder preview.

4. **Verification**:
   - Run `cargo test --test ast_governance`.
   - Run `cargo test` across all test suites.
